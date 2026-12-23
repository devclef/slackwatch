//! Per-workload polling overrides: limits, request validation and expiry.

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::models::PollOverride;

pub const MIN_INTERVAL_MINUTES: u32 = 1;
pub const MAX_INTERVAL_MINUTES: u32 = 1440;
pub const MIN_EXPIRY_HOURS: u32 = 1;
pub const MAX_EXPIRY_HOURS: u32 = 720;
/// Expiry of an override saved without `expires_in_hours`.
pub const DEFAULT_EXPIRY_HOURS: u32 = 12;
/// How often the poller looks for due and expired overrides.
pub const POLL_TICK: std::time::Duration = std::time::Duration::from_secs(15);

/// Whether `value` can be a Kubernetes namespace or container name: 1 to 253
/// characters of `a-z`, `0-9`, `-` and `.`, starting and ending with a letter
/// or digit.
pub fn valid_k8s_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    let alnum = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    match (bytes.first(), bytes.last()) {
        (Some(first), Some(last)) => {
            bytes.len() <= 253
                && alnum(first)
                && alnum(last)
                && bytes.iter().all(|b| alnum(b) || *b == b'-' || *b == b'.')
        }
        _ => false,
    }
}

/// A validated PUT body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OverrideRequest {
    pub interval_minutes: u32,
    /// `None` for no expiry.
    pub expires_in_hours: Option<u32>,
}

/// Read a body like `{"interval_minutes": 5, "expires_in_hours": 12}`.
pub fn parse_override_request(body: &[u8]) -> Result<OverrideRequest, String> {
    let value: Value = serde_json::from_slice(body).map_err(|_| not_json())?;
    let map = value.as_object().ok_or_else(not_json)?;

    let interval = map
        .get("interval_minutes")
        .and_then(Value::as_u64)
        .ok_or_else(|| "interval_minutes must be a whole number of minutes".to_string())?;
    let interval_minutes = in_range(interval, MIN_INTERVAL_MINUTES, MAX_INTERVAL_MINUTES)
        .ok_or_else(|| {
            format!(
                "interval_minutes must be between {} and {}",
                MIN_INTERVAL_MINUTES, MAX_INTERVAL_MINUTES
            )
        })?;

    let expires_in_hours = match map.get("expires_in_hours") {
        None => Some(DEFAULT_EXPIRY_HOURS),
        Some(Value::Null) => None,
        Some(v) => {
            let hours = v.as_u64().ok_or_else(|| {
                "expires_in_hours must be a whole number of hours, or null for no expiry".to_string()
            })?;
            let hours = in_range(hours, MIN_EXPIRY_HOURS, MAX_EXPIRY_HOURS).ok_or_else(|| {
                format!(
                    "expires_in_hours must be between {} and {}, or null for no expiry",
                    MIN_EXPIRY_HOURS, MAX_EXPIRY_HOURS
                )
            })?;
            Some(hours)
        }
    };

    Ok(OverrideRequest {
        interval_minutes,
        expires_in_hours,
    })
}

fn not_json() -> String {
    "request body must be JSON like {\"interval_minutes\": 5, \"expires_in_hours\": 12}".to_string()
}

fn in_range(value: u64, min: u32, max: u32) -> Option<u32> {
    if value >= u64::from(min) && value <= u64::from(max) {
        u32::try_from(value).ok()
    } else {
        None
    }
}

/// The expiry time of an override saved at `now`, as RFC 3339; `None` for no expiry.
pub fn expires_at_for(now: DateTime<Utc>, expires_in_hours: Option<u32>) -> Option<String> {
    expires_in_hours.map(|h| (now + chrono::Duration::hours(i64::from(h))).to_rfc3339())
}

/// Whether `o` has expired at `now`. No expiry → `false`. An expiry that does
/// not parse as RFC 3339 → `true`, so a bad value ends polling rather than
/// keeping it forever. The boundary counts as expired.
pub fn is_expired(o: &PollOverride, now: DateTime<Utc>) -> bool {
    match &o.expires_at {
        None => false,
        Some(at) => match DateTime::parse_from_rfc3339(at) {
            Ok(at) => at.with_timezone(&Utc) <= now,
            Err(_) => true,
        },
    }
}

