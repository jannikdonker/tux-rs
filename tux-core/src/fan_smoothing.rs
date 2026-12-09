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
//! 4. A raw temperature that stays at or above `emergency_temp_c` for
//!    `emergency_hold_s` bypasses all of the above and raises the fan to the
//!    curve value immediately. The hold keeps one-second package spikes (which
//!    routinely pass 90 °C on Arrow Lake under burst load) from triggering it.
//!
//! The model is pure (no I/O, no clock): the caller passes the elapsed time.

use serde::{Deserialize, Serialize};

use crate::fan_curve::FanConfig;

/// Largest time step accepted by [`FanSmoother::step`], in seconds.
///
/// Guards against huge jumps after a stalled task or a long sensor-fault hold:
/// one step never moves the output by more than this much time's worth of
/// ramping. (The daemon's monotonic clock does not advance during suspend.)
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
    /// Seconds the raw temperature must stay at or above `emergency_temp_c`
    /// before the bypass engages.
    pub emergency_hold_s: f32,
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
            emergency_hold_s: 3.0,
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
        if !in_range(self.emergency_hold_s, 0.0, 30.0) {
            return Err("smoothing.emergency_hold_s must be 0–30");
        }
        Ok(())
    }
}

/// Stateful fan speed controller. See the module docs.
#[derive(Debug, Clone, Default)]
pub struct FanSmoother {
    /// `None` before the first sample.
    state: Option<State>,
}

#[derive(Debug, Clone, Copy)]
struct State {
    /// Filtered temperature in °C.
    filtered_temp: f32,
    /// Current output speed in percent.
    output: f32,
    /// How long (s) the target has continuously been below the output.
    below_for_s: f32,
    /// How long (s) the raw temperature has been at or above the emergency threshold.
    hot_for_s: f32,
}

impl FanSmoother {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget all state; the next [`step`](Self::step) starts from scratch.
    pub fn reset(&mut self) {
        self.state = None;
    }

    /// Current output speed in percent, if a sample was processed.
    pub fn output_percent(&self) -> Option<u8> {
        self.state.map(|s| to_percent(s.output))
    }

    /// Filtered temperature in °C, if a sample was processed.
    pub fn filtered_temp(&self) -> Option<f32> {
        self.state.map(|s| s.filtered_temp)
    }

    /// Raise the output to at least `percent` because something else (e.g. a
    /// safety fallback) drove the fans there. The fan then comes back down
    /// through the normal delay and ramp instead of dropping in one step.
    /// No effect before the first sample.
    pub fn hold_at_least(&mut self, percent: u8) {
        if let Some(st) = &mut self.state {
            st.output = st.output.max(percent.min(100) as f32);
            st.below_for_s = 0.0;
        }
    }

