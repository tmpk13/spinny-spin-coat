# Notes

## Wiring

| XIAO pin | GPIO | Connects to |
|---|---|---|
| D10 | GPIO10 | ESC servo signal (white/yellow) |
| GND | - | ESC servo ground (black/brown), pot end, OLED GNDs, buttons |
| A1 (D1) | GPIO3 | Pot wiper; pot ends on 3V3 and GND (optional) |
| D4 | GPIO6 | SDA of both OLEDs (optional) |
| D5 | GPIO7 | SCL of both OLEDs |
| D2 | GPIO4 | Stop button |
| D3 | GPIO5 | Start/stop button |
| D7 | GPIO20 | Speed + button |
| D8 | GPIO8 | Speed - button |
| D0 | GPIO2 | Run-default-time button |
| D9 | GPIO9 | Time + button (also the XIAO's BOOT button) |
| D6 | GPIO21 | Time - button, through 1 k (see below) |
| 3V3 | - | Pot end, OLED VCCs |

- The ESC's red servo wire is its BEC 5 V output. Leave it unconnected while
  the XIAO is on USB: it would be tied to the laptop's USB 5 V.
- The signal is 3.3 V. Most ESCs accept that; an old ESC that does not
  needs a level shifter.
- OLEDs: two SSD1306 128x64 modules (the usual 0.96 inch kind, with their
  own pull-ups) on the one I2C bus: speed at 0x3C, time at 0x3D. Modules
  ship at 0x3C; move the address resistor on the back of the time
  display's module to select 0x3D, or set other addresses in
  [spin-config.toml](spin-config.toml). The ESP32-C3 has a single I2C
  controller, so the two displays must share the bus.
- Buttons: normally-open push buttons from the pin to GND; the firmware
  turns on the internal pull-ups. Each one is optional.
- D0, D8 and D9 are strapping pins, sampled at reset. Their buttons are
  open unless pressed, so they only matter when held during power-up or
  reset (D9 held then starts the ROM downloader): release and reset again.
- D6 is the UART0 TX pin, which the boot ROM drives high while it prints
  its boot log. A button pressed then would short a driven pin to GND, so
  put 1 k in series with the time - button: 3.3 mA at worst, and the pin
  still reads low (1 k against the ~45 k pull-up).

### Why A1 and not A0 for the pot

A0 is GPIO2, a strapping pin on the ESP32-C3, sampled at reset. A pot
turned to zero would hold it low at boot. GPIO3 is an ADC1 channel with no
boot role. (A button on GPIO2 is fine: it is open unless held.)

### A pot that reads backwards

`pot_reversed = true` in [spin-config.toml](spin-config.toml), or
`mise run flash --pot-reversed` (cargo feature `pot-reversed`) for one
build, flips the reading for a pot whose 3V3 and GND ends are swapped. The ADC saturates
near 2.5 V (see `POT_RAW_FULL` in `logic/src/lib.rs`), so a reversed pot
reads zero over its first quarter turn and the full range over the rest.
Swapping the pot's end wires instead keeps the dead zone at the top of the
knob, where it does no harm.

## Serial protocol

The XIAO's USB-C port is the chip's built-in USB Serial/JTAG (shows up as
`/dev/ttyACM*`; any baud rate). Lines are ASCII, ended by `\n` or `\r`.

Host to device:

- `t <percent>`: take control and run at that throttle, 0 to 100, decimals
  allowed (`t 42.5`).
- `s`: take control and stop.
- `p`: hand control back to the knob and buttons (stopped).
- `?`: send a status line now.

Every command is also a keepalive. Anything else gets
`E bad command; use: ...` back.

Device to host, every 100 ms:

```
S src=local tgt=425 out=300 us=1300 pot=0 arm=1 set=425 run=1 timer=1 left=295 preset=300 oled=1 oled2=0
```

`src` is who controls the motor (`local`: the knob and buttons, or `usb`).
`tgt` is that source's throttle before the ramp and `out` the throttle sent
to the ESC, both in permille (425 = 42.5 %). `us` is the pulse width, `pot`
the knob position (permille), `arm` whether the knob may start the motor.
`set` is the local speed setpoint (kept while stopped), `run` whether a
local run is on, `timer` whether it has a time set, `left` its seconds
left, `preset` the seconds the next local run gets (0 = no time set).
`oled` and `oled2` tell whether the speed and time displays answer.

## Safety rules and why

- **The knob must be turned to zero before it starts the motor**: at boot,
  and after every stop (button, timer, host). A knob left up never starts
  the motor on power-up or when the host lets go. Turning a disarmed knob
  still moves the setpoint, and a running motor follows it.
- **A button held at power-up does nothing until released**, so a stuck
  or shorted start button cannot start the motor at boot.
- **A run with no time set stops after `continuous_max`** (15:00 by
  default, in [spin-config.toml](spin-config.toml)), so a forgotten run
  does not spin for hours.
- **Local controls override the host.** Any button, or turning the knob,
  takes control from USB; a running motor carries on at the same speed
  with no time set. The stop button stops whoever is in control.
- **The host must keep talking.** While the host holds control, 2 s without
  a command returns control to the knob and buttons, stopped, so the
  motor stops if the laptop sleeps, crashes or is unplugged. A person typing
  `t 50` into a terminal therefore sees the motor stop after 2 s; the
  bridge resends the setpoint every 0.4 s for as long as a run lasts.
- **The bridge, not the page, owns a run**: speed, stop timer and
  keepalives. Browsers slow timers in background tabs to once a second or
  less, which would trip the 2 s timeout and make the stop timer late; the
  Python process has no such limit. The page only shows state and sends
  button presses.
- **The bridge ends its run when the device reports `src=local`** (after a
  timeout, a reset, or someone using the buttons or knob). Otherwise its next keepalive would silently spin the
  motor back up.
- **The bridge stops the motor when the last page disconnects**, so nothing
  runs with no page open to stop it. Reloading the only open page therefore
  stops a run.
- **The bridge listens on 127.0.0.1 only.** `--host` can open it to the
  network, but there is no login, so anyone who can reach it can run the
  motor.
- **The throttle ramps up at most 0 to 100 % in 1 s and drops at once**
  (`RAMP_UP_PER_S` in [logic/src/control.rs](logic/src/control.rs)). A soft start
  keeps the substrate on the chuck; a stop is never delayed.
- **A panic or a stalled main loop resets the chip.** The LEDC keeps
  generating the last pulse width on its own, so a halted CPU would leave
  the motor spinning. Panics reset through esp-backtrace's `custom-halt`
  hook. A 1 s watchdog (TIMG0, fed every loop pass) covers a stalled loop.
  After a reset the pin carries no pulses until the firmware outputs zero
  throttle again.

## ESC signal

50 Hz frames with 1000 us (stop) to 2000 us (full) pulses, from an LEDC
timer at 14-bit resolution (about 1.2 us per step). Zero-throttle pulses
start at boot so the ESC arms. If the ESC does not reach full speed or
starts late, set its throttle range to 1000-2000 us as its manual describes,
or change `PULSE_MIN_US` and `PULSE_MAX_US`.

The speed shown on the OLED and the page is this throttle, not RPM; the
motor runs open loop.

## Pot reading

- At 11 dB attenuation the ESP32-C3 ADC saturates near 2.5 V, so a pot
  across 3.3 V reaches 100 % at about 3/4 of its travel. To use the whole
  travel with a 10 k pot, put 2.2 k between its top end (the end on 3V3)
  and 3V3; full then arrives at about 95 % of the travel. Not 3.3 k: the
  internal pull-down (below) loads the wiper, so with 3.3 k a 10 k pot tops
  out near 2.35 V and never reads 100 %. 2.2 k still reaches full with a pot
  20 % under its marked value (8 k: full at 98 % of travel).
- esp-hal's `AdcConfig::enable_pin` clears the pad's pull resistors. The
  firmware turns the pull-down back on through IO_MUX, so with no pot
  fitted the input reads 0 (knob at zero) instead of floating and driving
  the motor with noise. The internal pull-down is about 45 k; it pulls a
  10 k pot's mid-travel reading low by a few percent.
- Each reading averages 16 ADC samples. Raw counts at or below 60 read as
  0 % and at or above 4000 as 100 %.

## USB output must not block

esp-hal's `UsbSerialJtag::write` waits until the host has read the FIFO. With
no host reading (USB unplugged, port closed, board on ESC power), it would
hang the main loop forever. The firmware writes with `write_byte_nb` and
drops what does not fit. A host that opens the port late first sees up to
64 bytes of old output, possibly a partial line. The bridge logs lines it
cannot parse and moves on.

## OLEDs

Each is probed at boot and, while absent, every 2 s, so either can be
plugged in live. A failed redraw marks that one absent. A full redraw is
1 KB over I2C at 400 kHz, about 25 ms, so each redraws every 200 ms, the
time display 100 ms after the speed display: the loop never blocks for
both at once. The ESC pulses come from hardware and are unaffected; the
10 ms button and pot sampling is late by up to 25 ms, well inside the
600 ms double-tap window.

## Buttons and the knob

The behavior is listed in the [README](README.md); the decisions behind it:

- **The action happens on the press**, not after the double-tap window, so
  a single tap answers at once. The second tap of a double tap then
  replaces the first tap's step (net +5 %, not +6 %; net +60 s, not
  +75 s). Speed: tap 3 sets 100 % (+) or 10 % (-). Time: each tap past the
  second adds another 60 s.
