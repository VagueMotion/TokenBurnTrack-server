# Build the binary in the workflow

## Goal

The `Dockerfile` no longer compiles anything. Done when:

- `.github/workflows/build.yml` compiles the static binary, with a cache for Cargo
- the `Dockerfile` only copies `dist/tbt-sync-server` into the image
- `docker compose up` with the repo's `compose.yaml` never builds an image
- the image behaves as before: static binary, `/data` with mode 2770 and owner 10001, same
  port, health check and entrypoint

Out of scope: images for other CPU architectures, version bumps and releases.

## Architecture

![Architecture](architecture.svg)

Source: [architecture.drawio](architecture.drawio)

- **Target `x86_64-unknown-linux-musl`.** The image is empty, so the binary must be static.
  `musl-tools` provides the C compiler that SQLite and `aws-lc-rs` need.
- **`rustup toolchain install` without a version** installs the one from `rust-toolchain.toml`,
  so the version is in one place. It runs before the cache step, which uses the version in its
  key.
- **`Swatinem/rust-cache`** keeps the compiled dependencies between runs.
- **No Docker layer cache.** Without the compile there is no slow layer left to cache.
- **A `busybox` stage creates `/data`,** because `scratch` has no shell. It creates `/out/data`
  and the final stage copies `/out/` to `/`. Copying `/data` directly loses mode 2770.
- **`dist/` is the whole build context** and is ignored by git. `docker build` in a fresh
  checkout fails until the binary is there.

## Tasks

### T1: Move the build
- Depends on: none
- Files: `.github/workflows/build.yml`, `Dockerfile`, `.dockerignore`, `.gitignore`,
  `compose.yaml`
- Work:
  - `build.yml`, after "Read version" and before buildx:
    - step "Install Rust": `sudo apt-get update`, `sudo apt-get install -y musl-tools`,
      `rustup toolchain install`, `rustup target add x86_64-unknown-linux-musl`
    - `Swatinem/rust-cache@v2.9.3`
    - step "Build binary": `cargo build --release --locked --target x86_64-unknown-linux-musl`,
      then copy `tbt-sync-server` from `target/x86_64-unknown-linux-musl/release/` to `dist/`
  - `build.yml`: remove `cache-from` and `cache-to` from `docker/build-push-action`.
  - `Dockerfile`: replace the Rust stage with a `busybox:1.38.0` stage that creates `/out/data`
    with mode 2770. The final stage copies `dist/tbt-sync-server` with mode 755 and keeps
    everything else as it is.
  - `.dockerignore`: `*` and `!dist`. `.gitignore`: add `/dist/`.
  - `compose.yaml`: remove `build: .`.
- Done when: the final check passes.

## Execution order

| Wave | Tasks | Runs |
|---|---|---|
| 1 | T1 | alone |

## Final check

With a musl build of the server in `dist/tbt-sync-server`:

```sh
docker build -t tbt-build-check .
docker run -d --name tbt-build-check tbt-build-check
docker inspect -f '{{.State.Health.Status}}' tbt-build-check   # healthy after 30 seconds
docker cp tbt-build-check:/data - | tar -tv                    # drwxrws---, owner 10001
docker rm -fv tbt-build-check && docker rmi tbt-build-check
docker compose config                                          # no build section
git status --short                                             # dist/ is not listed
```

`build.yml` must be valid YAML and pass `actionlint`. The workflow itself only runs on a push to
`release`.
