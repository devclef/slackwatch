# Per-workload polling

SlackWatch scans every watched workload on the cron schedule in
`system.schedule`. A workload you are developing can also be polled more often,
for example every minute while you push new builds of it. This is a polling
override.

An override adds to `system.schedule`; it does not replace it. The workload
stays in every full scan, and removing the override restores the default
behaviour exactly.

Per-workload polling is on by default. Set `system.poll_overrides_enabled =
false` to turn it off for the whole instance (see
[configuration](configuration.md)).

## Set, change and remove an override

Each workload card shows its polling: `Polling: default schedule`, or the
override's interval, when it expires (or `No expiry`), the time of the last
override poll and the last error.

- **Set:** click **Poll more often**, pick an interval and an expiry, and click
  **Save**. The interval presets are 1, 5, 15, 30 and 60 minutes. **Custom**
  takes a whole number of minutes from 1 to 1440 (24 hours). A new override
  starts with 5 minutes and 12 hours selected.
- **Change:** click **Change**, pick a new interval or expiry, and click
  **Save**. Saving replaces both the interval and the expiry.
- **Remove:** click **Use default schedule**. From then on the workload is
  scanned by the default schedule, the Refresh button and the ntfy re-scan, as
  before. Removing an override that no longer exists does nothing.

An override can only be set for a workload that SlackWatch has stored at least
one scan of. Overrides are stored in SQLite and survive a restart.

When `system.poll_overrides_enabled` is `false`, the card offers no way to set
or change an override, marks an existing one as paused, and still offers
removal.

## Expiry

An override returns to the default schedule by itself when it expires.

- The default expiry is 12 hours.
- The presets are 1, 4, 12 and 24 hours, 3 days and 7 days. **Custom** takes a
  whole number of hours from 1 to 720 (30 days). **Never** keeps the override
  until you remove it.
- The expiry counts from the moment you save. Saving an override again, for
  example to change its interval, sets a new expiry from that moment, so saving
  is also how you extend an override.
- An expired override is removed within 15 seconds, and the removal is logged.
  No override poll starts after the expiry time, and the API no longer lists
  the override even before it is removed.
- Expiry applies while `system.poll_overrides_enabled` is `false`. The switch
  pauses polling; it does not stop the clock.

## Timing

- The poller checks the overrides every 15 seconds. The first poll starts
  within 15 seconds of saving, and saving a change starts a poll the same way.
- The next poll is due one interval after the previous override poll
  **finished**, so a slow scan never overlaps the next one.
- Override polls run one at a time, the most overdue first.
- No override poll starts while a full scan runs. A poll that falls due
  meanwhile starts on the first check after the full scan ends.
- A poll that is running when its override is removed or expires finishes, and
  does not bring the override back.

## What a poll does

An override poll scans the workload as the Refresh button does: the tag scan,
the digest check, storing the result, and the version and digest
auto-upgrades. The rules of those features apply unchanged.

A failed poll (the workload is not in the cluster, the cluster or the database
cannot be reached, or the scan panics) is logged and shown as the override's
last error. The poll is tried again one interval later, and a successful poll
clears the error. A registry error during the tag scan is not a failed poll: it
is stored on the workload and shown on the card, as with Refresh. An override is
kept when its workload disappears from the cluster, until it expires or is
removed.

### Notifications

An override poll sends the "Update Available" notification for its workload
only when the update is new compared with the workload's previous stored scan:
nothing was stored before, the previous scan had no update available, or it had
a different latest version. A 1-minute override therefore does not repeat the
same notification every minute.

The digest change notification and the commit notification are sent as with
any other scan; each is sent once per change or per commit. Full scans, the
Refresh button and the ntfy re-scan notify as before.

### Redeploy a rebuilt dev tag