- **Taps chain when presses start under 600 ms apart**, measured press to
  press, after a 20 ms debounce.
- **Hold repeats** the double-tap step from 2 s after the press, every 1 s,
  every 500 ms from 6 s and every 250 ms from 16 s, timed from the press
  and scheduled from the previous repeat's due time, so a late loop pass
  does not stretch the rhythm.
- **The knob takes over only when turned at least 2 %** from where it was
  when a button last set the speed; ADC noise on a resting knob stays well
  under that. Once it has taken over it tracks exactly until a button is
  used again.
- **Speed buttons never start the motor**; they set the speed of the next
  run. Start/stop and run-default-time do, and do nothing at 0 % speed.
  Speed - down to 0 % stops a run.
- **Time buttons** set the next run's time while stopped (down to 0:00
  means no time set) and change the time left while running. A run with
  no time set shows the time left to the safety cap; a time button turns
  it into a timed run with that time left, adjusted. Taking all the time
  away ends the run.
- **The time display shows the local timer only.** During a USB run the
  bridge owns the timer and the page shows it.

## Settings file

[spin-config.toml](spin-config.toml) holds every tunable setting, with its
default and meaning. `firmware/build.rs` reads it at build time through the
logic crate's parser (`Config::from_toml`, cargo feature `config-toml`), so
it is applied by `mise run flash` and needs a reflash after edits. Unknown
keys and out-of-range values fail the build with the key's name. Overrides
for one build: `--default-time 3:00` (env `SPIN_DEFAULT_TIME`),
`--pot-reversed`, and env `SPIN_CONFIG=<path>` for a different file. The
script writes `Config`'s `Debug` output as a Rust constant, which works
because every field is a plain integer or bool.

