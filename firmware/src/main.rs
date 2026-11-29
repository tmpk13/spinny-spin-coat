//! Spin coater controller for a Seeed XIAO ESP32-C3.
//!
//! Wiring (XIAO pin = ESP32-C3 GPIO):
//! - D10 = GPIO10: ESC servo signal (50 Hz, 1000-2000 us pulses)
//! - A1  = GPIO3:  potentiometer wiper, pot ends on 3V3 and GND (optional)
//! - D4  = GPIO6:  I2C SDA to an SSD1306 128x64 OLED at 0x3C (optional)
//! - D5  = GPIO7:  I2C SCL
//! - USB-C:        host commands and status (see `spin_logic` for both)
//!
//! The motor decisions (who controls it, ramp, timeouts, arming) live in the
//! `spin-logic` crate; this file only moves values between it and hardware.

#![no_std]
#![no_main]

use core::fmt::Write as _;

use embedded_graphics::{
    mono_font::{
        ascii::{FONT_10X20, FONT_6X10},
        MonoTextStyle,
    },
    pixelcolor::BinaryColor,
    prelude::*,
    text::{Baseline, Text},
};
use esp_backtrace as _;
use esp_hal::{
    analog::adc::{Adc, AdcConfig, AdcPin, Attenuation},
    gpio::DriveMode,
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
    duty_counts, parse_command, pot_from_raw, pulse_us, write_status, Command, Controller,
    LineReader, Source, Status, TextBuf, FRAME_HZ, USAGE,
};
use ssd1306::{mode::BufferedGraphicsMode, prelude::*, I2CDisplayInterface, Ssd1306};

esp_bootloader_esp_idf::esp_app_desc!();

/// Pot sampling and motor update period.
const TICK_MS: u64 = 10;
/// Status line period on USB.
const STATUS_MS: u64 = 100;
/// OLED redraw period; a full redraw takes about 25 ms at 400 kHz.
const OLED_MS: u64 = 200;
/// How often to look for an OLED that is missing or stopped answering.
const OLED_PROBE_MS: u64 = 2000;
/// ADC samples averaged per pot reading, to calm ADC noise.
const POT_SAMPLES: u32 = 16;
/// GPIO number of the pot input; must match the pin passed to the ADC.
const POT_GPIO: usize = 3;
/// Whether the pot's voltage falls as the knob turns up (its 3V3 and GND
/// ends swapped). Set by building with the `pot-reversed` feature.
const POT_REVERSED: bool = cfg!(feature = "pot-reversed");

type Display<'d> = Ssd1306<
    I2CInterface<I2c<'d, Blocking>>,
    DisplaySize128x64,
    BufferedGraphicsMode<DisplaySize128x64>,
>;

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

    let i2c = I2c::new(p.I2C0, I2cConfig::default().with_frequency(Rate::from_khz(400)))
        .unwrap()
        .with_sda(p.GPIO6)
        .with_scl(p.GPIO7);
    let mut display: Display = Ssd1306::new(
        I2CDisplayInterface::new(i2c),
        DisplaySize128x64,
        DisplayRotation::Rotate0,
    )
    .into_buffered_graphics_mode();
    let mut oled_ok = display.init().is_ok();

    let mut usb = UsbSerialJtag::new(p.USB_DEVICE);
    let mut reader = LineReader::new();
    let mut ctl = Controller::new();

    let mut next_tick = 0;
    let mut next_status = 0;
    let mut next_oled = 0;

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
                        send_status(&mut usb, &ctl.status(), oled_ok);
                    }
                }
                None => send(&mut usb, USAGE.as_bytes()),
            }
        }

        if now >= next_tick {
            next_tick = now + TICK_MS;
            let pot = pot_from_raw(read_pot(&mut adc, &mut pot_pin), POT_REVERSED);
            let out = ctl.update(now, pot);
            esc.set_duty_hw(duty_counts(pulse_us(out)));
        }

        if now >= next_status {
            next_status = now + STATUS_MS;
            send_status(&mut usb, &ctl.status(), oled_ok);
        }

        if now >= next_oled {
            if !oled_ok {
                oled_ok = display.init().is_ok();
            }
            if oled_ok {
                oled_ok = draw(&mut display, &ctl.status()).is_ok();
            }
            next_oled = now + if oled_ok { OLED_MS } else { OLED_PROBE_MS };
        }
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

fn send_status(usb: &mut UsbSerialJtag<'_, Blocking>, st: &Status, oled_ok: bool) {
    let mut line = TextBuf::<96>::new();
    if write_status(&mut line, st, oled_ok).is_ok() {
        send(usb, line.as_bytes());
    }
}

/// Redraw the OLED:
///
/// ```text
/// USB control          <- or "POT control", or "POT: turn to 0"
/// 42.5 %               <- throttle sent to the ESC, large
/// set 50.0%  1425us    <- target before the ramp, pulse width
/// pot 12.3%
/// ```
fn draw(d: &mut Display<'_>, st: &Status) -> Result<(), display_interface::DisplayError> {
    let small = MonoTextStyle::new(&FONT_6X10, BinaryColor::On);
    let big = MonoTextStyle::new(&FONT_10X20, BinaryColor::On);
    let mut text = TextBuf::<24>::new();
    d.clear_buffer();

    let head = match (st.source, st.pot_armed) {
        (Source::Usb, _) => "USB control",
        (Source::Pot, true) => "POT control",
        (Source::Pot, false) => "POT: turn to 0",
    };
    Text::with_baseline(head, Point::new(0, 0), small, Baseline::Top).draw(d)?;

    let _ = write!(text, "{}.{} %", st.out / 10, st.out % 10);
    Text::with_baseline(text.as_str(), Point::new(0, 14), big, Baseline::Top).draw(d)?;

    text.clear();
    let _ = write!(
        text,
        "set {}.{}%  {}us",
        st.target / 10,
        st.target % 10,
        pulse_us(st.out)
    );
    Text::with_baseline(text.as_str(), Point::new(0, 40), small, Baseline::Top).draw(d)?;

    text.clear();
    let _ = write!(text, "pot {}.{}%", st.pot / 10, st.pot % 10);
    Text::with_baseline(text.as_str(), Point::new(0, 52), small, Baseline::Top).draw(d)?;

    d.flush()
}
