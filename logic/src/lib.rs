//! Hardware-free logic for the spin coater controller.
//!
//! Throttle is carried everywhere as permille (0..=1000, so 425 = 42.5 %),
//! which keeps the math in integers and gives 0.1 % steps.
//!
//! Modules: `control` decides what the motor does, `buttons` turns raw
//! button readings into taps and repeats, `config` holds the build-time
//! settings. This file has the host protocol, the pot and ESC math, and
//! small text helpers.

#![no_std]

mod buttons;
mod config;
mod control;

pub use buttons::{Button, ButtonInput, Press, DEBOUNCE_MS};
pub use config::{parse_duration_ms, Config, MAX_TIME_MS};
pub use control::{
    Controller, Source, Status, POT_ARM_MAX, POT_MOVE, RAMP_UP_PER_S, USB_TIMEOUT_MS,
};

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

/// Raw 12-bit ADC counts at or below this read as zero (noise floor).
pub const POT_RAW_ZERO: u16 = 60;
/// Raw ADC counts at or above this read as full scale. At 11 dB attenuation
/// the ESP32-C3 ADC tops out near 2.5 V (ESP32-C3 datasheet, ADC
/// characteristics), so a pot across 3.3 V reaches full at about 3/4 turn.
pub const POT_RAW_FULL: u16 = 4000;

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

/// Write the status line the host parses, e.g.
/// `S src=local tgt=425 out=300 us=1300 pot=0 arm=1 set=425 run=1 timer=1
/// left=295 preset=300 oled=1 oled2=0` (one line). Throttle fields are
/// permille; `left` (time left in a local run) and `preset` (time of the
/// next local run, 0 = none) are whole seconds, rounded up. `oled` and
/// `oled2` tell whether the speed and the time display answer.
pub fn write_status(w: &mut impl fmt::Write, st: &Status, oled: bool, oled2: bool) -> fmt::Result {
    writeln!(
        w,
        "S src={} tgt={} out={} us={} pot={} arm={} set={} run={} timer={} left={} preset={} oled={} oled2={}",
        st.source.name(),
        st.target,
        st.out,
        pulse_us(st.out),
        st.pot,
        st.pot_armed as u8,
        st.set,
        st.running as u8,
        st.timed as u8,
        ceil_secs(st.left_ms),
        ceil_secs(st.preset_ms),
        oled as u8,
        oled2 as u8,
    )
}

/// Milliseconds as whole seconds, rounded up, so a timer shows 0 only once
/// it has run out.
pub fn ceil_secs(ms: u64) -> u64 {
    ms.div_ceil(1000)
}

/// Write a time as `m:ss` (minutes not padded, e.g. `4:05`, `120:00`),
/// rounded up to the second.
pub fn write_mmss(w: &mut impl fmt::Write, ms: u64) -> fmt::Result {
    let s = ceil_secs(ms);
    write!(w, "{}:{:02}", s / 60, s % 60)
}

/// Longest status line `write_status` can produce, newline included.
pub const STATUS_LINE_MAX: usize = 128;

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
        Self {
            buf: [0; N],
            len: 0,
        }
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
        for bad in [
            "", "t", "t 101", "t -1", "t nan", "t inf", "t x", "s 1", "x", "T 5",
        ] {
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
            assert_eq!(
                pot_from_raw(raw, true),
                FULL - pot_from_raw(raw, false),
                "{raw}"
            );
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

    #[test]
    fn status_line_format() {
        let mut c = Controller::new(Config::DEFAULT);
        c.command(Command::Throttle(425), 0);
        c.update(0, 0);
        c.update(300, 7);
        let mut b = TextBuf::<160>::new();
        write_status(&mut b, &c.status(), true, false).unwrap();
        assert_eq!(
            b.as_str(),
            "S src=usb tgt=425 out=300 us=1300 pot=7 arm=0 set=0 run=0 timer=0 left=0 preset=0 oled=1 oled2=0\n"
        );
    }

    #[test]
    fn status_line_fits_its_buffer_at_the_widest() {
        let st = Status {
            source: Source::Local,
            target: FULL,
            out: FULL,
            pot: FULL,
            pot_armed: true,
            set: FULL,
            running: true,
            timed: true,
            left_ms: MAX_TIME_MS,
            preset_ms: MAX_TIME_MS,
        };
        let mut b = TextBuf::<STATUS_LINE_MAX>::new();
        write_status(&mut b, &st, true, true).unwrap();
    }

    #[test]
    fn mmss_rounds_up() {
        for (ms, want) in [
            (0, "0:00"),
            (1, "0:01"),
            (65_000, "1:05"),
            (64_001, "1:05"),
            (MAX_TIME_MS, "999:59"),
        ] {
            let mut b = TextBuf::<16>::new();
            write_mmss(&mut b, ms).unwrap();
            assert_eq!(b.as_str(), want, "{ms}");
        }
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
