// kubernetes/client.rs
use crate::models::{DigestStatus, UpdateStatus, Workload};
use futures::future::join_all;
use k8s_openapi::api::core::v1::Pod;
use oci_distribution::Reference;
use kube::{
    api::{Api, ListParams},
    Client as KubeClient, Error as KubeError, ResourceExt,
};
use std::cmp::Reverse;
use std::collections::BTreeMap;

pub struct Client {
    kube_client: KubeClient,
}

impl Client {
    pub async fn new() -> Result<Self, KubeError> {
        let kube_client = KubeClient::try_default().await?;
        Ok(Client { kube_client })
    }

    pub async fn list_pods(&self) -> Result<Vec<Pod>, KubeError> {
        let pods: Api<Pod> = Api::all(self.kube_client.clone());
        pods.list(&ListParams::default())
            .await
            .map(|pod_list| pod_list.items)
    }
}

/// The tag of an image reference; `latest` when it has none.
fn image_tag(image: &str) -> String {
    match Reference::try_from(image) {
        Ok(reference) => reference.tag().unwrap_or("latest").to_string(),
        Err(_) => {
            // Only the last path segment can hold a tag, so a registry port is not one.
            let last = image.rsplit('/').next().unwrap_or(image);
            let last = last.split('@').next().unwrap_or(last);
            last.split(':').nth(1).unwrap_or("latest").to_string()
        }
    }
}

/// The `sha256:<hex>` after `@` in an `imageID`.
fn digest_in_image_id(image_id: &str) -> Option<String> {
    let (_, hex) = image_id.rsplit_once("@sha256:")?;
    if hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(format!("sha256:{hex}"))
    } else {
        None
    }
}

/// The digest the named container of `pod` runs, when the runtime reports one.
fn running_digest_of(pod: &Pod, container: &str) -> Option<String> {
    pod.status
        .as_ref()?
        .container_statuses
        .as_ref()?
        .iter()
        .find(|status| status.name == container)
        .and_then(|status| digest_in_image_id(&status.image_id))
}

/// False for pods that have finished (`Succeeded`, `Failed`) or are being deleted.
fn pod_is_live(pod: &Pod) -> bool {
    if pod.metadata.deletion_timestamp.is_some() {
        return false;
    }
    let phase = pod.status.as_ref().and_then(|status| status.phase.as_deref());
    !matches!(phase, Some("Succeeded") | Some("Failed"))
}

/// True when the pod carries `slackwatch.enable: "true"`.
fn pod_is_enabled(pod: &Pod) -> bool {
    pod.metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get("slackwatch.enable"))
        .is_some_and(|v| v == "true")
}

/// The workload key of a pod: its namespace and first container name.
fn workload_key(pod: &Pod) -> Option<(String, String)> {
    let namespace = pod.metadata.namespace.clone()?;
    let container = pod.spec.as_ref()?.containers.first()?.name.clone();
    Some((namespace, container))
}

/// Whether `a` should be picked over `b` for the same workload: a `Running`
/// pod first, then the newest `creationTimestamp`, then the smaller pod name.
fn pod_ranks_above(a: &Pod, b: &Pod) -> bool {
    fn rank(p: &Pod) -> (bool, Option<chrono::DateTime<chrono::Utc>>, Reverse<&str>) {
        let running = p.status.as_ref().and_then(|s| s.phase.as_deref()) == Some("Running");
        let created = p.metadata.creation_timestamp.as_ref().map(|t| t.0);
        let name = p.metadata.name.as_deref().unwrap_or("");
        (running, created, Reverse(name))
    }
    rank(a) > rank(b)
}

/// Keeps one pod per (namespace, first container name), picked by
/// `pod_ranks_above`, sorted by namespace then name. Pods without a key are dropped.
fn pick_pods(pods: Vec<Pod>) -> Vec<Pod> {
    let mut best: BTreeMap<(String, String), Pod> = BTreeMap::new();
    for pod in pods {
        let Some(key) = workload_key(&pod) else {
            continue;
        };
        match best.get(&key) {
            Some(current) if !pod_ranks_above(&pod, current) => {}
            _ => {
                best.insert(key, pod);
            }
        }
    }
    best.into_values().collect()
}

