use crate::config::{GitopsConfig, Settings};
use crate::models::{is_sha256_digest, short_digest, Workload};
use git2::{
    Commit, Cred, ErrorCode, IndexAddOption, PushOptions, RemoteCallbacks, Repository, Signature,
};
use serde_yaml_ng::value::TaggedValue;
use serde_yaml_ng::Value as YamlValue;
use oci_distribution::Reference;
use walkdir::WalkDir;
use std::error::Error;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use k8s_openapi::api::apps::v1::{Deployment, StatefulSet};
use crate::notifications::ntfy::notify_commit;

fn parse_k8s_yaml<T: serde::de::DeserializeOwned>(contents: &str) -> Result<T, String> {
    let yaml: YamlValue =
        serde_yaml_ng::from_str(contents).map_err(|e| format!("YAML parse error: {}", e))?;
    let fixed = fix_octal_strings(&yaml);
    let json = serde_json::to_value(&fixed)
        .map_err(|e| format!("YAML→JSON conversion error: {}", e))?;
    serde_json::from_value(json).map_err(|e| format!("K8s deserialization error: {}", e))
}

fn fix_octal_strings(v: &YamlValue) -> YamlValue {
    match v {
        YamlValue::Mapping(m) => {
            let mapped = m.iter().map(|(k, val)| (k.clone(), fix_octal_strings(val)));
            YamlValue::Mapping(mapped.collect())
        }
        YamlValue::Sequence(s) => {
            YamlValue::Sequence(s.iter().map(fix_octal_strings).collect())
        }
        YamlValue::Number(_) | YamlValue::Bool(_) | YamlValue::Null => v.clone(),
        YamlValue::String(s) => {
            if let Some(n) = s.strip_prefix("0o") {
                if let Ok(val) = i64::from_str_radix(n, 8) {
                    return YamlValue::Number(serde_yaml_ng::Number::from(val));
                }
            }
            if s.len() >= 2
                && s.starts_with('0')
                && s[1..].chars().all(|c| c.is_ascii_digit())
            {
                if let Ok(val) = i64::from_str_radix(s, 8) {
                    return YamlValue::Number(serde_yaml_ng::Number::from(val));
                }
            }
            v.clone()
        }
        YamlValue::Tagged(t) => {
            YamlValue::Tagged(Box::new(TaggedValue {
                tag: t.tag.clone(),
                value: fix_octal_strings(&t.value),
            }))
        }
    }
}

fn load_settings() -> Result<Vec<GitopsConfig>, String> {
    let settings = Settings::new().unwrap_or_else(|err| {
        log::error!("Failed to load settings: {}", err);
        panic!("Failed to load settings: {}", err);
    });
    if let Some(gitops_config) = settings.gitops {
        Ok(gitops_config.clone())
    } else {
        Err("No Gitops Config Found".to_string())
    }
}

fn delete_local_repo() -> Result<(), std::io::Error> {
    let local_path = Path::new("/tmp/repos/");
    if local_path.exists() {
        std::fs::remove_dir_all(local_path)?;
    }
    Ok(())
}

fn clone_or_open_repo(
    repo_url: &str,
    repo_path: &Path,
    access_token: &str,
) -> Result<Repository, git2::Error> {
    match Repository::open(repo_path) {
        Ok(repo) => Ok(repo),
        Err(e) if e.code() == ErrorCode::NotFound => {
            let mut cb = RemoteCallbacks::new();
            log::info!("Setting credentials");
            cb.credentials(move |_url, _username, _allowed_types| {
                Cred::userpass_plaintext("x-access-token", access_token)
            });
            log::info!("Setting credentials Done");

            let mut fo = git2::FetchOptions::new();
            fo.remote_callbacks(cb);

            let mut builder = git2::build::RepoBuilder::new();
            builder.fetch_options(fo);
            log::info!("Building repo");
            log::info!("Repo URL: {}", repo_url);
            log::info!("Repo Path: {:?}", repo_path);
            builder.clone(repo_url, repo_path)
        }
        Err(e) => Err(e),
    }
}

fn extract_base_image(image: &str) -> &str {
    let without_digest = if let Some(idx) = image.find('@') {
        &image[..idx]
    } else {
        image
    };
    let after_slash = without_digest.rsplit('/').next().unwrap_or(without_digest);
    if let Some(colon_pos) = after_slash.find(':') {
        let colon_idx = without_digest.len() - after_slash.len() + colon_pos;
        &without_digest[..colon_idx]
    } else {
        without_digest
    }
}

/// `<repository>:<tag>@<digest>` for the tag `image` follows. `None` when
/// `image` has no tag to follow or `digest` is not a sha256 digest.
pub(crate) fn pinned_image(image: &str, digest: &str) -> Option<String> {
    if !is_sha256_digest(digest) {
        return None;
    }
    let reference = Reference::try_from(image).ok()?;
    let tag = reference.tag()?;
    Some(format!("{}:{}@{}", extract_base_image(image), tag, digest))
}

