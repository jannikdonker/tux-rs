# Stage 3 worklog — TUI, `tccd` state/signal, docs & rollout

Branch: `feat/gnome-power-profiles` (cut from `feat/ibm15i10-support` at `9714018`).

## Commits

1. `980de3e` `docs(impl): add Stage 3 plan for GNOME power profiles`
   - Recorded Stage 3 deliverables (`stage-3.md`).
2. `d44c9cd` `feat(dbus): expose GetPowerModeState and resolve effective profile across tccd interfaces`
   - Added `PowerModeHoldInfo` and `PowerModeStateResponse` (`holds` last for valid TOML) in `tux-core/src/dbus_types.rs` with TOML roundtrip tests.
   - Added `.with_power_mode(...)` builders across `ProfileInterface`, `SystemInterface`, `FanInterface`, and `TccCompatInterface`, plus `Profile.GetPowerModeState`, `Profile.PowerModeChanged`, and `dbus::spawn_power_mode_signal_watcher`.
   - Updated `ProfileInterface::update_profile`, `SystemInterface::get_active_profile_name`, `FanInterface::persist_to_active_profile`, and `TccCompatInterface::active_profile_inner` to resolve through `PowerModeState::effective_profile`.
   - Wired explicit watcher shutdown in `main.rs` and `tux-daemon/tests/common/mod.rs` (retaining `power_tx` and `power_mode_tx`), and added session-bus integration test `power_mode_state_signal_and_active_profile_name`.
3. `dc95ac8` `test(power_profiles): drain intermediate hold PropertiesChanged event before release check`
   - Fixed test-only race in `hold_release_precedence_and_manual_override_emits_profile_released` by consuming the 2-hold `ActiveProfileHolds` `PropertiesChanged` event before calling `ReleaseProfile`.
4. `79cd8f6` `feat(tui): show desktop power mode slots, overrides, and holds in Profiles tab`
   - Added `DaemonClient::get_power_mode_state`, `DbusUpdate::PowerModeState`, `ProfilesState.power_mode`, and live polling in `dbus_task.rs` (on profile fetch, `SetActiveProfile`, and dashboard ticks; non-fatal on older daemons).
   - Updated `views/profiles.rs` to show `[Saver]` / `[Balanced]` / `[Perf]` / `*` badges on mapped profiles and a `" Desktop Power Mode "` status panel (auto, override, holds with winning precedence, disabled) when `area.height >= 12`.
   - Added `update.rs` and headless ratatui render tests.
5. `9afe0d4` `docs: document GNOME/KDE power mode integration and replacing ppd`
   - Added `docs/power_profiles.md` and updated `README.md` and `docs/architecture.md`.
6. `b0605fe` `fix(stage-3): address Stage 3 parallel review findings`
   - Captured `spawn_power_mode_signal_watcher` `borrow_and_update()` baseline synchronously before `tokio::spawn`.
   - Extracted shared `dbus::resolve_power_mode_pair` without cloning `PowerModeState` and passed static startup `slots` consistently across all 4 interfaces (and fixed nested `watch::Ref` borrows in `main.rs::resolve_profile_id`).
   - Started `dbus::power_profiles::serve_on_bus` before `dbus::serve_on_bus` so `GetPowerModeState.enabled` reflects whether ppd D-Bus registration actually succeeded.
   - Released `com.tuxedocomputers.tccd` in `TestDaemon::stop`, gated `compat_*` clones in `dbus/mod.rs`, fixed `/etc/dbus-1/system.d/` paths and wording in `docs/power_profiles.md`, and expanded unit/integration/TUI boundary tests (`tcc_compat`, `profile`, `integration`, `views/profiles`).

## Verification

- `just check`: **896 passed, 0 failed, 3 ignored** (pre-existing hardware/live `#[ignore]` tests).
- `cargo check -p tux-daemon --no-default-features --features tcc-compat`: passed.
- `cargo clippy -p tux-daemon --no-default-features --features tcc-compat -- -D warnings`: passed (0 warnings).

