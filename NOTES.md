# Notes

## Wiring

| XIAO pin | GPIO | Connects to |
|---|---|---|
| D10 | GPIO10 | ESC servo signal (white/yellow) |
| GND | - | ESC servo ground (black/brown), pot end, OLED GND |
| A1 (D1) | GPIO3 | Pot wiper; pot ends on 3V3 and GND (optional) |
| D4 | GPIO6 | OLED SDA (optional) |
| D5 | GPIO7 | OLED SCL |
| 3V3 | - | Pot end, OLED VCC |

- The ESC's red servo wire is its BEC 5 V output. Leave it unconnected while
  the XIAO is on USB: it would be tied to the laptop's USB 5 V.
- The signal is 3.3 V. Most ESCs accept that; an old ESC that does not
  needs a level shifter.
- OLED: SSD1306 128x64 on I2C address 0x3C (the usual 0.96 inch module, which
  has its own pull-ups).

### Why A1 and not A0 for the pot

A0 is GPIO2, a strapping pin on the ESP32-C3, sampled at reset. A pot
turned to zero would hold it low at boot. GPIO3 is an ADC1 channel with no
boot role.

### A pot that reads backwards

`mise run flash --pot-reversed` (cargo feature `pot-reversed`) flips the
reading for a pot whose 3V3 and GND ends are swapped. The ADC saturates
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
- `p`: hand control back to the pot.
- `?`: send a status line now.

Every command is also a keepalive. Anything else gets
`E bad command; use: ...` back.

Device to host, every 100 ms:

```
S src=usb tgt=425 out=300 us=1300 pot=0 arm=1 oled=1
```

`src` is who controls the motor (`pot` or `usb`). `tgt` is that source's
throttle before the ramp and `out` the throttle sent to the ESC, both in
permille (425 = 42.5 %). `us` is the pulse width, `pot` the knob position
(permille), `arm` whether the knob may drive the motor, and `oled` whether a
display answers.

## Safety rules and why

- **The knob must be turned to zero before it drives the motor**: at boot,
  and every time control returns to it. A knob left at full never starts the
  motor on power-up or when the host lets go.
- **The host must keep talking.** While the host holds control, 2 s without
  a command returns control to the knob, which is then disarmed, so the
  motor stops if the laptop sleeps, crashes or is unplugged. A person typing
  `t 50` into a terminal therefore sees the motor stop after 2 s; the
  bridge resends the setpoint every 0.4 s for as long as a run lasts.
- **The bridge, not the page, owns a run**: speed, stop timer and
  keepalives. Browsers slow timers in background tabs to once a second or
  less, which would trip the 2 s timeout and make the stop timer late; the
  Python process has no such limit. The page only shows state and sends
  button presses.
- **The bridge ends its run when the device reports `src=pot`** (after a
  timeout or a reset). Otherwise its next keepalive would silently spin the
  motor back up.
- **The bridge stops the motor when the last page disconnects**, so nothing
  runs with no page open to stop it. Reloading the only open page therefore
  stops a run.
- **The bridge listens on 127.0.0.1 only.** `--host` can open it to the
  network, but there is no login, so anyone who can reach it can run the
  motor.
- **The throttle ramps up at most 0 to 100 % in 1 s and drops at once**
  (`RAMP_UP_PER_S` in [logic/src/lib.rs](logic/src/lib.rs)). A soft start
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

## OLED

Probed at boot and, while absent, every 2 s, so it can be plugged in live. A
failed redraw marks it absent. A full redraw is 1 KB over I2C at 400 kHz,
about 25 ms, so it runs only every 200 ms. The ESC pulses come from hardware
and are unaffected.

## Code layout

The decisions (commands, arbitration, ramp, pulse math) are in the
hardware-free `spin-logic` crate ([logic/](logic/)) so they can be tested on
the host. The firmware ([firmware/](firmware/)) only moves values between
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
