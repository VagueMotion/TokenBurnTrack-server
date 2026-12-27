# Client and server communication

How the TokenBurnTrack app (the client) talks to the sync server.
[api.md](api.md) is the short reference of all calls.

## Basics

- The client always starts the exchange. The server never contacts a PC.
- HTTPS with JSON, base path `/api/v1`. The client checks the server's certificate, see
  [Certificate check](#certificate-check).
- Plain HTTP requests get a `307` to the same address with `https://`. Do not follow it. Stop
  and show the user the new address.
- Before the password or token is sent, call `GET /info` without the token: when connecting, at
  the start of every sync and when disconnecting. If it fails, send nothing more. This keeps
  them off the network when the stored address still starts with `http://`.
- With `TBT_SYNC_TLS=off` the server itself speaks plain HTTP. This is for a reverse proxy that
  does HTTPS, so the client still uses an `https://` address.
- Send `Content-Type: application/json` with every body. Bodies may be compressed with
  `Content-Encoding: gzip`.
- After login, every call carries `Authorization: Bearer <token>`.
- Times are RFC 3339 in UTC. `reported_cost` is a decimal in a string.

```mermaid
sequenceDiagram
  participant C as Client (one PC)
  participant S as Sync server
  Note over C,S: Connect once
  C->>S: TLS handshake
  S-->>C: certificate: public CA or trusted fingerprint, else stop
  C->>S: GET /info
  S-->>C: protocol, version, setup_required
  C->>S: POST /login (username, password, device)
  S-->>C: token
  Note over C,S: Every sync, with the same certificate check
  C->>S: GET /info
  S-->>C: protocol must be 2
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
{"protocol": 2, "version": "0.3.2", "setup_required": false}
```

- `protocol` is not 2: stop and tell the user which side to update.
- Check this at the start of every sync too, before a full sync is prepared and before
  anything is sent. A protocol 1 server ignores `usage` without an error, so the client would
  mark data as sent that was never stored.
- `setup_required` is true: send the user to the server's web page to create the login
  with the setup code from the server's `SETUP_CODE` variable, or the default `setup-TBT`.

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

**3. Disconnect.** Call `GET /api/v1/info` without the token first. If the server answers it,
whatever its `protocol`, `POST /api/v1/logout` ends the token. If not, skip the logout, delete
the local token and tell the user that the logout is not confirmed. The token then stays valid
until the PC logs in again under the same device name or is logged out on the web page. Synced
data stays on the server.

## Certificate check

By default the server uses a certificate it made itself, so the client must be able to trust
one by its fingerprint. The check is part of the TLS handshake:

1. Do the normal check: public CA, host name and expiry. If it passes, continue.
2. If it fails, accept the certificate only if its fingerprint is the one stored for this
   server. Name and expiry do not matter then.
3. Otherwise stop the handshake, before any request is sent.

Always check the handshake signatures, also for a trusted fingerprint.

When step 3 stops the client:

- **While connecting:** show the fingerprint and ask the user to compare it with the one the
  server prints in its log at every start (`docker logs tokenburntrack-server`). If the user
  trusts it, connect again with this fingerprint and store it with the account.
- **For a stored account:** stop with an error and do not offer to trust the new certificate.
  Tell the user to disconnect and connect again only if the server's certificate was replaced on
  purpose, and that otherwise someone may be intercepting the connection.

The fingerprint is the SHA-256 of the server's certificate in DER form, as uppercase hex pairs
joined with colons (`AB:CD:…`, 95 characters). This command prints the same form:

```sh
openssl x509 -in tls-cert.pem -noout -fingerprint -sha256
```

## What the client stores

| Value | Use |
|---|---|
| server URL, token | every call |
| certificate fingerprint, if the user trusted one | every TLS handshake |
| `server_id` | notices that the server was replaced |
| cursor | the last `next` it has stored; starts at 0 |
| what is not pushed yet | the next push |
| machine ID | a random ID made once per PC, for Goose IDs (see below) |

## Push

`POST /api/v1/push` sends what this PC read from its own logs. All four lists are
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
  }],
  "usage": [{
    "harness": "grok_build", "session_ext_id": "s2",
    "events": [{
      "harness": "grok_build", "dedup_key": "s2:1", "session_ext_id": "s2",
      "ts": "2026-12-27T10:15:00Z", "provider": "xai", "model": "grok-build",
      "input_tokens": 1000, "output_tokens": 600, "cache_write_5m_tokens": 0,
      "cache_write_1h_tokens": 0, "cache_read_tokens": 0, "reasoning_tokens": 0,
      "reported_cost": null, "project_path": null, "git_branch": null, "raw": null
    }]
  }]
}
```

```json
{"sessions": 1, "events": 2, "messages": 1}
```

| Record | Recognized by | If the server already has it |
|---|---|---|
| session | `harness`, `ext_id` | merged: new values win, `null` changes nothing, the time span only grows |
| event | `harness`, `dedup_key` | ignored |
| message | `harness`, `session_ext_id`, `key` | ignored |
| usage | `harness`, `session_ext_id` | replaced as a whole if the new one is larger, see [Usage records](#usage-records) |

- The answer counts only new or changed records. Zero is a success. `events` also counts all
  events of the `usage` records that were stored.
- Limits: 5000 records and 16 MiB uncompressed per request, 1024 bytes per ID. IDs and
  `harness` must not be empty. A `usage` record counts as one record. One that does not fit
  in 16 MiB cannot be sent; skip it.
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

`kind` is `session`, `event`, `message` or `usage`. `data` is the whole object in the form
used by push (shortened here). `device` is the PC that sent the record first. For `usage` it
is the PC that sent the stored version.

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
- **A usage record can arrive many times.** Each time it replaces the one before, see
  [Usage records](#usage-records).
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

## Usage records

For `zed`, `hermes_agent` and `grok_build` the client must send `usage` records and no
`events`. All other harnesses use `events`.

**Why.** The `dedup_key` of these events can depend on when the app read them. Zed and Hermes
Agent store running totals, and the app records the growth since its last read. The last turn
of Grok Build can still grow and then gets a new key. If the same usage is read twice, because
the local database was deleted or the session was copied to another PC, the keys differ and
the server would count both.

**Send.** A `usage` record holds all events this PC read for one session, each with its own
time. When one of them is new, send the whole record again, not only the new event. Every
event must have the `harness` and `session_ext_id` of the record, and there must be at least
one.

**What the server keeps.** One record per session. The total is input, output, cache write and
cache read tokens of all events.

- No record yet: the new one is stored. The `event` records of the session that an older app
  sent are deleted in the same transaction.
- The new total is larger, or it is equal and the new record has more events: it replaces the
  old one and gets a new `seq`.
- Otherwise the new one is ignored.
- `event` records sent later for a session with a `usage` record are ignored.

**Receive.**

- If this PC read the session itself, skip the `usage` record, and also the events and messages
  pulled for that session. Otherwise its usage is counted twice.
- If not, replace all pulled events of the session with those of the record, in the
  transaction of the page. Never add them to what is there.
- `event` records of these harnesses still arrive for sessions no updated PC has sent yet.
  Store them as usual.

**Limits.**

- If a session is continued separately on two PCs, other PCs show only the larger copy. A PC
  that read the session shows its own.
- If a local database is deleted and read again, that usage can get the time of the new read.
- The first `usage` record replaces the old events even if it is smaller. Usage of the same
  session that only a PC that is gone had read is lost.
- A session over 16 MiB is not synced.

**Upgrade order.** Update the app on every PC first, then the server, because an old app cannot
trust a self-signed certificate. Then follow the
[upgrade steps](../README.md#upgrade-from-030-or-older). An updated app does not sync with a
protocol 1 server until that is updated too. An old app that still reaches the server, through
a reverse proxy or with a certificate from a public CA, keeps running, but it does not get new
usage of these harnesses until it is updated. The updated app must send all its `usage` records
and pull from 0 once. Usage that was counted twice is repaired when a PC that read the session
has done this.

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
| 307 | | do not follow it: stop and show the user the `https://` address |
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
| 500 | `proxy_needs_tls_off` | keep the data; the server needs `TBT_SYNC_TLS=off` behind this proxy |
| untrusted certificate | | send nothing, see [Certificate check](#certificate-check) |
| no answer | | keep the data and try at the next sync |

A failed sync must never block the app or lose local data. A changed password, a device
logged out on the web page or a new login under the same device name shows up as
`unauthorized` on the next call.
