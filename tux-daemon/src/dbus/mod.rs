//! D-Bus server setup and lifecycle.

use std::sync::atomic::AtomicU32;
use std::sync::{Arc, RwLock};

use tokio::sync::watch;
use tracing::{debug, info, warn};
use zbus::connection::Builder;

use tux_core::backend::fan::FanBackend;
use tux_core::dmi::DetectedDevice;
use tux_core::fan_curve::FanConfig;

use crate::charging::ChargingBackend;
use crate::config::{PowerProfilesConfig, ProfileAssignments};
use crate::cpu::governor::CpuGovernor;
use crate::cpu::tdp::TdpBackend;
use crate::display::SharedDisplay;
use crate::gpu::GpuPowerBackend;
use crate::hid::SharedKeyboard;
use crate::power_mode::PowerModeState;
use crate::power_monitor::PowerState;
use crate::profile_apply::ProfileApplier;
use crate::profile_store::ProfileStore;

mod charging;
mod cpu;
mod device;
mod fan;
mod gpu_power;
mod keyboard;
pub mod power_profiles;
mod profile;
mod settings;
mod system;
#[cfg(feature = "tcc-compat")]
mod tcc_compat;

pub use charging::ChargingInterface;
pub use cpu::CpuInterface;
pub use device::DeviceInterface;
pub use fan::FanInterface;
pub use fan::FanInterfaceDeps;
pub use gpu_power::GpuPowerInterface;
pub use keyboard::KeyboardInterface;
pub use profile::ProfileInterface;
pub use settings::SettingsInterface;
pub use system::SystemInterface;
#[cfg(feature = "tcc-compat")]
pub use tcc_compat::TccCompatInterface;

const BUS_NAME: &str = "com.tuxedocomputers.tccd";
const OBJECT_PATH: &str = "/com/tuxedocomputers/tccd";

/// Which D-Bus bus to connect to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BusType {
    System,
    Session,
}

/// All resources needed to start the D-Bus server.
pub struct DbusConfig<'a> {
    pub bus_type: BusType,
    pub device: &'a DetectedDevice,
    pub fan_backend: Option<Arc<dyn FanBackend>>,
    pub keyboards: Vec<SharedKeyboard>,
    pub charging: Option<Arc<dyn ChargingBackend>>,
    pub cpu_governor: Option<Arc<CpuGovernor>>,
    pub tdp_backend: Option<Arc<dyn TdpBackend>>,
    pub gpu_backend: Option<Arc<dyn GpuPowerBackend>>,
    pub display: Option<SharedDisplay>,
    pub config_tx: watch::Sender<FanConfig>,
    pub config_rx: watch::Receiver<FanConfig>,
    pub store: Arc<RwLock<ProfileStore>>,
    pub assignments_tx: watch::Sender<ProfileAssignments>,
    pub assignments_rx: watch::Receiver<ProfileAssignments>,
    pub applier: Arc<ProfileApplier>,
    pub power_rx: watch::Receiver<PowerState>,
    pub daemon_config: Arc<RwLock<crate::config::DaemonConfig>>,
    /// Consecutive temp-read failure counter shared with the fan curve engine.
    pub fan_failure_counter: Arc<AtomicU32>,
    /// Sender for manual PWM setpoints, shared with the fan curve engine for
    /// EC-override re-application (Inwill tuxedo_uw_fan workaround).
    pub manual_pwms_tx: tokio::sync::watch::Sender<Vec<u8>>,
    /// GPU telemetry for `GetGpuInfo`; `None` = hwmon only (tests).
    pub gpu_telemetry: Option<Arc<crate::gpu::GpuTelemetry>>,
    /// Desktop power mode state channel (`PowerProfiles` hold / override overlay).
    pub power_mode_tx: Arc<watch::Sender<PowerModeState>>,
    /// Whether the ppd-compatible D-Bus service is enabled.
    pub power_profiles_enabled: bool,
}

