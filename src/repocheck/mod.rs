mod credentials;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use oci_distribution::client::{Client, ClientConfig};
use oci_distribution::errors::{OciDistributionError, OciErrorCode};
use oci_distribution::secrets::RegistryAuth;
use oci_distribution::Reference;

use credentials::RegistryCredentials;

/// Hard timeout for a single registry request. oci-distribution builds its
/// HTTP client without any timeout, so a stalled response (observed on
/// registry-1.docker.io) would otherwise block the whole scan forever.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum number of retries per page after a timed-out request.
const MAX_TIMEOUT_RETRIES: usize = 3;
/// Backoff after the first timeout; doubles per attempt (2s, 4s, 8s).
const FIRST_TIMEOUT_DELAY: Duration = Duration::from_secs(2);
/// Maximum number of consecutive rate-limited (429) answers tolerated for a
/// single page. With the pace doubling from `MIN_PACE` up to `MAX_PACE`
/// that is roughly 25s of waiting before the image is given up on, so a
/// registry that refuses persistently (Docker Hub's anonymous window is 6
/// hours) cannot stall the scan.
const MAX_RATE_LIMIT_RETRIES: usize = 7;
/// Delay between requests after the first 429 from a registry.
const MIN_PACE: Duration = Duration::from_millis(250);
/// Upper bound for the delay between requests to one registry. A registry
/// asking (via its retry-after hint) for more than this is not waited for.
const MAX_PACE: Duration = Duration::from_secs(8);
/// Once the pace has decayed below this it is dropped entirely.
const PACE_FLOOR: Duration = Duration::from_millis(50);
/// Tags per page requested from the registry. GHCR caps each page at
/// 1000 tags regardless of `n`, so the effective page size there is 1000.
const PAGE_SIZE: Option<usize> = Some(1500);
/// A page with fewer tags than this is treated as the end of the list.
/// Must stay well below the 1000-tag page cap GHCR applies.
const SHORT_PAGE_THRESHOLD: usize = 100;

/// Whether a lookup with this auth sends credentials. Error messages are
/// built from this flag alone, so they never see the credentials.
fn uses_credentials(auth: &RegistryAuth) -> bool {
    matches!(auth, RegistryAuth::Basic(..))
}

/// Whether the registry refused access, as opposed to failing otherwise.
fn is_refused(err: &OciDistributionError) -> bool {
    match err {
        OciDistributionError::UnauthorizedError { .. }
        | OciDistributionError::AuthenticationFailure(_) => true,
        OciDistributionError::RegistryError { envelope, .. } => envelope
            .errors
            .iter()
            .any(|e| matches!(e.code, OciErrorCode::Unauthorized | OciErrorCode::Denied)),
        _ => false,
    }
}

/// Translate opaque registry-client errors into actionable messages.
///
/// The message for a refused lookup leaves out the registry's own text,
/// because a server could echo the credentials it was sent.
fn describe_fetch_error(image: &str, err: &OciDistributionError, with_credentials: bool) -> String {
    if !is_refused(err) {
        return err.to_string();
    }
    if with_credentials {
        format!(
            "registry refused the configured credentials for {image} (check the registry's entry in REGISTRY_AUTH_CONFIG and its access to the repository)"
        )
    } else {
        format!(
            "registry requires authentication for {image} (no credentials were used; for a private image, add an entry for its registry to REGISTRY_AUTH_CONFIG)"
        )
    }
}

/// Some registries (GHCR for sure) answer `tags/list` with
/// `{"name":"…","tags":null}` — most notably when the `last` cursor points
/// at or beyond the end of their internal tag ordering, and for empty or
/// repositories the request is not allowed to see. The strict `TagResponse`
/// deserialiser in oci-distribution rejects that with an opaque serde
/// error, so detect it explicitly instead of surfacing it.
fn is_null_tags_error(err: &OciDistributionError) -> bool {
    matches!(
        err,
        OciDistributionError::JsonError(je)
            if je.to_string().contains("invalid type: null, expected a sequence")
    )
}

fn is_rate_limited(err: &OciDistributionError) -> bool {
    match err {
        OciDistributionError::RegistryError { envelope, .. } => envelope
            .errors
            .iter()
            .any(|e| e.code == OciErrorCode::Toomanyrequests),
        OciDistributionError::ServerError { code, .. } => *code == 429,
        _ => false,
    }
}

/// Parse a Go-style duration such as `186.145µs`, `1.5s` or `2m3s`.
fn parse_go_duration(text: &str) -> Option<Duration> {
    const UNITS: [(&str, f64); 7] = [
        ("ns", 1e-9),
        ("µs", 1e-6),
        ("μs", 1e-6),
        ("us", 1e-6),
        ("ms", 1e-3),
        ("s", 1.0),
        ("m", 60.0),
    ];
    let mut rest = text.trim();
    let mut secs = 0.0;
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .filter(|&i| i > 0)?;
        let value: f64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        let (unit, scale) = if let Some(r) = rest.strip_prefix('h') {
            (rest.len() - r.len(), 3600.0)
        } else {
            let (u, scale) = UNITS.iter().find(|(u, _)| rest.starts_with(u))?;
            (u.len(), *scale)
        };
        rest = &rest[unit..];
        secs += value * scale;
    }
    Duration::try_from_secs_f64(secs).ok()
}

/// GHCR puts the wait it asks for into the 429 error message
/// (`retry-after: 186.145µs, allowed: 44000/minute`) rather than a header
/// we can reach through oci-distribution. Extract it when present.
fn retry_after_hint(err: &OciDistributionError) -> Option<Duration> {
    let OciDistributionError::RegistryError { envelope, .. } = err else {
        return None;
    };
    envelope.errors.iter().find_map(|e| {
        let rest = e.message.split("retry-after:").nth(1)?;
        parse_go_duration(rest.split(',').next()?)
    })
}

