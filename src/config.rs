use config::{Config, ConfigError, Environment, File};
use serde_derive::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize, Clone)]
#[allow(unused)]
pub struct Settings {
    #[serde(default)]
    pub system: System,
    pub notifications: Option<Notifications>,
    pub gitops: Option<Vec<GitopsConfig>>,
}


impl Default for System {
    fn default() -> Self {
        System {
            schedule: default_schedule(),
            data_dir: default_data_dir(),
            run_at_startup: default_run_at_startup(),
            registry_max_pages: DEFAULT_REGISTRY_MAX_PAGES,
            auto_upgrade_enabled: default_auto_upgrade_enabled(),
            digest_check_enabled: default_digest_check_enabled(),
            poll_overrides_enabled: default_poll_overrides_enabled(),
        }
    }
}

/// Default cap on `tags/list` pages fetched per image. GHCR caps each page
/// at 1000 tags, so the default covers ~500k tags — about twice the
/// heaviest known repo (ghcr.io/immich-app/immich-machine-learning, ~236k
/// tags in December 2026).
pub const DEFAULT_REGISTRY_MAX_PAGES: usize = 500;

#[derive(Debug, Deserialize, Serialize, Clone)]
#[allow(unused)]
pub struct System {
    #[serde(default = "default_schedule")]
    pub schedule: String,
    #[serde(default = "default_data_dir")]
    pub data_dir: String,
    #[serde(default = "default_run_at_startup")]
    pub run_at_startup: bool,
    #[serde(default = "default_registry_max_pages")]
    pub registry_max_pages: usize,
    /// Global kill switch for annotation-driven auto-upgrades.
    #[serde(default = "default_auto_upgrade_enabled")]
    pub auto_upgrade_enabled: bool,
    /// Master switch for the digest annotation policy and check.
    #[serde(default = "default_digest_check_enabled")]
    pub digest_check_enabled: bool,
    /// Master switch for per-workload polling overrides set from the UI.
    #[serde(default = "default_poll_overrides_enabled")]
    pub poll_overrides_enabled: bool,
}

fn default_schedule() -> String {
    "0 0 */2 * * *".to_string()
}
fn default_data_dir() -> String {
    "/app/data".to_string()
}

fn default_run_at_startup() -> bool {
    false
}

fn default_registry_max_pages() -> usize {
    DEFAULT_REGISTRY_MAX_PAGES
}

fn default_auto_upgrade_enabled() -> bool {
    true
}

fn default_digest_check_enabled() -> bool {
    true
}

fn default_poll_overrides_enabled() -> bool {
    true
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[allow(unused)]
pub struct GitopsConfig {
    pub name: String,
    pub repository_url: String,
    pub branch: String,
    pub commit_name: String,
    pub commit_email: String,
    pub access_token_env_name: String,
    pub commit_message: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[allow(unused)]
pub struct Notifications {
    pub ntfy: Option<Ntfy>,
}

/// The tokens are secrets: they are left out of serialized output (the
/// settings API) and masked in `Debug` output (logs).
#[derive(Deserialize, Serialize, Clone)]
#[allow(unused)]
pub struct Ntfy {
    pub url: String,
    pub topic: String,
    pub reminder: String,
    #[serde(skip_serializing)]
    pub token: String,
    #[serde(default)]
    pub callback_url: Option<String>,
    #[serde(default, skip_serializing)]
    pub callback_token: Option<String>,
    #[serde(default = "default_auto_rescan_delay")]
    pub auto_rescan_delay: String,
}

impl std::fmt::Debug for Ntfy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ntfy")
            .field("url", &self.url)
            .field("topic", &self.topic)
            .field("reminder", &self.reminder)
            .field("token", &"[redacted]")
            .field("callback_url", &self.callback_url)
            .field(
                "callback_token",
                &self.callback_token.as_ref().map(|_| "[redacted]"),
            )
            .field("auto_rescan_delay", &self.auto_rescan_delay)
            .finish()
    }
}

fn default_auto_rescan_delay() -> String {
    "5m".to_string()
}

impl Settings {
    pub fn new() -> Result<Self, ConfigError> {
        //get config from env var
        let env_config = std::env::var("SLACKWATCH_CONFIG").unwrap_or("".to_string());
        let s = Config::builder()
            //add source if env var slackwatch_config path is set
            .add_source(File::with_name("/app/config/config").required(false))
//            .add_source(File::with_name(".env.toml").required(false))
            .add_source(File::with_name(".env.yaml").required(false))
            .add_source(File::with_name(&env_config).required(false))
            .add_source(Environment::with_prefix("slackwatch"))
            .build()?;
        // Never log `s`: it holds every source's raw values, tokens included.
        s.try_deserialize::<Settings>()
    }
    //add clone
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use std::sync::Mutex;
    use tempfile::tempdir;

