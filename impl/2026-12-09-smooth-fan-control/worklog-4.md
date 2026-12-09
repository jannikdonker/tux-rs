# Worklog — Stages 3 and 4

## 2026-12-09 — Stage 3 (profile curves)

- Curves in `tmp/profiles/` (floor 20 %; Office moves from firmware Auto to a curve),
  `just profiles-diff` / `profiles-install` with a timestamped backup. Driver research:
  `uw_set_fan()` maps 12.5–25 % to 25 % on universal-path boards; `X5AR45xS` uses the
  legacy path.

## 2026-12-09 — Stage 4 (zero-RPM)

- User asked whether the fans can turn off (they couldn't), then asked for zero-RPM
  on Balanced and Max Battery.
- `ZeroRpm` + gate in `FanSmoother`; `FanConfig`/`FanProfileSettings.zero_rpm`.
  Found while writing tests: the 3 s speed filter is too fast for on/off, so the gate
  has its own 15 s average (`temp_tau_s`).
- Review (`review-4.md`) led to `min_off_s` + back-off against periodic load,
  start exactly at 20 %, the start floor winning over max, a stuck-sensor fix in the
  engine, and validation of profile zero-RPM.
- `just check`: 966 passed, 0 failed; clippy incl. `tcc-compat` clean.
