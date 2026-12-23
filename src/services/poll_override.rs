//! Per-workload polling overrides: limits, request validation, expiry and
//! choosing and running the due polls.

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::config::{Settings, DEFAULT_REGISTRY_MAX_PAGES};
use crate::database::client;
use crate::models::PollOverride;
use crate::services::refresh::RefreshState;
use crate::services::workloads::poll_single_workload;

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

/// `system.poll_overrides_enabled`, or `true` when the settings cannot be
/// loaded, so a broken config file behaves like the other switches.
pub fn poll_overrides_enabled() -> bool {
    match Settings::new() {
        Ok(settings) => settings.system.poll_overrides_enabled,
        Err(e) => {
            log::warn!(
                "Failed to load settings; using default poll_overrides_enabled: {}",
                e
            );
            true
        }
    }
}

/// The overrides due at `now`, most overdue first. Empty while a full scan
/// runs (R5.3). An expired override is never due (R4.4).
pub fn due_overrides(
    overrides: &[PollOverride],
    now: DateTime<Utc>,
    full_scan_running: bool,
) -> Vec<PollOverride> {
    if full_scan_running {
        return Vec::new();
    }
    let mut due: Vec<(Option<DateTime<Utc>>, PollOverride)> = overrides
        .iter()
        .filter(|o| !is_expired(o, now))
        .filter_map(|o| {
            let minutes = o
                .interval_minutes
                .clamp(MIN_INTERVAL_MINUTES, MAX_INTERVAL_MINUTES);
            let last = o
                .last_polled_at
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|t| t.with_timezone(&Utc));
            match last {
                None => Some((None, o.clone())),
                Some(last) => {
                    let due_at = last + chrono::Duration::minutes(i64::from(minutes));
                    (due_at <= now).then(|| (Some(due_at), o.clone()))
                }
            }
        })
        .collect();
    due.sort_by(|(a_at, a), (b_at, b)| {
        a_at.cmp(b_at)
            .then_with(|| a.namespace.cmp(&b.namespace))
            .then_with(|| a.name.cmp(&b.name))
    });
    due.into_iter().map(|(_, o)| o).collect()
}

/// Run `poll` for each override in turn, each in its own task so a panic
/// cannot stop the poller (R5.4). Before each poll, stop if `should_stop`
/// says a full scan has started. After each poll, call `record` with the
/// override and its error, or `None` on success.
pub(crate) async fn run_due<P, Fut, S, R>(
    due: Vec<PollOverride>,
    poll: P,
    should_stop: S,
    mut record: R,
) where
    P: Fn(PollOverride) -> Fut,
    Fut: std::future::Future<Output = Result<(), String>> + Send + 'static,
    S: Fn() -> bool,
    R: FnMut(&PollOverride, Option<String>),
{
    for o in due {
        if should_stop() {
            return;
        }
        log::info!(
            "Polling {}/{} (every {} min)",
            o.namespace,
            o.name,
            o.interval_minutes
        );
        let err = match tokio::spawn(poll(o.clone())).await {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e),
            Err(_) => Some("poll panicked".to_string()),
        };
        if let Some(e) = &err {
            log::warn!("Poll of {}/{} failed: {}", o.namespace, o.name, e);
        }
        record(&o, err);
    }
}

/// The per-image tag page budget, or the default when settings cannot load.
fn registry_max_pages() -> usize {
    match Settings::new() {
        Ok(settings) => settings.system.registry_max_pages,
        Err(e) => {
            log::warn!("Failed to load settings; using default registry_max_pages: {}", e);
            DEFAULT_REGISTRY_MAX_PAGES
        }
    }
}

/// One poller tick. Never panics; every failure is logged.
async fn poll_tick() {
    let now = Utc::now();
    let overrides = match client::list_poll_overrides() {
        Ok(list) => list,
        Err(e) => {
            log::error!("Could not read polling overrides: {}", e);
            return;
        }
    };

    // Expiry runs whatever the switch says (R4.6).
    for o in expired_overrides(&overrides, now) {
        let Some(expires_at) = o.expires_at.as_deref() else {
            continue;
        };
        match client::delete_expired_poll_override(&o.name, &o.namespace, expires_at) {
            Ok(true) => log::info!(
                "Polling override for {}/{} expired; back to the default schedule",
                o.namespace,
                o.name
            ),
            Ok(false) => {}
            Err(e) => log::error!(
                "Could not remove expired polling override for {}/{}: {}",
                o.namespace,
                o.name,
                e
            ),
        }
    }

    if !poll_overrides_enabled() {
        return;
    }

    let due = due_overrides(&overrides, now, RefreshState::global().status().running);
    if due.is_empty() {
        return;
    }

    let max_pages = registry_max_pages();
    run_due(
        due,
        move |o: PollOverride| async move {
            poll_single_workload(&o.name, &o.namespace, max_pages).await
        },
        || RefreshState::global().status().running,
        |o: &PollOverride, error: Option<String>| {
            // The finish time is read after the poll (R5.2).
            let finished = Utc::now().to_rfc3339();
            if let Err(e) =
                client::mark_poll_override_polled(&o.name, &o.namespace, &finished, error.as_deref())
            {
                log::error!(
                    "Could not record poll of {}/{}: {}",
                    o.namespace,
                    o.name,
                    e
                );
            }
        },
    )
    .await;
}

