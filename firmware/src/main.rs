//! Spin coater controller for a Seeed XIAO ESP32-C3.
//!
//! Wiring (XIAO pin = ESP32-C3 GPIO):
//! - D10 = GPIO10: ESC servo signal (50 Hz, 1000-2000 us pulses)
//! - A1  = GPIO3:  potentiometer wiper, pot ends on 3V3 and GND (optional)
//! - D4  = GPIO6:  I2C SDA to two SSD1306 128x64 OLEDs (optional): speed
//!   and time, at the addresses set in spin-config.toml
//! - D5  = GPIO7:  I2C SCL
//! - Buttons (optional), each to GND, internal pull-ups:
//!   D2 = GPIO4 stop, D3 = GPIO5 start/stop, D7 = GPIO20 speed +,
//!   D8 = GPIO8 speed -, D0 = GPIO2 run default time, D9 = GPIO9 time +,
//!   D6 = GPIO21 time -
//! - USB-C:        host commands and status (see `spin_logic` for both)
//!
//! The motor decisions (who controls it, ramp, timer, taps, arming) live in
//! the `spin-logic` crate; this file only moves values between it and
//! hardware. Settings come from spin-config.toml through `build.rs`.

#![no_std]
#![no_main]

use core::{cell::RefCell, fmt::Write as _};

use embedded_graphics::{
    mono_font::{
        ascii::{FONT_10X20, FONT_6X10},
        MonoTextStyle,
    },
    pixelcolor::BinaryColor,
    prelude::*,
    text::{Baseline, Text},
};
use embedded_hal_bus::i2c::RefCellDevice;
use esp_backtrace as _;
use esp_hal::{
    analog::adc::{Adc, AdcConfig, AdcPin, Attenuation},
    gpio::{DriveMode, Input, InputConfig, Pull},
    i2c::master::{Config as I2cConfig, I2c},
    ledc::{
        channel::{self, ChannelHW, ChannelIFace},
        timer::{self, TimerIFace},
        LSGlobalClkSource, Ledc, LowSpeed,
    },
    main,
    peripherals::{ADC1, GPIO3, IO_MUX},
    time::{Duration, Instant, Rate},
    timer::timg::{MwdtStage, TimerGroup},
    usb::usb_serial_jtag::UsbSerialJtag,
    Blocking,
};
use spin_logic::{
    duty_counts, parse_command, pot_from_raw, pulse_us, write_mmss, write_status, Button,
    ButtonInput, Command, Config, Controller, LineReader, Source, Status, TextBuf, FRAME_HZ,
    STATUS_LINE_MAX, USAGE,
};
use ssd1306::{mode::BufferedGraphicsMode, prelude::*, I2CDisplayInterface, Ssd1306};

esp_bootloader_esp_idf::esp_app_desc!();

include!(concat!(env!("OUT_DIR"), "/config.rs"));

/// Pot sampling and motor update period.
const TICK_MS: u64 = 10;
/// Status line period on USB.
const STATUS_MS: u64 = 100;
/// Redraw period of each OLED; a full redraw takes about 25 ms at 400 kHz.
/// The time display is drawn half a period after the speed display, so
/// the loop never blocks for both at once.
const OLED_MS: u64 = 200;
/// How often to look for an OLED that is missing or stopped answering.
const OLED_PROBE_MS: u64 = 2000;
/// ADC samples averaged per pot reading, to calm ADC noise.
const POT_SAMPLES: u32 = 16;
/// GPIO number of the pot input; must match the pin passed to the ADC.
const POT_GPIO: usize = 3;

/// Both OLEDs share the one I2C controller.
type Bus<'b, 'd> = RefCellDevice<'b, I2c<'d, Blocking>>;
type Display<'b, 'd> =
    Ssd1306<I2CInterface<Bus<'b, 'd>>, DisplaySize128x64, BufferedGraphicsMode<DisplaySize128x64>>;
type DrawResult = Result<(), display_interface::DisplayError>;

/// One OLED, probed at boot and again every `OLED_PROBE_MS` while absent.
struct Oled<'b, 'd> {
    display: Display<'b, 'd>,
    ok: bool,
    next_ms: u64,
}

impl<'b, 'd> Oled<'b, 'd> {
    fn new(bus: &'b RefCell<I2c<'d, Blocking>>, addr: u8, first_ms: u64) -> Self {
        let mut display = Ssd1306::new(
            I2CDisplayInterface::new_custom_address(RefCellDevice::new(bus), addr),
            DisplaySize128x64,
            DisplayRotation::Rotate0,
        )
        .into_buffered_graphics_mode();
        let ok = display.init().is_ok();
        Self {
            display,
            ok,
            next_ms: first_ms,
        }
    }

    /// Redraw with `draw` when due; a failed redraw marks the OLED absent.
    fn service(
        &mut self,
        now: u64,
        st: &Status,
        draw: fn(&mut Display<'b, 'd>, &Status) -> DrawResult,
    ) {
        if now < self.next_ms {
            return;
        }
        if !self.ok {
            self.ok = self.display.init().is_ok();
        }
        if self.ok {
            self.ok = draw(&mut self.display, st).is_ok();
        }
        self.next_ms = now + if self.ok { OLED_MS } else { OLED_PROBE_MS };
    }
}

/// A panic resets the chip so the ESC stops receiving pulses, instead of
/// halting with the last pulse width still running.
#[unsafe(no_mangle)]
fn custom_halt() -> ! {
    esp_hal::system::software_reset()
}

#[main]
fn main() -> ! {
    let p = esp_hal::init(esp_hal::Config::default());

    // Reset if the loop below ever stalls, for the same reason as above.
    let mut wdt = TimerGroup::new(p.TIMG0).wdt;
    wdt.set_timeout(MwdtStage::Stage0, Duration::from_millis(1000));
    wdt.enable();

    // ESC: LEDC timer at the servo frame rate, 14-bit duty.
    let mut ledc = Ledc::new(p.LEDC);
    ledc.set_global_slow_clock(LSGlobalClkSource::APBClk);
    let mut esc_timer = ledc.timer::<LowSpeed>(timer::Number::Timer0);
    esc_timer
        .configure(timer::config::Config {
            duty: timer::config::Duty::Duty14Bit,
            clock_source: timer::LSClockSource::APBClk,
            frequency: Rate::from_hz(FRAME_HZ),
        })
        .unwrap();
    let mut esc = ledc.channel(channel::Number::Channel0, p.GPIO10);
    esc.configure(channel::config::Config {
        timer: &esc_timer,
        duty_pct: 0,
        drive_mode: DriveMode::PushPull,
    })
    .unwrap();
    // Zero-throttle pulses from the start let the ESC arm.
    esc.set_duty_hw(duty_counts(pulse_us(0)));

    // Pot on ADC1. Enabling the ADC pin clears the pad pulls; turn the
    // internal pull-down back on so an unconnected input reads 0 instead
    // of floating.
    let mut adc_config = AdcConfig::new();
    let mut pot_pin = adc_config.enable_pin(p.GPIO3, Attenuation::_11dB);
    let mut adc = Adc::new(p.ADC1, adc_config);
    IO_MUX::regs()
        .gpio(POT_GPIO)
        .modify(|_, w| w.fun_wpd().set_bit());

    let i2c = I2c::new(
        p.I2C0,
        I2cConfig::default().with_frequency(Rate::from_khz(400)),
    )
    .unwrap()
    .with_sda(p.GPIO6)
    .with_scl(p.GPIO7);
    let bus = RefCell::new(i2c);
    let mut speed_oled = Oled::new(&bus, CONFIG.speed_display_addr, 0);
    let mut time_oled = Oled::new(&bus, CONFIG.time_display_addr, OLED_MS / 2);

    // Buttons, in `Button::ALL` order. Each switches its pin to GND; the
    // pull-up keeps an unfitted button reading released.
    let pull_up = InputConfig::default().with_pull(Pull::Up);
    let pins = [
        Input::new(p.GPIO4, pull_up),  // D2: stop
        Input::new(p.GPIO5, pull_up),  // D3: start/stop
        Input::new(p.GPIO20, pull_up), // D7: speed +
        Input::new(p.GPIO8, pull_up),  // D8: speed -
        Input::new(p.GPIO2, pull_up),  // D0: run default time
        Input::new(p.GPIO9, pull_up),  // D9: time + (also the XIAO's BOOT button)
        Input::new(p.GPIO21, pull_up), // D6: time -
    ];
    let mut buttons = [ButtonInput::new(); 7];

    let mut usb = UsbSerialJtag::new(p.USB_DEVICE);
    let mut reader = LineReader::new();
    let mut ctl = Controller::new(CONFIG);

    let mut next_tick = 0;
    let mut next_status = 0;

    loop {
        wdt.feed();
        let now = Instant::now().duration_since_epoch().as_millis();

        while let Ok(byte) = usb.read_byte() {
            let Some(line) = reader.push(byte) else {
                continue;
            };
            match parse_command(line) {
                Some(cmd) => {
                    ctl.command(cmd, now);
                    if cmd == Command::Status {
                        send_status(&mut usb, &ctl.status(), speed_oled.ok, time_oled.ok);
                    }
                }
                None => send(&mut usb, USAGE.as_bytes()),
            }
        }

        if now >= next_tick {
            next_tick = now + TICK_MS;
            for ((b, input), pin) in Button::ALL.iter().zip(&mut buttons).zip(&pins) {
                if let Some(press) = input.update(now, pin.is_low(), b.repeats(), &CONFIG) {
                    ctl.button(*b, press, now);
                }
            }
            let pot = pot_from_raw(read_pot(&mut adc, &mut pot_pin), CONFIG.pot_reversed);
            let out = ctl.update(now, pot);
            esc.set_duty_hw(duty_counts(pulse_us(out)));
        }

        if now >= next_status {
            next_status = now + STATUS_MS;
            send_status(&mut usb, &ctl.status(), speed_oled.ok, time_oled.ok);
        }

        let st = ctl.status();
        speed_oled.service(now, &st, draw_speed);
        time_oled.service(now, &st, draw_time);
    }
}

