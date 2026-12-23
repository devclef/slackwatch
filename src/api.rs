use warp::{Filter, Rejection, Reply};
use warp::filters::cors::cors;
use warp::http::Method;
use serde_json::json;
use std::collections::HashMap;
use std::future::Future;
use crate::models::Workload;
use crate::config::{Settings, DEFAULT_REGISTRY_MAX_PAGES};
use crate::services::refresh::{RefreshState, RefreshStatus};
use crate::services::workloads::{start_full_refresh, update_single_workload};
use crate::gitops::run_git_operations;
use crate::services::scheduler::next_schedule_time;
use crate::database::client::{return_all_workloads, return_workload};
use crate::notifications::ntfy::{notify_commit, schedule_rescan};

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

    // Serve static files from the frontend/dist directory
    let static_files = warp::fs::dir("frontend/dist");

    // Fallback route for SPA - serve index.html for any other route
    let spa_fallback = warp::any()
        .and(warp::fs::file("frontend/dist/index.html"));

    // Combine all routes
    let routes = get_workloads
        .or(update_workload)
        .or(upgrade_workload)
        .or(refresh_all)
        .or(refresh_status)
        .or(get_settings)
        .or(get_next_schedule)
        .or(ntfy_callback)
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
                        let _ = notify_commit(&wl).await;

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

#[cfg(test)]
mod tests {
    use super::*;

    fn list_route() -> impl Filter<Extract = (&'static str,), Error = Rejection> + Clone {
        workloads_list_path().map(|| "list")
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
