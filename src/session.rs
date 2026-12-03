//! One tunnel session: connect, announce ourselves, then pump packets both ways.

use crate::{
    config::Config,
    events::{self, Event, StatsSnapshot},
    filter::{self, Verdict},
    proto::{self, PhoneMessage},
    tun::Tun,
};
use std::{
    io,
    time::Duration,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc,
    },
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{tcp::OwnedWriteHalf, TcpStream},
    signal::unix::{signal, SignalKind},
};

#[derive(Default)]
pub struct Stats {
    to_phone: AtomicU64,
    to_phone_bytes: AtomicU64,
    from_phone: AtomicU64,
    from_phone_bytes: AtomicU64,
    verdicts: [AtomicU64; Verdict::ALL.len()],
}

impl Stats {
    fn count_verdict(&self, verdict: Verdict) {
        self.verdicts[verdict as usize].fetch_add(1, Relaxed);
    }

    pub fn snapshot(&self) -> StatsSnapshot {
        let not_sent = Verdict::ALL
            .iter()
            .filter(|v| **v != Verdict::Forward)
            .filter_map(|v| match self.verdicts[*v as usize].load(Relaxed) {
                0 => None,
                n => Some((v.label().to_owned(), n)),
            })
            .collect();
        StatsSnapshot {
            up_packets: self.to_phone.load(Relaxed),
            up_bytes: self.to_phone_bytes.load(Relaxed),
            down_packets: self.from_phone.load(Relaxed),
            down_bytes: self.from_phone_bytes.load(Relaxed),
            not_sent,
        }
    }

    pub fn summary(&self) -> String {
        let s = self.snapshot();
        let mut text = format!(
            "to phone: {} packets / {} bytes; from phone: {} packets / {} bytes",
            s.up_packets, s.up_bytes, s.down_packets, s.down_bytes
        );
        if !s.not_sent.is_empty() {
            let items: Vec<String> = s.not_sent.iter().map(|(label, n)| format!("{label}={n}")).collect();
            text.push_str(&format!("; not sent: {}", items.join(", ")));
        }
        text
    }
}

async fn upstream(tun: Arc<Tun>, mut phone: OwnedWriteHalf, stats: Arc<Stats>) -> io::Result<()> {
    let mut packet = vec![0u8; 65_536];
    let mut frame = Vec::with_capacity(proto::HEADER_LEN + 2048);
    loop {
        let len = tun.read_packet(&mut packet).await?;
        let packet = &packet[..len];
        let verdict = filter::classify(packet);
        stats.count_verdict(verdict);
        if verdict != Verdict::Forward || packet.len() > proto::MAX_PAYLOAD {
            continue;
        }
        frame.clear();
        proto::encode_command(proto::CMD_IP_PACKET, 0, 0, packet, &mut frame);
        phone.write_all(&frame).await?;
        stats.to_phone.fetch_add(1, Relaxed);
        stats.to_phone_bytes.fetch_add(len as u64, Relaxed);
    }
}

fn describe(msg: &PhoneMessage) -> String {
    let h = &msg.header;
    format!(
        "phone message: type={} sub={} flags={} extra={} payload={:?}",
        h.kind,
        h.subtype,
        h.flags,
        h.extra,
        String::from_utf8_lossy(&msg.payload)
    )
}

async fn downstream(
    mut phone: BufReader<tokio::net::tcp::OwnedReadHalf>,
    tun: Arc<Tun>,
    stats: Arc<Stats>,
    verbose: bool,
    managed: bool,
) -> io::Result<()> {
    loop {
        let msg = match proto::read_message(&mut phone).await {
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the phone closed the connection"))
            }
            other => other?,
        };
        if msg.header.kind == proto::MSG_IP_PACKET {
            tun.write_packet(&msg.payload).await?;
            stats.from_phone.fetch_add(1, Relaxed);
            stats.from_phone_bytes.fetch_add(msg.payload.len() as u64, Relaxed);
        } else {
            if managed {
                let h = &msg.header;
                events::emit(&Event::Phone {
                    kind: h.kind,
                    subtype: h.subtype,
                    flags: h.flags,
                    extra: h.extra,
                    text: String::from_utf8_lossy(&msg.payload).into_owned(),
                });
            }
            if verbose {
                eprintln!("{}", describe(&msg));
            }
        }
    }
}

pub async fn run(cfg: &Config, tun: Arc<Tun>, stats: Arc<Stats>) -> io::Result<()> {
    let stream = TcpStream::connect((cfg.host.as_str(), cfg.port)).await.map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "cannot connect to {}:{} ({e}); is `adb forward tcp:{} tcp:8739` active and USB Mode started in the app?",
                cfg.host, cfg.port, cfg.port
            ),
        )
    })?;
    stream.set_nodelay(true)?;
    let (read_half, mut write_half) = stream.into_split();

    let mut hello = Vec::new();
    proto::encode_command(proto::CMD_HELLO, cfg.client_version, proto::HELLO_FLAG_TYPE_1, &[], &mut hello);
    write_half.write_all(&hello).await?;
    eprintln!("connected to the phone; tunnel `{}` is up ({} routes). Ctrl+C to stop.", tun.name(), cfg.routes().len());
    if cfg.managed {
        events::emit(&Event::Connected { tun: tun.name().to_owned(), routes: cfg.routes().len() });
    }

    let up = upstream(tun.clone(), write_half, stats.clone());
    let down = downstream(BufReader::with_capacity(64 * 1024, read_half), tun, stats.clone(), cfg.verbose, cfg.managed);
    let mut sigterm = signal(SignalKind::terminate())?;
    let ticker = cfg.managed.then(|| tokio::spawn(report_stats(stats)));
    let stop_requested = async {
        if cfg.managed {
            wait_for_stop_request().await
        } else {
            std::future::pending::<()>().await
        }
    };
    let result = tokio::select! {
        result = up => result,
        result = down => result,
        _ = tokio::signal::ctrl_c() => { eprintln!("interrupted, shutting down"); Ok(()) }
        _ = sigterm.recv() => { eprintln!("terminated, shutting down"); Ok(()) }
        _ = stop_requested => { eprintln!("stop requested by the supervisor, shutting down"); Ok(()) }
    };
    if let Some(ticker) = ticker {
        ticker.abort();
    }
    result
}

/// Emits a statistics event every second while running under a supervisor.
async fn report_stats(stats: Arc<Stats>) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tick.tick().await;
        events::emit(&Event::Stats(stats.snapshot()));
    }
}

/// A supervisor stops us by closing our stdin (also happens if it crashes) or sending `quit`.
async fn wait_for_stop_request() {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) if line.trim() != "quit" => continue,
            _ => return,
        }
    }
}
