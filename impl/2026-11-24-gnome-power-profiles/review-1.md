# Stage 1 review

`AGENTS.md` asks for "Opus 4.6 high" + "Gemini 3.1 Pro" reviewers. Neither is
available in this environment; substituted **pro** (`Stage 1 Spec & Architecture
Reviewer`) and **inherit** (`Stage 1 Code Quality & Concurrency Reviewer`) as the
two parallel reviewers.

## Reviewer A (`pro`, Spec & Architecture)

Conformance: matches `description.md`, `plan.md` (Stage 1), and `stage-1.md`.
Only `impl/2026-11-24-gnome-power-profiles/*` and
`tux-daemon/src/{config.rs,lib.rs,main.rs,power_mode.rs}` were touched; D-Bus
interfaces remain untouched per `stage-1.md`. **0 blockers, 0 should-fix, 6 nits.**

| # | Sev | Finding | Action |
|---|---|---|---|
| 1 | nit | Out-of-band fan/keyboard/CPU tweaks are not overwritten on `SIGHUP` or unchanged re-activation because `last_applied` deduplicates `(TuxProfile, PowerState)`. | Accepted per Stage 1 dedup spec; document if force-reapply on `SIGHUP` is wanted later. |
| 2 | nit | When `PowerStateMonitor::new(None)` fails (`--mock` or desktop without AC sysfs), `auto_switch_loop` is not spawned, so Stage 2 ppd writes would not apply. | Added to `follow_up.toml` for Stage 2 (`auto_switch_loop` with static `PowerState::Ac` sender). |
| 3 | nit | Startup warning printed hyphenated `slot` (`power-saver`) instead of TOML key (`power_saver`). | **Fixed** `448e3c4`: added `PowerProfileSlot::config_key()`. |
| 4 | nit | `PowerProfileSlot::ALL` doc comment said "priority order", ambiguous vs hold priority. | **Fixed** `448e3c4`: clarified as display / reverse-lookup order. |
| 5 | nit | `effective_profile` and `active_slot` duplicated `match power_state`. | **Fixed** `448e3c4`: extracted `PowerModeState::assigned_profile`. |
| 6 | nit | Cookie wraparound branch (`next_cookie` skipping `0` and in-use cookies) untested. | **Fixed** `448e3c4`: added `cookie_allocation_skips_zero_and_in_use_cookies_on_wraparound`. |

## Reviewer B (`inherit`, Code Quality & Concurrency)

Conformance: `PowerModeState`, `[power_profiles]` backward compatibility,
`AppliedProfile` deduplication, and self-wakeup suppression verified. **0 blockers,
1 should-fix, 4 nits.**

| # | Sev | Finding | Action |
|---|---|---|---|
| 1 | should-fix | `select!` race if `assignments_rx` or `power_mode_rx` wakes simultaneously with a `power_rx` change: `state = *deps.power_rx.borrow()` could apply the stale `manual_override` for the new `PowerState` before `clear_override_on_power_change()` ran. | **Fixed** `448e3c4`: track `last_power` and read `deps.power_rx.borrow_and_update()` once after `select!`, clearing `manual_override` whenever `power state` fired or `state != last_power`; added `auto_switch_simultaneous_power_and_assignment_change_clears_override`. |
| 2 | nit | Duplicate `power_rx` read between the `power_rx` arm and post-`select!`. | **Fixed** `448e3c4` (folded into #1). |
| 3 | nit | Fixed `100ms` sleeps in the 5 new `auto_switch_*` tests. | **Fixed** `448e3c4`: switched `CountingGpuBackend` / `AutoSwitchHarness` to `watch::Sender<usize>` + `wait_for`. |
| 4 | nit | Setup boilerplate duplicated across the 5 new tests. | **Fixed** `448e3c4`: extracted `AutoSwitchHarness`. |
| 5 | nit | No test for `apply_on` failure keeping `last_applied` unchanged, and no direct `slot_for_profile` test in `config.rs`. | **Fixed** `448e3c4`: added `auto_switch_failed_apply_does_not_update_last_applied` (testing failure + retry) and `slot_for_profile_matches_configured_slots`. |
