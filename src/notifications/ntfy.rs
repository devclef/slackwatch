use futures::SinkExt;
use url::Url;
use crate::config::{Ntfy, Settings};
use crate::models::{short_digest, DigestChange, RunningState, Workload};
use ntfy::payload::{Action, ActionType};
use ntfy::{dispatcher, Auth, Dispatcher, Payload, Priority};
use ntfy::error::Error as NtfyError;

/// Maximum number of action buttons the ntfy server accepts per message.
///
/// Publishing more than this makes the server reject the *entire* message
/// with HTTP 400 ("invalid request: actions invalid"), so the whole batch
/// notification is lost. See https://docs.ntfy.sh/publish/#action-buttons
const NTFY_MAX_ACTIONS: usize = 3;

/// Changes listed in one digest message. No action buttons are attached, so
/// the limit is the message size, not `NTFY_MAX_ACTIONS`.
const DIGEST_CHANGES_PER_MESSAGE: usize = 10;

pub async fn notify_commit(workload: &Workload) -> Result<(), NtfyError> {
    match load_settings() {
        Ok(settings) => {
            let url = settings.url;
            let topic = settings.topic;
            let token = settings.token;

            let dispatcher = dispatcher::builder(&url)
                .credentials(Auth::credentials("", &token))
                .build_blocking()?;

            let message = format!(
                "Deployment {} has been updated to version {}",
                workload.name, workload.latest_version
            );

            let payload = Payload::new(&topic)
                .message(message)
                .title(&workload.name)
                .tags(["Update"])
                .priority(Priority::Default)
                .markdown(true);

            match dispatcher.send(&payload) {
                Ok(_) => log::info!("Payload sent successfully."),
                Err(e) => log::error!("Failed to send payload: {}", e),
            }
            log::info!("Notification sent");
            Ok(())
        },
        Err(e) => {
            log::info!("Failed to load settings: {}", e);
            Ok(())
        }
    }
}

pub async fn send_batch_notification(workloads: &[Workload]) -> Result<(), NtfyError> {
    if workloads.is_empty() {
        log::info!("No updates to report");
        return Ok(());
    }

    match load_settings() {
        Ok(settings) => {
            log::info!("Ntfy callback_url configured: {:?}", settings.callback_url);

            let url = settings.url.clone();
            let topic = settings.topic.clone();
            let token = settings.token.clone();
            let callback_url = settings.callback_url.clone();
            let callback_token = settings.callback_token.clone();

            let dispatcher = dispatcher::builder(&url)
                .credentials(Auth::credentials("", &token))
                .build_blocking()?;

            // ntfy rejects messages with more than NTFY_MAX_ACTIONS action
            // buttons, so split the updates into chunks and send one
            // notification per chunk.
            let payloads = build_batch_payloads(workloads, &topic, &callback_url, &callback_token);

            for (i, payload) in payloads.iter().enumerate() {
                let part = i + 1;
                match dispatcher.send(payload) {
                    Ok(_) => log::info!("Batch notification {}/{} sent successfully.", part, payloads.len()),
                    Err(e) => log::error!("Failed to send batch notification {}/{}: {}", part, payloads.len(), e),
                }
            }

            Ok(())
        }
        Err(e) => {
            log::info!("Failed to load settings: {}", e);
            Ok(())
        }
    }
}

/// Workload names for a notification title: `a`, `a, b`, or `a, b +N more`
/// when there are three or more names.
fn title_names(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [a] => a.to_string(),
        [a, b] => format!("{}, {}", a, b),
        [a, b, rest @ ..] => format!("{}, {} +{} more", a, b, rest.len()),
    }
}

