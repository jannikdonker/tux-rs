# Plan: Smooth fan control

## Stage 1 — Pure smoothing model in `tux-core` (deterministic, fully unit tested)

New `tux_core::fan_curve::FanSmoother`, a small state machine with
`step(raw_temp_c, dt) -> percent`, no I/O and no clocks, so it can be tested
with simulated time:

1. **Temperature filter**: asymmetric EMA. Rising uses a short time
   constant (default 3 s): a 1–2 s spike barely moves it, sustained load
   comes through in a few seconds. Falling uses a longer one (default 6 s).
2. **Target** = `clamp(interpolate(curve, filtered) + offset, min, max)`.
3. **Ramp-down delay**: the output only decreases once the target has stayed
   below it for `spin_down_delay_s` (default 10 s) → no up/down bursts.
4. **Slew limits**: output moves at most `ramp_up_pct_per_s` (default 5 %/s)
   and `ramp_down_pct_per_s` (default 1 %/s). From 20 % to 70 % takes about
   10 s; slowing down is a gentle fade.
5. **Safety bypass**: if the *raw* temp ≥ `emergency_temp_c` (default 90 °C)
   the output goes straight to the raw-temp curve value (no filter, no slew).
6. Existing implausible-reading and read-failure handling stay as they are.

New `FanConfig` fields, all `#[serde(default)]` so existing config and
profile files keep loading: `ramp_up_pct_per_s`, `ramp_down_pct_per_s`,
`spin_down_delay_s`, `temp_rise_tau_s`, `temp_fall_tau_s`,
`emergency_temp_c`, `max_speed_percent`, `offset_speed_percent`.
`hysteresis_degrees` is kept for compatibility but replaced by the
filter and delay (deprecated/ignored, or reused as a small deadband).

Tests: spike of 2 s → output change ≤ a few %; sustained step → reaches target
within the expected time; temperature oscillating ±15 °C every 3 s → output
monotonic or near-flat (count direction reversals); emergency bypass; min/max/offset clamping;
EC zone generation unaffected.

## Stage 2 — Wire into the daemon

- `fan_engine.rs`: replace the hysteresis block with `FanSmoother`, fixed
  1 s tick in CustomCurve (smooth ramps need regular ticks; Uniwill re-writes
  each tick anyway), reset the smoother only when entering CustomCurve (config
  changes ramp; decided during Stage 1 review), measure real
  `dt` with `tokio::time::Instant` (works with paused-time tests).
- `profile_apply.rs`: profile curve/min/max/offset + **global tuning
  from `config.toml [fan]`** instead of `FanConfig::default()`; pass
  `max_speed_percent` / `offset_speed_percent`.
- Engine tests with `tokio::time::pause()` covering the spike and burst scenarios;
  regression tests for profile max/offset propagation.
- Docs: `[fan]` tuning keys in README/docs.

## Stage 4 — Zero-RPM (added 2026-12-09 at user request)

Per-profile `[fan.zero_rpm]` for Balanced and Max Battery: fans off at idle with
hysteresis, never in the stall range. See `stage-4.md`.

## Stage 3 — (optional) Gentler curves for the installed profiles

Profiles live in `/etc/tux-daemon/profiles` (root-owned, not in repo).
Write proposed TOMLs to `tmp/profiles/`, plus a `just` recipe to diff and
install them with sudo (user runs it). Proposal:

| Profile | Current | Proposed |
|--|--|--|
| Balanced (AC) | 55→15, 70→35, 85→60, 95→80 | 50→15, 65→25, 75→38, 85→58, 95→80 |
| Max Battery | 50→10, 70→40, 85→70, 95→100 | 55→12, 70→28, 82→50, 92→80, 97→100 |

Then deploy the daemon (`just deploy-daemon`) and verify on the machine with
`journalctl` debug logs during a load burst.
