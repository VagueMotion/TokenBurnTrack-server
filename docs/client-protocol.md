# Client and server communication

How the TokenBurnTrack app or daemon (the client) talks to the sync server. The server
side exists. The client does not yet, so its part here is what it has to do.
[api.md](api.md) is the short reference of all calls.

## Basics

- The client always starts the exchange. The server never contacts a PC.
- HTTP with JSON, base path `/api/v1`. The server has no HTTPS of its own; use a reverse
  proxy or a VPN outside a trusted network.
- Send `Content-Type: application/json` with every body. Bodies may be compressed with
  `Content-Encoding: gzip`.
- After login, every call carries `Authorization: Bearer <token>`.
- Times are RFC 3339 in UTC. `reported_cost` is a decimal in a string.

```mermaid
sequenceDiagram
  participant C as Client (one PC)
  participant S as Sync server
  Note over C,S: Connect once
  C->>S: GET /info
  S-->>C: protocol, version, setup_required
  C->>S: POST /login (username, password, device)
  S-->>C: token
  Note over C,S: Every sync
  loop until everything new is sent
    C->>S: POST /push (up to 5000 records)
    S-->>C: how many were new or changed
  end
  loop until has_more is false
    C->>S: GET /changes?since=cursor
    S-->>C: server_id, records, next, has_more
    C->>C: store records and next in one transaction
  end
```

## Connect

**1. Check the server.** `GET /api/v1/info`, no token needed.

```json
{"protocol": 1, "version": "0.1.0", "setup_required": false}
```

- `protocol` is not 1: stop and tell the user which side to update.
- `setup_required` is true: send the user to the server's web page to create the login
  with the setup code from the server's `TBT_SYNC_SETUP_CODE`.

**2. Log in.** `POST /api/v1/login`

```json
{"username": "me", "password": "...", "device": "laptop"}
```

```json
{"token": "tbts_..."}
```

- `device` is required for a client. Without it the token expires after 12 hours and
  cannot push.
- `device` has 1 to 64 characters and must differ on every PC. Two PCs with the same name
  count as one device, and each login logs the other one out. Logging in again under an old
  name continues that device, and its previous token stops working.
- Store the token like a password and do not store the password. The token works until it
  is revoked or the device logs in again.

**3. Disconnect.** `POST /api/v1/logout` ends the token. Synced data stays on the server.

## What the client stores

| Value | Use |
|---|---|
| server URL, token | every call |
| `server_id` | notices that the server was replaced |
| cursor | the last `next` it has stored; starts at 0 |
| what is not pushed yet | the next push |
| machine ID | a random ID made once per PC, for Goose IDs (see below) |

## Push

`POST /api/v1/push` sends what this PC read from its own logs. All three lists are
optional.

```json
{
  "sessions": [{
    "harness": "claude_code", "ext_id": "s1", "project_path": "/home/u/repo",
    "title": "Fix the parser", "git_branch": "main", "harness_version": "2.1.330",
    "started_at": "2026-12-27T10:00:00Z", "ended_at": null,
    "parent_ext_id": null, "resumed_from_ext_id": null
  }],
  "events": [{
    "harness": "claude_code", "dedup_key": "msg_1:req_1", "session_ext_id": "s1",
    "ts": "2026-12-27T10:15:00Z", "provider": "anthropic", "model": "claude-sonnet-4-5",
    "input_tokens": 10, "output_tokens": 20, "cache_write_5m_tokens": 0,
    "cache_write_1h_tokens": 0, "cache_read_tokens": 500, "reasoning_tokens": 0,
    "reported_cost": "0.0123", "project_path": "/home/u/repo", "git_branch": "main",
    "raw": null
  }],
  "messages": [{
    "harness": "claude_code", "session_ext_id": "s1", "key": "m1",
    "ts": "2026-12-27T10:15:00Z", "role": "assistant", "kind": "tool_use",
    "tool_name": "Bash", "preview": null, "event_dedup_key": "msg_1:req_1"
  }]
}
```

```json
{"sessions": 1, "events": 1, "messages": 1}
```

| Record | Recognized by | If the server already has it |
|---|---|---|
| session | `harness`, `ext_id` | merged: new values win, `null` changes nothing, the time span only grows |
| event | `harness`, `dedup_key` | ignored |
| message | `harness`, `session_ext_id`, `key` | ignored |

