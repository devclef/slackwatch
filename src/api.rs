use warp::{Filter, Rejection, Reply};
use warp::filters::cors::cors;
use warp::http::Method;
use serde_json::json;
use std::collections::HashMap;
use std::future::Future;
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use crate::models::{PollOverride, Workload};
use crate::config::{Settings, DEFAULT_REGISTRY_MAX_PAGES};
use crate::database::client::{
    delete_poll_override_with, last_stored_workload_with, list_poll_overrides_with, open_db,
    upsert_poll_override_with,
};
use crate::services::poll_override::{
    expires_at_for, is_expired, parse_override_request, poll_overrides_enabled, valid_k8s_name,
    DEFAULT_EXPIRY_HOURS,
    MAX_EXPIRY_HOURS, MAX_INTERVAL_MINUTES, MIN_EXPIRY_HOURS, MIN_INTERVAL_MINUTES,
};
use crate::services::refresh::{RefreshState, RefreshStatus};
use crate::services::workloads::{start_full_refresh, update_single_workload};
use crate::gitops::run_git_operations;
use crate::services::scheduler::next_schedule_time;
use crate::database::client::{return_all_workloads, return_workload};
use crate::notifications::ntfy::schedule_rescan;

pub async fn start_api_server() {
    // CORS configuration
    let cors = cors()
        .allow_any_origin()
        .allow_methods(&[Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers(vec!["Content-Type"]);

    // API routes
    let api = warp::path("api");

    // GET /api/workloads - Get all workloads
    let get_workloads = workloads_list_path().and_then(handle_get_workloads);

    // POST /api/workloads/update - Update a workload
    let update_workload = api
        .and(warp::path("workloads"))
        .and(warp::path("update"))
        .and(warp::post())
        .and(warp::body::json())
        .and_then(handle_update_workload);

    // POST /api/workloads/upgrade - Upgrade a workload
    let upgrade_workload = api
        .and(warp::path("workloads"))
        .and(warp::path("upgrade"))
        .and(warp::post())
        .and(warp::body::json())
        .and_then(handle_upgrade_workload);

    // POST /api/workloads/refresh-all - Start a full scan in the background
    let refresh_all = refresh_all_path()
        .and(warp::post())
        .and(with_refresh_state(RefreshState::global()))
        .map(handle_refresh_all);

    // GET /api/workloads/refresh-all - Status of the latest full scan
    let refresh_status = refresh_status_route(RefreshState::global());

    // GET /api/settings - Get settings
    let get_settings = api
        .and(warp::path("settings"))
        .and(warp::get())
        .and_then(handle_get_settings);

    // GET /api/settings/next-schedule-time - Get next schedule time
    let get_next_schedule = api
        .and(warp::path("settings"))
        .and(warp::path("next-schedule-time"))
        .and(warp::get())
        .and_then(handle_get_next_schedule);

    // POST /api/ntfy/callback - Handle ntfy action callbacks
    let ntfy_callback = api
        .and(warp::path("ntfy"))
        .and(warp::path("callback"))
        .and(warp::post())
        .and(warp::query::<HashMap<String, String>>())
        .and_then(handle_ntfy_callback);

    // GET /api/poll-overrides - Polling overrides, switch and limits
    let list_poll_overrides = poll_overrides_list_path()
        .and(warp::get())
        .and_then(handle_list_poll_overrides);

    // PUT /api/poll-overrides/{namespace}/{name} - Set a polling override
    let set_poll_override = put_poll_override_request().and_then(handle_put_poll_override);

    // DELETE /api/poll-overrides/{namespace}/{name} - Remove a polling override
    let remove_poll_override = poll_override_item_path()
        .and(warp::delete())
        .and_then(handle_delete_poll_override);

    // Serve static files from the frontend/dist directory
    let static_files = warp::fs::dir("frontend/dist");

    // Fallback route for SPA - serve index.html for any other GET or HEAD
    let spa_fallback = spa_fallback_route("frontend/dist/index.html");

    // Combine all routes
    let routes = get_workloads
        .or(update_workload)
        .or(upgrade_workload)
        .or(refresh_all)
        .or(refresh_status)
        .or(get_settings)
        .or(get_next_schedule)
        .or(ntfy_callback)
        .or(list_poll_overrides)
        .or(set_poll_override)
        .or(remove_poll_override)
        .or(static_files)
        .or(spa_fallback)
        .with(cors);

    // Start the server
    log::info!("Starting API server on 0.0.0.0:8080");
    warp::serve(routes)
        .run(([0, 0, 0, 0], 8080))
        .await;
}

/// GET /api/workloads, and nothing below it.
fn workloads_list_path() -> impl Filter<Extract = (), Error = Rejection> + Clone {
    warp::path("api")
        .and(warp::path("workloads"))
        .and(warp::path::end())
        .and(warp::get())
}

/// /api/workloads/refresh-all, any method.
fn refresh_all_path() -> impl Filter<Extract = (), Error = Rejection> + Clone {
    warp::path("api")
        .and(warp::path("workloads"))
        .and(warp::path("refresh-all"))
        .and(warp::path::end())
}

/// /api/poll-overrides, any method, and nothing below it.
fn poll_overrides_list_path() -> impl Filter<Extract = (), Error = Rejection> + Clone {
    warp::path("api")
        .and(warp::path("poll-overrides"))
        .and(warp::path::end())
}

/// /api/poll-overrides/{namespace}/{name}, any method.
fn poll_override_item_path(
) -> impl Filter<Extract = (String, String), Error = Rejection> + Clone {
    warp::path("api")
        .and(warp::path("poll-overrides"))
        .and(warp::path::param::<String>())
        .and(warp::path::param::<String>())
        .and(warp::path::end())
}

/// PUT /api/poll-overrides/{namespace}/{name} with a body of at most 1024 bytes.
fn put_poll_override_request(
) -> impl Filter<Extract = (String, String, impl AsRef<[u8]> + Send), Error = Rejection> + Clone {
    poll_override_item_path()
        .and(warp::put())
        .and(warp::body::content_length_limit(1024))
        .and(warp::body::bytes())
}

/// Serves `index` for GET and HEAD only, so other methods keep their rejection
/// (for example 411 or 413 from a PUT body limit) instead of getting a page.
fn spa_fallback_route(
    index: &'static str,
) -> impl Filter<Extract = (warp::fs::File,), Error = Rejection> + Clone {
    warp::get()
        .or(warp::head())
        .unify()
        .and(warp::fs::file(index))
}

fn with_refresh_state(
    state: &RefreshState,
) -> impl Filter<Extract = (RefreshState,), Error = std::convert::Infallible> + Clone {
    let state = state.clone();
    warp::any().map(move || state.clone())
}

/// GET /api/workloads/refresh-all: the current full-scan status.
fn refresh_status_route(
    state: &RefreshState,
) -> impl Filter<Extract = (impl Reply,), Error = Rejection> + Clone {
    refresh_all_path()
        .and(warp::get())
        .and(with_refresh_state(state))
        .map(|state: RefreshState| warp::reply::json(&state.status()))
}

/// Reply to POST /api/workloads/refresh-all: 202 with the scan status.
fn refresh_started_reply(status: &RefreshStatus) -> impl Reply {
    warp::reply::with_status(warp::reply::json(status), warp::http::StatusCode::ACCEPTED)
}

async fn handle_get_workloads() -> Result<impl Reply, Rejection> {
    match return_all_workloads() {
        Ok(workloads) => Ok(warp::reply::json(&workloads)),
        Err(e) => {
            log::error!("Failed to get workloads: {}", e);
            let error = json!({ "error": format!("Failed to get workloads: {}", e) });
            Ok(warp::reply::json(&error))
        }
    }
}

/// Load the per-image tag page budget from settings, falling back to
/// the built-in default so a broken config file never blocks a scan.
fn load_registry_max_pages() -> usize {
    match Settings::new() {
        Ok(settings) => settings.system.registry_max_pages,
        Err(e) => {
            log::warn!("Failed to load settings; using default registry_max_pages: {}", e);
            DEFAULT_REGISTRY_MAX_PAGES
        }
    }
}

/// Runs `fut` in its own task and waits for it. If the caller's future is
/// dropped (for example the HTTP client disconnects), only the wait stops:
/// the work keeps running to the end. A panic in the work becomes `Err`.
async fn run_detached<F, T>(fut: F) -> Result<T, String>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    tokio::spawn(fut).await.map_err(|e| e.to_string())
}

async fn handle_update_workload(workload: Workload) -> Result<impl Reply, Rejection> {
    let max_pages = load_registry_max_pages();
    let result = run_detached(update_single_workload(workload, max_pages))
        .await
        .and_then(|r| r);
    match result {
        Ok(_) => Ok(warp::reply::json(&json!({ "status": "success" }))),
        Err(e) => {
            log::error!("Failed to update workload: {}", e);
            let error = json!({ "error": format!("Failed to update workload: {}", e) });
            Ok(warp::reply::json(&error))
        }
    }
}

async fn handle_upgrade_workload(workload: Workload) -> Result<impl Reply, Rejection> {
    if workload.latest_version.is_empty() {
        log::warn!("Cannot upgrade {}: no latest_version", workload.name);
        let error = json!({ "error": "No version to upgrade to - please refresh the workload first" });
        return Ok(warp::reply::json(&error));
    }

    let result = run_detached(async move {
        run_git_operations(workload).await.map_err(|e| e.to_string())
    })
    .await
    .and_then(|r| r);
    match result {
        Ok(_) => Ok(warp::reply::json(&json!({ "status": "success" }))),
        Err(e) => {
            log::error!("Failed to upgrade workload: {}", e);
            let error = json!({ "error": format!("Failed to upgrade workload: {}", e) });
            Ok(warp::reply::json(&error))
        }
    }
}

/// Starts a full scan in a background task and answers at once, so a client
/// disconnect does not cancel the scan. A second call while one runs returns
/// the running scan's status.
fn handle_refresh_all(state: RefreshState) -> impl Reply {
    let max_pages = load_registry_max_pages();
    let (started, status) = start_full_refresh(&state, max_pages);
    if !started {
        log::info!("Scan already in progress, not starting another");
    }
    refresh_started_reply(&status)
}

async fn handle_get_settings() -> Result<impl Reply, Rejection> {
    match Settings::new() {
        Ok(settings) => Ok(warp::reply::json(&settings)),
        Err(e) => {
            log::error!("Failed to get settings: {}", e);
            let error = json!({ "error": format!("Failed to get settings: {}", e) });
            Ok(warp::reply::json(&error))
        }
    }
}

async fn handle_get_next_schedule() -> Result<impl Reply, Rejection> {
    match Settings::new() {
        Ok(settings) => {
            let schedule_str = &settings.system.schedule;
            let next_schedule = next_schedule_time(schedule_str).await;
            // Ensure we're returning a string, not an object
            Ok(warp::reply::json(&next_schedule))
        },
        Err(e) => {
            log::error!("Failed to get settings for next schedule: {}", e);
            let error = json!({ "error": format!("Failed to get settings for next schedule: {}", e) });
            Ok(warp::reply::json(&error))
        }
    }
}

async fn handle_ntfy_callback(
    query: HashMap<String, String>,
) -> Result<impl Reply, Rejection> {
    let action = query.get("action").cloned();
    let namespace = query.get("namespace").cloned().unwrap_or_else(|| "default".to_string());
    let provided_token = query.get("token").cloned();
    let latest_version = query.get("latest_version").cloned();

    // Validate token if configured
    if let Ok(settings) = Settings::new() {
        if let Some(ref notifications) = settings.notifications {
            if let Some(ref ntfy) = notifications.ntfy {
                if let Some(ref expected_token) = ntfy.callback_token {
                    if provided_token.as_deref() != Some(expected_token.as_str()) {
                        log::warn!("Unauthorized upgrade attempt: invalid token");
                        return Ok(warp::reply::with_status(
                            "Unauthorized".to_string(),
                            warp::http::StatusCode::UNAUTHORIZED,
                        ));
                    }
                }
            }
        }
    }

    match action {
        Some(name) => {
            match return_workload(name.clone(), namespace.clone()) {
                Ok(mut workload) => {
                    let target_version = latest_version
                        .or_else(|| Some(workload.latest_version.clone()))
                        .unwrap_or_default();
                    if target_version.is_empty() {
                        log::warn!("Cannot upgrade {} via ntfy: no latest_version in database", name);
                        return Ok(warp::reply::with_status(
                            format!("No version to upgrade to for {}. Please refresh first.", name),
                            warp::http::StatusCode::OK,
                        ));
                    }
                    workload.latest_version = target_version;
                    let wl = workload.clone();
                    let result = run_detached(async move {
                        run_git_operations(wl.clone()).await.map_err(|e| e.to_string())?;

                        if let Ok(settings) = Settings::new() {
                            if let Some(ref notifications) = settings.notifications {
                                if let Some(ref ntfy) = notifications.ntfy {
                                    schedule_rescan(wl.clone(), &ntfy.auto_rescan_delay, settings.system.registry_max_pages).await;
                                }
                            }
                        }
                        Ok::<(), String>(())
                    })
                    .await
                    .and_then(|r| r);
                    match result {
                        Ok(_) => {
                            Ok(warp::reply::with_status(
                                format!("Upgrade initiated for {}", name),
                                warp::http::StatusCode::OK,
                            ))
                        }
                        Err(e) => {
                            log::error!("GitOps failed for {}: {}", name, e);
                            Ok(warp::reply::with_status(
                                format!("Upgrade failed for {}: {}", name, e),
                                warp::http::StatusCode::OK,
                            ))
                        }
                    }
                }
                Err(_) => {
                    log::error!("Workload {} not found in DB", name);
                    Ok(warp::reply::with_status(
                        format!("Workload {} not found", name),
                        warp::http::StatusCode::OK,
                    ))
                }
            }
        }
        None => {
            Ok(warp::reply::with_status(
                "No action parameter provided".to_string(),
                warp::http::StatusCode::OK,
            ))
        }
    }
}

/// A status and an optional JSON body; `None` means an empty body.
type ApiReply = (warp::http::StatusCode, Option<serde_json::Value>);

fn error_reply(status: warp::http::StatusCode, text: impl Into<String>) -> ApiReply {
    (status, Some(json!({ "error": text.into() })))
}

fn invalid_name_reply() -> ApiReply {
    error_reply(
        warp::http::StatusCode::BAD_REQUEST,
        "invalid namespace or workload name",
    )
}

/// GET /api/poll-overrides: the switch, the limits and the unexpired overrides.
fn list_poll_overrides_reply(conn: &Connection, enabled: bool, now: DateTime<Utc>) -> ApiReply {
    match list_poll_overrides_with(conn) {
        Ok(overrides) => {
            let overrides: Vec<PollOverride> =
                overrides.into_iter().filter(|o| !is_expired(o, now)).collect();
            (
                warp::http::StatusCode::OK,
                Some(json!({
                    "enabled": enabled,
                    "min_minutes": MIN_INTERVAL_MINUTES,
                    "max_minutes": MAX_INTERVAL_MINUTES,
                    "default_expiry_hours": DEFAULT_EXPIRY_HOURS,
                    "min_expiry_hours": MIN_EXPIRY_HOURS,
                    "max_expiry_hours": MAX_EXPIRY_HOURS,
                    "overrides": overrides,
                })),
            )
        }
        Err(e) => error_reply(
            warp::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to list polling overrides: {}", e),
        ),
    }
}

/// PUT /api/poll-overrides/{namespace}/{name}: create or change an override.
fn put_poll_override_reply(
    conn: &Connection,
    enabled: bool,
    namespace: &str,
    name: &str,
    body: &[u8],
    now: DateTime<Utc>,
) -> ApiReply {
    if !valid_k8s_name(namespace) || !valid_k8s_name(name) {
        return invalid_name_reply();
    }
    if !enabled {
        return error_reply(
            warp::http::StatusCode::CONFLICT,
            "per-workload polling is disabled (system.poll_overrides_enabled = false)",
        );
    }
    let request = match parse_override_request(body) {
        Ok(request) => request,
        Err(e) => return error_reply(warp::http::StatusCode::BAD_REQUEST, e),
    };
    let save_failed = |e: rusqlite::Error| {
        error_reply(
            warp::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to save the polling override: {}", e),
        )
    };
    match last_stored_workload_with(conn, name, namespace) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return error_reply(
                warp::http::StatusCode::NOT_FOUND,
                format!("no scanned workload {}/{}", namespace, name),
            )
        }
        Err(e) => return save_failed(e),
    }
    let expires_at = expires_at_for(now, request.expires_in_hours);
    match upsert_poll_override_with(
        conn,
        name,
        namespace,
        request.interval_minutes,
        expires_at.as_deref(),
        &now.to_rfc3339(),
    ) {
        Ok(saved) => (warp::http::StatusCode::OK, Some(json!(saved))),
        Err(e) => save_failed(e),
    }
}

