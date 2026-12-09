//! Fan output smoothing: temperature filtering, ramp limits and spin-down delay.
//!
//! CPU package temperatures on modern laptops jump by tens of degrees within
//! a second under bursty load and drop just as fast. Feeding that raw value
//! straight into a fan curve makes the fans surge and fall back in short,
//! audible bursts. [`FanSmoother`] turns the curve into a calm controller:
//!
//! 1. The temperature runs through an asymmetric exponential moving average,
//!    so short spikes barely register while sustained heat comes through
//!    within seconds.
//! 2. The fan speed may rise by at most `ramp_up_pct_per_s` and fall by at
//!    most `ramp_down_pct_per_s`.
//! 3. The fan only starts slowing down once the target has stayed below the
//!    current speed for `spin_down_delay_s`, which removes up/down bursts.
//! 4. A raw temperature at or above `emergency_temp_c` bypasses all of the
//!    above and raises the fan to the curve value immediately.
//!
//! The model is pure (no I/O, no clock): the caller passes the elapsed time.

use serde::{Deserialize, Serialize};

use crate::fan_curve::FanConfig;

/// Largest time step accepted by [`FanSmoother::step`], in seconds.
///
/// Guards against huge jumps after suspend or a stalled task: one step never
/// moves the output by more than this much time's worth of ramping.
const MAX_STEP_S: f32 = 5.0;

/// Tuning for [`FanSmoother`]. Lives in `[fan.smoothing]` in `config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FanSmoothing {
    /// `false` → the fan follows the curve at the raw temperature directly.
    pub enabled: bool,
    /// Time constant (s) of the temperature filter while temperature rises.
    pub temp_rise_tau_s: f32,
    /// Time constant (s) of the temperature filter while temperature falls.
    pub temp_fall_tau_s: f32,
    /// Maximum fan speed increase, in percentage points per second.
    pub ramp_up_pct_per_s: f32,
    /// Maximum fan speed decrease, in percentage points per second.
    pub ramp_down_pct_per_s: f32,
    /// Seconds the target must stay below the current speed before slowing down.
    pub spin_down_delay_s: f32,
    /// Raw temperature (°C) at which smoothing is bypassed for safety.
    pub emergency_temp_c: u8,
}

impl Default for FanSmoothing {
    fn default() -> Self {
        Self {
            enabled: true,
            temp_rise_tau_s: 3.0,
            temp_fall_tau_s: 6.0,
            ramp_up_pct_per_s: 5.0,
            ramp_down_pct_per_s: 1.0,
            spin_down_delay_s: 10.0,
            emergency_temp_c: 90,
        }
    }
}

impl FanSmoothing {
    /// Validate the tuning, returning an error message if invalid.
    pub fn validate(&self) -> Result<(), &'static str> {
        let in_range = |v: f32, lo: f32, hi: f32| v.is_finite() && (lo..=hi).contains(&v);
        if !in_range(self.temp_rise_tau_s, 0.0, 60.0) {
            return Err("smoothing.temp_rise_tau_s must be 0–60");
        }
        if !in_range(self.temp_fall_tau_s, 0.0, 120.0) {
            return Err("smoothing.temp_fall_tau_s must be 0–120");
        }
        // A zero ramp rate would freeze the fan forever, so require > 0.
        if !in_range(self.ramp_up_pct_per_s, 0.1, 100.0) {
            return Err("smoothing.ramp_up_pct_per_s must be 0.1–100");
        }
        if !in_range(self.ramp_down_pct_per_s, 0.1, 100.0) {
            return Err("smoothing.ramp_down_pct_per_s must be 0.1–100");
        }
        if !in_range(self.spin_down_delay_s, 0.0, 300.0) {
            return Err("smoothing.spin_down_delay_s must be 0–300");
        }
        if !(50..=105).contains(&self.emergency_temp_c) {
            return Err("smoothing.emergency_temp_c must be 50–105");
        }
        Ok(())
    }
}

