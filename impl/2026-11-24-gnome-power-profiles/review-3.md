# Stage 3 review

`AGENTS.md` asks for "Opus 4.6 high" + "Gemini 3.1 Pro" reviewers. Neither is
available in this environment; substituted **pro** (`Stage 3 Spec, Protocol &
TUI Reviewer`) and **inherit** (`Stage 3 Concurrency, Lifecycle & Quality
Reviewer`) as the two parallel reviewers.

## Reviewer A (`pro`, Spec, Protocol & TUI UX)

Conformance: `PowerModeHoldInfo` / `PowerModeStateResponse` TOML wire layout
(`holds` last), `GetPowerModeState` / `PowerModeChanged`, effective profile
resolution across `Profile` / `System` / `Fan` / `TccCompat`, `tux-tui` polling
and Profiles rendering (`[Saver]`/`[Balanced]`/`[Perf]`/`*` + status panel +
`area.height >= 12` gate), and documentation verified. **0 critical, 1 major,
5 minor, 3 suggestions.**

| # | Sev | Finding | Action |
|---|---|---|---|
| 1 | major | `docs/power_profiles.md` cited `/usr/share/dbus-1/system.d/` instead of `/etc/dbus-1/system.d/` (`Justfile:133-134`, `dinit`/`runit`). | **Fixed** `b0605fe`: corrected to `/etc/dbus-1/system.d/` and added `com.tuxedocomputers.tccd.conf` in dinit/runit notes. |
| 2 | minor | `just ppd-mask` / `just ppd-restore` comments claimed dbus reload / `systemctl enable` not present in `Justfile`. | **Fixed** `b0605fe`: updated comments to match `Justfile`. |
| 3 | minor | `GetPowerModeState.enabled` reported `true` even if ppd D-Bus registration backed off or failed. | **Fixed** `b0605fe`: start `dbus::power_profiles::serve_on_bus` before `dbus::serve_on_bus` and pass `power_profiles_handle.is_some()`. |
| 4 | minor | `TccCompatInterface::with_power_mode` / `active_profile_inner` lacked a Stage 3 unit test. | **Fixed** `b0605fe`: added `get_active_profile_json_respects_override_and_hold`. |
| 5 | minor | `TestDaemon::power_tx` was unused and `integration.rs` omitted AC→Battery, `power-saver` vs `performance` hold, and hold-release assertions. | **Fixed** `b0605fe`: extended `power_mode_state_signal_and_active_profile_name` with all 3 transitions. |
| 6 | minor | `docs/power_profiles.md` nits: `"RAPL TDP limits"`, ambiguous `"Selecting an active profile"`, and EPP note for `IBM15I10` AC quirk. | **Fixed** `b0605fe` in `docs/power_profiles.md`. (`architecture.md` pre-existing stale rows left untouched as out-of-scope.) |
| 7 | suggestion | System test comment typo (`__gaming__`), non-effective `update_profile` negative assertion, and `40x12` narrow/long-hold TUI boundary test. | **Fixed** `b0605fe` across `system.rs`, `profile.rs`, and `views/profiles.rs`. |

## Reviewer B (`inherit`, Concurrency, Lifecycle & Code Quality)

Conformance: lock/`watch::Ref` sequential borrow discipline, `spawn_power_mode_signal_watcher`
shutdown and `TestDaemon` lifecycle, `tcc-compat` feature gates, and integration
test synchronization verified. **0 critical, 1 major, 4 minor, 2 suggestions.**

| # | Sev | Finding | Action |
|---|---|---|---|
| 1 | major | `spawn_power_mode_signal_watcher` called `borrow_and_update()` inside `tokio::spawn`, risking dropped initial `PowerModeChanged` signals if mutated before first poll. | **Fixed** `b0605fe`: capture initial `borrow_and_update()` baseline synchronously before `tokio::spawn`. |
| 2 | minor | `ProfileInterface` locked `daemon_config.read()` per call while every other consumer used startup `slots` snapshot. | **Fixed** `b0605fe`: pass `slots: PowerProfilesConfig` cleanly via `ProfileInterface::with_power_mode`. |
| 3 | minor | `main.rs` `resolve_profile_id` held two `watch::Ref` borrows simultaneously. | **Fixed** `b0605fe`: clone `assignments` before borrowing `power_mode_rx`. |
| 4 | minor | `TestDaemon::stop` relied on `Drop` instead of explicitly releasing `com.tuxedocomputers.tccd`. | **Fixed** `b0605fe`: calls `release_name("com.tuxedocomputers.tccd").await`. |
| 5 | minor | `TccCompatInterface` missing Stage 3 override/hold unit test. | **Fixed** `b0605fe` (same as Reviewer A #4). |
| 6 | suggestion | Deduplicate effective-profile resolution across 5 places without cloning `PowerModeState` (`Vec<ProfileHold>`). | **Fixed** `b0605fe`: added shared `dbus::resolve_power_mode_pair` borrowing `power_mode_rx` cleanly. |
| 7 | suggestion | Redundant `.clone()` calls in `dbus::serve_on_bus` when `tcc-compat` is disabled (plus `gpu_backend.clone()`). | **Fixed** `b0605fe`: gate `compat_assignments_tx` / `compat_keyboards` clones under `#[cfg(feature = "tcc-compat")]` and move `gpu_backend`. |
