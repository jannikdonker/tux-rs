//! Fan curve engine: temperature polling, curve interpolation, and PWM control.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use tokio::sync::{broadcast, watch};
use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::cpu::sampler::CpuSampler;
use tux_core::backend::fan::FanBackend;
use tux_core::fan_curve::{FanConfig, FanMode, percent_to_pwm};
use tux_core::fan_smoothing::FanSmoother;

/// Number of consecutive temperature-read failures tolerated before forcing
/// a reduced safety PWM when the engine already has a previously computed setpoint.
const SAFETY_FAILURE_THRESHOLD: u32 = 5;

/// On backends where manual PWM control is continuously re-applied (e.g. Uniwill
/// `tuxedo-uw-fan`), repeated control-loop read failures can cause persistent
/// safety-throttle churn. After this many consecutive failures, the engine
/// suspends CustomCurve and falls back to firmware Auto mode until config/mode changes.
const CUSTOM_CURVE_SUSPEND_FAILURE_THRESHOLD: u32 = 5;

/// Safety fallback duty used after persistent temperature-read failures.
const SAFETY_FAILURE_PERCENT: u8 = 60;

/// Temperatures at or above this value are considered implausible for policy checks.
const IMPLAUSIBLE_TEMP_C: u8 = 110;
/// Number of consecutive implausible readings required before acting on them.
const IMPLAUSIBLE_TEMP_THRESHOLD: u32 = 5;
/// If CPU load is below this percentage, ignore implausible temperatures.
const IMPLAUSIBLE_TEMP_CPU_LOAD_MIN_PERCENT: f32 = 30.0;

/// Preferred hwmon driver names for CPU temperature control input.
const CPU_HWMON_PREFERRED_NAMES: &[&str] = &["coretemp", "k10temp", "zenpower", "cpu_thermal"];

trait CpuLoadSource: Send {
    fn sample_overall(&mut self) -> io::Result<f32>;
}

trait CpuTempSource: Send {
    fn read_temp_celsius(&mut self) -> io::Result<u8>;
}

struct SamplerCpuLoadSource {
    sampler: CpuSampler,
}

impl SamplerCpuLoadSource {
    fn system() -> Self {
        Self {
            sampler: CpuSampler::system(),
        }
    }
}

impl CpuLoadSource for SamplerCpuLoadSource {
    fn sample_overall(&mut self) -> io::Result<f32> {
        self.sampler.sample().map(|s| s.overall)
    }
}

struct HwmonCpuTempSource {
    hwmon_base: PathBuf,
    selected_input: Option<PathBuf>,
}

impl HwmonCpuTempSource {
    #[cfg(not(test))]
    fn system() -> Self {
        Self::new(Path::new("/sys/class/hwmon"))
    }

    #[cfg(test)]
    fn system() -> Self {
        // Keep tests deterministic: default to no hwmon sensor so tests use
        // backend/mocked paths unless they explicitly construct a temp source.
        Self::new(Path::new("/nonexistent"))
    }

    fn new(hwmon_base: &Path) -> Self {
        Self {
            hwmon_base: hwmon_base.to_path_buf(),
            selected_input: None,
        }
    }

    fn discover_input(&self) -> io::Result<PathBuf> {
        let mut candidates: Vec<(usize, PathBuf)> = Vec::new();
        for entry in std::fs::read_dir(&self.hwmon_base)? {
            let entry = entry?;
            let path = entry.path();
            let name_path = path.join("name");
            let Ok(name_raw) = std::fs::read_to_string(&name_path) else {
                continue;
            };
            let name = name_raw.trim();
            let Some(priority) = CPU_HWMON_PREFERRED_NAMES.iter().position(|n| *n == name) else {
                continue;
            };
            if let Some(input) = Self::pick_temp_input(&path) {
                candidates.push((priority, input));
            }
        }
        candidates.sort_by_key(|(priority, _)| *priority);
        candidates
            .into_iter()
            .map(|(_, input)| input)
            .next()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "no preferred CPU hwmon sensor found",
                )
            })
    }

    fn pick_temp_input(hwmon_dir: &Path) -> Option<PathBuf> {
        // Prefer package/tdie style labels if present.
        let mut fallback: Option<PathBuf> = None;
        let entries = std::fs::read_dir(hwmon_dir).ok()?;
        for entry in entries.flatten() {
            let p = entry.path();
            let Some(file_name) = p.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !file_name.starts_with("temp") || !file_name.ends_with("_input") {
                continue;
            }
            if fallback.is_none() {
                fallback = Some(p.clone());
            }
            let base = file_name.trim_end_matches("_input");
            let label_path = hwmon_dir.join(format!("{base}_label"));
            let Ok(label_raw) = std::fs::read_to_string(label_path) else {
                continue;
            };
            let label = label_raw.trim().to_ascii_lowercase();
            if label.contains("package") || label.contains("tdie") || label.contains("tctl") {
                return Some(p);
            }
        }
        fallback
    }
}

impl CpuTempSource for HwmonCpuTempSource {
    fn read_temp_celsius(&mut self) -> io::Result<u8> {
        if self.selected_input.is_none() {
            self.selected_input = Some(self.discover_input()?);
        }

        let read_path = self
            .selected_input
            .clone()
            .expect("selected_input set above");
        let raw = match std::fs::read_to_string(&read_path) {
            Ok(v) => v,
            Err(e) => {
                // Re-discover once in case hwmon indices changed after resume/reload.
                self.selected_input = None;
                let refreshed = self.discover_input()?;
                self.selected_input = Some(refreshed.clone());
                std::fs::read_to_string(refreshed).map_err(|_| e)?
            }
        };

        let milli: i32 = raw
            .trim()
            .parse()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok((milli / 1000).clamp(0, u8::MAX as i32) as u8)
    }
}

/// State of the CustomCurve control loop, reset when CustomCurve is entered.
#[derive(Debug, Default)]
struct CurveState {
    /// Temperature filter and ramp limiter producing the fan speed.
    smoother: FanSmoother,
    /// When the smoother was last stepped, to measure the elapsed time.
    last_tick: Option<Instant>,
    /// Last PWM written by the curve; held on transient sensor faults.
    last_pwm: Option<u8>,
    consecutive_implausible_temps: u32,
    consecutive_write_failures: u32,
    /// CustomCurve gave up after repeated faults and handed fans to firmware.
    suspended: bool,
}

