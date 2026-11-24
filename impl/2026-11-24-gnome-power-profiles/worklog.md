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
