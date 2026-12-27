# Architecture

```mermaid
flowchart LR
  subgraph pcs["Your PCs"]
    direction TB
    A["<b>Desktop</b><br/>TokenBurnTrack<br/>local tbt.sqlite"]
    B["<b>Laptop</b><br/>TokenBurnTrack<br/>local tbt.sqlite"]
    W["<b>Browser</b><br/>first-run setup,<br/>devices, password"]
  end

  P["Reverse proxy<br/>optional, does HTTPS"]

  subgraph box["Docker container: scratch image, drops root, read-only"]
    direction TB
    T["<b>Port 12847</b><br/>TLS handshake,<br/>plain HTTP is redirected"]
    R["<b>HTTP API</b> (axum)<br/>gzip, 16 MiB body limit"]
    U["<b>Auth</b><br/>Argon2id password,<br/>token per device, attempt limit"]
    S["<b>Sync</b><br/>push: deduplicate, merge<br/>changes: read after cursor"]
    D[("<b>/data volume</b><br/>sync.sqlite,<br/>tls-cert.pem, tls-key.pem")]
    T --> R
    R --> U --> S --> D
  end

  A <-->|"HTTPS: push / changes"| T
  B <-->|"HTTPS: push / changes"| T
  W <-->|"HTTPS: login / status"| T
  pcs <-.->|"HTTPS"| P
  P <-.->|"plain HTTP, only with<br/>TBT_SYNC_TLS=off"| R
```

One sync, seen from the laptop:

```mermaid
sequenceDiagram
  participant L as Laptop
  participant S as Sync server
  participant D as sync.sqlite
  Note over L,S: all over HTTPS, laptop checks the certificate
  L->>S: POST /login (username, password, device)
  S-->>L: token, stored on the laptop
  loop every sync
    L->>S: POST /push (new sessions, events, messages, usage)
    S->>D: one transaction: skip known, merge sessions, keep the larger usage
    S-->>L: how many were new
    L->>S: GET /changes?since=cursor
    S->>D: records with seq > cursor
    S-->>L: records, next cursor, has_more
    L->>L: store and price them, then save the cursor
  end
```

## Decisions

- **Local first.** Every PC keeps its full database and works offline. The server is a
  meeting point, not the place the app reads from.
- **Records, not database files.** Row IDs, log cursors and prices are local to a PC, so
  copying `tbt.sqlite` around would break it. Only data with an identity that is the same
  on every PC is synced:

  | Record | Identity | When it is pushed again |
  |---|---|---|
  | event (one API call) | `harness`, `dedup_key` | ignored |
  | session | `harness`, `ext_id` | merged: new values win, missing values never do, the time span only grows |
  | message metadata | `harness`, `session_ext_id`, `key` | ignored |
  | usage (all events of one session) | `harness`, `session_ext_id` | replaced as a whole if the new one is larger, otherwise ignored |

- **Usage records.** In Zed, Hermes Agent and Grok Build the key of an event can depend on
  when the app read it, so the same usage read twice gets different keys. For these the app
  sends all events of a session as one record. The larger token total wins. With equal
  totals, more events win. Totals are never added up, and the push order does not change
  them.
- **Old events are replaced.** The first usage record of a session deletes the `event`
  records of that session in the same transaction. Later `event` records for it are ignored.
  Nothing is deleted before its replacement exists, so usage from a PC that is gone stays
  until another PC sends the same session.
- **Protocol 2.** `/info` reports the protocol number. Usage records came with 2. The stored
  tables are the same, so the data version did not change.
- **Costs are not synced.** Prices belong to each PC, which prices the events it pulls
  with its own table. Two PCs with different price overrides show different costs.
- **One growing number.** Each stored or changed record gets the next `seq`, and a client
  remembers the last one it has seen. Writes go through one connection in one
  transaction, so a client can never skip a record that was still being written. A page of
  changes ends at the record limit or at 16 MiB of data, whichever comes first.
- **SQLite.** One user and a few PCs need no database server. All synced data is in one file.
  A backup also needs the two TLS files, or a restored server makes a new certificate and
  every PC must connect again.
- **HTTPS by default, on one port.** The first byte of a connection tells TLS from plain HTTP.
  Plain HTTP never reaches the API: it gets a `307` to `https://`. It is not a 308, which
  browsers would remember after TLS is turned off. There is no HSTS, because with a self-signed
  certificate it takes away the browser's option to continue. Only `GET /healthz` is answered
  over plain HTTP, so the health check needs no certificate.
- **Self-signed certificate.** The server creates `tls-key.pem` and `tls-cert.pem` in the data
  directory on first start and uses them as they are from then on. A key without a certificate
  gets a new one. A certificate without a key stops the start with an error. The app trusts the
  certificate by its SHA-256 fingerprint, which the server prints at every start.
- **`TBT_SYNC_TLS=off` for reverse proxies.** With TLS on, a redirect would loop behind a proxy
  that forwards plain HTTP. A plain request with `X-Forwarded-For`, `X-Forwarded-Proto` or
  `Forwarded` therefore gets an error that names the setting.
- **`aws-lc-rs` for TLS.** It offers post-quantum key exchange, which protects traffic that
  someone captures today, and it builds with the C compiler SQLite already needs.
- **Data version.** The database stores the version of its data (`PRAGMA user_version`,
  now 1). On start the server brings older data up to its own version in one transaction,
  and refuses data from a newer server. To change what is stored, add a step at the end of
  `MIGRATIONS` in `src/db.rs`. If a step changes records the PCs have already pulled, it
  must also give them a new `seq`, or the PCs will not see the change.
- **`scratch` image.** The binary is static, so the image has no shell, package manager or
  libc to patch. The binary also does its own health check.
- **One login.** The server belongs to one person. The login is created in the browser on
  first run, with a setup code from an environment variable. A code of your own keeps others
  on the network from claiming a fresh server, the public default does not. Each PC
  gets its own token, which can be revoked. Only hashes of the password and tokens are stored.
