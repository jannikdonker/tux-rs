# Worklog — Stage 2 (daemon wiring)

## 2026-12-09

- `fan_engine.rs`: `CurveState` + `FanSmoother` with real elapsed time; the 10 °C
  hysteresis quantizer is removed. Config changes keep the speed state, so curve
  switches ramp. Entering CustomCurve starts fresh (commit `8aa7319`).
- `profile_apply.rs`: profiles overlay mode/min/max/offset/curve on the global
  `[fan]` tuning (`with_fan_tuning`); `profile_store` persists max/offset.
- `docs/fan_control.md` and the README section.
- Review fixes (see `review-2.md`): sleep handoff to Auto on suspend (resume
  regression), reset after fault suspension, `hold_at_least` after the safety speed,
  `active_poll_ms` ≤ 5000, seven new engine tests.
- `just check`: 944 passed, 0 failed; clippy incl. `tcc-compat` clean.
