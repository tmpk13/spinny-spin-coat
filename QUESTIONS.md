# Questions

## Q1. Show speed as throttle percent or measured RPM?
Why it matters: the firmware runs the motor open loop, so "speed" on the OLED and the page is the throttle sent to the ESC. Spin coating recipes are usually given in RPM, which needs a sensor.
- A. Throttle percent (recommended for now): no extra parts; set the speed by eye or with a handheld tachometer.
- B. Measured RPM: add a Hall or IR sensor (or ESC telemetry) on a spare pin and show RPM. A closed speed loop could follow later.
Applied: A.
Answer:

## Q2. Should a double tap add 5 % on top of the first tap's 1 %?
Why it matters: the action fires on each press, so the first tap of a double tap has already stepped 1 % (15 s for time) by the time the second arrives.
- A. Replace (recommended): the second tap undoes the first tap's step, so a double tap is exactly +5 % / +60 s.
- B. Add: a double tap is +6 % / +75 s.
Applied: A.
Answer:

## Q3. Should speed + or - start the motor when it is stopped?
Why it matters: the spec says the speed buttons "claim control"; it does not say whether they start a run.
- A. No (recommended): they set the speed of the next run; Start/stop or run-default-time starts it. The knob still starts the motor once zeroed, so a knob alone keeps working.
- B. Yes: any speed press starts a run at the new speed.
Applied: A.
Answer:
