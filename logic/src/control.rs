//! Who drives the motor, at what speed and for how long.
//!
//! Two sources can command the motor:
//! - local controls: the pot and the buttons (the default at boot), and
//! - the USB host, which takes control with any command.
//!
//! Local controls keep a speed setpoint, a run/stop state and a timer.
//! Using a local control takes control back from the host.
//!
//! - The pot and the speed buttons share the setpoint. A speed button
//!   steps it from its current value; turning the knob snaps it to the knob.
//! - Start/stop and the default-time button start a run. So does the knob,
//!   once armed, when turned up from zero, so a pot alone still works.
//! - A run with a time set stops when it runs out. A run with no time set
//!   stops after `continuous_max_ms`, as a safety cap.
//!
//! Safety rules:
//! - The knob must be turned down to near zero before it may start the
//!   motor ("arming"): at boot, and after every stop, so a knob left up
//!   never starts the motor by surprise.
//! - While the host holds control it must keep talking; after
//!   `USB_TIMEOUT_MS` of silence control returns to the local controls,
//!   stopped.
//! - Output rises at most `RAMP_UP_PER_S` but drops at once.

use crate::{Button, Command, Config, Press, FULL, MAX_TIME_MS};

/// Fastest allowed rise of the output, in permille per second (0 to full
/// in one second). Decreases are not limited.
pub const RAMP_UP_PER_S: u64 = 1000;

/// While the host holds control it must send a command at least this often.
pub const USB_TIMEOUT_MS: u64 = 2000;

/// The pot arms once it reads at or below this, in permille. While the
/// knob sets the speed, turning it this low stops the motor.
pub const POT_ARM_MAX: u16 = 20;

/// The knob counts as turned once it moves this far (permille) from where
/// it was when another control last set the speed. Well above the noise of
/// a 16-sample ADC average.
pub const POT_MOVE: u16 = 20;

/// Who is commanding the motor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Local,
    Usb,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Source::Local => "local",
            Source::Usb => "usb",
        }
    }
}

/// Snapshot of the controller, for the status line and the displays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    pub source: Source,
    /// Throttle the active source asks for, before the ramp.
    pub target: u16,
    /// Throttle actually sent to the ESC.
    pub out: u16,
    /// Latest pot reading.
    pub pot: u16,
    /// Whether the knob has been zeroed and may start the motor.
    pub pot_armed: bool,
    /// Local speed setpoint, also kept while stopped.
    pub set: u16,
    /// A local run is on.
    pub running: bool,
    /// The local run has a time set (otherwise it stops at the safety cap).
    pub timed: bool,
    /// Time left in the local run, ms.
    pub left_ms: u64,
    /// Time the next local run will have; 0 means none (runs to the cap).
    pub preset_ms: u64,
}

/// Decides the throttle from the local controls, the host and the clock.
pub struct Controller {
    cfg: Config,
    source: Source,
    usb_set: u16,
    last_usb_ms: u64,
    set: u16,
    running: bool,
    timed: bool,
    run_end_ms: u64,
    preset_ms: u64,
    pot: u16,
    pot_seen: bool,
    pot_armed: bool,
    /// The knob set the speed last and the setpoint follows it.
    pot_live: bool,
    /// Knob reading when another control last set the speed.
    pot_ref: u16,
    /// Setpoint before the first tap of the current speed tap chain.
    speed_base: u16,
    /// Time already added (signed, ms) by the current time tap chain.
    time_chain_ms: i64,
    out: u16,
    now_ms: u64,
    last_update_ms: u64,
}

impl Controller {
    pub const fn new(cfg: Config) -> Self {
        Self {
            cfg,
            source: Source::Local,
            usb_set: 0,
            last_usb_ms: 0,
            set: 0,
            running: false,
            timed: false,
            run_end_ms: 0,
            preset_ms: 0,
            pot: 0,
            pot_seen: false,
            pot_armed: false,
            pot_live: false,
            pot_ref: 0,
            speed_base: 0,
            time_chain_ms: 0,
            out: 0,
            now_ms: 0,
            last_update_ms: 0,
        }
    }

    /// Apply a host command received at `now_ms`.
    pub fn command(&mut self, cmd: Command, now_ms: u64) {
        self.now_ms = self.now_ms.max(now_ms);
        self.last_usb_ms = now_ms;
        match cmd {
            Command::Throttle(v) => self.take_usb(v.min(FULL)),
            Command::Stop => self.take_usb(0),
            Command::Pot => self.release_usb(),
            Command::Status => {}
        }
    }

