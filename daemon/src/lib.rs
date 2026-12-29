//! Android Auto turn-by-turn guidance for the Mazda head-up display.
//!
//! The navigation bridge in the stock Android Auto service forwards each navigation message of
//! the phone as one datagram (see `decode`). This crate turns them into what the HUD shows: a
//! maneuver code, a distance and a street name, sent to the vehicle bus service
//! `com.jci.vbs.navi` as one-way D-Bus calls.

use std::time::Duration;

/// Speed limit value for "no limit shown". Android Auto sends none.
pub const NO_LIMIT: u16 = 0xFFFF;
/// The HUD shows at most this many characters of the street name.
pub const STREET_MAX: usize = 40;

/// One navigation message from the phone, as `aap_service` passes it on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Nav {
    /// 0 unavailable, 1 active, 2 inactive.
    Status(u32),
    /// Next turn. side: 1 left, 2 right, 3 unspecified, 0 not sent; angle and number -1 when absent.
    Turn {
        road: String,
        side: u32,
        event: u32,
        angle: i32,
        number: i32,
    },
    /// Distance to the next turn. unit: 0 unknown, 1 m, 2 km, 3 km (one decimal), 4 mi,
    /// 5 mi (one decimal), 6 ft, 7 yd.
    Distance {
        metres: u32,
        display_e3: u32,
        unit: u32,
    },
}

/// A datagram from the bridge: nine little-endian 32-bit words (type first), then the road name
/// of a next-turn message.
pub fn decode(b: &[u8]) -> Option<Nav> {
    if b.len() < 36 {
        return None;
    }
    let w = |i: usize| {
        b.get(i * 4..i * 4 + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    let road = || String::from_utf8_lossy(b.get(36..).unwrap_or_default()).into_owned();
    match w(0)? {
        0x500 => Some(Nav::Status(w(1)?)),
        0x501 => Some(Nav::Turn {
            road: road(),
            side: w(3)?,
            event: w(4)?,
            angle: w(7)? as i32,
            number: w(8)? as i32,
        }),
        0x502 => Some(Nav::Distance {
            metres: w(1)?,
            display_e3: w(3)?,
            unit: w(4)?,
        }),
        _ => None,
    }
}

/// HUD maneuver code for a next-turn event (after the `aap_service` renumbering) and its side.
/// Codes: research-vault 6-vehicle/Head-Up Display (HUD); events: Android Auto Navigation Status.
pub fn icon(event: u32, side: u32, angle: i32, number: i32) -> u32 {
    let lr = |left, right, other| match side {
        1 => left,
        2 => right,
        _ => other,
    };
    match event {
        1 | 2 | 14 => 1,     // depart, name change, straight
        3 => lr(4, 5, 1),    // slight turn
        4 => lr(2, 3, 0),    // turn
        5 => lr(11, 9, 0),   // sharp turn
        6 => lr(13, 10, 13), // U-turn
        7 => 6,              // on-ramp: enter motorway
        8 => lr(30, 7, 7),   // off-ramp: leave motorway
        9 => lr(15, 14, 0),  // fork: keep left, keep right
        10 => lr(16, 17, 1), // merge
        11..=13 => roundabout(side == 1, angle, number),
        15 => 18,            // ferry boat
        16 => 26,            // ferry train: board car train
        17 => lr(33, 34, 8), // destination
        _ => 0,
    }
}

/// Roundabout exit: one of 12 sections of 30 degrees counted in the driving direction, 6 =
/// straight on. Right-hand traffic codes 37..48, left-hand traffic 49, 60..50.
/// Like the navigation app, exit n is taken as n quarter turns (a four-arm roundabout); the exit
/// angle is used only when the phone sends no exit number.
// ponytail: left-hand traffic is taken from turn side "left" (the entry turn of a clockwise
// roundabout) and the exit angle as degrees from the entry in the driving direction; both are
// unverified against a phone. Swap here if a HUD car shows mirrored arrows.
fn roundabout(left_hand: bool, angle: i32, number: i32) -> u32 {
    let s = if number > 0 {
        (number as u32).saturating_mul(3).min(11)
    } else if (0..360).contains(&angle) {
        ((angle + 15) / 30 % 12) as u32
    } else {
        6
    };
    match (left_hand, s) {
        (false, s) => 37 + s,
        (true, 0) => 49,
        (true, s) => 61 - s,
    }
}

/// Distance as the HUD takes it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dist {
    /// Tenths of the unit.
    pub value: u16,
    /// 1 m, 2 mi, 3 km, 5 ft.
    pub unit: u8,
}

/// Whether a phone display unit (0..7, see `Nav::Distance`) is imperial.
pub fn imperial(unit: u32) -> bool {
    matches!(unit, 4..=7)
}

/// HUD distance, rounded the way the navigation app rounds it: 10 m / 10 ft steps up close,
/// tenths of km / mi further out.
pub fn dist(metres: f64, imperial: bool) -> Dist {
    let d = |value: f64, unit| Dist {
        value: value.clamp(0.0, u16::MAX as f64) as u16,
        unit,
    };
    let metres = metres.max(0.0);
    if imperial {
        let ft = metres / 0.3048;
        if ft < 1000.0 {
            return d((ft / 10.0).round() * 100.0, 5);
        }
        return d(((metres / 1609.344).min(6553.0) * 10.0).round(), 2);
    }
    if metres < 1000.0 {
        return d((metres / 10.0).round() * 100.0, 1);
    }
    d(((metres / 1000.0).min(6553.0) * 10.0).round(), 3)
}

/// The first `n` characters of `s`.
pub fn clip(s: &str, n: usize) -> &str {
    s.char_indices().nth(n).map_or(s, |(i, _)| &s[..i])
}

/// What the HUD shows. The default value is an empty HUD.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Guidance {
    pub icon: u32,
    pub dist: Dist,
    pub imperial: bool,
    pub street: String,
}

