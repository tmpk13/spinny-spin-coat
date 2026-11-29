//! Hardware-free logic for the spin coater controller.
//!
//! Throttle is carried everywhere as permille (0..=1000, so 425 = 42.5 %),
//! which keeps the math in integers and gives 0.1 % steps.
//!
//! Two sources can command the motor:
//! - the potentiometer (the default at boot), and
//! - the USB host, which takes control with any command.
//!
//! Safety rules:
//! - The pot must be turned down to near zero before it may drive the
//!   motor ("arming"), both at boot and whenever control returns to it, so a
//!   knob left at full never starts the motor by surprise.
//! - While the host holds control it must keep talking; after
//!   `USB_TIMEOUT_MS` of silence control returns to the (disarmed) pot,
//!   which stops the motor.
//! - Output rises at most `RAMP_UP_PER_S` but drops at once.

#![no_std]

use core::fmt;

/// Full throttle, in permille.
pub const FULL: u16 = 1000;

/// ESC pulse width at zero throttle, in microseconds.
pub const PULSE_MIN_US: u32 = 1000;
/// ESC pulse width at full throttle, in microseconds.
pub const PULSE_MAX_US: u32 = 2000;
/// Servo frame rate. 50 Hz is the rate every hobby ESC accepts.
pub const FRAME_HZ: u32 = 50;
/// Resolution of the PWM timer that generates the pulses.
pub const DUTY_BITS: u32 = 14;

/// Fastest allowed rise of the output, in permille per second (0 to full
/// in one second). Decreases are not limited.
pub const RAMP_UP_PER_S: u64 = 1000;

/// While the host holds control it must send a command at least this often.
pub const USB_TIMEOUT_MS: u64 = 2000;

/// The pot arms once it reads at or below this, in permille.
pub const POT_ARM_MAX: u16 = 20;
/// Raw 12-bit ADC counts at or below this read as zero (noise floor).
pub const POT_RAW_ZERO: u16 = 60;
/// Raw ADC counts at or above this read as full scale. At 11 dB attenuation
/// the ESP32-C3 ADC tops out near 2.5 V (ESP32-C3 datasheet, ADC
/// characteristics), so a pot across 3.3 V reaches full at about 3/4 turn.
pub const POT_RAW_FULL: u16 = 4000;

/// Who is commanding the motor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Pot,
    Usb,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Pot => "pot",
            Source::Usb => "usb",
        }
    }
}

/// A command line from the USB host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// `t <percent>`: take control and set the throttle (permille).
    Throttle(u16),
    /// `s`: take control at zero throttle.
    Stop,
    /// `p`: give control back to the pot (which must then be zeroed).
    Pot,
    /// `?`: ask for a status line now. Like every command, it also counts
    /// as a keepalive.
    Status,
}

/// Help text sent back for a line that does not parse.
pub const USAGE: &str = "E bad command; use: t <0-100> | s | p | ?\n";

/// Parse one command line. Surrounding whitespace is ignored.
pub fn parse_command(line: &str) -> Option<Command> {
    let line = line.trim();
    let (word, arg) = match line.split_once(char::is_whitespace) {
        Some((w, a)) => (w, a.trim()),
        None => (line, ""),
    };
    match (word, arg.is_empty()) {
        ("t", false) => parse_percent(arg).map(Command::Throttle),
        ("s", true) => Some(Command::Stop),
        ("p", true) => Some(Command::Pot),
        ("?", true) => Some(Command::Status),
        _ => None,
    }
}

/// Parse "42" or "42.5" (percent) into permille; reject anything outside
/// 0..=100, including NaN and infinities.
fn parse_percent(s: &str) -> Option<u16> {
    let v: f32 = s.parse().ok()?;
    if !(0.0..=100.0).contains(&v) {
        return None;
    }
    Some((v * 10.0 + 0.5) as u16)
}

/// Map a raw 12-bit ADC reading of the pot to permille. `reversed` is for a
/// pot whose wiper voltage falls as the knob turns up (its ends wired the
/// other way round): the knob position is then the complement.
pub fn pot_from_raw(raw: u16, reversed: bool) -> u16 {
    let pos = if raw <= POT_RAW_ZERO {
        0
    } else if raw >= POT_RAW_FULL {
        FULL
    } else {
        let span = (POT_RAW_FULL - POT_RAW_ZERO) as u32;
        ((raw - POT_RAW_ZERO) as u32 * FULL as u32 / span) as u16
    };
    if reversed {
        FULL - pos
    } else {
        pos
    }
}