impl CurveState {
    /// Forget fault bookkeeping (after a config change) but keep the fan
    /// speed state, so the new config is approached smoothly.
    fn clear_faults(&mut self) {
        if self.suspended {
            // Firmware drove the fans meanwhile: the old speed state is stale.
            *self = Self::default();
            return;
        }
        self.consecutive_implausible_temps = 0;
        self.consecutive_write_failures = 0;
    }
}

/// Core fan control loop: polls temperature, interpolates curve, writes PWM.
pub struct FanCurveEngine {
    backend: Arc<dyn FanBackend>,
    config_rx: watch::Receiver<FanConfig>,
    /// Per-fan manual PWM setpoints. Updated by D-Bus `set_fan_speed` calls.
    /// Only used when `backend.requires_manual_reapply()` is true.
    manual_pwms_rx: watch::Receiver<Vec<u8>>,
    /// Shared counter of consecutive temperature-read failures (reset on success).
    consecutive_failures: Arc<AtomicU32>,
    cpu_load_source: Mutex<Box<dyn CpuLoadSource>>,
    cpu_temp_source: Mutex<Box<dyn CpuTempSource>>,
}

impl FanCurveEngine {
    pub fn new(backend: Arc<dyn FanBackend>, config_rx: watch::Receiver<FanConfig>) -> Self {
        let (_, manual_pwms_rx) = watch::channel(Vec::new());
        Self::new_with_manual_pwms_and_cpu_load_source(
            backend,
            config_rx,
            manual_pwms_rx,
            Box::new(SamplerCpuLoadSource::system()),
            Box::new(HwmonCpuTempSource::system()),
        )
    }

    /// Create an engine wired to a manual-PWM watch channel.
    ///
    /// Used by `main.rs` to wire the D-Bus `set_fan_speed` handler to the
    /// engine so Inwill's EC-override workaround can re-apply setpoints each tick.
    pub fn new_with_manual_pwms(
        backend: Arc<dyn FanBackend>,
        config_rx: watch::Receiver<FanConfig>,
        manual_pwms_rx: watch::Receiver<Vec<u8>>,
    ) -> Self {
        Self::new_with_manual_pwms_and_cpu_load_source(
            backend,
            config_rx,
            manual_pwms_rx,
            Box::new(SamplerCpuLoadSource::system()),
            Box::new(HwmonCpuTempSource::system()),
        )
    }

    /// Create an engine wired to a manual-PWM watch channel without hwmon CPU
    /// temperature discovery.
    ///
    /// This is intended for deterministic integration tests where the backend
    /// controls the temperature source and host hwmon devices must not affect
    /// fan-health transitions.
    pub fn new_with_manual_pwms_no_hwmon(
        backend: Arc<dyn FanBackend>,
        config_rx: watch::Receiver<FanConfig>,
        manual_pwms_rx: watch::Receiver<Vec<u8>>,
    ) -> Self {
        Self::new_with_manual_pwms_and_cpu_load_source(
            backend,
            config_rx,
            manual_pwms_rx,
            Box::new(SamplerCpuLoadSource::system()),
            Box::new(HwmonCpuTempSource::new(Path::new("/nonexistent"))),
        )
    }

    fn new_with_manual_pwms_and_cpu_load_source(
        backend: Arc<dyn FanBackend>,
        config_rx: watch::Receiver<FanConfig>,
        manual_pwms_rx: watch::Receiver<Vec<u8>>,
        cpu_load_source: Box<dyn CpuLoadSource>,
        cpu_temp_source: Box<dyn CpuTempSource>,
    ) -> Self {
        Self {
            backend,
            config_rx,
            manual_pwms_rx,
            consecutive_failures: Arc::new(AtomicU32::new(0)),
            cpu_load_source: Mutex::new(cpu_load_source),
            cpu_temp_source: Mutex::new(cpu_temp_source),
        }
    }

    /// Return an `Arc` handle to the consecutive-failure counter.
    ///
    /// Callers (e.g. the D-Bus layer) clone this to observe engine health
    /// without needing a direct reference to the engine itself.
    pub fn failure_counter(&self) -> Arc<AtomicU32> {
        self.consecutive_failures.clone()
    }

    /// Run the engine until a shutdown signal is received.
    pub async fn run(&mut self, mut shutdown: broadcast::Receiver<()>) {
        let mut state = CurveState::default();
        let mut current_mode = FanMode::Auto;
        let mut last_config: Option<FanConfig> = None;

        loop {
            let config = self.config_rx.borrow_and_update().clone();

            // Detect config changes by value comparison — eliminates the
            // TOCTOU race between has_changed() and borrow_and_update().
            // The smoother keeps its state so a new curve (e.g. a profile
            // switch) is approached with the usual ramp instead of a jump.
            if last_config.as_ref() != Some(&config) {
                debug!("fan config changed");
                state.clear_faults();
                last_config = Some(config.clone());
            }

            // Mode change handling.
            if config.mode != current_mode {
                info!("fan mode changed: {:?} → {:?}", current_mode, config.mode);
                match config.mode {
                    FanMode::Auto => self.set_all_auto(),
                    FanMode::Manual => {
                        // Setpoints will be read from manual_pwms_rx; no local state to clear.
                        state.consecutive_write_failures = 0;
                    }
                    FanMode::CustomCurve => {
                        // The fans were driven by something else: start over.
                        state = CurveState::default();
                    }
                }
                current_mode = config.mode;
            }

            let poll_ms = match current_mode {
                FanMode::Auto => config.idle_poll_ms,
                FanMode::Manual => {
                    // On backends where the EC periodically restores its own fan
                    // table (e.g. Inwill tuxedo_uw_fan), re-apply the user's
                    // setpoints on every idle tick. Other backends are single-write.
                    if self.backend.requires_manual_reapply() {
                        let pwms = self.manual_pwms_rx.borrow();
                        if !pwms.is_empty() {
                            for (i, &pwm) in pwms.iter().enumerate() {
                                if let Err(e) = self.backend.write_pwm(i as u8, pwm) {
                                    warn!("failed to re-apply manual PWM to fan {i}: {e}");
                                }
                            }
                        }
                    }
                    config.idle_poll_ms
                }
                FanMode::CustomCurve => {
                    if state.suspended {
                        config.idle_poll_ms
                    } else {
                        self.tick_custom_curve(&config, &mut state)
                    }
                }
            };

            tokio::select! {
                _ = tokio::time::sleep(tokio::time::Duration::from_millis(poll_ms)) => {}
                _ = self.config_rx.changed() => {
                    debug!("config change detected, re-evaluating");
                    continue;
                }
                _ = shutdown.recv() => {
                    info!("fan engine shutting down, restoring auto mode");
                    self.set_all_auto();
                    return;
                }
            }
        }
    }

