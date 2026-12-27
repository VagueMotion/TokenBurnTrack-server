# Server hardening

## Goal

1. A page of `GET /changes` stays small enough for the client, which rejects answers over
   64 MiB, and a single record has a size limit.
2. When a device logs in again, its previous token stops working.
3. `healthcheck` works when `TBT_SYNC_ADDR` is a specific IP address.
4. Only the owner and group can access the database files. The group can read and write.
5. The setup code comes from an environment variable and never appears in the log.

Out of scope: rate limiting per client, `last_seen` writes, a smaller body limit for login,
backups, deleting data, and the desktop app. The stored data version and the protocol
version do not change.

## Architecture

[Diagram](architecture.svg), source: [architecture.drawio](architecture.drawio)

- **Page size.** A page ends before the record that would take its `data` over 16 MiB, but
  always holds at least one record, so a client always moves forward. `has_more` is true
  when a page ends early. Clients already follow `has_more`, not the record count.
  The parallel branch `fix/sync-double-usage` (`ebb95ef`) has the same limit. This branch
  starts from `main` and uses the same code for it, so that the two merge cleanly.
- **Record size.** `Push::validate` refuses a session, event or message whose JSON is over
  1 MiB with the existing 422 `invalid`. Each session, event and message is checked by
  itself. The limit must not cover the `usage` records of `fix/sync-double-usage`, which
  hold all events of a session. The desktop client already splits such a push and skips
  only the refused record. Larger records already stored are still served; one
  over 16 MiB is alone on its page.
- **One token per device.** `issue_token` deletes the device's old tokens in the
  transaction that adds the new one. Browser sessions are not affected. A second PC using
  the same device name now logs out the first.
- **Health check address.** `0.0.0.0` is checked on `127.0.0.1`. `::` is checked on `::1`, then
  on `127.0.0.1`, because `::1` does not exist where IPv6 is disabled. Any other address is
  checked as it is.
- **File modes.** `sync.sqlite`, `sync.sqlite-wal` and `sync.sqlite-shm` get mode 0660,
  regardless of the umask. The group needs write access because even reading a WAL
  database writes to `-shm`. Existing files that others can access are changed to 0660;
  stricter ones are left alone. SQLite deletes `-wal` and `-shm` on a clean stop, so the
  group must also be able to create files in the directory, and those must keep the group
  the server uses: a data directory created by the server, and `/data` in the image, get
  2770 (setgid). A directory or volume that already exists is not touched. A failed mode
  change is a warning, as the server may not own the file.
- **Setup code.** `TBT_SYNC_SETUP_CODE`, at least 8 characters after trimming. A shorter
  one stops `serve` and `reset-login` with an error, before `reset-login` changes anything.
  Unset or empty after trimming means none, and the server still starts. While there is no
  login, the log says that the code is the value of the variable, or that it must be set. The code is kept in memory as a hash and no
  longer written to the database; `create_account` still removes one stored by an older
  version. It works only while there is no login, so it works again after `reset-login`.

## Tasks

All tasks work in their own worktree and branch. T1, T2, T4 and T5 change different
functions of the same files (`src/db.rs`, `tests/api.rs`), so the branches are merged one
by one. Change only what the task names, to keep the merges simple.

### T1: Page and record size
- Depends on: none
- Files: `src/db.rs` (`changes`), `src/model.rs` (`Push::validate`), `tests/api.rs`,
  `docs/api.md`, `docs/client-protocol.md`
- Work: `MAX_PAGE_BYTES` (16 MiB) in `db.rs` and `MAX_RECORD_BYTES` (1 MiB) in `model.rs`,
  both `pub`. The error names the record, such as `events[3]`. Document that a page may
  hold fewer records than `limit` while `has_more` is true, and the record limit.
- Tests: next to `changes_are_paged_without_gaps`. Records that exceed one page together
  all arrive, in order, over several pages. An oversized stored record (inserted through
  SQL) is served alone. An oversized pushed record is refused and nothing is stored.
