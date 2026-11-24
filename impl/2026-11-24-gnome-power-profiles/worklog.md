# Worklog — GNOME power mode integration

## 2026-11-24 — Investigation & planning

- Extracted GNOME Shell 51.1 `powerProfiles.js`: it uses
  `org.freedesktop.UPower.PowerProfiles`, shows only the three known slots, and
  falls back to "Custom" for an unknown `ActiveProfile`.
- Found ppd 0.30 running (started on demand over D-Bus) and overwriting tux-daemon's
  EPP on battery (`power` → `balance_power`). So tux-daemon has to replace ppd.
- Agreed with the user: override lasts until the next plug/unplug, stock GNOME labels,
  "Middle" Balanced profile (28/45 W, turbo, `balance_power`), unmapped → `custom`.
- Drafted `description.md`, `plan.md` (3 stages) and `follow_up.toml`. Awaiting
  confirmation to start Stage 1.

## 2026-11-24 — Stage 1 (Daemon core: slots, override, holds)

- Cut branch `feat/gnome-power-profiles` from `feat/ibm15i10-support`.
- Added `[power_profiles]` config section (`PowerProfilesConfig`), pure `PowerModeState`
  model (`power_mode.rs`), and wired `PowerModeState` watch channel into startup,
  `resume_hook`, and `auto_switch_loop` with `(TuxProfile, PowerState)` deduplication.
- Completed parallel Stage 1 reviews (`review-1.md`) and fixed the simultaneous
  `select!` power-transition race plus test/code nits (`448e3c4`).
- `just check` (866 passed, 0 failed, 3 ignored) and `tcc-compat` clippy are green.
  See `worklog-1.md` for details. Awaiting confirmation to start Stage 2.

## 2026-11-24 — Stage 2 (ppd-compatible D-Bus interface + packaging)

- Added `tux-daemon/src/dbus/power_profiles.rs` serving `org.freedesktop.UPower.PowerProfiles`
  and legacy `net.hadess.PowerProfiles` (`ActiveProfile`, `Profiles`, `ActiveProfileHolds`,
  `HoldProfile`/`ReleaseProfile`, `ProfileReleased`, `PropertiesChanged`, `NameOwnerChanged`
  disconnect cleanup, and graceful `DoNotQueue` back-off).
- Wired service startup/shutdown and kept-alive static `PowerState::Ac` fallback in `main.rs`
  (plus `--no-power-profiles` CLI flag).
- Added D-Bus policy (`dist/tux-daemon-power-profiles.conf`), systemd/NixOS conflicts &
  assertions, `Justfile` `ppd-mask`/`ppd-restore` recipes, and session-bus + `busctl` tests.
- Completed parallel Stage 2 reviews (`review-2.md`) and fixed startup ordering, duplicate
  `PropertiesChanged` on `Set`, NixOS `--no-power-profiles` wiring, and test gaps (`2e85004`).
- `just check` (880 passed, 0 failed, 3 ignored) and `tcc-compat` clippy are green.
  See `worklog-2.md` for details. Awaiting confirmation to start Stage 3.

## 2026-11-24 — Stage 3 (TUI, `tccd` state/signal, docs & rollout prep)

- Added `PowerModeHoldInfo` / `PowerModeStateResponse` in `tux-core/src/dbus_types.rs`,
  `Profile.GetPowerModeState` + `Profile.PowerModeChanged` (`spawn_power_mode_signal_watcher`)
  on `com.tuxedocomputers.tccd.Profile`, and effective-profile resolution across
  `Profile`, `System`, `Fan`, and `TccCompat` (`d44c9cd`).
- Updated `tux-tui` Profiles tab to poll `GetPowerModeState`, show `[Saver]` /
  `[Balanced]` / `[Perf]` / `*` badges, and render the `Desktop Power Mode` status
  panel with override/hold state (`79cd8f6`).
- Documented GNOME/KDE/ppd integration and replacement steps in `docs/power_profiles.md`,
  `docs/architecture.md`, and `README.md` (`9afe0d4`).
- Completed parallel Stage 3 reviews (`review-3.md`) and fixed the watcher startup
  baseline race, shared `resolve_power_mode_pair`, `GetPowerModeState.enabled` startup
  ordering, D-Bus policy doc paths, and additional tests (`b0605fe`).
- `just check` (896 passed, 0 failed, 3 ignored) and `tcc-compat` clippy are green.
- Host live rollout (`just ppd-mask`, `just deploy-daemon`, `"balanced"` profile,
  `/etc/tux-daemon/config.toml` update, `just live-test`) skipped because `sudo -n`
  requires a password; exact commands recorded in `worklog-3.md` and `follow_up.toml`.
- Follow-up after user live rollout: `just live-test` failed when a `powerprofilesctl`
  manual override stayed active across `Profile.SetActiveProfile`. Fixed by clearing
  `manual_override` (while preserving holds) whenever `SetActiveProfile` / `TccCompat`
  updates the current power state's assignment, with unit & integration regression tests.
