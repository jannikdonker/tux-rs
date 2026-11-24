//! D-Bus `org.freedesktop.UPower.PowerProfiles` and legacy `net.hadess.PowerProfiles` service.
//!
//! Exposes GNOME / KDE / `powerprofilesctl`-compatible power profile switching and
//! holds backed by `tux-daemon`'s [`PowerModeState`].

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use futures_util::StreamExt;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tracing::{debug, info, warn};
use zbus::connection::Builder;
use zbus::fdo::{DBusProxy, NameOwnerChangedStream, RequestNameFlags, RequestNameReply};
use zbus::names::BusName;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedValue, Str};
use zbus::{Connection, interface};

use tux_core::platform::Platform;

use crate::config::{PowerProfilesConfig, ProfileAssignments};
use crate::dbus::BusType;
use crate::power_mode::{PowerModeError, PowerModeState, PowerProfileSlot, ProfileHold};
use crate::power_monitor::PowerState;
use crate::profile_store::ProfileStore;

/// Modern UPower D-Bus service name (GNOME >= 46, KDE, powerprofilesctl >= 0.20).
pub const UPOWER_BUS_NAME: &str = "org.freedesktop.UPower.PowerProfiles";
/// Object path for [`UPOWER_BUS_NAME`].
pub const UPOWER_OBJECT_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";

/// Legacy Hadess D-Bus service name kept for older clients.
pub const LEGACY_BUS_NAME: &str = "net.hadess.PowerProfiles";
/// Object path for [`LEGACY_BUS_NAME`].
pub const LEGACY_OBJECT_PATH: &str = "/net/hadess/PowerProfiles";

/// Driver metadata advertised in the `Profiles` property dictionary entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerProfilesDrivers {
    pub cpu_driver: Option<String>,
    pub platform_driver: Option<String>,
}

impl PowerProfilesDrivers {
    /// Detect the CPU cpufreq driver from sysfs and label the platform driver.
    pub fn detect(platform: Platform) -> Self {
        Self {
            cpu_driver: detect_cpu_driver(Path::new("/sys/devices/system/cpu")),
            platform_driver: Some(format!(
                "tux-daemon ({})",
                format!("{platform:?}").to_lowercase()
            )),
        }
    }
}

