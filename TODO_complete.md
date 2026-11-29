# Completed

- Control logic crate: commands, pot/USB arbitration, ramp, host timeout, ESC pulse math, with host tests
- Firmware for XIAO ESP32-C3: ESC on D10, pot on A1, SSD1306 OLED on D4/D5, USB serial, watchdog, reset on panic
- Web Serial controller page with run timer, plus a headless-browser test
- Python USB bridge (aiohttp + pyserial) replacing Web Serial: owns runs and keepalives, page works in any browser; pty fake-firmware and browser tests
- Flash flag --pot-reversed flips the pot reading
