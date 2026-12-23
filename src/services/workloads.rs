use crate::config::Settings;
use crate::database;
use crate::database::client::get_latest_scan_id;
use crate::kubernetes::client::{find_enabled_workloads, find_specific_workload};
use crate::models::{DigestChange, UpdateStatus, Workload};
use crate::notifications::ntfy::{send_batch_notification, send_digest_notification};
use crate::repocheck::{get_tags_for_image, repository_key};
use crate::services::auto_upgrade::{
    apply_auto_upgrade, apply_digest_upgrade, select_auto_upgrade_target, AutoUpgradeOutcome, AutoUpgradePolicy,
};
use crate::services::digest::{check_digest, digest_upgrade_target, DigestCache};
use crate::services::refresh::{start_full_scan, RefreshState, RefreshStatus};
use regex::Regex;
use std::collections::HashMap;
use semver::Version;

pub async fn update_single_workload(current_workload: Workload, max_pages: usize) -> Result<(), String> {
    let workload = find_specific_workload(
        &current_workload.name.clone(),
        &current_workload.namespace.clone(),
    )
    .await
    .map_err(|e| e.to_string())?;
    scan_found_workload(workload, max_pages, UpdateNotice::All).await
}

/// Scan one workload for an override poll. Only an update that is new since
/// the last stored scan of this workload is sent as "Update Available".
pub async fn poll_single_workload(name: &str, namespace: &str, max_pages: usize) -> Result<(), String> {
    let previous = database::client::last_stored_workload(name, namespace)
        .map_err(|e| format!("could not read the last scan of {namespace}/{name}: {e}"))?;
    let workload = find_specific_workload(name, namespace)
        .await
        .map_err(|e| e.to_string())?;
    scan_found_workload(workload, max_pages, UpdateNotice::NewSince(previous.map(Box::new))).await
}

/// Scan, store and finish one workload already found in the cluster.
async fn scan_found_workload(workload: Workload, max_pages: usize, notice: UpdateNotice) -> Result<(), String> {
    log::info!("Found workload: {:?}", workload);
    let scan_id = get_latest_scan_id().unwrap_or(0) + 1;
    let enabled = digest_check_enabled();
    let mut digest_cache = DigestCache::new();
    // Fetch tags once: scan_workload does the full fetch and comparison.
    // (Previously the tags were fetched a second time here via
    // find_latest_tag_for_image, which doubled registry rate-limit usage.)
    let mut result = scan_or_error(&workload, max_pages).await;
    let mut digest_changes = Vec::new();
    if let Some(change) = check_digest(&mut result.workload, enabled, &mut digest_cache).await {
        digest_changes.push(change);
    }
    store_scan(&result.workload, scan_id)?;
    finish_scan(vec![result], digest_changes, &notice).await;
    Ok(())
}

/// Starts a full scan of all watched workloads in the background, unless
/// one is already running. See [`start_full_scan`].
pub fn start_full_refresh(state: &RefreshState, max_pages: usize) -> (bool, RefreshStatus) {
    let progress = state.clone();
    start_full_scan(state, move || async move {
        fetch_and_update_all_watched(max_pages, &progress)
            .await
            .map_err(|e| anyhow::anyhow!(e))
    })
}

pub async fn fetch_and_update_all_watched(
    max_pages: usize,
    progress: &RefreshState,
) -> Result<(), String> {
    let workloads = find_enabled_workloads().await.map_err(|e| e.to_string())?;
    log::info!("Found {} workloads", workloads.len());
    progress.set_total(workloads.len());

    let scan_id = get_latest_scan_id().unwrap_or(0) + 1;
    let mut results: Vec<ScanResult> = Vec::new();
    let mut digest_changes: Vec<DigestChange> = Vec::new();

    let mut tag_cache = TagCache::new();
    let enabled = digest_check_enabled();
    let mut digest_cache = DigestCache::new();

    for workload in workloads {
        let scanned = scan_workload_cached(&workload, max_pages, &mut tag_cache).await;
        let mut result = result_or_error(&workload, scanned);
        if let Some(change) =
            check_digest(&mut result.workload, enabled, &mut digest_cache).await
        {
            digest_changes.push(change);
        }
        store_scan(&result.workload, scan_id)?;
        progress.inc_scanned();
        results.push(result);
    }

    finish_scan(results, digest_changes, &UpdateNotice::All).await;
    Ok(())
}