/// A speed older than this no longer counts.
const SPEED_VALID: Duration = Duration::from_secs(2);
/// Longest silence of the phone while the speed is known. Covers a phone that left without
/// saying so while the car stands.
const QUIET_STANDING: Duration = Duration::from_secs(300);
/// Longest silence of the phone while the speed is not known.
const QUIET_NO_SPEED: Duration = Duration::from_secs(60);

/// How old the phone's last guidance is. A phone is rightly silent while the car stands still, so
/// the distance driven since its last message counts first, and time only as a backstop.
#[derive(Debug, Clone, Copy, Default)]
pub struct Age {
    /// Metres driven since the phone's last guidance.
    driven: f64,
    quiet: Duration,
    /// Metres per second.
    speed: Option<f64>,
    speed_age: Duration,
}

impl Age {
    /// The phone sent guidance.
    pub fn reset(&mut self) {
        self.driven = 0.0;
        self.quiet = Duration::ZERO;
    }

    /// Vehicle speed as `CarSpeedResp` carries it: 10000 + km/h * 100. An implausible value
    /// (over 400 km/h) counts as unknown.
    pub fn speed(&mut self, raw: u32) {
        self.speed = (raw <= 50_000).then(|| raw.saturating_sub(10_000) as f64 / 360.0);
        self.speed_age = Duration::ZERO;
    }

    /// `dt` has passed.
    pub fn tick(&mut self, dt: Duration) {
        self.quiet += dt;
        self.speed_age += dt;
        if self.speed_age > SPEED_VALID {
            self.speed = None;
        }
        self.driven += self.speed.unwrap_or(0.0) * dt.as_secs_f64();
    }

    /// Whether guidance to a maneuver `metres` away is too old to show. The phone sends far
    /// distances in coarse steps (up to a mile), so the allowance grows with the distance.
    // ponytail: 100 m + half the distance, at most 2 km, is chosen from the display steps, not
    // measured. If the HUD blinks during a normal drive, log the gaps between the phone's messages.
    pub fn stale(&self, metres: u32) -> bool {
        let limit = match self.speed {
            Some(_) => QUIET_STANDING,
            None => QUIET_NO_SPEED,
        };
        self.quiet >= limit || self.driven > (100.0 + metres as f64 / 2.0).min(2000.0)
    }
}

/// Guidance state built from the phone's messages.
#[derive(Debug, Default)]
pub struct State {
    pub active: bool,
    pub shown: Guidance,
    /// Metres to the maneuver in the phone's last distance message.
    metres: u32,
    /// Age of the last next-turn or distance message.
    pub age: Age,
}