/// Adaptive delay between requests to one registry.
///
/// Registries rate-limit per client, so the delay is shared by every image
/// on the same registry instead of being relearned per image. It starts at
/// zero, doubles on every 429 and decays by 10% per successful request, so
/// requests settle just below the rate the registry currently allows
/// instead of repeatedly bursting into the limit.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Pace(Duration);

impl Pace {
    fn on_success(&mut self) {
        self.0 = self.0.mul_f64(0.9);
        if self.0 < PACE_FLOOR {
            self.0 = Duration::ZERO;
        }
    }

    /// Slow down after a 429, honouring the registry's retry-after hint
    /// when it asks for more than our own backoff.
    fn on_rate_limited(&mut self, hint: Option<Duration>) {
        self.0 = (self.0 * 2)
            .max(MIN_PACE)
            .max(hint.unwrap_or_default())
            .min(MAX_PACE);
    }
}

static PACES: LazyLock<Mutex<HashMap<String, Pace>>> = LazyLock::new(Default::default);

fn with_pace<T>(registry: &str, f: impl FnOnce(&mut Pace) -> T) -> T {
    let mut paces = PACES.lock().unwrap_or_else(|e| e.into_inner());
    f(paces.entry(registry.to_owned()).or_default())
}

/// Fetch one page of tags, pacing requests to the registry's rate limit.
///
/// A rate-limited (429) request slows the shared per-registry [`Pace`] and
/// is retried up to `MAX_RATE_LIMIT_RETRIES` times; a timed-out request is
/// retried up to `MAX_TIMEOUT_RETRIES` times with exponential backoff.
async fn fetch_tags_page(
    client: &Client,
    reference: &Reference,
    auth: &RegistryAuth,
    max_tags: Option<usize>,
    last_tag: Option<&str>,
) -> Result<Vec<String>, OciDistributionError> {
    let registry = reference.registry();
    let repository = reference.repository();
    let mut rate_limited = 0usize;
    let mut timeouts = 0usize;

    loop {
        let pace = with_pace(registry, |p| p.0);
        if !pace.is_zero() {
            tokio::time::sleep(pace).await;
        }

        match tokio::time::timeout(
            REQUEST_TIMEOUT,
            client.list_tags(reference, auth, max_tags, last_tag),
        )
        .await
        {
            Ok(Ok(tags)) => {
                with_pace(registry, Pace::on_success);
                return Ok(tags.tags);
            }
            Ok(Err(e)) if is_rate_limited(&e) => {
                rate_limited += 1;
                let hint = retry_after_hint(&e);
                if rate_limited > MAX_RATE_LIMIT_RETRIES || hint.is_some_and(|h| h > MAX_PACE) {
                    log::warn!(
                        "Giving up on tags for {repository}: still rate limited by {registry} after {rate_limited} attempts ({e})"
                    );
                    return Err(e);
                }
                let pace = with_pace(registry, |p| {
                    p.on_rate_limited(hint);
                    p.0
                });
                log::info!(
                    "Rate limited by {registry} fetching tags for {repository}; pacing requests at {pace:?} (retry {rate_limited}/{MAX_RATE_LIMIT_RETRIES})"
                );
            }
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                timeouts += 1;
                let err = OciDistributionError::GenericError(Some(format!(
                    "timed out after {REQUEST_TIMEOUT:?} listing tags for {repository}"
                )));
                if timeouts > MAX_TIMEOUT_RETRIES {
                    log::warn!("Giving up on tags for {repository} after {timeouts} attempts: {err}");
                    return Err(err);
                }
                let delay = FIRST_TIMEOUT_DELAY * 2u32.pow(timeouts as u32 - 1);
                log::warn!(
                    "{err}. Retrying in {delay:?} (attempt {timeouts}/{MAX_TIMEOUT_RETRIES})"
                );
                tokio::time::sleep(delay).await;
            }
        }
    }
}

/// One owned digest request, so the retry loop can be driven by a plain
/// `FnMut` closure and unit-tested without a real registry.
type DigestFuture<'a> =
    Pin<Box<dyn Future<Output = Result<String, OciDistributionError>> + Send + 'a>>;

/// Run one digest request under the shared per-registry pace.
///
/// A rate-limited (429) request slows the shared per-registry [`Pace`] and
/// is retried up to `MAX_RATE_LIMIT_RETRIES` times; a registry asking for a
/// retry-after above `MAX_PACE` is given up on at once. A timed-out request
/// is retried up to `MAX_TIMEOUT_RETRIES` times with exponential backoff,
/// and any other failure is returned immediately.
async fn digest_with_retries<F>(
    registry: &str,
    what: &str,
    mut fetch: F,
) -> Result<String, OciDistributionError>
where
    F: FnMut() -> DigestFuture<'static>,
{
    let mut rate_limited = 0usize;
    let mut timeouts = 0usize;

    loop {
        let pace = with_pace(registry, |p| p.0);
        if !pace.is_zero() {
            tokio::time::sleep(pace).await;
        }

        match tokio::time::timeout(REQUEST_TIMEOUT, fetch()).await {
            Ok(Ok(digest)) => {
                with_pace(registry, Pace::on_success);
                return Ok(digest);
            }
            Ok(Err(e)) if is_rate_limited(&e) => {
                rate_limited += 1;
                let hint = retry_after_hint(&e);
                if rate_limited > MAX_RATE_LIMIT_RETRIES || hint.is_some_and(|h| h > MAX_PACE) {
                    log::warn!(
                        "Giving up on the digest of {what}: still rate limited by {registry} after {rate_limited} attempts ({e})"
                    );
                    return Err(e);
                }
                let pace = with_pace(registry, |p| {
                    p.on_rate_limited(hint);
                    p.0
                });
                log::info!(
                    "Rate limited by {registry} fetching the digest of {what}; pacing requests at {pace:?} (retry {rate_limited}/{MAX_RATE_LIMIT_RETRIES})"
                );
            }
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                timeouts += 1;
                let err = OciDistributionError::GenericError(Some(format!(
                    "timed out after {REQUEST_TIMEOUT:?} fetching the digest of {what}"
                )));
                if timeouts > MAX_TIMEOUT_RETRIES {
                    log::warn!(
                        "Giving up on the digest of {what} after {timeouts} attempts: {err}"
                    );
                    return Err(err);
                }
                let delay = FIRST_TIMEOUT_DELAY * 2u32.pow(timeouts as u32 - 1);
                log::warn!(
                    "{err}. Retrying in {delay:?} (attempt {timeouts}/{MAX_TIMEOUT_RETRIES})"
                );
                tokio::time::sleep(delay).await;
            }
        }
    }
}

