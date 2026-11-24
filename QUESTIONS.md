# Questions

## Q1. Show speed as throttle percent or measured RPM?
Why it matters: the firmware runs the motor open loop, so "speed" on the OLED and the page is the throttle sent to the ESC. Spin coating recipes are usually given in RPM, which needs a sensor.
- A. Throttle percent (recommended for now): no extra parts; set the speed by eye or with a handheld tachometer.
- B. Measured RPM: add a Hall or IR sensor (or ESC telemetry) on a spare pin and show RPM. A closed speed loop could follow later.
Applied: A.
Answer:
