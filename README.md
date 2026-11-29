# spinny-spin-coat

Spin coater controller for a Seeed XIAO ESP32-C3: it drives a BLDC motor through a hobby ESC on pin D10, with an optional potentiometer for speed and an optional SSD1306 OLED that shows it. A laptop can also run it over USB: a small Python bridge holds the serial port and serves a web page with the controls. Wiring, the serial protocol and the safety rules are in [NOTES.md](NOTES.md).

- `mise run flash` - build, flash the XIAO over USB, then show its serial output (`--pot-reversed` for a pot that reads backwards)
- `mise run bridge` - start the USB bridge and open the controller page
- `mise run monitor` - show the XIAO's serial output (stop the bridge first; both need the port)
- `mise run test` - firmware logic tests and bridge tests