/// A single `tags/list` page, owned by the caller (no borrows of the
/// request context), so pagination can be driven by plain `FnMut` closures
/// and unit-tested without a real registry.
type PageFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<String>, OciDistributionError>> + Send + 'a>>;

/// Walk the `tags/list` pagination of one image and collect all its tags.
///
/// Pagination stops when the registry returns a short or empty page, when
/// it signals the end of the list (GHCR answers a final `last` cursor with
/// `tags: null`), or when a registry that ignores the `last` cursor
/// returns the same page twice. Returns the collected tags plus a flag that
/// is set when `max_pages` was used up and the tag list may therefore be
/// truncated.
async fn collect_tag_pages<F>(
    max_pages: usize,
    image: &str,
    mut fetch_page: F,
) -> Result<(Vec<String>, bool), OciDistributionError>
where
    F: FnMut(Option<&str>) -> PageFuture<'static>,
{
    let max_pages = max_pages.max(1);
    let mut all_tags: Vec<String> = Vec::new();
    // Start from the beginning of the registry's own tag ordering, not from
    // the workload's current tag: GHCR's ordering is not lexicographic and
    // it answers a `last` cursor at the end of the list with `tags: null`,
    // so starting at the current tag failed every scan of a workload
    // running the newest tag.
    let mut last_tag: Option<String> = None;
    let mut prev_first: Option<String> = None;
    let mut page = 0usize;
    let mut exhausted = false;

    loop {
        page += 1;
        if page > max_pages {
            log::warn!(
                "Reached the page budget of {} pages for {}. Collected {} tags; tags beyond this point were not scanned. Raise system.registry_max_pages to scan more.",
                max_pages,
                image,
                all_tags.len()
            );
            exhausted = true;
            break;
        }

        log::info!(
            "Fetching tags (page {}) with last tag: {:?}",
            page,
            last_tag
        );
        let tags = match fetch_page(last_tag.as_deref()).await {
            Ok(tags) => tags,
            Err(e) if is_null_tags_error(&e) => {
                if all_tags.is_empty() {
                    log::warn!(
                        "Registry returned a null tag list for {} (repository is empty or not visible with the access used)",
                        image
                    );
                } else {
                    log::info!(
                        "Registry returned a null tag list for {} — end of tag list",
                        image
                    );
                }
                break;
            }
            Err(e) => return Err(e),
        };

        if tags.is_empty() {
            break;
        }
        // A registry that ignores the `last` cursor returns the same page
        // again; stop instead of burning the whole page budget re-fetching
        // tags we already have.
        if let (Some(first), Some(prev)) = (tags.first(), prev_first.as_ref()) {
            if first == prev {
                log::warn!(
                    "Registry for {} ignored the pagination cursor (returned the same page twice); treating the {} tags collected so far as complete",
                    image,
                    all_tags.len()
                );
                break;
            }
        }

        prev_first = tags.first().cloned();
        all_tags.extend(tags.clone());

        if tags.len() >= SHORT_PAGE_THRESHOLD {
            if let Some(last) = tags.last() {
                last_tag = Some(last.clone());
                log::info!(
                    "Got a full page of results, continuing with last tag: {}",
                    last
                );
            } else {
                break;
            }
        } else {
            break;
        }
    }

    Ok((all_tags, exhausted))
}

/// Run the digest lookup for `image`, asking `fetch` for the registry
/// request.
///
/// `fetch` receives the tag-only reference the digest is asked for, so a
/// reference with both a tag and a digest is looked up by its tag rather
/// than by the pinned digest, and the auth `credentials` hold for its
/// registry. Taking the request as a parameter keeps the lookup testable
/// without a real registry.
async fn lookup_digest<F>(
    image: &str,
    credentials: &RegistryCredentials,
    mut fetch: F,
) -> Result<Option<String>, String>
where
    F: FnMut(&Reference, &RegistryAuth) -> DigestFuture<'static>,
{
    let reference = Reference::try_from(image).map_err(|e| e.to_string())?;
    let Some(tag) = reference.tag() else {
        return Ok(None);
    };
    let tag_reference = Reference::with_tag(
        reference.registry().to_owned(),
        reference.repository().to_owned(),
        tag.to_owned(),
    );
    let registry = tag_reference.registry().to_owned();
    let auth = credentials.auth_for(&registry);
    log::info!("Fetching digest for image: {:?}", tag_reference.tag());

    let attempt = || fetch(&tag_reference, &auth);
    let digest = digest_with_retries(&registry, image, attempt)
        .await
        .map_err(|e| describe_fetch_error(image, &e, uses_credentials(&auth)))?;
    let digest = digest.trim();
    if digest.is_empty() {
        return Err(format!("registry returned no digest for {image}"));
    }
    Ok(Some(digest.to_owned()))
}

