pub mod gitops_models;

use serde::Serialize;
use serde_derive::Deserialize;

/// Outcome of the digest check for one workload in one scan.
#[derive(
    strum_macros::Display, strum_macros::EnumString, Debug, Serialize, Deserialize, Clone, Copy,
    PartialEq, Eq, Default,
)]
pub enum DigestStatus {
    /// No registry digest was looked up in this scan.
    #[default]
    Unknown,
    Unchanged,
    /// The tag was re-pushed and the pod has not picked the new image up.
    Changed,
}

/// One row of `digest_observations`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestObservation {
    pub digest: String,
    /// `None` for a baseline, the digest it replaced for a change.
    pub previous_digest: Option<String>,
    /// What the pod ran when this was observed.
    pub running_digest: Option<String>,
    pub observed_at: String,
}

/// What the pods ran when a change was detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunningState {
    OnNewBuild,
    OnOldBuild,
    Unknown,
}

/// A change to notify.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestChange {
    pub name: String,
    pub namespace: String,
    pub image: String,
    pub previous: String,
    pub current: String,
    pub running: RunningState,
}

/// The first 12 hex characters of a digest, without the `sha256:` prefix.
/// A shorter or prefix-less value is returned as it is, never panicking.
pub fn short_digest(digest: &str) -> &str {
    let rest = digest.strip_prefix("sha256:").unwrap_or(digest);
    let mut end = rest.len().min(12);
    while !rest.is_char_boundary(end) {
        end -= 1;
    }
    &rest[..end]
}

/// Whether `digest` is `sha256:` followed by exactly 64 ASCII hex digits.
pub fn is_sha256_digest(digest: &str) -> bool {
    digest
        .strip_prefix("sha256:")
        .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct Workload {
    pub name: String,
    pub exclude_pattern: Option<String>,
    pub git_ops_repo: Option<String>,
    pub include_pattern: Option<String>,
    pub update_available: UpdateStatus,
    pub git_directory: Option<String>,
    pub image: String,
    pub last_scanned: String,
    pub namespace: String,
    pub current_version: String,
    pub latest_version: String,
    pub scan_exhausted: String,
    pub error: Option<String>,
    /// Auto-upgrade policy from the `slackwatch.autoupgrade` annotation
    /// (`patch`, `minor`, `major`, ...). `None` means auto-upgrade is off.
    #[serde(default)]
    pub auto_upgrade: Option<String>,
    /// Digest of the image the pod runs, from its container status.
    #[serde(default)]
    pub running_digest: Option<String>,
    /// Digest the registry reports for the workload's tag.
    #[serde(default)]
    pub registry_digest: Option<String>,
    /// Outcome of the digest check; `Unknown` outside a scan.
    #[serde(default)]
    pub digest_status: DigestStatus,
    /// RFC 3339 time at which the current digest change was observed.
    #[serde(default)]
    pub digest_changed_at: Option<String>,
    /// Raw `slackwatch.digest` annotation (`notify`, `upgrade`, `off`).
    #[serde(default)]
    pub digest_policy: Option<String>,
}

/// A per-workload polling interval set from the UI. One row of `poll_overrides`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PollOverride {
    pub name: String,
    pub namespace: String,
    /// Whole minutes between the end of one override poll and the start of the next.
    pub interval_minutes: u32,
    /// RFC 3339 time at which the override is removed by itself; `None` for no expiry.
    pub expires_at: Option<String>,
    /// RFC 3339, set once when the override is first created.
    pub created_at: String,
    /// RFC 3339, set on every create or change.
    pub updated_at: String,
    /// RFC 3339 time the last override poll finished; `None` until the first one.
    pub last_polled_at: Option<String>,
    /// Why the last override poll failed; `None` after a success.
    pub last_error: Option<String>,
}