## Post-Rollout Live Test Regression Fix

User ran the live rollout (`powerprofilesctl` verified working on AC), then hit a `just live-test` failure (`uniwill_live_regression` failed after `SetActiveProfile`). Inspecting `journalctl -u tux-daemon` + `GetPowerModeState` showed `manual_override = "performance"` remained active from `powerprofilesctl set performance`, causing `auto_switch_loop` to keep applying `office-copy` when `live_regression` activated `live-test-curve` via `Profile.SetActiveProfile(id, "ac")`.

- Added `PowerModeState::clear_override()` (`tux-daemon/src/power_mode.rs`).
- Wired `power_mode_tx` into `DbusConfig`, `ProfileInterface`, and `TccCompatInterface` (`tux-daemon/src/dbus/{mod.rs,profile.rs,tcc_compat.rs}`) so `SetActiveProfile` for the **current** power state (and `TccCompat` `set_temp_profile` / `set_temp_profile_by_id`) clears `manual_override` after updating `assignments_tx` while keeping active holds intact.
- Added unit tests in `profile.rs` and `tcc_compat.rs` plus session-bus regression test `set_active_profile_clears_manual_override_on_current_power_state` in `tux-daemon/tests/integration.rs`, and documented the interaction in `docs/power_profiles.md`.

## Live Host Rollout (`IBM15I10`) — Deferred Pending Interactive `sudo`

`sudo -n true` returned `sudo: a password is required`, so privileged deployment (`just ppd-mask`, `just deploy-daemon`, creating `/etc/tux-daemon/profiles/balanced.toml`, and editing `/etc/tux-daemon/config.toml`) was **not** run in this session (auth checks are never bypassed). `/etc/tux-daemon/profiles/office-copy.toml` and `/etc/tux-daemon/config.toml` were verified read-only so the exact commands below are ready for the user:

```sh
# 1. Mask ppd and deploy the newly built tux-daemon
just ppd-mask
just deploy-daemon

# 2. Create the custom "balanced" profile (matches TuxProfile schema in office-copy.toml)
sudo tee /etc/tux-daemon/profiles/balanced.toml > /dev/null <<'EOF'
id = "balanced"
name = "Balanced"
description = "Middle tier: Turbo + balance_power + 28W/45W TDP + Quiet fan curve"
is_default = false
odm_profile = "balanced"

[fan]
enabled = true
mode = "CustomCurve"
min_speed_percent = 0
max_speed_percent = 80
offset_speed_percent = 0

[[fan.curve]]
temp = 55
speed = 15

[[fan.curve]]
temp = 70
speed = 35

[[fan.curve]]
temp = 85
speed = 60

[[fan.curve]]
temp = 95
speed = 80

[cpu]
governor = "powersave"
energy_performance_preference = "balance_power"
no_turbo = false

[keyboard]
brightness = 30
color = "#ffffff"
mode = "static"

[display]

[charging]

[tdp]
pl1 = 28
pl2 = 45
EOF

# 3. Map desktop slots in /etc/tux-daemon/config.toml and restart tux-daemon
cat <<'EOF' | sudo tee -a /etc/tux-daemon/config.toml > /dev/null

[power_profiles]
enabled = true
power_saver = "max-energy-save-copy"
balanced = "balanced"
performance = "office-copy"
EOF
sudo systemctl restart tux-daemon

# 4. Verify desktop integration and live regression suite
powerprofilesctl list
powerprofilesctl set balanced && powerprofilesctl get
powerprofilesctl set power-saver && powerprofilesctl get
powerprofilesctl set performance && powerprofilesctl get
powerprofilesctl launch --profile power-saver --reason "verify" -- powerprofilesctl list
busctl call com.tuxedocomputers.tccd /com/tuxedocomputers/tccd com.tuxedocomputers.tccd.Profile GetPowerModeState
just live-test
```
