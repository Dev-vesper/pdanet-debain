//! Configures the TUN interface and routes by calling `ip` (and optionally `resolvectl`).
//! Nothing here needs cleanup: everything is attached to the interface, which vanishes with
//! the process.

use crate::{config::Config, proto::PC_ADDR};
use std::process::Command;

fn run(program: &str, args: &[&str]) -> Result<(), String> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("cannot run `{program}`: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!("`{program} {}` failed: {}", args.join(" "), stderr.trim()))
    }
}

pub fn apply(cfg: &Config) -> Result<(), String> {
    let tun = cfg.tun_name.as_str();
    let src = PC_ADDR.to_string();
    run("ip", &["addr", "add", &format!("{src}/32"), "dev", tun])?;
    run("ip", &["link", "set", tun, "up", "mtu", &cfg.mtu.to_string()])?;
    for route in cfg.routes() {
        run("ip", &["route", "add", &route.to_string(), "dev", tun, "src", &src])?;
    }
    if let Some(dns) = cfg.dns {
        // Best effort: a missing resolvectl must not stop the tunnel from working.
        let dns = dns.to_string();
        let result = run("resolvectl", &["dns", tun, &dns]).and_then(|_| run("resolvectl", &["domain", tun, "~."]));
        if let Err(err) = result {
            eprintln!("warning: could not set DNS ({err}); configure a resolver reachable through {tun} yourself");
        }
    }
    Ok(())
}
