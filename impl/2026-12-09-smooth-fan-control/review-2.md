# Review — Stage 2 (commit 8aa7319)

Opus (high effort) and Sonnet reviewed in parallel. Sonnet stood in for Gemini 3.1 Pro, which is not
available here.

| Source | Severity | Finding | Outcome |
|--|--|--|--|
| Opus | should-fix | **Resume from sleep**: the same config was re-sent and the engine clock stops during sleep, so the smoother kept the pre-suspend speed (~70 s of loud fans after resuming cool). Regression vs. old reset-on-change. | **Fixed**: `on_suspend` also sets the engine config to `Auto` (stops PWM rewrites before sleep), so resume is a real Auto→CustomCurve change and starts fresh. `sleep.rs` tests assert both. |
| both | should-fix | After a CustomCurve fault suspension, a config change cleared `suspended` but kept the stale smoother. | **Fixed**: `clear_faults` resets the whole `CurveState` if it was suspended; test `config_change_after_suspend_resets_speed_state`. |
| both | should-fix | Recovery from the 60 % sensor-failure safety speed dropped straight to the old output. | **Fixed**: `FanSmoother::hold_at_least`; engine test `recovery_from_safety_speed_ramps_down`. The test was first written so it passed without the fix, which was caught by temporarily removing the fix, then corrected. |
| Sonnet | should-fix | `dt` clamp is 5 s, but `active_poll_ms` was unbounded. | **Fixed**: `validate()` caps `active_poll_ms` at 5000. |
| both | should-fix | Missing engine-level tests. | **Added**: poll-rate independence (250 ms vs 1 s), emergency hold, spin-down delay, CustomCurve re-entry, lowered max, alternating 85/50 °C bursts (≤ 5 % swing). Spike test also asserts the fan reacted. |
| Sonnet | nit | Redundant implausible-counter reset in `select!`; misleading log line; plan.md stale. | **Fixed.** |
| Sonnet | nit | Docs: global `[fan]` needs a restart; profile keys override global mode/curve. | **Documented.** |
| Opus | nit | Docs overstated "profile switch ramps" (not from Auto/Manual). `MAX_STEP_S` comment mentioned suspend. | **Fixed.** |
| Opus | nit | Partial `SetFanCurve` TOML from third-party clients resets tuning until next profile apply. | Not changed (TUI round-trips; tcc_compat only reads). Follow-up. |
| Opus | nit | Test that PWM is rewritten every tick (Uniwill). | Follow-up. |
| Opus | pre-existing | Busy loop if `config_tx` is dropped; Uniwill fault suspension only resumes on config/mode change. | Out of scope → follow-up. |
