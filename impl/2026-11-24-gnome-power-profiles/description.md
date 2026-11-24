# Feature: GNOME power mode integration + Balanced profile

## Goal

1. Add a **Balanced** tux profile between the user's two custom profiles
   (`max-energy-save-copy` "Max Battery" and `office-copy` "Office (full power)").
2. Hook tux-daemon up to **GNOME's power mode selector** in the quick
   settings menu. The menu shows the profile that is currently applied and
   lets the user override it by hand.

## Findings (2026-11-24, IBM15I10, GNOME Shell 51.1, power-profiles-daemon 0.30)

- GNOME's `js/ui/status/powerProfiles.js` (extracted from `libshell-*.so`) talks to
  `org.freedesktop.UPower.PowerProfiles` at `/org/freedesktop/UPower/PowerProfiles`.
  - It only shows the slots it knows: `performance`, `balanced` and `power-saver`.
    Each has a fixed, translated label and icon. Entries in `Profiles` with other
    names are skipped.
  - If `ActiveProfile` is not one of the three, it shows the fallback "Custom" label
    and the `gnome-power-manager-symbolic` icon.
  - Selecting an entry writes the `ActiveProfile` property. The toggle button
    switches between `balanced` and the last other profile.
- power-profiles-daemon (ppd) 0.30 is installed. Its systemd unit is `disabled`,
  but GNOME starts it on demand over D-Bus. Its D-Bus service files are
  `/usr/share/dbus-1/system-services/{org.freedesktop.UPower.PowerProfiles,net.hadess.PowerProfiles}.service`
  with `SystemdService=power-profiles-daemon.service`.
- **ppd overrides tux-daemon today:** tux-daemon applied "Max Battery"
  (EPP `power`) at 19:21:56 on unplug. Afterwards
  `energy_performance_preference` reads `balance_power`, which is ppd's
  balanced-on-battery value for `intel_pstate`. Both daemons write EPP.
  → To integrate, tux-daemon must **replace** ppd, not run next to it.
- tux-daemon picks profiles from `[profiles] ac_profile` / `battery_profile`
  (`config::ProfileAssignments`). `auto_switch_loop` (`tux-daemon/src/main.rs:597`)
  re-applies whenever the power state or the assignments change.
  `SetActiveProfile(id, state)` rewrites an assignment and saves it.
- TDP on IBM15I10 goes through the Uniwill EC backend (PL1/PL2 10–90 W). The RAPL
  values in `/sys/class/powercap` are not the effective limits.
- On IBM15I10 an EPP quirk forces `performance` on AC
  (`AC_EPP_PERFORMANCE_SKUS`, `profile_apply.rs:27`). On AC, profiles only differ
  in turbo, TDP, fan and keyboard settings.
- tux-daemon has no polkit checks. Any local client may change profiles over
  `com.tuxedocomputers.tccd`.

## Decisions (agreed with user 2026-11-24)

| Topic | Decision |
|---|---|
| ppd | tux-daemon serves the ppd D-Bus API itself; ppd gets masked / conflicts. Feature can be disabled in config for users who keep ppd. |
| Bus names | `org.freedesktop.UPower.PowerProfiles` (used by GNOME ≥ 46, KDE) **and** legacy `net.hadess.PowerProfiles` (`/net/hadess/PowerProfiles`). |
| Slot mapping | New `[power_profiles]` config: `power_saver`, `balanced` and `performance` → tux profile id. Defaults: `__max_energy_save__`, `__office__`, `__high_performance__`. |
| Manual override | Choosing a slot in GNOME applies its mapped profile **until the next AC↔battery transition**. Then auto-switching resumes. Assignments are not rewritten. |
| Display | Stock GNOME labels are enough. No GNOME Shell extension. |
| Unmapped profile | If the applied profile is not mapped to a slot, `ActiveProfile = "custom"`, which GNOME shows as "Custom". |
| Holds | Implement `HoldProfile`/`ReleaseProfile` with ppd semantics (GNOME's low-battery power saver uses them). |
| Balanced profile | Turbo on, governor `powersave`, EPP `balance_power`, PL1 28 W / PL2 45 W, Quiet fan curve (max 80 %), keyboard 30 %. |
| Auth | Follow the existing tux-daemon posture (no polkit) for now; polkit is a follow-up. |

## Precedence for the applied profile

```
active hold (power-saver beats performance)  >  manual override  >  AC/battery assignment
```

## Out of scope

- A GNOME Shell extension that shows tux profile names or all profiles.
- ppd's `Actions` (e.g. `trickle_charge`, `amdgpu_panel_power`). They are advertised as an empty list.
