# Architecture

## Components

```mermaid
flowchart LR
    subgraph Laptop
        page[web/index.html<br>any browser]
        bridge[bridge/spin_bridge.py<br>Runner: speed, timer, keepalive]
        page <-- "WebSocket /ws, JSON" --> bridge
    end
    subgraph XIAO ESP32-C3 firmware
        usb[USB Serial/JTAG]
        lines[LineReader +<br>parse_command]
        ctl[Controller<br>arbitration, ramp, timeout]
        adc[ADC1 GPIO3<br>16-sample average]
        ledc[LEDC 50 Hz<br>14-bit on GPIO10]
        oled[SSD1306 driver<br>I2C GPIO6/7]
        wdt[TIMG0 watchdog]
    end
    pot((Pot)) --> adc --> ctl
    bridge -- "t / s / p, pyserial" --> usb --> lines --> ctl
    ctl -- "S status 10 Hz" --> usb --> bridge
    ctl --> ledc --> esc[ESC] --> motor((BLDC motor))
    ctl --> oled --> display((OLED))
    wdt -. resets on stall .-> ctl
```

`lines` and `ctl` are the host-tested `spin-logic` crate; the rest of the
firmware is `firmware/src/main.rs`.

## Who drives the motor (example session)

Knob left up at power-on, then zeroed and used. Later the page starts a run
through the bridge, and then the bridge goes silent (the laptop sleeps).

```mermaid
gantt
    title Control source and throttle over time (s)
    dateFormat X
    axisFormat %S
    section Source
    Pot, disarmed (knob left up)    : 0, 5
    Pot, armed (knob zeroed)        : 5, 15
    USB host (Run, keepalives)      : 15, 40
    USB, host silent                : crit, 40, 42
    Pot, disarmed (timeout)         : 42, 55
    section Throttle
    0                               : 0, 6
    Follows knob, ramped            : 6, 15
    Ramps to and holds setpoint     : 15, 42
    0                               : 42, 55
```
