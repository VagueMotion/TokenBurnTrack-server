# TokenBurnTrack Server

Self-hosted sync server for [TokenBurnTrack](https://github.com/VagueMotion/TokenBurnTrack).
It holds the usage data of your PCs and passes it between them. Written in Rust, it runs as a
single static binary in an empty Docker image and stores the usage data in one SQLite file.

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

1. Open `https://<server>:12847`. The browser warns about the certificate, because the server
   made it itself.
2. Run `docker logs tokenburntrack-server` and compare the SHA-256 fingerprint in it with the
   one the browser shows for the certificate. Continue only if they are the same.
3. Create your login with the setup code `setup-TBT`.
4. In the TokenBurnTrack app, connect to the same address in *Settings → Synchronization*. The
   app shows the fingerprint too. If it is the same, choose *Trust and connect*.

## Configure

| Variable | Default | Description |
|---|---|---|
| `SETUP_CODE` | `setup-TBT` | needed to create the login, at least 8 characters |
| `TBT_SYNC_ADDR` | `0.0.0.0:12847` | listen address |
| `TBT_SYNC_DATA` | `/data` | data directory |
| `TBT_SYNC_TLS` | `on` | `off` serves plain HTTP, only for use behind a reverse proxy |

**Your own certificate.** The server uses `tls-cert.pem` and `tls-key.pem` in the data
directory if both are there. Mount your own in PEM format, the certificate with its full chain,
and restart the server when you replace them:

```yaml
    volumes:
      - data:/data
      - ./tls-cert.pem:/data/tls-cert.pem:ro
      - ./tls-key.pem:/data/tls-key.pem:ro
```

The owner of the data directory must be able to read both files. With the volume above that
is user ID 10001. With a certificate from a public CA, the browser and the app connect without
asking.

**Reverse proxy.** If a proxy does HTTPS and forwards plain HTTP to the server, set
`TBT_SYNC_TLS: "off"` under `environment`, with the quotes. Traffic to the server itself is
then not encrypted, so make sure only the proxy can reach its port.

## Upgrade from 0.3.0 or older

These versions used plain HTTP. If a reverse proxy already does HTTPS for you, set
`TBT_SYNC_TLS: "off"` before you update the server; the other steps do not apply. Otherwise:

1. Update the app on every PC.
2. Update the server.
3. Reload open browser tabs of the server and check the fingerprint as described in
   [Run](#run).
4. Change your password on the web page. The old one was sent unencrypted. This also ends the
   tokens of all PCs.
5. On every PC, disconnect in the app and connect again with `https://` and the same device
   name.

## What is stored

- Sessions: title, project path, git branch, times
- Usage of each API call: time, provider, model, token counts, reported cost
- Message metadata, and message text only if a client sends previews

The data directory also holds the certificate and its key. Back up the whole directory: without
`tls-cert.pem` and `tls-key.pem` a restored server makes a new certificate, and every PC must
disconnect and connect again.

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
