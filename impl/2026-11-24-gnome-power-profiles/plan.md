# High-Level Plan — GNOME power mode integration

Branch: `feat/gnome-power-profiles`, cut from `feat/ibm15i10-support` (needs the
IBM15I10 device support to run on this machine). Small, focused commits.
Each stage is gated on user confirmation (AGENTS.md).

## Stage 1 — Daemon core: slots, override, holds (no D-Bus yet)

1. **config**: `[power_profiles]` section (`enabled`, `power_saver`, `balanced`,
   `performance`) with serde defaults pointing at the builtins. Old configs
   still parse (regression test).
2. **core model**: a pure `PowerModeState` type (tux-core or tux-daemon)
   that holds the manual override and the hold list (cookie, slot, reason, app id,
   owner bus name). It provides:
   - `effective_profile(assignments, power_state, slots)`, using hold > override > assignment
   - `active_slot(...)`, which returns `power-saver` / `balanced` / `performance` / `custom`
   - `set_override`, `clear_override_on_power_change`, `hold`, `release`, and
     `release_all` (a manual selection releases every hold, as in ppd)
3. **auto_switch_loop**: resolve the profile through `PowerModeState` (shared through
   a `watch` channel). A power transition clears the override. Apply only when the
   effective profile id actually changes or its contents change (avoid double
   EC writes).
4. Tests: table-driven unit tests for precedence, override lifetime across
   plug/unplug, hold precedence (power-saver beats performance), release restoring
   the previous profile, unmapped → `custom`, and the existing `auto_switch_*`
   tests still pass.

Exit: `just check` green; behaviour unchanged when nothing sets override/holds.

## Stage 2 — ppd-compatible D-Bus interface + packaging

1. **dbus/power_profiles.rs**: zbus interface, served on its own connection
   so the daemon can claim both bus names independently and back off
   gracefully if ppd owns them.
   - Properties: `ActiveProfile` (rw), `Profiles` (aa{sv}: `Profile`, `Driver="tux-daemon"`,
     `CpuDriver`/`PlatformDriver` where known), `PerformanceDegraded` (""),
     `PerformanceInhibited` ("", deprecated), `ActiveProfileHolds`, `Actions` ([]),
     `ActionsInfo` ([]), `Version`, `BatteryAware`.
   - Methods: `HoldProfile(s,s,s)→u`, `ReleaseProfile(u)`, `SetActionEnabled` (error).
   - Signal: `ProfileReleased(u)`. Holds are dropped automatically when the holder leaves the bus
     (`NameOwnerChanged`), as ppd does.
   - `PropertiesChanged` is emitted whenever the effective slot changes for *any* reason
     (plug/unplug, TUI change, hold, override).
   - Served under both `org.freedesktop.UPower.PowerProfiles` and `net.hadess.PowerProfiles`.
2. **packaging**:
   - D-Bus policy (`dist/`) for both names.
   - `Conflicts=power-profiles-daemon.service` + `Before=` in `tux-daemon.service`.
   - Equivalent notes/changes for dinit/runit and `nix/nixos.nix`
     (`services.power-profiles-daemon.enable = false` assertion).
   - `just ppd-mask` / `just ppd-restore` recipes and a warning in `deploy-daemon`
     (mirrors the tccd handling).
3. Tests: interface tests on a private/session bus. Assert property values,
   `PropertiesChanged` emission, hold/release, and automatic release when the holder
   disconnects. Run `powerprofilesctl`-style calls through `busctl` in a live-regression
   test if feasible.

Exit: `just check` green; `powerprofilesctl` works against tux-daemon.

## Stage 3 — TUI, Balanced profile, live rollout

1. **TUI**: show the slot→profile mapping and whether an override/hold is active
   (Profiles tab). Editing the mapping in the TUI is a follow-up unless trivial.
2. **D-Bus (tccd interface)**: expose the slot mapping / override state for the TUI
   (`GetPowerModeState` + signal), with tests.
3. **Balanced profile**: create it via `CreateProfile` on this machine. Map
   `power_saver = max-energy-save-copy`, `balanced = <new id>`,
   `performance = office-copy`.
4. **Live test**: mask ppd, deploy, then check the GNOME menu (shows the correct slot on AC and on
   battery; manual pick applies; override clears on plug/unplug; low-battery hold).
   Confirm EPP is no longer overwritten.
5. Docs: README and `docs/` section on GNOME/KDE integration and replacing ppd.

Exit: `just check` + `just live-test` green; GNOME quick menu drives tux-daemon.