    // Serialize config tests — they share process-wide env vars that the
    // `config` crate caches, so parallel execution causes cross-test leakage.
    static TEST_MUTEX: Mutex<()> = Mutex::new(());

    fn clear_env() {
        std::env::remove_var("SLACKWATCH_CONFIG");
        std::env::remove_var("SLACKWATCH_SYSTEM.SCHEDULE");
        std::env::remove_var("SLACKWATCH_SYSTEM.DATA_DIR");
        std::env::remove_var("SLACKWATCH_GITOPS_0_NAME");
        std::env::remove_var("SLACKWATCH_NOTIFICATIONS.NTFY.URL");
        std::env::remove_var("SLACKWATCH_NOTIFICATIONS.NTFY.TOPIC");
        std::env::remove_var("SLACKWATCH_NOTIFICATIONS.NTFY.REMINDER");
        std::env::remove_var("SLACKWATCH_NOTIFICATIONS.NTFY.TOKEN");
    }

    #[test]
    fn test_settings_load_success() {
        let _guard = TEST_MUTEX.lock().unwrap();
        clear_env();
        let dir = tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let mut file = File::create(&config_path).unwrap();
        writeln!(
            file,
            r#"
            [system]
            schedule = "0 0 * * * *"
            data_dir = "/tmp/data"

            [[gitops]]
            name = "example-repo"
            repository_url = "https://example.com/repo.git"
            branch = "main"
            commit_name = "Example Committer"
            commit_email = "committer@example.com"
            access_token_env_name = "GITOPS_TOKEN"
            commit_message = "Update"

            [notifications.ntfy]
            url = "http://ntfy.example.com"
            topic = "updates"
            reminder = "24h"
            token = "secrettoken"
            "#
        )
        .unwrap();

        std::env::set_var("SLACKWATCH_CONFIG", config_path.to_str().unwrap());
        std::env::remove_var("SLACKWATCH_SYSTEM.SCHEDULE");
        let settings = Settings::new().expect("Settings should load successfully");
        //remove conflicting env var ones for now
        assert_eq!(settings.system.data_dir, "/tmp/data");
//        assert_eq!(settings.gitops[0].name, "example-repo");
    }

    #[test]
    fn tokens_are_read_but_never_logged_or_serialized() {
        let settings: Settings = serde_json::from_value(serde_json::json!({
            "notifications": { "ntfy": {
                "url": "http://ntfy.example.com",
                "topic": "updates",
                "reminder": "24h",
                "token": "ntfy-secret",
                "callback_token": "callback-secret",
            }},
        }))
        .expect("valid settings");
        let ntfy = settings.notifications.as_ref().unwrap().ntfy.as_ref().unwrap();
        assert_eq!(ntfy.token, "ntfy-secret");
        assert_eq!(ntfy.callback_token.as_deref(), Some("callback-secret"));

        let json = serde_json::to_string(&settings).unwrap();
        for output in [format!("{settings:?}"), format!("{settings:#?}"), json] {
            assert!(output.contains("http://ntfy.example.com"), "{output}");
            assert!(!output.contains("-secret"), "{output}");
        }
    }

    #[test]
    fn test_environment_override() {
        let _guard = TEST_MUTEX.lock().unwrap();
        clear_env();
        let dir = tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let mut file = File::create(&config_path).unwrap();
        writeln!(
            file,
            r#"
            [system]
            schedule = "0 0 * * *"
            data_dir = "/tmp/data"
            "#
        )
        .unwrap();

        std::env::set_var("SLACKWATCH_CONFIG", config_path.to_str().unwrap());
        // Override the schedule using an environment variable
        std::env::set_var("SLACKWATCH_SYSTEM.SCHEDULE", "0 12 * * * *");
        std::env::set_var("SLACKWATCH_SYSTEM.DATA_DIR", "/tmp/data");
        std::env::set_var("SLACKWATCH_GITOPS_0_NAME", "example-repo");
        std::env::set_var(
            "SLACKWATCH_NOTIFICATIONS.NTFY.URL",
            "http://ntfy.example.com",
        );
        //Has to be . not _ for nested
        std::env::set_var("SLACKWATCH_NOTIFICATIONS.NTFY.TOPIC", "updates");
        std::env::set_var("SLACKWATCH_NOTIFICATIONS.NTFY.REMINDER", "24h");
        std::env::set_var("SLACKWATCH_NOTIFICATIONS.NTFY.TOKEN", "secrettoken");

        let settings =
            Settings::new().expect("Settings should load successfully with env override");
        assert_eq!(
            settings.system.schedule, "0 12 * * * *",
            "Environment variable should override file configuration"
        );
    }

