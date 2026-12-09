# Review — Stage 4 (commit 0b8e711, zero-RPM)

Opus (high effort) and Sonnet reviewed in parallel. Sonnet stood in for Gemini 3.1 Pro, which is not
available here. Stage 3 had no separate code review: it only adds two `just` recipes and
profile files in `tmp/`. Those files were validated against the daemon's types instead.

| Source | Severity | Finding | Outcome |
|--|--|--|--|
| both | should-fix | `max_speed_percent < start_percent` wrote the stall range (e.g. 15 %). | **Fixed**: the start floor wins over max while running. Test `zero_rpm_max_below_start_never_writes_stall_range`. |
| Opus | should-fix | Fan didn't start "directly at 20 %": the hidden speed ramped while stopped (started at 27–33 %); the test didn't check it. | **Fixed**: the hidden speed is held at ≤ start while stopped; the test asserts the first non-zero value is 20. Emergency starts still go to the curve. |
| Opus | should-fix | Periodic load (8 s bursts every 70 s) gave ~50 start/stop cycles an hour, some 4 s apart. | **Fixed**: `min_off_s` (20 s) + stop-delay back-off (doubles on a restart within 120 s, up to 300 s). Tests `zero_rpm_periodic_bursts_do_not_cycle` (≤ 6 changes/h, gaps ≥ 20 s), `zero_rpm_backoff_resets_after_a_long_pause`. |
| Opus | should-fix | Implausible temperature at low CPU load "kept" `last_pwm` = 0 → fans off indefinitely with a stuck sensor. | **Fixed**: a stopped fan is never held on suspicious readings. Engine test `implausible_temp_while_stopped_starts_the_fan`, which was confirmed to fail without the fix. |
| both | should-fix | Profile `zero_rpm` never validated; NaN `temp_tau_s` froze the gate. | **Fixed**: `fan_config_for` drops invalid zero-RPM with a warning (test `apply_drops_invalid_zero_rpm`), and the gate resets a non-finite average (`zero_rpm_nan_tau_does_not_freeze_the_gate`). |
| Opus | should-fix | Cycling test never started the fan, so it proved nothing; `settled` was untested. | **Fixed**: replaced with 40↔55 °C/60 s swings asserting min gaps; `zero_rpm_stops_only_after_ramping_down`. |
| Sonnet | should-fix | Zero-RPM overrides `min_speed_percent`; docs implied otherwise. | Kept (zero-RPM wins, otherwise a min speed would silently disable it); **documented**. |
| both | nit | Smoothing disabled: one hot sample started the fan for 60 s. | **Fixed**: the emergency hold is kept on that path; test added. |
| Opus | nit | Stale `cool_for_s` when zero-RPM is toggled at runtime. | **Fixed**. |
| both | nit | Docs: "off after 30 s" is "at least"; start time depends on temperature; stage-4.md lacked `temp_tau_s`. | **Fixed.** |
| Sonnet | nit | Third-party `SetFanCurve` without `[zero_rpm]` erases it. | Same class as smoothing → existing follow-up. |
| Opus | nit | Cold start cuts the fan instantly; no backend capability gate. | Follow-ups. |
