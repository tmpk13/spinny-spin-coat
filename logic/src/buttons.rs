//! Push buttons: debouncing, double and triple taps, hold-to-repeat.

use crate::Config;

/// A raw reading must hold this long before it counts as a press or
/// release. Contact bounce on small tactile switches lasts a few ms.
pub const DEBOUNCE_MS: u64 = 20;

/// The seven buttons, in the order the firmware reads their pins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    /// Stops the motor if it runs.
    Stop,
    /// Starts the motor if it is stopped, stops it if it runs.
    StartStop,
    SpeedUp,
    SpeedDown,
    /// Runs for the default time.
    RunDefault,
    TimeUp,
    TimeDown,
}

impl Button {
    pub const ALL: [Button; 7] = [
        Button::Stop,
        Button::StartStop,
        Button::SpeedUp,
        Button::SpeedDown,
        Button::RunDefault,
        Button::TimeUp,
        Button::TimeDown,
    ];

    /// Whether holding the button repeats its action.
    pub fn repeats(self) -> bool {
        matches!(
            self,
            Button::SpeedUp | Button::SpeedDown | Button::TimeUp | Button::TimeDown
        )
    }
}

/// What a button did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    /// Pressed. The count is 1 for a single tap, 2 for the second press of
    /// a double tap, 3 for a triple tap and so on.
    Tap(u8),
    /// Still held: repeat the button's large step.
    Repeat,
}

/// Turns one button's raw readings, sampled every few ms, into presses.
#[derive(Debug, Clone, Copy)]
pub struct ButtonInput {
    /// Debounced state.
    pressed: bool,
    /// When the raw reading started to differ from `pressed`.
    differs_since: Option<u64>,
    /// When the current (or last) press began.
    pressed_at: u64,
    /// Presses so far in the current tap chain; 0 before the first press.
    taps: u8,
    /// When the held button next repeats.
    next_repeat: Option<u64>,
}

impl Default for ButtonInput {
    fn default() -> Self {
        Self::new()
    }
}

impl ButtonInput {
    /// Starts out as pressed: a button already held at power-up (or a
    /// shorted one) does nothing until it has been released once.
    pub const fn new() -> Self {
        Self {
            pressed: true,
            differs_since: None,
            pressed_at: 0,
            taps: 0,
            next_repeat: None,
        }
    }

    /// Feed the raw reading at `now_ms`; returns what happened, if anything.
    /// `repeats` enables hold-to-repeat for this button.
    pub fn update(
        &mut self,
        now_ms: u64,
        raw_pressed: bool,
        repeats: bool,
        cfg: &Config,
    ) -> Option<Press> {
        if raw_pressed == self.pressed {
            self.differs_since = None;
        } else {
            let since = *self.differs_since.get_or_insert(now_ms);
            if now_ms - since >= DEBOUNCE_MS {
                self.differs_since = None;
                self.pressed = raw_pressed;
                return if raw_pressed {
                    Some(self.press(now_ms, repeats, cfg))
                } else {
                    self.release()
                };
            }
        }
        let due = self.next_repeat.filter(|&t| self.pressed && now_ms >= t)?;
        let held = due - self.pressed_at;
        let period = if held >= cfg.hold_faster_after_ms {
            cfg.hold_faster_repeat_ms
        } else if held >= cfg.hold_fast_after_ms {
            cfg.hold_fast_repeat_ms
        } else {
            cfg.hold_repeat_ms
        };
        // Step from the scheduled time, not `now`, so a late call does not
        // stretch the rhythm.
        self.next_repeat = Some(due + period);
        Some(Press::Repeat)
    }

    fn press(&mut self, now_ms: u64, repeats: bool, cfg: &Config) -> Press {
        let chained = self.taps > 0 && now_ms - self.pressed_at < cfg.double_tap_ms;
        self.taps = if chained {
            self.taps.saturating_add(1)
        } else {
            1
        };
        self.pressed_at = now_ms;
        self.next_repeat = repeats.then_some(now_ms + cfg.hold_delay_ms);
        Press::Tap(self.taps)
    }

    fn release(&mut self) -> Option<Press> {
        self.next_repeat = None;
        None
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    const CFG: Config = Config::DEFAULT;

    /// Sample every 10 ms from `t0` to `t1` (exclusive) with the button
    /// `down`; returns each press with its time.
    fn hold(b: &mut ButtonInput, t0: u64, t1: u64, down: bool) -> Vec<(u64, Press)> {
        (t0..t1)
            .step_by(10)
            .filter_map(|t| b.update(t, down, true, &CFG).map(|p| (t, p)))
            .collect()
    }

    /// A button released for the first 100 ms, as after power-up.
    fn idle() -> ButtonInput {
        let mut b = ButtonInput::new();
        assert!(hold(&mut b, 0, 100, false).is_empty());
        b
    }

    #[test]
    fn button_held_at_power_up_is_ignored() {
        let mut b = ButtonInput::new();
        assert!(hold(&mut b, 0, 5000, true).is_empty());
        assert!(hold(&mut b, 5000, 5100, false).is_empty());
        assert_eq!(hold(&mut b, 5100, 5200, true), [(5120, Press::Tap(1))]);
    }

    #[test]
    fn bounce_is_filtered() {
        let mut b = idle();
        // 10 ms blips never last the debounce time.
        for t in (100..300).step_by(20) {
            assert_eq!(b.update(t, true, true, &CFG), None);
            assert_eq!(b.update(t + 10, false, true, &CFG), None);
        }
        assert_eq!(hold(&mut b, 300, 400, true), [(320, Press::Tap(1))]);
    }

    #[test]
    fn taps_chain_within_the_window() {
        let mut b = idle();
        let mut got = Vec::new();
        // Presses 500 ms apart chain; then a 700 ms gap starts over.
        for start in [100, 600, 1100, 1800] {
            got.extend(hold(&mut b, start, start + 100, true));
            hold(&mut b, start + 100, start + 200, false);
        }
        assert_eq!(
            got,
            [
                (120, Press::Tap(1)),
                (620, Press::Tap(2)),
                (1120, Press::Tap(3)),
                (1820, Press::Tap(1)),
            ]
        );
    }

    #[test]
    fn hold_repeats_and_speeds_up() {
        let mut b = idle();
        let got = hold(&mut b, 100, 100 + 20_000, true);
        let pressed = 120;
        assert_eq!(got[0], (pressed, Press::Tap(1)));
        let repeats: Vec<u64> = got[1..]
            .iter()
            .map(|&(t, p)| {
                assert_eq!(p, Press::Repeat);
                t - pressed
            })
            .collect();
        let mut want = std::vec![2000, 3000, 4000, 5000];
        want.extend((6000..16_000).step_by(500));
        want.extend((16_000..20_000 - 20).step_by(250));
        assert_eq!(repeats, want);
    }

    #[test]
    fn release_stops_repeating() {
        let mut b = idle();
        assert_eq!(hold(&mut b, 100, 2500, true).len(), 2);
        assert!(hold(&mut b, 2500, 5000, false).is_empty());
        // A later press is a new single tap, with a fresh hold delay.
        let got = hold(&mut b, 5000, 6500, true);
        assert_eq!(got, [(5020, Press::Tap(1))]);
    }

    #[test]
    fn non_repeating_button_never_repeats() {
        let mut b = ButtonInput::new();
        for t in (0..100).step_by(10) {
            b.update(t, false, false, &CFG);
        }
        let got: Vec<_> = (100..10_000)
            .step_by(10)
            .filter_map(|t| b.update(t, true, false, &CFG))
            .collect();
        assert_eq!(got, [Press::Tap(1)]);
    }
}
