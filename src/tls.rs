use std::fs::{self, File, OpenOptions};
use std::future::{Future, pending};
use std::io::{self, ErrorKind, Write};
use std::net::SocketAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use axum::serve::Listener;
use rcgen::{CertificateParams, DnType, KeyPair};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, timeout_at};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::server::TlsStream;

use crate::api::{self, App};

pub const CERT_FILE: &str = "tls-cert.pem";
pub const KEY_FILE: &str = "tls-key.pem";
const CERT_NAMES: [&str; 2] = ["localhost", "tokenburntrack-server"];
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const TLS_HANDSHAKE: u8 = 0x16;
const QUEUE: usize = 16;

pub struct Tls {
    pub config: Arc<ServerConfig>,
    pub fingerprint: String,
}

pub fn load_or_create(data: &Path) -> anyhow::Result<Tls> {
    let cert_path = data.join(CERT_FILE);
    let key_path = data.join(KEY_FILE);
    let (cert, key) = match (read(&cert_path)?, read(&key_path)?) {
        (Some(cert), Some(key)) => (cert, key),
        (Some(_), None) => bail!(
            "{} has no key: add {}, or remove the certificate to get a new one",
            cert_path.display(),
            key_path.display()
        ),
        (None, Some(key)) => (create_cert(&cert_path, &key_path, &key)?, key),
        (None, None) => {
            let key = KeyPair::generate()?.serialize_pem().into_bytes();
            write(&key_path, &key, 0o600)?;
            (create_cert(&cert_path, &key_path, &key)?, key)
        }
    };

    let chain = CertificateDer::pem_slice_iter(&cert)
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("cannot use {}", cert_path.display()))?;
    let Some(leaf) = chain.first() else {
        bail!("no certificate in {}", cert_path.display());
    };
    let fingerprint = fingerprint(leaf);
    let key = PrivateKeyDer::from_pem_slice(&key)
        .with_context(|| format!("cannot use {}", key_path.display()))?;
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(chain, key)
        .with_context(|| {
            format!(
                "cannot use {} with {}",
                cert_path.display(),
                key_path.display()
            )
        })?;
    Ok(Tls {
        config: Arc::new(config),
        fingerprint,
    })
}

fn read(path: &Path) -> anyhow::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(content) => Ok(Some(content)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn create_cert(cert_path: &Path, key_path: &Path, key: &[u8]) -> anyhow::Result<Vec<u8>> {
    let key = std::str::from_utf8(key)
        .map_err(anyhow::Error::from)
        .and_then(|pem| Ok(KeyPair::from_pem(pem)?))
        .with_context(|| format!("cannot use {}", key_path.display()))?;
    let mut params = CertificateParams::new(CERT_NAMES.map(String::from))?;
    params
        .distinguished_name
        .push(DnType::CommonName, "TokenBurnTrack Sync");
    let mut serial = vec![0; 16];
    getrandom::fill(&mut serial).map_err(|e| anyhow!("no system randomness: {e}"))?;
    params.serial_number = Some(serial.into());
    let cert = params.self_signed(&key)?.pem().into_bytes();
    write(cert_path, &cert, 0o644)?;
    Ok(cert)
}

fn write(path: &Path, content: &[u8], mode: u32) -> anyhow::Result<()> {
    let temp = path.with_added_extension("tmp");
    let write = || {
        match fs::remove_file(&temp) {
            Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temp)?;
        file.write_all(content)?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        path.parent()
            .map_or(Ok(()), |dir| File::open(dir)?.sync_all())
    };
    write().with_context(|| format!("cannot write {}", path.display()))
}

fn fingerprint(cert: &CertificateDer) -> String {
    Sha256::digest(cert)
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

pub async fn serve(
    mut listener: TcpListener,
    tls: Option<Tls>,
    app: App,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    let Some(tls) = tls else {
        return axum::serve(listener, api::router(app))
            .with_graceful_shutdown(shutdown)
            .await;
    };
    let addr = listener.local_addr()?;
    let acceptor = TlsAcceptor::from(tls.config);
    let (plain_tx, connections) = mpsc::channel(QUEUE);
    let plain = Accepted { connections, addr };
    let (encrypted_tx, connections) = mpsc::channel(QUEUE);
    let encrypted = Accepted { connections, addr };
    let (running, stopped) = watch::channel(());

    tokio::spawn(async move {
        let accept = async {
            loop {
                let (stream, peer) = Listener::accept(&mut listener).await;
                tokio::spawn(sort(
                    stream,
                    peer,
                    acceptor.clone(),
                    plain_tx.clone(),
                    encrypted_tx.clone(),
                ));
            }
        };
        tokio::select! {
            () = accept => {}
            () = shutdown => {}
        }
        drop(running);
    });

    let until_stopped = |mut stopped: watch::Receiver<()>| async move {
        let _ = stopped.changed().await;
    };
    tokio::try_join!(
        axum::serve(plain, api::redirect_router(app.clone()))
            .with_graceful_shutdown(until_stopped(stopped.clone()))
            .into_future(),
        axum::serve(encrypted, api::router(app))
            .with_graceful_shutdown(until_stopped(stopped))
            .into_future(),
    )?;
    Ok(())
}

async fn sort(
    stream: TcpStream,
    peer: SocketAddr,
    acceptor: TlsAcceptor,
    plain: mpsc::Sender<(TcpStream, SocketAddr)>,
    encrypted: mpsc::Sender<(TlsStream<TcpStream>, SocketAddr)>,
) {
    let _ = stream.set_nodelay(true);
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    let mut first = [0];
    let Ok(Ok(1)) = timeout_at(deadline, stream.peek(&mut first)).await else {
        return;
    };
    if first[0] != TLS_HANDSHAKE {
        let _ = plain.send((stream, peer)).await;
    } else if let Ok(Ok(stream)) = timeout_at(deadline, acceptor.accept(stream)).await {
        let _ = encrypted.send((stream, peer)).await;
    }
}

struct Accepted<Io> {
    connections: mpsc::Receiver<(Io, SocketAddr)>,
    addr: SocketAddr,
}

impl<Io: AsyncRead + AsyncWrite + Unpin + Send + 'static> Listener for Accepted<Io> {
    type Io = Io;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Io, SocketAddr) {
        match self.connections.recv().await {
            Some(connection) => connection,
            None => pending().await,
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.addr)
    }
}
