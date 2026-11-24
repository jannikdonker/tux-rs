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
