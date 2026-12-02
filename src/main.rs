//! pdanet-linux: tunnel this machine's IPv4 traffic through a phone running PdaNet+ (USB mode).

mod config;
mod filter;
mod netcfg;
mod proto;
mod session;
mod tun;

use config::Cli;
use std::{error::Error, sync::Arc};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let code = match run().await {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("error: {err}");
            1
        }
    };
    std::process::exit(code);
}

async fn run() -> Result<(), Box<dyn Error>> {
    let cfg = match Cli::parse(std::env::args().skip(1))? {
        Cli::Help => {
            print!("{}", config::USAGE);
            return Ok(());
        }
        Cli::Run(cfg) => cfg,
    };
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        return Err("must run as root: creating a TUN device and routes needs CAP_NET_ADMIN".into());
    }
    let tun = Arc::new(tun::Tun::open(&cfg.tun_name)?);
    netcfg::apply(&cfg)?;

    let stats = Arc::new(session::Stats::default());
    let result = session::run(&cfg, tun, stats.clone()).await;
    eprintln!("{}", stats.summary());
    Ok(result?)
}