/// The digest the registry serves for `image`'s tag, or `None` when the
/// image has no tag to look up.
///
/// A reference with both a tag and a digest is looked up by its tag, so the
/// result is the digest the tag currently resolves to rather than the
/// pinned one. Only the manifest digest is requested; no layers are
/// downloaded.
pub async fn get_digest_for_image(image: &str) -> Result<Option<String>, String> {
    let client = Client::new(ClientConfig::default());

    // The closure clones the (cheap, reference-counted) client per attempt
    // so the boxed future owns everything it needs.
    let fetch = |reference: &Reference, auth: &RegistryAuth| -> DigestFuture<'static> {
        let client = client.clone();
        let reference = reference.clone();
        let auth = auth.clone();
        Box::pin(async move { client.fetch_manifest_digest(&reference, &auth).await })
    };

    lookup_digest(image, credentials::configured(), fetch).await
}

/// Identify the repository an image's tags are listed from
/// (`registry/repository`, without tag or digest), so callers can tell
/// when two images share a tag list.
pub fn repository_key(image: &str) -> String {
    match Reference::try_from(image) {
        Ok(reference) => format!("{}/{}", reference.registry(), reference.repository()),
        Err(_) => image.to_owned(),
    }
}

/// Collect all tags of `image`, asking `fetch` for each `tags/list` page.
///
/// `fetch` receives the image's reference, the auth `credentials` hold for
/// its registry and the pagination cursor. Taking the request as a
/// parameter keeps the lookup testable without a real registry.
async fn lookup_tags<F>(
    image: &str,
    max_pages: usize,
    credentials: &RegistryCredentials,
    mut fetch: F,
) -> Result<(Vec<String>, bool), Box<dyn std::error::Error>>
where
    F: FnMut(&Reference, &RegistryAuth, Option<&str>) -> PageFuture<'static>,
{
    let reference = Reference::try_from(image)?;
    let auth = credentials.auth_for(reference.registry());
    log::info!("Fetching tags for image: {:?}", reference.tag());

    let fetch_page = |last_tag: Option<&str>| fetch(&reference, &auth, last_tag);
    let (mut all_tags, exhausted) = collect_tag_pages(max_pages, image, fetch_page)
        .await
        .map_err(|e| describe_fetch_error(image, &e, uses_credentials(&auth)))?;

    // Registries can return overlapping pages when the cursor behaviour is
    // off; deduplicate before handing the list to the version comparator.
    all_tags.sort();
    all_tags.dedup();

    log::info!("Total number of tags collected: {}", all_tags.len());
    Ok((all_tags, exhausted))
}