/// Averaged raw 12-bit reading of the pot.
fn read_pot<'d>(
    adc: &mut Adc<'d, ADC1<'d>, Blocking>,
    pin: &mut AdcPin<GPIO3<'d>, ADC1<'d>>,
) -> u16 {
    let mut sum = 0u32;
    for _ in 0..POT_SAMPLES {
        sum += nb::block!(adc.read_oneshot(pin)).unwrap_or(0) as u32;
    }
    (sum / POT_SAMPLES) as u16
}

/// Write bytes without blocking. The USB FIFO stays full while no host is
/// reading, and the blocking `write` would then hang forever, so whatever
/// does not fit is dropped.
fn send(usb: &mut UsbSerialJtag<'_, Blocking>, bytes: &[u8]) {
    for &b in bytes {
        if usb.write_byte_nb(b).is_err() {
            break;
        }
    }
    let _ = usb.flush_tx_nb();
}

fn send_status(usb: &mut UsbSerialJtag<'_, Blocking>, st: &Status, oled: bool, oled2: bool) {
    let mut line = TextBuf::<STATUS_LINE_MAX>::new();
    if write_status(&mut line, st, oled, oled2).is_ok() {
        send(usb, line.as_bytes());
    }
}

/// Draw a small line of text with its top at `y`.
fn small(d: &mut Display<'_, '_>, text: &str, y: i32) -> DrawResult {
    let style = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);
    Text::with_baseline(text, Point::new(0, y), style, Baseline::Top).draw(d)?;
    Ok(())
}

/// Draw a large line of text with its top at `y`.
fn big(d: &mut Display<'_, '_>, text: &str, y: i32) -> DrawResult {
    let style = MonoTextStyle::new(&FONT_10X20, BinaryColor::On);
    Text::with_baseline(text, Point::new(0, y), style, Baseline::Top).draw(d)?;
    Ok(())
}

/// Redraw the speed OLED:
///
/// ```text
/// RUNNING              <- or "STOPPED", "STOPPED, knob to 0", "USB control"
/// 42.5 %               <- throttle sent to the ESC, large
/// set 50.0%  1425us    <- target before the ramp, pulse width
/// pot 12.3%
/// ```
fn draw_speed(d: &mut Display<'_, '_>, st: &Status) -> DrawResult {
    let mut text = TextBuf::<24>::new();
    d.clear_buffer();

    let head = match (st.source, st.running, st.pot_armed) {
        (Source::Usb, _, _) => "USB control",
        (Source::Local, true, _) => "RUNNING",
        (Source::Local, false, true) => "STOPPED",
        (Source::Local, false, false) => "STOPPED, knob to 0",
    };
    small(d, head, 0)?;

    let _ = write!(text, "{}.{} %", st.out / 10, st.out % 10);
    big(d, text.as_str(), 14)?;

    // While stopped, show the speed the next run will use.
    let set = if st.source == Source::Local {
        st.set
    } else {
        st.target
    };
    text.clear();
    let _ = write!(
        text,
        "set {}.{}%  {}us",
        set / 10,
        set % 10,
        pulse_us(st.out)
    );
    small(d, text.as_str(), 40)?;

    text.clear();
    let _ = write!(text, "pot {}.{}%", st.pot / 10, st.pot % 10);
    small(d, text.as_str(), 52)?;

    d.flush()
}

/// Redraw the time OLED:
///
/// ```text
/// TIME LEFT            <- or "NO TIME SET", "STOPPED", "USB control"
/// 4:32                 <- time left, or the next run's time, large
/// timed run            <- what the number means
/// ```
fn draw_time(d: &mut Display<'_, '_>, st: &Status) -> DrawResult {
    let mut text = TextBuf::<24>::new();
    let mut cap = TextBuf::<24>::new();
    let _ = write!(cap, "safety stop ");
    let _ = write_mmss(&mut cap, CONFIG.continuous_max_ms);
    d.clear_buffer();

    let (head, time, note) = match st.source {
        Source::Usb => ("USB control", None, "timer on the page"),
        Source::Local if st.running && st.timed => ("TIME LEFT", Some(st.left_ms), "timed run"),
        Source::Local if st.running => ("NO TIME SET", Some(st.left_ms), "left to the cap"),
        Source::Local if st.preset_ms > 0 => ("STOPPED", Some(st.preset_ms), "next run's time"),
        Source::Local => ("STOPPED", None, "no time set"),
    };
    small(d, head, 0)?;
    match time {
        Some(ms) => {
            let _ = write_mmss(&mut text, ms);
        }
        None => {
            let _ = write!(text, "--:--");
        }
    }
    big(d, text.as_str(), 14)?;
    small(d, note, 40)?;
    // Runs with no time set stop at the cap; say when.
    let capped = if st.running {
        !st.timed
    } else {
        st.preset_ms == 0
    };
    if st.source == Source::Local && capped {
        small(d, cap.as_str(), 52)?;
    }

    d.flush()
}