    /// Execute one CustomCurve tick. Returns the poll interval to use.
    ///
    /// The curve is evaluated through [`FanSmoother`], which filters the
    /// temperature and limits how fast the fan speed may change, so the loop
    /// polls at the steady `active_poll_ms` rate to keep ramps smooth.
    ///
    /// PWM is always re-written on every tick. Some ECs (notably Uniwill with
    /// universal fan tables) run their own internal ramp-up loop and will
    /// override a stale PWM value within seconds.
    fn tick_custom_curve(&self, config: &FanConfig, state: &mut CurveState) -> u64 {
        let temp = match self.read_control_temp() {
            Ok(t) => {
                self.consecutive_failures.store(0, Ordering::Relaxed);
                t
            }
            Err(e) => {
                let n = self.consecutive_failures.fetch_add(1, Ordering::Relaxed) + 1;
                if self.backend.requires_manual_reapply()
                    && n >= CUSTOM_CURVE_SUSPEND_FAILURE_THRESHOLD
                {
                    warn!(
                        "failed to read temperature repeatedly ({e}); suspending CustomCurve and falling back to Auto after {n} consecutive failures"
                    );
                    self.set_all_auto();
                    state.suspended = true;
                    return config.idle_poll_ms;
                }
                if n < SAFETY_FAILURE_THRESHOLD
                    && let Some(pwm) = state.last_pwm
                {
                    warn!(
                        "failed to read temperature: {e}, keeping previous PWM {pwm} on transient failure {n}/{SAFETY_FAILURE_THRESHOLD}"
                    );
                    self.set_all_pwm(pwm);
                    return config.active_poll_ms;
                }
                warn!(
                    "failed to read temperature: {e}, setting {SAFETY_FAILURE_PERCENT}% safety after consecutive failure {n}"
                );
                self.set_all_percent(SAFETY_FAILURE_PERCENT);
                // Leave the safety speed through the normal delay and ramp
                // once the sensor recovers, not with a sudden drop.
                state.smoother.hold_at_least(SAFETY_FAILURE_PERCENT);
                return config.active_poll_ms;
            }
        };

        if temp >= IMPLAUSIBLE_TEMP_C {
            state.consecutive_implausible_temps += 1;
            // A stopped fan (zero-RPM) is never "kept" on a suspicious reading:
            // with the real temperature unknown, the fan must not stay off.
            let held_pwm = state.last_pwm.filter(|&p| p > 0);
            let n = state.consecutive_implausible_temps;
            let cpu_load = self.sample_cpu_load_percent().unwrap_or(100.0);
            if cpu_load < IMPLAUSIBLE_TEMP_CPU_LOAD_MIN_PERCENT {
                if let Some(pwm) = held_pwm {
                    warn!(
                        "implausible temperature {temp}°C with low CPU load {cpu_load:.1}%: keeping previous PWM {pwm}"
                    );
                    self.set_all_pwm(pwm);
                    return config.active_poll_ms;
                }
                warn!(
                    "implausible temperature {temp}°C with low CPU load {cpu_load:.1}% but no previous PWM available"
                );
            }

            if n < IMPLAUSIBLE_TEMP_THRESHOLD {
                if let Some(pwm) = held_pwm {
                    warn!(
                        "implausible temperature {temp}°C observed {n}/{IMPLAUSIBLE_TEMP_THRESHOLD}: keeping previous PWM {pwm}"
                    );
                    self.set_all_pwm(pwm);
                    return config.active_poll_ms;
                }
            } else {
                warn!(
                    "implausible temperature {temp}°C persisted for {n} samples (CPU load {cpu_load:.1}%), acting on value"
                );
            }
        } else {
            state.consecutive_implausible_temps = 0;
        }

        let now = Instant::now();
        let dt_s = state
            .last_tick
            .map_or(0.0, |t| now.duration_since(t).as_secs_f32());
        state.last_tick = Some(now);

        let speed = state.smoother.step(config, temp, dt_s);
        let pwm = percent_to_pwm(speed);
        if state.last_pwm != Some(pwm) {
            debug!(
                "temp={temp}°C filtered={:.1}°C → speed={speed}% → pwm={pwm}{}",
                state.smoother.filtered_temp().unwrap_or(temp as f32),
                if state.smoother.is_stopped() {
                    " (zero-RPM: stopped)"
                } else {
                    ""
                }
            );
        }
        state.last_pwm = Some(pwm);

        // Always write PWM — the EC may override stale values.
        let num_fans = self.backend.num_fans();
        let mut write_errors = 0u32;
        for i in 0..num_fans {
            if let Err(e) = self.backend.write_pwm(i, pwm) {
                write_errors += 1;
                warn!("failed to write PWM to fan {i}: {e}");
            }
        }

        if write_errors == 0 {
            state.consecutive_write_failures = 0;
        } else {
            state.consecutive_write_failures += 1;
            if self.backend.requires_manual_reapply()
                && state.consecutive_write_failures >= CUSTOM_CURVE_SUSPEND_FAILURE_THRESHOLD
            {
                warn!(
                    "failed to write PWM repeatedly ({} consecutive ticks); suspending CustomCurve and falling back to Auto",
                    state.consecutive_write_failures
                );
                self.set_all_auto();
                state.suspended = true;
                return config.idle_poll_ms;
            }
        }

        config.active_poll_ms
    }

    fn sample_cpu_load_percent(&self) -> io::Result<f32> {
        let mut source = self
            .cpu_load_source
            .lock()
            .map_err(|_| io::Error::other("cpu load source lock poisoned"))?;
        source.sample_overall()
    }

    fn read_control_temp(&self) -> io::Result<u8> {
        let hwmon_temp = {
            let mut source = self
                .cpu_temp_source
                .lock()
                .map_err(|_| io::Error::other("cpu temp source lock poisoned"))?;
            source.read_temp_celsius()
        };

        match hwmon_temp {
            Ok(t) => Ok(t),
            Err(hwmon_err) => match self.backend.read_temp() {
                Ok(t) => {
                    warn!(
                        "CPU hwmon temp read failed ({hwmon_err}), falling back to backend temperature"
                    );
                    Ok(t)
                }
                Err(backend_err) => Err(io::Error::new(
                    backend_err.kind(),
                    format!(
                        "hwmon temp read failed ({hwmon_err}); backend temp read failed ({backend_err})"
                    ),
                )),
            },
        }
    }

