# Stage 3 — Gentler curves for the installed profiles (IBM15I10)

User request (2026-12-09): gentler curves for Balanced and Max Battery, plus a
custom curve for "Office (full power)", which until now used firmware Auto.

## Hardware constraint found

`tuxedo-drivers` 4.25.2 `uw_set_fan()`: on Uniwill boards with universal EC fan
control, requests below 12.5 % are turned off and 12.5–25 % are raised to 25 %
(`FAN_ON_MIN_SPEED_PERCENT`). `X5AR45xS` is in `universal_fan_control_exception`,
so the legacy path writes values unchanged. The fan's own controller may still not
start at very low duty, and RPM is not readable here (`read_fan_rpm` = 0, no hwmon
fan input). Old curves idled at 10–15 %, which risks start/stop cycling. That
sounds like the reported bursts too. New curves never go below 20 %.

## Curves (`tmp/profiles/*.toml`, only `[fan]` changed)

| Profile | Old | New | Max |
|--|--|--|--|
| Balanced (AC, 28/45 W) | 55→15, 70→35, 85→60, 95→80 | 50→20, 65→25, 75→38, 85→58, 95→80 | 80 |
| Max Battery (15/20 W) | 50→10, 70→40, 85→70, 95→100 | 55→20, 70→28, 82→50, 92→80, 97→100 | 100 |
| Office (90 W) | Auto (firmware) | 45→22, 60→30, 70→42, 80→60, 88→80, 95→100 | 100 |

Below the first point, the first point's speed applies. `min_speed_percent` is 0,
so the first point defines the idle speed.

## Install

`just profiles-diff` shows the change. `just profiles-install` backs up
`/etc/tux-daemon/profiles` to `profiles.bak-<timestamp>`, installs the files and
restarts the daemon if it is running. Deploy the new daemon (`just deploy-daemon`)
first or afterwards; each restarts the daemon, which loads profiles at startup.