/// Stateful fan speed controller. See the module docs.
#[derive(Debug, Clone, Default)]
pub struct FanSmoother {
    /// Filtered temperature in °C; `None` before the first sample.
    filtered_temp: Option<f32>,
    /// Current output speed in percent; `None` before the first sample.
    output: Option<f32>,
    /// How long (s) the target has continuously been below the output.
    below_for_s: f32,
}

impl FanSmoother {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget all state; the next [`step`](Self::step) starts from scratch.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Current output speed in percent, if a sample was processed.
    pub fn output_percent(&self) -> Option<u8> {
        self.output.map(to_percent)
    }

    /// Filtered temperature in °C, if a sample was processed.
    pub fn filtered_temp(&self) -> Option<f32> {
        self.filtered_temp
    }

    /// Feed one temperature sample taken `dt_s` seconds after the previous
    /// one and return the fan speed (percent) to apply.
    pub fn step(&mut self, config: &FanConfig, raw_temp: u8, dt_s: f32) -> u8 {
        let tuning = &config.smoothing;
        let raw = raw_temp as f32;
        let target_at = |t: f32| config.speed_for_temp(t.round().clamp(0.0, 255.0) as u8) as f32;

        let (Some(filtered), Some(output)) = (self.filtered_temp, self.output) else {
            return self.restart(raw, target_at(raw));
        };
        if !tuning.enabled {
            return self.restart(raw, target_at(raw));
        }

        let dt = if dt_s.is_finite() {
            dt_s.clamp(0.0, MAX_STEP_S)
        } else {
            0.0
        };

        if raw_temp >= tuning.emergency_temp_c {
            // Safety first: react to the real temperature right now, never slow down.
            self.filtered_temp = Some(raw);
            self.output = Some(output.max(target_at(raw)));
            self.below_for_s = 0.0;
            return to_percent(self.output.unwrap_or(output));
        }

        let tau = if raw > filtered {
            tuning.temp_rise_tau_s
        } else {
            tuning.temp_fall_tau_s
        };
        let alpha = if tau <= 0.0 {
            1.0
        } else {
            1.0 - (-dt / tau).exp()
        };
        let filtered = filtered + alpha * (raw - filtered);
        self.filtered_temp = Some(filtered);

        let target = target_at(filtered);
        let output = if target > output {
            self.below_for_s = 0.0;
            (output + tuning.ramp_up_pct_per_s * dt).min(target)
        } else if target < output {
            self.below_for_s += dt;
            if self.below_for_s >= tuning.spin_down_delay_s {
                (output - tuning.ramp_down_pct_per_s * dt).max(target)
            } else {
                output
            }
        } else {
            self.below_for_s = 0.0;
            output
        };
        self.output = Some(output);
        to_percent(output)
    }

    fn restart(&mut self, raw: f32, target: f32) -> u8 {
        self.filtered_temp = Some(raw);
        self.output = Some(target);
        self.below_for_s = 0.0;
        to_percent(target)
    }
}