    fn set_all_auto(&self) {
        let num_fans = self.backend.num_fans();
        for i in 0..num_fans {
            if let Err(e) = self.backend.set_auto(i) {
                warn!("failed to set auto mode for fan {i}: {e}");
            }
        }
    }

    fn set_all_percent(&self, percent: u8) {
        let pwm = percent_to_pwm(percent);
        self.set_all_pwm(pwm);
    }

    fn set_all_pwm(&self, pwm: u8) {
        let num_fans = self.backend.num_fans();
        for i in 0..num_fans {
            if let Err(e) = self.backend.write_pwm(i, pwm) {
                warn!("failed to write PWM to fan {i}: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::fs;
    use tux_core::fan_curve::FanCurvePoint;
    use tux_core::fan_smoothing::FanSmoothing;
    use tux_core::mock::fan::MockFanBackend;

    struct MockCpuLoadSource {
        loads: VecDeque<f32>,
    }

    struct MockCpuTempSource {
        temps: VecDeque<io::Result<u8>>,
    }

    struct ManualReapplyMockBackend {
        inner: MockFanBackend,
    }

    struct ManualReapplyWriteFailBackend {
        inner: MockFanBackend,
    }

    impl ManualReapplyMockBackend {
        fn new(num_fans: u8) -> Self {
            Self {
                inner: MockFanBackend::new(num_fans),
            }
        }

        fn set_fail_temp(&self, fail: bool) {
            self.inner.set_fail_temp(fail);
        }

        fn write_pwm(&self, fan_index: u8, pwm: u8) -> io::Result<()> {
            self.inner.write_pwm(fan_index, pwm)
        }

        fn read_pwm(&self, fan_index: u8) -> io::Result<u8> {
            self.inner.read_pwm(fan_index)
        }

        fn is_auto(&self, fan_index: u8) -> bool {
            self.inner.is_auto(fan_index)
        }
    }

    impl FanBackend for ManualReapplyMockBackend {
        fn read_temp(&self) -> io::Result<u8> {
            self.inner.read_temp()
        }

        fn write_pwm(&self, fan_index: u8, pwm: u8) -> io::Result<()> {
            self.inner.write_pwm(fan_index, pwm)
        }

        fn read_pwm(&self, fan_index: u8) -> io::Result<u8> {
            self.inner.read_pwm(fan_index)
        }

        fn set_auto(&self, fan_index: u8) -> io::Result<()> {
            self.inner.set_auto(fan_index)
        }

        fn read_fan_rpm(&self, fan_index: u8) -> io::Result<u16> {
            self.inner.read_fan_rpm(fan_index)
        }

        fn num_fans(&self) -> u8 {
            self.inner.num_fans()
        }

        fn requires_manual_reapply(&self) -> bool {
            true
        }
    }

    impl ManualReapplyWriteFailBackend {
        fn new(num_fans: u8) -> Self {
            Self {
                inner: MockFanBackend::new(num_fans),
            }
        }

        fn read_pwm(&self, fan_index: u8) -> io::Result<u8> {
            self.inner.read_pwm(fan_index)
        }

        fn is_auto(&self, fan_index: u8) -> bool {
            self.inner.is_auto(fan_index)
        }
    }

    impl FanBackend for ManualReapplyWriteFailBackend {
        fn read_temp(&self) -> io::Result<u8> {
            self.inner.read_temp()
        }

        fn write_pwm(&self, _fan_index: u8, _pwm: u8) -> io::Result<()> {
            Err(io::Error::other("simulated pwm write failure"))
        }

        fn read_pwm(&self, fan_index: u8) -> io::Result<u8> {
            self.inner.read_pwm(fan_index)
        }

        fn set_auto(&self, fan_index: u8) -> io::Result<()> {
            self.inner.set_auto(fan_index)
        }

        fn read_fan_rpm(&self, fan_index: u8) -> io::Result<u16> {
            self.inner.read_fan_rpm(fan_index)
        }

        fn num_fans(&self) -> u8 {
            self.inner.num_fans()
        }

        fn requires_manual_reapply(&self) -> bool {
            true
        }
    }

    impl MockCpuLoadSource {
        fn with_loads(loads: &[f32]) -> Self {
            Self {
                loads: loads.iter().copied().collect(),
            }
        }
    }

    impl MockCpuTempSource {
        fn with_temps(temps: Vec<io::Result<u8>>) -> Self {
            Self {
                temps: temps.into(),
            }
        }
    }

    impl CpuLoadSource for MockCpuLoadSource {
        fn sample_overall(&mut self) -> io::Result<f32> {
            Ok(self.loads.pop_front().unwrap_or(100.0))
        }
    }

    impl CpuTempSource for MockCpuTempSource {
        fn read_temp_celsius(&mut self) -> io::Result<u8> {
            self.temps.pop_front().unwrap_or_else(|| {
                Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "no mocked cpu temp",
                ))
            })
        }
    }

    fn engine_with_loads(
        backend: Arc<MockFanBackend>,
        config_rx: watch::Receiver<FanConfig>,
        loads: &[f32],
    ) -> FanCurveEngine {
        let (_, manual_pwms_rx) = watch::channel(Vec::new());
        FanCurveEngine::new_with_manual_pwms_and_cpu_load_source(
            backend,
            config_rx,
            manual_pwms_rx,
            Box::new(MockCpuLoadSource::with_loads(loads)),
            Box::new(MockCpuTempSource::with_temps(vec![])),
        )
    }

    fn engine_with_sources(
        backend: Arc<MockFanBackend>,
        config_rx: watch::Receiver<FanConfig>,
        loads: &[f32],
        temps: Vec<io::Result<u8>>,
    ) -> FanCurveEngine {
        let (_, manual_pwms_rx) = watch::channel(Vec::new());
        FanCurveEngine::new_with_manual_pwms_and_cpu_load_source(
            backend,
            config_rx,
            manual_pwms_rx,
            Box::new(MockCpuLoadSource::with_loads(loads)),
            Box::new(MockCpuTempSource::with_temps(temps)),
        )
    }

    fn test_config() -> FanConfig {
        FanConfig {
            active_poll_ms: 10,
            idle_poll_ms: 50,
            ..FanConfig::default()
        }
    }

    /// Wait for the engine to process at least one tick.
    async fn settle() {
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn custom_curve_writes_correct_pwm() {
        let backend = Arc::new(MockFanBackend::new(2));
        backend.set_temp(70); // 70°C → between 50→30% and 75→70% = 62%

        let (_config_tx, config_rx) = watch::channel(test_config());
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);

        let engine_backend = backend.clone();
        let handle = tokio::spawn(async move {
            let mut engine = FanCurveEngine::new(engine_backend, config_rx);
            engine.run(shutdown_rx).await;
        });

        settle().await;

        // Read PWM before shutdown (shutdown restores auto which clears PWM).
        let pwm = backend.read_pwm(0).unwrap();
        let pwm1 = backend.read_pwm(1).unwrap();

        drop(shutdown_tx);
        handle.await.unwrap();

        // 62% → pwm = (62 * 255 + 50) / 100 = 158
        assert_eq!(pwm, 158, "fan0 PWM should be 158 for 70°C");
        assert_eq!(pwm1, 158, "fan1 PWM should be 158 for 70°C");
    }

    /// Config with the production poll rate, for paused-time smoothing tests.
    fn smooth_config() -> FanConfig {
        FanConfig {
            min_speed_percent: 0,
            ..FanConfig::default()
        }
    }

    fn spawn_engine(
        backend: Arc<MockFanBackend>,
        config_rx: watch::Receiver<FanConfig>,
    ) -> (broadcast::Sender<()>, tokio::task::JoinHandle<()>) {
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);
        let handle = tokio::spawn(async move {
            let mut engine = FanCurveEngine::new(backend, config_rx);
            engine.run(shutdown_rx).await;
        });
        (shutdown_tx, handle)
    }

    /// Sample fan 0's PWM once per (virtual) second while `temps` play out.
    async fn sample_pwm(backend: &MockFanBackend, temps: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(temps.len());
        for &t in temps {
            backend.set_temp(t);
            tokio::time::sleep(tokio::time::Duration::from_millis(1000)).await;
            out.push(backend.read_pwm(0).unwrap());
        }
        out
    }

    fn direction_reversals(out: &[u8]) -> usize {
        let dirs: Vec<i16> = out
            .windows(2)
            .map(|w| (w[1] as i16 - w[0] as i16).signum())
            .filter(|&d| d != 0)
            .collect();
        dirs.windows(2).filter(|w| w[0] != w[1]).count()
    }

    /// Regression (2026-12-09): a 2 s CPU temperature spike used to drive the
    /// fans straight to the curve value and back, an audible burst.
    #[tokio::test(start_paused = true)]
    async fn short_temperature_spike_does_not_burst() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(50);
        let (_config_tx, config_rx) = watch::channel(smooth_config());
        let (shutdown_tx, handle) = spawn_engine(backend.clone(), config_rx);
        // Offset sampling from the engine's ticks.
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

        let idle = sample_pwm(&backend, &[50; 5]).await;
        assert_eq!(*idle.last().unwrap(), percent_to_pwm(30));

        let mut temps = vec![85, 85];
        temps.extend([50; 60]);
        let out = sample_pwm(&backend, &temps).await;

        let peak = *out.iter().max().unwrap();
        assert!(peak > percent_to_pwm(30), "spike was ignored: {out:?}");
        // The raw curve says 86 % at 85 °C.
        assert!(
            peak < percent_to_pwm(60),
            "spike drove fan to pwm {peak}: {out:?}"
        );
        assert!(direction_reversals(&out) <= 1, "fan burst: {out:?}");
        assert_eq!(*out.last().unwrap(), percent_to_pwm(30), "{out:?}");

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    /// Bursty workload (85/50 °C alternating every 2–3 s): the fan settles
    /// at a steady speed instead of chasing every burst.
    #[tokio::test(start_paused = true)]
    async fn alternating_bursts_settle_to_steady_speed() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(50);
        let (_config_tx, config_rx) = watch::channel(smooth_config());
        let (shutdown_tx, handle) = spawn_engine(backend.clone(), config_rx);
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

        let temps: Vec<u8> = (0..90).map(|i| if i % 5 < 2 { 85 } else { 50 }).collect();
        let out = sample_pwm(&backend, &temps).await;
        let tail = &out[30..];
        let (lo, hi) = (*tail.iter().min().unwrap(), *tail.iter().max().unwrap());
        assert!(
            hi - lo <= percent_to_pwm(5),
            "fan swings pwm {lo}–{hi}: {tail:?}"
        );
        assert!(
            direction_reversals(tail) <= 2,
            "fan chases bursts: {tail:?}"
        );

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    /// Zero-RPM through the engine: stopped at idle, started by sustained
    /// load straight at the start speed, never written in the stall range.
    #[tokio::test(start_paused = true)]
    async fn zero_rpm_stops_at_idle_and_starts_under_load() {
        let backend = Arc::new(MockFanBackend::new(2));
        backend.set_temp(40);
        let config = FanConfig {
            zero_rpm: Some(tux_core::fan_smoothing::ZeroRpm::default()),
            ..smooth_config()
        };
        let (_config_tx, config_rx) = watch::channel(config);
        let (shutdown_tx, handle) = spawn_engine(backend.clone(), config_rx);
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

        let idle = sample_pwm(&backend, &[40; 10]).await;
        assert!(idle.iter().all(|&p| p == 0), "spins at idle: {idle:?}");
        assert_eq!(backend.read_pwm(1).unwrap(), 0, "second fan too");

        let spike = sample_pwm(&backend, &[85, 85, 40, 40, 40, 40, 40, 40]).await;
        assert!(
            spike.iter().all(|&p| p == 0),
            "spike started fan: {spike:?}"
        );

        let load = sample_pwm(&backend, &[85; 30]).await;
        let stall_max = percent_to_pwm(20);
        assert!(
            load.iter().all(|&p| p == 0 || p >= stall_max),
            "stall range written: {load:?}"
        );
        assert!(*load.last().unwrap() > stall_max, "{load:?}");

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    /// Review finding (Stage 4): an implausible reading at low CPU load used
    /// to "keep the previous PWM", which is 0 while zero-RPM has the fan
    /// stopped, leaving the fans off with the real temperature unknown.
    #[tokio::test(start_paused = true)]
    async fn implausible_temp_while_stopped_starts_the_fan() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(40);
        let config = FanConfig {
            zero_rpm: Some(tux_core::fan_smoothing::ZeroRpm::default()),
            ..smooth_config()
        };
        let (_config_tx, config_rx) = watch::channel(config);
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);
        let mut engine = engine_with_loads(backend.clone(), config_rx, &[5.0; 200]);
        let handle = tokio::spawn(async move { engine.run(shutdown_rx).await });
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

        let idle = sample_pwm(&backend, &[40; 5]).await;
        assert!(idle.iter().all(|&p| p == 0), "{idle:?}");

        let stuck = sample_pwm(&backend, &[120; 10]).await;
        assert!(
            *stuck.last().unwrap() > 0,
            "fans stayed off on a stuck sensor: {stuck:?}"
        );

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn sustained_heat_ramps_up_gradually() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(50);
        let (_config_tx, config_rx) = watch::channel(smooth_config());
        let (shutdown_tx, handle) = spawn_engine(backend.clone(), config_rx);
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

        let out = sample_pwm(&backend, &[80; 30]).await;
        // 5 %/s ≈ 13 PWM steps per second, plus rounding.
        for w in out.windows(2) {
            assert!(w[1] as i16 - w[0] as i16 <= 14, "too steep: {out:?}");
        }
        // 80 °C → 76 %.
        assert_eq!(*out.last().unwrap(), percent_to_pwm(76), "{out:?}");

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn min_speed_overrides_low_curve_value() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(10); // 10°C → curve says 4%, but min_speed = 25%

        let (_config_tx, config_rx) = watch::channel(test_config());
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);

