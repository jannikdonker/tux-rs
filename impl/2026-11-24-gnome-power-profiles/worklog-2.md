# Worklog — Stage 2 (ppd-compatible D-Bus interface + packaging)

## 2026-11-24

### Done
- `d215575` `docs(impl)`: added `stage-2.md` detailed Stage 2 plan.
- `40b8eb6` `feat(dbus)`: implemented `tux-daemon/src/dbus/power_profiles.rs` serving `org.freedesktop.UPower.PowerProfiles` and legacy `net.hadess.PowerProfiles` on a dedicated `zbus::Connection` with `DoNotQueue` back-off, driver detection, holds, `ProfileReleased`, `PropertiesChanged`, and `NameOwnerChanged` disconnect cleanup.
- `1c2a648` `feat(daemon)`: started the power-profiles service in `tux-daemon/src/main.rs` on `BusType::System`, unified `PowerStateMonitor::new(None)` fallback with a kept-alive static `PowerState::Ac` sender so `auto_switch_loop` still runs in `--mock`/desktop mode, and wired `PowerProfilesHandle::shutdown()` into graceful shutdown.
- `5f3d805` `feat(packaging)`: added `dist/tux-daemon-power-profiles.conf`, `Conflicts=`/`Before=power-profiles-daemon.service` in `dist/tux-daemon.service`, notes in dinit/runit, `nix/tux-daemon.nix` policy install, `nix/nixos.nix` `services.tux-daemon.powerProfiles.enable` + assertion/conflicts, `Justfile` (`ppd-mask`, `ppd-restore`, `_warn-if-ppd-unmasked`, `.conf` installation), and `tests/init_system.rs` checks.
- `cba1406` `test(dbus)`: added `tux-daemon/tests/power_profiles.rs` session-bus integration tests and `busctl --user` smoke test.
- `2e85004` `fix(dbus)`: addressed Stage 2 parallel review findings (pre-claim `NameOwnerChanged` subscription and state snapshot, `InterfaceOrigin` tracking to prevent duplicate `PropertiesChanged` on `Set`, `--no-power-profiles` CLI flag wired from `nix/nixos.nix`, `systemctl reload dbus` + drop-in note in `Justfile`, `shutdown` abort on timeout, sequential `watch` borrows, and expanded integration/packaging assertions).

### Decisions
- **Dedicated `zbus::Connection` for ppd**: allows requesting both `org.freedesktop.UPower.PowerProfiles` and `net.hadess.PowerProfiles` independently with `DoNotQueue` and backing off cleanly without disturbing `com.tuxedocomputers.tccd`.
- **Single-interface `PropertiesChanged` on `Set`**: `zbus` 5 auto-emits `PropertiesChanged` on the interface receiving `Set`; tracking `InterfaceOrigin` ensures `run_signal_watcher` only forwards the `ActiveProfile` change to the sibling interface (no duplicate emissions).
- **Separate D-Bus policy file**: named `dist/tux-daemon-power-profiles.conf` rather than upstream's filenames to avoid package-manager file conflicts when `power-profiles-daemon` is installed and masked.

### Verification
- `just fmt-fix` + `just check` (`cargo fmt --all -- --check`, `cargo clippy --workspace --tests -- -D warnings`, `cargo test --workspace --tests`): **880 passed, 0 failed, 3 ignored** (pre-existing hardware/live `#[ignore]` tests; includes 7 session-bus integration tests in `power_profiles.rs` with `busctl --user` smoke test and 17 tests in `init_system.rs`).
- `cargo check -p tux-daemon --no-default-features --features tcc-compat` and `cargo clippy -p tux-daemon --no-default-features --features tcc-compat -- -D warnings`: exited 0.

### Follow-ups touched
- Marked the static-`PowerState::Ac` `auto_switch_loop` fallback task in `follow_up.toml` as `done` (completed in `1c2a648`).