- The answer counts only new or changed records. Zero is a success.
- Limits: 5000 records and 16 MiB uncompressed per request, 1024 bytes per ID. IDs and
  `harness` must not be empty.
- One invalid record rejects the whole request, and nothing from it is stored.
- A session, event or message can have at most 1 MiB of JSON. Skip a larger one.
- After a timeout or lost connection, send the same request again. Mark records as pushed
  only after a 200.
- Push only data this PC read itself, never data it pulled. Push a session again only when
  it changed here.
- Costs calculated by the app are not sent. Each PC prices events with its own table.
- Apply the `privacy` setting before sending. `title`, `preview` and `raw` can hold private
  text; send `raw` as `null`.

## Pull

`GET /api/v1/changes?since=<cursor>&limit=1000` (`limit` is 1 to 5000)

```json
{
  "server_id": "1f0cccc837ab647f4718934066d70ab3",
  "records": [
    {"seq": 42, "kind": "event", "device": "desktop", "data": {"harness": "claude_code"}}
  ],
  "next": 42,
  "has_more": false
}
```

`kind` is `session`, `event` or `message`. `data` is the whole object in the form used by
push (shortened here). `device` is the PC that sent the record first.

A page ends after `limit` records or before the record that would take it over 16 MiB of
`data`, whichever comes first. It always has at least one record if there is any left, so a
page with fewer than `limit` records is not a sign of the end. Only `has_more` is.

1. If `server_id` differs from the stored one, discard the page and start a full sync.
2. Store the records and `next` in one local transaction.
3. Repeat with `since=<next>` while `has_more` is true.

What the client must handle:

- **Its own records come back too.** Skip those it already has.
- **A session can arrive after its events and messages,** even on a later page, because a
  changed session moves to the end. Create a placeholder session and fill it in later.
- **A session can arrive many times.** Each time it is the complete merged version.
- **`project_path` belongs to another PC.** Do not look it up on the local disk.

## Goose IDs

Goose IDs are unique only inside one PC's database. Sent unchanged, a second PC's events
are silently dropped and its sessions are mixed with those of the first. The server does
not correct this, so for `goose` the client must put `<machine ID>/` in front of:

- session: `ext_id`, `parent_ext_id`, `resumed_from_ext_id`
- event: `dedup_key`, `session_ext_id`
- message: `session_ext_id`, `event_dedup_key`

When pulling, skip Goose records that start with this PC's own machine ID, or its usage is
counted twice. Keep the prefix on records from other PCs.

Zed, Hermes Agent and Grok Build can produce different events on two PCs when their data
folder was copied between them. If this PC read a session of one of these itself, skip the
events and messages pulled for that session, or its usage is counted twice.

## Full sync

Set the cursor to 0, mark all of this PC's own data as not pushed, then push and pull as
usual. Known records are ignored, so this is safe to repeat. Do it when:

- `server_id` changed
- the server answers `cursor_ahead`
- the user asks for it

The client needs a button or command for the last case. After a backup is restored,
`server_id` stays the same, and once new records have pushed `seq` past the client's cursor
there is no `cursor_ahead` either. Run a full sync on every PC after restoring a backup.

## Errors

```json
{"error": {"code": "unauthorized", "message": "missing, expired or revoked token"}}
```

Decide by `code`. `message` is text for the user. A proxy in between may answer without
this body; then decide by the HTTP status.

| Status | `code` | What the client does |
|---|---|---|
| 401 | `unauthorized` | delete the token, stop syncing, ask the user to log in |
| 401 | `bad_credentials` | ask for the username and password again |
| 403 | `device_required` | log in again with `device` |
| 409 | `setup_required` | send the user to the web page to create the login |
| 409 | `cursor_ahead` | run a full sync |
| 413 | `too_many_records` | send smaller requests |
| 413 | `bad_request` | body over 16 MiB: send smaller requests |
| 422 | `invalid` | do not repeat unchanged; `message` names the bad record or field |
| other 4xx | `bad_request` | a client bug: do not repeat unchanged |
| 429 | `too_many_attempts` | wait the seconds in `Retry-After`; only affects logins and password checks |
| 500 | `internal` | keep the data and try at the next sync |
| no answer | | keep the data and try at the next sync |

A failed sync must never block the app or lose local data. A changed password, a device
logged out on the web page or a new login under the same device name shows up as
`unauthorized` on the next call.
