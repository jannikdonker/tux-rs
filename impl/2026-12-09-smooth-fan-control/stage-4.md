# Stage 4 — Zero-RPM mode (fans off at idle)

User request (2026-12-09): fans should be able to turn off, for Balanced and
Max Battery (not Office). Agreed behaviour: off after the temperature has stayed
below 45 °C for 30 s, back on at 50 °C starting directly at 20 %, at least 60 s on.

## Hardware

`tuxedo-drivers` 4.25.2: `X5AR45xS` is in `universal_fan_control_exception`
because "universal fan control doesn't work for turning the fans off reliably,
however, the old fan control works". The legacy path writes the raw value,
so PWM 0 stops the fans. `R_UW_FANS_OFF_AVAILABLE` = 1.

## Design

- `tux_core::fan_smoothing::ZeroRpm { off_below_c, on_at_c, off_delay_s,
  min_on_s, min_off_s, start_percent, temp_tau_s }`, defaults
  45 / 50 / 30 / 60 / 20 / 20 / 15. Validation: `on_at_c > off_below_c`,
  `on_at_c ≤ 90`, `start_percent` 1–100, times 0–600 s, `temp_tau_s` 0–120.
- On/off decisions use their own slow EMA (`temp_tau_s` = 15 s), not the 3 s
  speed filter. With the speed filter a 1 s spike from 40 °C to 85 °C would
  start a stopped fan for its full 60 s minimum (found while writing tests).
- Added after review: `min_off_s` and a stop-delay back-off (doubles on a restart
  within 120 s, up to 300 s), so periodic load keeps the fan at its floor instead
  of ~50 start/stop cycles an hour.
- `FanConfig.zero_rpm: Option<ZeroRpm>` and
  `FanProfileSettings.zero_rpm: Option<ZeroRpm>` (serde default `None`,
  omitted when `None`). Profile apply passes it, and `update_fan_settings`
  persists it.
- `FanSmoother` gains a gate on top of the speed output, driven by the
  **filtered** temperature (spikes can't start the fan):
  - off → on when filtered ≥ `on_at_c`, on a sustained emergency, or on
    `hold_at_least` (safety speed). Output starts at max(output, `start_percent`).
  - on → off when on for ≥ `min_on_s`, filtered < `off_below_c` for
    `off_delay_s` continuously, and the output has ramped down to
    `start_percent` (never cut from a high speed).
  - While on, output ≥ `start_percent` (skips the stall range).
  - First sample: off if raw < `off_below_c`.
  - `smoothing.enabled = false`: the gate still applies (its own EMA), and the
    emergency start keeps its hold time.
  - Floor wins over max: while running, output ≥ `start_percent` even if
    `max_speed_percent` is lower. Zero-RPM wins over `min_speed_percent`.
  - While stopped the hidden speed is held at ≤ `start_percent`, so a normal
    start is exactly `start_percent`; an emergency start goes to the curve.
- Engine: unchanged apart from logging the gate state; PWM 0 is written each tick.

## Tests

- Cool idle → off after the delay; short spike while off → stays off.
- Warm-up → on at 20 % (no 1–19 %), then follows the curve.
- Min-on time: starts, cools at once → stays on ≥ 60 s.
- Oscillating around 45–50 °C → at most one on/off cycle per ~90 s.
- Emergency and safety hold start the fan.
- Validation; TOML round trip; old profiles without `zero_rpm` load as `None`.
- Engine paused-time test: off at idle, on under sustained load, PWM never in 1–19 %.
