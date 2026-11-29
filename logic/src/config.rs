//! Settings fixed at build time. The firmware's build script reads them
//! from `spin-config.toml` (with the `config-toml` feature of this crate)
//! and bakes a `Config` into the binary.

use crate::FULL;

/// Longest time the timer can hold: 999:59, the widest value the time
/// display shows.
pub const MAX_TIME_MS: u64 = 59_999_000;

/// Build-time settings. Speeds are permille, times milliseconds.
///
/// Every field is a plain integer or bool, so its `Debug` output is a valid
/// Rust struct literal: the build script writes it out that way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// The pot reads backwards (its 3V3 and GND ends swapped).
    pub pot_reversed: bool,
    /// One tap of speed + or -.
    pub speed_step: u16,
    /// A double tap of speed + or -, and each hold repeat.
    pub speed_double_step: u16,
    /// A triple tap of speed - sets this speed.
    pub speed_triple_low: u16,
    /// One tap of time + or -.
    pub time_step_ms: u64,
    /// A double tap of time + or -, and each hold repeat.
    pub time_double_step_ms: u64,
    /// Run time of the default-time button.
    pub default_run_ms: u64,
    /// A run with no time set stops after this.
    pub continuous_max_ms: u64,
    /// A press this soon after the previous press of the same button
    /// continues a double or triple tap.
    pub double_tap_ms: u64,
    /// Holding a speed or time button this long starts repeating.
    pub hold_delay_ms: u64,
    /// Repeat period from `hold_delay_ms` on.
    pub hold_repeat_ms: u64,
    /// Held this long in total, the repeat period drops to `hold_fast_repeat_ms`.
    pub hold_fast_after_ms: u64,
    pub hold_fast_repeat_ms: u64,
    /// Held this long in total, the period drops to `hold_faster_repeat_ms`.
    pub hold_faster_after_ms: u64,
    pub hold_faster_repeat_ms: u64,
    /// I2C address of the speed display.
    pub speed_display_addr: u8,
    /// I2C address of the time display.
    pub time_display_addr: u8,
}

impl Config {
    pub const DEFAULT: Config = Config {
        pot_reversed: false,
        speed_step: 10,
        speed_double_step: 50,
        speed_triple_low: 100,
        time_step_ms: 15_000,
        time_double_step_ms: 60_000,
        default_run_ms: 300_000,
        continuous_max_ms: 900_000,
        double_tap_ms: 600,
        hold_delay_ms: 2000,
        hold_repeat_ms: 1000,
        hold_fast_after_ms: 6000,
        hold_fast_repeat_ms: 500,
        hold_faster_after_ms: 16_000,
        hold_faster_repeat_ms: 250,
        speed_display_addr: 0x3C,
        time_display_addr: 0x3D,
    };

    /// Check the values make sense together; the error names the problem.
    pub fn validate(&self) -> Result<(), &'static str> {
        let speeds = [
            self.speed_step,
            self.speed_double_step,
            self.speed_triple_low,
        ];
        if speeds.iter().any(|&s| s == 0 || s > FULL) {
            return Err("speed steps and the triple-tap speed must be above 0 and at most 100 %");
        }
        let times = [
            self.time_step_ms,
            self.time_double_step_ms,
            self.default_run_ms,
            self.continuous_max_ms,
        ];
        if times.iter().any(|&t| t == 0 || t > MAX_TIME_MS) {
            return Err("times must be above 0 and at most 999:59");
        }
        let periods = [
            self.double_tap_ms,
            self.hold_delay_ms,
            self.hold_repeat_ms,
            self.hold_fast_repeat_ms,
            self.hold_faster_repeat_ms,
        ];
        if periods.contains(&0) {
            return Err("button timings must be above 0");
        }
        if self.hold_fast_after_ms > self.hold_faster_after_ms {
            return Err("hold: fast_after_ms must not be later than faster_after_ms");
        }
        let addrs = [self.speed_display_addr, self.time_display_addr];
        if addrs.iter().any(|a| !(0x08..=0x77).contains(a)) {
            return Err("display addresses must be 7-bit I2C addresses (0x08 to 0x77)");
        }
        if self.speed_display_addr == self.time_display_addr {
            return Err("the two displays need different I2C addresses");
        }
        Ok(())
    }
}