/// Build and start the D-Bus connection on the specified bus.
///
/// Registers Device, Profile, Settings, and System interfaces always.
/// Registers the Fan interface when a backend is available.
/// Registers the Keyboard interface when HID keyboards are discovered.
pub async fn serve_on_bus(config: DbusConfig<'_>) -> zbus::Result<zbus::Connection> {
    let DbusConfig {
        bus_type,
        device,
        fan_backend: backend,
        keyboards,
        charging,
        cpu_governor,
        tdp_backend,
        gpu_backend,
        display,
        config_tx,
        config_rx,
        store,
        assignments_tx,
        assignments_rx,
        applier,
        power_rx,
        daemon_config,
        fan_failure_counter,
        manual_pwms_tx,
        gpu_telemetry,
        power_mode_tx,
        power_profiles_enabled,
    } = config;

    let slots = daemon_config
        .read()
        .map(|c| c.power_profiles.clone())
        .unwrap_or_default();

    // Clone resources needed by the TCC compat interface before they're consumed.
    #[cfg(feature = "tcc-compat")]
    let compat_fan_backend = backend.clone();
    #[cfg(feature = "tcc-compat")]
    let compat_config_rx = config_rx.clone();
    #[cfg(feature = "tcc-compat")]
    let compat_store = store.clone();
    #[cfg(feature = "tcc-compat")]
    let compat_assignments_rx = assignments_rx.clone();
    #[cfg(feature = "tcc-compat")]
    let compat_power_rx = power_rx.clone();
    #[cfg(feature = "tcc-compat")]
    let compat_charging = charging.clone();
    #[cfg(feature = "tcc-compat")]
    let compat_gpu = gpu_backend.clone();
    #[cfg(feature = "tcc-compat")]
    let compat_cpu_governor = cpu_governor.clone();
    #[cfg(feature = "tcc-compat")]
    let compat_tdp = tdp_backend.clone();
    #[cfg(feature = "tcc-compat")]
    let compat_power_mode_tx = power_mode_tx.clone();
    #[cfg(feature = "tcc-compat")]
    let compat_slots = slots.clone();

    #[cfg(feature = "tcc-compat")]
    let compat_assignments_tx = assignments_tx.clone();
    #[cfg(feature = "tcc-compat")]
    let compat_keyboards = keyboards.clone();

    let device_iface = DeviceInterface::new(
        device.descriptor.name.to_string(),
        format!("{:?}", device.descriptor.platform),
    );

    let has_fan = backend.is_some();
    let fan_count = backend.as_ref().map_or(0, |b| b.num_fans());

    let assignments_tx = Arc::new(assignments_tx);
    let keyboard_control_flag = applier.keyboard_control_flag();

    let system_power_mode_rx = power_mode_tx.subscribe();
    let fan_power_mode_rx = power_mode_tx.subscribe();

    let profile_iface = ProfileInterface::new(
        store.clone(),
        assignments_tx,
        assignments_rx.clone(),
        applier,
        power_rx.clone(),
        daemon_config.clone(),
    )
    .with_power_mode(power_mode_tx, slots.clone(), power_profiles_enabled);

    let settings_iface = SettingsInterface::new(
        device,
        has_fan,
        fan_count,
        keyboards.clone(),
        cpu_governor.clone(),
        display,
        charging.is_some(),
        tdp_backend.is_some(),
        gpu_backend.is_some(),
    )
    .with_charging_priority(charging.as_ref().is_some_and(|c| c.supports_priority()))
    .with_keyboard_control(settings::KeyboardControl {
        flag: keyboard_control_flag,
        daemon_config: daemon_config.clone(),
        config_path: std::path::PathBuf::from(crate::config::DEFAULT_CONFIG_PATH),
    });

    // Clone before SystemInterface consumes them by value
    let fan_store = store.clone();
    let fan_assignments_rx = assignments_rx.clone();
    let fan_power_rx = power_rx.clone();
    let fan_slots = slots.clone();

    let mut system_iface = SystemInterface::new(power_rx, assignments_rx, store)
        .with_power_mode(system_power_mode_rx, slots);
    if let Some(gpus) = gpu_telemetry {
        system_iface = system_iface.with_gpu_telemetry(gpus);
    }

    let mut builder = match bus_type {
        BusType::System => Builder::system()?,
        BusType::Session => Builder::session()?,
    };
    builder = builder
        .name(BUS_NAME)?
        .serve_at(OBJECT_PATH, device_iface)?
        .serve_at(OBJECT_PATH, profile_iface)?
        .serve_at(OBJECT_PATH, settings_iface)?
        .serve_at(OBJECT_PATH, system_iface)?;

    if let Some(backend) = backend {
        let fan_iface = FanInterface::new(FanInterfaceDeps {
            backend,
            config_tx,
            config_rx,
            store: fan_store,
            assignments_rx: fan_assignments_rx,
            power_rx: fan_power_rx,
            failure_counter: fan_failure_counter,
            manual_pwms_tx,
        })
        .with_power_mode(fan_power_mode_rx, fan_slots);
        builder = builder.serve_at(OBJECT_PATH, fan_iface)?;
    }

    if !keyboards.is_empty() {
        let kb_iface = KeyboardInterface::new(keyboards);
        builder = builder.serve_at(OBJECT_PATH, kb_iface)?;
        info!("keyboard LED interface registered");
    }

    if !matches!(
        device.descriptor.charging,
        tux_core::device::ChargingCapability::None
    ) {
        let has_backend = charging.is_some();
        let charging_iface = ChargingInterface::new(charging, daemon_config.clone());
        builder = builder.serve_at(OBJECT_PATH, charging_iface)?;
        info!(
            "charging interface registered (backend: {})",
            if has_backend { "active" } else { "unavailable" }
        );
    }

    match (cpu_governor, tdp_backend) {
        (Some(governor), tdp) => {
            let cpu_iface = CpuInterface::new(governor, tdp);
            builder = builder.serve_at(OBJECT_PATH, cpu_iface)?;
            info!("CPU governor/TDP interface registered");
        }
        (None, Some(tdp)) => {
            let cpu_iface = CpuInterface::tdp_only(tdp);
            builder = builder.serve_at(OBJECT_PATH, cpu_iface)?;
            info!("CPU TDP-only interface registered (no governor)");
        }
        (None, None) => {}
    }

    if let Some(gpu) = gpu_backend {
        let gpu_iface = GpuPowerInterface::new(gpu);
        builder = builder.serve_at(OBJECT_PATH, gpu_iface)?;
        info!("GPU power control interface registered");
    }

    #[cfg(feature = "tcc-compat")]
    {
        let compat = TccCompatInterface::new(
            device,
            compat_fan_backend,
            compat_config_rx,
            compat_store,
            Arc::new(compat_assignments_tx),
            compat_assignments_rx,
            compat_power_rx,
            compat_charging,
            compat_keyboards,
            compat_gpu,
            compat_cpu_governor,
            compat_tdp,
        )
        .with_power_mode(compat_power_mode_tx, compat_slots);
        builder = builder.serve_at(OBJECT_PATH, compat)?;
        info!("TCC compatibility interface registered");
    }

    let conn = builder.build().await?;

    info!("D-Bus service registered as {BUS_NAME} at {OBJECT_PATH}");
    Ok(conn)
}