        let engine_backend = backend.clone();
        let handle = tokio::spawn(async move {
            let mut engine = FanCurveEngine::new(engine_backend, config_rx);
            engine.run(shutdown_rx).await;
        });

        settle().await;

        // Read before shutdown (shutdown restores auto which clears PWM).
        let pwm = backend.read_pwm(0).unwrap();

        drop(shutdown_tx);
        handle.await.unwrap();

        // min_speed_percent = 25 → pwm = (25 * 255 + 50) / 100 = 64
        assert_eq!(pwm, 64, "min speed should override curve value of 0%");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mode_switch_to_auto_calls_set_auto() {
        let backend = Arc::new(MockFanBackend::new(2));
        backend.set_temp(70);

        let config = test_config();
        let (config_tx, config_rx) = watch::channel(config.clone());
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);

        let engine_backend = backend.clone();
        let handle = tokio::spawn(async move {
            let mut engine = FanCurveEngine::new(engine_backend, config_rx);
            engine.run(shutdown_rx).await;
        });

        // Let CustomCurve run to write PWM.
        settle().await;
        assert!(!backend.is_auto(0), "should be manual after curve write");

        // Switch to Auto.
        let mut auto_config = config;
        auto_config.mode = FanMode::Auto;
        config_tx.send(auto_config).unwrap();
        settle().await;

