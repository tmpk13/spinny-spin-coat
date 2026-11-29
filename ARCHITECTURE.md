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
        ctl[Controller<br>arbitration, run, timer, ramp, timeout]
        btn[ButtonInput x7<br>debounce, taps, hold repeat]
        gpio[GPIO inputs<br>pull-ups]
        adc[ADC1 GPIO3<br>16-sample average]
        ledc[LEDC 50 Hz<br>14-bit on GPIO10]
        oled[2x SSD1306 driver<br>shared I2C GPIO6/7]
        wdt[TIMG0 watchdog]
    end
    pot((Pot)) --> adc --> ctl
    buttons((7 buttons)) --> gpio --> btn --> ctl
    toml[spin-config.toml] -- "build.rs, at build time" --> ctl
    bridge -- "t / s / p, pyserial" --> usb --> lines --> ctl
    ctl -- "S status 10 Hz" --> usb --> bridge
    ctl --> ledc --> esc[ESC] --> motor((BLDC motor))
    ctl --> oled --> display((speed OLED 0x3C))
    oled --> display2((time OLED 0x3D))
    wdt -. resets on stall .-> ctl
```

`lines`, `btn` and `ctl` are the host-tested `spin-logic` crate; the rest
of the firmware is `firmware/src/main.rs`.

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

## A local run with buttons (example)

Speed set with +, then Start/stop with a 1:00 preset; time + pressed during
the run, then the timer runs out.

```mermaid
gantt
    title Local run state over time (s)
    dateFormat X
    axisFormat %S
    section Run
    Stopped, preset 1:00             : 0, 5
    Running, timed (60 s left)       : 5, 20
    Time + tap (45 + 15 s left)      : 20, 80
    Stopped, knob disarmed           : 80, 95
    section Throttle
    0                                : 0, 5
    Ramps to setpoint, holds         : 5, 80
    0                                : 80, 95
```
