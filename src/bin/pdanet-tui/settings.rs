//! User settings, stored as `key=value` lines in `~/.config/pdanet-linux/tui.conf`.

use pdanet_linux::config::Cidr;
use std::{fs, io, net::Ipv4Addr, path::PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteMode {
    /// Everything goes through the phone.
    All,
    /// Only the listed ranges go through the phone.
    Custom,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub route_mode: RouteMode,
    pub custom_routes: Vec<Cidr>,
    pub dns: Option<Ipv4Addr>,
    pub mtu: u32,
    pub auto_reconnect: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            route_mode: RouteMode::All,
            custom_routes: Vec::new(),
            dns: Some(Ipv4Addr::new(1, 1, 1, 1)),
            mtu: 1400,
            auto_reconnect: true,
        }
    }
}

impl Settings {
    /// Tolerant parser: unknown keys and invalid values keep the defaults.
    pub fn parse(text: &str) -> Settings {
        let mut settings = Settings::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let value = value.trim();
            match key.trim() {
                "route_mode" => settings.route_mode = if value == "custom" { RouteMode::Custom } else { RouteMode::All },
                "routes" => settings.custom_routes = value.split(',').filter_map(|r| r.trim().parse().ok()).collect(),
                "dns" => settings.dns = if value == "none" { None } else { value.parse().ok().or(settings.dns) },
                "mtu" => settings.mtu = value.parse().ok().filter(|m| (576..=9000).contains(m)).unwrap_or(settings.mtu),
                "auto_reconnect" => settings.auto_reconnect = value != "false",
                _ => {}
            }
        }
        settings
    }

    pub fn serialize(&self) -> String {
        let routes: Vec<String> = self.custom_routes.iter().map(|r| r.to_string()).collect();
        format!(
            "route_mode={}\nroutes={}\ndns={}\nmtu={}\nauto_reconnect={}\n",
            if self.route_mode == RouteMode::All { "all" } else { "custom" },
            routes.join(","),
            self.dns.map_or("none".to_owned(), |d| d.to_string()),
            self.mtu,
            self.auto_reconnect,
        )
    }

    /// Arguments for the daemon; they are validated by the daemon's own parser (see tests).
    pub fn daemon_args(&self, port: u16) -> Vec<String> {
        let mut args: Vec<String> =
            ["--port", &port.to_string(), "--managed", "--mtu", &self.mtu.to_string()].map(String::from).into();
        match self.route_mode {
            RouteMode::All => args.push("--default-route".into()),
            RouteMode::Custom => {
                for route in &self.custom_routes {
                    args.extend(["--route".to_owned(), route.to_string()]);
                }
            }
        }
        if let Some(dns) = self.dns {
            args.extend(["--dns".to_owned(), dns.to_string()]);
        }
        args
    }
}

fn config_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("pdanet-linux").join("tui.conf"))
}

pub fn load() -> Settings {
    config_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .map(|text| Settings::parse(&text))
        .unwrap_or_default()
}

pub fn save(settings: &Settings) -> io::Result<()> {
    let path = config_path().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no HOME directory"))?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, settings.serialize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdanet_linux::config::Cli;

    fn custom() -> Settings {
        Settings {
            route_mode: RouteMode::Custom,
            custom_routes: vec!["8.8.8.0/24".parse().unwrap(), "203.0.113.5/32".parse().unwrap()],
            dns: None,
            mtu: 1280,
            auto_reconnect: false,
        }
    }

    #[test]
    fn roundtrips_through_text() {
        for settings in [Settings::default(), custom()] {
            assert_eq!(Settings::parse(&settings.serialize()), settings);
        }
    }

    #[test]
    fn bad_values_fall_back_to_defaults() {
        let parsed = Settings::parse("mtu=banana\ndns=nonsense\nroutes=1.2.3.4/99,8.8.8.8/32\nwhatever\nunknown=1\n");
        assert_eq!(parsed.mtu, 1400);
        assert_eq!(parsed.dns, Settings::default().dns);
        assert_eq!(parsed.custom_routes.len(), 1);
    }

    #[test]
    fn daemon_args_are_accepted_by_the_daemon_parser() {
        for settings in [Settings::default(), custom()] {
            let Ok(Cli::Run(cfg)) = Cli::parse(settings.daemon_args(4242)) else { panic!("rejected") };
            assert_eq!((cfg.port, cfg.mtu, cfg.managed, cfg.dns), (4242, settings.mtu, true, settings.dns));
            let routes = cfg.routes().iter().map(|r| r.to_string()).collect::<Vec<_>>();
            let expected: Vec<String> = match settings.route_mode {
                RouteMode::All => vec!["0.0.0.0/1".into(), "128.0.0.0/1".into()],
                RouteMode::Custom => settings.custom_routes.iter().map(|r| r.to_string()).collect(),
            };
            assert_eq!(routes, expected);
        }
    }
}
