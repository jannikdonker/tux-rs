# Stage 2 — ppd-compatible D-Bus interface + packaging

No root required. One commit per step. Existing `com.tuxedocomputers.tccd.*` D-Bus interfaces remain untouched until Stage 3 (`GetPowerModeState` + TUI).

## 2.1 feat(dbus): add power-profiles-daemon compatible D-Bus service

Context: New module `tux-daemon/src/dbus/power_profiles.rs` (exported from `tux-daemon/src/dbus/mod.rs`).

Change:
- Serve both `org.freedesktop.UPower.PowerProfiles` (`/org/freedesktop/UPower/PowerProfiles`) and legacy `net.hadess.PowerProfiles` (`/net/hadess/PowerProfiles`) on a dedicated `zbus::Connection` so each bus name can be requested with `DoNotQueue` and back off gracefully if `power-profiles-daemon` already owns it.
- Shared `PowerProfilesCore` backing both `UPowerPowerProfiles` and `LegacyPowerProfiles`:
  - Properties: `ActiveProfile` (rw), `Profiles` (`aa{sv}` in `[power-saver, balanced, performance]` order with `Profile`, `Driver = "tux-daemon"`, `CpuDriver`, `PlatformDriver`), `PerformanceDegraded` (`""`), `PerformanceInhibited` (`""`), `ActiveProfileHolds` (`aa{sv}` with `Profile`, `ApplicationId`, `Reason`), `Actions` (`[]`), `ActionsInfo` (`[]`), `Version` (`"tux-daemon <version>"`), `BatteryAware` (`true`, setter returns `NotSupported`).
  - Methods: `HoldProfile(s,s,s) -> u`, `ReleaseProfile(u)`, `SetActionEnabled(s,b)` (returns `InvalidArgs`).
  - Signals: `ProfileReleased(u)` (on `ReleaseProfile`? No — only when dropped externally via `Set ActiveProfile` or holder disconnect, matching ppd semantics, plus emitted on both interfaces), and `PropertiesChanged` (`active_profile_changed`, `active_profile_holds_changed`) whenever state changes for any reason (`power_rx`, `assignments_rx`, `power_mode_rx`, disconnect).
- Watch `org.freedesktop.DBus` `NameOwnerChanged` (`BusName::Unique(_)` and `new_owner.is_none()`) to auto-release holds when a holder disconnects.
- `PowerProfilesHandle::shutdown(self)` stops the watcher task and releases claimed bus names.

Tests (`tux-daemon/src/dbus/power_profiles.rs`):
- `detect_cpu_driver` (present/trimmed/empty/missing).
- `PowerProfilesCore` unit tests for `profiles`, `active_slot`, `active_profile_holds`, `set_active_profile`, `hold_profile`, `release_profile`, `set_action_enabled`, `version`.

## 2.2 feat(daemon): start power-profiles D-Bus service on startup

Context: `tux-daemon/src/main.rs`.

Change:
- Unify `PowerStateMonitor::new(None)` `Ok`/`Err` fallback so `auto_switch_loop` still runs with a kept-alive static `PowerState::Ac` sender when `/sys/class/power_supply` AC `online` is unavailable (`--mock` or desktop systems; closes `follow_up.toml` task).
- When `config.power_profiles.enabled`, start `dbus::power_profiles::serve_on_bus` on `BusType::System` (warning and continuing on error or bus-name conflict) and call `handle.shutdown().await` on graceful shutdown.

## 2.3 feat(packaging): add power-profiles D-Bus policy, init conflicts, and NixOS assertion

Context: `dist/`, `nix/`, `Justfile`, `tux-daemon/tests/init_system.rs`.

Change:
- `dist/tux-daemon-power-profiles.conf`: D-Bus system policy allowing `root` to own and default clients to call both `org.freedesktop.UPower.PowerProfiles` and `net.hadess.PowerProfiles`.
- `dist/tux-daemon.service`: add `Conflicts=power-profiles-daemon.service` and `Before=power-profiles-daemon.service`.
- `dist/tux-daemon.dinit` & `dist/tux-daemon.runit/run`: comments noting ppd conflict and D-Bus policy install path.
- `nix/tux-daemon.nix`: install `dist/tux-daemon-power-profiles.conf`.
- `nix/nixos.nix`: add `services.tux-daemon.powerProfiles.enable` (default `true`), assertion against `services.power-profiles-daemon.enable`, and systemd `conflicts`/`before`.
- `Justfile`: add `ppd-mask`, `ppd-restore`, `_warn-if-ppd-unmasked` (called from `deploy-daemon` / `deploy-daemon-debug`), and install both `.conf` files in `_install-systemd-unit`.

Tests (`tux-daemon/tests/init_system.rs`):
- Validate `tux-daemon.service` conflicts/before, `tux-daemon-power-profiles.conf` ownership/send rules, and Nix packaging/assertion directives.

## 2.4 test(dbus): add session-bus integration tests for power-profiles interface

Context: `tux-daemon/tests/power_profiles.rs`.

Tests:
- `properties_and_legacy_interface_roundtrip`
- `active_profile_write_and_properties_changed`
- `hold_release_precedence_and_manual_override_emits_profile_released`
- `hold_auto_releases_when_holder_disconnects`
- `backs_off_gracefully_when_bus_names_already_owned`
- `busctl_user_smoke_test`

## Exit criteria

- `just check` green (`fmt`, `clippy -D warnings`, all workspace tests including `init_system` and `power_profiles`).
- `cargo clippy -p tux-daemon --no-default-features --features tcc-compat -- -D warnings` green.