/// The directory of the workload's manifests in the clone: the
/// `slackwatch.directory` value, or the workload name when it is absent or
/// empty.
fn manifest_dir(local_path: &Path, workload: &Workload) -> PathBuf {
    match workload.git_directory.as_deref() {
        Some(directory) if !directory.is_empty() => {
            log::info!("git directory: {:?}", directory);
            local_path.join(directory)
        }
        _ => {
            log::info!("No git directory specified for workload: {}", workload.name);
            local_path.join(&workload.name)
        }
    }
}

/// Which containers to change in the manifests, and to what.
struct ImageEdit<'a> {
    base_image: &'a str,
    /// Only containers following this tag; `None` for every tag.
    only_tag: Option<&'a str>,
    new_image: &'a str,
}

impl ImageEdit<'_> {
    fn matches(&self, container_image: &str) -> bool {
        extract_base_image(container_image) == self.base_image
            && self.only_tag.is_none_or(|tag| {
                Reference::try_from(container_image).is_ok_and(|r| r.tag() == Some(tag))
            })
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct EditCount {
    /// Containers the edit applies to.
    matched: usize,
    /// Those whose image string was different before.
    changed: usize,
}

/// Set `workload`'s image to its `latest_version` in its manifests below
/// `local_path`. Returns the manifest directory searched and the count.
fn edit_files(local_path: &Path, workload: &Workload) -> (PathBuf, EditCount) {
    let base_image = extract_base_image(&workload.image);
    let new_image = format!("{}:{}", base_image, workload.latest_version);
    log::info!("Base image: {base_image}");
    log::info!("New image: {new_image}");
    let dir = manifest_dir(local_path, workload);
    let count = edit_images(
        &dir,
        &ImageEdit {
            base_image,
            only_tag: None,
            new_image: &new_image,
        },
    );
    (dir, count)
}

/// The value of `line` if it is `key: value`, without quotes or a trailing
/// comment. `None` for another key and for an empty value.
fn yaml_scalar<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let value = line.trim_start().strip_prefix(key)?.strip_prefix(':')?;
    if !value.starts_with([' ', '\t']) {
        return None;
    }
    let value = value.trim();
    let value = match value.chars().next()? {
        quote @ ('"' | '\'') => value[1..].split(quote).next()?,
        '#' => return None,
        _ => value.split(" #").next()?.trim_end(),
    };
    (!value.is_empty()).then_some(value)
}

/// Apply `edit` to the `repository:` / `tag:` pairs of a Helm values file,
/// which charts join into `<repository>:<tag>`. Works on the text, so that
/// comments and formatting survive. Returns the new text and the count.
fn edit_helm_values(contents: &str, edit: &ImageEdit) -> (String, EditCount) {
    let mut count = EditCount::default();
    let mut lines: Vec<String> = contents.split_inclusive('\n').map(str::to_string).collect();
    let indent = |line: &str| line.len() - line.trim_start().len();
    let is_content = |line: &str| {
        let line = line.trim_start();
        !line.is_empty() && !line.starts_with('#')
    };

    for i in 0..lines.len() {
        if yaml_scalar(&lines[i], "repository") != Some(edit.base_image) {
            continue;
        }
        let depth = indent(&lines[i]);
        // Siblings end at the first less indented line in either direction.
        let in_block = |j: &usize| !is_content(&lines[*j]) || indent(&lines[*j]) >= depth;
        let is_tag = |j: &usize| {
            indent(&lines[*j]) == depth && yaml_scalar(&lines[*j], "tag").is_some()
        };
        let Some(j) = (i + 1..lines.len())
            .take_while(in_block)
            .find(is_tag)
            .or_else(|| (0..i).rev().take_while(in_block).find(is_tag))
        else {
            continue;
        };
        let tag = yaml_scalar(&lines[j], "tag").unwrap_or_default().to_string();
        let image = format!("{}:{}", edit.base_image, tag);
        if !edit.matches(&image) {
            continue;
        }
        count.matched += 1;
        if image == edit.new_image {
            continue;
        }
        let Some(new_tag) = edit
            .new_image
            .strip_prefix(edit.base_image)
            .and_then(|rest| rest.strip_prefix(':'))
        else {
            continue;
        };
        let (key, value) = lines[j].split_at(depth + "tag:".len());
        let value = if value.contains(&format!("\"{tag}\"")) || value.contains(&format!("'{tag}'")) {
            value.replacen(&tag, new_tag, 1)
        } else {
            value.replacen(&tag, &format!("\"{new_tag}\""), 1)
        };
        lines[j] = format!("{key}{value}");
        count.changed += 1;
    }
    (lines.concat(), count)
}

