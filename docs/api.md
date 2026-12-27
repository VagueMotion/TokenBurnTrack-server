# API

Base path `/api/v1`, JSON in and out. Request bodies may use `Content-Encoding: gzip`.
Every call except `info`, `setup` and `login` needs `Authorization: Bearer <token>`.

Errors have a fitting HTTP status and this body. Match on `code`; `message` is for people.

```json
{"error": {"code": "bad_credentials", "message": "wrong username or password"}}
```

| Call | Body | Answer |
|---|---|---|
| `GET /info` | | `protocol` (now 1), `version`, `setup_required` |
| `POST /setup` | `setup_code`, `username`, `password` | 201 |
| `POST /login` | `username`, `password`, `device` | `token` |
| `POST /logout` | | 204, the token stops working |
| `POST /password` | `current`, `new` | 204, all other tokens stop working |
| `GET /status` | | totals and `devices` |
| `DELETE /devices/{id}` | | 204, the device is logged out, its data stays |
| `POST /push` | `sessions`, `events`, `messages` | how many of each were new or changed |
| `GET /changes?since=0&limit=1000` | | `server_id`, `records`, `next`, `has_more` |

`GET /healthz` (no base path) answers 200 when the database is readable.

After 10 failed logins or setup codes in a minute, further attempts get 429 with
`Retry-After`. Tokens already issued keep working.

**Login.** Give each PC its own `device` name. Its token lasts until it is logged out or
logs in again: each device has one token, and a new login replaces it. Two PCs with the same
name log each other out. A login without `device` gives a 12-hour browser token that can
read but not push, and ends no other token.

**Push.** At most 5000 records and 16 MiB (uncompressed) per request. A request is stored
completely or not at all, and can be repeated safely. A session, event or message can have
at most 1 MiB of JSON.

```json
{
  "sessions": [{
    "harness": "claude_code", "ext_id": "s1", "project_path": "/home/u/repo",
    "title": "Fix the parser", "git_branch": "main", "harness_version": "2.1.330",
    "started_at": "2026-11-23T10:00:00Z", "ended_at": null,
    "parent_ext_id": null, "resumed_from_ext_id": null
  }],
  "events": [{
    "harness": "claude_code", "dedup_key": "msg_1:req_1", "session_ext_id": "s1",
    "ts": "2026-11-23T10:15:00Z", "provider": "anthropic", "model": "claude-sonnet-4-5",
    "input_tokens": 10, "output_tokens": 20, "cache_write_5m_tokens": 0,
    "cache_write_1h_tokens": 0, "cache_read_tokens": 500, "reasoning_tokens": 0,
    "reported_cost": "0.0123", "project_path": "/home/u/repo", "git_branch": "main",
    "raw": null
  }],
  "messages": [{
    "harness": "claude_code", "session_ext_id": "s1", "key": "m1",
    "ts": "2026-11-23T10:15:00Z", "role": "assistant", "kind": "tool_use",
    "tool_name": "Bash", "preview": null, "event_dedup_key": "msg_1:req_1"
  }]
}
```

These are `SessionUpsert`, `UsageEvent` and `MessageRecord` from `tbt-core`, as serde
writes them; messages also carry their `harness`. Unknown fields are ignored.

**Changes.** Each record is `{"seq", "kind", "device", "data"}`, where `kind` is `session`,
`event` or `message`, `data` is the object as pushed and `device` is the PC that sent it
first. The answer includes the caller's own records. A page also ends at 16 MiB of `data`,
but has at least one record if there is any left. Rely on `has_more`, not on the number of
records.

## Rules for a client

1. Pull until `has_more` is false. Save `next` in the same transaction as the records.
2. Save `server_id` with the cursor. If it changes, or the server answers `cursor_ahead`
   (409), the server was replaced or restored from a backup: push everything again and
   pull from 0.
3. Push sessions only when they changed on this PC, not because they were just pulled.
   Otherwise two PCs with different titles for one session overwrite each other forever.
4. Do not resolve a pulled `project_path` on the local disk. It belongs to another PC.
5. `preview` and `raw` can hold text or details the user may not want to upload. Respect
   the app's `privacy` setting.