/// DELETE /api/poll-overrides/{namespace}/{name}: 204 whether or not it existed.
/// The switch does not apply.
fn delete_poll_override_reply(conn: &Connection, namespace: &str, name: &str) -> ApiReply {
    if !valid_k8s_name(namespace) || !valid_k8s_name(name) {
        return invalid_name_reply();
    }
    match delete_poll_override_with(conn, name, namespace) {
        Ok(_) => (warp::http::StatusCode::NO_CONTENT, None),
        Err(e) => error_reply(
            warp::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to remove the polling override: {}", e),
        ),
    }
}

/// Turns an `ApiReply` into a response: JSON body, or empty when `None`.
fn into_response(reply: ApiReply) -> warp::reply::Response {
    let (status, body) = reply;
    match body {
        Some(body) => warp::reply::with_status(warp::reply::json(&body), status).into_response(),
        None => warp::reply::with_status(warp::reply(), status).into_response(),
    }
}

/// Opens the app database, or a 500 reply saying why it could not.
fn open_database() -> Result<Connection, ApiReply> {
    open_db().map_err(|e| {
        error_reply(
            warp::http::StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to open the database: {}", e),
        )
    })
}

async fn handle_list_poll_overrides() -> Result<warp::reply::Response, Rejection> {
    let reply = match open_database() {
        Ok(conn) => list_poll_overrides_reply(&conn, poll_overrides_enabled(), Utc::now()),
        Err(reply) => reply,
    };
    Ok(into_response(reply))
}

