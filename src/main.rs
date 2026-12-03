//! pdanet-linux: tunnel this machine's IPv4 traffic through a phone running PdaNet+ (USB mode).

use pdanet_linux::{
    config::{self, Cli},
    events::{self, Event},
    netcfg, session, tun,
};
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
    if cfg.managed {
        let reason = match &result {
            Ok(()) => "stopped on request".to_owned(),
            Err(err) => err.to_string(),
        };
        events::emit(&Event::Stopped { reason });
    }
    Ok(result?)
}
