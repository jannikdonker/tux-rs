# Review — Stage 1 (commit 01a0215)

Two parallel reviewers: Opus (high effort) and Sonnet. Gemini 3.1 Pro, which
`AGENTS.md` asks for, is not available in this environment; Sonnet stood in.

## Opus

| # | Severity | Finding | Outcome |
|---|----------|---------|---------|
| 1 | blocker | A single 1 s sample ≥ 90 °C triggered the emergency bypass. On Arrow Lake that happens on ordinary bursts and caused ~60 s surges, which is the reported bug again. | **Fixed**: new `emergency_hold_s` (default 3 s). The filter keeps running during an emergency, so the fan comes down normally afterwards. Regression tests `one_second_spike_past_emergency_does_not_burst`, `fan_comes_down_normally_after_emergency`. |
| 2 | should-fix | `FanConfig` had no struct-level `#[serde(default)]`: a `[fan]` with only `[fan.smoothing]` failed to parse and the whole config.toml fell back to defaults (including `[power_profiles]`). | **Fixed**: `#[serde(default)]`; `DaemonConfig::load` now resets only `fan` on validation errors. Tests in `config.rs`. |
| 3 | should-fix | Don't reset the smoother on config change (profile switch would jump). | **Done in Stage 2**: reset only when entering CustomCurve. Engine test `config_change_ramps_to_new_curve`. Seeding from current PWM → follow-up. |
| 4 | should-fix | No tests at other tick lengths, after an emergency, or with τ = 0. | **Fixed**: `behaviour_is_independent_of_tick_length` (0.5 s vs 2 s, ≤ 4 %), `zero_tau_disables_the_filter_but_keeps_ramps`, post-emergency test. |
| 5 | should-fix | max/offset not persisted by `update_fan_settings`. | **Fixed in Stage 2** + regression test. |
| nit | — | Delay reset on target == output causes a staircase during slow cooling. | **Tried and reverted**: keeping the timer made the fan hunt (2 % dips every 18 s) under steady bursty load, see `oscillating_temperature_does_not_burst`. The staircase is the quieter choice. Documented in code. |
| nit | — | 1 °C target resolution → 1 % output jitter. | Not changed (inaudible, delay suppresses downward jitter). Follow-up. |
| nit | — | Square-wave 10/10 s test; drop `raw_curve_would_have_surged`; `unwrap_or` cleanup. | **Done.** |
| nit | — | `curve_to_ec_zones` ignores max/offset. | Unused outside tests → follow-up. |

## Sonnet

| # | Severity | Finding | Outcome |
|---|----------|---------|---------|
| 1 | should-fix | Spin-down delay ramped a full `dt` in the step that crossed the threshold. | **Fixed**: only time past the delay counts as ramp time. |
| 2 | should-fix | Emergency respects `max_speed_percent`. | Kept by design (user's cap is honoured), documented in `docs/fan_control.md`. |
| 3/4 | should-fix | Two parallel `Option`s, `unwrap_or` fallback. | **Fixed**: single `Option<State>`. |
| 5 | should-fix | Lowering max at runtime waited for the delay. | **Fixed**: output capped immediately; test `lowered_max_applies_immediately`. |
| 11 | nit | Missing tests: emergency on first sample, steady target, enabled toggle. | **Added.** |
| 12 | nit | Live regression test would converge slowly with smoothing. | **Fixed**: disables smoothing there. |
