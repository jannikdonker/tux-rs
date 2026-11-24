# Stage 2 review

`AGENTS.md` asks for "Opus 4.6 high" + "Gemini 3.1 Pro" reviewers. Neither is
available in this environment; substituted **pro** (`Stage 2 Spec & Protocol
Reviewer`) and **inherit** (`Stage 2 Concurrency & Packaging Reviewer`) as the
two parallel reviewers.

## Reviewer A (`pro`, Spec & Protocol)

Conformance: D-Bus API matches ppd 0.30, GNOME Shell 51.1 (`powerProfiles.js`),
and `powerprofilesctl` 0.30 (`[power-saver, balanced, performance]` array order,
`Profile`/`Driver`/`CpuDriver`/`PlatformDriver` and `Profile`/`ApplicationId`/
`Reason` dict keys, signatures, errors, and signals). **0 blockers, 2 should-fix,
3 nits.**

| # | Sev | Finding | Action |
|---|---|---|---|
| 1 | should-fix | `NameOwnerChanged` subscription and `initial_slot`/`initial_holds` snapshot ran in spawned task after `try_claim_name`, leaving a brief startup race window. | **Fixed** `2e85004`: snapshot initial state and subscribe to `NameOwnerChanged` before calling `try_claim_name`. |
| 2 | should-fix | `nix/nixos.nix` `services.tux-daemon.powerProfiles.enable = false` removed systemd conflicts/assertions but did not disable ppd serving at runtime. | **Fixed** `2e85004`: added `--no-power-profiles` CLI flag in `tux-daemon` wired from `nix/nixos.nix` when `!cfg.powerProfiles.enable`. |
| 3 | nit | Duplicate `PropertiesChanged("ActiveProfile")` emitted on `Set` because `zbus` auto-emits on the receiving interface while `run_signal_watcher` emitted on both. | **Fixed** `2e85004` (see Reviewer B #1). |
| 4 | nit | `_install-systemd-unit` did not reload `dbus` after installing `.conf` policy files. | **Fixed** `2e85004`: added `sudo systemctl reload dbus 2>/dev/null \|\| true`. |
| 5 | nit | Minor integration test coverage gaps (`ActiveProfileHolds` `PropertiesChanged`, `LegacyPowerProfiles` `ProfileReleased`, partial bus-name claim, explicit `busctl` release assertion). | **Fixed** `2e85004` in `tux-daemon/tests/power_profiles.rs`. |

## Reviewer B (`inherit`, Concurrency & Packaging)

Conformance: `NameOwnerChanged` unique-name filtering, `send_if_modified` /
`borrow_and_update`, lock safety, `main.rs` static-AC fallback, and packaging
verified. **0 blockers, 4 should-fix, 3 nits.**

| # | Sev | Finding | Action |
|---|---|---|---|
| 1 | should-fix | Double `PropertiesChanged` on `Set("ActiveProfile")` (and spurious signal on sibling vs target interface). | **Fixed** `2e85004`: track `InterfaceOrigin` in `set_origin_tx` before `send_modify` so `run_signal_watcher` only forwards `ActiveProfile` `PropertiesChanged` to the sibling interface; added single-emission assertion in `tests/power_profiles.rs`. |
| 2 | should-fix | Startup race before `NameOwnerChanged` subscription and `initial_slot`/`initial_holds` snapshot. | **Fixed** `2e85004` (same as Reviewer A #1). |
| 3 | should-fix | `nix/nixos.nix` `powerProfiles.enable = false` left `tux-daemon` claiming ppd bus names at runtime. | **Fixed** `2e85004` (same as Reviewer A #2). |
| 4 | should-fix | `dist/tux-daemon.service` unconditionally sets `Conflicts=power-profiles-daemon.service`, so `config.toml` opt-out on systemd also needs a unit drop-in. | **Fixed** `2e85004`: kept `Conflicts=`/`Before=` per `plan.md`, and updated `Justfile` `_warn-if-ppd-unmasked` to state that a systemd drop-in overriding `Conflicts=` is also needed when opting out via `config.toml`. |
| 5 | nit | Opposite `watch::Receiver::borrow()` lock ordering between `active_slot` and `resolve_profile_id`. | **Fixed** `2e85004`: `active_slot` clones/copies `assignments` and `power` before borrowing `power_mode_rx`. |
| 6 | nit | `PowerProfilesHandle::shutdown` did not `abort()` watcher task if the 2s timeout expired. | **Fixed** `2e85004`: calls `task.abort()` on timeout. |
| 7 | nit | Integration test gaps (single-signal check, `ActiveProfileHolds` signal, `ReleaseProfile` no-`ProfileReleased`, legacy `ProfileReleased`, partial name claim, error paths, well-known name churn). | **Fixed** `2e85004` in `tux-daemon/tests/power_profiles.rs`. |
