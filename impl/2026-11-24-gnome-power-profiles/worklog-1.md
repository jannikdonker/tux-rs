# Worklog — Stage 1 (Daemon core: slots, override, holds)

## 2026-11-24

### Done
- `540fabd` `docs(impl)`: committed feature plan on new branch `feat/gnome-power-profiles` (cut from `feat/ibm15i10-support`).
- `fbf0b5b` `docs(impl)`: added `stage-1.md` detailed Stage 1 plan.
- `36fd01d` `feat(config)`: added `[power_profiles]` (`PowerProfilesConfig`) to `DaemonConfig` (`enabled`, `power_saver`, `balanced`, `performance` with builtin defaults and `#[serde(default)]`).
- `9ea865b` `feat(daemon)`: added pure `PowerModeState` / `PowerProfileSlot` / `ProfileHold` / `PowerModeError` in `tux-daemon/src/power_mode.rs`, exported from `tux-daemon/src/lib.rs`, plus `PowerProfilesConfig::slot_for_profile`.
- `d2eeb3d` `feat(daemon)`: wired `PowerModeState` watch channel into startup validation, initial apply, `resume_hook`, and `auto_switch_loop` with `(TuxProfile, PowerState)` deduplication.
- `448e3c4` `fix(daemon)`: addressed Stage 1 parallel review findings (fixed simultaneous `power_rx` + `assignments_rx`/`power_mode_rx` `select!` race via `last_power` + single post-`select!` read, added `config_key()` / `assigned_profile()`, extracted `AutoSwitchHarness` with `watch`-based `wait_for`, added cookie wraparound, `slot_for_profile`, simultaneous transition, and failed-apply retry tests).

### Decisions
- **Error type without new dependency**: implemented `Display` + `std::error::Error` directly on `PowerModeError` in `tux-daemon/src/power_mode.rs` instead of adding `thiserror` to `tux-daemon/Cargo.toml`.
- **Deduplication key**: `AppliedProfile { profile: TuxProfile, power: PowerState }` deduplicates identical profile+power states (avoiding double EC writes on self-wakeup or irrelevant assignment edits) while still re-applying when `PowerState` flips (needed for AC EPP quirks) or when profile contents change (`update_profile` / `SIGHUP`).
- **D-Bus deferred to Stage 2/3**: existing D-Bus interfaces (`SystemInterface`, `FanInterface`, `ProfileInterface`, `TccCompatInterface`) and the new ppd interfaces are intentionally untouched in Stage 1.

### Verification
- `just fmt-fix` + `just check` (`cargo fmt --all -- --check`, `cargo clippy --workspace --tests -- -D warnings`, `cargo test --workspace --tests`): **866 passed, 0 failed, 3 ignored** (pre-existing hardware/live `#[ignore]` tests).
- `cargo check -p tux-daemon --no-default-features --features tcc-compat` and `cargo clippy -p tux-daemon --no-default-features --features tcc-compat -- -D warnings`: exited 0.

### Follow-ups touched
- Added Stage 2 follow-up task in `follow_up.toml` for spawning `auto_switch_loop` with a static `PowerState::Ac` sender when `PowerStateMonitor::new(None)` is unavailable (`--mock` / desktop systems).