## Code layout

The decisions are in the hardware-free `spin-logic` crate
([logic/](logic/)) so they can be tested on the host: `control.rs`
(arbitration, run state, timer, ramp), `buttons.rs` (debounce, taps,
hold repeat), `config.rs` (settings and their TOML parser) and `lib.rs`
(commands, pot and pulse math). The firmware ([firmware/](firmware/)) only moves values between
that crate and the peripherals. They are separate crates rather than a
workspace because the firmware's `.cargo/config.toml` forces the RISC-V
target.

## Bridge and page

`mise run bridge` starts [bridge/spin_bridge.py](bridge/spin_bridge.py),
which serves the page at http://localhost:8000 and opens it. The page works
in any browser: it talks to the bridge over a WebSocket, and the bridge
holds the serial port. The message formats are in the bridge's docstring.

- The bridge uses the first serial port whose USB vendor ID is Espressif's
  (0x303A). With more than one Espressif board plugged in, pick one with
  `mise run bridge -- --port /dev/ttyACM1`.
- An unplugged XIAO ends the run. The bridge retries the port every second
  and picks it up again when it comes back.
- The serial reader handles the bytes it already read before it reports a
  failed read. A device's last line before it drops off the bus would
  otherwise be lost.

## Bridge tests

The tests run the real bridge against a fake firmware on a pseudo-terminal,
so pyserial opens a real tty. The fake mimics the firmware's commands,
10 Hz status and 2 s timeout, but none of its other logic. One test drives
the real page in headless Chromium through Playwright.

On conda-forge, `playwright` is only the driver CLI; the Python module is
`playwright-python`. Each Playwright release expects one Chromium build,
so the version is pinned in `pixi.toml`. `mise run test:bridge` runs
`playwright install chromium-headless-shell` first: it downloads the build
once and is a no-op after that.
