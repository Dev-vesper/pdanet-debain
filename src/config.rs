//! Command-line configuration (hand-rolled parser: the tool has few options and no extra deps).

use std::{fmt, net::Ipv4Addr, str::FromStr};

pub const USAGE: &str = "\
pdanet-linux - Linux client for the PdaNet+ Android app (USB mode)

Prerequisites: USB debugging on, PdaNet+ started on the phone with \"Activate USB Mode\",
and `adb forward tcp:PORT tcp:8739` running as your normal user.

USAGE:
    sudo pdanet-linux --port PORT [OPTIONS]

OPTIONS:
    --port PORT           local end of the adb forward (required)
    --host HOST           address of the adb forward            [default: 127.0.0.1]
    --tun NAME            name of the TUN interface to create   [default: pdanet0]
    --mtu N               MTU of the TUN interface              [default: 1400]
    --route CIDR          send this IPv4 range through the phone (repeatable)
    --default-route       send ALL IPv4 traffic through the phone (adds 0.0.0.0/1 and 128.0.0.0/1)
    --dns IPV4            set this resolver on the TUN link with resolvectl (needs systemd-resolved)
    --client-version N    version number announced to the phone [default: 523]
    --managed             run under a supervisor: print events on stdout, stop when stdin closes
    -v, --verbose         print messages received from the phone
    -h, --help            show this help
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cidr {
    addr: Ipv4Addr,
    prefix: u8,
}

impl Cidr {
    pub const fn new(addr: Ipv4Addr, prefix: u8) -> Self {
        Cidr { addr, prefix }
    }
}

impl FromStr for Cidr {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, String> {
        let (addr, prefix) = text
            .split_once('/')
            .ok_or_else(|| format!("route `{text}`: expected ADDRESS/PREFIX"))?;
        let addr: Ipv4Addr = addr.parse().map_err(|_| format!("route `{text}`: bad IPv4 address"))?;
        let prefix: u8 = prefix
            .parse()
            .ok()
            .filter(|p| *p <= 32)
            .ok_or_else(|| format!("route `{text}`: prefix must be 0..=32"))?;
        Ok(Cidr { addr, prefix })
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub tun_name: String,
    pub mtu: u32,
    pub explicit_routes: Vec<Cidr>,
    pub default_route: bool,
    pub dns: Option<Ipv4Addr>,
    pub client_version: i32,
    pub verbose: bool,
    pub managed: bool,
}

impl Config {
    /// All ranges to route through the TUN device. A "default route" is installed as two
    /// /1 halves so the existing default route (and LAN routes) stay untouched.
    pub fn routes(&self) -> Vec<Cidr> {
        let mut routes = self.explicit_routes.clone();
        if self.default_route {
            routes.push(Cidr::new(Ipv4Addr::new(0, 0, 0, 0), 1));
            routes.push(Cidr::new(Ipv4Addr::new(128, 0, 0, 0), 1));
        }
        routes
    }
}

pub enum Cli {
    Run(Config),
    Help,
}

impl Cli {
    pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Cli, String> {
        let mut args = args.into_iter();
        let mut port = None;
        let mut cfg = Config {
            host: "127.0.0.1".into(),
            port: 0,
            tun_name: "pdanet0".into(),
            mtu: 1400,
            explicit_routes: Vec::new(),
            default_route: false,
            dns: None,
            client_version: 523,
            verbose: false,
            managed: false,
        };
        while let Some(flag) = args.next() {
            let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} needs a value"));
            match flag.as_str() {
                "-h" | "--help" => return Ok(Cli::Help),
                "-v" | "--verbose" => cfg.verbose = true,
                "--default-route" => cfg.default_route = true,
                "--managed" => cfg.managed = true,
                "--port" => port = Some(parse_num::<u16>("--port", &value("--port")?)?),
                "--host" => cfg.host = value("--host")?,
                "--tun" => cfg.tun_name = valid_ifname(value("--tun")?)?,
                "--mtu" => cfg.mtu = parse_range("--mtu", &value("--mtu")?, 576, 9000)?,
                "--route" => cfg.explicit_routes.push(value("--route")?.parse()?),
                "--dns" => cfg.dns = Some(parse_num::<Ipv4Addr>("--dns", &value("--dns")?)?),
                "--client-version" => cfg.client_version = parse_num("--client-version", &value("--client-version")?)?,
                other => return Err(format!("unknown option `{other}` (try --help)")),
            }
        }
        cfg.port = port.ok_or("--port is required (try --help)")?;
        Ok(Cli::Run(cfg))
    }
}

fn parse_num<T: FromStr>(name: &str, text: &str) -> Result<T, String> {
    text.parse().map_err(|_| format!("{name}: invalid value `{text}`"))
}

fn parse_range(name: &str, text: &str, min: u32, max: u32) -> Result<u32, String> {
    let value: u32 = parse_num(name, text)?;
    if (min..=max).contains(&value) {
        Ok(value)
    } else {
        Err(format!("{name}: must be between {min} and {max}"))
    }
}

/// Linux interface names: 1..=15 bytes, no slashes or whitespace.
fn valid_ifname(name: String) -> Result<String, String> {
    let ok = !name.is_empty()
        && name.len() <= 15
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.');
    if ok { Ok(name) } else { Err(format!("--tun: invalid interface name `{name}`")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, String> {
        Cli::parse(args.iter().map(|a| a.to_string()))
    }

    fn config(args: &[&str]) -> Config {
        match parse(args) {
            Ok(Cli::Run(cfg)) => cfg,
            _ => panic!("expected a config"),
        }
    }

    #[test]
    fn defaults_and_required_port() {
        assert!(parse(&[]).is_err());
        let cfg = config(&["--port", "18739"]);
        assert_eq!((cfg.port, cfg.mtu, cfg.tun_name.as_str()), (18739, 1400, "pdanet0"));
        assert!(cfg.routes().is_empty());
    }

    #[test]
    fn default_route_is_two_halves() {
        let routes = config(&["--port", "1", "--default-route"]).routes();
        let text: Vec<String> = routes.iter().map(|r| r.to_string()).collect();
        assert_eq!(text, ["0.0.0.0/1", "128.0.0.0/1"]);
    }

    #[test]
    fn explicit_routes_are_validated() {
        let cfg = config(&["--port", "1", "--route", "203.0.113.5/32", "--route", "8.8.0.0/16"]);
        assert_eq!(cfg.routes().len(), 2);
        assert!(parse(&["--port", "1", "--route", "8.8.8.8"]).is_err());
        assert!(parse(&["--port", "1", "--route", "8.8.8.8/33"]).is_err());
        assert!(parse(&["--port", "1", "--route", "nope/8"]).is_err());
    }

    #[test]
    fn rejects_bad_values() {
        assert!(parse(&["--port", "70000"]).is_err());
        assert!(parse(&["--port", "1", "--mtu", "100"]).is_err());
        assert!(parse(&["--port", "1", "--tun", "bad/name"]).is_err());
        assert!(parse(&["--port", "1", "--tun", "waytoolonginterfacename"]).is_err());
        assert!(parse(&["--port", "1", "--bogus"]).is_err());
        assert!(parse(&["--port"]).is_err());
    }

    #[test]
    fn managed_flag() {
        assert!(!config(&["--port", "1"]).managed);
        assert!(config(&["--port", "1", "--managed"]).managed);
    }

    #[test]
    fn help_wins() {
        assert!(matches!(parse(&["--help"]), Ok(Cli::Help)));
    }
}
