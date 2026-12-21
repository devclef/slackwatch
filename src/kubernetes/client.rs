// kubernetes/client.rs
use crate::models::{DigestStatus, UpdateStatus, Workload};
use futures::future::join_all;
use k8s_openapi::api::core::v1::Pod;
use oci_distribution::Reference;
use kube::{
    api::{Api, ListParams},
    Client as KubeClient, Error as KubeError, ResourceExt,
};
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
    for pod in pods {
        if let Some(workload) = create_workload_from_pod(pod).await {
            if workload.name == request_name && workload.namespace == request_namespace {
                return Ok(workload);
            }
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
    let futures: Vec<_> = pods
        .into_iter()
        .map(|pod| create_workload_from_pod(pod.clone()))
        .collect();

    // Await all futures and filter out None values
    let workloads: Vec<Workload> = join_all(futures)
        .await
        .into_iter()
        .flatten()
        .collect();

    Ok(workloads)
}