/// Resolve `(active_slot, effective_profile_id)` sequentially without overlapping
/// `watch::Ref` borrows or cloning [`PowerModeState`].
pub(super) fn resolve_power_mode_pair(
    power_mode_rx: &watch::Receiver<PowerModeState>,
    assignments_rx: &watch::Receiver<ProfileAssignments>,
    power_rx: &watch::Receiver<PowerState>,
    slots: &PowerProfilesConfig,
) -> (&'static str, String) {
    let assignments = assignments_rx.borrow().clone();
    let power = *power_rx.borrow();
    let power_mode = power_mode_rx.borrow();
    let active_slot = power_mode.active_slot(&assignments, power, slots);
    let effective_id = power_mode
        .effective_profile(&assignments, power, slots)
        .to_string();
    (active_slot, effective_id)
}

/// Spawn a watcher that emits `com.tuxedocomputers.tccd.Profile.PowerModeChanged`
/// whenever the effective `(active_slot, effective_profile_id)` changes.
pub fn spawn_power_mode_signal_watcher(
    conn: zbus::Connection,
    mut power_mode_rx: watch::Receiver<PowerModeState>,
    mut assignments_rx: watch::Receiver<ProfileAssignments>,
    mut power_rx: watch::Receiver<PowerState>,
    slots: PowerProfilesConfig,
    mut shutdown_rx: tokio::sync::broadcast::Receiver<()>,
) -> tokio::task::JoinHandle<()> {
    // Capture initial baseline synchronously so updates immediately after spawn are never dropped.
    let _ = power_mode_rx.borrow_and_update();
    let _ = assignments_rx.borrow_and_update();
    let _ = power_rx.borrow_and_update();
    let mut last = resolve_power_mode_pair(&power_mode_rx, &assignments_rx, &power_rx, &slots);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = shutdown_rx.recv() => break,
                res = power_mode_rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                }
                res = assignments_rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                }
                res = power_rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                }
            }

            let current =
                resolve_power_mode_pair(&power_mode_rx, &assignments_rx, &power_rx, &slots);
            if current == last {
                continue;
            }
            last = current;

            match conn
                .object_server()
                .interface::<_, ProfileInterface>(OBJECT_PATH)
                .await
            {
                Ok(iface_ref) => {
                    if let Err(e) = ProfileInterface::power_mode_changed(
                        iface_ref.signal_emitter(),
                        last.0,
                        &last.1,
                    )
                    .await
                    {
                        debug!("failed to emit PowerModeChanged signal: {e}");
                    }
                }
                Err(e) => {
                    warn!("failed to look up ProfileInterface for PowerModeChanged: {e}");
                }
            }
        }
    })
}
