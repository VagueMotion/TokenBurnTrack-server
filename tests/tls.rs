use std::fs;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tbt_sync_server::api::App;
use tbt_sync_server::db::Db;
use tbt_sync_server::tls::{self, CERT_FILE, KEY_FILE, load_or_create};
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

const PASSWORD: &str = "correct horse";
const SETUP_CODE: &str = "0123456789abcdef";
const TITLE: &str = "a very private title";

struct Server {
    addr: SocketAddr,
    dir: TempDir,
    stop: oneshot::Sender<()>,
    task: JoinHandle<std::io::Result<()>>,
}

impl Server {
    async fn start(with_tls: bool) -> Server {
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(Db::open(dir.path()).unwrap(), SETUP_CODE);
        let tls = with_tls.then(|| load_or_create(dir.path()).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(tls::serve(listener, tls, app, async {
            let _ = stopped.await;
        }));
        Server {
            addr,
            dir,
            stop,
            task,
        }
    }

    async fn https(&self, addr: SocketAddr) -> TlsStream<TcpStream> {
        let mut roots = RootCertStore::empty();
        let cert = CertificateDer::from_pem_file(self.dir.path().join(CERT_FILE)).unwrap();
        roots.add(cert).unwrap();
        let provider = Arc::new(aws_lc_rs::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        TlsConnector::from(Arc::new(config))
            .connect(
                ServerName::try_from("localhost").unwrap(),
                TcpStream::connect(addr).await.unwrap(),
            )
            .await
            .unwrap()
    }

    async fn plain(&self, request: &str) -> String {
        exchange(TcpStream::connect(self.addr).await.unwrap(), request).await
    }
}

async fn exchange(mut stream: impl AsyncRead + AsyncWrite + Unpin, request: &str) -> String {
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap();
    reply
}

fn status(reply: &str) -> &str {
    reply.split(' ').nth(1).unwrap()
}

fn body(reply: &str) -> Value {
    serde_json::from_str(reply.split_once("\r\n\r\n").unwrap().1).unwrap_or(Value::Null)
}

fn post(path: &str, token: &str, body: Value) -> String {
    let body = body.to_string();
    format!(
        "POST /api/v1/{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         Authorization: Bearer {token}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn get(path: &str, headers: &str) -> String {
    format!("GET {path} HTTP/1.1\r\nConnection: close\r\n{headers}\r\n")
}

async fn recording_proxy(target: SocketAddr) -> (SocketAddr, Arc<Mutex<Vec<u8>>>) {
    async fn copy(
        mut from: impl AsyncRead + Unpin,
        mut to: impl AsyncWrite + Unpin,
        seen: Arc<Mutex<Vec<u8>>>,
    ) {
        let mut buffer = [0; 4096];
        while let Ok(n @ 1..) = from.read(&mut buffer).await {
            seen.lock().unwrap().extend_from_slice(&buffer[..n]);
            if to.write_all(&buffer[..n]).await.is_err() {
                return;
            }
        }
        let _ = to.shutdown().await;
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    tokio::spawn(async move {
        loop {
            let (client, _) = listener.accept().await.unwrap();
            let server = TcpStream::connect(target).await.unwrap();
            let (from_client, to_client) = client.into_split();
            let (from_server, to_server) = server.into_split();
            tokio::spawn(copy(from_client, to_server, record.clone()));
            tokio::spawn(copy(from_server, to_client, record.clone()));
        }
    });
    (addr, seen)
}

async fn secrets_in_traffic(with_tls: bool) -> [bool; 4] {
    let server = Server::start(with_tls).await;
    let (proxy, seen) = recording_proxy(server.addr).await;
    let send = async |request: String| {
        if with_tls {
            exchange(server.https(proxy).await, &request).await
        } else {
            exchange(TcpStream::connect(proxy).await.unwrap(), &request).await
        }
    };

    let login = json!({"setup_code": SETUP_CODE, "username": "me", "password": PASSWORD});
    assert_eq!(status(&send(post("setup", "", login)).await), "201");
    let login = json!({"username": "me", "password": PASSWORD, "device": "pc"});
    let reply = send(post("login", "", login)).await;
    let token = body(&reply)["token"].as_str().unwrap().to_owned();
    let push = json!({"sessions": [{
        "harness": "claude_code", "ext_id": "s1", "project_path": null, "title": TITLE,
        "git_branch": null, "harness_version": null, "started_at": "2026-11-23T10:15:00Z",
        "ended_at": null, "parent_ext_id": null, "resumed_from_ext_id": null
    }]});
    let reply = send(post("push", &token, push)).await;
    assert_eq!(status(&reply), "200", "{reply}");
    let auth = format!("Host: localhost\r\nAuthorization: Bearer {token}\r\n");
    let reply = send(get("/api/v1/changes", &auth)).await;
    assert!(reply.contains(TITLE), "{reply}");

    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty());
    [SETUP_CODE, PASSWORD, &token, TITLE].map(|secret| {
        seen.windows(secret.len())
            .any(|part| part == secret.as_bytes())
    })
}

#[tokio::test]
async fn captured_traffic_holds_no_secrets() {
    assert_eq!(secrets_in_traffic(true).await, [false; 4]);
}

#[tokio::test]
async fn without_tls_the_api_is_served_over_plain_http() {
    assert_eq!(secrets_in_traffic(false).await, [true; 4]);
}

#[tokio::test]
async fn plain_http_is_redirected() {
    let s = Server::start(true).await;
    let host = "Host: sync.example:12847\r\n";
    let reply = s.plain(&get("/api/v1/changes?since=3&limit=2", host)).await;
    assert_eq!(status(&reply), "307");
    let location = "location: https://sync.example:12847/api/v1/changes?since=3&limit=2\r\n";
    assert!(reply.contains(location), "{reply}");

    let reply = s.plain(&get("/", "Host: [::1]:12847\r\n")).await;
    assert!(
        reply.contains("location: https://[::1]:12847/\r\n"),
        "{reply}"
    );

    for host in [
        "",
        "Host: \r\n",
        "Host: a b\r\n",
        "Host: me@evil.example\r\n",
    ] {
        let reply = s.plain(&get("/", host)).await;
        assert_eq!(status(&reply), "400", "{host:?}");
    }

    let reply = s.plain("GET /healthz HTTP/1.0\r\n\r\n").await;
    assert_eq!(status(&reply), "200");
    assert!(reply.ends_with("ok"), "{reply}");
}

#[tokio::test]
async fn proxied_plain_http_gets_an_error_that_names_the_setting() {
    let s = Server::start(true).await;
    for header in [
        "X-Forwarded-For: 192.0.2.1",
        "X-Forwarded-Proto: https",
        "Forwarded: proto=https",
    ] {
        let headers = format!("Host: sync.example\r\n{header}\r\n");
        let reply = s.plain(&get("/api/v1/info", &headers)).await;
        assert_eq!(status(&reply), "500", "{header}");
        let message = body(&reply)["error"]["message"].to_string();
        assert!(message.contains("TBT_SYNC_TLS=off"), "{message}");
    }
}

#[tokio::test]
async fn silent_connections_block_nobody() {
    let s = Server::start(true).await;
    let mut silent = Vec::new();
    for _ in 0..50 {
        silent.push(TcpStream::connect(s.addr).await.unwrap());
        let mut half_open = TcpStream::connect(s.addr).await.unwrap();
        half_open.write_all(&[0x16]).await.unwrap();
        silent.push(half_open);
    }
    let requests = async {
        let info = get("/api/v1/info", "Host: localhost\r\n");
        let reply = exchange(s.https(s.addr).await, &info).await;
        assert_eq!(status(&reply), "200");
        assert_eq!(status(&s.plain(&info).await), "307");
    };
    timeout(Duration::from_secs(5), requests).await.unwrap();
}

#[tokio::test]
async fn shutdown_closes_idle_connections() {
    let s = Server::start(true).await;
    let mut idle = s.https(s.addr).await;
    idle.write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    idle.read_u8().await.unwrap();
    let _silent = TcpStream::connect(s.addr).await.unwrap();
    s.stop.send(()).unwrap();
    timeout(Duration::from_secs(5), s.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn load_error(data: &Path) -> String {
    format!("{:#}", load_or_create(data).err().unwrap())
}

#[test]
fn the_certificate_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let first = load_or_create(dir.path()).unwrap().fingerprint;
    assert_eq!(first.len(), 95);
    assert_eq!(load_or_create(dir.path()).unwrap().fingerprint, first);
    assert_eq!(mode(&dir.path().join(KEY_FILE)), 0o600);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn a_lone_certificate_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    load_or_create(dir.path()).unwrap();
    fs::remove_file(dir.path().join(KEY_FILE)).unwrap();
    let error = load_error(dir.path());
    assert!(
        error.contains(CERT_FILE) && error.contains(KEY_FILE),
        "{error}"
    );
    assert!(!dir.path().join(KEY_FILE).exists());
}

#[test]
fn a_lone_key_gets_a_certificate() {
    let dir = tempfile::tempdir().unwrap();
    let first = load_or_create(dir.path()).unwrap().fingerprint;
    let key = fs::read(dir.path().join(KEY_FILE)).unwrap();
    fs::remove_file(dir.path().join(CERT_FILE)).unwrap();
    fs::write(dir.path().join("tls-cert.pem.tmp"), "half a certif").unwrap();
    assert_ne!(load_or_create(dir.path()).unwrap().fingerprint, first);
    assert_eq!(fs::read(dir.path().join(KEY_FILE)).unwrap(), key);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn a_leftover_temporary_key_keeps_the_key_private() {
    let dir = tempfile::tempdir().unwrap();
    let leftover = dir.path().join("tls-key.pem.tmp");
    fs::write(&leftover, "half a key").unwrap();
    fs::set_permissions(&leftover, fs::Permissions::from_mode(0o644)).unwrap();
    load_or_create(dir.path()).unwrap();
    assert_eq!(mode(&dir.path().join(KEY_FILE)), 0o600);
    assert!(!leftover.exists());
}

#[test]
fn unusable_files_are_named() {
    let dir = tempfile::tempdir().unwrap();
    load_or_create(dir.path()).unwrap();
    fs::write(dir.path().join(CERT_FILE), "no certificate").unwrap();
    assert!(load_error(dir.path()).contains(CERT_FILE));

    fs::remove_file(dir.path().join(CERT_FILE)).unwrap();
    fs::create_dir(dir.path().join(CERT_FILE)).unwrap();
    assert!(load_error(dir.path()).contains(CERT_FILE));

    let other = tempfile::tempdir().unwrap();
    load_or_create(other.path()).unwrap();
    fs::remove_dir(dir.path().join(CERT_FILE)).unwrap();
    fs::copy(other.path().join(CERT_FILE), dir.path().join(CERT_FILE)).unwrap();
    let error = load_error(dir.path());
    assert!(
        error.contains(CERT_FILE) && error.contains(KEY_FILE),
        "{error}"
    );
}