impl Default for Config {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Parse a duration: `"4:30"` (minutes:seconds), `"90s"`, `"5m"` or a bare
/// number of seconds. Returns milliseconds.
pub fn parse_duration_ms(s: &str) -> Option<u64> {
    let s = s.trim();
    let secs = if let Some((m, sec)) = s.split_once(':') {
        if sec.len() != 2 {
            return None;
        }
        let sec = digits(sec)?;
        if sec >= 60 {
            return None;
        }
        digits(m)?.checked_mul(60)?.checked_add(sec)?
    } else if let Some(m) = s.strip_suffix('m') {
        digits(m)?.checked_mul(60)?
    } else {
        digits(s.strip_suffix('s').unwrap_or(s))?
    };
    secs.checked_mul(1000)
}

/// A non-empty run of ASCII digits (no sign, no spaces).
fn digits(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

#[cfg(feature = "config-toml")]
mod from_toml {
    extern crate std;
    use super::*;
    use std::format;
    use std::string::{String, ToString};
    use toml::{Table, Value};

    impl Config {
        /// Read settings from TOML text; keys left out keep their default.
        /// Unknown keys are errors, so a typo does not pass silently.
        pub fn from_toml(text: &str) -> Result<Config, String> {
            let root: Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
            let mut c = Config::DEFAULT;
            let mut r = Reader::default();
            for (key, v) in &root {
                match key.as_str() {
                    "pot_reversed" => c.pot_reversed = r.boolean(key, v),
                    "speed" => r.table(key, v, |r, k, v| match k {
                        "step" => c.speed_step = r.percent(k, v),
                        "double_tap" => c.speed_double_step = r.percent(k, v),
                        "triple_tap_low" => c.speed_triple_low = r.percent(k, v),
                        _ => r.unknown(k),
                    }),
                    "time" => r.table(key, v, |r, k, v| match k {
                        "step" => c.time_step_ms = r.duration(k, v),
                        "double_tap" => c.time_double_step_ms = r.duration(k, v),
                        "default_run" => c.default_run_ms = r.duration(k, v),
                        "continuous_max" => c.continuous_max_ms = r.duration(k, v),
                        _ => r.unknown(k),
                    }),
                    "buttons" => r.table(key, v, |r, k, v| match k {
                        "double_tap_ms" => c.double_tap_ms = r.int(k, v),
                        "hold_delay_ms" => c.hold_delay_ms = r.int(k, v),
                        "hold_repeat_ms" => c.hold_repeat_ms = r.int(k, v),
                        "hold_fast_after_ms" => c.hold_fast_after_ms = r.int(k, v),
                        "hold_fast_repeat_ms" => c.hold_fast_repeat_ms = r.int(k, v),
                        "hold_faster_after_ms" => c.hold_faster_after_ms = r.int(k, v),
                        "hold_faster_repeat_ms" => c.hold_faster_repeat_ms = r.int(k, v),
                        _ => r.unknown(k),
                    }),
                    "displays" => r.table(key, v, |r, k, v| match k {
                        "speed_address" => c.speed_display_addr = r.addr(k, v),
                        "time_address" => c.time_display_addr = r.addr(k, v),
                        _ => r.unknown(k),
                    }),
                    _ => r.unknown(key),
                }
            }
            match r.error {
                Some(e) => Err(e),
                None => Ok(c),
            }
        }
    }

    /// Converts values and keeps the first error.
    #[derive(Default)]
    struct Reader {
        error: Option<String>,
    }

    impl Reader {
        fn fail(&mut self, msg: String) {
            self.error.get_or_insert(msg);
        }

        fn unknown(&mut self, key: &str) {
            self.fail(format!("unknown setting `{key}`"));
        }

        fn table(&mut self, key: &str, v: &Value, mut f: impl FnMut(&mut Self, &str, &Value)) {
            match v.as_table() {
                Some(t) => t.iter().for_each(|(k, v)| f(self, k, v)),
                None => self.fail(format!("`{key}` must be a table ([{key}])")),
            }
        }

        fn boolean(&mut self, key: &str, v: &Value) -> bool {
            v.as_bool().unwrap_or_else(|| {
                self.fail(format!("`{key}` must be true or false"));
                false
            })
        }

        fn int(&mut self, key: &str, v: &Value) -> u64 {
            match v.as_integer() {
                Some(n) if n >= 0 => n as u64,
                _ => {
                    self.fail(format!("`{key}` must be a whole number, 0 or more"));
                    0
                }
            }
        }

        /// A percent (integer or decimal) as permille.
        fn percent(&mut self, key: &str, v: &Value) -> u16 {
            let p = v.as_float().or_else(|| v.as_integer().map(|n| n as f64));
            match p {
                Some(p) if (0.0..=100.0).contains(&p) => (p * 10.0).round() as u16,
                _ => {
                    self.fail(format!("`{key}` must be a percent from 0 to 100"));
                    0
                }
            }
        }

        /// A duration: whole seconds, or a string `parse_duration_ms` takes.
        fn duration(&mut self, key: &str, v: &Value) -> u64 {
            let ms = match v {
                Value::Integer(n) if *n >= 0 => (*n as u64).checked_mul(1000),
                Value::String(s) => parse_duration_ms(s),
                _ => None,
            };
            ms.unwrap_or_else(|| {
                self.fail(format!(
                    "`{key}` must be seconds or \"m:ss\" (e.g. \"4:30\")"
                ));
                0
            })
        }

        fn addr(&mut self, key: &str, v: &Value) -> u8 {
            match v.as_integer() {
                Some(n) if (0..=0x7F).contains(&n) => n as u8,
                _ => {
                    self.fail(format!("`{key}` must be an I2C address such as 0x3C"));
                    0
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        assert_eq!(Config::DEFAULT.validate(), Ok(()));
    }

    #[test]
    fn validate_catches_bad_values() {
        let bad = [
            Config {
                speed_step: 0,
                ..Config::DEFAULT
            },
            Config {
                speed_triple_low: 1001,
                ..Config::DEFAULT
            },
            Config {
                default_run_ms: 0,
                ..Config::DEFAULT
            },
            Config {
                continuous_max_ms: MAX_TIME_MS + 1,
                ..Config::DEFAULT
            },
            Config {
                hold_repeat_ms: 0,
                ..Config::DEFAULT
            },
            Config {
                hold_fast_after_ms: 20_000,
                ..Config::DEFAULT
            },
            Config {
                time_display_addr: 0x3C,
                ..Config::DEFAULT
            },
            Config {
                speed_display_addr: 0x80,
                ..Config::DEFAULT
            },
        ];
        for c in bad {
            assert!(c.validate().is_err(), "{c:?}");
        }
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration_ms("5:00"), Some(300_000));
        assert_eq!(parse_duration_ms("0:15"), Some(15_000));
        assert_eq!(parse_duration_ms("120:30"), Some(7_230_000));
        assert_eq!(parse_duration_ms("90"), Some(90_000));
        assert_eq!(parse_duration_ms(" 90s "), Some(90_000));
        assert_eq!(parse_duration_ms("5m"), Some(300_000));
        for bad in [
            "", "5:7", "5:60", "5:000", ":30", "-5", "5 m", "1.5m", "5h", "m", "s",
        ] {
            assert_eq!(parse_duration_ms(bad), None, "{bad:?}");
        }
    }

    #[cfg(feature = "config-toml")]
    mod toml_tests {
        use super::*;

        #[test]
        fn empty_file_gives_defaults() {
            assert_eq!(Config::from_toml(""), Ok(Config::DEFAULT));
        }

        #[test]
        fn reads_every_section() {
            let c = Config::from_toml(
                "pot_reversed = true\n\
                 [speed]\nstep = 2.5\ndouble_tap = 10\ntriple_tap_low = 20\n\
                 [time]\nstep = 30\ndouble_tap = \"2:00\"\ndefault_run = \"4:30\"\n\
                 continuous_max = \"30:00\"\n\
                 [buttons]\ndouble_tap_ms = 400\nhold_delay_ms = 1500\n\
                 [displays]\nspeed_address = 0x3D\ntime_address = 0x3C\n",
            )
            .unwrap();
            assert!(c.pot_reversed);
            assert_eq!(
                (c.speed_step, c.speed_double_step, c.speed_triple_low),
                (25, 100, 200)
            );
            assert_eq!((c.time_step_ms, c.time_double_step_ms), (30_000, 120_000));
            assert_eq!(
                (c.default_run_ms, c.continuous_max_ms),
                (270_000, 1_800_000)
            );
            assert_eq!((c.double_tap_ms, c.hold_delay_ms), (400, 1500));
            assert_eq!(c.hold_repeat_ms, Config::DEFAULT.hold_repeat_ms);
            assert_eq!((c.speed_display_addr, c.time_display_addr), (0x3D, 0x3C));
        }

        #[test]
        fn rejects_typos_and_bad_types() {
            for bad in [
                "pot_reversd = true",
                "[speed]\nsteps = 1",
                "[speed]\nstep = 101",
                "[time]\nstep = \"1:5\"",
                "[time]\nstep = -1",
                "pot_reversed = 1",
                "speed = 1",
                "[displays]\nspeed_address = 300",
                "not toml",
            ] {
                assert!(Config::from_toml(bad).is_err(), "{bad:?}");
            }
        }

        #[test]
        fn shipped_file_parses_and_validates() {
            let text = include_str!("../../spin-config.toml");
            let c = Config::from_toml(text).unwrap();
            assert_eq!(c.validate(), Ok(()));
        }
    }
}