/// ESC pulse width in microseconds for a throttle in permille.
pub fn pulse_us(throttle: u16) -> u32 {
    let t = throttle.min(FULL) as u32;
    PULSE_MIN_US + (PULSE_MAX_US - PULSE_MIN_US) * t / FULL as u32
}

/// PWM timer counts (out of 2^DUTY_BITS per frame) for a pulse width,
/// rounded to the nearest count.
pub fn duty_counts(pulse_us: u32) -> u32 {
    let period_us = 1_000_000 / FRAME_HZ as u64;
    let counts = pulse_us as u64 * (1u64 << DUTY_BITS);
    ((counts + period_us / 2) / period_us) as u32
}

/// Snapshot of the controller, for the status line and the display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub source: Source,
    /// Throttle the active source asks for, before the ramp.
    pub target: u16,
    /// Throttle actually sent to the ESC.
    pub out: u16,
    /// Latest pot reading.
    pub pot: u16,
    /// Whether the pot has been zeroed and may drive the motor.
    pub pot_armed: bool,
}

/// Decides the throttle from the pot, the host's commands and the clock.
pub struct Controller {
    source: Source,
    usb_set: u16,
    pot_armed: bool,
    pot: u16,
    out: u16,
    last_usb_ms: u64,
    last_update_ms: u64,
}

impl Default for Controller {
    fn default() -> Self {
        Self::new()
    }
}

impl Controller {
    pub const fn new() -> Self {
        Self {
            source: Source::Pot,
            usb_set: 0,
            pot_armed: false,
            pot: 0,
            out: 0,
            last_usb_ms: 0,
            last_update_ms: 0,
        }
    }

    /// Apply a host command received at `now_ms`.
    pub fn command(&mut self, cmd: Command, now_ms: u64) {
        self.last_usb_ms = now_ms;
        match cmd {
            Command::Throttle(v) => {
                self.source = Source::Usb;
                self.usb_set = v.min(FULL);
            }
            Command::Stop => {
                self.source = Source::Usb;
                self.usb_set = 0;
            }
            Command::Pot => self.hand_to_pot(),
            Command::Status => {}
        }
    }

    fn hand_to_pot(&mut self) {
        self.source = Source::Pot;
        self.usb_set = 0;
        self.pot_armed = false;
    }

    /// Advance to `now_ms` with the latest pot reading (permille) and
    /// return the throttle to send to the ESC.
    pub fn update(&mut self, now_ms: u64, pot: u16) -> u16 {
        self.pot = pot.min(FULL);
        if self.source == Source::Usb && now_ms.saturating_sub(self.last_usb_ms) > USB_TIMEOUT_MS
        {
            self.hand_to_pot();
        }
        if self.source == Source::Pot && self.pot <= POT_ARM_MAX {
            self.pot_armed = true;
        }

        let target = self.target();
        let dt_ms = now_ms.saturating_sub(self.last_update_ms);
        self.last_update_ms = now_ms;
        if target <= self.out {
            self.out = target;
        } else {
            let step = RAMP_UP_PER_S * dt_ms / 1000;
            self.out = (self.out as u64 + step).min(target as u64) as u16;
        }
        self.out
    }

    /// Throttle the active source asks for, before the ramp.
    pub fn target(&self) -> u16 {
        match self.source {
            Source::Usb => self.usb_set,
            Source::Pot if self.pot_armed => self.pot,
            Source::Pot => 0,
        }
    }

    pub fn status(&self) -> Status {
        Status {
            source: self.source,
            target: self.target(),
            out: self.out,
            pot: self.pot,
            pot_armed: self.pot_armed,
        }
    }
}

/// Write the status line the host parses, e.g.
/// `S src=usb tgt=425 out=300 us=1300 pot=0 arm=1 oled=1`.
/// Throttle fields are permille.
pub fn write_status(w: &mut impl fmt::Write, st: &Status, oled: bool) -> fmt::Result {
    writeln!(
        w,
        "S src={} tgt={} out={} us={} pot={} arm={} oled={}",
        st.source.name(),
        st.target,
        st.out,
        pulse_us(st.out),
        st.pot,
        st.pot_armed as u8,
        oled as u8,
    )
}

