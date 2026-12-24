# Configuration

## Configuration File [TOML]

**Note**: config-rs can support a variety of formats. Below is an example of a TOML configuration file. However, going forward only yaml, and helm values files will be tested.

Slackwatch supports configuration via a TOML file. The default location is `~/.slackwatch/config.toml`. Here's an example:


#### Sections in the configuration file
- [System Configuration](#system-configuration)
- [Notifications Configuration](#notifications-configuration)
- [GitOps Configuration](#gitops-configuration)
- [Private registries](#private-registries)
- [Complete configuration file](#complete-configuration-file)


---

#### System Configuration
```toml
[system]
schedule = "0 0 9-22/2 * * *"
data_dir = "/app/data"
registry_max_pages = 500
auto_upgrade_enabled = true
digest_check_enabled = true
poll_overrides_enabled = true
```
---

#### schedule
default: `0 0 9-22/2 * * *`

description: The `schedule` is a cron expression that defines when slackwatch should run. The default value is every 2 hours between 9am and 10pm.

A full scan runs in the background, and only one runs at a time. If a scan is still running when the schedule fires, the scheduled run is skipped and logged as `Scan already in progress, skipping scheduled run`.

You can also start a full scan by hand:

- `POST /api/workloads/refresh-all` starts a full scan and answers at once with HTTP 202 and the scan status. If a scan is already running, it does not start another and returns that scan's status. Closing the browser does not stop the scan.
- `GET /api/workloads/refresh-all` returns the status of the latest full scan with HTTP 200.

The status is JSON:

```json
{
  "running": true,
  "scanned": 3,
  "total": 12,
  "started_at": "2026-01-01T09:00:00+00:00",
  "finished_at": null,
  "error": null
}
```

`scanned` and `total` count workloads. `error` holds the failure message when the last scan failed, and is `null` otherwise.

--- 

#### data_dir
default: `/app/data`

description: The `data_dir` is the directory where slackwatch stores its data. The database is `<data_dir>/data.db`. SlackWatch creates the directory at startup if it is missing.

Put `data_dir` on a persistent volume, or the database is lost when the pod restarts. The Helm chart mounts its volume at `/app/data` when persistence is on (see [Installation](installation.md)).

If the directory cannot be created or written to, SlackWatch logs a warning and uses `data.db` in the working directory instead. So an old value such as `/app/slackwatch/data` still starts, but the data is lost on restart.

When `<data_dir>/data.db` does not exist yet and a `data.db` is in the working directory, SlackWatch copies that file over once at startup. The old file is left in place.

---

#### registry_max_pages
default: `500`

description: The maximum number of `tags/list` pages to fetch per image before a scan is marked *Scan Exhausted*. GHCR caps each page at 1000 tags, so the default of 500 covers roughly 500,000 tags. Raise this for very heavily versioned images if their tag list does not fit in the default budget (the largest known, `ghcr.io/immich-app/immich-machine-learning`, has ~236k tags). Overridable via `SLACKWATCH_SYSTEM.REGISTRY_MAX_PAGES`.

---

#### auto_upgrade_enabled
default: `true`

description: Global switch for [annotation-driven auto-upgrades](workload_annotations.md#slackwatchautoupgrade). Auto-upgrades only happen for workloads with a `slackwatch.autoupgrade` annotation or `slackwatch.digest: "upgrade"`; set this to `false` to pause all of them without editing annotations. It also pauses the commits of `slackwatch.digest: "upgrade"`; rebuild notifications continue. Overridable via `SLACKWATCH_SYSTEM.AUTO_UPGRADE_ENABLED`.

---

#### digest_check_enabled
default: `true`

description: Global switch for the [same-tag rebuild check](workload_annotations.md#slackwatchdigest). When `true`, slackwatch compares the registry digest behind each watched tag with the digest it recorded on previous scans and notifies when the tag points to a new build. Set this to `false` to pause all digest checks: no digest is looked up, no observation is stored, no digest notification is sent, and no rebuilt image is auto-upgraded. A workload can still opt out on its own with the `slackwatch.digest` annotation. Overridable via `SLACKWATCH_SYSTEM.DIGEST_CHECK_ENABLED`.

---

#### poll_overrides_enabled
default: `true`

description: Global switch for [per-workload polling](workload_polling.md). When `true`, a workload with a polling override is checked on its own interval as well as on the `schedule`. Set this to `false` to pause all overrides: no override poll runs, stored overrides are kept, and setting or changing an override is refused with HTTP 409 and a message naming this setting. Listing and removing overrides still work. Overrides still expire while the switch is `false`, so an override that ends during the pause is gone when you turn it back on. The poller reads this setting on every tick, so a change to the config file applies without a restart. Overridable via `SLACKWATCH_SYSTEM.POLL_OVERRIDES_ENABLED`.

---

#### Notifications Configuration
```toml
[notifications.ntfy]
url = "http://localhost:9090"
topic = "slackwatch"
priorty = 1
reminder = "24h"
token = "dummy"
```
---


#### url
value: url(None)

description: the url of your ntfy server.

---

#### topic
value: string(None)

default: `slackwatch`

description: Topic to publish the notification to.

---

#### priority
value: int(1)

default: `1`

description: Priority of the notification.

---

#### reminder
value: string

default: `24h`

description: How often to resend the notification. 24h means every 24 hours.

---

#### token
value: string(None)

default: `dummy`

description: This is set to only prevent failure when the token is not set. In deployed scenarios you should set an environment variable named `SLACKWATCH_NOTIFICATIONS.NTFY.TOKEN` with the value of the token.

---

#### callback_url
value: string (None)

default: `null`

description: The base URL of the SlackWatch API server. Used to construct callback URLs for ntfy action buttons. This URL must be reachable from the ntfy server. For in-cluster access use the Kubernetes service URL (e.g., `http://slackwatch.slackwatch.svc.cluster.local:8080`). For external access use the public URL (e.g., `https://slackwatch.example.com`).

---

#### auto_rescan_delay
value: string

default: `5m`

description: Duration to wait before automatically re-scanning a workload after an upgrade via ntfy callback. This gives Kubernetes time to pull the new image and roll out the deployment. Use `"off"` to disable auto-rescan. Examples: `"1m"`, `"5m"`, `"10m"`, `"1h"`, `"off"`.

---

#### callback_token
value: string (None)

default: `null`

description: Secret token used to authenticate ntfy action callback requests. When set, the callback URL includes this token as a query parameter, and the callback endpoint validates it before processing an upgrade. Use a long random string (e.g., `openssl rand -hex 32`). This is required when SlackWatch is exposed publicly via ingress.

---

#### GitOps Configuration
```toml
[[gitops]]
name = "fleet-slack-house"
#repository_url = "https://github.com/slackspace-io/slackwatch.git"
repository_url = "https://github.com/slackspace-io/fleet-slack-house.git"
branch = "main"
access_token_env_name = "SLACKWATCH_TOKEN"
commit_message = "Updated by slackwatch"
commit_name = "slackwatch"
commit_email = "slackwatch@slackspace.io"

[[gitops]]
name = "noauth"
repository_url = "https://github.com/slackspace-io/slackwatch.git"
branch = "main"
access_token_env_name = "your_github_access_token_for_repoA"
commit_message = "Updated by slackwatch"
commit_name = "slackwatch"
commit_email = "slackwatch@slackspace.io"
```
Section Description: The `gitops` section is an array of configurations. The `name` field is  the key used to identify which gitops configuration to use. This should match the annotation `slackwatch.repo` on the deployment being watched.

---

#### name
value: string

description: The name of the gitops configuration. This should match the annotation `slackwatch.repo` on the deployment being watched.

---

#### repository_url
value: string

description: The URL of the git repository to sync with.

---

#### branch
value: string

description: The branch to sync with.

---

#### access_token_env_name
value: string

description: The name of the environment variable that contains the access token for the repository.


---

#### commit_message
value: string

description: The commit message to use when syncing changes.

---

#### commit_name
value: string

description: The name to use when syncing changes.

---

#### commit_email

value: string

description: The email to use when syncing changes.

---







[[gitops]]



#### Private registries

By default SlackWatch reads image tags and digests anonymously. To watch images in a private registry, set the environment variable `REGISTRY_AUTH_CONFIG`.

Its value is the **content** of a Docker `config.json`, not a path to one. It can only be set as an environment variable; there is no setting for it in the configuration file.

```json
{
  "auths": {
    "https://index.docker.io/v1/": {
      "auth": "ZmFrZS1odWItdXNlcjpmYWtlLWh1Yi10b2tlbg=="
    },
    "registry.example.com:5000": {
      "username": "fake-user",
      "password": "fake-token"
    }
  }
}
```

Each entry under `auths` holds credentials in one of two forms:

- `auth`: the base64 encoding of `username:password`. The value above is `fake-hub-user:fake-hub-token`.
- `username` and `password` in plain text. They are ignored when `auth` is set.

How entries are used:

- An entry is matched by registry host, including the port. A scheme and any path in the key are ignored, so `registry.example.com/team-a` applies to all of `registry.example.com`. If several keys name the same host, only one of them is used.
- For Docker Hub, use the key `https://index.docker.io/v1/`, as `docker login` does.
- A registry without an entry is read anonymously.
- The same credentials are used for tag lookups and for the [same-tag rebuild check](workload_annotations.md#slackwatchdigest).
- Credential helpers (`credsStore`, `credHelpers`) and `identitytoken` are not supported. If `docker login` stored your credentials in a helper, your local `config.json` does not contain them, so write the entry yourself.
- If the document is not valid JSON or has no `auths` object, SlackWatch logs one warning and reads every registry anonymously. Entries without usable credentials are skipped, with one warning that gives their number.
- The variable is read once, so restart the pod after changing the Secret.

When a registry refuses a lookup, the error says whether credentials were used. `registry refused the configured credentials` means the entry was sent but is wrong, expired or has no access to the repository; `registry requires authentication` with `no credentials were used` means that no usable entry matches the image's registry host.

SlackWatch only reads from registries. Use a token that is read-only and can only pull, not your account password.

##### Set it with the Helm chart

Keep the document in a Secret in the namespace SlackWatch runs in. A pod cannot read Secrets from other namespaces, so a pull secret that lives next to your workload has to be copied. A Secret of type `kubernetes.io/dockerconfigjson` works with the key `.dockerconfigjson`:

```bash
kubectl create secret generic registry-auth \
  --namespace slackwatch \
  --type=kubernetes.io/dockerconfigjson \
  --from-file=.dockerconfigjson=./config.json
```

Then point `customEnv` at it in your Helm values:

```yaml
customEnv:
  REGISTRY_AUTH_CONFIG:
    fromSecret:
      enabled: true
      secretName: "registry-auth"
      key: ".dockerconfigjson"
```

---

### Complete configuration file
```toml
[system]
schedule = "0 0 9-22/2 * * *"
data_dir = "/app/data"

[notifications.ntfy]
url = "http://localhost:9090"
topic = "slackwatch"
priorty = 1
reminder = "24h"
token = "dummy"


[[gitops]]
name = "fleet-slack-house"
#repository_url = "https://github.com/slackspace-io/slackwatch.git"
repository_url = "https://github.com/slackspace-io/fleet-slack-house.git"
branch = "main"
access_token_env_name = "SLACKWATCH_TOKEN"
commit_message = "Updated by slackwatch"
commit_name = "slackwatch"
commit_email = "slackwatch@slackspace.io"

[[gitops]]
name = "noauth"
repository_url = "https://github.com/slackspace-io/slackwatch.git"
branch = "main"
access_token_env_name = "your_github_access_token_for_repoA"
commit_message = "Updated by slackwatch"
commit_name = "slackwatch"
commit_email = "slackwatch@slackspace.io"
```
