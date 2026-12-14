//! aa-hud: shows Android Auto turn-by-turn guidance on the head-up display.
//!
//! Receives the navigation messages the bridge in the stock Android Auto service forwards, and
//! sends the maneuver, distance and street to the vehicle bus service as one-way D-Bus calls.
//! Clears the HUD at start, when the phone ends guidance, and when the phone goes quiet.

use std::io::{Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{SocketAddr, UnixDatagram, UnixStream};
use std::time::{Duration, Instant};

use aa_hud::{decode, display_msg, no_lanes_msg, street_msg, Guidance, Msg, State};

const BRIDGE: &[u8] = b"cmu-re-aa-hud";
const BUS: &str = "/tmp/dbus_service_socket";
/// The shown maneuver and street are repeated this often while guidance is on.
const REPEAT: Duration = Duration::from_millis(500);
/// No message from the phone for this long: the session ended without saying so, clear the HUD.
// ponytail: a timeout, not a session-end event; the phone may also go quiet while the car
// stands still, which blanks the HUD until its next update.
const QUIET: Duration = Duration::from_secs(60);
/// A missing bus is retried this often.
const RETRY: Duration = Duration::from_secs(10);

/// The bus connection and what was last sent over it.
#[derive(Default)]
struct Link {
    bus: Option<UnixStream>,
    last_try: Option<Instant>,
    serial: u32,
    sync: u8,
    sent: Option<Guidance>,
    sent_at: Option<Instant>,
}

impl Link {
    /// Sends `want` when it differs from what was sent last. The first send after connecting
    /// always goes out, so a frame left on the HUD by an earlier run is cleared.
    fn update(&mut self, want: &Guidance) {
        if self.sent.as_ref() == Some(want) || !self.connect() {
            return;
        }
        let old = self.sent.clone().unwrap_or_default();
        if want.icon != old.icon || want.street != old.street {
            self.sync ^= 1;
        }
        self.send(want, self.sent.is_none() || want.street != old.street);
    }

    /// Repeats a shown maneuver and its street every `REPEAT`.
    fn refresh(&mut self) {
        if let (Some(g), Some(at)) = (&self.sent, self.sent_at) {
            if g.icon != 0 && at.elapsed() >= REPEAT {
                let g = g.clone();
                self.send(&g, true);
            }
        }
    }

    fn send(&mut self, g: &Guidance, street: bool) {
        let m = display_msg(self.next(), g, self.sync);
        let mut ok = self.write(&m);
        if ok && self.sent.is_none() {
            let m = no_lanes_msg(self.next());
            ok = self.write(&m);
        }
        if ok && g.icon != 0 && street {
            let m = street_msg(self.next(), &g.street, self.sync);
            ok = self.write(&m);
        }
        if ok {
            self.sent = Some(g.clone());
            self.sent_at = Some(Instant::now());
        }
    }

    fn next(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1).max(1);
        self.serial
    }

    fn connect(&mut self) -> bool {
        if self.bus.is_some() {
            return true;
        }
        if self.last_try.is_some_and(|t| t.elapsed() < RETRY) {
            return false;
        }
        self.last_try = Some(Instant::now());
        match open_bus() {
            Ok(s) => {
                self.bus = Some(s);
                self.serial = 0;
                let hello = Msg::call(
                    self.next(),
                    "org.freedesktop.DBus",
                    "/org/freedesktop/DBus",
                    "org.freedesktop.DBus",
                    "Hello",
                    "",
                    0,
                )
                .bytes();
                self.write(&hello)
            }
            Err(e) => {
                eprintln!("aa-hud: bus {BUS}: {e}");
                false
            }
        }
    }

    /// Writes one message, draining replies first. A failed write drops the connection.
    fn write(&mut self, m: &[u8]) -> bool {
        let Some(s) = self.bus.as_mut() else {
            return false;
        };
        let mut sink = [0u8; 512];
        while matches!(s.read(&mut sink), Ok(n) if n > 0) {}
        if s.write_all(m).is_ok() {
            return true;
        }
        eprintln!("aa-hud: bus write failed, reconnecting");
        self.bus = None;
        self.sent = None;
        false
    }
}

/// Connects and authenticates (EXTERNAL, own uid) to the service bus; non-blocking afterwards.
fn open_bus() -> std::io::Result<UnixStream> {
    let mut s = UnixStream::connect(BUS)?;
    s.set_read_timeout(Some(Duration::from_secs(1)))?;
    s.set_write_timeout(Some(Duration::from_secs(1)))?;
    let uid = std::fs::metadata("/proc/self")?.uid().to_string();
    let hex: String = uid.bytes().map(|b| format!("{b:02x}")).collect();
    s.write_all(b"\0")?;
    s.write_all(format!("AUTH EXTERNAL {hex}\r\n").as_bytes())?;
    let mut line = [0u8; 128];
    let n = s.read(&mut line)?;
    if !line[..n].starts_with(b"OK") {
        return Err(std::io::Error::other("authentication refused"));
    }
    s.write_all(b"BEGIN\r\n")?;
    s.set_nonblocking(true)?;
    Ok(s)
}

fn main() -> std::io::Result<()> {
    let sock = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(BRIDGE)?)?;
    sock.set_read_timeout(Some(Duration::from_millis(100)))?;
    let (mut state, mut link) = (State::default(), Link::default());
    let mut heard = Instant::now();
    let mut buf = [0u8; 512];
    loop {
        if let Ok(n) = sock.recv(&mut buf) {
            if let Some(m) = decode(&buf[..n]) {
                state.apply(m);
                heard = Instant::now();
            }
        }
        if state.active && heard.elapsed() >= QUIET {
            state.apply(aa_hud::Nav::Status(2));
        }
        link.update(&state.want());
        link.refresh();
    }
}
