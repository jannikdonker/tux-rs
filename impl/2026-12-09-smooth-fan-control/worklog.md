# Worklog — Smooth fan control

## 2026-12-09 — Investigation & planning

- User report: custom profiles' fans too harsh, abrupt transitions, short
  up/down bursts (IBM15I10, Uniwill `tuxedo_io` backend, coretemp package temp).
- Root causes: raw temperature → instant PWM step; 10 °C symmetric
  hysteresis quantizer; profiles drop global `[fan]` tuning; profile
  `max_speed_percent`/`offset_speed_percent` never reach the engine.
- Agreed plan (3 stages) and defaults (5 %/s up, 1 %/s down, 10 s delay,
  90 °C bypass). User also wants a custom curve for "Office (full power)"
  (currently firmware Auto) in Stage 3.
- Branch `feat/smooth-fan-control` cut from `feat/gnome-power-profiles`
  (that is what runs on the machine).