/// Fetch all tags for `image` from its registry.
///
/// `max_pages` bounds how many `tags/list` pages are followed (each page
/// holds up to 1000 tags on GHCR, where pages are capped regardless of the
/// requested size). If the budget runs out before the list ends, the tags
/// collected so far are returned with `exhausted = true` so callers can
/// flag that the list may be incomplete.
pub async fn get_tags_for_image(
    image: &str,
    max_pages: usize,
) -> Result<(Vec<String>, bool), Box<dyn std::error::Error>> {
    let client = Client::new(ClientConfig::default());

    // The closure clones the (cheap, reference-counted) client per page so
    // the boxed future owns everything it needs.
    let fetch = |reference: &Reference,
                 auth: &RegistryAuth,
                 last_tag: Option<&str>|
     -> PageFuture<'static> {
        let client = client.clone();
        let reference = reference.clone();
        let auth = auth.clone();
        // Own the cursor so the boxed future holds no borrows of this scope.
        let last = last_tag.map(str::to_owned);
        Box::pin(async move {
            fetch_tags_page(&client, &reference, &auth, PAGE_SIZE, last.as_deref()).await
        })
    };

    lookup_tags(image, max_pages, credentials::configured(), fetch).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn null_tag_list_error() -> OciDistributionError {
        // Reproduce the exact serde error oci-distribution hits on
        // {"name":"…","tags":null} (GHCR's end-of-cursor / empty response).
        #[derive(Debug, serde::Deserialize)]
        struct Strict {
            tags: Vec<String>,
        }
        let je: serde_json::error::Error =
            serde_json::from_str::<Strict>(r#"{"tags":null}"#).unwrap_err();
        OciDistributionError::JsonError(je)
    }

    fn tag_page(start: usize, count: usize) -> Vec<String> {
        (start..start + count)
            .map(|i| format!("tag-{i:05}"))
            .collect()
    }

    /// Fake registry that serves `pages` in order and then repeats the last
    /// one forever (a well-behaved registry beyond its list ends with a
    /// short page; this fake models an endless one).
    fn endless_pages(pages: Vec<Vec<String>>) -> impl FnMut(Option<&str>) -> PageFuture<'static> {
        let calls = AtomicUsize::new(0);
        move |last: Option<&str>| -> PageFuture<'static> {
            let idx = calls.fetch_add(1, Ordering::SeqCst).min(pages.len() - 1);
            let page = pages[idx].clone();
            let _ = last;
            Box::pin(async move { Ok(page) })
        }
    }

    #[test]
    fn null_tag_list_error_is_detected() {
        let err = null_tag_list_error();
        assert!(is_null_tags_error(&err));
        // Other JSON-ish errors are not misdetected.
        let other = OciDistributionError::ServerError {
            code: 500,
            url: "https://reg/v2/foo/tags/list".to_string(),
            message: "boom".to_string(),
        };
        assert!(!is_null_tags_error(&other));
    }

    #[tokio::test]
    async fn pagination_collects_until_short_page() {
        let pages = vec![tag_page(0, 150), tag_page(150, 150), tag_page(300, 20)];
        let (tags, exhausted) = collect_tag_pages(10, "reg/img", endless_pages(pages))
            .await
            .unwrap();
        assert_eq!(tags.len(), 320);
        assert!(!exhausted);
        // No duplicates were introduced.
        let mut deduped = tags.clone();
        deduped.sort();
        deduped.dedup();
        assert_eq!(deduped.len(), tags.len());
    }

    #[tokio::test]
    async fn pagination_flags_budget_exhaustion() {
        // Every page is full, so the list keeps growing until the budget
        // runs out (immich-server has ~32k tags: 32 full pages).
        let pages = (0..5).map(|p| tag_page(p * 150, 150)).collect();
        let (tags, exhausted) = collect_tag_pages(3, "reg/img", endless_pages(pages))
            .await
            .unwrap();
        assert_eq!(tags.len(), 450);
        assert!(exhausted);
    }

    #[tokio::test]
    async fn pagination_stops_on_repeated_page() {
        // A registry that ignores `last` returns the same page again; we
        // must stop after two fetches and not report the list as exhausted.
        let pages = [tag_page(0, 150)];
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in = Arc::clone(&calls);
        let fetch = move |_last: Option<&str>| -> PageFuture<'static> {
            calls_in.fetch_add(1, Ordering::SeqCst);
            let page = pages[0].clone();
            Box::pin(async move { Ok(page) })
        };
        let (tags, exhausted) = collect_tag_pages(30, "reg/img", fetch).await.unwrap();
        assert_eq!(tags.len(), 150);
        assert!(!exhausted);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn pagination_stops_on_null_tag_list() {
        // GHCR end-of-cursor behaviour: first page fine, second is null.
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in = Arc::clone(&calls);
        let first = tag_page(0, 150);
        let fetch = move |_last: Option<&str>| -> PageFuture<'static> {
            let idx = calls_in.fetch_add(1, Ordering::SeqCst);
            let page = if idx == 0 {
                Ok(first.clone())
            } else {
                Err(null_tag_list_error())
            };
            Box::pin(async move { page })
        };
        let (tags, exhausted) = collect_tag_pages(10, "reg/img", fetch).await.unwrap();
        assert_eq!(tags.len(), 150);
        assert!(!exhausted);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn pagination_stops_on_empty_page() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in = Arc::clone(&calls);
        let fetch = move |_last: Option<&str>| -> PageFuture<'static> {
            calls_in.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { Ok(Vec::<String>::new()) })
        };
        let (tags, exhausted) = collect_tag_pages(10, "reg/img", fetch).await.unwrap();
        assert!(tags.is_empty());
        assert!(!exhausted);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn pagination_propagates_fetch_errors() {
        let fetch = |_last: Option<&str>| -> PageFuture<'static> {
            Box::pin(async move {
                Err(OciDistributionError::ServerError {
                    code: 500,
                    url: "https://reg/v2/foo/tags/list".to_string(),
                    message: "boom".to_string(),
                })
            })
        };
        assert!(collect_tag_pages(10, "reg/img", fetch).await.is_err());
    }

    /// Live-registry smoke test (opt-in): ghcr.io/immich-app/immich-server
    /// has ~32k tags — just over the old hard-coded 30-page budget that
    /// used to flag this image as scan-exhausted every run.
    #[tokio::test]
    #[ignore = "live registry test: needs network access to ghcr.io"]
    async fn live_ghcr_immich_server_full_tag_list() {
        let (tags, exhausted) = get_tags_for_image("ghcr.io/immich-app/immich-server:v3.3.1", 100)
            .await
            .expect("tag fetch should succeed");
        assert!(
            !exhausted,
            "immich-server tag list should fit in the default page budget"
        );
        assert!(
            tags.contains(&"v3.3.1".to_string()),
            "must include the running tag"
        );
        assert!(
            tags.len() > 30_000,
            "expected the full ~31k tag list, got {}",
            tags.len()
        );
    }

    fn rate_limit_error(message: &str) -> OciDistributionError {
        let envelope = serde_json::from_value(serde_json::json!({
            "errors": [{ "code": "TOOMANYREQUESTS", "message": message }]
        }))
        .unwrap();
        OciDistributionError::RegistryError {
            envelope,
            url: "https://ghcr.io/v2/foo/tags/list".to_string(),
        }
    }

    #[test]
    fn repository_key_ignores_the_tag() {
        assert_eq!(
            repository_key("ghcr.io/immich-app/immich-server:v3.3.1"),
            repository_key("ghcr.io/immich-app/immich-server:v3.4.0"),
        );
        assert_eq!(repository_key("ghcr.io/foo/bar:1"), "ghcr.io/foo/bar");
        assert_ne!(repository_key("ghcr.io/foo/bar:1"), repository_key("ghcr.io/foo/baz:1"));
    }

    #[test]
    fn go_durations_are_parsed() {
        assert_eq!(parse_go_duration("186.145µs"), Some(Duration::from_nanos(186_145)));
        assert_eq!(parse_go_duration(" 1.5s"), Some(Duration::from_millis(1500)));
        assert_eq!(parse_go_duration("2m3s"), Some(Duration::from_secs(123)));
        assert_eq!(parse_go_duration("40ms"), Some(Duration::from_millis(40)));
        assert_eq!(parse_go_duration("1h"), Some(Duration::from_secs(3600)));
        assert_eq!(parse_go_duration(""), None);
        assert_eq!(parse_go_duration("soon"), None);
        assert_eq!(parse_go_duration("12"), None);
    }

    #[test]
    fn retry_after_hint_is_read_from_ghcr_message() {
        let err = rate_limit_error("retry-after: 186.145µs, allowed: 44000/minute");
        assert!(is_rate_limited(&err));
        assert_eq!(retry_after_hint(&err), Some(Duration::from_nanos(186_145)));
        assert_eq!(retry_after_hint(&rate_limit_error("too many requests")), None);
    }

    #[test]
    fn pace_backs_off_on_rate_limits_and_recovers() {
        let mut pace = Pace::default();
        pace.on_success();
        assert_eq!(pace.0, Duration::ZERO);

        // A tiny hint never undercuts our own minimum delay.
        pace.on_rate_limited(Some(Duration::from_micros(186)));
        assert_eq!(pace.0, MIN_PACE);
        pace.on_rate_limited(None);
        assert_eq!(pace.0, MIN_PACE * 2);
        // A larger hint from the registry wins, up to the cap.
        pace.on_rate_limited(Some(Duration::from_secs(3)));
        assert_eq!(pace.0, Duration::from_secs(3));
        for _ in 0..10 {
            pace.on_rate_limited(None);
        }
        assert_eq!(pace.0, MAX_PACE);

        // Successes decay the delay gradually, then drop it entirely.
        pace.on_success();
        assert!(pace.0 < MAX_PACE && pace.0 > MAX_PACE / 2);
        for _ in 0..100 {
            pace.on_success();
        }
        assert_eq!(pace.0, Duration::ZERO);
    }

    #[test]
    fn unauthorized_error_is_actionable() {
        let err = OciDistributionError::UnauthorizedError {
            url: "https://registry-1.docker.io/v2/foo/bar/tags/list".to_string(),
        };
        let msg = describe_fetch_error("foo/bar", &err, false);
        assert!(msg.contains("requires authentication") && msg.contains("foo/bar"));
    }

    fn registry_error(code: &str, message: &str) -> OciDistributionError {
        let envelope = serde_json::from_value(serde_json::json!({
            "errors": [{ "code": code, "message": message, "detail": message }]
        }))
        .unwrap();
        OciDistributionError::RegistryError {
            envelope,
            url: format!("https://reg.invalid/v2/foo/tags/list?echo={message}"),
        }
    }

    /// Every kind of refused answer, each with `text` wherever the registry
    /// could put it.
    fn refused_errors(text: &str) -> Vec<OciDistributionError> {
        vec![
            OciDistributionError::UnauthorizedError {
                url: format!("https://reg.invalid/v2/foo/tags/list?echo={text}"),
            },
            OciDistributionError::AuthenticationFailure(text.to_owned()),
            registry_error("UNAUTHORIZED", text),
            registry_error("DENIED", text),
        ]
    }

    fn assert_says_credentials_were_refused(message: &str, image: &str) {
        for part in ["refused the configured credentials", image, "REGISTRY_AUTH_CONFIG"] {
            assert!(message.contains(part), "no {part:?} in {message}");
        }
        assert!(!message.contains("no credentials were used"), "{message}");
    }

    fn assert_says_no_credentials_were_used(message: &str, image: &str) {
        for part in [
            "requires authentication",
            "no credentials were used",
            image,
            "REGISTRY_AUTH_CONFIG",
        ] {
            assert!(message.contains(part), "no {part:?} in {message}");
        }
        assert!(!message.contains("configured credentials"), "{message}");
    }

    #[test]
    fn refused_errors_say_whether_credentials_were_used() {
        let image = "reg.invalid/team/app:1.2.3";
        for err in refused_errors("server-text") {
            let with = describe_fetch_error(image, &err, true);
            assert_says_credentials_were_refused(&with, image);
            let without = describe_fetch_error(image, &err, false);
            assert_says_no_credentials_were_used(&without, image);
            for message in [with, without] {
                assert!(!message.contains("server-text"), "{message}");
            }
        }
    }

    #[test]
    fn other_errors_pass_through() {
        for err in [
            OciDistributionError::ServerError {
                code: 500,
                url: "https://reg/v2/foo/tags/list".to_string(),
                message: "boom".to_string(),
            },
            registry_error("NAME_UNKNOWN", "repository name not known"),
            rate_limit_error("retry-after: 1h, allowed: 0/minute"),
        ] {
            for with_credentials in [true, false] {
                assert_eq!(
                    describe_fetch_error("foo", &err, with_credentials),
                    err.to_string()
                );
            }
        }
    }

    /// A digest answer served by a fake registry, so the lookup can be
    /// exercised without any network access.
    fn digest_answer(digest: &'static str) -> impl FnMut(&Reference, &RegistryAuth) -> DigestFuture<'static> {
        move |_reference, _auth| Box::pin(async move { Ok(digest.to_owned()) })
    }

    #[tokio::test]
    async fn digest_lookup_returns_digest_on_success() {
        let digest = lookup_digest(
            "digest-test-1.invalid/team/app:1.2.3",
            &RegistryCredentials::default(),
            digest_answer("sha256:0123456789abcdef"),
        )
        .await
        .unwrap();
        assert_eq!(digest.as_deref(), Some("sha256:0123456789abcdef"));
    }

    #[tokio::test]
    async fn digest_only_reference_has_no_tag_to_look_up() {
        // Nothing can move under a pinned digest, so no request is made.
        let fetch = |_reference: &Reference, _auth: &RegistryAuth| -> DigestFuture<'static> {
            panic!("a digest-only reference must not be looked up")
        };
        let digest = lookup_digest(
            "digest-only.invalid/team/app@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            &RegistryCredentials::default(),
            fetch,
        )
        .await
        .unwrap();
        assert_eq!(digest, None);
    }

    #[tokio::test]
    async fn digest_lookup_rejects_malformed_references() {
        assert_eq!(
            get_digest_for_image("").await.unwrap_err(),
            "repository name must have at least one component"
        );
        assert_eq!(
            get_digest_for_image("definitely not a reference")
                .await
                .unwrap_err(),
            "invalid reference format"
        );
    }

    #[tokio::test]
    async fn digest_lookup_rejects_an_empty_digest() {
        let err = lookup_digest(
            "digest-test-2.invalid/team/app:1.2.3",
            &RegistryCredentials::default(),
            digest_answer("   \n"),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err,
            "registry returned no digest for digest-test-2.invalid/team/app:1.2.3"
        );
    }

    #[tokio::test]
    async fn digest_lookup_of_pinned_reference_uses_its_tag() {
        let image = "digest-test-3.invalid/team/app:1.2.3@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let mut asked: Option<Reference> = None;
        let fetch = |reference: &Reference, _auth: &RegistryAuth| -> DigestFuture<'static> {
            asked = Some(reference.clone());
            Box::pin(async { Ok("sha256:fedcba9876543210".to_owned()) })
        };
        let digest = lookup_digest(image, &RegistryCredentials::default(), fetch).await.unwrap();
        assert_eq!(digest.as_deref(), Some("sha256:fedcba9876543210"));

        // The pinned digest must not be what is asked for: only the tag.
        let asked = asked.expect("the lookup should ask the registry");
        assert_eq!(asked.registry(), "digest-test-3.invalid");
        assert_eq!(asked.repository(), "team/app");
        assert_eq!(asked.tag(), Some("1.2.3"));
        assert_eq!(asked.digest(), None);
    }

    /// `oci-distribution` builds its reference parser lazily, so the first
    /// `Reference::try_from` in a process takes about a second. Warm it up
    /// before timing anything so the assertions measure the pacing logic,
    /// not the one-time parser setup.
    fn warm_reference_parser() {
        let _ = Reference::try_from("warm-up.invalid/team/app:1.0.0");
    }

    #[tokio::test]
    async fn digest_lookup_retries_once_after_rate_limit() {
        warm_reference_parser();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in = Arc::clone(&calls);
        let image = "digest-retry-rate-limit.invalid/team/app:1.2.3";
        let fetch = move |_reference: &Reference, _auth: &RegistryAuth| -> DigestFuture<'static> {
            let attempt = calls_in.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if attempt == 0 {
                    Err(rate_limit_error("retry-after: 1ms, allowed: 10/minute"))
                } else {
                    Ok("sha256:0123456789abcdef".to_owned())
                }
            })
        };

        let started = std::time::Instant::now();
        let digest = tokio::time::timeout(
            Duration::from_secs(2),
            lookup_digest(image, &RegistryCredentials::default(), fetch),
        )
        .await
        .expect("the retry must not take longer than the pacing delay")
        .unwrap();
        let elapsed = started.elapsed();

        assert_eq!(digest.as_deref(), Some("sha256:0123456789abcdef"));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        // The 429 raises the shared per-registry pace to MIN_PACE, and the
        // retry waits that long before asking again.
        assert!(
            elapsed >= MIN_PACE,
            "retry was not paced: only {elapsed:?} elapsed"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "retry slept longer than the pacing delay: {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn digest_lookup_returns_other_errors_at_once() {
        warm_reference_parser();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in = Arc::clone(&calls);
        let image = "digest-retry-other-error.invalid/team/app:1.2.3";
        let fetch = move |_reference: &Reference, _auth: &RegistryAuth| -> DigestFuture<'static> {
            calls_in.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                Err(OciDistributionError::ServerError {
                    code: 500,
                    url: "https://digest-retry-other-error.invalid/v2/team/app/manifests/1.2.3"
                        .to_string(),
                    message: "boom".to_string(),
                })
            })
        };

        let started = std::time::Instant::now();
        let err = tokio::time::timeout(
            Duration::from_secs(2),
            lookup_digest(image, &RegistryCredentials::default(), fetch),
        )
        .await
        .expect("a non-429 failure must not be retried")
        .unwrap_err();
        let elapsed = started.elapsed();

        // A non-429 failure is returned as-is: one request, no pacing delay.
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            elapsed < Duration::from_secs(1),
            "a non-429 failure should be returned at once: {elapsed:?}"
        );
        let expected = OciDistributionError::ServerError {
            code: 500,
            url: "https://digest-retry-other-error.invalid/v2/team/app/manifests/1.2.3"
                .to_string(),
            message: "boom".to_string(),
        };
        assert_eq!(err, describe_fetch_error(image, &expected, false));
    }

    #[tokio::test]
    async fn digest_lookup_gives_up_on_long_retry_after() {
        warm_reference_parser();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in = Arc::clone(&calls);
        let image = "digest-retry-long-hint.invalid/team/app:1.2.3";
        let fetch = move |_reference: &Reference, _auth: &RegistryAuth| -> DigestFuture<'static> {
            calls_in.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                Err(rate_limit_error("retry-after: 1h, allowed: 0/minute"))
            })
        };

        let started = std::time::Instant::now();
        let err = tokio::time::timeout(
            Duration::from_secs(2),
            lookup_digest(image, &RegistryCredentials::default(), fetch),
        )
        .await
        .expect("a retry-after above MAX_PACE must not be waited for")
        .unwrap_err();
        let elapsed = started.elapsed();

        // A retry-after above MAX_PACE is not waited for: one request, no
        // sleep, and the 429 is handed back.
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            elapsed < Duration::from_secs(1),
            "a long retry-after should not be slept through: {elapsed:?}"
        );
        let expected = rate_limit_error("retry-after: 1h, allowed: 0/minute");
        assert_eq!(err, describe_fetch_error(image, &expected, false));
    }

    /// Fake credentials for one private registry.
    fn private_registry(host: &str) -> RegistryCredentials {
        credentials::from_document(&serde_json::json!({
            "auths": { host: { "username": "fake-user", "password": "fake-pass" } }
        }))
    }

    fn fake_auth() -> RegistryAuth {
        RegistryAuth::Basic("fake-user".to_owned(), "fake-pass".to_owned())
    }

    #[tokio::test]
    async fn digest_lookup_uses_the_credentials_of_its_registry() {
        for (key, image, expected) in [
            ("digest-auth.invalid", "digest-auth.invalid/team/app:1.2.3", fake_auth()),
            ("https://index.docker.io/v1/", "nginx:1.2.3", fake_auth()),
            ("https://index.docker.io/v1/", "docker.io/team/app:1.2.3", fake_auth()),
            (
                "digest-auth.invalid",
                "digest-auth-other.invalid/team/app:1.2.3",
                RegistryAuth::Anonymous,
            ),
        ] {
            let mut used = Vec::new();
            let fetch = |_reference: &Reference, auth: &RegistryAuth| -> DigestFuture<'static> {
                used.push(auth.clone());
                Box::pin(async { Ok("sha256:0123456789abcdef".to_owned()) })
            };
            lookup_digest(image, &private_registry(key), fetch)
                .await
                .unwrap();
            assert_eq!(used, [expected], "{image}");
        }
    }

    #[tokio::test]
    async fn tag_lookup_uses_the_credentials_of_its_registry() {
        for (key, image, expected) in [
            ("tags-auth.invalid", "tags-auth.invalid/team/app:1.2.3", fake_auth()),
            ("https://index.docker.io/v1/", "nginx:1.2.3", fake_auth()),
            ("https://index.docker.io/v1/", "docker.io/team/app:1.2.3", fake_auth()),
            (
                "tags-auth.invalid",
                "tags-auth-other.invalid/team/app:1.2.3",
                RegistryAuth::Anonymous,
            ),
        ] {
            // Two pages, so that the auth is checked on every request.
            let mut used = Vec::new();
            let mut cursors = Vec::new();
            let fetch = |reference: &Reference,
                         auth: &RegistryAuth,
                         last: Option<&str>|
             -> PageFuture<'static> {
                assert_eq!(reference.tag(), Some("1.2.3"));
                used.push(auth.clone());
                cursors.push(last.map(str::to_owned));
                let page = if last.is_none() { tag_page(0, 150) } else { tag_page(149, 20) };
                Box::pin(async move { Ok(page) })
            };
            let (tags, exhausted) = lookup_tags(image, 10, &private_registry(key), fetch)
                .await
                .unwrap();
            assert_eq!(used, [expected.clone(), expected], "{image}");
            assert_eq!(cursors, [None, Some("tag-00149".to_owned())]);
            // The tag both pages contain is listed once.
            assert_eq!(tags, tag_page(0, 169));
            assert!(!exhausted);
        }
    }

    /// The base64 `auth` value of [`fake_auth`].
    const FAKE_AUTH_VALUE: &str = "ZmFrZS11c2VyOmZha2UtcGFzcw==";

    /// The errors both lookups return for `image` when the registry refuses
    /// it, for every kind of refusal. The refusal echoes the username, the
    /// password and the base64 value.
    async fn refused_lookups(image: &str, credentials: &RegistryCredentials) -> Vec<String> {
        let echo = format!("fake-user fake-pass {FAKE_AUTH_VALUE}");
        let mut messages = Vec::new();
        for kind in 0..refused_errors(&echo).len() {
            let tags = lookup_tags(image, 10, credentials, |_, _, _| {
                let err = refused_errors(&echo).swap_remove(kind);
                Box::pin(async move { Err(err) })
            })
            .await;
            messages.push(tags.unwrap_err().to_string());

            let digest = lookup_digest(image, credentials, |_, _| {
                let err = refused_errors(&echo).swap_remove(kind);
                Box::pin(async move { Err(err) })
            })
            .await;
            messages.push(digest.unwrap_err());
        }
        messages
    }

    #[tokio::test]
    async fn refused_lookups_do_not_leak_credentials() {
        let image = "refused-auth.invalid/team/app:1.2.3";
        let credentials = credentials::from_document(&serde_json::json!({
            "auths": { "refused-auth.invalid": { "auth": FAKE_AUTH_VALUE } }
        }));
        // The echoed values are the ones really in use.
        assert_eq!(credentials.auth_for("refused-auth.invalid"), fake_auth());

        for message in refused_lookups(image, &credentials).await {
            assert_says_credentials_were_refused(&message, image);
            for secret in ["fake-user", "fake-pass", FAKE_AUTH_VALUE] {
                assert!(!message.contains(secret), "{secret} leaked: {message}");
            }
        }
    }

    #[tokio::test]
    async fn refused_lookups_without_an_entry_say_so() {
        let image = "refused-other.invalid/team/app:1.2.3";
        for message in refused_lookups(image, &private_registry("refused-auth.invalid")).await {
            assert_says_no_credentials_were_used(&message, image);
        }
    }
}