/// Read the active cpufreq scaling driver from `<cpu_base>/cpu0/cpufreq/scaling_driver`.
pub fn detect_cpu_driver(cpu_base: &Path) -> Option<String> {
    let path = cpu_base.join("cpu0/cpufreq/scaling_driver");
    let raw = std::fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Resources required to serve the power-profiles-daemon compatible D-Bus API.
pub struct PowerProfilesDeps {
    pub bus_type: BusType,
    pub power_mode_tx: Arc<watch::Sender<PowerModeState>>,
    pub power_mode_rx: watch::Receiver<PowerModeState>,
    pub assignments_rx: watch::Receiver<ProfileAssignments>,
    pub power_rx: watch::Receiver<PowerState>,
    pub slots: PowerProfilesConfig,
    pub store: Arc<RwLock<ProfileStore>>,
    pub drivers: PowerProfilesDrivers,
    pub shutdown_rx: broadcast::Receiver<()>,
}

/// Handle to the running power-profiles D-Bus service and background signal watcher.
pub struct PowerProfilesHandle {
    connection: Connection,
    claimed_upower: bool,
    claimed_legacy: bool,
    stop_tx: Option<oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl PowerProfilesHandle {
    /// Dedicated D-Bus connection serving the power-profiles interfaces.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Whether `org.freedesktop.UPower.PowerProfiles` was claimed.
    pub fn claimed_upower(&self) -> bool {
        self.claimed_upower
    }

    /// Whether `net.hadess.PowerProfiles` was claimed.
    pub fn claimed_legacy(&self) -> bool {
        self.claimed_legacy
    }

    /// Stop the watcher task and release all claimed bus names.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(tokio::time::Duration::from_secs(2), &mut task)
                .await
                .is_err()
        {
            task.abort();
        }
        if self.claimed_upower {
            let _ = self.connection.release_name(UPOWER_BUS_NAME).await;
        }
        if self.claimed_legacy {
            let _ = self.connection.release_name(LEGACY_BUS_NAME).await;
        }
    }
}

impl Drop for PowerProfilesHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InterfaceOrigin {
    UPower,
    Legacy,
}

#[derive(Clone)]
struct PowerProfilesCore {
    power_mode_tx: Arc<watch::Sender<PowerModeState>>,
    power_mode_rx: watch::Receiver<PowerModeState>,
    assignments_rx: watch::Receiver<ProfileAssignments>,
    power_rx: watch::Receiver<PowerState>,
    slots: PowerProfilesConfig,
    store: Arc<RwLock<ProfileStore>>,
    drivers: PowerProfilesDrivers,
    released_tx: mpsc::UnboundedSender<u32>,
    set_origin_tx: mpsc::UnboundedSender<(InterfaceOrigin, String)>,
}

impl PowerProfilesCore {
    fn active_slot(&self) -> String {
        let assignments = self.assignments_rx.borrow().clone();
        let power = *self.power_rx.borrow();
        let mode = self.power_mode_rx.borrow();
        mode.active_slot(&assignments, power, &self.slots)
            .to_string()
    }

    fn holds_snapshot(&self) -> Vec<ProfileHold> {
        self.power_mode_rx.borrow().holds().to_vec()
    }

    fn profiles(&self) -> Vec<HashMap<String, OwnedValue>> {
        // Order must be [power-saver, balanced, performance] because `powerprofilesctl list`
        // reverses the array before printing.
        PowerProfileSlot::ALL
            .into_iter()
            .map(|slot| {
                let mut map = HashMap::new();
                map.insert(
                    "Profile".to_string(),
                    OwnedValue::from(Str::from(slot.as_str())),
                );
                map.insert(
                    "Driver".to_string(),
                    OwnedValue::from(Str::from("tux-daemon")),
                );
                if let Some(ref cpu) = self.drivers.cpu_driver {
                    map.insert(
                        "CpuDriver".to_string(),
                        OwnedValue::from(Str::from(cpu.as_str())),
                    );
                }
                if let Some(ref platform) = self.drivers.platform_driver {
                    map.insert(
                        "PlatformDriver".to_string(),
                        OwnedValue::from(Str::from(platform.as_str())),
                    );
                }
                map
            })
            .collect()
    }

    fn active_profile_holds(&self) -> Vec<HashMap<String, OwnedValue>> {
        self.power_mode_rx
            .borrow()
            .holds()
            .iter()
            .map(|hold| {
                let mut map = HashMap::new();
                map.insert(
                    "Profile".to_string(),
                    OwnedValue::from(Str::from(hold.slot.as_str())),
                );
                map.insert(
                    "ApplicationId".to_string(),
                    OwnedValue::from(Str::from(hold.application_id.as_str())),
                );
                map.insert(
                    "Reason".to_string(),
                    OwnedValue::from(Str::from(hold.reason.as_str())),
                );
                map
            })
            .collect()
    }

    fn verify_slot_profile_exists(&self, slot: PowerProfileSlot) -> zbus::fdo::Result<()> {
        let profile_id = slot.profile_id(&self.slots);
        let store = self
            .store
            .read()
            .map_err(|e| zbus::fdo::Error::Failed(format!("profile store lock poisoned: {e}")))?;
        if store.get(profile_id).is_none() {
            return Err(zbus::fdo::Error::Failed(format!(
                "ProfileNotFound: slot '{}' maps to missing profile '{profile_id}'",
                slot.as_str()
            )));
        }
        Ok(())
    }

    fn parse_slot(value: &str) -> zbus::fdo::Result<PowerProfileSlot> {
        PowerProfileSlot::parse(value).ok_or_else(|| {
            zbus::fdo::Error::InvalidArgs(format!("unknown power profile '{value}'"))
        })
    }

    fn set_active_profile(&self, value: &str, origin: InterfaceOrigin) -> zbus::fdo::Result<()> {
        let slot = Self::parse_slot(value)?;
        self.verify_slot_profile_exists(slot)?;

        // Record origin BEFORE send_modify so run_signal_watcher always observes it
        // via try_recv() when power_mode_rx.changed() wakes. zbus auto-emits
        // PropertiesChanged on the interface receiving `Set`, so the watcher only
        // forwards the change to the sibling interface.
        let _ = self.set_origin_tx.send((origin, slot.as_str().to_string()));
        let mut released = Vec::new();
        self.power_mode_tx.send_modify(|m| {
            released = m.set_override(slot);
        });
        for cookie in released {
            let _ = self.released_tx.send(cookie);
        }
        Ok(())
    }

    fn hold_profile(
        &self,
        profile: &str,
        reason: &str,
        application_id: &str,
        owner: &str,
    ) -> zbus::fdo::Result<u32> {
        let slot = Self::parse_slot(profile)?;
        if slot == PowerProfileSlot::Balanced {
            return Err(zbus::fdo::Error::InvalidArgs(
                PowerModeError::BalancedNotHoldable.to_string(),
            ));
        }
        self.verify_slot_profile_exists(slot)?;

        let mut result: Result<u32, PowerModeError> = Err(PowerModeError::BalancedNotHoldable);
        self.power_mode_tx.send_if_modified(|m| {
            result = m.hold(slot, reason, application_id, owner);
            result.is_ok()
        });
        result.map_err(|e| zbus::fdo::Error::InvalidArgs(e.to_string()))
    }

    fn release_profile(&self, cookie: u32) -> zbus::fdo::Result<()> {
        let mut removed = false;
        self.power_mode_tx.send_if_modified(|m| {
            removed = m.release(cookie).is_some();
            removed
        });
        if removed {
            Ok(())
        } else {
            Err(zbus::fdo::Error::InvalidArgs(format!(
                "no active hold with cookie {cookie}"
            )))
        }
    }

    fn set_action_enabled(&self, action: &str, _enabled: bool) -> zbus::fdo::Result<()> {
        Err(zbus::fdo::Error::InvalidArgs(format!(
            "unknown action '{action}' (actions are not supported by tux-daemon)"
        )))
    }

    fn version(&self) -> String {
        format!("tux-daemon {}", tux_core::version())
    }
}

macro_rules! impl_power_profiles_interface {
    ($ty:ident, $iface_name:literal, $origin:expr) => {
        struct $ty {
            core: PowerProfilesCore,
        }

        #[interface(name = $iface_name)]
        impl $ty {
            #[zbus(property)]
            fn active_profile(&self) -> String {
                self.core.active_slot()
            }

            #[zbus(property)]
            fn set_active_profile(&self, value: String) -> zbus::Result<()> {
                self.core
                    .set_active_profile(&value, $origin)
                    .map_err(zbus::Error::from)
            }

            #[zbus(property)]
            fn profiles(&self) -> Vec<HashMap<String, OwnedValue>> {
                self.core.profiles()
            }

            #[zbus(property)]
            fn performance_degraded(&self) -> String {
                String::new()
            }

            #[zbus(property)]
            fn performance_inhibited(&self) -> String {
                String::new()
            }

            #[zbus(property)]
            fn active_profile_holds(&self) -> Vec<HashMap<String, OwnedValue>> {
                self.core.active_profile_holds()
            }

            #[zbus(property)]
            fn actions(&self) -> Vec<String> {
                Vec::new()
            }

            #[zbus(property)]
            fn actions_info(&self) -> Vec<HashMap<String, OwnedValue>> {
                Vec::new()
            }

            #[zbus(property)]
            fn version(&self) -> String {
                self.core.version()
            }

            #[zbus(property)]
            fn battery_aware(&self) -> bool {
                true
            }

            #[zbus(property)]
            fn set_battery_aware(&self, _value: bool) -> zbus::Result<()> {
                Err(zbus::fdo::Error::NotSupported(
                    "BatteryAware is controlled by [profiles] and cannot be disabled over D-Bus"
                        .into(),
                )
                .into())
            }

            fn hold_profile(
                &self,
                profile: &str,
                reason: &str,
                application_id: &str,
                #[zbus(header)] header: zbus::message::Header<'_>,
            ) -> zbus::fdo::Result<u32> {
                let owner = header.sender().map(|s| s.as_str()).unwrap_or_default();
                self.core
                    .hold_profile(profile, reason, application_id, owner)
            }

            fn release_profile(&self, cookie: u32) -> zbus::fdo::Result<()> {
                self.core.release_profile(cookie)
            }

            fn set_action_enabled(&self, action: &str, enabled: bool) -> zbus::fdo::Result<()> {
                self.core.set_action_enabled(action, enabled)
            }

            #[zbus(signal)]
            async fn profile_released(emitter: &SignalEmitter<'_>, cookie: u32)
            -> zbus::Result<()>;
        }
    };
}

impl_power_profiles_interface!(
    UPowerPowerProfiles,
    "org.freedesktop.UPower.PowerProfiles",
    InterfaceOrigin::UPower
);
impl_power_profiles_interface!(
    LegacyPowerProfiles,
    "net.hadess.PowerProfiles",
    InterfaceOrigin::Legacy
);

async fn try_claim_name(conn: &Connection, name: &str) -> bool {
    match conn
        .request_name_with_flags(name, RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => {
            info!("power-profiles D-Bus name claimed: {name}");
            true
        }
        Ok(reply) => {
            warn!(
                "cannot claim D-Bus name '{name}' ({reply:?}) — power-profiles-daemon may already be running; \
                 run `just ppd-mask` (or disable `power-profiles-daemon.service`) or set `[power_profiles] enabled = false`"
            );
            false
        }
        Err(e) => {
            warn!(
                "failed to request D-Bus name '{name}': {e} — backing off; \
                 check D-Bus policy or set `[power_profiles] enabled = false`"
            );
            false
        }
    }
}

/// Start the ppd-compatible D-Bus service on its own connection.
///
/// Returns `Ok(None)` if neither bus name could be claimed (e.g. `power-profiles-daemon`
/// is already running).
pub async fn serve_on_bus(deps: PowerProfilesDeps) -> zbus::Result<Option<PowerProfilesHandle>> {
    let (released_tx, released_rx) = mpsc::unbounded_channel();
    let (set_origin_tx, set_origin_rx) = mpsc::unbounded_channel();
    let core = PowerProfilesCore {
        power_mode_tx: deps.power_mode_tx,
        power_mode_rx: deps.power_mode_rx,
        assignments_rx: deps.assignments_rx,
        power_rx: deps.power_rx,
        slots: deps.slots,
        store: deps.store,
        drivers: deps.drivers,
        released_tx,
        set_origin_tx,
    };

    let initial_slot = core.active_slot();
    let initial_holds = core.holds_snapshot();

    let upower_iface = UPowerPowerProfiles { core: core.clone() };
    let legacy_iface = LegacyPowerProfiles { core: core.clone() };

    let builder = match deps.bus_type {
        BusType::System => Builder::system()?,
        BusType::Session => Builder::session()?,
    };
    let conn = builder
        .serve_at(UPOWER_OBJECT_PATH, upower_iface)?
        .serve_at(LEGACY_OBJECT_PATH, legacy_iface)?
        .build()
        .await?;

    // Subscribe to NameOwnerChanged BEFORE claiming bus names so no client can
    // acquire a hold and disconnect before our match rule is installed.
    let name_owner_stream = match DBusProxy::new(&conn).await {
        Ok(proxy) => match proxy.receive_name_owner_changed().await {
            Ok(stream) => Some(stream),
            Err(e) => {
                warn!("failed to subscribe to NameOwnerChanged: {e}");
                None
            }
        },
        Err(e) => {
            warn!("failed to create DBusProxy for NameOwnerChanged: {e}");
            None
        }
    };

    let claimed_upower = try_claim_name(&conn, UPOWER_BUS_NAME).await;
    let claimed_legacy = try_claim_name(&conn, LEGACY_BUS_NAME).await;

    if !claimed_upower && !claimed_legacy {
        warn!("power-profiles D-Bus integration inactive: neither bus name could be claimed");
        return Ok(None);
    }

    let (stop_tx, stop_rx) = oneshot::channel();
    let task = tokio::spawn(run_signal_watcher(WatcherArgs {
        conn: conn.clone(),
        core,
        claimed_upower,
        claimed_legacy,
        initial_slot,
        initial_holds,
        name_owner_stream,
        released_rx,
        set_origin_rx,
        shutdown_rx: deps.shutdown_rx,
        stop_rx,
    }));

    Ok(Some(PowerProfilesHandle {
        connection: conn,
        claimed_upower,
        claimed_legacy,
        stop_tx: Some(stop_tx),
        task: Some(task),
    }))
}

struct WatcherArgs {
    conn: Connection,
    core: PowerProfilesCore,
    claimed_upower: bool,
    claimed_legacy: bool,
    initial_slot: String,
    initial_holds: Vec<ProfileHold>,
    name_owner_stream: Option<NameOwnerChangedStream>,
    released_rx: mpsc::UnboundedReceiver<u32>,
    set_origin_rx: mpsc::UnboundedReceiver<(InterfaceOrigin, String)>,
    shutdown_rx: broadcast::Receiver<()>,
    stop_rx: oneshot::Receiver<()>,
}

async fn emit_slot_changed(
    conn: &Connection,
    emit_upower: bool,
    emit_legacy: bool,
) -> zbus::Result<()> {
    if emit_upower
        && let Ok(iface_ref) = conn
            .object_server()
            .interface::<_, UPowerPowerProfiles>(UPOWER_OBJECT_PATH)
            .await
    {
        let iface = iface_ref.get().await;
        iface
            .active_profile_changed(iface_ref.signal_emitter())
            .await?;
    }
    if emit_legacy
        && let Ok(iface_ref) = conn
            .object_server()
            .interface::<_, LegacyPowerProfiles>(LEGACY_OBJECT_PATH)
            .await
    {
        let iface = iface_ref.get().await;
        iface
            .active_profile_changed(iface_ref.signal_emitter())
            .await?;
    }
    Ok(())
}

async fn emit_holds_changed(
    conn: &Connection,
    claimed_upower: bool,
    claimed_legacy: bool,
) -> zbus::Result<()> {
    if claimed_upower
        && let Ok(iface_ref) = conn
            .object_server()
            .interface::<_, UPowerPowerProfiles>(UPOWER_OBJECT_PATH)
            .await
    {
        let iface = iface_ref.get().await;
        iface
            .active_profile_holds_changed(iface_ref.signal_emitter())
            .await?;
    }
    if claimed_legacy
        && let Ok(iface_ref) = conn
            .object_server()
            .interface::<_, LegacyPowerProfiles>(LEGACY_OBJECT_PATH)
            .await
    {
        let iface = iface_ref.get().await;
        iface
            .active_profile_holds_changed(iface_ref.signal_emitter())
            .await?;
    }
    Ok(())
}

async fn emit_profile_released(
    conn: &Connection,
    claimed_upower: bool,
    claimed_legacy: bool,
    cookie: u32,
) -> zbus::Result<()> {
    if claimed_upower
        && let Ok(iface_ref) = conn
            .object_server()
            .interface::<_, UPowerPowerProfiles>(UPOWER_OBJECT_PATH)
            .await
    {
        UPowerPowerProfiles::profile_released(iface_ref.signal_emitter(), cookie).await?;
    }
    if claimed_legacy
        && let Ok(iface_ref) = conn
            .object_server()
            .interface::<_, LegacyPowerProfiles>(LEGACY_OBJECT_PATH)
            .await
    {
        LegacyPowerProfiles::profile_released(iface_ref.signal_emitter(), cookie).await?;
    }
    Ok(())
}

async fn run_signal_watcher(args: WatcherArgs) {
    let WatcherArgs {
        conn,
        mut core,
        claimed_upower,
        claimed_legacy,
        initial_slot: mut last_slot,
        initial_holds: mut last_holds,
        mut name_owner_stream,
        mut released_rx,
        mut set_origin_rx,
        mut shutdown_rx,
        mut stop_rx,
    } = args;

    loop {
        tokio::select! {
            res = core.power_rx.changed() => {
                if res.is_err() {
                    break;
                }
                let _ = core.power_rx.borrow_and_update();
            }
            res = core.assignments_rx.changed() => {
                if res.is_err() {
                    break;
                }
                let _ = core.assignments_rx.borrow_and_update();
            }
            res = core.power_mode_rx.changed() => {
                if res.is_err() {
                    break;
                }
                let _ = core.power_mode_rx.borrow_and_update();
            }
            Some(cookie) = released_rx.recv() => {
                if let Err(e) = emit_profile_released(&conn, claimed_upower, claimed_legacy, cookie).await {
                    debug!("failed to emit ProfileReleased({cookie}): {e}");
                }
            }
            Some(sig) = async {
                match name_owner_stream.as_mut() {
                    Some(stream) => stream.next().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Ok(args) = sig.args()
                    && matches!(args.name(), BusName::Unique(_))
                    && args.new_owner().is_none()
                    && let Some(old_owner) = args.old_owner().as_ref()
                {
                    let mut released = Vec::new();
                    core.power_mode_tx.send_if_modified(|m| {
                        released = m.release_for_owner(old_owner.as_str());
                        !released.is_empty()
                    });
                    if !released.is_empty() {
                        let _ = core.power_mode_rx.borrow_and_update();
                        for cookie in released {
                            debug!("released hold cookie {cookie} after holder {old_owner} left bus");
                            if let Err(e) = emit_profile_released(&conn, claimed_upower, claimed_legacy, cookie).await {
                                debug!("failed to emit ProfileReleased({cookie}): {e}");
                            }
                        }
                    }
                }
            }
            _ = shutdown_rx.recv() => {
                break;
            }
            _ = &mut stop_rx => {
                break;
            }
        }

        let current_slot = core.active_slot();
        let mut set_origin = None;
        while let Ok((origin, slot)) = set_origin_rx.try_recv() {
            if slot == current_slot {
                set_origin = Some(origin);
            }
        }
        if current_slot != last_slot {
            last_slot = current_slot;
            let emit_upower = claimed_upower && set_origin != Some(InterfaceOrigin::UPower);
            let emit_legacy = claimed_legacy && set_origin != Some(InterfaceOrigin::Legacy);
            if let Err(e) = emit_slot_changed(&conn, emit_upower, emit_legacy).await {
                debug!("failed to emit ActiveProfile PropertiesChanged: {e}");
            }
        }

        let current_holds = core.holds_snapshot();
        if current_holds != last_holds {
            last_holds = current_holds;
            if let Err(e) = emit_holds_changed(&conn, claimed_upower, claimed_legacy).await {
                debug!("failed to emit ActiveProfileHolds PropertiesChanged: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_test_core(dir: &Path) -> (PowerProfilesCore, mpsc::UnboundedReceiver<u32>) {
        let store = Arc::new(RwLock::new(ProfileStore::new(dir).unwrap()));
        let (power_mode_tx, power_mode_rx) = watch::channel(PowerModeState::default());
        let (_assignments_tx, assignments_rx) = watch::channel(ProfileAssignments::default());
        let (_power_tx, power_rx) = watch::channel(PowerState::Ac);
        let (released_tx, released_rx) = mpsc::unbounded_channel();
        let (set_origin_tx, _set_origin_rx) = mpsc::unbounded_channel();

        let core = PowerProfilesCore {
            power_mode_tx: Arc::new(power_mode_tx),
            power_mode_rx,
            assignments_rx,
            power_rx,
            slots: PowerProfilesConfig::default(),
            store,
            drivers: PowerProfilesDrivers {
                cpu_driver: Some("intel_pstate".to_string()),
                platform_driver: Some("tux-daemon (uniwill)".to_string()),
            },
            released_tx,
            set_origin_tx,
        };
        (core, released_rx)
    }

    #[test]
    fn detect_cpu_driver_reads_trimmed_or_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(detect_cpu_driver(dir.path()), None);

        let cpufreq = dir.path().join("cpu0/cpufreq");
        std::fs::create_dir_all(&cpufreq).unwrap();
        std::fs::write(cpufreq.join("scaling_driver"), "   \n").unwrap();
        assert_eq!(detect_cpu_driver(dir.path()), None);

        std::fs::write(cpufreq.join("scaling_driver"), "intel_pstate\n").unwrap();
        assert_eq!(
            detect_cpu_driver(dir.path()),
            Some("intel_pstate".to_string())
        );
    }

    #[test]
    fn core_profiles_order_and_driver_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let (core, _rx) = make_test_core(dir.path());
        let profiles = core.profiles();
        let names: Vec<String> = profiles
            .iter()
            .map(|entry| String::try_from(entry["Profile"].clone()).unwrap())
            .collect();
        assert_eq!(names, vec!["power-saver", "balanced", "performance"]);
        for entry in &profiles {
            assert_eq!(
                String::try_from(entry["Driver"].clone()).unwrap(),
                "tux-daemon"
            );
            assert_eq!(
                String::try_from(entry["CpuDriver"].clone()).unwrap(),
                "intel_pstate"
            );
            assert_eq!(
                String::try_from(entry["PlatformDriver"].clone()).unwrap(),
                "tux-daemon (uniwill)"
            );
        }
    }

    #[test]
    fn core_set_active_profile_and_hold_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let (core, mut released_rx) = make_test_core(dir.path());

        assert_eq!(core.active_slot(), "balanced");

        // Hold performance and verify ActiveProfileHolds dictionary keys.
        let cookie = core
            .hold_profile("performance", "compiling", "cargo", ":1.42")
            .unwrap();
        assert_eq!(core.active_slot(), "performance");
        let holds = core.active_profile_holds();
        assert_eq!(holds.len(), 1);
        assert_eq!(
            String::try_from(holds[0]["Profile"].clone()).unwrap(),
            "performance"
        );
        assert_eq!(
            String::try_from(holds[0]["ApplicationId"].clone()).unwrap(),
            "cargo"
        );
        assert_eq!(
            String::try_from(holds[0]["Reason"].clone()).unwrap(),
            "compiling"
        );

        // Balanced and unknown slots cannot be held.
        assert!(core.hold_profile("balanced", "why", "app", ":1.1").is_err());
        assert!(core.hold_profile("custom", "why", "app", ":1.1").is_err());

        // Invalid release fails; valid release works.
        assert!(core.release_profile(cookie + 99).is_err());
        core.release_profile(cookie).unwrap();
        assert_eq!(core.active_slot(), "balanced");

        // Manual override releases active holds and queues ProfileReleased cookies.
        let c2 = core
            .hold_profile("power-saver", "low bat", "gsd", ":1.99")
            .unwrap();
        core.set_active_profile("performance", InterfaceOrigin::UPower)
            .unwrap();
        assert_eq!(core.active_slot(), "performance");
        assert!(core.active_profile_holds().is_empty());
        assert_eq!(released_rx.try_recv().unwrap(), c2);

        // Reject unknown / custom / missing profile targets.
        assert!(
            core.set_active_profile("custom", InterfaceOrigin::UPower)
                .is_err()
        );
        assert!(
            core.set_active_profile("turbo", InterfaceOrigin::UPower)
                .is_err()
        );
        assert!(core.set_action_enabled("trickle_charge", true).is_err());
        assert!(core.version().starts_with("tux-daemon "));
    }

    #[test]
    fn core_missing_mapped_profile_errors() {
        let dir = tempfile::tempdir().unwrap();
        let (mut core, _rx) = make_test_core(dir.path());
        core.slots.performance = "does-not-exist".to_string();

        let err = core
            .set_active_profile("performance", InterfaceOrigin::UPower)
            .unwrap_err();
        assert!(err.to_string().contains("ProfileNotFound"));
        let err = core
            .hold_profile("performance", "game", "steam", ":1.5")
            .unwrap_err();
        assert!(err.to_string().contains("ProfileNotFound"));
    }
}
