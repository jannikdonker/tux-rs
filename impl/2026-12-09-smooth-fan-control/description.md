# Feature: Smooth fan control (no bursts, gentle transitions)

## Problem (reported 2026-12-09, IBM15I10)

With the custom profiles installed in `/etc/tux-daemon/profiles/` (`balanced`,
`max-energy-save-copy`), fans are too aggressive: transitions are abrupt and
fans sometimes ramp up and down in short bursts.

## Root cause analysis

All in `tux-daemon/src/fan_engine.rs::tick_custom_curve` and
`tux-daemon/src/profile_apply.rs`:

1. **Step response, no slew limiting.** The curve is evaluated on the *raw*
   CPU package temperature (`coretemp` "Package id 0") and the resulting PWM
   is written immediately. Arrow Lake package temps jump 20–40 °C within a second
   under bursty load (app launch, compile step, browser tab) and drop just
   as fast, so the fan target jumps up then down → audible bursts.
2. **Hysteresis is a coarse 10 °C quantizer.** The PWM is frozen until temp
   moves ±10 °C from the last *recalculation* point, then it jumps the full
   distance in one write. This is symmetric (same rule for up and down), so
   it both creates big steps and does nothing against short spikes.
3. **Profiles ignore global tuning.** `ProfileApplier` builds the engine
   config with `..FanConfig::default()`, so `hysteresis_degrees` and
   the poll settings from `config.toml [fan]` never apply when a profile is
   active.
4. **Profile `max_speed_percent` and `offset_speed_percent` are silently
   ignored.** They are stored in profile TOML and shown in the UI but never
   reach the engine (e.g. "Balanced" sets `max_speed_percent = 80`).

## Goal

- The fan follows *sustained* heat, not millisecond spikes.
- The fan speeds up quickly enough to be safe, slows down slowly, and
  never oscillates up/down within seconds.
- Hard safety: a real high temperature bypasses all smoothing.
- Tuning is global (config.toml `[fan]`) with sane defaults; curves stay
  per profile.
- Profiles' min/max/offset are honored.
- Optional: gentler curves for the installed profiles on this machine.
