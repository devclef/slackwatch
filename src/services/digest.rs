use std::str::FromStr;

use crate::models::{DigestObservation, DigestStatus};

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

#[cfg(test)]
mod tests {
    use super::{evaluate_digest, DigestEvaluation, DigestPolicy, DigestRecord};
    use crate::models::{DigestObservation, DigestStatus};

    const NOW: &str = "2026-12-21T12:34:56Z";
    const OBSERVED_AT: &str = "2026-12-20T01:02:03Z";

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
}
