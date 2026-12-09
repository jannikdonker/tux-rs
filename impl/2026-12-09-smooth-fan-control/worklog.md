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

## 2026-12-09 — Stages 1–3

- Stage 1: `FanSmoother` in tux-core + review fixes (emergency needs 3 s of sustained
  heat). See `worklog-1.md`, `review-1.md`.
- Stage 2: engine and profile wiring + review fixes (resume-from-sleep regression,
  safety recovery). See `worklog-2.md`, `review-2.md`.
- Stage 3: curves in `tmp/profiles/` (≥ 20 % floor, Office gets a curve) and
  `just profiles-diff` / `profiles-install`. See `stage-3.md`.
- User asked to deploy once reviews were done.

## 2026-12-09 — Stage 4 (zero-RPM)

- Added per-profile zero-RPM at user request; reviewed and fixed. See `worklog-4.md`,
  `review-4.md`. Balanced and Max Battery in `tmp/profiles/` enable it.