impl State {
    pub fn apply(&mut self, m: Nav) {
        match m {
            Nav::Status(s) => {
                self.active = s == 1;
                // a start after a silence is a new route: the old maneuver must not come back
                if !self.active || self.age.stale(self.metres) {
                    self.shown = Guidance::default();
                }
            }
            Nav::Turn {
                road,
                side,
                event,
                angle,
                number,
            } => {
                self.active = true;
                self.age.reset();
                self.shown.icon = icon(event, side, angle, number);
                self.shown.street = clip(road.trim(), STREET_MAX).to_string();
            }
            Nav::Distance {
                metres,
                display_e3: _,
                unit,
            } => {
                self.active = true;
                self.age.reset();
                self.metres = metres;
                self.shown.imperial = imperial(unit);
                self.shown.dist = dist(metres as f64, self.shown.imperial);
            }
        }
    }

    /// What to send: the guidance while a turn is known and not too old, else an empty HUD.
    pub fn want(&self) -> Guidance {
        if self.active && self.shown.icon != 0 && !self.age.stale(self.metres) {
            self.shown.clone()
        } else {
            Guidance::default()
        }
    }
}

/// D-Bus message in the wire format (little endian), just what these calls need.
pub struct Msg {
    b: Vec<u8>,
    body: usize,
}

impl Msg {
    /// A method call; flags 1 = no reply expected.
    pub fn call(
        serial: u32,
        dest: &str,
        path: &str,
        iface: &str,
        member: &str,
        sig: &str,
        flags: u8,
    ) -> Msg {
        let mut m = Msg {
            b: vec![b'l', 1, flags, 1, 0, 0, 0, 0],
            body: 0,
        };
        m.b.extend_from_slice(&serial.to_le_bytes());
        m.b.extend_from_slice(&[0; 4]);
        let start = m.b.len();
        m.field(1, b'o', path)
            .field(2, b's', iface)
            .field(3, b's', member)
            .field(6, b's', dest);
        if !sig.is_empty() {
            m.field(8, b'g', sig);
        }
        let n = (m.b.len() - start) as u32;
        m.b[12..16].copy_from_slice(&n.to_le_bytes());
        m.pad(8);
        m.body = m.b.len();
        m
    }

    fn pad(&mut self, a: usize) -> &mut Self {
        while !self.b.len().is_multiple_of(a) {
            self.b.push(0);
        }
        self
    }

    fn sig(&mut self, s: &str) {
        self.b.push(s.len() as u8);
        self.b.extend_from_slice(s.as_bytes());
        self.b.push(0);
    }

    fn field(&mut self, code: u8, ty: u8, v: &str) -> &mut Self {
        self.pad(8).b.push(code);
        self.sig(std::str::from_utf8(&[ty]).unwrap_or("s"));
        if ty == b'g' {
            self.sig(v);
        } else {
            self.str(v);
        }
        self
    }

    pub fn structure(&mut self) -> &mut Self {
        self.pad(8)
    }

    pub fn u8(&mut self, v: u8) -> &mut Self {
        self.b.push(v);
        self
    }

    pub fn u16(&mut self, v: u16) -> &mut Self {
        self.pad(2).b.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.pad(4).b.extend_from_slice(&v.to_le_bytes());
        self
    }

    pub fn str(&mut self, s: &str) -> &mut Self {
        self.u32(s.len() as u32).b.extend_from_slice(s.as_bytes());
        self.b.push(0);
        self
    }

    /// The finished message, body length filled in.
    pub fn bytes(&mut self) -> Vec<u8> {
        let n = (self.b.len() - self.body) as u32;
        self.b[4..8].copy_from_slice(&n.to_le_bytes());
        self.b.clone()
    }
}

const NAVI: &str = "com.jci.vbs.navi";
const NAVI_PATH: &str = "/com/jci/vbs/navi";

/// Maneuver, distance and speed limit; `sync` flips when the maneuver or the street changes.
pub fn display_msg(serial: u32, g: &Guidance, sync: u8) -> Vec<u8> {
    Msg::call(
        serial,
        NAVI,
        NAVI_PATH,
        NAVI,
        "SetHUDDisplayMsgReq",
        "(uqyqyy)",
        1,
    )
    .structure()
    .u32(g.icon)
    .u16(g.dist.value)
    .u8(g.dist.unit)
    .u16(NO_LIMIT)
    .u8(if g.imperial { 1 } else { 2 })
    .u8(sync)
    .bytes()
}