/// Split a list of workloads with available updates into one or more ntfy
/// payloads, each carrying at most [`NTFY_MAX_ACTIONS`] action buttons, since
/// the ntfy server rejects messages with more than that (HTTP 400). When
/// `callback_url` is configured every workload gets an "Upgrade" action
/// button pointing at the callback API.
fn build_batch_payloads(
    workloads: &[Workload],
    topic: &str,
    callback_url: &Option<String>,
    callback_token: &Option<String>,
) -> Vec<Payload> {
    let chunks: Vec<&[Workload]> = workloads.chunks(NTFY_MAX_ACTIONS).collect();
    let total = chunks.len();

    chunks
        .iter()
        .enumerate()
        .map(|(i, chunk)| {
            let part = i + 1;
            let mut title = match chunk {
                [only] => format!("{}: {} available", only.name, only.latest_version),
                _ => {
                    let names: Vec<&str> = chunk.iter().map(|w| w.name.as_str()).collect();
                    format!("{}: updates available", title_names(&names))
                }
            };
            if total > 1 {
                title.push_str(&format!(" ({}/{})", part, total));
            }

            // Build message
            let mut message = String::new();
            for w in *chunk {
                message.push_str(&format!(
                    "- **{}**: {} → {}\n",
                    w.name, w.current_version, w.latest_version
                ));
            }

            // Build actions if callback_url is configured
            let actions: Vec<Action> = if let Some(ref callback_base) = callback_url {
                chunk
                    .iter()
                    .filter_map(|w| {
                        let mut action_url = format!(
                            "{}/api/ntfy/callback?action={}&namespace={}&latest_version={}",
                            callback_base, w.name, w.namespace, w.latest_version
                        );
                        if let Some(ref token) = callback_token {
                            action_url = format!("{}&token={}", action_url, token);
                        }
                        Url::parse(&action_url).ok().map(|url| {
                            Action::new(ActionType::Http, "Upgrade", url)
                        })
                    })
                    .collect()
            } else {
                Vec::new()
            };

            log::info!(
                "Built {} action buttons for batch notification {}/{}",
                actions.len(),
                part,
                total
            );

            let mut payload = Payload::new(topic)
                .message(message)
                .title(&title)
                .tags(["Update"])
                .priority(Priority::High)
                .markdown(true);

            if !actions.is_empty() {
                payload = payload.actions(actions);
            }
            payload
        })
        .collect()
}

/// Split a list of digest changes into one ntfy payload per
/// [`DIGEST_CHANGES_PER_MESSAGE`] changes. No action buttons are attached.
fn build_digest_payloads(changes: &[DigestChange], topic: &str) -> Vec<Payload> {
    let chunks: Vec<&[DigestChange]> = changes.chunks(DIGEST_CHANGES_PER_MESSAGE).collect();
    let total = chunks.len();

    chunks
        .iter()
        .enumerate()
        .map(|(i, chunk)| {
            let part = i + 1;
            let names: Vec<&str> = chunk.iter().map(|c| c.name.as_str()).collect();
            let what = if chunk.len() == 1 {
                "image rebuilt"
            } else {
                "images rebuilt"
            };
            let mut title = format!("{}: {}", title_names(&names), what);
            if total > 1 {
                title.push_str(&format!(" ({}/{})", part, total));
            }

            let mut message = String::new();
            for change in *chunk {
                let suffix = match change.running {
                    RunningState::OnOldBuild => " — pods still run the old build",
                    RunningState::OnNewBuild => " — pods already run the new build",
                    RunningState::Unknown => "",
                };
                message.push_str(&format!(
                    "- **{}** (`{}`): `{}` → `{}`{}\n",
                    change.name,
                    change.image,
                    short_digest(&change.previous),
                    short_digest(&change.current),
                    suffix
                ));
            }
            message.push_str(
                "\nA restart pulls the new build only with `imagePullPolicy: Always` or on a node without a cached copy.",
            );

            Payload::new(topic)
                .message(message)
                .title(&title)
                .tags(["Digest"])
                .priority(Priority::Low)
                .markdown(true)
        })
        .collect()
}

pub async fn send_digest_notification(changes: &[DigestChange]) -> Result<(), NtfyError> {
    if changes.is_empty() {
        log::info!("No digest changes to report");
        return Ok(());
    }

    match load_settings() {
        Ok(settings) => {
            let url = settings.url.clone();
            let topic = settings.topic.clone();
            let token = settings.token.clone();

            let dispatcher = dispatcher::builder(&url)
                .credentials(Auth::credentials("", &token))
                .build_blocking()?;

            let payloads = build_digest_payloads(changes, &topic);

            for (i, payload) in payloads.iter().enumerate() {
                let part = i + 1;
                match dispatcher.send(payload) {
                    Ok(_) => log::info!(
                        "Digest notification {}/{} sent successfully.",
                        part,
                        payloads.len()
                    ),
                    Err(e) => log::error!(
                        "Failed to send digest notification {}/{}: {}",
                        part,
                        payloads.len(),
                        e
                    ),
                }
            }

            Ok(())
        }
        Err(e) => {
            log::info!("Failed to load settings: {}", e);
            Ok(())
        }
    }
}

