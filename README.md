# spinny-spin-coat

Spin coater controller for a Seeed XIAO ESP32-C3: it drives a BLDC motor through a hobby ESC on pin D10. A potentiometer, seven push buttons and two SSD1306 OLEDs (speed and time left) are each optional. A laptop can also run it over USB: a small Python bridge holds the serial port and serves a web page with the controls. Settings live in [spin-config.toml](spin-config.toml); wiring, the serial protocol and the safety rules are in [NOTES.md](NOTES.md).

- `mise run flash` - build with spin-config.toml, flash the XIAO over USB, then show its serial output (`--default-time 3:00` sets the run-default-time button's time, `--pot-reversed` flips a pot that reads backwards)
- `mise run bridge` - start the USB bridge and open the controller page
- `mise run monitor` - show the XIAO's serial output (stop the bridge first; both need the port)
- `mise run test` - firmware logic tests and bridge tests

## Controls

Double tap = second press within 600 ms. Hold = 2 s, then repeats every 1 s, every 0.5 s after 6 s, every 0.25 s after 16 s.

| Control | Tap | Double tap | Triple tap | Hold |
|---|---|---|---|---|
| Stop (D2) | stop | | | |
| Start/stop (D3) | start if stopped, stop if running | | | |
| Speed + (D7) | +1 % | +5 % | 100 % | +5 % per repeat |
| Speed - (D8) | -1 % | -5 % | 10 % | -5 % per repeat |
| Run default time (D0) | run for 5:00 | | | |
| Time + (D9) | +15 s | +60 s | +60 s more | +60 s per repeat |
| Time - (D6) | -15 s | -60 s | -60 s more | -60 s per repeat |
| Knob (A1) | speed snaps to the knob; turned up from 0 it starts, to 0 it stops | | | |

- The knob and the speed buttons share one speed: a button steps it from where it is, turning the knob snaps it to the knob. Speed buttons alone do not start the motor.
- Time buttons set the next run's time while stopped and the time left while running. With no time set, a run stops after 15:00.
- Any local control takes over from the USB page.
- Step sizes, times, the tap window and hold timing are in [spin-config.toml](spin-config.toml).
