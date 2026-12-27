# Encrypt data sent between client and server

Issue: [#2](https://github.com/VagueMotion/TokenBurnTrack-server/issues/2)

## Goal

Someone who captures the traffic between the app or a browser and the server sees only
encrypted data, without the user setting up a proxy or VPN. Done when:

- the password, setup code, token and synced data are not readable in captured traffic
- the app can connect to the encrypted server
- the README, `compose.yaml` and `docs/client-protocol.md` describe the new setup

Out of scope: end-to-end encryption (option 2 of the issue), encryption on disk, ACME
certificates, automatic certificate renewal, and version bumps or releases.

## Architecture

![Architecture](architecture.svg)

Source: [architecture.drawio](architecture.drawio)

- **HTTPS is on by default, on the same port 12847.** The server looks at the first byte of
  each connection. `0x16` starts a TLS handshake, anything else is plain HTTP.
- **Plain HTTP never reaches the API.** It gets a `307` to the same host, port and path with
  `https://`. The only exception is `GET /healthz`, which holds nothing secret and keeps the
  container health check free of certificate handling. 307 and not 308, because browsers cache
  308 and would be stuck after TLS is turned off. No HSTS, because with a self-signed
  certificate it takes away the browser's option to continue.
- **Connected apps do not leak their token when they sync.** Each sync starts with
  `GET /info` without a token. The redirect stops it there, and the app already shows the
  `https://` address to use. Disconnecting sends the token right away today, so the updated app
  asks `GET /info` first there too, and skips the logout call if that fails. The token then
  stays valid on the server until the PC connects again under the same device name.
- **The certificate comes from the data directory.** `tls-cert.pem` and `tls-key.pem` are
  created on first start (self-signed, ECDSA P-256, `rcgen` default validity). If both exist
  they are used as they are, so a user can put their own there. The key is written first. A key
  without a certificate, for example after a crash between the two, gets a new certificate for
  that key. A certificate without a key is an error, because nothing can be made to fit it.
- **The app trusts a self-signed certificate by its fingerprint.** A certificate that a public
  CA vouches for is accepted as before. For any other, the app stops during the handshake,
  before it sends anything, and shows the SHA-256 fingerprint. The server prints the same
  fingerprint at every start. The user compares them and chooses to trust it, and the app
  stores it with the account. Another certificate later stops the sync with an error.
- **`TBT_SYNC_TLS=off`** serves plain HTTP as before, for a reverse proxy that does HTTPS.
  Existing proxy setups that forward plain HTTP must set it. A plain request that carries
  `X-Forwarded-For`, `X-Forwarded-Proto` or `Forwarded` came through such a proxy, and a
  redirect would loop, so it gets an error that names the setting instead.
- **`aws-lc-rs` on both sides.** It offers post-quantum key exchange, which protects traffic
  captured today, and it builds on Alpine with only the C compiler that SQLite already needs.
  `ureq` in the app already uses it.
- **The protocol number stays 2.** Only the transport changes.

The fingerprint is the SHA-256 of the certificate in DER form, as uppercase hex pairs joined
with colons (`AB:CD:…`, 95 characters), the form Firefox and `openssl x509 -fingerprint` use.

## Tasks

T1 and T2 are in this repo, on `feat/encrypt-transfer`. T3 is in
[VagueMotion/TokenBurnTrack](https://github.com/VagueMotion/TokenBurnTrack), on
`feat/sync-tls-pinning`, branched from `master`.

### T1: HTTPS in the server
- Depends on: none
- Files: `Cargo.toml`, `Cargo.lock`, `src/lib.rs`, `src/tls.rs` (new), `src/api.rs`,
  `src/main.rs`, `src/user.rs`, `tests/tls.rs` (new)
- Work:
  - Dependencies, both with `default-features = false`: `rcgen` 0.14.12 with `pem`,
    `aws_lc_rs`, and `tokio-rustls` 0.26.6 with `aws_lc_rs`, `tls12`. Use `rustls` through
    `tokio_rustls::rustls`.
  - `tls::Tls { config: Arc<ServerConfig>, fingerprint: String }` and
    `tls::load_or_create(data: &Path) -> anyhow::Result<Tls>`. Create the key with mode 0600
    from the moment it exists. Write each file to a temporary name and rename it, the key
    first, so that a crash at any point does not block the next start. Remove a leftover
    temporary file first and call `sync_all` before the rename. Names in the certificate: `localhost` and `tokenburntrack-server`. Pass the `aws_lc_rs`
    provider explicitly.
  - `tls::serve(listener: TcpListener, tls: Option<Tls>, app: App, shutdown)`. With `None`,
    the API over plain HTTP as today. With `Some`, one task accepts connections, and a task per
    connection peeks at the first byte and does the handshake, both within 10 seconds, so a
    silent client blocks nobody. TLS connections go to `api::router`, plain ones to
    `api::redirect_router`, each through its own `axum::serve` with a channel-backed
    `axum::serve::Listener`. Both shut down gracefully. Accept through axum's `Listener` for
    `TcpListener`, which waits after errors such as too many open files. The `accept` of the
    channel-backed listener waits forever once its channel is closed.
  - `api::redirect_router(app)`: `/healthz` as in the main router, everything else a 307 built
    from the `Host` header and the path with query. 400 without a usable `Host`. With one of the
    proxy headers above: 500 with the usual JSON error body, whose message names
    `TBT_SYNC_TLS=off`, and one line in the log for the first such request.
  - `main.rs`: `TBT_SYNC_TLS` is `on` (default) or `off`, anything else is an error. Add it
    to the usage text. Print the scheme and, with TLS, the fingerprint at every start. With
    `off`, print that traffic is not encrypted. The health check stays plain HTTP.
  - `user.rs`: `take_over` also changes the owner of the two TLS files and their temporary
    names, but ignores errors for them, because a user may mount them read-only. A file that
    cannot be read afterwards gives an error that names the file.
- Done when: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`
  pass. `tests/tls.rs` uses real sockets and covers: a recording TCP proxy sees neither the
  setup code, password, token nor a pushed title; plain HTTP is redirected with its path and
  query and `/healthz` answers 200; a proxied plain request gets the error; a silent connection does not block others; the certificate
  survives a restart; a lone certificate is refused and a
  lone key gets a certificate; the key has mode 0600; `None`
  serves the API over plain HTTP.

### T2: Server docs and compose file
- Depends on: none (the behavior is fixed by this plan)
- Files: `README.md`, `compose.yaml`, `docs/client-protocol.md`, `docs/architecture.md`,
  `docs/api.md`, `web/index.html` only if its text becomes wrong
- Work: describe the `https://` address, the browser warning, where to find the fingerprint
  (`docker logs tokenburntrack-server`), `TBT_SYNC_TLS`, using an own certificate, and the
  upgrade: update the app first, existing PCs must disconnect and connect again with
  `https://` under the same device name, open browser tabs must be reloaded, reverse proxies need
  `TBT_SYNC_TLS=off`, and a password that was used over plain HTTP should be changed. Replace the plain HTTP warning.
  Say that own files must be readable by the owner of the data directory. Rewrite the
  "Upgrade order" paragraph in `client-protocol.md`, which says to update the server first.
  Correct the claims that everything is in one file to back up: without the two TLS files a
  restored server gets a new certificate, and every PC must connect again. Correct the
  "HTTPS (recommended)" proxy in the architecture diagram. `compose.yaml` gets `TBT_SYNC_TLS: ${TBT_SYNC_TLS:-on}`. In `client-protocol.md` specify the
  certificate check and the fingerprint form for clients.
- Done when: `docker compose config` accepts the file, and
  `grep -rniE 'plain http|no https|http://' README.md docs/*.md` finds no outdated claim.

### T3: Certificate pinning in the app
- Depends on: none (the fingerprint form above is the interface)
- Files: `Cargo.toml`, `Cargo.lock`, `packaging/flatpak/cargo-sources.json`,
  `crates/tbt-sync/Cargo.toml`, `crates/tbt-sync/src/{lib,client,account,error,run}.rs`,
  `crates/tbt-sync/src/tls.rs` (new), `crates/tbt-sync/tests/**`,
  `crates/tbt-app/src/server_sync.rs`, `crates/tbt-app/src/pages/settings/sync.rs`,
  `crates/tbt-app/tests/settings_sync.rs`, `docs/sync.md`, `README.md`
- Work:
  - `ureq` cannot take a custom verifier, so add a connector for its transport chain, used in
    place of its rustls connector with the rest of the default chain kept (including the
    CONNECT proxy, without the private connector that only logs a SOCKS warning). Remove the brackets of IPv6 hosts for the server name, flush after each
    write so a failed write is reported, and record a fingerprint only for the server itself,
    not for an `https://` proxy. Direct dependencies `rustls` and `webpki-roots`, in the versions `ureq`
    already locks.
  - The verifier first runs the normal WebPKI check. If that fails, it accepts only a
    certificate whose fingerprint is the pinned one, ignoring name and expiry. Otherwise it
    records the fingerprint and fails the handshake. Handshake signatures are always checked.
  - `Account` gets `certificate: Option<String>` with `#[serde(default)]`, so existing files
    still load. `connect` takes the fingerprint the user trusts as `Option<&str>`. Every
    `Client` for a stored account uses the stored fingerprint.
  - `disconnect` calls `GET /info` without the token first and sends the logout only if the
    server answers it, whatever its protocol number. Otherwise it removes the local token and reports the logout as not confirmed.
  - `SyncError::UntrustedCertificate { fingerprint }` from `connect`, and
    `SyncError::CertificateChanged` for a stored account. The second one says to disconnect
    and connect again only if the server's certificate was replaced on purpose, and that
    someone may be intercepting the connection otherwise.
  - Settings page: on `UntrustedCertificate` show the fingerprint, say to compare it with the
    one in the server's log, and offer *Trust and connect*, which connects again with that
    fingerprint. The offer belongs to the address it was made for: it is hidden while another
    address is entered, and connecting again normally drops it.
  - Docs: how to connect and compare the fingerprint, and what is stored. The "Updating"
    section says to update the server first; for the change to HTTPS it must say to update the
    app on every PC first, then the server, then disconnect and connect again.
- Done when: `scripts/check.sh tbt-sync tbt-app` passes, with tests against a local TLS server
  for: an unknown certificate fails with the right fingerprint and the server receives no
  request; disconnecting from an `http://` address that redirects never sends the token; the
  pinned one works for connect, sync and disconnect; another certificate gives
  `CertificateChanged`; `https://[::1]` works; an old account file without `certificate` loads.

## Execution order

| Wave | Tasks | Runs |
|---|---|---|
| 1 | T1, T2, T3 | in parallel |

T1 and T2 share the working tree of this repo and touch different files. T3 has its own
worktree of the app repo.

## Final check

```sh
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
docker build -t tbt-sync-tls-test .
```

In the app repo: `scripts/check.sh tbt-sync tbt-app`.

End to end: start the built image with a scratch volume, see it become healthy, create the
login over HTTPS, and connect and sync the app's `tbt-sync` crate against it with the
fingerprint from the log. A capture of that traffic holds no password, token or session title.