/// Load the global digest-check switch, falling back to the built-in
/// default so a broken config file never blocks a scan.
fn digest_check_enabled() -> bool {
    match Settings::new() {
        Ok(settings) => settings.system.digest_check_enabled,
        Err(e) => {
            log::warn!(
                "Failed to load settings; using default digest_check_enabled: {}",
                e
            );
            true
        }
    }
}

/// Outcome of scanning one workload against its registry.
pub struct ScanResult {
    pub workload: Workload,
    /// Tag the workload's `slackwatch.autoupgrade` policy allows moving to,
    /// if any.
    pub auto_upgrade_target: Option<String>,
}

/// Scan a workload, turning a scan failure into a workload carrying the
/// error so it is still stored and shown.
async fn scan_or_error(workload: &Workload, max_pages: usize) -> ScanResult {
    result_or_error(workload, scan_workload(workload, max_pages).await)
}

fn result_or_error(workload: &Workload, scanned: Result<ScanResult, String>) -> ScanResult {
    match scanned {
        Ok(result) => result,
        Err(e) => {
            log::error!("Scan error for workload {}: {}", workload.name, e);
            ScanResult {
                workload: Workload {
                    name: workload.name.clone(),
                    exclude_pattern: workload.exclude_pattern.clone(),
                    git_ops_repo: workload.git_ops_repo.clone(),
                    include_pattern: workload.include_pattern.clone(),
                    namespace: workload.namespace.clone(),
                    current_version: workload.current_version.clone(),
                    image: workload.image.clone(),
                    update_available: UpdateStatus::NotAvailable,
                    last_scanned: workload.last_scanned.clone(),
                    latest_version: String::new(),
                    git_directory: workload.git_directory.clone(),
                    scan_exhausted: "False".to_string(),
                    error: Some(e.to_string()),
                    auto_upgrade: workload.auto_upgrade.clone(),
                    running_digest: workload.running_digest.clone(),
                    registry_digest: workload.registry_digest.clone(),
                    digest_status: workload.digest_status,
                    digest_changed_at: workload.digest_changed_at.clone(),
                    digest_policy: workload.digest_policy.clone(),
                },
                auto_upgrade_target: None,
            }
        }
    }
}

fn store_scan(workload: &Workload, scan_id: i32) -> Result<(), String> {
    let workload = workload.clone();
    std::thread::spawn(move || database::client::insert_workload(&workload, scan_id))
        .join()
        .map_err(|_| "Thread error".to_string())?
        .expect("TODO: panic message");
    Ok(())
}

/// Apply any auto-upgrades, then send the batch "Update Available"
/// notification. A workload auto-upgraded to its latest version is left out
/// of the notification (the commit notification already covers it); one
/// auto-upgraded to an older-than-latest version stays in, so the user can
/// still take the bigger jump manually.
///
/// A workload without a version target may instead be pinned to a rebuilt
/// image (`slackwatch.digest: upgrade`).
///
/// `notice` picks which "Update Available" entries are sent.
async fn finish_scan(results: Vec<ScanResult>, digest_changes: Vec<DigestChange>, notice: &UpdateNotice) {
    let mut updates_available: Vec<Workload> = Vec::new();
    let mut upgraded: Vec<(String, String, String)> = Vec::new();

    for result in results {
        let workload = result.workload;
        if let Some(target) = result.auto_upgrade_target {
            let outcome = apply_auto_upgrade(&workload, &target).await;
            let handled = matches!(
                outcome,
                AutoUpgradeOutcome::Applied | AutoUpgradeOutcome::AlreadyApplied
            );
            if handled && target == workload.latest_version {
                continue;
            }
        } else if let Some(digest) = digest_upgrade_target(&workload) {
            if apply_digest_upgrade(&workload, &digest).await == AutoUpgradeOutcome::Applied {
                upgraded.push((
                    workload.name.clone(),
                    workload.namespace.clone(),
                    workload.image.clone(),
                ));
            }
        }
        if workload.update_available == UpdateStatus::Available && notice.includes(&workload) {
            updates_available.push(workload);
        }
    }

    // Send batch notification if there are updates
    if !updates_available.is_empty() {
        send_batch_notification(&updates_available)
            .await
            .unwrap_or_else(|e| log::error!("Error sending batch notification: {}", e));
    }

    let digest_changes = without_upgraded(digest_changes, &upgraded);
    if !digest_changes.is_empty() {
        send_digest_notification(&digest_changes)
            .await
            .unwrap_or_else(|e| log::error!("Error sending digest notification: {}", e));
    }
}