    #[test]
    fn test_ntfy_config_with_new_fields() {
        let _guard = TEST_MUTEX.lock().unwrap();
        clear_env();
        let dir = tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let mut file = File::create(&config_path).unwrap();
        writeln!(
            file,
            r#"
            [system]
            schedule = "0 0 * * * *"
            data_dir = "/tmp/data"

            [notifications.ntfy]
            url = "http://ntfy.example.com"
            topic = "updates"
            reminder = "24h"
            token = "secrettoken"
            callback_url = "http://slackwatch:8080"
            auto_rescan_delay = "10m"
            "#
        )
        .unwrap();

        std::env::set_var("SLACKWATCH_CONFIG", config_path.to_str().unwrap());
        let settings = Settings::new().expect("Settings should load successfully");
        let ntfy = settings.notifications.unwrap().ntfy.unwrap();
        assert_eq!(ntfy.callback_url, Some("http://slackwatch:8080".to_string()));
        assert_eq!(ntfy.auto_rescan_delay, "10m");
    }

    #[test]
    fn test_ntfy_config_default_auto_rescan_delay() {
        let _guard = TEST_MUTEX.lock().unwrap();
        clear_env();
        let dir = tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let mut file = File::create(&config_path).unwrap();
        writeln!(
            file,
            r#"
            [system]
            schedule = "0 0 * * * *"
            data_dir = "/tmp/data"

            [notifications.ntfy]
            url = "http://ntfy.example.com"
            topic = "updates"
            reminder = "24h"
            token = "secrettoken"
            "#
        )
        .unwrap();

        std::env::set_var("SLACKWATCH_CONFIG", config_path.to_str().unwrap());
        let settings = Settings::new().expect("Settings should load successfully");
        let ntfy = settings.notifications.unwrap().ntfy.unwrap();
        assert_eq!(ntfy.auto_rescan_delay, "5m");
    }

    #[test]
    fn test_auto_upgrade_enabled_defaults_and_overrides() {
        let _guard = TEST_MUTEX.lock().unwrap();
        clear_env();
        let dir = tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let mut file = File::create(&config_path).unwrap();
        writeln!(file, "[system]\nschedule = \"0 0 * * * *\"").unwrap();
        std::env::set_var("SLACKWATCH_CONFIG", config_path.to_str().unwrap());
        let settings = Settings::new().expect("Settings should load successfully");
        assert!(settings.system.auto_upgrade_enabled);

        let mut file = File::create(&config_path).unwrap();
        writeln!(file, "[system]\nauto_upgrade_enabled = false").unwrap();
        let settings = Settings::new().expect("Settings should load successfully");
        assert!(!settings.system.auto_upgrade_enabled);
        assert!(System::default().auto_upgrade_enabled);
    }

    #[test]
    fn test_digest_check_enabled_defaults_and_overrides() {
        let _guard = TEST_MUTEX.lock().unwrap();
        clear_env();
        let dir = tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let mut file = File::create(&config_path).unwrap();
        writeln!(file, "[system]\nschedule = \"0 0 * * * *\"").unwrap();
        std::env::set_var("SLACKWATCH_CONFIG", config_path.to_str().unwrap());
        let settings = Settings::new().expect("Settings should load successfully");
        assert!(settings.system.digest_check_enabled);
        assert!(System::default().digest_check_enabled);

        let mut file = File::create(&config_path).unwrap();
        writeln!(file, "[system]\ndigest_check_enabled = false").unwrap();
        let settings = Settings::new().expect("Settings should load successfully");
        assert!(!settings.system.digest_check_enabled);
    }

    #[test]
    fn test_poll_overrides_enabled_defaults_and_overrides() {
        let _guard = TEST_MUTEX.lock().unwrap();
        clear_env();
        let dir = tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let mut file = File::create(&config_path).unwrap();
        writeln!(file, "[system]\nschedule = \"0 0 * * * *\"").unwrap();
        std::env::set_var("SLACKWATCH_CONFIG", config_path.to_str().unwrap());
        let settings = Settings::new().expect("Settings should load successfully");
        assert!(settings.system.poll_overrides_enabled);
        assert!(System::default().poll_overrides_enabled);

        let mut file = File::create(&config_path).unwrap();
        writeln!(file, "[system]\npoll_overrides_enabled = false").unwrap();
        let settings = Settings::new().expect("Settings should load successfully");
        assert!(!settings.system.poll_overrides_enabled);
    }

    #[test]
    fn test_data_dir_defaults_to_app_data() {
        let _guard = TEST_MUTEX.lock().unwrap();
        clear_env();
        let dir = tempdir().unwrap();
        let config_path = dir.path().join("config.toml");
        let mut file = File::create(&config_path).unwrap();
        writeln!(file, "[system]\nschedule = \"0 0 * * * *\"").unwrap();
        std::env::set_var("SLACKWATCH_CONFIG", config_path.to_str().unwrap());
        let settings = Settings::new().expect("Settings should load successfully");
        assert_eq!(settings.system.data_dir, "/app/data");
        assert_eq!(System::default().data_dir, "/app/data");
    }
}
