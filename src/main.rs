use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use tbt_sync_server::api::{self, App};
use tbt_sync_server::auth;
use tbt_sync_server::db::Db;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "usage: tbt-sync-server [serve | healthcheck | reset-login]

  serve        run the server (default)
  healthcheck  exit 0 if the server in this container answers
  reset-login  remove the login and sign out every device; synced data stays

environment:
  TBT_SYNC_ADDR        listen address [default: 0.0.0.0:12847]
  TBT_SYNC_DATA        data directory [default: /data]
  TBT_SYNC_SETUP_CODE  needed to create the login, at least 8 characters";

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let addr: SocketAddr = env("TBT_SYNC_ADDR", "0.0.0.0:12847")
        .parse()
        .context("TBT_SYNC_ADDR must look like 0.0.0.0:12847")?;
    let data = PathBuf::from(env("TBT_SYNC_DATA", "/data"));
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] | ["serve"] => serve(addr, data),
        ["healthcheck"] => healthcheck(addr.port()),
        ["reset-login"] => {
            let code = setup_code()?;
            let mut db = Db::open(&data)?;
            db.reset_account()?;
            println!("Login removed. Synced data was kept.");
            print_setup_hint(code.as_deref());
            Ok(())
        }
        ["-h" | "--help" | "help"] => {
            println!("{USAGE}");
            Ok(())
        }
        _ => bail!("{USAGE}"),
    }
}

fn env(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn setup_code() -> anyhow::Result<Option<String>> {
    let value = env("TBT_SYNC_SETUP_CODE", "");
    Ok(auth::parse_setup_code(&value)?.map(str::to_owned))
}

fn print_setup_hint(code: Option<&str>) {
    if code.is_some() {
        println!("Open the server in a browser and create your login.");
        println!("The setup code is the value of TBT_SYNC_SETUP_CODE.");
    } else {
        println!("To create a login, start the server with TBT_SYNC_SETUP_CODE set.");
    }
}

#[tokio::main]
async fn serve(addr: SocketAddr, data: PathBuf) -> anyhow::Result<()> {
    let code = setup_code()?;
    let db = Db::open(&data)?;
    // As PID 1 in a container, a signal without a handler is ignored.
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("cannot listen on {addr}"))?;
    println!(
        "tbt-sync-server {} listening on {addr}, data in {}",
        env!("CARGO_PKG_VERSION"),
        data.display()
    );
    if db.account()?.is_none() {
        print_setup_hint(code.as_deref());
    }
    axum::serve(listener, api::router(App::new(db, code.as_deref())))
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = term.recv() => {}
                _ = int.recv() => {}
            }
            println!("shutting down");
        })
        .await?;
    Ok(())
}

/// The image has no shell or curl, so the binary checks itself.
fn healthcheck(port: u16) -> anyhow::Result<()> {
    let timeout = Duration::from_secs(3);
    let mut conn = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), timeout)?;
    conn.set_read_timeout(Some(timeout))?;
    conn.write_all(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut reply = String::new();
    conn.take(4096).read_to_string(&mut reply)?;
    if reply.split_whitespace().nth(1) != Some("200") {
        bail!("unhealthy: {}", reply.lines().next().unwrap_or("no reply"));
    }
    Ok(())
}