/// Which "Update Available" entries a scan sends.
pub(crate) enum UpdateNotice {
    /// Every workload with an update: full scans, Refresh, ntfy re-scans.
    All,
    /// Only an update that is new since this stored scan of the same workload.
    /// Used for the one-workload override poll.
    /// The stored workload is boxed to keep the enum small.
    NewSince(Option<Box<Workload>>),
}

impl UpdateNotice {
    fn includes(&self, workload: &Workload) -> bool {
        match self {
            UpdateNotice::All => true,
            UpdateNotice::NewSince(previous) => is_new_update(workload, previous.as_deref()),
        }
    }
}

/// Whether `current` has an update the user was not told about by the scan
/// stored before it (R6.1).
pub(crate) fn is_new_update(current: &Workload, previous: Option<&Workload>) -> bool {
    if current.update_available != UpdateStatus::Available {
        return false;
    }
    match previous {
        None => true,
        Some(previous) => {
            previous.update_available != UpdateStatus::Available
                || previous.latest_version != current.latest_version
        }
    }
}

/// The changes not covered by a commit made in this scan. `upgraded` holds the
/// name, namespace and image of each workload that was committed.
fn without_upgraded(
    changes: Vec<DigestChange>,
    upgraded: &[(String, String, String)],
) -> Vec<DigestChange> {
    changes
        .into_iter()
        .filter(|change| {
            !upgraded.iter().any(|(name, namespace, image)| {
                *name == change.name && *namespace == change.namespace && *image == change.image
            })
        })
        .collect()
}

pub async fn test_call() {
    let workloads = find_enabled_workloads().await.unwrap();
    for workload in workloads.iter().take(1) {
        //let workload = workload.clone();
        let workload = parse_tags(workload, crate::config::DEFAULT_REGISTRY_MAX_PAGES).await.unwrap();
        log::info!("Workload: {:?}", workload)
    }
}

/// Parse a Docker tag as a version.
///
/// Docker tags are not required to be strict SemVer and some registries
/// publish short `major.minor` tags such as `12.1` (Jellyfin), which
/// `semver::Version::parse` rejects. An optional leading `version-`
/// (Firefly III publishes `version-6.7.8`) or a single `v`/`V` — only
/// when a digit follows, so `version-…` is not mangled by the `v` strip
/// — is removed, and the leading `major[.minor][.patch]` is normalized
/// to a full `major.minor.patch` (missing components default to zero),
/// so `12.1` compares as `12.1.0`. To keep arbitrary build tags out of
/// the comparison, tags must start with a digit (after stripping the
/// prefix) and have at least two components (bare numbers such as
/// `9443289` are build/PR numbers, not versions), and short `major.minor`
/// tags must be purely numeric; pre-release/build metadata is only
/// accepted on full `major.minor.patch` tags (`12.1.0-beta`). Anything
/// else (`unstable`, `sha-e959062`, `42-bound-74a3ef0`, `9443289`,
/// `video-player-1.2.3`) returns `None`.
pub(crate) fn parse_version_loose(tag: &str) -> Option<Version> {
    // Strip a leading version marker: a full `version-` prefix (Firefly
    // III), then a single `v`/`V` — but only when a digit follows, so
    // e.g. `version-6.7.8` is not mangled into `ersion-6.7.8` by the
    // `v` strip.
    let trimmed = tag.strip_prefix("version-").unwrap_or(tag);
    let trimmed = trimmed
        .strip_prefix('v')
        .filter(|t| t.starts_with(|c: char| c.is_ascii_digit()))
        .or_else(|| {
            trimmed
                .strip_prefix('V')
                .filter(|t| t.starts_with(|c: char| c.is_ascii_digit()))
        })
        .unwrap_or(trimmed);
    if !trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }

    // Split the leading numeric core (digits and dots) from any suffix.
    let core_end = trimmed
        .char_indices()
        .find(|(_, c)| !c.is_ascii_digit() && *c != '.')
        .map(|(i, _)| i)
        .unwrap_or(trimmed.len());
    let (core, suffix) = trimmed.split_at(core_end);

    let components: Vec<&str> = core.split('.').filter(|c| !c.is_empty()).collect();
    if components.len() < 2
        || components.len() > 3
        || components
            .iter()
            .any(|c| !c.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }

    // Short tags must be purely numeric; suffixes (pre-release/build)
    // are only meaningful on full major.minor.patch versions.
    if components.len() < 3 && !suffix.is_empty() {
        return None;
    }

    let mut normalized = String::new();
    for (i, component) in components.iter().enumerate() {
        if i > 0 {
            normalized.push('.');
        }
        normalized.push_str(component);
    }
    while normalized.split('.').count() < 3 {
        normalized.push_str(".0");
    }

    Version::parse(&format!("{normalized}{suffix}")).ok()
}

