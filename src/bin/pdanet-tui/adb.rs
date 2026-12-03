//! Thin wrapper around the `adb` command line tool, always run as the invoking user so the
//! phone's USB-debugging authorisation (`~/.android/adbkey`) is the one the user accepted.

use std::process::Command;

/// Port the PdaNet+ app listens on in USB mode.
const PHONE_PORT: u16 = 8739;
const FALLBACK_LOCAL_PORT: u16 = 18739;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub serial: String,
    /// `device`, `unauthorized`, `offline`, ...
    pub state: String,
    pub model: Option<String>,
}

impl Device {
    pub fn is_ready(&self) -> bool {
        self.state == "device"
    }

    pub fn label(&self) -> String {
        match &self.model {
            Some(model) => format!("{model} ({})", self.serial),
            None => self.serial.clone(),
        }
    }

    pub fn hint(&self) -> Option<&'static str> {
        if self.is_ready() {
            return None;
        }
        match self.state.as_str() {
            "unauthorized" => Some("accept the \"Allow USB debugging?\" prompt on the phone"),
            "offline" => Some("replug the cable or toggle USB debugging"),
            _ => Some("the phone is not ready"),
        }
    }
}

/// Parses the output of `adb devices -l`.
pub fn parse_devices(output: &str) -> Vec<Device> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('*') && !line.starts_with("List of devices"))
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let serial = parts.next()?.to_owned();
            let state = parts.next()?.to_owned();
            let model = parts.find_map(|p| p.strip_prefix("model:")).map(str::to_owned);
            Some(Device { serial, state, model })
        })
        .collect()
}

fn run(args: &[&str]) -> Result<String, String> {
    let output = Command::new("adb").args(args).output().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "adb not found; install it with: sudo apt install adb".to_owned(),
        _ => format!("cannot run adb: {e}"),
    })?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        Ok(stdout)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = if stderr.trim().is_empty() { stdout.trim().to_owned() } else { stderr.trim().to_owned() };
        Err(format!("adb {} failed: {detail}", args.join(" ")))
    }
}

pub fn list_devices() -> Result<Vec<Device>, String> {
    run(&["devices", "-l"]).map(|out| parse_devices(&out))
}

/// Forwards a local TCP port to the app's port and returns the local port.
pub fn forward(serial: &str) -> Result<u16, String> {
    let remote = format!("tcp:{PHONE_PORT}");
    let last_number = |out: &str| out.lines().rev().find_map(|l| l.trim().parse::<u16>().ok());
    // `tcp:0` lets adb pick a free local port and print it; fall back to a fixed port if unsupported.
    if let Ok(out) = run(&["-s", serial, "forward", "tcp:0", &remote]) {
        if let Some(port) = last_number(&out) {
            return Ok(port);
        }
    }
    let local = format!("tcp:{FALLBACK_LOCAL_PORT}");
    run(&["-s", serial, "forward", &local, &remote])?;
    Ok(FALLBACK_LOCAL_PORT)
}

pub fn remove_forward(serial: &str, port: u16) {
    let _ = run(&["-s", serial, "forward", "--remove", &format!("tcp:{port}")]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_adb_output() {
        // Lines copied from a real session (including the daemon start-up noise).
        let out = "* daemon not running; starting now at tcp:5037\n* daemon started successfully\n\
                   List of devices attached\n\
                   CNXNU21316208984       device usb:1-5 product:PPAH-L22 model:PPA_LX2 device:HWPPA-H transport_id:1\n\n";
        let devices = parse_devices(out);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].serial, "CNXNU21316208984");
        assert_eq!(devices[0].model.as_deref(), Some("PPA_LX2"));
        assert!(devices[0].is_ready());
        assert_eq!(devices[0].label(), "PPA_LX2 (CNXNU21316208984)");
    }

    #[test]
    fn unauthorized_device_has_a_hint() {
        let devices = parse_devices("List of devices attached\nCNXNU21316208984       unauthorized usb:1-5 transport_id:1\n");
        assert!(!devices[0].is_ready());
        assert!(devices[0].hint().unwrap().contains("USB debugging"));
        assert_eq!(devices[0].model, None);
    }

    #[test]
    fn empty_list() {
        assert!(parse_devices("List of devices attached\n\n").is_empty());
    }
}
