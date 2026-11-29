# Completed

- Control logic crate: commands, pot/USB arbitration, ramp, host timeout, ESC pulse math, with host tests
- Firmware for XIAO ESP32-C3: ESC on D10, pot on A1, SSD1306 OLED on D4/D5, USB serial, watchdog, reset on panic
- Web Serial controller page with run timer, plus a headless-browser test
- Python USB bridge (aiohttp + pyserial) replacing Web Serial: owns runs and keepalives, page works in any browser; pty fake-firmware and browser tests
- Flash flag --pot-reversed flips the pot reading
- Seven optional buttons (stop, start/stop, speed +/-, run default time, time +/-) with double/triple taps and hold repeat; knob and speed buttons share the setpoint
- Second SSD1306 on the shared I2C bus showing time left; local run timer with a safety cap for untimed runs
- spin-config.toml baked in at build time, with --default-time flash flag