/// Fixed-size text buffer implementing `fmt::Write`; text that does not fit
/// makes the write fail and is dropped.
pub struct TextBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> Default for TextBuf<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> TextBuf<N> {
    pub const fn new() -> Self {
        Self { buf: [0; N], len: 0 }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    pub fn as_str(&self) -> &str {
        // Only whole `&str`s are ever copied in, so this cannot fail.
        core::str::from_utf8(self.as_bytes()).unwrap_or("")
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }
}

impl<const N: usize> fmt::Write for TextBuf<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len + s.len();
        if end > N {
            return Err(fmt::Error);
        }
        self.buf[self.len..end].copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// Collects bytes from the host into lines ended by `\n` or `\r`.
/// Empty lines are skipped; a line longer than the buffer or not valid
/// UTF-8 is dropped whole.
pub struct LineReader {
    buf: [u8; 64],
    len: usize,
    overflow: bool,
}

impl Default for LineReader {
    fn default() -> Self {
        Self::new()
    }
}

impl LineReader {
    pub const fn new() -> Self {
        Self {
            buf: [0; 64],
            len: 0,
            overflow: false,
        }
    }

    /// Feed one byte; returns the finished line when `b` ends one.
    pub fn push(&mut self, b: u8) -> Option<&str> {
        if b == b'\n' || b == b'\r' {
            let len = core::mem::take(&mut self.len);
            if core::mem::take(&mut self.overflow) || len == 0 {
                return None;
            }
            return core::str::from_utf8(&self.buf[..len]).ok();
        }
        if self.len == self.buf.len() {
            self.overflow = true;
        } else {
            self.buf[self.len] = b;
            self.len += 1;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use core::fmt::Write;
    use std::vec::Vec;

    #[test]
    fn parses_commands() {
        assert_eq!(parse_command("t 42.5"), Some(Command::Throttle(425)));
        assert_eq!(parse_command("  t   100 "), Some(Command::Throttle(1000)));
        assert_eq!(parse_command("t 0"), Some(Command::Throttle(0)));
        assert_eq!(parse_command("t 0.04"), Some(Command::Throttle(0)));
        assert_eq!(parse_command("t 0.06"), Some(Command::Throttle(1)));
        assert_eq!(parse_command("s"), Some(Command::Stop));
        assert_eq!(parse_command("p"), Some(Command::Pot));
        assert_eq!(parse_command("?"), Some(Command::Status));
    }

    #[test]
    fn rejects_bad_commands() {
        for bad in ["", "t", "t 101", "t -1", "t nan", "t inf", "t x", "s 1", "x", "T 5"] {
            assert_eq!(parse_command(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn pot_mapping_has_deadband_and_saturates() {
        assert_eq!(pot_from_raw(0, false), 0);
        assert_eq!(pot_from_raw(POT_RAW_ZERO, false), 0);
        assert_eq!(pot_from_raw(POT_RAW_FULL, false), FULL);
        assert_eq!(pot_from_raw(4095, false), FULL);
        let mid = pot_from_raw((POT_RAW_ZERO + POT_RAW_FULL) / 2, false);
        assert!((499..=501).contains(&mid), "{mid}");
    }

    #[test]
    fn reversed_pot_reads_high_voltage_as_zero() {
        assert_eq!(pot_from_raw(4095, true), 0);
        assert_eq!(pot_from_raw(POT_RAW_FULL, true), 0);
        assert!(pot_from_raw(4095, true) <= POT_ARM_MAX);
        assert_eq!(pot_from_raw(POT_RAW_ZERO, true), FULL);
        assert_eq!(pot_from_raw(0, true), FULL);
        for raw in (0..=4095).step_by(97) {
            assert_eq!(pot_from_raw(raw, true), FULL - pot_from_raw(raw, false), "{raw}");
        }
    }

    #[test]
    fn pulse_math() {
        assert_eq!(pulse_us(0), 1000);
        assert_eq!(pulse_us(425), 1425);
        assert_eq!(pulse_us(FULL), 2000);
        assert_eq!(pulse_us(5000), 2000);
        // 20 ms frame in 16384 counts: 1000 us -> 819.2, 2000 us -> 1638.4.
        assert_eq!(duty_counts(1000), 819);
        assert_eq!(duty_counts(2000), 1638);
        assert_eq!(duty_counts(20_000), 1 << DUTY_BITS);
    }

    /// Run the controller in 10 ms ticks from `t0` until `t1`.
    fn run(c: &mut Controller, t0: u64, t1: u64, pot: u16) -> u16 {
        let mut out = 0;
        let mut t = t0;
        while t <= t1 {
            out = c.update(t, pot);
            t += 10;
        }
        out
    }

    #[test]
    fn pot_must_be_zeroed_before_it_drives() {
        let mut c = Controller::new();
        // Knob left at 60 % at power-up: motor stays off.
        assert_eq!(run(&mut c, 0, 3000, 600), 0);
        assert!(!c.status().pot_armed);
        // Zero it, then turn it up: now it drives.
        run(&mut c, 3010, 3100, 0);
        assert!(c.status().pot_armed);
        assert_eq!(run(&mut c, 3110, 5000, 600), 600);
    }

    #[test]
    fn output_ramps_up_and_drops_at_once() {
        let mut c = Controller::new();
        c.command(Command::Throttle(1000), 0);
        c.update(0, 0);
        assert_eq!(c.update(100, 0), 100);
        assert_eq!(c.update(600, 0), 600);
        assert_eq!(c.update(2000, 0), 1000);
        c.command(Command::Throttle(200), 2000);
        assert_eq!(c.update(2010, 0), 200);
        c.command(Command::Stop, 2010);
        assert_eq!(c.update(2020, 0), 0);
    }

    #[test]
    fn host_takes_and_returns_control() {
        let mut c = Controller::new();
        run(&mut c, 0, 100, 0);
        // Pot armed and at 30 %.
        assert_eq!(run(&mut c, 110, 2000, 300), 300);
        // Host takes over.
        c.command(Command::Throttle(500), 2000);
        assert_eq!(c.status().source, Source::Usb);
        assert_eq!(run(&mut c, 2010, 2500, 300), 500);
        // Host hands back: pot is still at 30 %, so it must be zeroed first.
        c.command(Command::Pot, 2500);
        assert_eq!(run(&mut c, 2510, 3000, 300), 0);
        run(&mut c, 3010, 3100, 0);
        assert_eq!(run(&mut c, 3110, 4000, 300), 300);
    }

    #[test]
    fn silent_host_times_out_to_disarmed_pot() {
        let mut c = Controller::new();
        c.command(Command::Throttle(500), 0);
        // Keepalives every second hold control.
        for k in 1..5u64 {
            run(&mut c, k * 1000 - 990, k * 1000, 800);
            c.command(Command::Status, k * 1000);
        }
        assert_eq!(c.status().source, Source::Usb);
        assert_eq!(c.update(4000 + USB_TIMEOUT_MS, 800), 500);
        // One tick past the timeout: back to the pot, which is at 80 %
        // and so not armed, so the motor stops.
        assert_eq!(c.update(4000 + USB_TIMEOUT_MS + 10, 800), 0);
        assert_eq!(c.status().source, Source::Pot);
        assert!(!c.status().pot_armed);
    }

    #[test]
    fn status_line_format() {
        let mut c = Controller::new();
        c.command(Command::Throttle(425), 0);
        c.update(0, 0);
        c.update(300, 7);
        let mut b = TextBuf::<96>::new();
        write_status(&mut b, &c.status(), true).unwrap();
        assert_eq!(
            b.as_str(),
            "S src=usb tgt=425 out=300 us=1300 pot=7 arm=0 oled=1\n"
        );
    }

    #[test]
    fn text_buf_rejects_overflow() {
        let mut b = TextBuf::<4>::new();
        assert!(write!(b, "abcd").is_ok());
        assert!(write!(b, "e").is_err());
        assert_eq!(b.as_str(), "abcd");
    }

    fn feed(r: &mut LineReader, bytes: &[u8]) -> Vec<std::string::String> {
        bytes
            .iter()
            .filter_map(|&b| r.push(b).map(std::string::String::from))
            .collect()
    }

    #[test]
    fn line_reader_splits_and_drops_junk() {
        let mut r = LineReader::new();
        assert_eq!(feed(&mut r, b"t 5\r\ns\n\n?"), ["t 5", "s"]);
        assert_eq!(feed(&mut r, b"\n"), ["?"]);
        // Too long: dropped whole, the next line is fine.
        let mut long = [b'x'; 100].to_vec();
        long.extend_from_slice(b"\np\n");
        assert_eq!(feed(&mut r, &long), ["p"]);
        // Invalid UTF-8: dropped.
        assert!(feed(&mut r, b"\xff\xfe\n").is_empty());
    }
}