#[derive(
    strum_macros::Display, strum_macros::EnumString, Debug, Serialize, Deserialize, Clone, PartialEq,
)]
pub enum UpdateStatus {
    Available,
    NotAvailable,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct ApiResponse {
    pub(crate) status: String,
    pub(crate) message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_digest_needs_prefix_and_64_hex() {
        let hex = "0123456789abcdef".repeat(4);
        assert!(is_sha256_digest(&format!("sha256:{hex}")));
        for bad in [
            String::new(),
            hex.clone(),
            format!("sha512:{hex}"),
            format!("sha256:{}", &hex[1..]),
            format!("sha256:{hex}0"),
            format!("sha256:{}g", &hex[1..]),
            format!("sha256:{hex}\n"),
        ] {
            assert!(!is_sha256_digest(&bad), "{bad:?}");
        }
    }

    #[test]
    fn workload_without_auto_upgrade_field_still_deserializes() {
        // Payload shape sent by API clients predating auto-upgrade.
        let json = r#"{
            "name": "app", "exclude_pattern": null, "git_ops_repo": null,
            "include_pattern": null, "update_available": "Available",
            "git_directory": null, "image": "example/app:1.0.0",
            "last_scanned": "now", "namespace": "default",
            "current_version": "1.0.0", "latest_version": "1.1.0",
            "scan_exhausted": "False", "error": null
        }"#;
        let workload: Workload = serde_json::from_str(json).unwrap();
        assert_eq!(workload.auto_upgrade, None);
    }

    #[test]
    fn workload_without_digest_fields_still_deserializes() {
        // Payload shape sent by API clients predating the digest check.
        let json = r#"{
            "name": "app", "exclude_pattern": null, "git_ops_repo": null,
            "include_pattern": null, "update_available": "Available",
            "git_directory": null, "image": "example/app:1.0.0",
            "last_scanned": "now", "namespace": "default",
            "current_version": "1.0.0", "latest_version": "1.1.0",
            "scan_exhausted": "False", "error": null,
            "auto_upgrade": "minor"
        }"#;
        let workload: Workload = serde_json::from_str(json).unwrap();
        assert_eq!(workload.running_digest, None);
        assert_eq!(workload.registry_digest, None);
        assert_eq!(workload.digest_status, DigestStatus::Unknown);
        assert_eq!(workload.digest_changed_at, None);
        assert_eq!(workload.digest_policy, None);
    }

    #[test]
    fn poll_override_serialises_to_design_json() {
        let value = PollOverride {
            name: "app".to_string(),
            namespace: "dev".to_string(),
            interval_minutes: 5,
            expires_at: Some("2026-01-01T22:00:00+00:00".to_string()),
            created_at: "2026-01-01T10:00:00+00:00".to_string(),
            updated_at: "2026-01-01T10:00:00+00:00".to_string(),
            last_polled_at: Some("2026-01-01T10:00:12+00:00".to_string()),
            last_error: None,
        };
        let expected = serde_json::json!({
            "name": "app",
            "namespace": "dev",
            "interval_minutes": 5,
            "expires_at": "2026-01-01T22:00:00+00:00",
            "created_at": "2026-01-01T10:00:00+00:00",
            "updated_at": "2026-01-01T10:00:00+00:00",
            "last_polled_at": "2026-01-01T10:00:12+00:00",
            "last_error": null
        });
        assert_eq!(serde_json::to_value(&value).unwrap(), expected);
    }

    #[test]
    fn digest_status_round_trips_as_text() {
        for status in [
            DigestStatus::Unknown,
            DigestStatus::Unchanged,
            DigestStatus::Changed,
        ] {
            let text = serde_json::to_string(&status).unwrap();
            assert_eq!(text, format!("\"{}\"", status));
            assert_eq!(serde_json::from_str::<DigestStatus>(&text).unwrap(), status);
        }
    }

    #[test]
    fn short_digest_cuts_to_twelve_hex() {
        assert_eq!(
            short_digest("sha256:0123456789abcdef0123456789abcdef"),
            "0123456789ab"
        );
        // The cut never splits a multi-byte character.
        assert_eq!(short_digest("sha256:ééééééé"), "éééééé");
    }

    #[test]
    fn short_digest_keeps_short_or_unprefixed_values() {
        assert_eq!(short_digest("sha256:abc123"), "abc123");
        assert_eq!(short_digest("0123456789abcdef"), "0123456789ab");
        assert_eq!(short_digest("abc123"), "abc123");
        assert_eq!(short_digest(""), "");
    }
}
