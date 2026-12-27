# TokenBurnTrack Server

Self-hosted sync server for [TokenBurnTrack](https://github.com/VagueMotion/TokenBurnTrack).
It holds the usage data of your PCs and passes it between them. Written in Rust, it runs as a
single static binary in an empty Docker image and stores everything in one SQLite file.

> [!NOTE]
> The desktop app cannot talk to the server yet. The sync client is the next step, see the
> [plan](docs/architecture.md#implementation-plan).

## Run

1. Create `.env` with a random setup code. Without it, the code is `setup-TBT`:

   ```sh
   printf '\nSETUP_CODE=%s\n' "$(openssl rand -hex 8)" >> .env
   chmod 600 .env
   ```

2. Build and start the server:

   ```sh
   docker compose up -d --build
   ```

3. Open `http://<server>:12847`, enter the setup code and choose your username
   and password. The code works only while there is no login.

> [!WARNING]
> The default setup code is public. If you use it, anyone who can reach the server can create
> the login before you do, so create yours right after the first start.

> [!WARNING]
> The server speaks plain HTTP, so the password and tokens can be read on the way. Outside
> a network you trust, put it behind a reverse proxy with HTTPS (Caddy, Traefik, nginx) or
> a VPN, and publish the port only to that proxy: `"127.0.0.1:12847:12847"` in `compose.yaml`.

### Prebuilt image

There is an amd64 image, updated on every push to the `release` branch. If the version in
`Cargo.toml` has no GitHub release yet, the push also creates one, tagged `v<version>`, and
tags the image with that version. While the package is
private, log in with a GitHub token that has `read:packages`. Replace step 2 with:

```sh
docker login ghcr.io
docker compose pull
docker compose up -d
```

This also works without the source code: save this as `compose.yaml` in an empty directory
and create `.env` there.

```yaml
services:
  tokenburntrack-server:
    image: ghcr.io/vaguemotion/tokenburntrack-server:latest
    container_name: tokenburntrack-server
    restart: unless-stopped
    ports:
      - "12847:12847"
    environment:
      SETUP_CODE: ${SETUP_CODE:-}
    volumes:
      - data:/data
    read_only: true
    security_opt: ["no-new-privileges:true"]

volumes:
  data:
```

## Configure

| Variable | Default | Description |
|---|---|---|
| `SETUP_CODE` | `setup-TBT` | needed to create the login, at least 8 characters |
| `TBT_SYNC_ADDR` | `0.0.0.0:12847` | listen address |
| `TBT_SYNC_DATA` | `/data` | data directory |

### User

The container starts as root and at once switches to the owner of the data directory. To use a
bind mount instead of the volume, create the directory as your own user first, and the server
runs as you:

```sh
mkdir -p data
```

then use `./data:/data` in `compose.yaml`. If the directory belongs to root, for example because
Docker created it, the server changes its owner to `10001:10001` and runs as that user.

To choose the user and group yourself, set them in `compose.yaml`. That user must be able to
write to the data directory:

```yaml
    user: "1000:1000"
```

## Manage

**Log out a PC or change the password:** use the web page.

**Reset a forgotten password:** run the commands below and create a new login on the web page
with the setup code. This logs out every PC, synced data stays.

```sh
docker compose up -d
docker compose exec tokenburntrack-server /tbt-sync-server reset-login
```

**Back up:** run `docker compose stop`, copy the `data` volume, then run `docker compose start`.

**Update:** back up, get the new code and run `docker compose up -d --build`, or pull the new
prebuilt image. Stored data is migrated on start. An older server cannot open migrated data.

## What is stored

- Sessions: title, project path, git branch, times
- Usage of each API call: time, provider, model, token counts, reported cost
- Message metadata, and message text only if a client sends previews

The data is not encrypted on disk, so whoever runs the server can read it. New database files
have mode 0660, readable and writable only by their owner and group. To give the group access
to a data directory, run `chmod 2770` on it and `chmod 660` on any `sync.sqlite*` files in it.

## Develop

```sh
cargo test
TBT_SYNC_DATA=./data TBT_SYNC_ADDR=127.0.0.1:12847 SETUP_CODE=dev-code cargo run
```

- [Architecture, with diagrams](docs/architecture.md)
- [API](docs/api.md)
- [Client and server communication](docs/client-protocol.md)

## License

GPL-3.0-or-later, like TokenBurnTrack. See [LICENSE](LICENSE).