    fn take_usb(&mut self, set: u16) {
        self.source = Source::Usb;
        self.usb_set = set;
        self.running = false;
        self.pot_live = false;
        self.pot_ref = self.pot;
    }

    fn release_usb(&mut self) {
        if self.source == Source::Usb {
            self.source = Source::Local;
            self.usb_set = 0;
            self.stop();
            self.pot_ref = self.pot;
        }
    }

    /// A local control was used while the host had control: carry on at
    /// the host's speed if the motor was running, with no time set.
    fn claim(&mut self) {
        if self.source != Source::Usb {
            return;
        }
        self.source = Source::Local;
        if self.usb_set > 0 {
            self.set = self.usb_set;
            self.start_for(0);
        }
        self.usb_set = 0;
        self.pot_live = false;
        self.pot_ref = self.pot;
    }

    /// Start a run with the given time; 0 means none (runs to the cap).
    fn start_for(&mut self, ms: u64) {
        self.running = true;
        self.timed = ms > 0;
        let len = if self.timed {
            ms
        } else {
            self.cfg.continuous_max_ms
        };
        self.run_end_ms = self.now_ms + len;
    }

    fn stop(&mut self) {
        self.running = false;
        self.pot_armed = false;
    }

    /// Apply a button press at `now_ms`.
    pub fn button(&mut self, b: Button, press: Press, now_ms: u64) {
        self.now_ms = self.now_ms.max(now_ms);
        self.claim();
        let tap = matches!(press, Press::Tap(_));
        match b {
            Button::Stop if tap => self.stop(),
            Button::StartStop if tap => {
                if self.running {
                    self.stop();
                } else if self.set > 0 {
                    self.start_for(self.preset_ms);
                }
            }
            Button::RunDefault if tap && self.set > 0 => {
                if self.running {
                    self.timed = true;
                    self.run_end_ms = self.now_ms + self.cfg.default_run_ms;
                } else {
                    self.start_for(self.cfg.default_run_ms);
                }
            }
            Button::SpeedUp => self.speed(true, press),
            Button::SpeedDown => self.speed(false, press),
            Button::TimeUp => self.time(true, press),
            Button::TimeDown => self.time(false, press),
            _ => {}
        }
    }

    fn speed(&mut self, up: bool, press: Press) {
        self.pot_live = false;
        self.pot_ref = self.pot;
        let step = |from: u16, by: u16| {
            if up {
                from.saturating_add(by).min(FULL)
            } else {
                from.saturating_sub(by)
            }
        };
        let c = &self.cfg;
        self.set = match press {
            Press::Tap(1) => {
                self.speed_base = self.set;
                step(self.set, c.speed_step)
            }
            // The double tap replaces the single tap's step.
            Press::Tap(2) => step(self.speed_base, c.speed_double_step),
            Press::Tap(_) if up => FULL,
            Press::Tap(_) => c.speed_triple_low,
            Press::Repeat => step(self.set, c.speed_double_step),
        };
        if self.running && self.set == 0 {
            self.stop();
        }
    }

    fn time(&mut self, up: bool, press: Press) {
        let c = &self.cfg;
        let sign = if up { 1 } else { -1 };
        let delta = match press {
            Press::Tap(1) => {
                self.time_chain_ms = 0;
                sign * c.time_step_ms as i64
            }
            // A double tap replaces the single tap's step; each further
            // tap adds another large step.
            Press::Tap(n) => {
                sign * c.time_double_step_ms as i64 * (n as i64 - 1) - self.time_chain_ms
            }
            Press::Repeat => {
                self.time_chain_ms = 0;
                sign * c.time_double_step_ms as i64
            }
        };
        let now = self.now_ms;
        let old = if self.running {
            self.run_end_ms.saturating_sub(now)
        } else {
            self.preset_ms
        };
        let new = (old as i64 + delta).clamp(0, MAX_TIME_MS as i64) as u64;
        if !matches!(press, Press::Repeat) {
            self.time_chain_ms += new as i64 - old as i64;
        }
        if self.running {
            // Running out of time ends the run on the next update.
            self.timed = true;
            self.run_end_ms = now + new;
        } else {
            self.preset_ms = new;
        }
    }

