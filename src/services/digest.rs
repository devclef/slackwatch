use std::collections::HashMap;
use std::str::FromStr;

use crate::database::client::{latest_digest_observation, record_digest_observation};
use crate::models::{
    DigestChange, DigestObservation, DigestStatus, RunningState, Workload,
};
use crate::repocheck::get_digest_for_image;

/// Whether the digest check runs for a workload, set per workload via the
/// `slackwatch.digest` annotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DigestPolicy {
    /// Check the registry digest and notify when the image is rebuilt.
    Notify,
    /// Skip the digest check for this workload.
    Off,
}

impl FromStr for DigestPolicy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "" | "notify" | "on" | "true" => Ok(DigestPolicy::Notify),
            "off" | "none" | "false" | "disabled" => Ok(DigestPolicy::Off),
            _ => Err(format!(
                "Invalid slackwatch.digest value '{}': expected notify or off",
                s
            )),
        }
    }
}

impl DigestPolicy {
    /// No annotation means `Notify`.
    pub fn from_annotation(value: Option<&str>) -> Result<Self, String> {
        value.map_or(Ok(DigestPolicy::Notify), str::parse)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DigestRecord {
    Baseline,
    Change { previous: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestEvaluation {
    pub status: DigestStatus,
    pub changed_at: Option<String>,
    /// What the caller must store, if anything.
    pub record: Option<DigestRecord>,
}

pub fn evaluate_digest(
    current: Option<&str>, // registry digest now
    running: Option<&str>, // running digest now
    last: Option<&DigestObservation>,
    now: &str, // RFC 3339, used for a new change
) -> DigestEvaluation {
    let Some(current) = current else {
        return DigestEvaluation {
            status: DigestStatus::Unknown,
            changed_at: None,
            record: None,
        };
    };

    let Some(last) = last else {
        return DigestEvaluation {
            status: DigestStatus::Unchanged,
            changed_at: None,
            record: Some(DigestRecord::Baseline),
        };
    };

    if last.digest != current {
        let status = if running == Some(current) {
            DigestStatus::Unchanged
        } else {
            DigestStatus::Changed
        };
        return DigestEvaluation {
            status,
            changed_at: Some(now.to_string()),
            record: Some(DigestRecord::Change {
                previous: last.digest.clone(),
            }),
        };
    }

    if last.previous_digest.is_none() {
        return DigestEvaluation {
            status: DigestStatus::Unchanged,
            changed_at: None,
            record: None,
        };
    }

    let picked_up = running == Some(current)
        || (running.is_some()
            && last.running_digest.is_some()
            && running != last.running_digest.as_deref());
    let status = if picked_up {
        DigestStatus::Unchanged
    } else {
        DigestStatus::Changed
    };

    DigestEvaluation {
        status,
        changed_at: Some(last.observed_at.clone()),
        record: None,
    }
}

/// Registry digests looked up during one scan, keyed by image string, so an
/// image shared by several workloads is looked up once.
pub type DigestCache = HashMap<String, Result<Option<String>, String>>;

/// Run the digest check for one scanned workload. Fills its digest fields
/// and returns the change to notify, if this scan found a new one.
pub async fn check_digest(
    workload: &mut Workload,
    enabled: bool,
    cache: &mut DigestCache,
) -> Option<DigestChange> {
    // Every early return leaves these as they are outside a digest check.
    workload.registry_digest = None;
    workload.digest_status = DigestStatus::Unknown;
    workload.digest_changed_at = None;

    if !enabled {
        return None;
    }

    match DigestPolicy::from_annotation(workload.digest_policy.as_deref()) {
        Err(e) => {
            log::warn!("Workload {}: {}", workload.name, e);
            if workload.error.is_none() {
                workload.error = Some(e);
            }
            return None;
        }
        Ok(DigestPolicy::Off) => return None,
        Ok(DigestPolicy::Notify) => {}
    }

    let fetched = match cache.get(&workload.image) {
        Some(hit) => hit.clone(),
        None => {
            let fetched = get_digest_for_image(&workload.image).await;
            cache.insert(workload.image.clone(), fetched.clone());
            fetched
        }
    };
    let current = match fetched {
        Ok(Some(digest)) => digest,
        Ok(None) => return None,
        Err(e) => {
            log::warn!("Digest lookup for {}: {}", workload.name, e);
            return None;
        }
    };

    let last = match latest_digest_observation(&workload.name, &workload.namespace, &workload.image)
    {
        Ok(last) => last,
        Err(e) => {
            log::warn!(
                "Could not read the latest digest observation for {}: {}",
                workload.name, e
            );
            return None;
        }
    };

    let now = chrono::Utc::now().to_rfc3339();
    let evaluation = evaluate_digest(
        Some(&current),
        workload.running_digest.as_deref(),
        last.as_ref(),
        &now,
    );

    workload.registry_digest = Some(current.clone());
    workload.digest_status = evaluation.status;
    workload.digest_changed_at = evaluation.changed_at;

    let record = evaluation.record?;

    match record {
        DigestRecord::Baseline => {
            let observation = DigestObservation {
                digest: current,
                previous_digest: None,
                running_digest: workload.running_digest.clone(),
                observed_at: now,
            };
            if let Err(e) = record_digest_observation(
                &workload.name,
                &workload.namespace,
                &workload.image,
                &observation,
            ) {
                log::warn!(
                    "Could not record the digest baseline for {}: {}",
                    workload.name, e
                );
            }
            None
        }
        DigestRecord::Change { previous } => {
            let running = match workload.running_digest.as_deref() {
                Some(digest) if digest == current => RunningState::OnNewBuild,
                Some(digest) if digest == previous => RunningState::OnOldBuild,
                _ => RunningState::Unknown,
            };
            let observation = DigestObservation {
                digest: current.clone(),
                previous_digest: Some(previous.clone()),
                running_digest: workload.running_digest.clone(),
                observed_at: now,
            };
            if let Err(e) = record_digest_observation(
                &workload.name,
                &workload.namespace,
                &workload.image,
                &observation,
            ) {
                log::warn!(
                    "Could not record the digest change for {}: {}",
                    workload.name, e
                );
            }
            Some(DigestChange {
                name: workload.name.clone(),
                namespace: workload.namespace.clone(),
                image: workload.image.clone(),
                previous,
                current,
                running,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        check_digest, evaluate_digest, DigestCache, DigestEvaluation, DigestPolicy, DigestRecord,
    };
    use crate::models::{DigestObservation, DigestStatus, UpdateStatus, Workload};

    const NOW: &str = "2026-12-21T12:34:56Z";
    const OBSERVED_AT: &str = "2026-12-20T01:02:03Z";

    fn check_workload(digest_policy: Option<&str>, error: Option<&str>) -> Workload {
        Workload {
            name: "app".to_string(),
            exclude_pattern: None,
            git_ops_repo: None,
            include_pattern: None,
            update_available: UpdateStatus::NotAvailable,
            git_directory: None,
            image: "registry.invalid/example/app:1.0.0".to_string(),
            last_scanned: NOW.to_string(),
            namespace: "default".to_string(),
            current_version: "1.0.0".to_string(),
            latest_version: "1.0.0".to_string(),
            scan_exhausted: "False".to_string(),
            error: error.map(str::to_string),
            auto_upgrade: None,
            running_digest: Some("sha256:running".to_string()),
            registry_digest: Some("sha256:stale".to_string()),
            digest_status: DigestStatus::Changed,
            digest_changed_at: Some(OBSERVED_AT.to_string()),
            digest_policy: digest_policy.map(str::to_string),
        }
    }

    /// A cached error makes an accidental lookup fail locally instead of
    /// reaching a registry or the database.
    fn guarded_cache(workload: &Workload) -> DigestCache {
        DigestCache::from([(
            workload.image.clone(),
            Err("unexpected digest lookup in an early-return test".to_string()),
        )])
    }

    fn assert_cleared_digest_fields(workload: &Workload) {
        assert_eq!(workload.registry_digest, None);
        assert_eq!(workload.digest_status, DigestStatus::Unknown);
        assert_eq!(workload.digest_changed_at, None);
    }

    #[test]
    fn policy_parses_known_values() {
        for value in [None, Some(""), Some("notify"), Some("on"), Some("true")] {
            assert_eq!(
                DigestPolicy::from_annotation(value),
                Ok(DigestPolicy::Notify),
                "value: {value:?}"
            );
        }

        for value in ["off", "none", "false", "disabled"] {
            assert_eq!(
                DigestPolicy::from_annotation(Some(value)),
                Ok(DigestPolicy::Off),
                "value: {value:?}"
            );
        }

        assert_eq!(
            DigestPolicy::from_annotation(Some("  Notify\t")),
            Ok(DigestPolicy::Notify)
        );
        assert_eq!(
            DigestPolicy::from_annotation(Some("  OFF\n")),
            Ok(DigestPolicy::Off)
        );
        assert_eq!(
            DigestPolicy::from_annotation(Some("   ")),
            Ok(DigestPolicy::Notify)
        );
    }

    #[test]
    fn policy_rejects_unknown_value() {
        assert_eq!(
            DigestPolicy::from_annotation(Some("sometimes")),
            Err("Invalid slackwatch.digest value 'sometimes': expected notify or off".to_string())
        );
        assert_eq!(
            DigestPolicy::from_annotation(Some(" Loud ")),
            Err("Invalid slackwatch.digest value ' Loud ': expected notify or off".to_string())
        );
    }

    fn observation(
        digest: &str,
        previous_digest: Option<&str>,
        running_digest: Option<&str>,
    ) -> DigestObservation {
        DigestObservation {
            digest: digest.to_string(),
            previous_digest: previous_digest.map(str::to_string),
            running_digest: running_digest.map(str::to_string),
            observed_at: OBSERVED_AT.to_string(),
        }
    }

    #[test]
    fn evaluate_case_a_no_registry_digest() {
        let last = observation("sha256:old", None, Some("sha256:old"));

        assert_eq!(
            evaluate_digest(None, Some("sha256:old"), Some(&last), NOW),
            DigestEvaluation {
                status: DigestStatus::Unknown,
                changed_at: None,
                record: None,
            }
        );
    }

    #[test]
    fn evaluate_case_b_first_digest_is_baseline() {
        assert_eq!(
            evaluate_digest(Some("sha256:first"), Some("sha256:first"), None, NOW),
            DigestEvaluation {
                status: DigestStatus::Unchanged,
                changed_at: None,
                record: Some(DigestRecord::Baseline),
            }
        );
    }

    #[test]
    fn evaluate_case_c_new_digest_is_change() {
        let last = observation("sha256:old", None, Some("sha256:old"));

        assert_eq!(
            evaluate_digest(Some("sha256:new"), Some("sha256:old"), Some(&last), NOW),
            DigestEvaluation {
                status: DigestStatus::Changed,
                changed_at: Some(NOW.to_string()),
                record: Some(DigestRecord::Change {
                    previous: "sha256:old".to_string(),
                }),
            }
        );
    }

    #[test]
    fn evaluate_case_d_baseline_unchanged() {
        let last = observation("sha256:same", None, Some("sha256:old"));

        assert_eq!(
            evaluate_digest(Some("sha256:same"), Some("sha256:old"), Some(&last), NOW),
            DigestEvaluation {
                status: DigestStatus::Unchanged,
                changed_at: None,
                record: None,
            }
        );
    }

    #[test]
    fn evaluate_case_e_change_picked_up() {
        let last = observation("sha256:new", Some("sha256:old"), Some("sha256:old"));
        let expected = DigestEvaluation {
            status: DigestStatus::Unchanged,
            changed_at: Some(OBSERVED_AT.to_string()),
            record: None,
        };

        assert_eq!(
            evaluate_digest(Some("sha256:new"), Some("sha256:new"), Some(&last), NOW),
            expected
        );
        assert_eq!(
            evaluate_digest(Some("sha256:new"), Some("sha256:other"), Some(&last), NOW),
            expected
        );
    }

    #[test]
    fn evaluate_case_f_change_not_picked_up() {
        let last = observation("sha256:new", Some("sha256:old"), Some("sha256:old"));

        assert_eq!(
            evaluate_digest(Some("sha256:new"), Some("sha256:old"), Some(&last), NOW),
            DigestEvaluation {
                status: DigestStatus::Changed,
                changed_at: Some(OBSERVED_AT.to_string()),
                record: None,
            }
        );
    }

    #[test]
    fn evaluate_change_already_running_new_build_is_unchanged() {
        let last = observation("sha256:old", None, Some("sha256:old"));

        assert_eq!(
            evaluate_digest(Some("sha256:new"), Some("sha256:new"), Some(&last), NOW),
            DigestEvaluation {
                status: DigestStatus::Unchanged,
                changed_at: Some(NOW.to_string()),
                record: Some(DigestRecord::Change {
                    previous: "sha256:old".to_string(),
                }),
            }
        );
    }

    #[tokio::test]
    async fn check_is_skipped_when_disabled() {
        let mut workload = check_workload(Some("sometimes"), None);
        let mut cache = guarded_cache(&workload);

        let change = check_digest(&mut workload, false, &mut cache).await;

        assert!(change.is_none());
        assert_cleared_digest_fields(&workload);
        assert_eq!(workload.error, None);
    }

    #[tokio::test]
    async fn check_is_skipped_when_policy_is_off() {
        let mut workload = check_workload(Some("off"), Some("tag scan failed"));
        let mut cache = guarded_cache(&workload);

        let change = check_digest(&mut workload, true, &mut cache).await;

        assert!(change.is_none());
        assert_cleared_digest_fields(&workload);
        assert_eq!(workload.error.as_deref(), Some("tag scan failed"));
    }

    #[tokio::test]
    async fn check_reports_invalid_policy_in_empty_error() {
        let mut workload = check_workload(Some("sometimes"), None);
        let mut cache = guarded_cache(&workload);

        let change = check_digest(&mut workload, true, &mut cache).await;

        assert!(change.is_none());
        assert_cleared_digest_fields(&workload);
        assert_eq!(
            workload.error.as_deref(),
            Some("Invalid slackwatch.digest value 'sometimes': expected notify or off")
        );
    }

    #[tokio::test]
    async fn check_keeps_existing_error_on_invalid_policy() {
        let mut workload = check_workload(Some("sometimes"), Some("tag scan failed"));
        let mut cache = guarded_cache(&workload);

        let change = check_digest(&mut workload, true, &mut cache).await;

        assert!(change.is_none());
        assert_cleared_digest_fields(&workload);
        assert_eq!(workload.error.as_deref(), Some("tag scan failed"));
    }
}
