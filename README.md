# spinny-spin-coat

Spin coater controller for a Seeed XIAO ESP32-C3: it drives a BLDC motor through a hobby ESC on pin D10, with an optional potentiometer for speed and an optional SSD1306 OLED that shows it. A laptop can also run it over USB from a simple web page ([web/index.html](web/index.html), Chrome or Edge). Wiring, the serial protocol and the safety rules are in [NOTES.md](NOTES.md).

- `mise run flash` - build, flash the XIAO over USB, then show its serial output
- `mise run web` - open the controller page
- `mise run monitor` - show the XIAO's serial output
- `mise run test` - logic unit tests and the web page test
