# Stage 3 — TUI, `tccd` state/signal, docs & balanced live rollout

One commit per step. Builds/tests/clippy run sandboxed; git commits and host deployment/live checks run with elevated host access where required.

## 3.1 feat(dbus): expose GetPowerModeState and resolve effective profile across tccd interfaces

Context: `tux-core/src/dbus_types.rs`, `tux-daemon/src/dbus/{mod.rs,profile.rs,system.rs,fan.rs,tcc_compat.rs}`, `tux-daemon/src/main.rs`, `tux-daemon/tests/common/mod.rs`, `tux-daemon/tests/integration.rs`.

Change:
- Add `PowerModeHoldInfo` and `PowerModeStateResponse` (`holds` last for valid TOML table-array serialization) in `tux-core/src/dbus_types.rs` with TOML roundtrip tests.
- Add `.with_power_mode(...)` builders on `ProfileInterface`, `SystemInterface`, `FanInterface`, and `TccCompatInterface` (preserving existing `::new` signatures).
- Expose `GetPowerModeState -> String` (TOML) and `PowerModeChanged(active_slot, effective_profile_id)` signal on `com.tuxedocomputers.tccd.Profile`.
- Resolve the effective profile via `PowerModeState::effective_profile` in `ProfileInterface::update_profile`, `SystemInterface::get_active_profile_name`, `FanInterface::persist_to_active_profile`, and `TccCompatInterface::active_profile_inner`.
- Wire `power_mode_rx` + `power_profiles_enabled` through `DbusConfig`, and spawn `dbus::spawn_power_mode_signal_watcher` with explicit shutdown handling in `main.rs` and `tests/common/mod.rs`.

Tests:
- `tux-core`: TOML roundtrip with empty and populated `holds`.
- `tux-daemon/src/dbus/{profile,system,fan}.rs`: unit tests for `GetPowerModeState`, `update_profile` nudge under override, `GetActiveProfileName` under override/hold, and `persist_to_active_profile` under override.
- `tux-daemon/tests/integration.rs`: `power_mode_state_signal_and_active_profile_name` on session bus.

## 3.2 feat(tui): show desktop power mode slots, overrides, and holds in Profiles tab

Context: `tux-tui/src/{dbus_client.rs,event.rs,model.rs,dbus_task.rs,update.rs,views/profiles.rs}`.

Change:
- Poll/fetch `GetPowerModeState` alongside profiles and during dashboard ticks so external GNOME / `powerprofilesctl` switches and holds update live.
- Render `[Saver]` / `[Balanced]` / `[Perf]` slot badges on profile rows and a compact `" Desktop Power Mode "` status panel (when terminal height >= 12) displaying active slot, effective profile, manual override, or active holds.

Tests:
- `update.rs` test for `DbusUpdate::PowerModeState` and headless ratatui render tests in `views/profiles.rs` (auto, override, holds, disabled, minimum size).

## 3.3 docs: document GNOME/KDE power mode integration and replacing ppd

Context: `docs/power_profiles.md`, `README.md`, `docs/architecture.md`.

Change:
- Document ppd compatibility, precedence, `[power_profiles]` config, `--no-power-profiles`, masking/replacing ppd across systemd/dinit/runit/NixOS, and verification commands.

## 3.4 Verification & Parallel Reviews (`AGENTS.md`)

- Run `just fmt-fix && just check` + `--no-default-features --features tcc-compat` check/clippy.
- Launch 2 parallel review subagents over `git diff bece626..HEAD`, resolve findings, update `review-3.md`, `worklog-3.md`, `worklog.md`, `follow_up.toml`.

## 3.5 Balanced profile & live rollout on `IBM15I10`

- Run `just ppd-mask` and `just deploy-daemon`.
- Create `"balanced"` custom profile (`balance_power`, 28W/45W PL1/PL2, Quiet fan curve max 80%, keyboard 30%).
- Configure `[power_profiles]` in `/etc/tux-daemon/config.toml` (`power_saver = "max-energy-save-copy"`, `balanced = "balanced"`, `performance = "office-copy"`), restart `tux-daemon`, and verify via `powerprofilesctl`, EPP sysfs, `busctl`, and `just live-test`.