/// Apply `edit` to every Deployment and StatefulSet below `dir`, and for a
/// digest pin (`only_tag`) to Helm values too. Only files with a changed
/// image are written, since writing a manifest re-serialises it.
fn edit_images(dir: &Path, edit: &ImageEdit) -> EditCount {
    let mut count = EditCount::default();
    for entry in WalkDir::new(dir).into_iter().filter_map(|e| e.ok()) {
        log::info!("Entry: {:?}", entry.path());
        if entry.path().extension().unwrap_or_default() == "yaml" {
            log::info!("YAML file found: {:?}", entry.path());
            let mut file = File::open(entry.path()).unwrap();
            let mut contents = String::new();
            file.read_to_string(&mut contents).unwrap();
            if edit.only_tag.is_some() {
                let (updated, values) = edit_helm_values(&contents, edit);
                if values.changed > 0 {
                    log::info!("Updating Helm values in file: {:?}", entry.path());
                    std::fs::write(entry.path(), updated).unwrap();
                }
                count.matched += values.matched;
                count.changed += values.changed;
                if values.matched > 0 {
                    continue;
                }
            }
            let mut image_updated = false;
            let statefulset_result: Result<StatefulSet, _> = parse_k8s_yaml(&contents);
            if let Ok(mut statefulset) = statefulset_result {
                if let Some(spec) = statefulset.spec.as_mut() {
                    if let Some(template_spec) = spec.template.spec.as_mut() {
                        for container in &mut template_spec.containers {
                            if let Some(container_image) = container.image.as_deref() {
                                if edit.matches(container_image) {
                                    log::info!("Found target image in file: {:?}", entry.path());
                                    count.matched += 1;
                                    if container_image != edit.new_image {
                                        container.image = Some(edit.new_image.to_string());
                                        count.changed += 1;
                                        image_updated = true;
                                    }
                                }
                            }
                        }
                    }
                }
                log::info!("New StatefulSet: {statefulset:?}");
                if image_updated {
                    log::info!("Updating image in file: {:?}", entry.path());
                    let mut file = OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(entry.path())
                        .unwrap();
                    file.write_all(serde_yaml_ng::to_string(&statefulset).unwrap().as_bytes())
                        .unwrap();
                }
            }
            let deployment_result: Result<Deployment, _> = parse_k8s_yaml(&contents);
            match deployment_result {
                Ok(mut deployment) => {
                    log::info!("Deployment: {deployment:?}");
                    if let Some(spec) = deployment.spec.as_mut() {
                        if let Some(template_spec) = spec.template.spec.as_mut() {
                            for container in &mut template_spec.containers {
                                if let Some(container_image) = container.image.as_deref() {
                                    if edit.matches(container_image) {
                                        log::info!("Found target image in file: {:?}", entry.path());
                                        count.matched += 1;
                                        if container_image != edit.new_image {
                                            container.image = Some(edit.new_image.to_string());
                                            count.changed += 1;
                                            image_updated = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if image_updated {
                        log::info!("Updating image in file: {:?}", entry.path());
                        let mut file = OpenOptions::new()
                            .write(true)
                            .truncate(true)
                            .open(entry.path())
                            .unwrap();
                        file.write_all(serde_yaml_ng::to_string(&deployment).unwrap().as_bytes())
                            .unwrap();
                    }
                }
                Err(e) => {
                    log::warn!("Skipping {:?}: not a valid Deployment ({}))", entry.path(), e);
                }
            }
        }
    }
    count
}

fn stage_changes(repo: &Repository) -> Result<(), git2::Error> {
    let mut index = repo.index()?;
    index.add_all(["*"], IndexAddOption::DEFAULT, None)?;
    index.write()?;
    Ok(())
}

/// Commit the staged index on top of HEAD. `None`, with no commit, when the
/// index tree is the same as HEAD's tree.
fn commit_if_changed<'a>(
    repo: &'a Repository,
    message: &str,
    commit_name: &str,
    commit_email: &str,
) -> Result<Option<Commit<'a>>, git2::Error> {
    let oid = repo.index()?.write_tree()?;
    let parent_commit = find_last_commit(repo)?;
    if parent_commit.tree_id() == oid {
        return Ok(None);
    }
    let sig = Signature::now(commit_name, commit_email)?;
    let tree = repo.find_tree(oid)?;
    let commit = repo.commit(Some("HEAD"), &sig, &sig, message, &tree, &[&parent_commit])?;
    repo.find_commit(commit).map(Some)
}

fn find_last_commit(repo: &Repository) -> Result<Commit<'_>, git2::Error> {
    let obj = repo.head()?.resolve()?.peel(git2::ObjectType::Commit)?;
    obj.into_commit()
        .map_err(|_| git2::Error::from_str("Couldn't find commit"))
}

fn push_changes(repo: &Repository, access_token: &str) -> Result<(), git2::Error> {
    let mut cb = RemoteCallbacks::new();
    log::info!("Setting credentials");
    cb.credentials(move |_url, _username, _allowed_types| {
        Cred::userpass_plaintext("x-access-token", access_token)
    });
    log::info!("Setting credentials Done");

    let mut opts = PushOptions::new();
    opts.remote_callbacks(cb);

    let mut remote = repo.find_remote("origin")?;
    remote.push(&["refs/heads/main:refs/heads/main"], Some(&mut opts))?;
    Ok(())
}

pub async fn run_git_operations(workload: Workload) -> Result<(), Box<dyn Error + Send + Sync>> {
    match load_settings() {
        Ok(settings) => {
            log::info!("Settings: {:?}", settings);
            run_git_operations_internal(settings, workload).await
        }
        Err(e) => {
            log::info!("Failed to load settings: {}", e);
            Ok(())
        }
    }
}

async fn run_git_operations_internal(
    settings: Vec<GitopsConfig>,
    workload: Workload,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    for gitops_config in settings {
        log::info!("Gitops config: {:?}", gitops_config);
        log::info!("Workload: {:?}", workload);
        if gitops_config.name.as_str() != workload.git_ops_repo.clone().unwrap_or_default().as_str()
        {
            log::info!(
                "Skipping gitops operation for repository: {}",
                gitops_config.name
            );
            continue;
        }
        let local_path = Path::new("/tmp/repos/").join(&gitops_config.name);
        delete_local_repo()?;
        let pushed = push_version_upgrade(
            &gitops_config.repository_url,
            &local_path,
            &gitops_config,
            &workload,
        )?;
        if pushed {
            notify_commit(&workload).await?;
        }
    }

    Ok(())
}

/// Clone `repo_url` into `local_path`, set `workload`'s image to its
/// `latest_version`, and commit and push the change. `Ok(true)` when a commit
/// was pushed, `Ok(false)` when the manifests already had the image, and an
/// error when no manifest uses the image.
fn push_version_upgrade(
    repo_url: &str,
    local_path: &Path,
    config: &GitopsConfig,
    workload: &Workload,
) -> Result<bool, Box<dyn Error + Send + Sync>> {
    let access_token = std::env::var(&config.access_token_env_name).unwrap_or_default();
    log::info!("Running git operations for repository: {}", repo_url);
    log::info!("Local path: {:?}", local_path);
    let repo = clone_or_open_repo(repo_url, local_path, &access_token)?;
    log::info!("Cloned Repo Complete");

    let (dir, count) = edit_files(local_path, workload);
    let base_image = extract_base_image(&workload.image);
    if count.matched == 0 {
        let shown = dir.strip_prefix(local_path).unwrap_or(&dir).display();
        return Err(format!(
            "no Deployment, StatefulSet or Helm values in {} use {}",
            shown, base_image
        )
        .into());
    }
    let new_image = format!("{}:{}", base_image, workload.latest_version);
    if count.changed == 0 {
        log::info!("{} is already set in {}", new_image, config.name);
        return Ok(false);
    }

    stage_changes(&repo)?;
    let commit = commit_if_changed(
        &repo,
        &config.commit_message,
        &config.commit_name,
        &config.commit_email,
    )?;
    if commit.is_none() {
        log::info!("{} is already set in {}", new_image, config.name);
        return Ok(false);
    }
    push_changes(&repo, &access_token)?;
    Ok(true)
}

/// Pin `workload`'s tag to `digest` in its GitOps repository. `Ok(true)` when
/// a commit was pushed, `Ok(false)` when the manifests already had the pin.
pub async fn run_digest_pin(
    workload: &Workload,
    digest: &str,
) -> Result<bool, Box<dyn Error + Send + Sync>> {
    let repo_name = workload.git_ops_repo.as_deref().unwrap_or_default();
    let config = load_settings()?
        .into_iter()
        .find(|config| config.name == repo_name)
        .ok_or_else(|| format!("no [[gitops]] configuration named '{}'", repo_name))?;

    let local_path = Path::new("/tmp/repos/").join(&config.name);
    delete_local_repo()?;
    if !push_digest_pin(&config.repository_url, &local_path, &config, workload, digest)? {
        return Ok(false);
    }

    // The commit is pushed: a failed notification must not undo that.
    let reference = Reference::try_from(workload.image.as_str())?;
    let tag = reference.tag().unwrap_or("latest");
    let mut notified = workload.clone();
    notified.latest_version = format!("{} ({})", tag, short_digest(digest));
    if let Err(e) = notify_commit(&notified).await {
        log::error!("Error sending commit notification for {}: {}", workload.name, e);
    }
    Ok(true)
}

/// Clone `repo_url` into `local_path`, pin `workload`'s tag to `digest`, and
/// commit and push the change. `Ok(true)` when a commit was pushed,
/// `Ok(false)` when the manifests already had the pin, and an error when no
/// manifest uses the image on that tag.
fn push_digest_pin(
    repo_url: &str,
    local_path: &Path,
    config: &GitopsConfig,
    workload: &Workload,
    digest: &str,
) -> Result<bool, Box<dyn Error + Send + Sync>> {
    let new_image = pinned_image(&workload.image, digest)
        .ok_or_else(|| format!("cannot pin {} to {}", workload.image, digest))?;
    let base_image = extract_base_image(&workload.image);
    let reference = Reference::try_from(workload.image.as_str())?;
    let tag = reference.tag().unwrap_or("latest");
    let access_token = std::env::var(&config.access_token_env_name).unwrap_or_default();
    let repo = clone_or_open_repo(repo_url, local_path, &access_token)?;

    let dir = manifest_dir(local_path, workload);
    let count = edit_images(
        &dir,
        &ImageEdit {
            base_image,
            only_tag: Some(tag),
            new_image: &new_image,
        },
    );
    if count.matched == 0 {
        let shown = dir.strip_prefix(local_path).unwrap_or(&dir).display();
        return Err(format!(
            "no Deployment, StatefulSet or Helm values in {} use {}:{}",
            shown, base_image, tag
        )
        .into());
    }
    if count.changed == 0 {
        log::info!("{} is already set in {}", new_image, config.name);
        return Ok(false);
    }

    stage_changes(&repo)?;
    let committed = commit_if_changed(
        &repo,
        &config.commit_message,
        &config.commit_name,
        &config.commit_email,
    )?
    .is_some();
    if !committed {
        log::info!("{} is already set in {}", new_image, config.name);
        return Ok(false);
    }
    push_changes(&repo, &access_token)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::UpdateStatus;
    use std::fs;

    #[test]
    fn test_extract_base_image() {
        assert_eq!(extract_base_image("codewithcj/sparkyfitness:v1.8.0"), "codewithcj/sparkyfitness");
        assert_eq!(extract_base_image("codewithcj/sparkyfitness_server:v1.8.0"), "codewithcj/sparkyfitness_server");
        assert_eq!(extract_base_image("codewithcj/sparkyfitness_garmin:v1.8.0"), "codewithcj/sparkyfitness_garmin");
        assert_eq!(extract_base_image("nginx:1.21"), "nginx");
        assert_eq!(extract_base_image("nginx"), "nginx");
        assert_eq!(extract_base_image("localhost:5000/my-app:1.0.0"), "localhost:5000/my-app");
        assert_eq!(extract_base_image("localhost:5000/my-app"), "localhost:5000/my-app");
        assert_eq!(extract_base_image("ghcr.io/owner/repo:latest"), "ghcr.io/owner/repo");
        assert_eq!(extract_base_image("ghcr.io/owner/repo@sha256:123456"), "ghcr.io/owner/repo");
        assert_eq!(extract_base_image("ghcr.io/owner/repo:tag@sha256:123456"), "ghcr.io/owner/repo");
    }

    #[test]
    fn test_edit_files_does_not_clobber_substring_images() {
        let temp_dir = tempfile::tempdir().unwrap();
        let repo_path = temp_dir.path();
        let app_dir = repo_path.join("sparkyfitness");
        fs::create_dir_all(&app_dir).unwrap();

        let web_yaml = r#"
apiVersion: apps/v1
kind: Deployment
metadata:
  name: sparkyfitness-web
spec:
  template:
    spec:
      containers:
        - name: web
          image: codewithcj/sparkyfitness:v1.8.0
"#;
        let server_yaml = r#"
apiVersion: apps/v1
kind: Deployment
metadata:
  name: sparkyfitness-server
spec:
  template:
    spec:
      containers:
        - name: server
          image: codewithcj/sparkyfitness_server:v1.8.0
"#;
        let garmin_yaml = r#"
apiVersion: apps/v1
kind: Deployment
metadata:
  name: sparkyfitness-garmin
spec:
  template:
    spec:
      containers:
        - name: garmin
          image: codewithcj/sparkyfitness_garmin:v1.8.0
"#;

        let web_path = app_dir.join("web.yaml");
        let server_path = app_dir.join("server.yaml");
        let garmin_path = app_dir.join("garmin.yaml");

        fs::write(&web_path, web_yaml).unwrap();
        fs::write(&server_path, server_yaml).unwrap();
        fs::write(&garmin_path, garmin_yaml).unwrap();

        let workload = Workload {
            name: "web".to_string(),
            namespace: "default".to_string(),
            image: "codewithcj/sparkyfitness:v1.8.0".to_string(),
            current_version: "v1.8.0".to_string(),
            latest_version: "v1.9.0".to_string(),
            exclude_pattern: None,
            include_pattern: None,
            git_ops_repo: Some("my-repo".to_string()),
            git_directory: Some("sparkyfitness".to_string()),
            update_available: UpdateStatus::Available,
            last_scanned: "now".to_string(),
            scan_exhausted: "False".to_string(),
            error: None,
            auto_upgrade: None,
            running_digest: None,
            registry_digest: None,
            digest_status: crate::models::DigestStatus::Unknown,
            digest_changed_at: None,
            digest_policy: None,
        };

        edit_files(repo_path, &workload);

        let web_content = fs::read_to_string(&web_path).unwrap();
        let server_content = fs::read_to_string(&server_path).unwrap();
        let garmin_content = fs::read_to_string(&garmin_path).unwrap();

        assert!(web_content.contains("codewithcj/sparkyfitness:v1.9.0"));
        assert!(server_content.contains("codewithcj/sparkyfitness_server:v1.8.0"));
        assert!(!server_content.contains("codewithcj/sparkyfitness:v1.9.0"));
        assert!(garmin_content.contains("codewithcj/sparkyfitness_garmin:v1.8.0"));
        assert!(!garmin_content.contains("codewithcj/sparkyfitness:v1.9.0"));
    }

    fn sha(c: char) -> String {
        format!("sha256:{}", c.to_string().repeat(64))
    }

    fn manifest(kind: &str, image: &str) -> String {
        format!(
            "# a comment\napiVersion: apps/v1\nkind: {kind}\nmetadata:\n  name: app\nspec:\n  \
             template:\n    spec:\n      containers:\n        - name: app\n          image: {image}\n"
        )
    }

    fn pin(dir: &Path, base_image: &str, tag: &str, new_image: &str) -> EditCount {
        edit_images(
            dir,
            &ImageEdit {
                base_image,
                only_tag: Some(tag),
                new_image,
            },
        )
    }

    #[test]
    fn pinned_image_keeps_repository_and_tag() {
        let (old, new) = (sha('a'), sha('b'));
        for (image, expected) in [
            ("ghcr.io/org/app:dev".to_string(), "ghcr.io/org/app:dev"),
            (format!("ghcr.io/org/app:dev@{old}"), "ghcr.io/org/app:dev"),
            (
                "registry.local:5000/app:latest".to_string(),
                "registry.local:5000/app:latest",
            ),
            ("nginx".to_string(), "nginx:latest"),
        ] {
            assert_eq!(pinned_image(&image, &new), Some(format!("{expected}@{new}")), "{image}");
        }
        assert_eq!(pinned_image(&format!("ghcr.io/org/app@{old}"), &new), None);
        assert_eq!(pinned_image("ghcr.io/org/app:dev", "sha256:abc"), None);
    }

    #[test]
    fn pin_edits_only_containers_on_the_same_tag() {
        let temp = tempfile::tempdir().unwrap();
        let new_image = format!("org/app:latest@{}", sha('b'));
        let digest_only = format!("org/app@{}", sha('a'));
        let others = [
            ("dev.yaml", "org/app:dev"),
            ("version.yaml", "org/app:1.2.3"),
            ("digest.yaml", digest_only.as_str()),
            ("other.yaml", "org/app-two:latest"),
        ];
        for (file, image) in others {
            fs::write(temp.path().join(file), manifest("Deployment", image)).unwrap();
        }
        for (file, kind) in [("deploy.yaml", "Deployment"), ("sts.yaml", "StatefulSet")] {
            fs::write(temp.path().join(file), manifest(kind, "org/app:latest")).unwrap();
        }

        let count = pin(temp.path(), "org/app", "latest", &new_image);

        assert_eq!(count, EditCount { matched: 2, changed: 2 });
        for (file, kind) in [("deploy.yaml", "Deployment"), ("sts.yaml", "StatefulSet")] {
            let content = fs::read_to_string(temp.path().join(file)).unwrap();
            assert!(content.contains(&new_image), "{content}");
            assert!(content.contains(&format!("kind: {kind}")), "{content}");
        }
        for (file, image) in others {
            assert_eq!(
                fs::read_to_string(temp.path().join(file)).unwrap(),
                manifest("Deployment", image)
            );
        }
    }

    #[test]
    fn pin_replaces_an_older_pin() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("app.yaml");
        let old = format!("org/app:latest@{}", sha('a'));
        let new = format!("org/app:latest@{}", sha('b'));
        fs::write(&path, manifest("Deployment", &old)).unwrap();

        let count = pin(temp.path(), "org/app", "latest", &new);

        assert_eq!(count, EditCount { matched: 1, changed: 1 });
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains(&new));
        assert!(!content.contains(&sha('a')));
    }

    #[test]
    fn pin_matches_untagged_image_as_latest() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("app.yaml");
        let new = pinned_image("nginx", &sha('b')).unwrap();
        fs::write(&path, manifest("Deployment", "nginx")).unwrap();

        assert_eq!(pin(temp.path(), "nginx", "latest", &new).changed, 1);
        assert!(fs::read_to_string(&path).unwrap().contains(&new));
    }

    #[test]
    fn pin_leaves_file_untouched_when_already_pinned() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("app.yaml");
        let new = format!("org/app:latest@{}", sha('b'));
        fs::write(&path, manifest("Deployment", &new)).unwrap();

        let count = pin(temp.path(), "org/app", "latest", &new);

        assert_eq!(count, EditCount { matched: 1, changed: 0 });
        assert_eq!(fs::read_to_string(&path).unwrap(), manifest("Deployment", &new));
    }

    #[test]
    fn pin_edits_helm_values_in_place() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("values.yaml");
        let values = |tag: &str, bare: &str| {
            format!(
                "# keep me\nimage:\n  repository: org/app\n  # why this tag\n  tag: {tag} # note\n  \
                 pullPolicy: Always\n\npostgres:\n  tag: latest\n  repository: postgres\n\n\
                 worker:\n  image:\n    tag: {bare}\n    repository: 'org/app'\n\
                 other:\n  image:\n    repository: org/app\n    tag: \"1.2.3\"\n\
                 no_tag:\n  repository: org/app\ntag: latest\n"
            )
        };
        fs::write(&path, values("\"latest\"", "latest")).unwrap();
        for c in ['b', 'c'] {
            let new = format!("org/app:latest@{}", sha(c));
            let quoted = format!("\"latest@{}\"", sha(c));

            let count = pin(temp.path(), "org/app", "latest", &new);
            assert_eq!(count, EditCount { matched: 2, changed: 2 });
            let content = fs::read_to_string(&path).unwrap();
            assert_eq!(content, values(&quoted, &quoted));
            let parsed: YamlValue = serde_yaml_ng::from_str(&content).unwrap();
            assert_eq!(parsed["image"]["tag"].as_str().unwrap(), &new["org/app:".len()..]);

            let count = pin(temp.path(), "org/app", "latest", &new);
            assert_eq!(count, EditCount { matched: 2, changed: 0 });
        }
    }

    #[test]
    fn version_edit_leaves_helm_values_alone() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("values.yaml");
        let values = "image:\n  repository: org/app\n  tag: 1.2.3\n";
        fs::write(&path, values).unwrap();
        let edit = ImageEdit { base_image: "org/app", only_tag: None, new_image: "org/app:1.3.0" };
        assert_eq!(edit_images(temp.path(), &edit), EditCount::default());
        assert_eq!(fs::read_to_string(&path).unwrap(), values);
    }

    #[test]
    fn pin_reports_no_match() {
        let temp = tempfile::tempdir().unwrap();
        fs::write(temp.path().join("a.yaml"), manifest("Deployment", "org/app:dev")).unwrap();
        let new = format!("org/app:latest@{}", sha('b'));
        assert_eq!(pin(temp.path(), "org/app", "latest", &new), EditCount::default());
        // A missing directory is no match either.
        let missing = temp.path().join("missing");
        assert_eq!(pin(&missing, "org/app", "latest", &new), EditCount::default());
    }

    #[test]
    fn version_edit_still_matches_every_tag_and_drops_the_pin() {
        let temp = tempfile::tempdir().unwrap();
        let pinned = format!("org/app:1.2.3@{}", sha('a'));
        fs::write(temp.path().join("a.yaml"), manifest("Deployment", &pinned)).unwrap();
        fs::write(temp.path().join("b.yaml"), manifest("Deployment", "org/app:dev")).unwrap();

        let count = edit_images(
            temp.path(),
            &ImageEdit {
                base_image: "org/app",
                only_tag: None,
                new_image: "org/app:1.3.0",
            },
        );

        assert_eq!(count, EditCount { matched: 2, changed: 2 });
        for file in ["a.yaml", "b.yaml"] {
            let content = fs::read_to_string(temp.path().join(file)).unwrap();
            assert!(content.contains("image: org/app:1.3.0\n"), "{content}");
        }
    }

    /// A git repo in `dir` with `files` (path, contents) in one commit.
    fn init_repo(dir: &Path, files: &[(&str, &str)]) -> Repository {
        let repo = Repository::init(dir).unwrap();
        for (path, contents) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }
        stage_changes(&repo).unwrap();
        {
            let tree = repo.find_tree(repo.index().unwrap().write_tree().unwrap()).unwrap();
            let sig = Signature::now("Test", "test@example.invalid").unwrap();
            repo.commit(Some("HEAD"), &sig, &sig, "initial", &tree, &[]).unwrap();
        }
        repo
    }

    fn head_id(repo: &Repository) -> git2::Oid {
        find_last_commit(repo).unwrap().id()
    }

    fn test_config() -> GitopsConfig {
        GitopsConfig {
            name: "test-repo".to_string(),
            repository_url: "https://git.example.invalid/test-repo.git".to_string(),
            branch: "main".to_string(),
            commit_name: "Test".to_string(),
            commit_email: "test@example.invalid".to_string(),
            access_token_env_name: "SLACKWATCH_TEST_UNSET_TOKEN".to_string(),
            commit_message: "upgrade".to_string(),
        }
    }

    fn upgrade_workload(image: &str, latest_version: &str) -> Workload {
        Workload {
            name: "app".to_string(),
            namespace: "default".to_string(),
            image: image.to_string(),
            current_version: String::new(),
            latest_version: latest_version.to_string(),
            exclude_pattern: None,
            include_pattern: None,
            git_ops_repo: Some("test-repo".to_string()),
            git_directory: Some("apps/app".to_string()),
            update_available: UpdateStatus::Available,
            last_scanned: "now".to_string(),
            scan_exhausted: "False".to_string(),
            error: None,
            auto_upgrade: None,
            running_digest: None,
            registry_digest: None,
            digest_status: crate::models::DigestStatus::Unknown,
            digest_changed_at: None,
            digest_policy: None,
        }
    }

    #[test]
    fn commit_if_changed_skips_an_unchanged_tree() {
        let temp = tempfile::tempdir().unwrap();
        let repo = init_repo(temp.path(), &[("a.yaml", "a: 1\n")]);
        let before = head_id(&repo);

        stage_changes(&repo).unwrap();
        let commit = commit_if_changed(&repo, "msg", "Test", "test@example.invalid").unwrap();

        assert!(commit.is_none());
        assert_eq!(head_id(&repo), before);
    }

    #[test]
    fn commit_if_changed_commits_a_change() {
        let temp = tempfile::tempdir().unwrap();
        let repo = init_repo(temp.path(), &[("a.yaml", "a: 1\n")]);
        let before = head_id(&repo);

        fs::write(temp.path().join("a.yaml"), "a: 2\n").unwrap();
        stage_changes(&repo).unwrap();
        let commit = commit_if_changed(&repo, "msg", "Test", "test@example.invalid")
            .unwrap()
            .expect("a commit");

        assert_eq!(commit.parent_id(0).unwrap(), before);
        assert_eq!(head_id(&repo), commit.id());
        assert_eq!(commit.message().unwrap(), "msg");
    }

    /// A bare repo on branch `main` with one commit holding `contents` at
    /// `apps/app/a.yaml`, the dir `manifest_dir` picks for `upgrade_workload`.
    fn bare_remote(dir: &Path, contents: &str) -> Repository {
        let mut opts = git2::RepositoryInitOptions::new();
        opts.bare(true).initial_head("main");
        let repo = Repository::init_opts(dir, &opts).unwrap();
        {
            let mut oid = repo.blob(contents.as_bytes()).unwrap();
            let mut mode = 0o100644;
            for name in ["a.yaml", "app", "apps"] {
                let mut builder = repo.treebuilder(None).unwrap();
                builder.insert(name, oid, mode).unwrap();
                oid = builder.write().unwrap();
                mode = 0o040000;
            }
            let tree = repo.find_tree(oid).unwrap();
            let sig = Signature::now("Test", "test@example.invalid").unwrap();
            repo.commit(Some("refs/heads/main"), &sig, &sig, "initial", &tree, &[]).unwrap();
        }
        repo
    }

    fn remote_main(remote: &Repository) -> git2::Oid {
        remote.refname_to_id("refs/heads/main").unwrap()
    }

    /// Run the version upgrade against a bare remote holding `contents`.
    /// Returns the remote, its `main` before the run, and the result.
    fn upgrade_against_remote(
        contents: &str,
        workload: &Workload,
    ) -> (tempfile::TempDir, Repository, git2::Oid, Result<bool, String>) {
        let remote_dir = tempfile::tempdir().unwrap();
        let remote = bare_remote(remote_dir.path(), contents);
        let before = remote_main(&remote);
        let clone_dir = tempfile::tempdir().unwrap();
        let local_path = clone_dir.path().join("clone");
        let url = remote_dir.path().to_str().unwrap().to_string();
        let result = push_version_upgrade(&url, &local_path, &test_config(), workload)
            .map_err(|e| e.to_string());
        (remote_dir, remote, before, result)
    }

    #[test]
    fn version_upgrade_fails_when_no_manifest_matches() {
        let workload = upgrade_workload("org/app:1.0.0", "1.1.0");
        let other = manifest("Deployment", "org/other:1.0.0");

        let (_dir, remote, before, result) = upgrade_against_remote(&other, &workload);

        let err = result.unwrap_err();
        assert_eq!(err, "no Deployment, StatefulSet or Helm values in apps/app use org/app");
        assert_eq!(remote_main(&remote), before);
    }

    #[test]
    fn version_upgrade_skips_when_already_on_target() {
        let workload = upgrade_workload("org/app:1.0.0", "1.1.0");
        let current = manifest("StatefulSet", "org/app:1.1.0");

        let (_dir, remote, before, result) = upgrade_against_remote(&current, &workload);

        assert_eq!(result, Ok(false));
        assert_eq!(remote_main(&remote), before);
    }

    #[test]
    fn version_upgrade_pushes_one_commit_with_the_new_image() {
        let workload = upgrade_workload("org/app:1.0.0", "1.1.0");
        let old = manifest("Deployment", "org/app:1.0.0");

        let (_dir, remote, before, result) = upgrade_against_remote(&old, &workload);

        assert_eq!(result, Ok(true));
        let head = remote.find_commit(remote_main(&remote)).unwrap();
        assert_eq!(head.parent_ids().collect::<Vec<_>>(), vec![before]);
        assert_eq!(head.message().unwrap(), "upgrade");
        let entry = head.tree().unwrap().get_path(Path::new("apps/app/a.yaml")).unwrap();
        let blob = remote.find_blob(entry.id()).unwrap();
        let content = std::str::from_utf8(blob.content()).unwrap();
        assert!(content.contains("image: org/app:1.1.0\n"), "{content}");
    }

    #[test]
    fn digest_pin_makes_no_commit_when_already_pinned() {
        let digest = sha('b');
        let workload = upgrade_workload("org/app:latest", "latest");
        let pinned = manifest("Deployment", &format!("org/app:latest@{digest}"));
        let remote_dir = tempfile::tempdir().unwrap();
        let remote = bare_remote(remote_dir.path(), &pinned);
        let before = remote_main(&remote);
        let clone_dir = tempfile::tempdir().unwrap();
        let local_path = clone_dir.path().join("clone");
        let url = remote_dir.path().to_str().unwrap();

        let result = push_digest_pin(url, &local_path, &test_config(), &workload, &digest)
            .map_err(|e| e.to_string());

        assert_eq!(result, Ok(false));
        assert_eq!(remote_main(&remote), before);
        let clone = Repository::open(&local_path).unwrap();
        let clone_head = head_id(&clone);
        assert_eq!(clone_head, before);
        stage_changes(&clone).unwrap();
        let commit = commit_if_changed(&clone, "upgrade", "Test", "test@example.invalid").unwrap();
        assert!(commit.is_none());
        assert_eq!(head_id(&clone), clone_head);
        assert_eq!(remote_main(&remote), before);
    }
}
