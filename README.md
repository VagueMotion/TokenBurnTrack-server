# TokenBurnTrack Server

Self-hosted sync server for [TokenBurnTrack](https://github.com/VagueMotion/TokenBurnTrack).
It holds the usage data of your PCs and passes it between them. Written in Rust, runs as a
single static binary in an empty Docker image, stores everything in one SQLite file.

> [!NOTE]
> The desktop app cannot talk to the server yet. The sync client is the next step, see the
> [plan](docs/architecture.md#implementation-plan).

## Run

Create a random **setup code**, which you need to create your login, and start the server:

```sh
printf '\nTBT_SYNC_SETUP_CODE=%s\n' "$(openssl rand -hex 8)" >> .env
chmod 600 .env
docker compose up -d --build
```

This builds the image from source. To use the prebuilt one (amd64), which GitHub Actions
publishes on every push to the `release` branch:

```sh
docker login ghcr.io
docker compose pull
docker compose up -d
```

The login needs a GitHub token with `read:packages` while the package is private.

To run the prebuilt image without the source code, save this as `compose.yaml` in an empty
directory, create `.env` there as above and run the same commands:

```yaml
services:
  tokenburntrack-server:
    image: ghcr.io/vaguemotion/tokenburntrack-server:latest
    container_name: tokenburntrack-server
    restart: unless-stopped
    ports:
      - "12847:12847"
    environment:
      TBT_SYNC_SETUP_CODE: ${TBT_SYNC_SETUP_CODE:-}
    volumes:
      - data:/data

volumes:
  data:
```

Open `http://<server>:12847`, enter the setup code from `.env` and choose your username and
password. The code works only while there is no login.

> [!WARNING]
> The server speaks plain HTTP, so the password and tokens can be read on the way. Outside
> a network you trust, put it behind a reverse proxy with HTTPS (Caddy, Traefik, nginx) or
> a VPN, and publish the port only to that proxy: `"127.0.0.1:12847:12847"` in `compose.yaml`.

### Advanced: recommended options

Add these under `tokenburntrack-server:`. The `compose.yaml` in this repository already has them.

```yaml
    read_only: true
    cap_drop: [ALL]
    security_opt: ["no-new-privileges:true"]
```

## Manage

- **Log out a PC or change the password:** on the web page.
- **Forgot the password:** if `.env` has no `TBT_SYNC_SETUP_CODE`, add it as in [Run](#run).
  An older `compose.yaml` also needs the `environment` lines from there. Run
  `docker compose up -d`, as a restart does not read `.env` again. Then
  `docker compose exec tokenburntrack-server /tbt-sync-server reset-login` removes the login
  and logs out every PC. Create a new login with the setup code. Synced data stays.
- **Back up:** run `docker compose stop`, copy the `data` volume, then run
  `docker compose start`.
- **Update:** back up, then run `docker compose up -d --build` with the new code. Stored
  data is migrated on start. An older server cannot open migrated data.
- **Bind mount instead of a volume:** the container runs as user 10001, so run
  `chown 10001:10001` on the directory first, and `chmod 2770` to give the group access.

| Variable | Default | |
|---|---|---|
| `TBT_SYNC_ADDR` | `0.0.0.0:12847` | listen address |
| `TBT_SYNC_DATA` | `/data` | data directory |
| `TBT_SYNC_SETUP_CODE` | | needed to create the login, at least 8 characters |

## What is stored

Sessions (title, project path, git branch, times), the usage of each API call (time,
provider, model, token counts, reported cost) and message metadata. Message text is stored
only if a client sends previews. The data is not encrypted on disk, so whoever runs the
server can read it.

New database files have mode 0660, so only their owner and group can read and write them. To
give the group access to an existing data directory, run `chmod 2770` on it and `chmod 660` on
the `sync.sqlite*` files in it.

## Develop

```sh
cargo test
TBT_SYNC_DATA=./data TBT_SYNC_ADDR=127.0.0.1:12847 TBT_SYNC_SETUP_CODE=dev-code cargo run
```

- [Architecture, with diagrams](docs/architecture.md)
- [API](docs/api.md)
- [Client and server communication](docs/client-protocol.md)

## License

GPL-3.0-or-later, like TokenBurnTrack. See [LICENSE](LICENSE).