fn load_settings() -> Result<Ntfy, String> {
    let settings = Settings::new().unwrap_or_else(|err| {
        log::error!("Failed to load settings: {}", err);
        panic!("Failed to load settings: {}", err);
    });
    if let Some(notifications) = settings.notifications {
        if let Some(ntfy_config) = notifications.ntfy {
            Ok(ntfy_config.clone())
        } else {
            Err("No Ntfy Config Found".to_string())
        }
    } else {
        Err("No Notifications Config Found".to_string())
    }
}

use std::time::Duration;
use tokio::time::sleep;

pub fn parse_duration(s: &str) -> Option<Duration> {
    if s == "off" {
        return None;
    }

    let s = s.trim();
    if let Some(num) = s.strip_suffix('m') {
        if let Ok(minutes) = num.parse::<u64>() {
            return Some(Duration::from_secs(minutes * 60));
        }
    }
    if let Some(num) = s.strip_suffix('h') {
        if let Ok(hours) = num.parse::<u64>() {
            return Some(Duration::from_secs(hours * 3600));
        }
    }
    None
}

pub async fn schedule_rescan(workload: Workload, delay: &str, max_pages: usize) {
    if let Some(duration) = parse_duration(delay) {
        let wl = workload.clone();
        log::info!("Scheduling re-scan for {} in {:?}", wl.name, duration);
        tokio::spawn(async move {
            sleep(duration).await;
            let name = wl.name.clone();
            log::info!("Re-scanning workload {}", name);
            if let Err(e) = crate::services::workloads::update_single_workload(wl, max_pages).await {
                log::error!("Re-scan failed for workload {}: {}", name, e);
            }
        });
    } else {
        log::info!("Auto-rescan disabled or invalid delay: {}", delay);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::UpdateStatus;

    fn test_workload(name: &str) -> Workload {
        Workload {
            name: name.to_string(),
            exclude_pattern: None,
            git_ops_repo: None,
            include_pattern: None,
            update_available: UpdateStatus::Available,
            git_directory: None,
            image: format!("docker.io/example/{}", name),
            last_scanned: "2026-09-21T00:00:00Z".to_string(),
            namespace: "default".to_string(),
            current_version: "1.0.0".to_string(),
            latest_version: "1.1.0".to_string(),
            scan_exhausted: "False".to_string(),
            error: None,
            auto_upgrade: None,
            running_digest: None,
            registry_digest: None,
            digest_status: crate::models::DigestStatus::Unknown,
            digest_changed_at: None,
            digest_policy: None,
        }
    }

    fn action_count(payload: &Payload) -> usize {
        payload.actions.as_ref().map(|a| a.len()).unwrap_or(0)
    }

    fn digest_change(
        name: &str,
        image: &str,
        previous: &str,
        current: &str,
        running: RunningState,
    ) -> DigestChange {
        DigestChange {
            name: name.to_string(),
            namespace: "default".to_string(),
            image: image.to_string(),
            previous: previous.to_string(),
            current: current.to_string(),
            running,
        }
    }

    #[test]
    fn test_build_batch_payloads_single_chunk() {
        let workloads: Vec<Workload> = (0..3).map(|i| test_workload(&format!("wl{}", i))).collect();
        let payloads = build_batch_payloads(&workloads, "topic", &None, &None);

        assert_eq!(payloads.len(), 1);
        assert_eq!(
            payloads[0].title.as_deref(),
            Some("wl0, wl1 +1 more: updates available")
        );
        assert!(action_count(&payloads[0]) == 0);
        assert!(payloads[0].message.contains("**wl0**"));
        assert!(payloads[0].message.contains("**wl2**"));
    }

    #[test]
    fn test_build_batch_payloads_never_exceeds_ntfy_action_limit() {
        // ntfy rejects messages with more than NTFY_MAX_ACTIONS actions
        let workloads: Vec<Workload> = (0..8).map(|i| test_workload(&format!("wl{}", i))).collect();
        let callback_url = Some("https://slackwatch.example.com".to_string());
        let payloads = build_batch_payloads(&workloads, "topic", &callback_url, &None);

        assert_eq!(payloads.len(), 3);
        for payload in &payloads {
            assert!(
                action_count(payload) <= NTFY_MAX_ACTIONS,
                "payload has more than {} actions",
                NTFY_MAX_ACTIONS
            );
            assert!(!payload.message.is_empty());
        }
        // 8 workloads -> 3 + 3 + 2 actions, none dropped
        let total_actions: usize = payloads.iter().map(action_count).sum();
        assert_eq!(total_actions, 8);
        assert_eq!(
            payloads[0].title.as_deref(),
            Some("wl0, wl1 +1 more: updates available (1/3)")
        );
        assert_eq!(
            payloads[1].title.as_deref(),
            Some("wl3, wl4 +1 more: updates available (2/3)")
        );
        assert_eq!(
            payloads[2].title.as_deref(),
            Some("wl6, wl7: updates available (3/3)")
        );
    }

    #[test]
    fn title_names_one_two_three_and_five() {
        assert_eq!(title_names(&["a"]), "a");
        assert_eq!(title_names(&["a", "b"]), "a, b");
        assert_eq!(title_names(&["a", "b", "c"]), "a, b +1 more");
        assert_eq!(title_names(&["a", "b", "c", "d", "e"]), "a, b +3 more");
    }

    #[test]
    fn batch_title_names_one_workload_with_version() {
        let workloads = vec![test_workload("web")];
        let payloads = build_batch_payloads(&workloads, "topic", &None, &None);
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0].title.as_deref(), Some("web: 1.1.0 available"));
    }

    #[test]
    fn batch_title_names_two_workloads() {
        let workloads = vec![test_workload("web"), test_workload("api")];
        let payloads = build_batch_payloads(&workloads, "topic", &None, &None);
        assert_eq!(payloads.len(), 1);
        assert_eq!(
            payloads[0].title.as_deref(),
            Some("web, api: updates available")
        );
    }

    #[test]
    fn batch_title_names_three_workloads() {
        let workloads = vec![test_workload("web"), test_workload("api"), test_workload("db")];
        let payloads = build_batch_payloads(&workloads, "topic", &None, &None);
        assert_eq!(payloads.len(), 1);
        assert_eq!(
            payloads[0].title.as_deref(),
            Some("web, api +1 more: updates available")
        );
    }

    #[test]
    fn batch_title_split_names_each_chunk() {
        let workloads: Vec<Workload> = ["web", "api", "db", "cache"]
            .iter()
            .map(|n| test_workload(n))
            .collect();
        let payloads = build_batch_payloads(&workloads, "topic", &None, &None);
        assert_eq!(payloads.len(), 2);
        assert_eq!(
            payloads[0].title.as_deref(),
            Some("web, api +1 more: updates available (1/2)")
        );
        assert_eq!(
            payloads[1].title.as_deref(),
            Some("cache: 1.1.0 available (2/2)")
        );
    }

    #[test]
    fn batch_message_starts_with_first_workload_line() {
        let workloads = vec![test_workload("web"), test_workload("api")];
        let payloads = build_batch_payloads(&workloads, "topic", &None, &None);
        assert!(payloads[0].message.starts_with("- **web**"));
        assert!(!payloads[0].message.contains("Update Available"));
        assert_eq!(
            payloads[0].message.as_str(),
            "- **web**: 1.0.0 → 1.1.0\n- **api**: 1.0.0 → 1.1.0\n"
        );
    }

    #[test]
    fn test_build_batch_payloads_action_urls_include_token() {
        let workloads: Vec<Workload> = vec![test_workload("wl0")];
        let callback_url = Some("https://slackwatch.example.com".to_string());
        let callback_token = Some("secret-token".to_string());
        let payloads = build_batch_payloads(&workloads, "topic", &callback_url, &callback_token);

        assert_eq!(payloads.len(), 1);
        let actions = payloads[0].actions.as_ref().unwrap();
        assert_eq!(actions.len(), 1);
        let url = actions[0].url.as_str();
        assert!(url.starts_with("https://slackwatch.example.com/api/ntfy/callback?"));
        assert!(url.contains("action=wl0"));
        assert!(url.contains("namespace=default"));
        assert!(url.contains("latest_version=1.1.0"));
        assert!(url.contains("token=secret-token"));
        assert_eq!(actions[0].label, "Upgrade");
    }

    #[test]
    fn digest_payload_lists_each_change_with_short_digests() {
        let changes = vec![
            digest_change(
                "api",
                "ghcr.io/acme/api",
                "sha256:0123456789abcdef",
                "sha256:fedcba9876543210",
                RunningState::Unknown,
            ),
            digest_change(
                "web",
                "ghcr.io/acme/web",
                "sha256:aaaaaaaaaaaa1111",
                "sha256:bbbbbbbbbbbb2222",
                RunningState::Unknown,
            ),
        ];

        let payloads = build_digest_payloads(&changes, "topic");

        assert_eq!(payloads.len(), 1);
        assert_eq!(
            payloads[0].title.as_deref(),
            Some("api, web: images rebuilt")
        );
        let expected = concat!(
            "- **api** (`ghcr.io/acme/api`): `0123456789ab` → `fedcba987654`\n",
            "- **web** (`ghcr.io/acme/web`): `aaaaaaaaaaaa` → `bbbbbbbbbbbb`\n",
            "\n",
            "A restart pulls the new build only with `imagePullPolicy: Always` or on a node without a cached copy.",
        );
        assert_eq!(payloads[0].message.as_str(), expected);
        assert!(!payloads[0].message.contains("sha256:"));
    }

    #[test]
    fn digest_payload_running_state_suffixes() {
        let changes = vec![
            digest_change(
                "old-build",
                "ghcr.io/acme/old",
                "sha256:1111111111111111",
                "sha256:2222222222222222",
                RunningState::OnOldBuild,
            ),
            digest_change(
                "new-build",
                "ghcr.io/acme/new",
                "sha256:3333333333333333",
                "sha256:4444444444444444",
                RunningState::OnNewBuild,
            ),
            digest_change(
                "unknown-build",
                "ghcr.io/acme/unknown",
                "sha256:5555555555555555",
                "sha256:6666666666666666",
                RunningState::Unknown,
            ),
        ];

        let payloads = build_digest_payloads(&changes, "topic");
        assert_eq!(payloads.len(), 1);

        let lines: Vec<&str> = payloads[0]
            .message
            .lines()
            .filter(|line| line.starts_with("- **"))
            .collect();

        assert_eq!(
            lines,
            vec![
                "- **old-build** (`ghcr.io/acme/old`): `111111111111` → `222222222222` — pods still run the old build",
                "- **new-build** (`ghcr.io/acme/new`): `333333333333` → `444444444444` — pods already run the new build",
                "- **unknown-build** (`ghcr.io/acme/unknown`): `555555555555` → `666666666666`",
            ]
        );
    }

    #[test]
    fn digest_payloads_chunk_at_ten() {
        let changes: Vec<DigestChange> = (0..21)
            .map(|i| {
                digest_change(
                    &format!("wl{}", i),
                    "ghcr.io/acme/app",
                    "sha256:0000000000000000",
                    "sha256:1111111111111111",
                    RunningState::Unknown,
                )
            })
            .collect();

        let payloads = build_digest_payloads(&changes, "topic");

        assert_eq!(payloads.len(), 3);
        assert_eq!(
            payloads[0].title.as_deref(),
            Some("wl0, wl1 +8 more: images rebuilt (1/3)")
        );
        assert_eq!(
            payloads[1].title.as_deref(),
            Some("wl10, wl11 +8 more: images rebuilt (2/3)")
        );
        assert_eq!(
            payloads[2].title.as_deref(),
            Some("wl20: image rebuilt (3/3)")
        );
        let counts: Vec<usize> = payloads
            .iter()
            .map(|payload| {
                payload
                    .message
                    .lines()
                    .filter(|line| line.starts_with("- **"))
                    .count()
            })
            .collect();
        assert_eq!(counts, vec![10, 10, 1]);

        for (chunk_index, payload) in payloads.iter().enumerate() {
            for change_index in 0..changes.len() {
                let line_prefix = format!("- **wl{}** (`ghcr.io/acme/app`)", change_index);
                assert_eq!(
                    payload.message.contains(&line_prefix),
                    change_index / DIGEST_CHANGES_PER_MESSAGE == chunk_index,
                    "wl{} should be in chunk {}",
                    change_index,
                    chunk_index + 1
                );
            }
        }
    }

    #[test]
    fn digest_payload_has_low_priority_and_no_actions() {
        let changes = vec![digest_change(
            "api",
            "ghcr.io/acme/api",
            "sha256:0123456789abcdef",
            "sha256:fedcba9876543210",
            RunningState::OnOldBuild,
        )];

        let payloads = build_digest_payloads(&changes, "topic");

        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0].title.as_deref(), Some("api: image rebuilt"));
        assert_eq!(payloads[0].priority, Priority::Low);
        assert!(payloads[0].markdown);
        assert_eq!(payloads[0].tags, Some(vec!["Digest".to_string()]));
        assert_eq!(action_count(&payloads[0]), 0);
    }

    fn named_digest_changes(names: &[&str]) -> Vec<DigestChange> {
        names
            .iter()
            .map(|n| {
                digest_change(
                    n,
                    "ghcr.io/acme/app",
                    "sha256:0000000000000000",
                    "sha256:1111111111111111",
                    RunningState::Unknown,
                )
            })
            .collect()
    }

    #[test]
    fn digest_title_names_one_workload() {
        let payloads = build_digest_payloads(&named_digest_changes(&["web"]), "topic");
        assert_eq!(payloads.len(), 1);
        assert_eq!(payloads[0].title.as_deref(), Some("web: image rebuilt"));
    }

    #[test]
    fn digest_title_names_two_workloads() {
        let payloads = build_digest_payloads(&named_digest_changes(&["web", "api"]), "topic");
        assert_eq!(payloads.len(), 1);
        assert_eq!(
            payloads[0].title.as_deref(),
            Some("web, api: images rebuilt")
        );
    }

    #[test]
    fn digest_title_names_three_and_five_workloads() {
        let three = build_digest_payloads(&named_digest_changes(&["web", "api", "db"]), "topic");
        assert_eq!(
            three[0].title.as_deref(),
            Some("web, api +1 more: images rebuilt")
        );
        let five = build_digest_payloads(
            &named_digest_changes(&["web", "api", "db", "cache", "queue"]),
            "topic",
        );
        assert_eq!(
            five[0].title.as_deref(),
            Some("web, api +3 more: images rebuilt")
        );
    }

    #[test]
    fn digest_title_split_names_each_chunk() {
        let names: Vec<String> = (0..25).map(|i| format!("n{}", i)).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let payloads = build_digest_payloads(&named_digest_changes(&refs), "topic");
        assert_eq!(payloads.len(), 3);
        assert_eq!(
            payloads[0].title.as_deref(),
            Some("n0, n1 +8 more: images rebuilt (1/3)")
        );
        assert_eq!(
            payloads[1].title.as_deref(),
            Some("n10, n11 +8 more: images rebuilt (2/3)")
        );
        assert_eq!(
            payloads[2].title.as_deref(),
            Some("n20, n21 +3 more: images rebuilt (3/3)")
        );
    }

    #[test]
    fn digest_message_starts_with_first_change_and_keeps_pull_policy_note() {
        let payloads = build_digest_payloads(&named_digest_changes(&["web", "api"]), "topic");
        let message = payloads[0].message.as_str();
        assert!(message.starts_with("- **web**"));
        assert!(!message.contains("Image changed under the same tag"));
        assert!(message.ends_with(
            "A restart pulls the new build only with `imagePullPolicy: Always` or on a node without a cached copy."
        ));
    }

    #[test]
    fn test_parse_duration_minutes() {
        assert_eq!(parse_duration("5m"), Some(Duration::from_secs(300)));
        assert_eq!(parse_duration("10m"), Some(Duration::from_secs(600)));
    }

    #[test]
    fn test_parse_duration_hours() {
        assert_eq!(parse_duration("1h"), Some(Duration::from_secs(3600)));
    }

    #[test]
    fn test_parse_duration_off() {
        assert_eq!(parse_duration("off"), None);
    }

    #[test]
    fn test_parse_duration_invalid() {
        assert_eq!(parse_duration("invalid"), None);
    }
}
