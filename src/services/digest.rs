use std::str::FromStr;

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

#[cfg(test)]
mod tests {
    use super::DigestPolicy;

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
}
