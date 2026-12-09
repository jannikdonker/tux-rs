# Stage 2 — Wire smoothing into the daemon

## Changes

- `tux-daemon/src/fan_engine.rs`
  - New `CurveState` (smoother, `last_tick`, `last_pwm`, fault counters,
    `suspended`) replaces six loose `&mut` arguments of `tick_custom_curve`.
  - The tick steps `FanSmoother` with real elapsed time (`tokio::time::Instant`,
    so paused-time tests work) and always returns `active_poll_ms`.
  - Config change: clear fault state only; the smoother keeps its output so
    profile switches ramp. Entering CustomCurve from Auto/Manual resets state.
  - Debug log on each PWM change: raw temp, filtered temp, speed, PWM.
- `tux-daemon/src/profile_apply.rs`: `with_fan_tuning(config.fan)`;
  `fan_config_for(profile.fan)` overlays mode/min/max/offset/curve on the
  global tuning (previously `FanConfig::default()`, dropping max/offset and
  the user's `[fan]` poll and smoothing settings).
- `tux-daemon/src/main.rs`: pass `config.fan` to the applier.
- `tux-daemon/src/profile_store.rs`: `update_fan_settings` persists max/offset.
- `tux-tui/tests/live_regression.rs`: disable smoothing for the constant-60 %
  live check.
- Docs: `docs/fan_control.md` (new), README section.

## Tests

- Engine (paused time): `short_temperature_spike_does_not_burst`,
  `sustained_heat_ramps_up_gradually`, `config_change_ramps_to_new_curve`.
- Replaced `hysteresis_prevents_update` / `config_change_bypasses_hysteresis`.
- `apply_passes_profile_limits_and_global_tuning`,
  `apply_disabled_fan_keeps_global_tuning`, `update_fan_settings_persists_limits`.
