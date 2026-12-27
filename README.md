# TokenBurnTrack Server

Self-hosted sync server for [TokenBurnTrack](https://github.com/VagueMotion/TokenBurnTrack).
It holds the usage data of your PCs and passes it between them. Written in Rust, runs as a
single static binary in an empty Docker image, stores everything in one SQLite file.

> [!NOTE]
> The desktop app cannot talk to the server yet. The sync client is the next step, see the
> [plan](docs/architecture.md#implementation-plan).

## Run

```sh
docker compose up -d --build
docker compose logs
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
directory and run the same commands there:

```yaml
services:
  tokenburntrack-server:
    image: ghcr.io/vaguemotion/tokenburntrack-server:latest
    container_name: tokenburntrack-server
    restart: unless-stopped
    ports:
      - "12847:12847"
    volumes:
      - data:/data

volumes:
  data:
```

The log shows a **setup code**. Open `http://<server>:12847`, enter the code and choose your
username and password. The code works once.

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
- **Forgot the password:** `docker compose exec tokenburntrack-server /tbt-sync-server reset-login` removes
  the login, logs out every PC and prints a new setup code. Synced data stays.
- **Back up:** run `docker compose stop`, copy the `data` volume, then run
  `docker compose start`.
- **Update:** back up, then run `docker compose up -d --build` with the new code. Stored
  data is migrated on start. An older server cannot open migrated data.
- **Bind mount instead of a volume:** the container runs as user 10001, so run
  `chown 10001:10001` on the directory first.

| Variable | Default | |
|---|---|---|
| `TBT_SYNC_ADDR` | `0.0.0.0:12847` | listen address |
| `TBT_SYNC_DATA` | `/data` | data directory |

## What is stored

Sessions (title, project path, git branch, times), one record per API call (time, provider,
model, token counts, reported cost) and message metadata. Message text is stored only if a
client sends previews. The data is not encrypted on disk, so whoever runs the server can
read it. Only the owner and group of the database files can read and write them (mode 0660);
if the data directory already exists, run `chmod 2770` on it to give the group access too.

## Develop

```sh
cargo test
TBT_SYNC_DATA=./data TBT_SYNC_ADDR=127.0.0.1:12847 cargo run
```

- [Architecture, with diagrams](docs/architecture.md)
- [API](docs/api.md)
- [Client and server communication](docs/client-protocol.md)

## License

GPL-3.0-or-later, like TokenBurnTrack. See [LICENSE](LICENSE).