    /// Advance to `now_ms` with the latest pot reading (permille) and
    /// return the throttle to send to the ESC.
    pub fn update(&mut self, now_ms: u64, pot: u16) -> u16 {
        self.now_ms = self.now_ms.max(now_ms);
        let pot = pot.min(FULL);
        self.pot = pot;
        if !self.pot_seen {
            // Start from the knob's position, without starting the motor.
            self.pot_seen = true;
            self.pot_ref = pot;
            self.set = pot;
        }
        if self.source == Source::Usb && now_ms.saturating_sub(self.last_usb_ms) > USB_TIMEOUT_MS {
            self.release_usb();
        }
        if self.running && self.source == Source::Local && now_ms >= self.run_end_ms {
            self.stop();
        }
        if self.source == Source::Local && pot <= POT_ARM_MAX {
            self.pot_armed = true;
        }
        self.follow_knob();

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

    fn follow_knob(&mut self) {
        let pot = self.pot;
        if !self.pot_live && pot.abs_diff(self.pot_ref) <= POT_MOVE {
            return;
        }
        self.claim();
        self.pot_live = true;
        if self.set != pot {
            self.set = pot;
            self.speed_base = pot;
        }
        if pot <= POT_ARM_MAX {
            if self.running {
                self.stop();
            }
        } else if !self.running && self.pot_armed {
            self.start_for(self.preset_ms);
        }
    }

    /// Throttle the active source asks for, before the ramp.
    pub fn target(&self) -> u16 {
        match self.source {
            Source::Usb => self.usb_set,
            Source::Local if self.running => self.set,
            Source::Local => 0,
        }
    }

    pub fn status(&self) -> Status {
        let running = self.running && self.source == Source::Local;
        Status {
            source: self.source,
            target: self.target(),
            out: self.out,
            pot: self.pot,
            pot_armed: self.pot_armed,
            set: self.set,
            running,
            timed: running && self.timed,
            left_ms: if running {
                self.run_end_ms.saturating_sub(self.now_ms)
            } else {
                0
            },
            preset_ms: self.preset_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CFG: Config = Config::DEFAULT;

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

    /// Controller with the knob at zero (armed) and no pot movement since.
    fn armed() -> Controller {
        let mut c = Controller::new(CFG);
        run(&mut c, 0, 100, 0);
        c
    }

    fn tap(c: &mut Controller, b: Button, n: u8, t: u64) {
        c.button(b, Press::Tap(n), t);
    }

    #[test]
    fn knob_must_be_zeroed_before_it_starts() {
        let mut c = Controller::new(CFG);
        // Knob left at 60 % at power-up: motor stays off.
        assert_eq!(run(&mut c, 0, 3000, 600), 0);
        assert!(!c.status().pot_armed);
        // Turning it further only moves the setpoint.
        assert_eq!(run(&mut c, 3010, 4000, 700), 0);
        assert_eq!(c.status().set, 700);
        // Zero it, then turn it up: now it drives.
        run(&mut c, 4010, 4100, 0);
        assert!(c.status().pot_armed);
        assert_eq!(run(&mut c, 4110, 6000, 600), 600);
        // Back to zero stops; up again starts.
        assert_eq!(run(&mut c, 6010, 6100, 10), 0);
        assert!(!c.status().running);
        assert_eq!(run(&mut c, 6110, 8000, 400), 400);
    }

    #[test]
    fn output_ramps_up_and_drops_at_once() {
        let mut c = Controller::new(CFG);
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
        let mut c = armed();
        assert_eq!(run(&mut c, 110, 2000, 300), 300);
        c.command(Command::Throttle(500), 2000);
        assert_eq!(c.status().source, Source::Usb);
        assert_eq!(run(&mut c, 2010, 2500, 300), 500);
        // Host hands back: stopped, and the knob is still at 30 %, so it
        // must be zeroed before it starts the motor.
        c.command(Command::Pot, 2500);
        assert_eq!(c.status().source, Source::Local);
        assert_eq!(run(&mut c, 2510, 3000, 300), 0);
        run(&mut c, 3010, 3100, 0);
        assert_eq!(run(&mut c, 3110, 4000, 300), 300);
    }

    #[test]
    fn silent_host_times_out_to_stopped() {
        let mut c = Controller::new(CFG);
        c.command(Command::Throttle(500), 0);
        for k in 1..5u64 {
            run(&mut c, k * 1000 - 990, k * 1000, 800);
            c.command(Command::Status, k * 1000);
        }
        assert_eq!(c.status().source, Source::Usb);
        assert_eq!(c.update(4000 + USB_TIMEOUT_MS, 800), 500);
        assert_eq!(c.update(4000 + USB_TIMEOUT_MS + 10, 800), 0);
        assert_eq!(c.status().source, Source::Local);
        assert!(!c.status().pot_armed);
    }

    #[test]
    fn start_stop_toggles_and_stop_stops() {
        let mut c = armed();
        // Speed 0: start does nothing.
        tap(&mut c, Button::StartStop, 1, 200);
        assert!(!c.status().running);
        tap(&mut c, Button::SpeedUp, 3, 300);
        tap(&mut c, Button::StartStop, 1, 1000);
        assert_eq!(run(&mut c, 1000, 3000, 0), 1000);
        tap(&mut c, Button::StartStop, 1, 3000);
        assert_eq!(run(&mut c, 3000, 3100, 0), 0);
        tap(&mut c, Button::StartStop, 1, 4000);
        assert!(c.status().running);
        tap(&mut c, Button::Stop, 1, 5000);
        assert!(!c.status().running);
        // Stop on a stopped motor stays stopped.
        tap(&mut c, Button::Stop, 1, 6000);
        assert!(!c.status().running);
    }

    #[test]
    fn speed_taps() {
        let mut c = armed();
        let b = Button::SpeedUp;
        tap(&mut c, b, 1, 200);
        assert_eq!(c.status().set, 10);
        // Double tap: 5 % from where the chain started, not 6 %.
        tap(&mut c, b, 2, 400);
        assert_eq!(c.status().set, 50);
        tap(&mut c, b, 3, 600);
        assert_eq!(c.status().set, FULL);
        tap(&mut c, Button::SpeedDown, 1, 2000);
        assert_eq!(c.status().set, 990);
        tap(&mut c, Button::SpeedDown, 2, 2200);
        assert_eq!(c.status().set, 950);
        tap(&mut c, Button::SpeedDown, 3, 2400);
        assert_eq!(c.status().set, 100);
        c.button(Button::SpeedDown, Press::Repeat, 5000);
        assert_eq!(c.status().set, 50);
        c.button(Button::SpeedUp, Press::Repeat, 6000);
        assert_eq!(c.status().set, 100);
        // Speed buttons alone never start the motor.
        assert!(!c.status().running);
    }

    #[test]
    fn speed_down_to_zero_stops_the_run() {
        let mut c = armed();
        tap(&mut c, Button::SpeedUp, 1, 200);
        tap(&mut c, Button::StartStop, 1, 1000);
        assert!(c.status().running);
        tap(&mut c, Button::SpeedDown, 1, 2000);
        assert!(!c.status().running);
    }

    #[test]
    fn knob_snaps_after_buttons() {
        let mut c = armed();
        tap(&mut c, Button::SpeedUp, 3, 200);
        tap(&mut c, Button::StartStop, 1, 300);
        // Knob still at 0: no movement, buttons keep the speed.
        assert_eq!(run(&mut c, 300, 2000, 0), 1000);
        // Knob turned: snaps to it.
        assert_eq!(run(&mut c, 2010, 3000, 300), 300);
        // Buttons step from the knob's value.
        tap(&mut c, Button::SpeedUp, 1, 3000);
        assert_eq!(run(&mut c, 3010, 3100, 300), 310);
        // The knob only takes over again once it moves past POT_MOVE.
        assert_eq!(run(&mut c, 3110, 3200, 300 + POT_MOVE), 310);
        assert_eq!(
            run(&mut c, 3210, 3300, 300 + POT_MOVE + 1),
            300 + POT_MOVE + 1
        );
    }

    #[test]
    fn local_controls_take_over_from_the_host() {
        let mut c = armed();
        c.command(Command::Throttle(400), 200);
        run(&mut c, 200, 1500, 0);
        tap(&mut c, Button::SpeedUp, 1, 1500);
        let st = c.status();
        assert_eq!(
            (st.source, st.running, st.timed, st.set),
            (Source::Local, true, false, 410)
        );
        // Stop under host control stops.
        c.command(Command::Throttle(400), 2000);
        tap(&mut c, Button::Stop, 1, 2100);
        assert_eq!(run(&mut c, 2100, 2200, 0), 0);
        assert_eq!(c.status().source, Source::Local);
        // A turned knob takes over too.
        c.command(Command::Throttle(400), 3000);
        assert_eq!(run(&mut c, 3000, 4000, 600), 600);
        assert_eq!(c.status().source, Source::Local);
    }

    #[test]
    fn continuous_run_stops_at_the_cap() {
        let mut c = armed();
        tap(&mut c, Button::SpeedUp, 1, 100);
        tap(&mut c, Button::StartStop, 1, 1000);
        let st = c.status();
        assert!(st.running && !st.timed);
        assert_eq!(st.left_ms, CFG.continuous_max_ms);
        let end = 1000 + CFG.continuous_max_ms;
        assert!(c.update(end - 10, 0) > 0);
        assert_eq!(c.update(end, 0), 0);
        assert!(!c.status().running);
    }

    #[test]
    fn default_time_button_runs_a_timed_run() {
        let mut c = armed();
        tap(&mut c, Button::SpeedUp, 1, 100);
        tap(&mut c, Button::RunDefault, 1, 1000);
        let st = c.status();
        assert!(st.running && st.timed);
        assert_eq!(st.left_ms, CFG.default_run_ms);
        let end = 1000 + CFG.default_run_ms;
        // Pressed again mid-run: back to the full default time.
        c.update(end - 1000, 0);
        tap(&mut c, Button::RunDefault, 1, end - 1000);
        assert_eq!(c.status().left_ms, CFG.default_run_ms);
        assert_eq!(c.update(end - 1000 + CFG.default_run_ms, 0), 0);
    }

    #[test]
    fn time_buttons_set_the_preset_while_stopped() {
        let mut c = armed();
        let up = Button::TimeUp;
        tap(&mut c, up, 1, 100);
        assert_eq!(c.status().preset_ms, 15_000);
        // Double tap: 60 s replaces the 15 s; a third tap adds 60 s more.
        tap(&mut c, up, 2, 300);
        assert_eq!(c.status().preset_ms, 60_000);
        tap(&mut c, up, 3, 500);
        assert_eq!(c.status().preset_ms, 120_000);
        c.button(up, Press::Repeat, 3000);
        assert_eq!(c.status().preset_ms, 180_000);
        tap(&mut c, Button::TimeDown, 1, 5000);
        assert_eq!(c.status().preset_ms, 165_000);
        tap(&mut c, Button::TimeDown, 2, 5200);
        assert_eq!(c.status().preset_ms, 120_000);
        // Down to zero: no time set.
        for k in 0..5 {
            c.button(Button::TimeDown, Press::Repeat, 6000 + k * 1000);
        }
        assert_eq!(c.status().preset_ms, 0);
        // A double tap down from 0:15 clamps at zero.
        tap(&mut c, up, 1, 20_000);
        tap(&mut c, Button::TimeDown, 1, 21_000);
        tap(&mut c, Button::TimeDown, 2, 21_200);
        assert_eq!(c.status().preset_ms, 0);
        // Start uses the preset.
        tap(&mut c, up, 1, 30_000);
        tap(&mut c, Button::SpeedUp, 1, 31_000);
        tap(&mut c, Button::StartStop, 1, 32_000);
        let st = c.status();
        assert!(st.timed);
        assert_eq!(st.left_ms, 15_000);
    }

    #[test]
    fn time_buttons_adjust_a_running_run() {
        let mut c = armed();
        tap(&mut c, Button::SpeedUp, 1, 100);
        tap(&mut c, Button::StartStop, 1, 1000);
        // Continuous: the buttons adjust the time left on the cap.
        c.update(11_000, 0);
        tap(&mut c, Button::TimeUp, 1, 11_000);
        let st = c.status();
        assert!(st.timed);
        assert_eq!(st.left_ms, CFG.continuous_max_ms - 10_000 + 15_000);
        // Preset untouched.
        assert_eq!(st.preset_ms, 0);
        // Taking all the time away ends the run.
        c.update(12_000, 0);
        let left = c.status().left_ms;
        for k in 0..(left / 60_000 + 1) {
            c.button(Button::TimeDown, Press::Repeat, 12_000 + k);
        }
        assert_eq!(c.update(12_100, 0), 0);
        assert!(!c.status().running);
    }

    #[test]
    fn timer_end_disarms_the_knob() {
        let mut c = armed();
        // Knob turned up starts a run with the preset time.
        tap(&mut c, Button::TimeUp, 1, 100);
        assert_eq!(run(&mut c, 200, 1000, 500), 500);
        assert!(c.status().timed);
        assert_eq!(run(&mut c, 1010, 200 + 15_000, 500), 0);
        // Knob still up: stays stopped until zeroed.
        assert_eq!(run(&mut c, 15_210, 17_000, 500), 0);
        assert!(!c.status().pot_armed);
    }
}