- Done when: `cargo test`, `cargo clippy --all-targets` and `cargo fmt --check` are clean

### T2: One token per device
- Depends on: none
- Files: `src/db.rs` (`issue_token`), `tests/api.rs`, `docs/api.md`,
  `docs/client-protocol.md`
- Work: delete the device's tokens before inserting the new one, in the same transaction.
  Document it, also for two PCs with the same name.
- Tests: next to `revoking_and_password_change_log_devices_out`. After a second login the
  old token gets 401 and the new one works; other devices and browser sessions keep
  working, and a browser login ends no session.
- Done when: as T1

### T3: Health check address
- Depends on: none
- Files: `src/main.rs` (`healthcheck`, its call, a new test module)
- Work: `healthcheck(addr: SocketAddr)` connects to the addresses described above, in order,
  until one can be connected to.
- Tests: the addresses for `0.0.0.0`, `[::]`, a specific IPv4 and a specific IPv6 address
- Done when: as T1, and the binary's `healthcheck` succeeds against a server on
  `127.0.0.2`, `[::1]`, `0.0.0.0` and `[::]`

### T4: Database file modes
- Depends on: none
- Files: `src/db.rs` (`Db::open`, a helper, its test module), `README.md` ("What is stored"),
  `Dockerfile` (the mode of `/data`)
- Work: apply the modes described above. No file may be accessible to others at any moment
  after the server created it. State the modes in one README sentence,
  with how to change an existing data directory. In the Dockerfile, `COPY --chmod=2770`
  and `COPY /data /data` both lose the setgid bit. Copying the parent directory keeps it:
  `mkdir -p /out/data && chmod 2770 /out/data`, then
  `COPY --from=build --chown=10001:10001 /out/ /`.
- Tests: a new database and its `-wal` and `-shm`; a new and an existing directory; an
  existing 0644 database becomes 0660; an existing 0600 one stays
- Done when: as T1, also with `umask 077` and `umask 000`, and a new volume of the built
  image has mode 2770, owner and group 10001, and a working server

### T5: Setup code from the environment
- Depends on: none
- Files: `src/main.rs` (all but `healthcheck`), `src/api.rs` (`App`, `setup`), `src/auth.rs`,
  `src/db.rs` (setup code functions), `web/index.html`, `tests/api.rs`,
  `compose.yaml`, `README.md` (all but "What is stored"), `docs/architecture.md`,
  `docs/client-protocol.md`
- Work: `App::new(db: Db, setup_code: Option<&str>)`. Remove `auth::new_setup_code`,
  `Db::new_setup_code`, `Db::setup_code_matches` and `print_setup_code`. A wrong code still
  gives 401 `bad_setup_code` and counts as a failed attempt. Without a configured code,
  `setup` gives the same status and code, with a message that names the variable. The code
  itself is never printed. The comment on `hash_secret` must stay true. `compose.yaml` and the README's Compose file pass
  `TBT_SYNC_SETUP_CODE: ${TBT_SYNC_SETUP_CODE:-}`. The README shows how to put a random
  hex code in `.env` before the first start (Compose expands `$` in values), and for a
  forgotten password: set the variable if it is missing, `docker compose up -d` (a restart
  keeps the old environment), then `reset-login`.
- Tests: setup works with the configured code only; no configured code refuses every code,
  including an empty one; a value of spaces counts as unset; after `reset_account` the same code works again
- Done when: as T1, and starting the binary shows no code in its output with the variable
  set, a hint when it is unset, and an error when it is too short

## Execution order

| Wave | Tasks | Runs |
|---|---|---|
| 1 | T1, T2, T3, T4, T5 | in parallel, one worktree each |

## Final check

After merging all branches: `cargo test --locked`, `cargo clippy --all-targets --locked`,
`cargo fmt --check`, `docker compose config`, a trial merge with
`fix/sync-double-usage`, and one run of the binary covering setup with
the variable, a second login, `healthcheck` on `127.0.0.2`, and the file modes.
