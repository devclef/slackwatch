//! Credentials for private registries, read from a Docker `config.json`
//! document in the `REGISTRY_AUTH_CONFIG` environment variable.
//!
//! Nothing here may expose the document: types holding credentials do not
//! implement `Debug`, and warnings are fixed text plus counts, because a
//! parser error or an entry key can quote part of a secret.

use std::collections::{BTreeMap, HashMap};
use std::env::VarError;
use std::sync::LazyLock;

use k8s_openapi::ByteString;
use oci_distribution::secrets::RegistryAuth;
use serde::Deserialize;
use serde_json::Value;

const ENV_VAR: &str = "REGISTRY_AUTH_CONFIG";

/// The host every Docker Hub alias is normalized to.
const DOCKER_HUB: &str = "docker.io";

/// Registry credentials by normalized host.
#[derive(Default)]
pub(super) struct RegistryCredentials {
    by_host: HashMap<String, RegistryAuth>,
}

impl RegistryCredentials {
    /// The credentials for exactly this registry host, or anonymous access
    /// when none are configured for it.
    pub(super) fn auth_for(&self, registry: &str) -> RegistryAuth {
        self.by_host
            .get(&normalize_host(registry))
            .cloned()
            .unwrap_or(RegistryAuth::Anonymous)
    }
}

/// One entry of the `auths` object. Other fields are ignored.
#[derive(Deserialize)]
struct AuthEntry {
    auth: Option<String>,
    username: Option<String>,
    password: Option<String>,
}

impl AuthEntry {
    /// The entry's credentials, or `None` when it has no usable ones. As in
    /// Docker, a non-empty `auth` wins over `username`/`password`.
    fn into_auth(self) -> Option<RegistryAuth> {
        let (username, password) = match self.auth.filter(|auth| !auth.is_empty()) {
            Some(auth) => {
                let ByteString(decoded) = serde_json::from_value(Value::String(auth)).ok()?;
                let decoded = String::from_utf8(decoded).ok()?;
                // Only the first colon separates: passwords may contain more.
                let (username, password) = decoded.split_once(':')?;
                (username.to_owned(), password.to_owned())
            }
            None => (self.username?, self.password?),
        };
        (!username.is_empty()).then_some(RegistryAuth::Basic(username, password))
    }
}

/// Reduce an `auths` key or a registry name to the host it stands for:
/// lowercase, without scheme or path, but with its port. All Docker Hub
/// names become one host.
fn normalize_host(key: &str) -> String {
    let key = key.to_lowercase();
    let host = key
        .strip_prefix("https://")
        .or_else(|| key.strip_prefix("http://"))
        .unwrap_or(&key);
    let host = host.split('/').next().unwrap_or_default();
    match host {
        "index.docker.io" | "registry-1.docker.io" => DOCKER_HUB.to_owned(),
        _ => host.to_owned(),
    }
}

/// Parse a Docker `config.json` document into credentials, plus the warning
/// to log when some or all of it could not be used.
fn parse(document: &str) -> (RegistryCredentials, Option<String>) {
    let mut credentials = RegistryCredentials::default();
    if document.trim().is_empty() {
        return (credentials, None);
    }
    let Ok(mut config) = serde_json::from_str::<Value>(document) else {
        let warning = format!("{ENV_VAR} is not valid JSON; using anonymous registry access");
        return (credentials, Some(warning));
    };
    let Some(Value::Object(auths)) = config.get_mut("auths").map(Value::take) else {
        let warning = format!("{ENV_VAR} has no \"auths\" object; using anonymous registry access");
        return (credentials, Some(warning));
    };

    // Several keys can stand for one host. Sorted order makes the first
    // usable one win every time, and puts Docker Hub's `…/v1/` before
    // Docker Desktop's `…/v1/access-token` and `…/v1/refresh-token`.
    let auths: BTreeMap<String, Value> = auths.into_iter().collect();
    let mut skipped = 0usize;
    for (key, entry) in auths {
        let auth = serde_json::from_value::<AuthEntry>(entry)
            .ok()
            .and_then(AuthEntry::into_auth);
        match auth {
            Some(auth) => {
                credentials
                    .by_host
                    .entry(normalize_host(&key))
                    .or_insert(auth);
            }
            None => skipped += 1,
        }
    }

    let warning = (skipped > 0)
        .then(|| format!("{ENV_VAR}: skipped {skipped} registry entries without usable credentials"));
    (credentials, warning)
}

