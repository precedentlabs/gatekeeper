//! A server with the data of a made-up company and a school, to try `GateKeeper` out: people, teams,
//! models on a built-in model server, some of them the service's for both organizations, policies, a
//! month of usage, and three connected tunnels. It needs no network and removes its data when it
//! ends; only a hard kill leaves a folder of temporary files behind.
//!
//! ```text
//! cargo run -p gatekeeper --example demo
//! ```
//!
//! The browser tests run it with `--e2e`: on free ports, until its standard input is closed or Ctrl+C.

pub mod past;
pub mod seed;
pub mod upstream;

use std::{
    env,
    future::pending,
    io::{self, Write as _},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    thread,
};

use anyhow::Context as _;
use gatekeeper::{
    config::Config,
    server::{self, Running},
};
use gk_client::{
    profile::Profile,
    tunnel::{Tunnel, TunnelState},
};
use gk_proto::login;
use tokio::{net::TcpListener, signal::ctrl_c, sync::oneshot};

use crate::seed::Login;

const LOCALHOST: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // From here on, so that Ctrl+C during the start cleans up too.
    let interrupt = tokio::spawn(ctrl_c());
    let is_e2e = env::args().any(|arg| arg == "--e2e");
    let port = |usual| if is_e2e { 0 } else { usual };
    let dir = tempfile::tempdir().context("creating a temporary folder")?;

    let models = upstream::start(port(9000)).await?;
    // Known before the start, because invites name it.
    let listen = free_address().await?;
    let mut config = Config::new(listen.to_string().parse()?);
    config.listen = listen;
    seed::TIMEZONE.clone_into(&mut config.timezone);
    let config = config.resolved(&dir.path().join("gatekeeper.toml"));
    server::create(&config, &seed::ORGANIZATION)?;
    let running = server::start(config.clone()).await?;
    let logins = seed::fill(running.tenants(), models).await;
    running.shutdown().await?;
    let logins = logins?;
    // Only a start counts what is stored of this month toward its limits.
    let running = server::start(config).await?;
    // The folder can be removed only after the server has closed its database.
    let ended = tokio::select! {
        ended = show(&running, logins, is_e2e) => ended,
        interrupted = interrupt => interrupted?.context("waiting for Ctrl+C"),
    };
    let stopped = running.shutdown().await;
    ended.and(stopped)
}

/// Opens the tunnels. With `--e2e`, returns when standard input is closed.
async fn show(running: &Running, logins: [Login; 3], is_e2e: bool) -> anyhow::Result<()> {
    let port = |usual| if is_e2e { 0 } else { usual };
    let slug = seed::ORGANIZATION.slug;
    let [everyday, admin, service] = logins;
    let everyday = connect(running, slug, everyday, port(8080)).await?;
    let service = connect(running, login::SERVICE, service, port(8082)).await?;
    // The last one: the screenshots wait for it.
    let admin = connect(running, slug, admin, port(8081)).await?;

    let [user_url, admin_url, service_url] = [url(&everyday)?, url(&admin)?, url(&service)?];
    writeln!(
        io::stdout(),
        "Everyday key: {user_url}/gatekeeper/\nAdmin key:    {admin_url}/gatekeeper/\n\
         Service key:  {service_url}/gatekeeper/\nModels:       {user_url}/v1/models"
    )?;
    if !is_e2e {
        writeln!(io::stdout(), "Ctrl+C ends the demo.")?;
        return pending().await;
    }
    let (closed, is_closed) = oneshot::channel();
    // Not on the blocking pool: after Ctrl+C the runtime would wait for the read.
    thread::spawn(move || closed.send(io::read_to_string(io::stdin())));
    is_closed.await?.context("reading standard input").map(drop)
}

async fn free_address() -> anyhow::Result<SocketAddr> {
    Ok(TcpListener::bind((LOCALHOST, 0)).await?.local_addr()?)
}

/// The tunnel of a user on this computer, once it is up.
async fn connect(
    running: &Running,
    realm: &str,
    login: Login,
    port: u16,
) -> anyhow::Result<Tunnel> {
    let address = running.address();
    let profile = Profile {
        id: "demo".to_owned(),
        name: "Demo".to_owned(),
        server_host: address.ip().to_string(),
        server_port: address.port(),
        host_fingerprint: running.tenants().service.state.shared.host_fingerprint,
        username: login::format(realm, login.username),
        key_path: "unused".into(),
        bind_addr: LOCALHOST,
        bind_port: port,
        is_admin: login.is_admin,
        connect_on_start: false,
    };
    let tunnel = Tunnel::start(profile, login.key);
    let mut state = tunnel.state();
    let is_settled =
        |state: &TunnelState| matches!(state, TunnelState::Connected | TunnelState::Failed { .. });
    if let TunnelState::Failed { reason, .. } = &*state.wait_for(is_settled).await? {
        anyhow::bail!("{reason}");
    }
    Ok(tunnel)
}

fn url(tunnel: &Tunnel) -> anyhow::Result<String> {
    let address = tunnel.local_addr().context("the tunnel has no address")?;
    Ok(format!("http://{address}"))
}
