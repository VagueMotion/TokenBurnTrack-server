# TokenBurnTrack Server

Self-hosted sync server for [TokenBurnTrack](https://github.com/VagueMotion/TokenBurnTrack).
It holds the usage data of your PCs and passes it between them. Written in Rust, it runs as a
single static binary in an empty Docker image and stores everything in one SQLite file.

## Run

Save this as `compose.yaml` and run `docker compose up -d`:

```yaml
services:
  tokenburntrack-server:
    image: ghcr.io/vaguemotion/tokenburntrack-server:latest
    container_name: tokenburntrack-server
    restart: unless-stopped
    ports:
      - "12847:12847"
    environment:
      SETUP_CODE: ${SETUP_CODE:-setup-TBT}
    volumes:
      - data:/data

volumes:
  data:
```

Then open `http://<server>:12847` and create your login with the setup code `setup-TBT`.
In the TokenBurnTrack app, connect to the server in *Settings → Synchronization*.

> [!WARNING]
> The server speaks plain HTTP. Outside a network you trust, put it behind a reverse proxy
> with HTTPS or a VPN.

## Configure

| Variable | Default | Description |
|---|---|---|
| `SETUP_CODE` | `setup-TBT` | needed to create the login, at least 8 characters |
| `TBT_SYNC_ADDR` | `0.0.0.0:12847` | listen address |
| `TBT_SYNC_DATA` | `/data` | data directory |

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

AGPL-3.0-or-later. See [LICENSE](LICENSE). If you let others use a modified version over a network,
point the "Source code" link in `web/index.html` to your source.