/// The live, enabled pods that slackwatch scans as workloads, one per key.
fn scannable_pods(pods: Vec<Pod>) -> Vec<Pod> {
    pick_pods(
        pods.into_iter()
            .filter(|p| pod_is_live(p) && pod_is_enabled(p))
            .collect(),
    )
}

/// The pod chosen for the workload `name` in `namespace`, by the same rule as the full scan.
fn pick_specific_pod(pods: Vec<Pod>, name: &str, namespace: &str) -> Option<Pod> {
    scannable_pods(pods).into_iter().find(|p| {
        workload_key(p).is_some_and(|(ns, n)| ns == namespace && n == name)
    })
}

async fn create_workload_from_pod(pod: Pod) -> Option<Workload> {
    let annotations = pod.metadata.annotations.as_ref()?;
    if annotations.get("slackwatch.enable") != Some(&"true".to_string()) {
        return None;
    }

    let namespace = pod.metadata.namespace.as_ref()?;
    let spec = pod.spec.as_ref()?;
    let container = spec.containers.first()?;
    let name = container.name.clone();
    let image = container.image.clone().unwrap_or_default();
    let current_version = image_tag(&image);
    let running_digest = running_digest_of(&pod, &name);

Some(Workload {
         name,
         namespace: namespace.clone(),
         image,
         current_version,
         latest_version: String::new(), // Computed during scan via parse_tags
         exclude_pattern: annotations.get("slackwatch.exclude").cloned(),
         include_pattern: annotations.get("slackwatch.include").cloned(),
         git_ops_repo: annotations.get("slackwatch.repo").cloned(),
         git_directory: annotations.get("slackwatch.directory").cloned(),
         update_available: UpdateStatus::NotAvailable, // Default value, adjust as needed
         last_scanned: chrono::Utc::now().to_rfc3339(),
         scan_exhausted: "False".to_string(),
         error: None,
         auto_upgrade: annotations.get("slackwatch.autoupgrade").cloned(),
         running_digest,
         registry_digest: None,
         digest_status: DigestStatus::Unknown,
         digest_changed_at: None,
         digest_policy: annotations.get("slackwatch.digest").cloned(),
     })
 }

pub async fn find_specific_workload(
    request_name: &str,
    request_namespace: &str,
) -> Result<Workload, KubeError> {
    let client = Client::new().await?;
    let pods = client.list_pods().await?;
    if let Some(pod) = pick_specific_pod(pods, request_name, request_namespace) {
        if let Some(workload) = create_workload_from_pod(pod).await {
            return Ok(workload);
        }
    }
    Err(KubeError::Api(kube::error::ErrorResponse {
        code: 404,
        message: "Workload not found".to_string(),
        reason: "Not Found".to_string(),
        status: "Failure".to_string(),
    }))
}

