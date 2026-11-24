# Desktop Power Mode (GNOME / KDE / `powerprofilesctl`)

`tux-daemon` implements a built-in, [`power-profiles-daemon`](https://gitlab.freedesktop.org/upower/power-profiles-daemon)-compatible D-Bus service so desktop power menus (GNOME Quick Settings, KDE PowerDevil), `powerprofilesctl`, and tools such as `game-performance` / `gsd-power` control your `tux-daemon` hardware profiles directly without conflicting over CPU EPP, governors, or platform profiles.

## How It Works

When enabled, `tux-daemon` registers both standard desktop D-Bus names on the system bus:

- `org.freedesktop.UPower.PowerProfiles` at `/org/freedesktop/UPower/PowerProfiles`
- `net.hadess.PowerProfiles` at `/net/hadess/PowerProfiles` (legacy alias)

Each of the three desktop slots (`power-saver`, `balanced`, `performance`) maps to a `tux-daemon` profile ID configured under `[power_profiles]` in `/etc/tux-daemon/config.toml`. Switching a slot applies the full mapped `TuxProfile` (fan curve, CPU governor, EPP, turbo, TDP limits, GPU cTGP offset, keyboard backlight, display brightness, charging settings).

## Precedence & Lifecycle

`tux-daemon` resolves the active profile as a runtime overlay on top of AC/battery assignments:

```text
active hold (power-saver > performance) > manual override > [profiles] AC/battery assignment
```

- **AC/battery auto-switching stays primary**: On startup or on any AC/battery transition, any manual desktop override is cleared so `[profiles].ac_profile` / `[profiles].battery_profile` take over cleanly.
- **Manual override**: Selecting a mode over `PowerProfiles` (in GNOME/KDE or via `powerprofilesctl set <slot>`) temporarily overrides the current power state's assignment until the next AC/battery switch (or until overwritten). Selecting a mode over `PowerProfiles` also releases all holds and emits `ProfileReleased`, matching `power-profiles-daemon` behavior. Explicitly assigning the active profile for the current power state via `tux-tui` or `com.tuxedocomputers.tccd.Profile.SetActiveProfile` clears any active manual override (leaving holds intact) so the newly selected profile takes effect immediately.
- **Profile holds**: Applications (e.g. `gsd-power` low-battery saver or game launchers via `powerprofilesctl launch`) can acquire holds on `power-saver` or `performance` (`balanced` cannot be held). `power-saver` holds take precedence over `performance` holds. Holds survive AC/battery transitions (re-applying hardware settings for the new power state) and are automatically released if released explicitly (`ReleaseProfile`) or when the holding D-Bus client disconnects (`NameOwnerChanged`).
- **Unmapped AC/battery profiles**: If `[profiles].ac_profile` or `battery_profile` is set to a custom profile not assigned to any slot, `GetPowerModeState` reports `active_slot = "custom"` (and `PowerProfiles.ActiveProfile` reports `"custom"` until overridden or held).

## Configuration

Add `[power_profiles]` to `/etc/tux-daemon/config.toml` (all keys are optional; defaults shown):

```toml
[power_profiles]
enabled = true
power_saver = "__max_energy_save__"
balanced = "__office__"
performance = "__high_performance__"
```

You can map any slot to a custom profile ID from `/etc/tux-daemon/profiles/<id>.toml`. For example, to map GNOME Power Mode to custom profiles on an Intel laptop:

```toml
[power_profiles]
enabled = true
power_saver = "max-energy-save-copy"
balanced = "balanced"
performance = "office-copy"
```

Changes to `[power_profiles]` take effect after restarting `tux-daemon`. Note that editing slot mappings inside `tux-tui` and live `SIGHUP` reloading of `[power_profiles]` are not wired yet; edit `/etc/tux-daemon/config.toml` directly and restart `tux-daemon`.

To disable the desktop D-Bus service completely, either set `enabled = false` in `[power_profiles]` or pass `--no-power-profiles` on the daemon command line.

## Replacing `power-profiles-daemon`

Only one daemon can own `org.freedesktop.UPower.PowerProfiles`. `tux-daemon` requests the bus names with `DoNotQueue` and backs off gracefully if `power-profiles-daemon` already owns them, so masking/disabling `power-profiles-daemon` ensures `tux-daemon` takes over on boot.

### systemd

`dist/tux-daemon.service` declares `Conflicts=power-profiles-daemon.service` and `Before=power-profiles-daemon.service`, and `just deploy-daemon` warns if `power-profiles-daemon` is still unmasked and installs both `dist/com.tuxedocomputers.tccd.conf` and `dist/tux-daemon-power-profiles.conf` into `/etc/dbus-1/system.d/`.

Mask `power-profiles-daemon` and deploy:

```sh
just ppd-mask         # stops & masks power-profiles-daemon.service
just deploy-daemon    # installs binary, unit, D-Bus policies, reloads dbus, and restarts tux-daemon
```

To revert back to `power-profiles-daemon`:

```sh
just ppd-restore      # unmasks power-profiles-daemon.service
```

### dinit / runit

Stop and disable `power-profiles-daemon` in your init system (`dinitctl` / `sv` + remove service symlink) and ensure both `dist/com.tuxedocomputers.tccd.conf` and `dist/tux-daemon-power-profiles.conf` are copied to `/etc/dbus-1/system.d/` and D-Bus configuration is reloaded (`dbus-send` / `SIGHUP` to `dbus-daemon`). On daemon startup, `power-profiles-daemon` must not be running.

### NixOS

The NixOS module (`nix/nixos.nix`) enables the integration by default via `services.tux-daemon.powerProfiles.enable = true` (which fails evaluation via an assertion if `services.power-profiles-daemon.enable` is also enabled, and adds systemd ordering/conflicts). To run `tux-daemon` without claiming `PowerProfiles`, set:

```nix
services.tux-daemon.powerProfiles.enable = false;
```

(which passes `--no-power-profiles`).

## Status in `tux-tui` & D-Bus API

- **`tux-tui` Profiles tab**: Displays `[Saver]`, `[Balanced]`, and `[Perf]` badges on mapped profiles, marks an overridden/held active profile with `*`, and renders a `Desktop Power Mode` status panel showing the active slot, effective profile, manual override, and any active holds.
- **`com.tuxedocomputers.tccd.Profile`**:
  - `GetPowerModeState() -> String`: returns TOML containing `enabled`, `active_slot`, `effective_profile_id`, optional `manual_override`, slot mappings (`power_saver`, `balanced`, `performance`), and `[[holds]]` (`slot`, `reason`, `application_id`).
  - `PowerModeChanged(active_slot: String, effective_profile_id: String)`: emitted whenever the active slot or effective profile ID changes.
- Other `tccd` interfaces (`System.GetActiveProfileName`, `Fan` persistence, `Profile.UpdateProfile` re-apply, and `TccCompat`) resolve the effective profile through the same overlay.

## Verification

```sh
# 1. Inspect available slots and active driver
powerprofilesctl list

# 2. Switch modes and confirm CPU EPP updates
# (Note: laptops with the AC EPP quirk, such as IBM15I10, force EPP to
# `performance` while on AC power; per-profile EPP is observable on battery
# or on non-quirked models.)
powerprofilesctl set balanced
cat /sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference

powerprofilesctl set power-saver
cat /sys/devices/system/cpu/cpu0/cpufreq/energy_performance_preference

# 3. Verify temporary hold acquisition & automatic release on exit
powerprofilesctl launch --profile performance --reason "verify" -- powerprofilesctl list

# 4. Inspect tux-daemon overlay state over D-Bus
busctl call com.tuxedocomputers.tccd /com/tuxedocomputers/tccd com.tuxedocomputers.tccd.Profile GetPowerModeState
```