/// Returns the highest-version tag that is strictly newer than
/// `current_version`. Tags that cannot be parsed as a version are
/// skipped.
fn find_latest_update(current_version: &str, tags: &[String]) -> Option<String> {
    let current = parse_version_loose(current_version).unwrap_or(Version::new(0, 0, 0));
    let mut latest: Option<Version> = None;
    let mut latest_tag: Option<String> = None;

    for tag in tags {
        let Some(tag_version) = parse_version_loose(tag) else {
            log::debug!("Skipping tag {}: not a valid SemVer", tag);
            continue;
        };
        if tag_version > current && latest.as_ref().is_none_or(|l| tag_version > *l) {
            match &latest_tag {
                Some(prev) => {
                    log::info!("Tag {} is newer than current latest_version {}", tag, prev)
                }
                None => log::info!("latest_version is empty - setting to tag {}", tag),
            }
            latest = Some(tag_version);
            latest_tag = Some(tag.clone());
        }
    }

    latest_tag
}

pub async fn parse_tags(workload: &Workload, max_pages: usize) -> Result<Workload, String> {
    scan_workload(workload, max_pages).await.map(|r| r.workload)
}

pub async fn scan_workload(workload: &Workload, max_pages: usize) -> Result<ScanResult, String> {
    let (tags, exhausted) = get_tags_for_image(&workload.image, max_pages).await.map_err(|e| e.to_string())?;
    evaluate_tags(workload, tags, exhausted)
}

/// Tag lists fetched during one full scan, keyed by repository, so an
/// image shared by several workloads is fetched from its registry once.
type TagCache = HashMap<String, Result<(Vec<String>, bool), String>>;

/// Like [`scan_workload`], but reuses the tag list (or fetch error) of a
/// repository already seen in this scan.
async fn scan_workload_cached(
    workload: &Workload,
    max_pages: usize,
    cache: &mut TagCache,
) -> Result<ScanResult, String> {
    let key = repository_key(&workload.image);
    let fetched = match cache.get(&key) {
        Some(hit) => {
            log::info!("Reusing tags already fetched for {} in this scan", key);
            hit.clone()
        }
        None => {
            let fetched = get_tags_for_image(&workload.image, max_pages).await.map_err(|e| e.to_string());
            cache.insert(key, fetched.clone());
            fetched
        }
    };
    let (tags, exhausted) = fetched?;
    evaluate_tags(workload, tags, exhausted)
}