pub async fn find_enabled_workloads() -> Result<Vec<Workload>, KubeError> {
    let client = Client::new().await?;
    let pods = client.list_pods().await?;

    // Map pods to a Vec of Futures
    let futures: Vec<_> = scannable_pods(pods)
        .into_iter()
        .map(create_workload_from_pod)
        .collect();

    // Await all futures and filter out None values
    let workloads: Vec<Workload> = join_all(futures)
        .await
        .into_iter()
        .flatten()
        .collect();

    Ok(workloads)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HEX_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HEX_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    /// Builds a pod with the given containers `(name, image, imageID)`.
    /// `with_status` false leaves `status` out entirely.
    fn pod(
        annotations: serde_json::Value,
        containers: &[(&str, &str, &str)],
        with_status: bool,
    ) -> Pod {
        let specs: Vec<_> = containers
            .iter()
            .map(|(n, i, _)| json!({ "name": n, "image": i }))
            .collect();
        let statuses: Vec<_> = containers
            .iter()
            .map(|(n, i, id)| {
                json!({ "name": n, "image": i, "imageID": id, "ready": true, "restartCount": 0 })
            })
            .collect();
        let mut value = json!({
            "metadata": { "name": "p", "namespace": "ns", "annotations": annotations },
            "spec": { "containers": specs },
        });
        if with_status {
            value["status"] = json!({ "containerStatuses": statuses });
        }
        serde_json::from_value(value).expect("valid pod")
    }

    /// Returns `p` with `value` set at the JSON `path` (for example `["status", "phase"]`).
    fn with_field(p: Pod, path: &[&str], value: serde_json::Value) -> Pod {
        let mut json = serde_json::to_value(p).expect("pod to json");
        let mut node = &mut json;
        for key in path {
            node = &mut node[*key];
        }
        *node = value;
        serde_json::from_value(json).expect("valid pod")
    }

    fn with_phase(p: Pod, phase: &str) -> Pod {
        with_field(p, &["status", "phase"], json!(phase))
    }

    fn with_deletion_timestamp(p: Pod, at: &str) -> Pod {
        with_field(p, &["metadata", "deletionTimestamp"], json!(at))
    }

    fn with_namespace(p: Pod, namespace: &str) -> Pod {
        with_field(p, &["metadata", "namespace"], json!(namespace))
    }

    fn with_pod_name(p: Pod, name: &str) -> Pod {
        with_field(p, &["metadata", "name"], json!(name))
    }

    fn with_creation_timestamp(p: Pod, at: &str) -> Pod {
        with_field(p, &["metadata", "creationTimestamp"], json!(at))
    }

    fn enabled_pod() -> Pod {
        pod(
            json!({ "slackwatch.enable": "true" }),
            &[("app", "reg/app:1.0.0", "")],
            true,
        )
    }

    #[test]
    fn pod_is_live_drops_finished_pods() {
        assert!(!pod_is_live(&with_phase(enabled_pod(), "Succeeded")));
        assert!(!pod_is_live(&with_phase(enabled_pod(), "Failed")));
    }

    #[test]
    fn pod_is_live_drops_terminating_pods() {
        let p = with_deletion_timestamp(enabled_pod(), "2026-01-02T03:04:05Z");
        assert!(!pod_is_live(&p));
        let p = with_phase(p, "Running");
        assert!(!pod_is_live(&p));
    }

    #[test]
    fn pod_is_live_keeps_running_pending_unknown_and_statusless_pods() {
        assert!(pod_is_live(&with_phase(enabled_pod(), "Running")));
        assert!(pod_is_live(&with_phase(enabled_pod(), "Pending")));
        assert!(pod_is_live(&with_phase(enabled_pod(), "Unknown")));
        assert!(pod_is_live(&enabled_pod()));
        let statusless = pod(json!({}), &[("app", "reg/app:1", "")], false);
        assert!(pod_is_live(&statusless));
    }

    #[test]
    fn pod_setters_change_only_their_field() {
        let p = with_creation_timestamp(
            with_pod_name(with_namespace(enabled_pod(), "other"), "app-7f9c"),
            "2026-01-02T03:04:05Z",
        );
        assert_eq!(p.metadata.namespace.as_deref(), Some("other"));
        assert_eq!(p.metadata.name.as_deref(), Some("app-7f9c"));
        assert!(p.metadata.creation_timestamp.is_some());
        assert!(p.metadata.deletion_timestamp.is_none());
        assert_eq!(
            p.metadata
                .annotations
                .as_ref()
                .and_then(|a| a.get("slackwatch.enable"))
                .map(String::as_str),
            Some("true")
        );
    }

    /// An enabled `app` pod named `pod_name` on `tag`, in `phase`, created at `created`.
    fn replica(pod_name: &str, tag: &str, phase: &str, created: &str) -> Pod {
        let p = pod(
            json!({ "slackwatch.enable": "true" }),
            &[("app", &format!("reg/app:{tag}"), "")],
            true,
        );
        with_creation_timestamp(with_phase(with_pod_name(p, pod_name), phase), created)
    }

    fn picked(pods: Vec<Pod>) -> Vec<(String, String, String)> {
        scannable_pods(pods)
            .into_iter()
            .map(|p| {
                let image = p.spec.as_ref().unwrap().containers[0].image.clone().unwrap();
                (
                    p.metadata.namespace.clone().unwrap(),
                    p.metadata.name.clone().unwrap(),
                    image_tag(&image),
                )
            })
            .collect()
    }

    #[test]
    fn three_replicas_give_one_workload() {
        let pods = vec![
            replica("app-a", "1.0.0", "Running", "2026-01-01T00:00:00Z"),
            replica("app-b", "1.0.0", "Running", "2026-01-01T00:00:00Z"),
            replica("app-c", "1.0.0", "Running", "2026-01-01T00:00:00Z"),
        ];
        assert_eq!(
            picked(pods),
            vec![("ns".into(), "app-a".into(), "1.0.0".into())]
        );
    }

    #[test]
    fn running_pod_beats_newer_pending_pod() {
        let pods = vec![
            replica("app-new", "13.4.2", "Pending", "2026-02-01T00:00:00Z"),
            replica("app-old", "13.4.1", "Running", "2026-01-01T00:00:00Z"),
        ];
        assert_eq!(picked(pods)[0].2, "13.4.1");
    }

    #[test]
    fn newer_running_pod_beats_leftover_running_pod() {
        let pods = vec![
            replica("app-left", "13.4.0", "Running", "2026-01-01T00:00:00Z"),
            replica("app-new", "13.4.1", "Running", "2026-02-01T00:00:00Z"),
        ];
        assert_eq!(picked(pods)[0].2, "13.4.1");
    }

    #[test]
    fn pick_does_not_depend_on_input_order() {
        let pods = vec![
            replica("app-b", "13.4.0", "Running", "2026-01-01T00:00:00Z"),
            replica("app-a", "13.4.1", "Running", "2026-01-01T00:00:00Z"),
            replica("app-c", "13.4.2", "Pending", "2026-03-01T00:00:00Z"),
            with_namespace(
                replica("app-d", "2.0.0", "Running", "2026-01-01T00:00:00Z"),
                "aaa",
            ),
        ];
        let mut reversed = pods.clone();
        reversed.reverse();
        let forward = picked(pods);
        assert_eq!(forward, picked(reversed));
        assert_eq!(
            forward,
            vec![
                ("aaa".into(), "app-d".into(), "2.0.0".into()),
                ("ns".into(), "app-a".into(), "13.4.1".into()),
            ]
        );
    }

    #[test]
    fn same_container_name_in_two_namespaces_gives_two_workloads() {
        let pods = vec![
            with_namespace(replica("app-1", "1.0.0", "Running", "2026-01-01T00:00:00Z"), "one"),
            with_namespace(replica("app-2", "2.0.0", "Running", "2026-01-01T00:00:00Z"), "two"),
        ];
        let got = picked(pods);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, "one");
        assert_eq!(got[1].0, "two");
    }

    #[test]
    fn pick_skips_finished_and_unannotated_pods() {
        let unannotated = with_creation_timestamp(
            with_phase(
                with_pod_name(pod(json!({}), &[("app", "reg/app:9.9.9", "")], true), "app-z"),
                "Running",
            ),
            "2026-05-01T00:00:00Z",
        );
        let pods = vec![
            replica("app-done", "13.4.2", "Succeeded", "2026-04-01T00:00:00Z"),
            unannotated,
            replica("app-live", "13.4.1", "Running", "2026-01-01T00:00:00Z"),
        ];
        assert_eq!(picked(pods)[0].1, "app-live");
    }

    #[test]
    fn specific_pick_follows_same_rule() {
        let pods = vec![
            replica("app-new", "13.4.2", "Pending", "2026-03-01T00:00:00Z"),
            replica("app-left", "13.4.0", "Running", "2026-01-01T00:00:00Z"),
            replica("app-cur", "13.4.1", "Running", "2026-02-01T00:00:00Z"),
            with_namespace(replica("app-x", "1.0.0", "Running", "2026-04-01T00:00:00Z"), "other"),
        ];
        let mut reversed = pods.clone();
        reversed.reverse();
        for list in [pods, reversed] {
            let p = pick_specific_pod(list, "app", "ns").expect("pod");
            assert_eq!(p.metadata.name.as_deref(), Some("app-cur"));
        }
        let none = pick_specific_pod(
            vec![replica("app-a", "1.0.0", "Running", "2026-01-01T00:00:00Z")],
            "app",
            "missing",
        );
        assert!(none.is_none());
    }

    #[test]
    fn image_tag_handles_ports_digests_and_missing_tags() {
        assert_eq!(image_tag("nginx:1.25.3"), "1.25.3");
        assert_eq!(image_tag("ghcr.io/org/app:v2.0.0"), "v2.0.0");
        assert_eq!(image_tag("registry.local:5000/app:1.2.3"), "1.2.3");
        assert_eq!(
            image_tag(&format!("ghcr.io/org/app:1.2.3@sha256:{HEX_A}")),
            "1.2.3"
        );
        assert_eq!(
            image_tag(&format!("ghcr.io/org/app@sha256:{HEX_A}")),
            "latest"
        );
        assert_eq!(image_tag("nginx"), "latest");
    }

    #[test]
    fn digest_in_image_id_accepts_only_repo_digests() {
        let want = Some(format!("sha256:{HEX_A}"));
        assert_eq!(
            digest_in_image_id(&format!("ghcr.io/org/app@sha256:{HEX_A}")),
            want
        );
        assert_eq!(
            digest_in_image_id(&format!("docker-pullable://nginx@sha256:{HEX_A}")),
            want
        );
        assert_eq!(digest_in_image_id(&format!("docker://sha256:{HEX_A}")), None);
        assert_eq!(digest_in_image_id(&format!("sha256:{HEX_A}")), None);
        assert_eq!(digest_in_image_id(""), None);
        assert_eq!(digest_in_image_id("repo@sha256:abc"), None);
    }

    #[test]
    fn running_digest_of_matches_container_by_name() {
        let first = format!("reg/one@sha256:{HEX_A}");
        let second = format!("reg/two@sha256:{HEX_B}");
        let p = pod(
            json!({}),
            &[("one", "reg/one:1", &first), ("two", "reg/two:2", &second)],
            true,
        );
        assert_eq!(running_digest_of(&p, "one"), Some(format!("sha256:{HEX_A}")));
        assert_eq!(running_digest_of(&p, "two"), Some(format!("sha256:{HEX_B}")));
        assert_eq!(running_digest_of(&p, "three"), None);
    }

    #[test]
    fn running_digest_of_is_none_without_status() {
        let id = format!("reg/one@sha256:{HEX_A}");
        let p = pod(json!({}), &[("one", "reg/one:1", &id)], false);
        assert_eq!(running_digest_of(&p, "one"), None);
    }

    #[tokio::test]
    async fn workload_without_annotation_or_status_has_no_digest_fields() {
        let p = pod(
            json!({ "slackwatch.enable": "true" }),
            &[("app", "reg/app:1.0.0", "")],
            false,
        );
        let w = create_workload_from_pod(p).await.expect("workload");
        assert_eq!(w.current_version, "1.0.0");
        assert_eq!(w.running_digest, None);
        assert_eq!(w.digest_policy, None);
    }

    #[tokio::test]
    async fn workload_carries_running_digest_and_policy() {
        let id = format!("reg/app@sha256:{HEX_B}");
        let p = pod(
            json!({ "slackwatch.enable": "true", "slackwatch.digest": "notify" }),
            &[("app", "reg/app:1.0.0", &id)],
            true,
        );
        let w = create_workload_from_pod(p).await.expect("workload");
        assert_eq!(w.running_digest, Some(format!("sha256:{HEX_B}")));
        assert_eq!(w.digest_policy.as_deref(), Some("notify"));
    }
}
