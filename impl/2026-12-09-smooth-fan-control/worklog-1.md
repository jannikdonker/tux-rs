# Worklog — Stage 1 (pure smoothing model)

## 2026-12-09

- Added `tux_core::fan_smoothing` (`FanSmoothing`, `FanSmoother`) and the new
  `FanConfig` fields `max_speed_percent`, `offset_speed_percent` and `smoothing`, plus
  `FanConfig::speed_for_temp` (commit `01a0215`).
- Parallel review (see `review-1.md`). Main change from review: the emergency bypass
  now needs the raw temperature to stay ≥ `emergency_temp_c` for
  `emergency_hold_s` (3 s). Without the hold, single-second Arrow Lake package
  spikes past 90 °C caused minute-long surges.
- Decision: `hysteresis_degrees` is kept but ignored (user left it open).
- Decision: the delay restarts when target == output. The alternative was
  tested and made the fan hunt.
- `FanConfig` is now `#[serde(default)]`; an invalid `[fan]` no longer wipes
  the rest of `config.toml`.
- `just check` green (core 151 tests, daemon 489), clippy incl. `tcc-compat` clean.