Give a workload [`slackwatch.digest: "upgrade"`](workload_annotations.md#slackwatchdigest)
and a short override, such as 1 minute. When you push a new build of its tag,
for example `:dev`, the first override poll after the push pins the new build
and commits it to the GitOps repo.

## API

The web UI uses three routes. Like the rest of SlackWatch's API, they have no
login.

| Method | Path | Does |
|---|---|---|
| `GET` | `/api/poll-overrides` | List the switch, the limits and every override that has not expired |
| `PUT` | `/api/poll-overrides/{namespace}/{name}` | Create or change an override |
| `DELETE` | `/api/poll-overrides/{namespace}/{name}` | Remove an override |

`{name}` is the workload's `name` as listed by `GET /api/workloads`. Errors have a JSON body
`{"error": "<text>"}`. Any route answers 500 `failed to open the database:
<error>` when the database cannot be opened.

### `GET /api/poll-overrides`

Answers 200:

```json
{
  "enabled": true,
  "min_minutes": 1,
  "max_minutes": 1440,
  "default_expiry_hours": 12,
  "min_expiry_hours": 1,
  "max_expiry_hours": 720,
  "overrides": [
    {
      "name": "app",
      "namespace": "dev",
      "interval_minutes": 1,
      "expires_at": "2026-11-02T21:00:00+00:00",
      "created_at": "2026-11-02T09:00:00+00:00",
      "updated_at": "2026-11-02T09:00:00+00:00",
      "last_polled_at": "2026-11-02T09:00:12+00:00",
      "last_error": null
    }
  ]
}
```

`enabled` is `system.poll_overrides_enabled`. In each override, `expires_at` is
`null` for no expiry, `last_polled_at` is `null` until the first override poll
finishes, and `last_error` is `null` after a successful poll. Times are RFC
3339 in UTC.

A database error answers 500 `failed to list polling overrides: <error>`.

### `PUT /api/poll-overrides/{namespace}/{name}`

The body is JSON of at most 1024 bytes:

```json
{"interval_minutes": 5, "expires_in_hours": 12}
```

`interval_minutes` is required. `"expires_in_hours": null` means no expiry;
without the field the expiry is 12 hours. Saving clears `last_polled_at` and
`last_error`, keeps `created_at`, and answers 200 with the saved override, in
the same shape as an entry of `overrides` above.

The checks run in this order:

| Status | Error text | When |
|---|---|---|
| 400 | `invalid namespace or workload name` | The namespace or name is not a Kubernetes name: 1 to 253 characters of `a-z`, `0-9`, `-` and `.`, starting and ending with a letter or digit |
| 409 | `per-workload polling is disabled (system.poll_overrides_enabled = false)` | The switch is off |
| 400 | `request body must be JSON like {"interval_minutes": 5, "expires_in_hours": 12}` | The body is not a JSON object |
| 400 | `interval_minutes must be a whole number of minutes` | `interval_minutes` is missing or not a whole number |
| 400 | `interval_minutes must be between 1 and 1440` | `interval_minutes` is out of range |
| 400 | `expires_in_hours must be a whole number of hours, or null for no expiry` | `expires_in_hours` is not a whole number or `null` |
| 400 | `expires_in_hours must be between 1 and 720, or null for no expiry` | `expires_in_hours` is out of range |
| 404 | `no scanned workload <namespace>/<name>` | SlackWatch has no stored scan of the workload |
| 500 | `failed to save the polling override: <error>` | A database error |

A body over 1024 bytes answers 413, and a request without a `Content-Length`
answers 411.

### `DELETE /api/poll-overrides/{namespace}/{name}`

Answers 204 with an empty body, whether or not an override existed. It works
while the switch is off.

| Status | Error text | When |
|---|---|---|
| 400 | `invalid namespace or workload name` | The namespace or name is not a Kubernetes name |
| 500 | `failed to remove the polling override: <error>` | A database error |

## Operational notes

- Anyone who can reach the UI can set overrides, down to 1 minute, on every
  workload. `system.poll_overrides_enabled = false` stops them all.
- Each override poll stores a row in `workloads`. A 1-minute override adds 60
  rows an hour, so 720 rows over the default 12 hours.
- Each override poll lists every pod in the cluster, as the Refresh button
  does.
- A failing auto-upgrade is retried on every override poll, so a broken GitOps
  setup is cloned once per interval until the override ends.
- Registry rate limits still apply. Tag listing and digest lookups use the
  adaptive pacing of the full scan, and a poll never starts while a full scan
  runs.
- A workload with `slackwatch.digest: "upgrade"` and a short override is the
  fastest dev loop SlackWatch offers: a rebuilt `:dev` tag is pinned and
  committed on the first poll after the push.