    /// Feed one temperature sample taken `dt_s` seconds after the previous
    /// one and return the fan speed (percent) to apply.
    pub fn step(&mut self, config: &FanConfig, raw_temp: u8, dt_s: f32) -> u8 {
        let tuning = &config.smoothing;
        let raw = raw_temp as f32;
        let target_at = |t: f32| config.speed_for_temp(t.round().clamp(0.0, 255.0) as u8) as f32;

        let Some(mut st) = self.state.filter(|_| tuning.enabled) else {
            // First sample, or smoothing disabled: follow the curve directly.
            let target = target_at(raw);
            self.state = Some(State {
                filtered_temp: raw,
                output: target,
                below_for_s: 0.0,
                hot_for_s: 0.0,
            });
            return to_percent(target);
        };

        let dt = if dt_s.is_finite() {
            dt_s.clamp(0.0, MAX_STEP_S)
        } else {
            0.0
        };

        let tau = if raw > st.filtered_temp {
            tuning.temp_rise_tau_s
        } else {
            tuning.temp_fall_tau_s
        };
        let alpha = if tau <= 0.0 {
            1.0
        } else {
            1.0 - (-dt / tau).exp()
        };
        st.filtered_temp += alpha * (raw - st.filtered_temp);

        st.hot_for_s = if raw_temp >= tuning.emergency_temp_c {
            st.hot_for_s + dt
        } else {
            0.0
        };

        if raw_temp >= tuning.emergency_temp_c && st.hot_for_s >= tuning.emergency_hold_s {
            // Sustained real heat: follow the raw temperature now, never slow down.
            st.output = st.output.max(target_at(raw));
            st.below_for_s = 0.0;
        } else {
            let target = target_at(st.filtered_temp);
            if target > st.output {
                st.below_for_s = 0.0;
                st.output = (st.output + tuning.ramp_up_pct_per_s * dt).min(target);
            } else if target < st.output {
                st.below_for_s += dt;
                // Only the part of this step past the delay counts as ramp time.
                let ramp_s = (st.below_for_s - tuning.spin_down_delay_s).clamp(0.0, dt);
                st.output = (st.output - tuning.ramp_down_pct_per_s * ramp_s).max(target);
            } else {
                // On target: restart the delay. Keeping it running makes the
                // fan hunt (dip and recover) under steady bursty load.
                st.below_for_s = 0.0;
            }
        }

        // A lowered max (e.g. edited at runtime) applies at once, not after
        // the spin-down delay. Min wins over max, as in `speed_for_temp`.
        let cap = config.max_speed_percent.max(config.min_speed_percent) as f32;
        st.output = st.output.min(cap);

        self.state = Some(st);
        to_percent(st.output)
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
        // Delay: unchanged for the first 10 s.
        assert!(out[..10].iter().all(|&p| p == 60), "{out:?}");
        assert!(
            out[10] < 60,
            "starts slowing right after the delay: {out:?}"
        );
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
    fn sustained_emergency_temperature_bypasses_smoothing() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [45; 5]);
        let out = run(&mut s, &cfg, [95; 3]);
        assert_eq!(out[2], 80, "jump after 3 s at ≥ 90 °C: {out:?}");
    }

    /// Review finding (2026-12-09): a single 1 s package spike past 90 °C
    /// must not trigger the bypass and cause a minute-long surge.
    #[test]
    fn one_second_spike_past_emergency_does_not_burst() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [50; 5]);
        let out = run(&mut s, &cfg, [95].into_iter().chain([50; 60]));
        let peak = *out.iter().max().unwrap();
        assert!(peak <= 25, "1 s spike raised the fan to {peak}%: {out:?}");
        assert_eq!(*out.last().unwrap(), 15);
    }

    #[test]
    fn fan_comes_down_normally_after_emergency() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [50; 5]);
        run(&mut s, &cfg, [95; 5]);
        assert_eq!(s.output_percent(), Some(80));
        let out = run(&mut s, &cfg, [50; 120]);
        assert!(out[..10].iter().all(|&p| p == 80), "holds for the delay");
        for w in out.windows(2) {
            assert!(w[0] as i16 - w[1] as i16 <= 1, "fell too fast: {out:?}");
        }
        assert_eq!(*out.last().unwrap(), 15);
    }

    #[test]
    fn emergency_never_lowers_the_fan() {
        let mut cfg = balanced();
        // A curve that is lower at the emergency temperature than below it.
        cfg.curve = vec![pt(50, 90), pt(100, 40)];
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [50; 3]);
        assert!(run(&mut s, &cfg, [95; 5]).iter().all(|&p| p == 90));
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
    fn emergency_on_first_sample_uses_curve() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        assert_eq!(s.step(&cfg, 95, DT), 80);
    }

    #[test]
    fn lowered_max_applies_immediately() {
        let mut cfg = balanced();
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [85; 30]);
        assert_eq!(s.output_percent(), Some(60));
        cfg.max_speed_percent = 40;
        assert_eq!(s.step(&cfg, 85, DT), 40);
    }

    #[test]
    fn steady_temperature_holds_steady_output() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [45; 3]);
        // Settle on a temperature whose target is not a whole percent.
        let out = run(&mut s, &cfg, [63; 120]);
        let tail = &out[60..];
        assert!(tail.iter().all(|&p| p == tail[0]), "hunting: {tail:?}");
    }

    #[test]
    fn toggling_enabled_restarts_cleanly() {
        let mut cfg = balanced();
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [85; 30]);
        cfg.smoothing.enabled = false;
        assert_eq!(s.step(&cfg, 45, DT), 15, "disabled follows raw");
        cfg.smoothing.enabled = true;
        // Re-enabled: smoothing resumes from the current state, no jump up.
        let out = run(&mut s, &cfg, [45; 5]);
        assert!(out.iter().all(|&p| p == 15), "{out:?}");
    }

    /// The daemon's tick length varies (1 s active, 2 s idle, jitter): the
    /// result must depend on elapsed time, not on the number of ticks.
    #[test]
    fn behaviour_is_independent_of_tick_length() {
        let cfg = balanced();
        // Temperature as a function of time: idle, 20 s load, idle.
        let temp_at = |t: f32| if (6.0..26.0).contains(&t) { 85 } else { 45 };
        let simulate = |dt: f32| {
            let mut s = FanSmoother::new();
            let mut t = 0.0;
            let mut at_even_s = vec![s.step(&cfg, temp_at(0.0), dt)];
            while t < 60.0 {
                // Each step reports the temperature of the interval it covers.
                let p = s.step(&cfg, temp_at(t), dt);
                t += dt;
                if (t % 2.0).abs() < 1e-3 {
                    at_even_s.push(p);
                }
            }
            at_even_s
        };
        let fine = simulate(0.5);
        let coarse = simulate(2.0);
        assert_eq!(fine.len(), coarse.len());
        for (i, (c, f)) in coarse.iter().zip(&fine).enumerate() {
            assert!(
                (*c as i16 - *f as i16).abs() <= 4,
                "t={}s: 2 s ticks {c}% vs 0.5 s ticks {f}%",
                i * 2
            );
        }
    }

    #[test]
    fn zero_tau_disables_the_filter_but_keeps_ramps() {
        let mut cfg = balanced();
        cfg.smoothing.temp_rise_tau_s = 0.0;
        let mut s = FanSmoother::new();
        run(&mut s, &cfg, [45; 3]);
        assert_eq!(s.step(&cfg, 85, DT), 20, "ramp-limited from 15 %");
        assert_eq!(s.filtered_temp(), Some(85.0));
    }

    #[test]
    fn slow_square_wave_stays_within_a_narrow_band() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        // 10 s load / 10 s idle for 5 minutes.
        let temps = (0..300).map(|i| if (i / 10) % 2 == 0 { 85 } else { 50 });
        let out = run(&mut s, &cfg, temps);
        let tail = &out[60..];
        let (lo, hi) = (tail.iter().min().unwrap(), tail.iter().max().unwrap());
        assert!(hi - lo <= 8, "swings {lo}–{hi}%: {tail:?}");
    }

    #[test]
    fn hold_at_least_ramps_back_down() {
        let cfg = balanced();
        let mut s = FanSmoother::new();
        s.hold_at_least(60);
        assert_eq!(s.output_percent(), None, "no state, no effect");
        run(&mut s, &cfg, [45; 3]);
        s.hold_at_least(60);
        let out = run(&mut s, &cfg, [45; 15]);
        assert!(out[..10].iter().all(|&p| p == 60), "{out:?}");
        assert_eq!(out[14], 55, "1 %/s after the delay: {out:?}");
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
        assert_eq!(t.emergency_hold_s, 3.0);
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
            FanSmoothing {
                emergency_hold_s: -1.0,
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