fn to_percent(v: f32) -> u8 {
    v.round().clamp(0.0, 100.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fan_curve::{FanCurvePoint, FanMode};

    /// One simulated control tick, matching the daemon's active poll rate.
    const DT: f32 = 1.0;

    fn pt(temp: u8, speed: u8) -> FanCurvePoint {
        FanCurvePoint { temp, speed }
    }

    /// The installed "Balanced" curve on the reporting machine.
    fn balanced() -> FanConfig {
        FanConfig {
            mode: FanMode::CustomCurve,
            min_speed_percent: 0,
            curve: vec![pt(55, 15), pt(70, 35), pt(85, 60), pt(95, 80)],
            ..FanConfig::default()
        }
    }

    /// Run `temps` (one per second) and return the outputs.
    fn run(s: &mut FanSmoother, cfg: &FanConfig, temps: impl IntoIterator<Item = u8>) -> Vec<u8> {
        temps.into_iter().map(|t| s.step(cfg, t, DT)).collect()
    }

    fn direction_reversals(out: &[u8]) -> usize {
        let mut last_dir = 0i8;
        let mut reversals = 0;
        for w in out.windows(2) {
            let dir = (w[1] as i16 - w[0] as i16).signum() as i8;
            if dir != 0 {
                if last_dir != 0 && dir != last_dir {
                    reversals += 1;
                }
                last_dir = dir;
            }
        }
        reversals
    }

    #[test]
    fn first_sample_jumps_to_target() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        assert_eq!(s.step(&cfg, 70, DT), 35);
        assert_eq!(s.output_percent(), Some(35));
        assert_eq!(s.filtered_temp(), Some(70.0));
    }

    #[test]
    fn short_spike_barely_moves_the_fan() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        let idle = run(&mut s, &cfg, [45; 5]);
        assert_eq!(*idle.last().unwrap(), 15);

        // 2 s burst to 85 °C (e.g. app launch), then back to idle.
        let out = run(&mut s, &cfg, [85, 85].into_iter().chain([45; 60]));
        let peak = *out.iter().max().unwrap();
        assert!(peak <= 25, "2 s spike raised the fan to {peak}%");
        // No up/down burst: rises once, then only falls.
        assert!(direction_reversals(&out) <= 1, "outputs: {out:?}");
        assert_eq!(*out.last().unwrap(), 15, "fan settles back to idle");
    }

    #[test]
    fn raw_curve_would_have_surged() {
        // Documents the old behaviour the smoother replaces.
        let cfg = balanced();
        assert_eq!(cfg.speed_for_temp(85), 60);
        assert_eq!(cfg.speed_for_temp(45), 15);
    }

    #[test]
    fn sustained_load_reaches_target_at_ramp_rate() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [45; 3]);
        let out = run(&mut s, &cfg, [85; 40]);
        // Never faster than 5 %/s.
        for w in out.windows(2) {
            assert!(w[1] as i16 - w[0] as i16 <= 5, "step too steep: {out:?}");
        }
        assert_eq!(*out.last().unwrap(), 60, "reaches the curve target");
        let reached = out.iter().position(|&p| p == 60).unwrap();
        assert!(
            (9..=25).contains(&reached),
            "15→60 % should take ~10–25 s, took {reached} s: {out:?}"
        );
    }

    #[test]
    fn oscillating_temperature_does_not_burst() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        // Bursty workload: 50 ↔ 80 °C, 3 s period, for 2 minutes.
        let temps = (0..120).map(|i| if i % 3 == 0 { 80 } else { 50 });
        let out = run(&mut s, &cfg, temps);
        assert!(
            direction_reversals(&out) <= 1,
            "fan changed direction repeatedly: {out:?}"
        );
    }

    #[test]
    fn cooling_holds_for_delay_then_ramps_down_slowly() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [85; 60]);
        assert_eq!(s.output_percent(), Some(60));

        let out = run(&mut s, &cfg, [45; 120]);
        // Delay: unchanged for the first 9 s.
        assert!(out[..9].iter().all(|&p| p == 60), "{out:?}");
        // Then at most 1 %/s.
        for w in out.windows(2) {
            assert!(w[0] as i16 - w[1] as i16 <= 1, "fell too fast: {out:?}");
            assert!(w[1] <= w[0], "rose while cooling: {out:?}");
        }
        assert_eq!(*out.last().unwrap(), 15);
    }

    #[test]
    fn rising_target_resets_spin_down_delay() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [70; 30]);
        assert_eq!(s.output_percent(), Some(35));
        // Cool for 8 s, sustained heat until the target passes the output
        // again, then cool for another 8 s: the delay restarts, so the fan
        // does not slow down during the second cool-off.
        let temps = [45; 8].into_iter().chain([85; 10]).chain([45; 8]);
        let out = run(&mut s, &cfg, temps);
        let peak = out[17];
        assert!(peak > 35, "reheating must raise the fan: {out:?}");
        assert!(out[18..].iter().all(|&p| p == peak), "{out:?}");
    }

    #[test]
    fn emergency_temperature_bypasses_smoothing() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [45; 5]);
        assert_eq!(s.step(&cfg, 95, DT), 80, "instant jump at ≥ 90 °C");
        assert_eq!(s.filtered_temp(), Some(95.0));
    }

    #[test]
    fn emergency_never_lowers_the_fan() {
        let mut cfg = balanced();
        // A curve that is lower at the emergency temperature than below it.
        cfg.curve = vec![pt(50, 90), pt(100, 40)];
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [50; 3]);
        assert_eq!(s.step(&cfg, 95, DT), 90);
    }

    #[test]
    fn disabled_smoothing_follows_raw_temperature() {
        let mut cfg = balanced();
        cfg.smoothing.enabled = false;
        let mut s = FanSmoother::new();
        assert_eq!(run(&mut s, &cfg, [45, 85, 45, 70]), vec![15, 60, 15, 35]);
    }

    #[test]
    fn long_or_invalid_dt_is_bounded() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        s.step(&cfg, 45, DT);
        // 10 minutes of "elapsed time" in one step moves at most MAX_STEP_S of ramp.
        let p = s.step(&cfg, 85, 600.0);
        assert!(p <= 15 + (5.0 * MAX_STEP_S) as u8, "got {p}");
        let before = s.output_percent();
        s.step(&cfg, 85, f32::NAN);
        assert_eq!(s.output_percent(), before, "NaN dt must not move the fan");
    }

    #[test]
    fn reset_starts_over() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [85; 60]);
        s.reset();
        assert_eq!(s.output_percent(), None);
        assert_eq!(s.step(&cfg, 45, DT), 15);
    }

    #[test]
    fn output_respects_min_max_and_offset() {
        let mut cfg = balanced();
        cfg.min_speed_percent = 20;
        cfg.max_speed_percent = 50;
        cfg.offset_speed_percent = 5;
        let mut s = FanSmoother::new();
        assert_eq!(s.step(&cfg, 40, DT), 20, "min applies");
        let out = run(&mut s, &cfg, [85; 60]);
        assert_eq!(*out.last().unwrap(), 50, "max caps");
        assert_eq!(cfg.speed_for_temp(70), 40, "offset adds");
    }

    #[test]
    fn default_tuning_is_valid_and_agreed() {
        let t = FanSmoothing::default();
        assert!(t.validate().is_ok());
        assert!(t.enabled);
        assert_eq!(t.ramp_up_pct_per_s, 5.0);
        assert_eq!(t.ramp_down_pct_per_s, 1.0);
        assert_eq!(t.spin_down_delay_s, 10.0);
        assert_eq!(t.emergency_temp_c, 90);
    }

    #[test]
    fn validate_rejects_bad_tuning() {
        let bad = [
            FanSmoothing {
                ramp_up_pct_per_s: 0.0,
                ..Default::default()
            },
            FanSmoothing {
                ramp_down_pct_per_s: f32::NAN,
                ..Default::default()
            },
            FanSmoothing {
                temp_rise_tau_s: -1.0,
                ..Default::default()
            },
            FanSmoothing {
                temp_fall_tau_s: f32::INFINITY,
                ..Default::default()
            },
            FanSmoothing {
                spin_down_delay_s: 1000.0,
                ..Default::default()
            },
            FanSmoothing {
                emergency_temp_c: 120,
                ..Default::default()
            },
        ];
        for t in bad {
            assert!(t.validate().is_err(), "accepted {t:?}");
        }
    }

    #[test]
    fn partial_toml_uses_defaults() {
        let t: FanSmoothing = toml::from_str("ramp_down_pct_per_s = 2.5").unwrap();
        assert_eq!(t.ramp_down_pct_per_s, 2.5);
        assert_eq!(t.spin_down_delay_s, 10.0);
    }
}