/// The overrides that have expired at `now`, in the input order.
pub fn expired_overrides(overrides: &[PollOverride], now: DateTime<Utc>) -> Vec<PollOverride> {
    overrides
        .iter()
        .filter(|o| is_expired(o, now))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn ov(name: &str, namespace: &str, expires_at: Option<&str>) -> PollOverride {
        PollOverride {
            name: name.to_string(),
            namespace: namespace.to_string(),
            interval_minutes: 5,
            expires_at: expires_at.map(str::to_string),
            created_at: "2026-01-01T00:00:00+00:00".to_string(),
            updated_at: "2026-01-01T00:00:00+00:00".to_string(),
            last_polled_at: None,
            last_error: None,
        }
    }

    fn parse(body: &str) -> Result<OverrideRequest, String> {
        parse_override_request(body.as_bytes())
    }

    #[test]
    fn k8s_names_are_validated() {
        for ok in ["app", "my-app.v2", "a", "0", &"a".repeat(253)] {
            assert!(valid_k8s_name(ok), "{ok} should be valid");
        }
        let too_long = "a".repeat(254);
        for bad in ["", "App", "-app", "app-", ".app", "app.", "a/b", "a%2Fb", "a b", "a_b", &too_long] {
            assert!(!valid_k8s_name(bad), "{bad} should be invalid");
        }
    }

    #[test]
    fn request_accepts_interval_and_expiry_in_range() {
        assert_eq!(
            parse(r#"{"interval_minutes": 5, "expires_in_hours": 12, "extra": true}"#),
            Ok(OverrideRequest { interval_minutes: 5, expires_in_hours: Some(12) })
        );
        assert_eq!(
            parse(r#"{"interval_minutes": 1, "expires_in_hours": 1}"#),
            Ok(OverrideRequest { interval_minutes: 1, expires_in_hours: Some(1) })
        );
        assert_eq!(
            parse(r#"{"interval_minutes": 1440, "expires_in_hours": 720}"#),
            Ok(OverrideRequest { interval_minutes: 1440, expires_in_hours: Some(720) })
        );
    }

    #[test]
    fn request_defaults_expiry_to_twelve_hours() {
        assert_eq!(
            parse(r#"{"interval_minutes": 30}"#),
            Ok(OverrideRequest { interval_minutes: 30, expires_in_hours: Some(DEFAULT_EXPIRY_HOURS) })
        );
        assert_eq!(DEFAULT_EXPIRY_HOURS, 12);
    }

    #[test]
    fn request_accepts_null_as_no_expiry() {
        assert_eq!(
            parse(r#"{"interval_minutes": 10, "expires_in_hours": null}"#),
            Ok(OverrideRequest { interval_minutes: 10, expires_in_hours: None })
        );
    }

    #[test]
    fn request_rejects_bad_interval() {
        let whole = Err("interval_minutes must be a whole number of minutes".to_string());
        for body in [
            r#"{}"#,
            r#"{"interval_minutes": null}"#,
            r#"{"interval_minutes": "5"}"#,
            r#"{"interval_minutes": -5}"#,
            r#"{"interval_minutes": 5.5}"#,
            r#"{"interval_minutes": 5.0}"#,
        ] {
            assert_eq!(parse(body), whole, "{body}");
        }
        let range = Err("interval_minutes must be between 1 and 1440".to_string());
        for body in [
            r#"{"interval_minutes": 0}"#,
            r#"{"interval_minutes": 1441}"#,
            r#"{"interval_minutes": 99999999999}"#,
        ] {
            assert_eq!(parse(body), range, "{body}");
        }
        // The interval is checked before the expiry.
        assert_eq!(parse(r#"{"interval_minutes": 0, "expires_in_hours": "x"}"#), range);
    }

    #[test]
    fn request_rejects_bad_expiry() {
        let whole = Err(
            "expires_in_hours must be a whole number of hours, or null for no expiry".to_string(),
        );
        for body in [
            r#"{"interval_minutes": 5, "expires_in_hours": "12"}"#,
            r#"{"interval_minutes": 5, "expires_in_hours": -1}"#,
            r#"{"interval_minutes": 5, "expires_in_hours": 1.5}"#,
            r#"{"interval_minutes": 5, "expires_in_hours": 2.0}"#,
        ] {
            assert_eq!(parse(body), whole, "{body}");
        }
        let range =
            Err("expires_in_hours must be between 1 and 720, or null for no expiry".to_string());
        for body in [
            r#"{"interval_minutes": 5, "expires_in_hours": 0}"#,
            r#"{"interval_minutes": 5, "expires_in_hours": 721}"#,
        ] {
            assert_eq!(parse(body), range, "{body}");
        }
    }

    #[test]
    fn request_rejects_non_json() {
        let err = Err(
            "request body must be JSON like {\"interval_minutes\": 5, \"expires_in_hours\": 12}"
                .to_string(),
        );
        for body in ["", "not json", "[1, 2]", "5", "null", r#""text""#] {
            assert_eq!(parse(body), err, "{body}");
        }
        assert_eq!(parse_override_request(&[0xff, 0xfe]), err);
    }

    #[test]
    fn expires_at_is_counted_from_now() {
        let now = at("2026-03-01T10:00:00Z");
        assert_eq!(
            expires_at_for(now, Some(12)),
            Some("2026-03-01T22:00:00+00:00".to_string())
        );
        assert_eq!(
            expires_at_for(now, Some(720)),
            Some("2026-03-31T10:00:00+00:00".to_string())
        );
        assert_eq!(expires_at_for(now, None), None);
    }

    #[test]
    fn override_without_expiry_never_expires() {
        let o = ov("never-app", "never-ns", None);
        assert!(!is_expired(&o, at("2026-03-01T10:00:00Z")));
        assert!(!is_expired(&o, at("2099-12-31T23:59:59Z")));
    }

    #[test]
    fn override_expires_at_its_time() {
        let o = ov("timed-app", "timed-ns", Some("2026-03-01T12:00:00+00:00"));
        assert!(!is_expired(&o, at("2026-03-01T11:59:59Z")));
        assert!(is_expired(&o, at("2026-03-01T12:00:00Z")));
        assert!(is_expired(&o, at("2026-03-01T12:00:01Z")));
        // An expiry in another offset is compared as the same instant.
        let offset = ov("offset-app", "offset-ns", Some("2026-03-01T14:00:00+02:00"));
        assert!(!is_expired(&offset, at("2026-03-01T11:59:59Z")));
        assert!(is_expired(&offset, at("2026-03-01T12:00:00Z")));
    }

    #[test]
    fn unparseable_expiry_counts_as_expired() {
        let now = at("2026-03-01T10:00:00Z");
        assert!(is_expired(&ov("bad-app", "bad-ns", Some("tomorrow")), now));
        assert!(is_expired(&ov("empty-app", "empty-ns", Some("")), now));
    }

    #[test]
    fn expired_overrides_are_listed() {
        let now = at("2026-03-01T12:00:00Z");
        let overrides = vec![
            ov("late-app", "late-ns", Some("2026-03-01T11:00:00+00:00")),
            ov("live-app", "live-ns", Some("2026-03-01T13:00:00+00:00")),
            ov("forever-app", "forever-ns", None),
            ov("junk-app", "junk-ns", Some("garbage")),
            ov("edge-app", "edge-ns", Some("2026-03-01T12:00:00+00:00")),
        ];
        let names: Vec<String> = expired_overrides(&overrides, now)
            .into_iter()
            .map(|o| o.name)
            .collect();
        assert_eq!(names, vec!["late-app", "junk-app", "edge-app"]);
        assert!(expired_overrides(&[], now).is_empty());
    }
}
