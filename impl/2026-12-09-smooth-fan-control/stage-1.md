# Stage 1 — Pure smoothing model in `tux-core`

## Decisions (agreed 2026-12-09)

- Defaults: ramp up 5 %/s, ramp down 1 %/s, spin-down delay 10 s,
  emergency bypass at 90 °C raw temperature.
- Changed after review: the bypass needs ≥ 90 °C sustained for
  `emergency_hold_s` = 3 s (single-second spikes routinely pass 90 °C).
- Temperature filter: asymmetric EMA, rise τ = 3 s, fall τ = 6 s.
- `hysteresis_degrees` stays in `FanConfig` for config/D-Bus compatibility but
  is no longer used by the engine (documented as deprecated). The user left
  this open; chosen because the filter + delay replace it, and a second
  deadband would only re-introduce steps.

## Changes

### `tux-core/src/fan_curve.rs`

- `FanConfig` gains (all `#[serde(default)]`, old files keep loading):
  - `max_speed_percent: u8` (default 100)
  - `offset_speed_percent: i8` (default 0)
  - `smoothing: FanSmoothing` (TOML: `[fan.smoothing]`)
- `FanConfig::speed_for_temp(temp) -> u8`: `interpolate + offset`, clamped to
  `[min, max]` (min wins if min > max: a floor is the safety guarantee).
- `validate()` also checks `max_speed_percent ≤ 100`, offset in −100..=100,
  and `smoothing.validate()`.

### `tux-core/src/fan_smoothing.rs` (new)

- `FanSmoothing { enabled, temp_rise_tau_s, temp_fall_tau_s,
  ramp_up_pct_per_s, ramp_down_pct_per_s, spin_down_delay_s,
  emergency_temp_c }` with `#[serde(default)]` and `validate()`.
- `FanSmoother` state machine: `step(&FanConfig, raw_temp, dt_s) -> u8`,
  `reset()`, `output_percent()`.
  1. First sample: filtered = raw, output = target(raw).
  2. `raw ≥ emergency_temp_c`: filtered = raw, output = max(output,
     target(raw)), delay timer reset.
  3. EMA with τ chosen by direction, `alpha = 1 − e^(−dt/τ)`.
  4. target > output → rise by at most `up·dt`, reset delay timer.
  5. target < output → accumulate delay; once ≥ delay, fall by at most
     `down·dt`, never below target.
  6. `enabled = false` → output = target(raw) (old direct behaviour,
     without the 10 °C quantizer).

## Tests (simulated time, no tokio)

- 2 s spike 45 → 85 °C (below emergency) → output rise ≤ ~10 %.
- Sustained step → reaches target; rise time matches the slew rate.
- ±15 °C oscillation with a 3 s period for 2 min → output direction
  reversals ≤ 2 (no bursts).
- Drop after load: output unchanged during delay, then ≤ 1 %/s.
- Emergency bypass jumps instantly; never lowers output.
- `enabled = false` follows the raw temperature directly.
- min/max/offset clamping; min > max → min wins.
- Serde: old `[fan]` TOML without new keys parses with defaults; validation
  rejects bad smoothing values.