async fn handle_put_poll_override<B: AsRef<[u8]>>(
    namespace: String,
    name: String,
    body: B,
) -> Result<warp::reply::Response, Rejection> {
    let reply = match open_database() {
        Ok(conn) => put_poll_override_reply(
            &conn,
            poll_overrides_enabled(),
            &namespace,
            &name,
            body.as_ref(),
            Utc::now(),
        ),
        Err(reply) => reply,
    };
    Ok(into_response(reply))
}

async fn handle_delete_poll_override(
    namespace: String,
    name: String,
) -> Result<warp::reply::Response, Rejection> {
    let reply = match open_database() {
        Ok(conn) => delete_poll_override_reply(&conn, &namespace, &name),
        Err(reply) => reply,
    };
    Ok(into_response(reply))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::client::{create_tables, insert_workload_with};
    use crate::models::{DigestStatus, UpdateStatus};
    use warp::http::StatusCode;

    const NS: &str = "ns-a";
    const NAME: &str = "app-b";

    fn fixed_now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-02T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn empty_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        create_tables(&conn).unwrap();
        conn
    }

    /// A database with one scan of `ns-a/app-b`.
    fn scanned_db() -> Connection {
        let conn = empty_db();
        let workload = Workload {
            name: NAME.to_string(),
            exclude_pattern: None,
            git_ops_repo: None,
            include_pattern: None,
            update_available: UpdateStatus::NotAvailable,
            git_directory: None,
            image: "example/app-b:1.0.0".to_string(),
            last_scanned: "2026-11-02T09:00:00Z".to_string(),
            namespace: NS.to_string(),
            current_version: "1.0.0".to_string(),
            latest_version: "1.0.0".to_string(),
            scan_exhausted: "False".to_string(),
            error: None,
            auto_upgrade: None,
            running_digest: None,
            registry_digest: None,
            digest_status: DigestStatus::Unknown,
            digest_changed_at: None,
            digest_policy: None,
        };
        insert_workload_with(&conn, &workload, 1).unwrap();
        conn
    }

    fn put(conn: &Connection, enabled: bool, body: &str) -> ApiReply {
        put_poll_override_reply(conn, enabled, NS, NAME, body.as_bytes(), fixed_now())
    }

    fn error_of(reply: &ApiReply) -> String {
        reply.1.as_ref().unwrap()["error"].as_str().unwrap().to_string()
    }

    #[test]
    fn list_poll_overrides_reply_has_switch_limits_and_rows() {
        let conn = scanned_db();
        upsert_poll_override_with(&conn, NAME, NS, 5, None, "2026-11-02T09:00:00+00:00").unwrap();
        let (status, body) = list_poll_overrides_reply(&conn, false, fixed_now());
        assert_eq!(status, StatusCode::OK);
        let body = body.unwrap();
        assert_eq!(body["enabled"], false);
        assert_eq!(body["min_minutes"], 1);
        assert_eq!(body["max_minutes"], 1440);
        assert_eq!(body["default_expiry_hours"], 12);
        assert_eq!(body["min_expiry_hours"], 1);
        assert_eq!(body["max_expiry_hours"], 720);
        let rows = body["overrides"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["name"], NAME);
        assert_eq!(rows[0]["namespace"], NS);
        assert_eq!(rows[0]["interval_minutes"], 5);
        assert_eq!(rows[0]["expires_at"], serde_json::Value::Null);
    }

    #[test]
    fn list_poll_overrides_reply_hides_expired_rows() {
        let conn = empty_db();
        let saved = "2026-11-01T00:00:00+00:00";
        upsert_poll_override_with(&conn, "gone", NS, 5, Some("2026-11-02T09:59:59+00:00"), saved).unwrap();
        upsert_poll_override_with(&conn, "edge", NS, 5, Some("2026-11-02T10:00:00+00:00"), saved).unwrap();
        upsert_poll_override_with(&conn, "kept", NS, 5, Some("2026-11-02T10:00:01+00:00"), saved).unwrap();
        let (status, body) = list_poll_overrides_reply(&conn, true, fixed_now());
        assert_eq!(status, StatusCode::OK);
        let body = body.unwrap();
        assert_eq!(body["enabled"], true);
        let names: Vec<&str> = body["overrides"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["kept"]);
    }

    #[test]
    fn put_poll_override_creates_then_changes() {
        let conn = scanned_db();
        let (status, body) = put(&conn, true, r#"{"interval_minutes": 5}"#);
        assert_eq!(status, StatusCode::OK);
        let body = body.unwrap();
        assert_eq!(body["name"], NAME);
        assert_eq!(body["namespace"], NS);
        assert_eq!(body["interval_minutes"], 5);
        assert_eq!(body["created_at"], fixed_now().to_rfc3339());

        let later = fixed_now() + chrono::Duration::minutes(3);
        let (status, body) = put_poll_override_reply(
            &conn,
            true,
            NS,
            NAME,
            br#"{"interval_minutes": 30, "expires_in_hours": 2}"#,
            later,
        );
        assert_eq!(status, StatusCode::OK);
        let body = body.unwrap();
        assert_eq!(body["interval_minutes"], 30);
        assert_eq!(body["created_at"], fixed_now().to_rfc3339());
        assert_eq!(body["updated_at"], later.to_rfc3339());
        assert_eq!(
            body["expires_at"],
            (later + chrono::Duration::hours(2)).to_rfc3339()
        );
        let stored = list_poll_overrides_with(&conn).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].interval_minutes, 30);
    }

    #[test]
    fn put_poll_override_sets_default_requested_or_no_expiry() {
        let now = fixed_now();
        let cases = [
            (r#"{"interval_minutes": 5}"#, Some((now + chrono::Duration::hours(12)).to_rfc3339())),
            (
                r#"{"interval_minutes": 5, "expires_in_hours": 48}"#,
                Some((now + chrono::Duration::hours(48)).to_rfc3339()),
            ),
            (r#"{"interval_minutes": 5, "expires_in_hours": null}"#, None),
        ];
        for (body, expected) in cases {
            let conn = scanned_db();
            let (status, reply) = put(&conn, true, body);
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(reply.unwrap()["expires_at"], json!(expected), "{body}");
            let stored = list_poll_overrides_with(&conn).unwrap();
            assert_eq!(stored[0].expires_at, expected, "{body}");
        }
    }

    #[test]
    fn put_poll_override_rejects_bad_names_and_bodies() {
        let conn = scanned_db();
        let good = br#"{"interval_minutes": 5}"#;
        for (namespace, name) in [("NS-A", NAME), (NS, "app_b"), ("", NAME), (NS, "-app")] {
            let reply = put_poll_override_reply(&conn, true, namespace, name, good, fixed_now());
            assert_eq!(reply.0, StatusCode::BAD_REQUEST, "{namespace}/{name}");
            assert_eq!(error_of(&reply), "invalid namespace or workload name");
        }
        // A bad name wins over the switch.
        let reply = put_poll_override_reply(&conn, false, "Bad", NAME, good, fixed_now());
        assert_eq!(reply.0, StatusCode::BAD_REQUEST);

        let bodies: [&[u8]; 5] = [
            b"\xff\xfe not json",
            b"{",
            br#"{"interval_minutes": 0}"#,
            br#"{"interval_minutes": 1441}"#,
            br#"{"interval_minutes": 5, "expires_in_hours": 721}"#,
        ];
        for body in bodies {
            let reply = put_poll_override_reply(&conn, true, NS, NAME, body, fixed_now());
            assert_eq!(reply.0, StatusCode::BAD_REQUEST);
            assert_eq!(error_of(&reply), parse_override_request(body).unwrap_err());
        }
        assert!(list_poll_overrides_with(&conn).unwrap().is_empty());
    }

    #[test]
    fn put_poll_override_needs_a_scanned_workload() {
        let conn = scanned_db();
        let reply = put_poll_override_reply(
            &conn,
            true,
            NS,
            "other-app",
            br#"{"interval_minutes": 5}"#,
            fixed_now(),
        );
        assert_eq!(reply.0, StatusCode::NOT_FOUND);
        assert_eq!(error_of(&reply), "no scanned workload ns-a/other-app");
        // Name and namespace swapped is a different workload.
        let reply = put_poll_override_reply(
            &conn,
            true,
            NAME,
            NS,
            br#"{"interval_minutes": 5}"#,
            fixed_now(),
        );
        assert_eq!(reply.0, StatusCode::NOT_FOUND);
        assert_eq!(error_of(&reply), "no scanned workload app-b/ns-a");
        assert!(list_poll_overrides_with(&conn).unwrap().is_empty());
    }

    #[test]
    fn put_poll_override_is_refused_when_disabled() {
        let conn = scanned_db();
        let reply = put(&conn, false, r#"{"interval_minutes": 5}"#);
        assert_eq!(reply.0, StatusCode::CONFLICT);
        assert_eq!(
            error_of(&reply),
            "per-workload polling is disabled (system.poll_overrides_enabled = false)"
        );
        // The switch is checked before the body.
        let reply = put(&conn, false, "not json");
        assert_eq!(reply.0, StatusCode::CONFLICT);
        assert!(list_poll_overrides_with(&conn).unwrap().is_empty());
    }

    #[test]
    fn delete_poll_override_is_idempotent_and_ignores_the_switch() {
        let conn = scanned_db();
        assert_eq!(put(&conn, true, r#"{"interval_minutes": 5}"#).0, StatusCode::OK);
        assert_eq!(
            delete_poll_override_reply(&conn, NS, NAME),
            (StatusCode::NO_CONTENT, None)
        );
        assert!(list_poll_overrides_with(&conn).unwrap().is_empty());
        assert_eq!(
            delete_poll_override_reply(&conn, NS, NAME),
            (StatusCode::NO_CONTENT, None)
        );
        let reply = delete_poll_override_reply(&conn, "Bad", NAME);
        assert_eq!(reply.0, StatusCode::BAD_REQUEST);
        assert_eq!(error_of(&reply), "invalid namespace or workload name");
    }

    fn list_route() -> impl Filter<Extract = (&'static str,), Error = Rejection> + Clone {
        workloads_list_path().map(|| "list")
    }

    #[tokio::test]
    async fn poll_override_routes_match_paths_and_methods() {
        let list = poll_overrides_list_path().and(warp::get()).map(|| "list".to_string());
        let set = poll_override_item_path()
            .and(warp::put())
            .map(|ns: String, name: String| format!("put {ns} {name}"));
        let remove = poll_override_item_path()
            .and(warp::delete())
            .map(|ns: String, name: String| format!("delete {ns} {name}"));

        let reply = warp::test::request()
            .method("GET")
            .path("/api/poll-overrides")
            .reply(&list)
            .await;
        assert_eq!(reply.status(), 200);
        assert_eq!(reply.body(), "list");
        for path in ["/api/poll-overrides/ns-a", "/api/poll-overrides/ns-a/app-b"] {
            assert!(!warp::test::request().method("GET").path(path).matches(&list).await);
        }
        assert!(
            !warp::test::request()
                .method("POST")
                .path("/api/poll-overrides")
                .matches(&list)
                .await
        );

        let reply = warp::test::request()
            .method("PUT")
            .path("/api/poll-overrides/ns-a/app-b")
            .reply(&set)
            .await;
        assert_eq!(reply.status(), 200);
        assert_eq!(reply.body(), "put ns-a app-b");
        let reply = warp::test::request()
            .method("DELETE")
            .path("/api/poll-overrides/ns-a/app-b")
            .reply(&remove)
            .await;
        assert_eq!(reply.status(), 200);
        assert_eq!(reply.body(), "delete ns-a app-b");

        for method in ["GET", "POST", "DELETE"] {
            assert!(
                !warp::test::request()
                    .method(method)
                    .path("/api/poll-overrides/ns-a/app-b")
                    .matches(&set)
                    .await,
                "{method} matched the PUT route"
            );
        }
        for method in ["GET", "POST", "PUT"] {
            assert!(
                !warp::test::request()
                    .method(method)
                    .path("/api/poll-overrides/ns-a/app-b")
                    .matches(&remove)
                    .await,
                "{method} matched the DELETE route"
            );
        }
        for path in ["/api/poll-overrides/ns-a", "/api/poll-overrides/ns-a/app-b/extra"] {
            assert!(!warp::test::request().method("PUT").path(path).matches(&set).await);
        }
    }

    type SharedDb = std::sync::Arc<std::sync::Mutex<Connection>>;

    /// The real PUT filter chain, answered from `db` at `fixed_now()`, with the
    /// SPA fallback behind it as in `start_api_server`. `Cargo.toml` stands in
    /// for index.html.
    fn put_chain(
        db: &SharedDb,
    ) -> impl Filter<Extract = (warp::reply::Response,), Error = Rejection> + Clone {
        let db = db.clone();
        let set = put_poll_override_request().map(move |ns: String, name: String, body| {
            let conn = db.lock().unwrap();
            into_response(put_poll_override_reply(
                &conn,
                true,
                &ns,
                &name,
                AsRef::<[u8]>::as_ref(&body),
                fixed_now(),
            ))
        });
        set.or(spa_fallback_route("Cargo.toml").map(Reply::into_response))
            .unify()
    }

    fn stored_count(db: &SharedDb) -> usize {
        list_poll_overrides_with(&db.lock().unwrap()).unwrap().len()
    }

    #[tokio::test]
    async fn put_chain_answers_invalid_json_with_400_error() {
        let db: SharedDb = std::sync::Arc::new(std::sync::Mutex::new(scanned_db()));
        let reply = warp::test::request()
            .method("PUT")
            .path("/api/poll-overrides/ns-a/app-b")
            .body("{not json")
            .reply(&put_chain(&db))
            .await;
        assert_eq!(reply.status(), 400);
        let body: serde_json::Value = serde_json::from_slice(reply.body()).unwrap();
        assert_eq!(
            body,
            json!({ "error": parse_override_request(b"{not json").unwrap_err() })
        );
        assert_eq!(stored_count(&db), 0);
    }

    #[tokio::test]
    async fn put_chain_stores_a_valid_body() {
        let db: SharedDb = std::sync::Arc::new(std::sync::Mutex::new(scanned_db()));
        let reply = warp::test::request()
            .method("PUT")
            .path("/api/poll-overrides/ns-a/app-b")
            .body(r#"{"interval_minutes": 5}"#)
            .reply(&put_chain(&db))
            .await;
        assert_eq!(reply.status(), 200);
        assert_eq!(stored_count(&db), 1);
    }

    #[tokio::test]
    async fn put_chain_refuses_a_body_over_1024_bytes() {
        let db: SharedDb = std::sync::Arc::new(std::sync::Mutex::new(scanned_db()));
        let body = format!(r#"{{"interval_minutes": 5, "pad": "{}"}}"#, "x".repeat(1024));
        let reply = warp::test::request()
            .method("PUT")
            .path("/api/poll-overrides/ns-a/app-b")
            .body(body)
            .reply(&put_chain(&db))
            .await;
        assert_eq!(reply.status(), 413);
        assert_eq!(stored_count(&db), 0);
    }

    #[tokio::test]
    async fn put_chain_refuses_a_body_without_content_length() {
        let db: SharedDb = std::sync::Arc::new(std::sync::Mutex::new(scanned_db()));
        let reply = warp::test::request()
            .method("PUT")
            .path("/api/poll-overrides/ns-a/app-b")
            .reply(&put_chain(&db))
            .await;
        assert_eq!(reply.status(), 411);
        assert_eq!(stored_count(&db), 0);
    }

    #[tokio::test]
    async fn spa_fallback_serves_get_and_head_only() {
        let fallback = spa_fallback_route("Cargo.toml");
        for method in ["GET", "HEAD"] {
            let reply = warp::test::request()
                .method(method)
                .path("/some/spa/page")
                .reply(&fallback)
                .await;
            assert_eq!(reply.status(), 200, "{method}");
        }
        for method in ["PUT", "POST", "DELETE", "PATCH"] {
            let reply = warp::test::request()
                .method(method)
                .path("/some/spa/page")
                .reply(&fallback)
                .await;
            assert_ne!(reply.status(), 200, "{method} got the SPA page");
        }
    }

    #[tokio::test]
    async fn detached_work_finishes_after_caller_is_dropped() {
        let (go_tx, go_rx) = tokio::sync::oneshot::channel::<()>();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<u32>();
        let caller = tokio::spawn(run_detached(async move {
            let _ = go_rx.await;
            let _ = done_tx.send(7);
            7u32
        }));
        // Let the caller start and spawn the work, then drop the caller.
        tokio::task::yield_now().await;
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        go_tx.send(()).unwrap();
        let done = tokio::time::timeout(std::time::Duration::from_secs(5), done_rx)
            .await
            .expect("work did not finish")
            .expect("work was dropped");
        assert_eq!(done, 7);
    }

    #[tokio::test]
    async fn detached_work_returns_its_value() {
        assert_eq!(run_detached(async { 3u8 }).await, Ok(3));
    }

    #[tokio::test]
    async fn detached_panic_becomes_err() {
        let result: Result<(), String> = run_detached(async { panic!("fake work failed") }).await;
        let err = result.unwrap_err();
        assert!(err.contains("panic"), "unexpected error: {err}");
    }

    #[tokio::test]
    async fn get_workloads_routes_to_list() {
        let reply = warp::test::request()
            .method("GET")
            .path("/api/workloads")
            .reply(&list_route())
            .await;
        assert_eq!(reply.status(), 200);
        assert_eq!(reply.body(), "list");
    }

    #[tokio::test]
    async fn get_workloads_does_not_match_sub_paths() {
        assert!(
            !warp::test::request()
                .method("GET")
                .path("/api/workloads/refresh-all")
                .matches(&workloads_list_path())
                .await
        );
    }

    #[tokio::test]
    async fn get_refresh_all_returns_status_not_list() {
        let state = RefreshState::new();
        state.set_total(4);
        state.inc_scanned();
        let routes = list_route()
            .map(|r| Box::new(r) as Box<dyn Reply>)
            .or(refresh_status_route(&state).map(|r| Box::new(r) as Box<dyn Reply>));
        let reply = warp::test::request()
            .method("GET")
            .path("/api/workloads/refresh-all")
            .reply(&routes)
            .await;
        assert_eq!(reply.status(), 200);
        let body: serde_json::Value = serde_json::from_slice(reply.body()).unwrap();
        assert_eq!(
            body,
            json!({
                "running": false,
                "scanned": 1,
                "total": 4,
                "started_at": null,
                "finished_at": null,
                "error": null
            })
        );
    }

    #[tokio::test]
    async fn get_refresh_all_rejects_post() {
        let state = RefreshState::new();
        assert!(
            !warp::test::request()
                .method("POST")
                .path("/api/workloads/refresh-all")
                .matches(&refresh_status_route(&state))
                .await
        );
    }

    #[tokio::test]
    async fn refresh_started_reply_is_202_with_status_json() {
        let status = RefreshStatus {
            running: true,
            started_at: Some("2026-01-01T00:00:00+00:00".to_string()),
            ..RefreshStatus::default()
        };
        let route = warp::any().map(move || refresh_started_reply(&status));
        let reply = warp::test::request().method("POST").reply(&route).await;
        assert_eq!(reply.status(), 202);
        let body: serde_json::Value = serde_json::from_slice(reply.body()).unwrap();
        assert_eq!(body["running"], true);
        assert_eq!(body["scanned"], 0);
        assert_eq!(body["started_at"], "2026-01-01T00:00:00+00:00");
    }
}
