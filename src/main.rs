mod user;

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use tbt_sync_server::api::App;
use tbt_sync_server::auth;
use tbt_sync_server::db::Db;
use tbt_sync_server::tls;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};

const USAGE: &str = "usage: tbt-sync-server [serve | healthcheck | reset-login]

  serve        run the server (default)
  healthcheck  exit 0 if the server in this container answers
  reset-login  remove the login and sign out every device; synced data stays

environment:
  TBT_SYNC_ADDR  listen address [default: 0.0.0.0:12847]
  TBT_SYNC_DATA  data directory [default: /data]
  TBT_SYNC_TLS   on, or off to serve plain HTTP for a reverse proxy that does HTTPS [default: on]
  SETUP_CODE     needed to create the login, at least 8 characters [default: setup-TBT]";

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let addr: SocketAddr = env("TBT_SYNC_ADDR", "0.0.0.0:12847")
        .parse()
        .context("TBT_SYNC_ADDR must look like 0.0.0.0:12847")?;
    let data = PathBuf::from(env("TBT_SYNC_DATA", "/data"));
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] | ["serve"] => {
            let tls = tls_enabled()?;
            user::drop_root(&data)?;
            serve(addr, data, tls)
        }
        ["healthcheck"] => healthcheck(addr),
        ["reset-login"] => {
            let code = setup_code()?;
            user::drop_root(&data)?;
            let mut db = Db::open(&data)?;
            db.reset_account()?;
            println!("Login removed. Synced data was kept.");
            print_setup_hint(&code);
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

fn tls_enabled() -> anyhow::Result<bool> {
    match env("TBT_SYNC_TLS", "on").as_str() {
        "on" => Ok(true),
        "off" => Ok(false),
        other => bail!("TBT_SYNC_TLS must be on or off, not {other:?}"),
    }
}

fn setup_code() -> anyhow::Result<String> {
    Ok(auth::parse_setup_code(&env("SETUP_CODE", ""))?.to_owned())
}

fn print_setup_hint(code: &str) {
    println!("Open the server in a browser and create your login.");
    if code == auth::DEFAULT_SETUP_CODE {
        println!("The setup code is the default, {code}. Set SETUP_CODE to use your own.");
    } else {
        println!("The setup code is the value of SETUP_CODE.");
    }
}

#[tokio::main]
async fn serve(addr: SocketAddr, data: PathBuf, tls: bool) -> anyhow::Result<()> {
    let code = setup_code()?;
    let db = Db::open(&data)?;
    let tls = tls.then(|| tls::load_or_create(&data)).transpose()?;
    // As PID 1 in a container, a signal without a handler is ignored.
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("cannot listen on {addr}"))?;
    println!(
        "tbt-sync-server {} listening on {}://{addr}, data in {}",
        env!("CARGO_PKG_VERSION"),
        if tls.is_some() { "https" } else { "http" },
        data.display()
    );
    match &tls {
        Some(tls) => println!("Certificate fingerprint (SHA-256): {}", tls.fingerprint),
        None => println!("TBT_SYNC_TLS is off, traffic is not encrypted."),
    }
    if db.account()?.is_none() {
        print_setup_hint(&code);
    }
    tls::serve(listener, tls, App::new(db, &code), async move {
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
fn healthcheck(addr: SocketAddr) -> anyhow::Result<()> {
    let timeout = Duration::from_secs(3);
    let mut result = Err(anyhow!("no address to check"));
    for target in healthcheck_targets(addr) {
        result = TcpStream::connect_timeout(&target, timeout)
            .with_context(|| format!("cannot connect to {target}"));
        if result.is_ok() {
            break;
        }
    }
    let mut conn = result?;
    conn.set_read_timeout(Some(timeout))?;
    conn.write_all(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut reply = String::new();
    conn.take(4096).read_to_string(&mut reply)?;
    if reply.split_whitespace().nth(1) != Some("200") {
        bail!("unhealthy: {}", reply.lines().next().unwrap_or("no reply"));
    }
    Ok(())
}

fn healthcheck_targets(addr: SocketAddr) -> Vec<SocketAddr> {
    let v4 = SocketAddr::from((Ipv4Addr::LOCALHOST, addr.port()));
    let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, addr.port()));
    match addr.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => vec![v4],
        IpAddr::V6(ip) if ip.is_unspecified() => vec![v6, v4],
        _ => vec![addr],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(addr: &str) -> Vec<String> {
        healthcheck_targets(addr.parse().unwrap())
            .iter()
            .map(SocketAddr::to_string)
            .collect()
    }

    #[test]
    fn healthcheck_uses_loopback_for_unspecified_addresses() {
        assert_eq!(targets("0.0.0.0:12847"), ["127.0.0.1:12847"]);
        assert_eq!(targets("[::]:12847"), ["[::1]:12847", "127.0.0.1:12847"]);
    }

    #[test]
    fn healthcheck_uses_a_specific_address_as_it_is() {
        assert_eq!(targets("192.0.2.7:8080"), ["192.0.2.7:8080"]);
        assert_eq!(targets("[2001:db8::7]:8080"), ["[2001:db8::7]:8080"]);
    }
}