/// Compare a workload against its repository's tag list.
fn evaluate_tags(workload: &Workload, mut tags: Vec<String>, exhausted: bool) -> Result<ScanResult, String> {
    tags.sort();

    // Validate and compile include patterns, capturing errors
    let include_patterns: Result<Vec<Regex>, String> = workload
        .include_pattern
        .as_ref()
        .map(|pattern_str| {
            pattern_str
                .split(",")
                .map(|pattern| {
                    Regex::new(pattern).map_err(|e| format!("Invalid include pattern '{}': {}", pattern, e))
                })
                .collect()
        })
        .unwrap_or(Ok(Vec::new()));

    let include_patterns = include_patterns?;
    if !include_patterns.is_empty() {
        log::info!("Include pattern defined, using only include");
        log::info!("Include pattern: {:?}", workload.include_pattern);

        tags.retain(|tag| include_patterns.iter().any(|regex| regex.is_match(tag)));

        log::info!("Filtered tags: {:?}", tags);
    }

    // Validate and compile exclude patterns, capturing errors
    let exclude_patterns: Result<Vec<Regex>, String> = workload
        .exclude_pattern
        .as_ref()
        .map(|pattern_str| {
            pattern_str
                .split(",")
                .map(|pattern| {
                    Regex::new(pattern).map_err(|e| format!("Invalid exclude pattern '{}': {}", pattern, e))
                })
                .collect()
        })
        .unwrap_or(Ok(Vec::new()));

    let exclude_patterns = exclude_patterns?;
    if !exclude_patterns.is_empty() {
        log::info!("Exclude pattern defined, using only exclude");
        log::info!("Exclude pattern: {:?}", workload.exclude_pattern);

        tags.retain(|tag| exclude_patterns.iter().all(|regex| !regex.is_match(tag)));

        log::info!("Filtered tags: {:?}", tags);
    }
    // Perform SemVer comparison with each tag:
    let latest_version = find_latest_update(&workload.current_version, &tags).unwrap_or_default();
    // An invalid policy must not hide the scan result, so it is surfaced
    // as the workload error and auto-upgrade is skipped.
    let (auto_upgrade_target, policy_error) =
        match AutoUpgradePolicy::from_annotation(workload.auto_upgrade.as_deref()) {
            Ok(policy) => (
                select_auto_upgrade_target(&workload.current_version, &tags, policy),
                None,
            ),
            Err(e) => {
                log::warn!("Workload {}: {}", workload.name, e);
                (None, Some(e))
            }
        };
    if let Some(target) = &auto_upgrade_target {
        log::info!(
            "Auto-upgrade target for {} ({:?} policy): {}",
            workload.image,
            workload.auto_upgrade,
            target
        );
    }
    let update_available = if latest_version.is_empty() {
        UpdateStatus::NotAvailable
    } else {
        log::info!("Latest version for {}: {}", workload.image, latest_version);
        UpdateStatus::Available
    };
let workload = Workload {
         name: workload.name.clone(),
         exclude_pattern: workload.exclude_pattern.clone(),
         git_ops_repo: workload.git_ops_repo.clone(),
         include_pattern: workload.include_pattern.clone(),
         namespace: workload.namespace.clone(),
         current_version: workload.current_version.clone(),
         image: workload.image.clone(),
         update_available,
         last_scanned: workload.last_scanned.clone(),
         latest_version: latest_version.clone(),
         git_directory: workload.git_directory.clone(),
         scan_exhausted: exhausted.to_string(),
         error: policy_error,
         auto_upgrade: workload.auto_upgrade.clone(),
         running_digest: workload.running_digest.clone(),
         registry_digest: workload.registry_digest.clone(),
         digest_status: workload.digest_status,
         digest_changed_at: workload.digest_changed_at.clone(),
         digest_policy: workload.digest_policy.clone(),
     };
    Ok(ScanResult {
        workload,
        auto_upgrade_target,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_upgraded_drops_only_committed_changes() {
        let change = |name: &str, namespace: &str, image: &str| DigestChange {
            name: name.to_string(),
            namespace: namespace.to_string(),
            image: image.to_string(),
            previous: "sha256:old".to_string(),
            current: "sha256:new".to_string(),
            running: crate::models::RunningState::OnOldBuild,
        };
        let kept = vec![
            change("other", "default", "org/app:latest"),
            change("app", "staging", "org/app:latest"),
            change("app", "default", "org/app:dev"),
        ];
        let mut changes = kept.clone();
        changes.insert(1, change("app", "default", "org/app:latest"));
        let upgraded = [(
            "app".to_string(),
            "default".to_string(),
            "org/app:latest".to_string(),
        )];

        assert_eq!(without_upgraded(changes, &upgraded), kept);
    }

    fn scanned(update_available: UpdateStatus, latest_version: &str) -> Workload {
        Workload {
            name: "web".to_string(),
            exclude_pattern: None,
            git_ops_repo: None,
            include_pattern: None,
            update_available,
            git_directory: None,
            image: "example.test/web:1.0.0".to_string(),
            last_scanned: "2026-01-01T00:00:00+00:00".to_string(),
            namespace: "shop".to_string(),
            current_version: "1.0.0".to_string(),
            latest_version: latest_version.to_string(),
            scan_exhausted: "False".to_string(),
            error: None,
            auto_upgrade: None,
            running_digest: None,
            registry_digest: None,
            digest_status: Default::default(),
            digest_changed_at: None,
            digest_policy: None,
        }
    }

    #[test]
    fn new_update_when_nothing_was_stored() {
        let current = scanned(UpdateStatus::Available, "1.1.0");
        assert!(is_new_update(&current, None));
        assert!(UpdateNotice::NewSince(None).includes(&current));
    }

    #[test]
    fn new_update_when_previously_not_available() {
        let current = scanned(UpdateStatus::Available, "1.1.0");
        let previous = scanned(UpdateStatus::NotAvailable, "");
        assert!(is_new_update(&current, Some(&previous)));
        assert!(UpdateNotice::NewSince(Some(Box::new(previous))).includes(&current));
    }

    #[test]
    fn new_update_when_latest_version_changed() {
        let current = scanned(UpdateStatus::Available, "1.2.0");
        let previous = scanned(UpdateStatus::Available, "1.1.0");
        assert!(is_new_update(&current, Some(&previous)));
        assert!(UpdateNotice::NewSince(Some(Box::new(previous))).includes(&current));
    }

    #[test]
    fn no_new_update_for_same_latest_version() {
        let current = scanned(UpdateStatus::Available, "1.1.0");
        let previous = scanned(UpdateStatus::Available, "1.1.0");
        assert!(!is_new_update(&current, Some(&previous)));
        assert!(!UpdateNotice::NewSince(Some(Box::new(previous))).includes(&current));
    }

    #[test]
    fn no_new_update_when_none_available() {
        let current = scanned(UpdateStatus::NotAvailable, "");
        let previous = scanned(UpdateStatus::NotAvailable, "");
        assert!(!is_new_update(&current, None));
        assert!(!is_new_update(&current, Some(&previous)));
        assert!(!UpdateNotice::NewSince(None).includes(&current));
    }

    #[test]
    fn notice_all_includes_every_update() {
        let current = scanned(UpdateStatus::Available, "1.1.0");
        assert!(UpdateNotice::All.includes(&current));
        let same = scanned(UpdateStatus::Available, "1.1.0");
        assert!(UpdateNotice::All.includes(&same));
    }

    fn parse(tag: &str) -> Option<Version> {
        parse_version_loose(tag)
    }

    #[test]
    fn parses_full_semver() {
        assert_eq!(parse("12.1.0").unwrap(), Version::new(12, 1, 0));
    }

    #[test]
    fn parses_two_component_versions() {
        // Jellyfin publishes major.minor tags such as 12.1 / 12.2.
        assert_eq!(parse("12.1").unwrap(), Version::new(12, 1, 0));
        assert_eq!(parse("12.2").unwrap(), Version::new(12, 2, 0));
    }

    #[test]
    fn rejects_single_component_numbers() {
        // Bare numbers are build/PR numbers, not versions
        // (frigate tags 9443289, grafana tags 9799770991).
        assert!(parse("12").is_none());
        assert!(parse("9443289").is_none());
        assert!(parse("9799770991").is_none());
        assert!(parse("2024").is_none());
    }

    #[test]
    fn strips_leading_v_prefix() {
        assert_eq!(parse("v12.1").unwrap(), Version::new(12, 1, 0));
        assert_eq!(parse("v3.5.0").unwrap(), Version::new(3, 5, 0));
    }

    #[test]
    fn strips_version_prefix() {
        // Firefly III publishes version-6.7.8 style tags.
        assert_eq!(parse("version-6.7.8").unwrap(), Version::new(6, 7, 8));
        assert_eq!(parse("version-6.7").unwrap(), Version::new(6, 7, 0));
        let beta = parse("version-6.7.8-beta.1").unwrap();
        assert_eq!(beta.pre, semver::Prerelease::new("beta.1").unwrap());
        assert!(beta < Version::new(6, 7, 8));

        // The `version-` strip must not swallow lookalikes, and single
        // components are still rejected.
        assert!(parse("versioning-1.2.3").is_none());
        assert!(parse("version-6").is_none());
        assert!(parse("video-player-1.2.3").is_none());
    }

    #[test]
    fn finds_update_across_version_prefix_tags() {
        let tags = vec!["version-6.7.7".to_string(), "version-6.7.8".to_string()];
        assert_eq!(
            find_latest_update("version-6.7.7", &tags).as_deref(),
            Some("version-6.7.8")
        );
    }

    #[test]
    fn preserves_prerelease_and_build_metadata_on_full_versions() {
        // Pre-release suffix is kept and sorts before the release.
        let beta = parse("12.1.0-beta").unwrap();
        assert_eq!(beta.pre, semver::Prerelease::new("beta").unwrap());
        assert!(beta < Version::new(12, 1, 0));

        // Build metadata is kept but ignored in version ordering.
        let v = parse("12.1.2+build5").unwrap();
        assert!(v > Version::new(12, 1, 1));
        assert!(v < Version::new(12, 1, 3));
    }

    #[test]
    fn rejects_short_tags_with_suffixes() {
        // `42-bound-74a3ef0` (Loki) must not compare as 42.0.0.
        assert!(parse("42-bound-74a3ef0").is_none());
        assert!(parse("12.1-beta").is_none());
    }

    #[test]
    fn rejects_non_version_tags() {
        // `sha-e959062` (Seerr) must not compare as 959062.0.0.
        assert!(parse("sha-e959062").is_none());
        assert!(parse("unstable").is_none());
        assert!(parse("latest").is_none());
        assert!(parse("").is_none());
        assert!(parse("v").is_none());
        assert!(parse("release-1.2.3").is_none());
    }

    #[test]
    fn rejects_extra_components() {
        assert!(parse("12.1.2.3").is_none());
    }

    #[test]
    fn finds_latest_two_component_update() {
        // The reported bug: Jellyfin running 12.0 with 12.1/12.2
        // released, mixed with non-SemVer build tags.
        let tags = vec![
            "12.0".to_string(),
            "12.1".to_string(),
            "12.2".to_string(),
            "sha-e959062".to_string(),
            "42-bound-74a3ef0".to_string(),
            "unstable".to_string(),
        ];
        assert_eq!(find_latest_update("12.0", &tags).as_deref(), Some("12.2"));
    }

    #[test]
    fn ignores_numeric_build_tags() {
        // Reported bug: numeric build/PR tags must not beat real versions.
        let frigate = vec![
            "0.18.0".to_string(),
            "0.18.1".to_string(),
            "9443289".to_string(),
        ];
        assert_eq!(
            find_latest_update("0.18.0", &frigate).as_deref(),
            Some("0.18.1")
        );

        let grafana = vec![
            "13.2.3".to_string(),
            "13.2.4".to_string(),
            "9799770991".to_string(),
        ];
        assert_eq!(
            find_latest_update("13.2.3", &grafana).as_deref(),
            Some("13.2.4")
        );
    }

    #[test]
    fn no_update_when_current_is_latest() {
        let tags = vec!["12.1".to_string(), "12.2".to_string()];
        assert_eq!(find_latest_update("12.2", &tags), None);
    }

    #[test]
    fn unparseable_current_version_treated_as_zero() {
        let tags = vec!["12.1".to_string()];
        assert_eq!(
            find_latest_update("unstable", &tags).as_deref(),
            Some("12.1")
        );
    }

    #[test]
    fn unparseable_tags_are_skipped() {
        let tags = vec!["unstable".to_string(), "latest".to_string()];
        assert_eq!(find_latest_update("12.0", &tags), None);
    }

    #[test]
    fn compares_versions_numerically_not_lexicographically() {
        let tags = vec!["9.0".to_string(), "10.0".to_string()];
        assert_eq!(find_latest_update("1.0.0", &tags).as_deref(), Some("10.0"));
    }
}