/// Runs forever, one `poll_tick` every `POLL_TICK`. Spawned by `main`.
pub async fn run_poll_overrides() {
    log::info!("Polling override loop started");
    let mut interval = tokio::time::interval(POLL_TICK);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick fires at once; wait one POLL_TICK before the first poll.
    interval.tick().await;
    loop {
        interval.tick().await;
        poll_tick().await;
    }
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

    fn polled(name: &str, namespace: &str, interval: u32, last: Option<&str>) -> PollOverride {
        PollOverride {
            interval_minutes: interval,
            last_polled_at: last.map(str::to_string),
            ..ov(name, namespace, None)
        }
    }

    fn names(overrides: &[PollOverride]) -> Vec<String> {
        overrides.iter().map(|o| o.name.clone()).collect()
    }

    #[test]
    fn due_when_never_polled() {
        let now = at("2026-04-01T08:00:00Z");
        let due = due_overrides(&[polled("fresh-app", "fresh-ns", 5, None)], now, false);
        assert_eq!(names(&due), vec!["fresh-app"]);
    }

    #[test]
    fn due_one_interval_after_last_poll() {
        let last = Some("2026-04-01T08:00:00+00:00");
        let o = [polled("tick-app", "tick-ns", 10, last)];
        assert!(due_overrides(&o, at("2026-04-01T08:09:59Z"), false).is_empty());
        assert_eq!(names(&due_overrides(&o, at("2026-04-01T08:10:00Z"), false)), vec!["tick-app"]);
        assert_eq!(names(&due_overrides(&o, at("2026-04-01T08:30:00Z"), false)), vec!["tick-app"]);
    }

    #[test]
    fn expired_override_is_not_due() {
        let now = at("2026-04-01T08:00:00Z");
        let o = PollOverride {
            expires_at: Some("2026-04-01T07:00:00+00:00".to_string()),
            ..polled("gone-app", "gone-ns", 5, None)
        };
        let junk = PollOverride {
            expires_at: Some("not a time".to_string()),
            ..polled("junk-app", "junk-ns", 5, None)
        };
        assert!(due_overrides(&[o, junk], now, false).is_empty());
    }

    #[test]
    fn nothing_due_while_full_scan_runs() {
        let now = at("2026-04-01T08:00:00Z");
        let o = [polled("busy-app", "busy-ns", 5, None)];
        assert!(due_overrides(&o, now, true).is_empty());
        assert_eq!(names(&due_overrides(&o, now, false)), vec!["busy-app"]);
    }

    #[test]
    fn due_order_is_most_overdue_first() {
        let now = at("2026-04-01T12:00:00Z");
        let overrides = vec![
            polled("recent-app", "b-ns", 5, Some("2026-04-01T11:50:00+00:00")),
            polled("old-app", "z-ns", 5, Some("2026-04-01T09:00:00+00:00")),
            polled("never-b", "b-ns", 5, None),
            polled("never-a", "b-ns", 5, None),
            polled("never-z", "a-ns", 5, None),
            polled("tie-b", "c-ns", 5, Some("2026-04-01T10:00:00+00:00")),
            polled("tie-a", "c-ns", 5, Some("2026-04-01T10:00:00+00:00")),
            polled("not-due", "a-ns", 60, Some("2026-04-01T11:30:00+00:00")),
        ];
        assert_eq!(
            names(&due_overrides(&overrides, now, false)),
            vec!["never-z", "never-a", "never-b", "old-app", "tie-a", "tie-b", "recent-app"]
        );
    }

    #[test]
    fn unparseable_last_poll_counts_as_never_polled() {
        let now = at("2026-04-01T12:00:00Z");
        let overrides = vec![
            polled("old-app", "a-ns", 5, Some("2026-04-01T09:00:00+00:00")),
            polled("bad-app", "z-ns", 5, Some("yesterday")),
            polled("empty-app", "z-ns", 5, Some("")),
        ];
        assert_eq!(
            names(&due_overrides(&overrides, now, false)),
            vec!["bad-app", "empty-app", "old-app"]
        );
    }

    #[test]
    fn stored_interval_is_clamped() {
        let last = Some("2026-04-01T08:00:00+00:00");
        // 0 minutes is read as 1: not due at the last poll, due one minute later.
        let zero = [polled("zero-app", "zero-ns", 0, last)];
        assert!(due_overrides(&zero, at("2026-04-01T08:00:59Z"), false).is_empty());
        assert_eq!(names(&due_overrides(&zero, at("2026-04-01T08:01:00Z"), false)), vec!["zero-app"]);
        // A huge interval is read as 1440 minutes, so it still polls daily.
        let huge = [polled("huge-app", "huge-ns", u32::MAX, last)];
        assert!(due_overrides(&huge, at("2026-04-02T07:59:59Z"), false).is_empty());
        assert_eq!(names(&due_overrides(&huge, at("2026-04-02T08:00:00Z"), false)), vec!["huge-app"]);
    }

    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    fn run_list() -> Vec<PollOverride> {
        vec![
            polled("first-app", "run-ns", 5, None),
            polled("second-app", "run-ns", 5, None),
            polled("third-app", "run-ns", 5, None),
        ]
    }

    #[tokio::test]
    async fn run_due_polls_in_order_and_records_each() {
        let polls = Arc::new(Mutex::new(Vec::new()));
        let seen = polls.clone();
        let mut records = Vec::new();
        run_due(
            run_list(),
            move |o: PollOverride| {
                seen.lock().unwrap().push(o.name.clone());
                async { Ok(()) }
            },
            || false,
            |o: &PollOverride, err| records.push((o.name.clone(), err)),
        )
        .await;
        assert_eq!(*polls.lock().unwrap(), vec!["first-app", "second-app", "third-app"]);
        assert_eq!(
            records,
            vec![
                ("first-app".to_string(), None),
                ("second-app".to_string(), None),
                ("third-app".to_string(), None),
            ]
        );
    }

    #[tokio::test]
    async fn run_due_records_errors_and_keeps_going() {
        let mut records = Vec::new();
        run_due(
            run_list(),
            |o: PollOverride| async move {
                if o.name == "second-app" {
                    Err("registry said no".to_string())
                } else {
                    Ok(())
                }
            },
            || false,
            |o: &PollOverride, err| records.push((o.name.clone(), err)),
        )
        .await;
        assert_eq!(
            records,
            vec![
                ("first-app".to_string(), None),
                ("second-app".to_string(), Some("registry said no".to_string())),
                ("third-app".to_string(), None),
            ]
        );
    }

    #[tokio::test]
    async fn run_due_turns_a_panic_into_an_error() {
        let mut records = Vec::new();
        run_due(
            run_list(),
            |o: PollOverride| async move {
                if o.name == "first-app" {
                    panic!("fake store_scan failure");
                }
                Ok(())
            },
            || false,
            |o: &PollOverride, err| records.push((o.name.clone(), err)),
        )
        .await;
        assert_eq!(
            records,
            vec![
                ("first-app".to_string(), Some("poll panicked".to_string())),
                ("second-app".to_string(), None),
                ("third-app".to_string(), None),
            ]
        );
    }

    #[tokio::test]
    async fn run_due_stops_when_a_full_scan_starts() {
        let scan_running = Arc::new(AtomicBool::new(false));
        let starter = scan_running.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let mut records = Vec::new();
        run_due(
            run_list(),
            move |_o: PollOverride| {
                // A full scan starts while the first poll runs.
                starter.store(true, Ordering::SeqCst);
                counted.fetch_add(1, Ordering::SeqCst);
                async { Ok(()) }
            },
            || scan_running.load(Ordering::SeqCst),
            |o: &PollOverride, err| records.push((o.name.clone(), err)),
        )
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(records, vec![("first-app".to_string(), None)]);

        // Already running before the first poll: nothing runs or is recorded.
        let mut none: Vec<String> = Vec::new();
        run_due(
            run_list(),
            |_o: PollOverride| async { Ok(()) },
            || true,
            |o: &PollOverride, _err| none.push(o.name.clone()),
        )
        .await;
        assert!(none.is_empty());
    }
}