/// Like [`parse`], for the outcome of reading the environment variable.
fn from_variable(value: Result<String, VarError>) -> (RegistryCredentials, Option<String>) {
    match value {
        Ok(document) => parse(&document),
        Err(VarError::NotPresent) => (RegistryCredentials::default(), None),
        Err(VarError::NotUnicode(_)) => (
            RegistryCredentials::default(),
            Some(format!(
                "{ENV_VAR} is not valid Unicode; using anonymous registry access"
            )),
        ),
    }
}

/// The credentials configured for this process. The variable is read once,
/// so a problem with it is logged once rather than for every image.
pub(super) fn configured() -> &'static RegistryCredentials {
    static CONFIGURED: LazyLock<RegistryCredentials> = LazyLock::new(|| {
        let (credentials, warning) = from_variable(std::env::var(ENV_VAR));
        if let Some(warning) = warning {
            log::warn!("{warning}");
        }
        credentials
    });
    &CONFIGURED
}

/// Credentials for other modules' tests, from a document that must be
/// entirely usable.
#[cfg(test)]
pub(super) fn from_document(document: &Value) -> RegistryCredentials {
    let (credentials, warning) = parse(&document.to_string());
    assert_eq!(warning, None);
    credentials
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn encode(text: &str) -> Value {
        serde_json::to_value(ByteString(text.as_bytes().to_vec())).unwrap()
    }

    fn basic(username: &str, password: &str) -> RegistryAuth {
        RegistryAuth::Basic(username.to_owned(), password.to_owned())
    }

    /// Credentials with one entry under `key`.
    fn single(key: &str) -> RegistryCredentials {
        from_document(&json!({"auths": {key: {"auth": encode("fake-user:fake-pass")}}}))
    }

    fn matches(credentials: &RegistryCredentials, registry: &str) -> bool {
        credentials.auth_for(registry) == basic("fake-user", "fake-pass")
    }

    #[test]
    fn both_entry_forms_are_read() {
        let credentials = from_document(&json!({
            "auths": {
                "encoded.invalid": {"auth": encode("fake-a:pass-a"), "email": "a@example.invalid"},
                "plain.invalid": {"username": "fake-b", "password": "pass-b"},
                "empty-auth.invalid": {"auth": "", "username": "fake-c", "password": "pass-c"},
            },
            "credsStore": "desktop",
        }));
        assert_eq!(credentials.auth_for("encoded.invalid"), basic("fake-a", "pass-a"));
        assert_eq!(credentials.auth_for("plain.invalid"), basic("fake-b", "pass-b"));
        assert_eq!(credentials.auth_for("empty-auth.invalid"), basic("fake-c", "pass-c"));
    }

    #[test]
    fn auth_wins_over_username_and_password() {
        let credentials = from_document(&json!({"auths": {"reg.invalid": {
            "auth": encode("fake-winner:pass-1"),
            "username": "fake-loser",
            "password": "pass-2",
        }}}));
        assert_eq!(credentials.auth_for("reg.invalid"), basic("fake-winner", "pass-1"));
    }

    #[test]
    fn password_may_contain_colons() {
        let credentials = from_document(&json!({"auths": {
            "reg.invalid": {"auth": encode("fake-user:one:two:")},
        }}));
        assert_eq!(credentials.auth_for("reg.invalid"), basic("fake-user", "one:two:"));
    }

    #[test]
    fn docker_hub_names_are_one_host() {
        for key in [
            "https://index.docker.io/v1/",
            "index.docker.io",
            "docker.io",
            "registry-1.docker.io",
        ] {
            let credentials = single(key);
            for registry in ["docker.io", "index.docker.io", "registry-1.docker.io"] {
                assert!(matches(&credentials, registry), "{key} vs {registry}");
            }
        }
    }

    #[test]
    fn scheme_path_and_case_do_not_matter() {
        for key in [
            "reg.invalid",
            "http://reg.invalid",
            "https://reg.invalid/v2/team",
            "reg.invalid/",
            "HTTPS://Reg.Invalid",
        ] {
            assert!(matches(&single(key), "reg.invalid"), "{key}");
        }
        assert!(matches(&single("reg.invalid"), "REG.invalid"));
    }

    #[test]
    fn port_is_part_of_the_host() {
        let with_port = single("https://reg.invalid:5000/v2/");
        assert!(matches(&with_port, "reg.invalid:5000"));
        for other in ["reg.invalid", "reg.invalid:5001"] {
            assert_eq!(with_port.auth_for(other), RegistryAuth::Anonymous);
        }
        assert_eq!(
            single("reg.invalid").auth_for("reg.invalid:5000"),
            RegistryAuth::Anonymous
        );
    }

    #[test]
    fn only_the_whole_host_matches() {
        let credentials = single("ghcr.io");
        assert!(matches(&credentials, "ghcr.io"));
        for other in ["ghcr.io.evil.invalid", "evil-ghcr.io", "sub.ghcr.io", "ghcr", "io", ""] {
            assert_eq!(credentials.auth_for(other), RegistryAuth::Anonymous, "{other}");
        }
    }

    #[test]
    fn first_usable_key_in_sorted_order_wins() {
        let credentials = from_document(&json!({"auths": {
            "https://index.docker.io/v1/refresh-token": {"auth": encode("fake-refresh:pass")},
            "https://index.docker.io/v1/access-token": {"auth": encode("fake-access:pass")},
            "https://index.docker.io/v1/": {"auth": encode("fake-main:pass")},
        }}));
        assert_eq!(credentials.auth_for("docker.io"), basic("fake-main", "pass"));

        // An unusable first key does not hide a usable later one.
        let (credentials, warning) = parse(
            &json!({"auths": {
                "https://reg.invalid": {"auth": encode("fake-second:pass")},
                "http://reg.invalid": {},
            }})
            .to_string(),
        );
        assert_eq!(credentials.auth_for("reg.invalid"), basic("fake-second", "pass"));
        assert!(warning.is_some());
    }

    #[test]
    fn unset_or_blank_variable_is_silent() {
        for value in [
            Err(VarError::NotPresent),
            Ok(String::new()),
            Ok(" \n\t".to_owned()),
        ] {
            let (credentials, warning) = from_variable(value);
            assert_eq!(warning, None);
            assert_eq!(credentials.auth_for("reg.invalid"), RegistryAuth::Anonymous);
        }
    }

    #[test]
    fn unusable_documents_warn_without_quoting_them() {
        for document in [
            r#"{"auths": {"reg.invalid": {"password": "hunter-fake"}"#,
            "hunter-fake",
            r#""hunter-fake""#,
            r#"["hunter-fake"]"#,
            r#"{"hunter-fake": {}}"#,
            r#"{"auths": "hunter-fake"}"#,
            r#"{"auths": null, "reg.invalid": "hunter-fake"}"#,
        ] {
            let (credentials, warning) = from_variable(Ok(document.to_owned()));
            let warning = warning.expect("an unusable document should be reported");
            assert!(!warning.contains("hunter") && !warning.contains("reg.invalid"), "{warning}");
            assert_eq!(credentials.auth_for("reg.invalid"), RegistryAuth::Anonymous);
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_unicode_variable_warns_without_quoting_it() {
        use std::os::unix::ffi::OsStringExt;
        let value = std::ffi::OsString::from_vec(b"hunter-fake\xff".to_vec());
        let (credentials, warning) = from_variable(Err(VarError::NotUnicode(value)));
        assert!(!warning.unwrap().contains("hunter"));
        assert_eq!(credentials.auth_for("reg.invalid"), RegistryAuth::Anonymous);
    }

    #[test]
    fn unusable_entries_are_counted_and_the_rest_kept() {
        let bad = [
            json!({"auth": "%%hunter-fake%%"}),
            // Bad base64 is not rescued by the losing fields.
            json!({"auth": "%%hunter-fake%%", "username": "hunter-fake", "password": "x"}),
            json!({"auth": encode("hunter-fake-without-colon")}),
            json!({"auth": encode(":hunter-fake")}),
            json!({"auth": serde_json::to_value(ByteString(vec![0xff, b':', b'x'])).unwrap()}),
            json!({"auth": 12345}),
            json!({"username": "", "password": "hunter-fake"}),
            json!({"username": "hunter-fake"}),
            json!({"password": "hunter-fake"}),
            json!({}),
            json!("hunter-fake"),
            json!(null),
        ];
        let count = bad.len();
        let mut auths = serde_json::Map::new();
        for (i, entry) in bad.into_iter().enumerate() {
            auths.insert(format!("bad-{i}.invalid"), entry);
        }
        auths.insert("good.invalid".to_owned(), json!({"auth": encode("fake-user:fake-pass")}));

        let (credentials, warning) = parse(&json!({"auths": auths}).to_string());

        // The exact text proves that only the count varies.
        assert_eq!(
            warning.unwrap(),
            format!("REGISTRY_AUTH_CONFIG: skipped {count} registry entries without usable credentials")
        );
        assert!(matches(&credentials, "good.invalid"));
        for i in 0..count {
            assert_eq!(
                credentials.auth_for(&format!("bad-{i}.invalid")),
                RegistryAuth::Anonymous
            );
        }
    }
}