        assert!(backend.is_auto(0), "fan0 should be auto");
        assert!(backend.is_auto(1), "fan1 should be auto");

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn config_change_takes_effect() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(50); // 50°C → default curve = 30%

        let (config_tx, config_rx) = watch::channel(test_config());
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);

        let engine_backend = backend.clone();
        let handle = tokio::spawn(async move {
            let mut engine = FanCurveEngine::new(engine_backend, config_rx);
            engine.run(shutdown_rx).await;
        });

        // First tick at 50°C: 30% > min 25% → 30% → pwm 77.
        settle().await;
        assert_eq!(backend.read_pwm(0).unwrap(), 77);

        // Change curve to always 80%.
        let new_config = FanConfig {
            curve: vec![FanCurvePoint { temp: 0, speed: 80 }],
            min_speed_percent: 0,
            active_poll_ms: 10,
            idle_poll_ms: 10,
            smoothing: FanSmoothing {
                enabled: false,
                ..FanSmoothing::default()
            },
            ..FanConfig::default()
        };
        config_tx.send(new_config).unwrap();
        settle().await;

        // 80% → pwm 204
        assert_eq!(backend.read_pwm(0).unwrap(), 204);

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn shutdown_restores_auto() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(70);

        let (_config_tx, config_rx) = watch::channel(test_config());
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);

        let engine_backend = backend.clone();
        let handle = tokio::spawn(async move {
            let mut engine = FanCurveEngine::new(engine_backend, config_rx);
            engine.run(shutdown_rx).await;
        });

        settle().await;
        assert!(!backend.is_auto(0));

        drop(shutdown_tx);
        handle.await.unwrap();

        assert!(backend.is_auto(0), "shutdown should restore auto mode");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn transient_temp_read_failure_keeps_last_pwm() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(50);

        let (_config_tx, config_rx) = watch::channel(test_config());
        let engine = FanCurveEngine::new(backend.clone(), config_rx);
        let config = test_config();
        let mut state = CurveState {
            last_pwm: Some(77),
            ..CurveState::default()
        };

        backend.write_pwm(0, 77).unwrap();
        backend.set_fail_temp(true);
        let poll_ms = engine.tick_custom_curve(&config, &mut state);

        assert_eq!(poll_ms, config.active_poll_ms);
        assert_eq!(backend.read_pwm(0).unwrap(), 77);
        assert_eq!(engine.failure_counter().load(Ordering::Relaxed), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn repeated_temp_read_failure_sets_reduced_safety_speed() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(50);

        let (_config_tx, config_rx) = watch::channel(test_config());
        let engine = FanCurveEngine::new(backend.clone(), config_rx);
        let config = test_config();
        let mut state = CurveState {
            last_pwm: Some(77),
            ..CurveState::default()
        };

        backend.write_pwm(0, 77).unwrap();
        backend.set_fail_temp(true);

        engine.tick_custom_curve(&config, &mut state);
        assert_eq!(backend.read_pwm(0).unwrap(), 77);

        engine.tick_custom_curve(&config, &mut state);
        assert_eq!(backend.read_pwm(0).unwrap(), 77);

        engine.tick_custom_curve(&config, &mut state);
        assert_eq!(backend.read_pwm(0).unwrap(), 77);

        engine.tick_custom_curve(&config, &mut state);
        assert_eq!(backend.read_pwm(0).unwrap(), 77);

        engine.tick_custom_curve(&config, &mut state);
        assert_eq!(backend.read_pwm(0).unwrap(), 153);
        assert_eq!(engine.failure_counter().load(Ordering::Relaxed), 5);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn implausible_temp_with_low_cpu_load_keeps_previous_pwm() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(120);

        let (_config_tx, config_rx) = watch::channel(test_config());
        let engine = engine_with_loads(backend.clone(), config_rx, &[10.0]);
        let config = test_config();
        let mut state = CurveState {
            last_pwm: Some(77),
            ..CurveState::default()
        };

        backend.write_pwm(0, 77).unwrap();
        let _ = engine.tick_custom_curve(&config, &mut state);

        assert_eq!(backend.read_pwm(0).unwrap(), 77);
        assert_eq!(state.consecutive_implausible_temps, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn implausible_temp_requires_five_consecutive_with_high_cpu_load() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(120);

        let (_config_tx, config_rx) = watch::channel(test_config());
        let engine = engine_with_loads(backend.clone(), config_rx, &[90.0, 90.0, 90.0, 90.0, 90.0]);
        let config = test_config();
        let mut state = CurveState {
            last_pwm: Some(77),
            ..CurveState::default()
        };

        backend.write_pwm(0, 77).unwrap();

        for _ in 0..4 {
            let _ = engine.tick_custom_curve(&config, &mut state);
            assert_eq!(backend.read_pwm(0).unwrap(), 77);
        }

        let _ = engine.tick_custom_curve(&config, &mut state);

        assert!(backend.read_pwm(0).unwrap() > 200);
        assert_eq!(state.consecutive_implausible_temps, 5);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn repeated_temp_failure_on_manual_reapply_backend_suspends_custom_curve() {
        let backend = Arc::new(ManualReapplyMockBackend::new(1));
        let (_config_tx, config_rx) = watch::channel(test_config());
        let engine = FanCurveEngine::new(backend.clone(), config_rx);
        let config = test_config();

        backend.write_pwm(0, 77).unwrap();
        backend.set_fail_temp(true);

        let mut state = CurveState {
            last_pwm: Some(77),
            ..CurveState::default()
        };

        for _ in 0..CUSTOM_CURVE_SUSPEND_FAILURE_THRESHOLD {
            let _ = engine.tick_custom_curve(&config, &mut state);
        }

        assert!(
            state.suspended,
            "custom curve should be suspended after repeated failures"
        );
        assert!(
            backend.is_auto(0),
            "backend should be forced into auto mode"
        );
        assert_eq!(backend.read_pwm(0).unwrap(), 0);
        assert_eq!(
            engine.failure_counter().load(Ordering::Relaxed),
            CUSTOM_CURVE_SUSPEND_FAILURE_THRESHOLD
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn repeated_pwm_write_failure_on_manual_reapply_backend_suspends_custom_curve() {
        let backend = Arc::new(ManualReapplyWriteFailBackend::new(1));
        let (_config_tx, config_rx) = watch::channel(test_config());
        let engine = FanCurveEngine::new(backend.clone(), config_rx);
        let config = test_config();

        let mut state = CurveState::default();

        for _ in 0..CUSTOM_CURVE_SUSPEND_FAILURE_THRESHOLD {
            let _ = engine.tick_custom_curve(&config, &mut state);
        }

        assert!(
            state.suspended,
            "custom curve should be suspended after repeated write failures"
        );
        assert!(
            backend.is_auto(0),
            "backend should be forced into auto mode"
        );
        assert_eq!(backend.read_pwm(0).unwrap(), 0);
        assert_eq!(engine.failure_counter().load(Ordering::Relaxed), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failure_counter_increments_on_read_failure() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(70);

        let (_config_tx, config_rx) = watch::channel(test_config());
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);

        let engine_backend = backend.clone();
        let mut engine = FanCurveEngine::new(engine_backend, config_rx);
        let counter = engine.failure_counter();

        let handle = tokio::spawn(async move {
            engine.run(shutdown_rx).await;
        });

        // Normal operation: counter should be 0.
        settle().await;
        assert_eq!(counter.load(Ordering::Relaxed), 0, "no failures yet");

        // Inject failures.
        backend.set_fail_temp(true);
        settle().await;
        let after_failure = counter.load(Ordering::Relaxed);
        assert!(
            after_failure >= 1,
            "counter should increment on failure, got {after_failure}"
        );

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failure_counter_resets_on_success() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(70);

        let (_config_tx, config_rx) = watch::channel(test_config());
        let (shutdown_tx, shutdown_rx) = broadcast::channel(1);

        let engine_backend = backend.clone();
        let mut engine = FanCurveEngine::new(engine_backend, config_rx);
        let counter = engine.failure_counter();

        let handle = tokio::spawn(async move {
            engine.run(shutdown_rx).await;
        });

        // Inject failures so counter goes above zero.
        backend.set_fail_temp(true);
        settle().await;
        assert!(counter.load(Ordering::Relaxed) >= 1, "should have failures");

        // Recover: stop failing, counter should reset on next successful read.
        backend.set_fail_temp(false);
        settle().await;
        assert_eq!(
            counter.load(Ordering::Relaxed),
            0,
            "counter should reset to 0 after successful temp read"
        );

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    fn secs(n: u64) -> tokio::time::Duration {
        tokio::time::Duration::from_secs(n)
    }

    fn max_step(out: &[u8]) -> u8 {
        out.windows(2)
            .map(|w| (w[1] as i16 - w[0] as i16).unsigned_abs() as u8)
            .max()
            .unwrap_or(0)
    }

    /// Ramps follow elapsed time, not the number of ticks.
    #[tokio::test(start_paused = true)]
    async fn ramp_rate_is_independent_of_poll_rate() {
        let fast_cfg = FanConfig {
            active_poll_ms: 250,
            ..smooth_config()
        };
        let fast = Arc::new(MockFanBackend::new(1));
        let slow = Arc::new(MockFanBackend::new(1));
        fast.set_temp(50);
        slow.set_temp(50);
        let (_ftx, frx) = watch::channel(fast_cfg);
        let (_stx, srx) = watch::channel(smooth_config());
        let (fs, fh) = spawn_engine(fast.clone(), frx);
        let (ss, sh) = spawn_engine(slow.clone(), srx);
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

        fast.set_temp(85);
        slow.set_temp(85);
        for i in 0..20 {
            tokio::time::sleep(secs(1)).await;
            let (f, s) = (fast.read_pwm(0).unwrap(), slow.read_pwm(0).unwrap());
            assert!(
                (f as i16 - s as i16).abs() <= percent_to_pwm(5) as i16,
                "t={i}s: 250 ms ticks pwm {f} vs 1 s ticks pwm {s}"
            );
        }

        drop((fs, ss));
        fh.await.unwrap();
        sh.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn sustained_emergency_heat_bypasses_ramp() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(50);
        let (_config_tx, config_rx) = watch::channel(smooth_config());
        let (shutdown_tx, handle) = spawn_engine(backend.clone(), config_rx);
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        sample_pwm(&backend, &[50; 3]).await;

        // Default curve at 95 °C: 70 + 30·20/25 = 94 %.
        let out = sample_pwm(&backend, &[95; 4]).await;
        assert!(
            out[0] < percent_to_pwm(94),
            "bypass before the hold: {out:?}"
        );
        assert_eq!(out[2], percent_to_pwm(94), "bypass after 3 s: {out:?}");

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn cooling_holds_then_ramps_down_gently() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(80);
        let (_config_tx, config_rx) = watch::channel(smooth_config());
        let (shutdown_tx, handle) = spawn_engine(backend.clone(), config_rx);
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        sample_pwm(&backend, &[80; 5]).await;

        let out = sample_pwm(&backend, &[50; 40]).await;
        assert!(out[..9].iter().all(|&p| p == out[0]), "delay: {out:?}");
        assert!(out[39] < out[0], "never slowed down: {out:?}");
        assert!(max_step(&out) <= 3, "≈1 %/s expected: {out:?}");

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn reentering_custom_curve_starts_fresh() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(85);
        let (config_tx, config_rx) = watch::channel(smooth_config());
        let (shutdown_tx, handle) = spawn_engine(backend.clone(), config_rx);
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        sample_pwm(&backend, &[85; 5]).await;

        config_tx.send_modify(|c| c.mode = FanMode::Auto);
        sample_pwm(&backend, &[50; 3]).await;
        config_tx.send_modify(|c| c.mode = FanMode::CustomCurve);
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        // No stale high speed held through the spin-down delay.
        assert_eq!(backend.read_pwm(0).unwrap(), percent_to_pwm(30));

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn lowered_max_speed_applies_on_next_tick() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(80);
        let (config_tx, config_rx) = watch::channel(smooth_config());
        let (shutdown_tx, handle) = spawn_engine(backend.clone(), config_rx);
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        assert_eq!(backend.read_pwm(0).unwrap(), percent_to_pwm(76));

        config_tx.send_modify(|c| c.max_speed_percent = 40);
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        assert_eq!(backend.read_pwm(0).unwrap(), percent_to_pwm(40));

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    /// Review finding (2026-12-09): after the 60 % sensor-failure safety
    /// speed, recovery must not drop the fan back in one step.
    #[tokio::test(start_paused = true)]
    async fn recovery_from_safety_speed_ramps_down() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(50);
        let (_config_tx, config_rx) = watch::channel(smooth_config());
        let (shutdown_tx, handle) = spawn_engine(backend.clone(), config_rx);
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        sample_pwm(&backend, &[50; 3]).await;

        backend.set_fail_temp(true);
        tokio::time::sleep(secs(6)).await;
        assert_eq!(backend.read_pwm(0).unwrap(), percent_to_pwm(60));

        backend.set_fail_temp(false);
        let mut out = vec![backend.read_pwm(0).unwrap()];
        out.extend(sample_pwm(&backend, &[50; 45]).await);
        assert!(max_step(&out) <= 3, "abrupt change after recovery: {out:?}");
        assert_eq!(*out.last().unwrap(), percent_to_pwm(30), "{out:?}");

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    #[test]
    fn config_change_after_suspend_resets_speed_state() {
        let cfg = smooth_config();
        let mut state = CurveState::default();
        state.smoother.step(&cfg, 85, 1.0);
        state.last_pwm = Some(200);
        state.suspended = true;
        state.clear_faults();
        assert!(!state.suspended);
        assert_eq!(state.smoother.output_percent(), None);
        assert_eq!(state.last_pwm, None);

        // Without a suspend, the speed state survives a config change.
        state.smoother.step(&cfg, 85, 1.0);
        state.consecutive_write_failures = 2;
        state.clear_faults();
        assert_eq!(state.consecutive_write_failures, 0);
        assert!(state.smoother.output_percent().is_some());
    }

    /// A new curve (e.g. a profile switch) is approached with the normal ramp
    /// instead of an instant jump.
    #[tokio::test(start_paused = true)]
    async fn config_change_ramps_to_new_curve() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(70); // default curve: 62 % → pwm 158
        let (config_tx, config_rx) = watch::channel(smooth_config());
        let (shutdown_tx, handle) = spawn_engine(backend.clone(), config_rx);
        tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
        assert_eq!(backend.read_pwm(0).unwrap(), 158);

        let new_config = FanConfig {
            curve: vec![FanCurvePoint { temp: 0, speed: 80 }],
            ..smooth_config()
        };
        config_tx.send(new_config).unwrap();
        tokio::time::sleep(tokio::time::Duration::from_millis(100)).await;
        assert!(
            backend.read_pwm(0).unwrap() < 204,
            "jumped straight to the new curve"
        );

        // 62 → 80 % at 5 %/s takes ~4 s.
        tokio::time::sleep(tokio::time::Duration::from_secs(6)).await;
        assert_eq!(backend.read_pwm(0).unwrap(), 204);

        drop(shutdown_tx);
        handle.await.unwrap();
    }

    #[test]
    fn read_control_temp_prefers_hwmon_source() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(48);
        let (_config_tx, config_rx) = watch::channel(test_config());
        let engine = engine_with_sources(backend, config_rx, &[90.0], vec![Ok(61)]);

        let temp = engine.read_control_temp().unwrap();
        assert_eq!(temp, 61);
    }

    #[test]
    fn read_control_temp_falls_back_to_backend() {
        let backend = Arc::new(MockFanBackend::new(1));
        backend.set_temp(52);
        let (_config_tx, config_rx) = watch::channel(test_config());
        let engine = engine_with_sources(
            backend,
            config_rx,
            &[90.0],
            vec![Err(io::Error::new(io::ErrorKind::NotFound, "no hwmon"))],
        );

        let temp = engine.read_control_temp().unwrap();
        assert_eq!(temp, 52);
    }

    #[test]
    fn hwmon_cpu_temp_source_prefers_package_label() {
        let dir = tempfile::tempdir().unwrap();
        let hwmon = dir.path().join("hwmon0");
        fs::create_dir_all(&hwmon).unwrap();
        fs::write(hwmon.join("name"), "coretemp\n").unwrap();
        fs::write(hwmon.join("temp1_input"), "48000\n").unwrap();
        fs::write(hwmon.join("temp1_label"), "Core 0\n").unwrap();
        fs::write(hwmon.join("temp2_input"), "53000\n").unwrap();
        fs::write(hwmon.join("temp2_label"), "Package id 0\n").unwrap();

        let mut source = HwmonCpuTempSource::new(dir.path());
        let temp = source.read_temp_celsius().unwrap();
        assert_eq!(temp, 53);
    }
}