/// Street name of the maneuver.
pub fn street_msg(serial: u32, street: &str, sync: u8) -> Vec<u8> {
    Msg::call(
        serial,
        NAVI,
        NAVI_PATH,
        "com.jci.vbs.navi.tmc",
        "SetHUD_Display_Msg2",
        "(sy)",
        1,
    )
    .structure()
    .str(street)
    .u8(sync)
    .bytes()
}

/// No lane guidance: eight empty lanes. Sent with the first frame after connecting, like the
/// navigation app does, so lanes left on the HUD by another source are cleared.
pub fn no_lanes_msg(serial: u32) -> Vec<u8> {
    let mut m = Msg::call(serial, NAVI, NAVI_PATH, NAVI, "SetRecommLaneReq", "(ay)", 1);
    m.structure().u32(8).b.extend_from_slice(&[0; 8]);
    m.bytes()
}

/// Match rule for the vehicle speed signal on the service bus, about ten a second.
pub const SPEED_MATCH: &str = "type='signal',interface='com.jci.vbs.bcm',member='CarSpeedResp'";

/// One message from the front of a D-Bus byte stream: its length, and the speed when it is a
/// speed signal. `None` until the whole message is in `b`. `SPEED_MATCH` is the only match rule,
/// so a signal with a four-byte body is the speed (`NameAcquired` carries a string).
pub fn next_speed(b: &[u8]) -> Option<(usize, Option<u32>)> {
    const MAX: usize = 1 << 20;
    let u32_at = |o: usize| {
        b.get(o..o + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };
    if *b.first()? != b'l' {
        return Some((b.len(), None)); // not a message start: drop what was read
    }
    let (len, fields) = (u32_at(4)? as usize, u32_at(12)? as usize);
    if len > MAX || fields > MAX {
        return Some((b.len(), None)); // implausible length: drop what was read
    }
    let body = 16 + fields.next_multiple_of(8);
    if b.len() < body + len {
        return None;
    }
    let speed = if b[1] == 4 && len == 4 {
        u32_at(body)
    } else {
        None
    };
    Some((body + len, speed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(event: u32, side: u32) -> u32 {
        icon(event, side, -1, -1)
    }

    #[test]
    fn turns_map_to_hud_codes() {
        assert_eq!((turn(4, 1), turn(4, 2)), (2, 3));
        assert_eq!((turn(3, 1), turn(3, 2), turn(3, 3)), (4, 5, 1));
        assert_eq!((turn(5, 1), turn(5, 2)), (11, 9));
        assert_eq!((turn(6, 1), turn(6, 2), turn(6, 0)), (13, 10, 13));
        assert_eq!((turn(1, 0), turn(2, 3), turn(14, 0)), (1, 1, 1));
        assert_eq!(
            (turn(7, 2), turn(8, 1), turn(8, 2), turn(8, 3)),
            (6, 30, 7, 7)
        );
        assert_eq!((turn(9, 1), turn(9, 2)), (15, 14));
        assert_eq!((turn(10, 1), turn(10, 2)), (16, 17));
        assert_eq!((turn(15, 0), turn(16, 0)), (18, 26));
        assert_eq!((turn(17, 0), turn(17, 1), turn(17, 2)), (8, 33, 34));
        assert_eq!((turn(0, 2), turn(18, 1), turn(4, 3)), (0, 0, 0));
    }

    #[test]
    fn roundabouts_use_exit_number_then_angle() {
        assert_eq!(icon(13, 2, -1, 1), 40); // exit 1 = a quarter turn: section 3
        assert_eq!(icon(13, 2, 90, 2), 43); // the exit number wins over the angle
        assert_eq!(icon(13, 2, -1, 9), 48); // capped at section 11
        assert_eq!(icon(11, 2, 90, -1), 40); // no number: angle, quarter turn
        assert_eq!(icon(12, 2, 359, 0), 37); // full circle rounds to section 0
        assert_eq!(icon(13, 2, -1, -1), 43); // nothing known: straight on
        assert_eq!(icon(13, 1, -1, 1), 58); // left-hand traffic: 61 - 3
        assert_eq!(icon(13, 1, 0, -1), 49);
        assert_eq!(icon(13, 1, -1, 4), 50);
    }

    // the same cases as the navigation app's HUD check
    #[test]
    fn distances_round_like_the_navigation_app() {
        let d = |value, unit| Dist { value, unit };
        assert_eq!(dist(304.0, false), d(3000, 1)); // 300 m
        assert_eq!(dist(1449.0, false), d(14, 3)); // 1.4 km
        assert_eq!(dist(100.0, true), d(3300, 5)); // 330 ft
        assert_eq!(dist(3218.7, true), d(20, 2)); // 2.0 mi
        assert_eq!(dist(-5.0, false), d(0, 1));
        assert_eq!(dist(1e12, false), d(65530, 3));
        assert!(!imperial(1) && !imperial(3) && imperial(4) && imperial(7) && !imperial(0));
    }

    #[test]
    fn street_is_clipped_by_characters() {
        assert_eq!(
            (clip("Straße", 4), clip("Улица", 2), clip("ab", 40)),
            ("Stra", "Ул", "ab")
        );
    }

    fn words(w: &[u32], road: &[u8]) -> Vec<u8> {
        let mut b: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
        b.resize(36, 0);
        b.extend_from_slice(road);
        b
    }

    #[test]
    fn datagrams_decode() {
        assert_eq!(decode(&words(&[0x500, 1], b"")), Some(Nav::Status(1)));
        let t = words(&[0x501, 0, 7, 2, 4, 0, 0, u32::MAX, u32::MAX], b"Main St");
        assert_eq!(
            decode(&t),
            Some(Nav::Turn {
                road: "Main St".into(),
                side: 2,
                event: 4,
                angle: -1,
                number: -1
            })
        );
        assert_eq!(
            decode(&words(&[0x502, 300, 20, 300_000, 1], b"")),
            Some(Nav::Distance {
                metres: 300,
                display_e3: 300_000,
                unit: 1
            })
        );
        assert_eq!(decode(&words(&[0x503], b"")), None);
        assert_eq!(decode(&[1, 5, 0]), None);
        assert_eq!(decode(&words(&[0x502, 300], b"")[..20]), None);
    }

    #[test]
    fn state_clears_when_guidance_stops() {
        let mut s = State::default();
        assert_eq!(s.want(), Guidance::default());
        s.apply(Nav::Distance {
            metres: 300,
            display_e3: 300_000,
            unit: 1,
        });
        assert_eq!(s.want(), Guidance::default()); // no maneuver yet
        s.apply(Nav::Turn {
            road: " Main St ".into(),
            side: 2,
            event: 4,
            angle: -1,
            number: -1,
        });
        let g = s.want();
        assert_eq!(
            (g.icon, g.dist.value, g.street.as_str()),
            (3, 3000, "Main St")
        );
        s.apply(Nav::Status(2));
        assert_eq!(s.want(), Guidance::default());
    }

    fn distance(metres: u32) -> Nav {
        Nav::Distance {
            metres,
            display_e3: metres * 1000,
            unit: 1,
        }
    }

    fn guided(metres: u32) -> State {
        let mut s = State::default();
        s.apply(Nav::Turn {
            road: "Main St".into(),
            side: 2,
            event: 4,
            angle: -1,
            number: -1,
        });
        s.apply(distance(metres));
        s
    }

    /// Lets `secs` pass in steps of 0.1 s, with a speed in km/h ten times a second, or none.
    fn drive(s: &mut State, secs: f64, kmh: Option<u32>) {
        for _ in 0..(secs * 10.0).round() as u32 {
            if let Some(v) = kmh {
                s.age.speed(10_000 + v * 100);
            }
            s.age.tick(Duration::from_millis(100));
        }
    }

    #[test]
    fn guidance_is_cleared_after_driving_on_without_news() {
        let mut s = guided(300);
        drive(&mut s, 17.5, Some(50)); // 243 m of the allowed 250
        assert_eq!(s.want().icon, 3);
        drive(&mut s, 1.0, Some(50));
        assert_eq!(s.want(), Guidance::default());
        s.apply(distance(40)); // the phone is back: the same maneuver again
        assert_eq!((s.want().icon, s.want().dist.value), (3, 400));
    }

    #[test]
    fn the_allowance_grows_with_the_distance_up_to_a_limit() {
        for (metres, allowed) in [(0, 100), (200, 200), (1600, 900), (45_000, 2000)] {
            let mut s = guided(metres);
            drive(&mut s, (allowed - 5) as f64 / 10.0, Some(36)); // 10 m/s
            assert_eq!(s.want().icon, 3, "{metres} m away, {allowed} m allowed");
            drive(&mut s, 1.0, Some(36));
            assert_eq!(s.want().icon, 0, "{metres} m away, {allowed} m allowed");
        }
    }

    #[test]
    fn guidance_stays_while_the_car_stands() {
        let mut s = guided(300);
        drive(&mut s, 290.0, Some(0)); // a long red light
        assert_eq!(s.want().icon, 3);
        drive(&mut s, 11.0, Some(0)); // a phone that left without saying so
        assert_eq!(s.want(), Guidance::default());
    }

    #[test]
    fn without_a_speed_time_decides() {
        let mut s = guided(300);
        drive(&mut s, 59.0, None);
        assert_eq!(s.want().icon, 3);
        drive(&mut s, 1.1, None);
        assert_eq!(s.want(), Guidance::default());

        let mut s = guided(300);
        drive(&mut s, 1.0, Some(130));
        drive(&mut s, 30.0, None); // the last speed counts for 2 s, not for 30
        assert_eq!(s.want().icon, 3);
        s.age.speed(65_535); // implausible: not a speed
        drive(&mut s, 5.0, None);
        assert_eq!(s.want().icon, 3);
    }

    #[test]
    fn a_start_after_a_silence_forgets_the_old_maneuver() {
        let mut s = guided(300);
        s.apply(Nav::Status(1)); // repeated during guidance: nothing changes
        assert_eq!(s.want().icon, 3);
        drive(&mut s, 30.0, Some(50));
        s.apply(Nav::Status(1));
        s.apply(distance(500));
        assert_eq!(s.want(), Guidance::default());
    }

    #[test]
    fn speeds_are_read_from_the_stream() {
        let signal = |body: &dyn Fn(&mut Msg)| {
            let mut m = Msg::call(
                5,
                ":1.9",
                "/com/jci/vbs/bcm",
                "com.jci.vbs.bcm",
                "CarSpeedResp",
                "u",
                1,
            );
            body(&mut m);
            let mut b = m.bytes();
            b[1] = 4;
            b
        };
        let speed = signal(&|m| {
            m.u32(15_000);
        });
        assert_eq!(next_speed(&speed), Some((speed.len(), Some(15_000))));
        let name = signal(&|m| {
            m.str(":1.42");
        });
        assert_eq!(next_speed(&name), Some((name.len(), None)));
        let mut reply = speed.clone();
        reply[1] = 2; // a reply with the same body is not the signal
        assert_eq!(next_speed(&reply), Some((reply.len(), None)));
        let two = [name.clone(), speed.clone()].concat();
        assert_eq!(next_speed(&two), Some((name.len(), None)));
        assert_eq!(next_speed(&speed[..speed.len() - 1]), None);
        assert_eq!(next_speed(&speed[..10]), None);
        assert_eq!(next_speed(b"xyz"), Some((3, None)));
        let mut long = speed.clone();
        long[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(next_speed(&long), Some((long.len(), None)));
        assert_eq!(next_speed(&[]), None);
    }

    #[test]
    fn messages_match_the_bus_format() {
        let g = Guidance {
            icon: 3,
            dist: Dist {
                value: 3000,
                unit: 1,
            },
            imperial: false,
            street: String::new(),
        };
        let m = display_msg(2, &g, 0);
        assert_eq!(&m[..4], b"l\x01\x01\x01");
        assert_eq!(u32::from_le_bytes(m[4..8].try_into().unwrap()), 12);
        assert_eq!(m.len() % 8, 4);
        assert_eq!(
            &m[m.len() - 12..],
            b"\x03\0\0\0\xb8\x0b\x01\0\xff\xff\x02\0"
        );
        let l = no_lanes_msg(4);
        assert_eq!(&l[l.len() - 12..], b"\x08\0\0\0\0\0\0\0\0\0\0\0");
        let s = street_msg(3, "Main St", 1);
        assert_eq!(&s[s.len() - 13..], b"\x07\0\0\0Main St\0\x01");
    }
}
