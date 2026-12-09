# Fan control and smoothing

In `CustomCurve` mode the daemon reads the CPU package temperature every
`active_poll_ms` (default 1 s), looks up the active profile's fan curve and
writes the result to the fans.

Modern CPUs jump 20–40 °C within a second under bursty load and cool down just
as quickly. Following the raw temperature makes the fans surge and fall back in
short, audible bursts. The engine therefore smooths the curve output:

1. **Temperature filter.** The temperature is passed through an exponential
   moving average. It reacts faster to rising temperatures (`temp_rise_tau_s`)
   than to falling ones (`temp_fall_tau_s`). A 1–2 s spike barely registers,
   while sustained heat comes through within a few seconds.
2. **Spin-down delay.** The fans only slow down once the target has stayed
   below the current speed for `spin_down_delay_s`.
3. **Ramp limits.** The speed changes by at most `ramp_up_pct_per_s` and
   `ramp_down_pct_per_s` percentage points per second.
4. **Emergency bypass.** Once the raw temperature has stayed at
   `emergency_temp_c` or more for `emergency_hold_s`, all of the above is
   skipped and the fans go straight to the curve value. The hold matters
   because package temperatures pass 90 °C for a second on plain burst load.
   The emergency bypass never slows the fans down. It still respects the
   profile's `max_speed_percent`.

A new curve, for example after switching between two curve profiles, is
approached with the same ramp. Switching from an `Auto` or `Manual` profile
starts the curve from the current temperature. After resuming from sleep, the
curve also starts from the current temperature. Lowering `max_speed_percent`
takes effect immediately.

## Profile settings

Each profile's `[fan]` section sets the curve and its limits:

| Key | Meaning |
|-----|---------|
| `mode` | `CustomCurve`, `Auto` (firmware) or `Manual` |
| `curve` | `[[fan.curve]]` points of `temp` (°C) and `speed` (%) |
| `min_speed_percent` | Floor; wins over `max_speed_percent` if they conflict |
| `max_speed_percent` | Cap (default 100) |
| `offset_speed_percent` | Added to the curve value (−100 to 100) |

Below the first curve point the fans run at that point's speed, and above the
last point at the last point's speed.

## Global tuning (`/etc/tux-daemon/config.toml`)

The tuning applies to every profile. While a profile is active, its `mode`,
`curve` and limits replace those keys from the global `[fan]` section; only the
poll rates and `[fan.smoothing]` carry over. Changes here take effect after a
daemon restart (`sudo systemctl restart tux-daemon`).

```toml
[fan]
active_poll_ms = 1000          # CustomCurve tick (10–5000)
idle_poll_ms = 2000            # Auto/Manual tick

[fan.smoothing]
enabled = true                 # false: follow the raw temperature directly
temp_rise_tau_s = 3.0          # filter time constant while heating (0–60)
temp_fall_tau_s = 6.0          # filter time constant while cooling (0–120)
ramp_up_pct_per_s = 5.0        # max speed-up (0.1–100)
ramp_down_pct_per_s = 1.0      # max slow-down (0.1–100)
spin_down_delay_s = 10.0       # hold before slowing down (0–300)
emergency_temp_c = 90          # bypass threshold (50–105)
emergency_hold_s = 3.0         # time above the threshold before bypassing (0–30)
```

Every key is optional, and missing keys take the defaults shown above.
`hysteresis_degrees` is still accepted for compatibility but is ignored. If
the `[fan]` section is invalid, the daemon logs a warning and uses the default
fan settings. The rest of `config.toml` still applies.

## Tuning tips

| Symptom | Change |
|---------|--------|
| Fans still react to short spikes | Raise `temp_rise_tau_s` (e.g. 5) |
| Fans take too long to respond to real load | Lower `temp_rise_tau_s` or raise `ramp_up_pct_per_s` |
| Fans stay loud too long after load | Lower `spin_down_delay_s` or raise `ramp_down_pct_per_s` |
| Speed audibly "hunts" at steady load | Raise `temp_fall_tau_s` or `spin_down_delay_s` |

Run `just daemon-debug` to watch the decisions. Each speed change is logged as
`temp=…°C filtered=…°C → speed=…% → pwm=…`.
