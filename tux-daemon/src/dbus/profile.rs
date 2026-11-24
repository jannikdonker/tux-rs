//! D-Bus Profile interface: `com.tuxedocomputers.tccd.Profile`.

use std::sync::{Arc, RwLock};

use tokio::sync::watch;
use zbus::interface;
use zbus::object_server::SignalEmitter;

use crate::config::{PowerProfilesConfig, ProfileAssignments};
use crate::power_mode::PowerModeState;
use crate::profile_apply::ProfileApplier;
use crate::profile_store::ProfileStore;
use tux_core::dbus_types::{PowerModeHoldInfo, PowerModeStateResponse};
use tux_core::profile::TuxProfile;

/// D-Bus object implementing the Profile interface.
pub struct ProfileInterface {
    store: Arc<RwLock<ProfileStore>>,
    assignments_tx: Arc<watch::Sender<ProfileAssignments>>,
    assignments_rx: watch::Receiver<ProfileAssignments>,
    // Keep applier in the struct for potential future use
    // and to maintain the public constructor API used by tests.
    #[allow(dead_code)]
    applier: Arc<ProfileApplier>,
    power_rx: watch::Receiver<crate::power_monitor::PowerState>,
    daemon_config: Arc<std::sync::RwLock<crate::config::DaemonConfig>>,
    power_mode_tx: Arc<watch::Sender<PowerModeState>>,
    power_mode_rx: watch::Receiver<PowerModeState>,
    slots: PowerProfilesConfig,
    power_profiles_enabled: bool,
}

impl ProfileInterface {
    pub fn new(
        store: Arc<RwLock<ProfileStore>>,
        assignments_tx: Arc<watch::Sender<ProfileAssignments>>,
        assignments_rx: watch::Receiver<ProfileAssignments>,
        applier: Arc<ProfileApplier>,
        power_rx: watch::Receiver<crate::power_monitor::PowerState>,
        daemon_config: Arc<std::sync::RwLock<crate::config::DaemonConfig>>,
    ) -> Self {
        let (power_mode_tx, power_mode_rx) = watch::channel(PowerModeState::new());
        Self {
            store,
            assignments_tx,
            assignments_rx,
            applier,
            power_rx,
            daemon_config,
            power_mode_tx: Arc::new(power_mode_tx),
            power_mode_rx,
            slots: PowerProfilesConfig::default(),
            power_profiles_enabled: false,
        }
    }

    /// Attach the desktop power-mode watch channel, slot mapping, and active flag.
    pub fn with_power_mode(
        mut self,
        power_mode_tx: Arc<watch::Sender<PowerModeState>>,
        slots: PowerProfilesConfig,
        enabled: bool,
    ) -> Self {
        self.power_mode_rx = power_mode_tx.subscribe();
        self.power_mode_tx = power_mode_tx;
        self.slots = slots;
        self.power_profiles_enabled = enabled;
        self
    }

    fn effective_profile_id(&self) -> String {
        super::resolve_power_mode_pair(
            &self.power_mode_rx,
            &self.assignments_rx,
            &self.power_rx,
            &self.slots,
        )
        .1
    }

    /// Core logic for setting the active profile — used by D-Bus method and tests.
    pub fn set_active_profile_inner(&self, id: &str, state: &str) -> zbus::fdo::Result<()> {
        // Validate state argument first (before acquiring any locks).
        if state != "ac" && state != "battery" {
            return Err(zbus::fdo::Error::InvalidArgs(format!(
                "state must be 'ac' or 'battery', got '{state}'"
            )));
        }

        // Single lock acquisition: validate, apply if needed, then update assignments.
        let store = self
            .store
            .read()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;

        // Validate the profile exists, then drop the store lock before mutating channels.
        if store.get(id).is_none() {
            return Err(zbus::fdo::Error::Failed(format!("ProfileNotFound: '{id}'")));
        }
        drop(store);

        // Update assignments — the auto_switch_loop watcher will detect
        // this change and apply the profile.  We do NOT apply directly here
        // to avoid a double-apply race: the watcher and this method would
        // both write to the EC concurrently, and some ECs (notably Uniwill)
        // revert sysfs values when hit with rapid successive writes.
        let id_string = id.to_string();
        match state {
            "ac" => {
                self.assignments_tx
                    .send_modify(|a| a.ac_profile = id_string);
            }
            "battery" => {
                self.assignments_tx
                    .send_modify(|a| a.battery_profile = id_string);
            }
            _ => unreachable!(),
        }

        // Clearing any manual desktop override AFTER updating assignments avoids a
        // transient apply of the old assignment before switching to the new one.
        let current_power = *self.power_rx.borrow();
        let matches_current = matches!(
            (state, current_power),
            ("ac", crate::power_monitor::PowerState::Ac)
                | ("battery", crate::power_monitor::PowerState::Battery)
        );
        if matches_current {
            self.power_mode_tx
                .send_if_modified(|pm| pm.clear_override());
        }

        if let Ok(mut config) = self.daemon_config.write() {
            config.profiles = self.assignments_rx.borrow().clone();
            if let Err(e) = config.save(std::path::Path::new(crate::config::DEFAULT_CONFIG_PATH)) {
                tracing::warn!("failed to save profile assignments: {e}");
            }
        }

        Ok(())
    }
}

/// Map io::Error to the appropriate D-Bus error.
fn map_io_error(e: std::io::Error) -> zbus::fdo::Error {
    match e.kind() {
        std::io::ErrorKind::NotFound => zbus::fdo::Error::Failed(format!("ProfileNotFound: {e}")),
        std::io::ErrorKind::PermissionDenied => {
            zbus::fdo::Error::Failed(format!("ProfileReadOnly: {e}"))
        }
        std::io::ErrorKind::AlreadyExists => {
            zbus::fdo::Error::Failed(format!("InvalidProfile: {e}"))
        }
        _ => zbus::fdo::Error::Failed(format!("StorageError: {e}")),
    }
}

#[interface(name = "com.tuxedocomputers.tccd.Profile")]
impl ProfileInterface {
    /// List all profiles (builtins + custom) as a TOML string.
    fn list_profiles(&self) -> zbus::fdo::Result<String> {
        let store = self
            .store
            .read()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let profiles: Vec<TuxProfile> = store.list().into_iter().cloned().collect();
        // Wrap in a table for valid TOML serialization.
        #[derive(serde::Serialize)]
        struct ProfileList {
            profiles: Vec<TuxProfile>,
        }
        let wrapper = ProfileList { profiles };
        toml::to_string(&wrapper).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Get a single profile by ID as a TOML string.
    fn get_profile(&self, id: &str) -> zbus::fdo::Result<String> {
        let store = self
            .store
            .read()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        let profile = store
            .get(id)
            .ok_or_else(|| zbus::fdo::Error::Failed(format!("ProfileNotFound: '{id}'")))?;
        toml::to_string_pretty(profile).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Create a new custom profile from a TOML string. Returns the new ID.
    fn create_profile(&self, toml_str: &str) -> zbus::fdo::Result<String> {
        let profile: TuxProfile = toml::from_str(toml_str)
            .map_err(|e| zbus::fdo::Error::Failed(format!("InvalidProfile: {e}")))?;
        let mut store = self
            .store
            .write()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        store.create(profile).map_err(map_io_error)
    }

    /// Update an existing custom profile from a TOML string.
    fn update_profile(&self, id: &str, toml_str: &str) -> zbus::fdo::Result<()> {
        let profile: TuxProfile = toml::from_str(toml_str)
            .map_err(|e| zbus::fdo::Error::Failed(format!("InvalidProfile: {e}")))?;
        let mut store = self
            .store
            .write()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        store.update(id, profile).map_err(map_io_error)?;
        drop(store);

        // If the updated profile is currently active (respecting holds and
        // overrides), re-apply it to hardware by nudging the assignments watcher.
        if self.effective_profile_id() == id {
            // send_modify with identity triggers changed() notification.
            self.assignments_tx.send_modify(|_| {});
        }

        Ok(())
    }

    /// Delete a custom profile by ID.
    fn delete_profile(&self, id: &str) -> zbus::fdo::Result<()> {
        let mut store = self
            .store
            .write()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        store.delete(id).map_err(map_io_error)
    }

    /// Copy a profile, returning the new profile's ID.
    fn copy_profile(&self, id: &str) -> zbus::fdo::Result<String> {
        let mut store = self
            .store
            .write()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        store.copy(id).map_err(map_io_error)
    }

    /// Set the active profile for a given power state ("ac" or "battery").
    ///
    /// Validates the profile exists, updates assignments, and applies
    /// immediately if the current power state matches.
    async fn set_active_profile(
        &self,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        id: &str,
        state: &str,
    ) -> zbus::fdo::Result<()> {
        self.set_active_profile_inner(id, state)?;

        // Emit the ProfileChanged signal.
        Self::profile_changed(&emitter, id, state)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(format!("signal emission failed: {e}")))?;

        Ok(())
    }

    /// Get the current profile assignments as TOML.
    fn get_profile_assignments(&self) -> zbus::fdo::Result<String> {
        let assignments = self.assignments_rx.borrow().clone();
        toml::to_string(&assignments).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Get the desktop power mode state (slots, active override, and holds) as TOML.
    fn get_power_mode_state(&self) -> zbus::fdo::Result<String> {
        let (active_slot, effective_profile_id) = super::resolve_power_mode_pair(
            &self.power_mode_rx,
            &self.assignments_rx,
            &self.power_rx,
            &self.slots,
        );
        let power_mode = self.power_mode_rx.borrow();
        let holds = power_mode
            .holds()
            .iter()
            .map(|h| PowerModeHoldInfo {
                slot: h.slot.as_str().to_string(),
                reason: h.reason.clone(),
                application_id: h.application_id.clone(),
            })
            .collect();
        let resp = PowerModeStateResponse {
            enabled: self.power_profiles_enabled,
            active_slot: active_slot.to_string(),
            effective_profile_id,
            manual_override: power_mode.manual_override().map(|s| s.as_str().to_string()),
            power_saver: self.slots.power_saver.clone(),
            balanced: self.slots.balanced.clone(),
            performance: self.slots.performance.clone(),
            holds,
        };
        toml::to_string(&resp).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Signal emitted on profile activation.
    #[zbus(signal)]
    async fn profile_changed(
        signal_emitter: &zbus::object_server::SignalEmitter<'_>,
        profile_id: &str,
        state: &str,
    ) -> zbus::Result<()>;

    /// Signal emitted when desktop power-mode slot or effective profile changes.
    #[zbus(signal)]
    pub async fn power_mode_changed(
        signal_emitter: &zbus::object_server::SignalEmitter<'_>,
        active_slot: &str,
        effective_profile_id: &str,
    ) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::power_monitor::PowerState;
    use tux_core::fan_curve::FanConfig;

    #[derive(serde::Deserialize)]
    struct ProfileList {
        profiles: Vec<tux_core::profile::TuxProfile>,
    }

    fn make_test_iface(dir: &std::path::Path) -> (ProfileInterface, watch::Receiver<FanConfig>) {
        let store = Arc::new(RwLock::new(ProfileStore::new(dir).unwrap()));
        let assignments = ProfileAssignments::default();
        let (assignments_tx, assignments_rx) = watch::channel(assignments);
        let (config_tx, config_rx) = watch::channel(FanConfig::default());
        let applier = Arc::new(ProfileApplier::new(
            config_tx,
            None,
            None,
            None,
            None,
            vec![],
            None,
        ));
        let (_, power_rx) = watch::channel(PowerState::Ac);
        let daemon_config = Arc::new(std::sync::RwLock::new(
            crate::config::DaemonConfig::default(),
        ));

        (
            ProfileInterface::new(
                store,
                Arc::new(assignments_tx),
                assignments_rx,
                applier,
                power_rx,
                daemon_config,
            ),
            config_rx,
        )
    }

    #[test]
    fn list_profiles_returns_builtins() {
        let dir = tempfile::tempdir().unwrap();
        let (iface, _rx) = make_test_iface(dir.path());
        let result = iface.list_profiles().unwrap();
        let list: ProfileList = toml::from_str(&result).unwrap();
        assert_eq!(list.profiles.len(), 4);
    }

    #[test]
    fn get_profile_returns_correct_id() {
        let dir = tempfile::tempdir().unwrap();
        let (iface, _rx) = make_test_iface(dir.path());
        let result = iface.get_profile("__office__").unwrap();
        let profile: tux_core::profile::TuxProfile = toml::from_str(&result).unwrap();
        assert_eq!(profile.id, "__office__");
        assert_eq!(profile.name, "Office");
    }

    #[test]
    fn get_profile_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let (iface, _rx) = make_test_iface(dir.path());
        let err = iface.get_profile("nonexistent").unwrap_err();
        assert!(err.to_string().contains("ProfileNotFound"));
    }

    #[test]
    fn create_then_list_includes_new() {
        let dir = tempfile::tempdir().unwrap();
        let (iface, _rx) = make_test_iface(dir.path());

        let toml = r#"
id = "custom1"
name = "Custom Profile"
description = "Test"
is_default = false

[fan]
enabled = true
mode = "CustomCurve"
min_speed_percent = 20
max_speed_percent = 100
curve = []

[cpu]
governor = "schedutil"
no_turbo = false

[keyboard]
brightness = 100

[display]

[charging]
"#;
        let id = iface.create_profile(toml).unwrap();
        assert_eq!(id, "custom1");

        let list = iface.list_profiles().unwrap();
        let parsed: ProfileList = toml::from_str(&list).unwrap();
        assert_eq!(parsed.profiles.len(), 5);
        assert!(parsed.profiles.iter().any(|p| p.id == "custom1"));
    }

    #[test]
    fn update_then_get_reflects_change() {
        let dir = tempfile::tempdir().unwrap();
        let (iface, _rx) = make_test_iface(dir.path());

        let create_toml = r#"
id = "custom2"
name = "Original Name"
description = "Test"
is_default = false

[fan]
enabled = true
mode = "Auto"
min_speed_percent = 0
max_speed_percent = 100
curve = []

[cpu]
governor = "powersave"
no_turbo = false

[keyboard]
brightness = 50

[display]

[charging]
"#;
        iface.create_profile(create_toml).unwrap();

        let update_toml = r#"
id = "custom2"
name = "Updated Name"
description = "Updated"
is_default = false

[fan]
enabled = true
mode = "CustomCurve"
min_speed_percent = 30
max_speed_percent = 100
curve = []

[cpu]
governor = "performance"
no_turbo = false

[keyboard]
brightness = 80

[display]

[charging]
"#;
        iface.update_profile("custom2", update_toml).unwrap();

        let result = iface.get_profile("custom2").unwrap();
        let profile: tux_core::profile::TuxProfile = toml::from_str(&result).unwrap();
        assert_eq!(profile.name, "Updated Name");
        assert_eq!(profile.fan.min_speed_percent, 30);
    }

    #[test]
    fn delete_then_list_excludes() {
        let dir = tempfile::tempdir().unwrap();
        let (iface, _rx) = make_test_iface(dir.path());

        let toml = r#"
id = "to_delete"
name = "Delete Me"
description = ""
is_default = false

[fan]
enabled = false
mode = "Auto"
min_speed_percent = 0
max_speed_percent = 100
curve = []

[cpu]
governor = "powersave"
no_turbo = false

[keyboard]
brightness = 50

[display]

[charging]
"#;
        iface.create_profile(toml).unwrap();
        assert!(iface.get_profile("to_delete").is_ok());

        iface.delete_profile("to_delete").unwrap();

        let err = iface.get_profile("to_delete").unwrap_err();
        assert!(err.to_string().contains("ProfileNotFound"));
    }

    #[test]
    fn delete_builtin_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (iface, _rx) = make_test_iface(dir.path());
        let err = iface.delete_profile("__office__").unwrap_err();
        assert!(err.to_string().contains("ProfileReadOnly"));
    }

    #[test]
    fn update_builtin_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (iface, _rx) = make_test_iface(dir.path());
        let err = iface.update_profile("__office__", "").unwrap_err();
        // Could be InvalidProfile (parse error) or ProfileReadOnly
        assert!(
            err.to_string().contains("InvalidProfile")
                || err.to_string().contains("ProfileReadOnly")
        );
    }

    #[test]
    fn copy_profile_creates_new() {
        let dir = tempfile::tempdir().unwrap();
        let (iface, _rx) = make_test_iface(dir.path());

        let new_id = iface.copy_profile("__office__").unwrap();
        assert_ne!(new_id, "__office__");

        let list = iface.list_profiles().unwrap();
        let parsed: ProfileList = toml::from_str(&list).unwrap();
        assert_eq!(parsed.profiles.len(), 5);

        let copy = parsed.profiles.iter().find(|p| p.id == new_id).unwrap();
        assert!(copy.name.contains("Copy"));
    }

    #[test]
    fn set_active_profile_updates_assignments() {
        let dir = tempfile::tempdir().unwrap();
        let (iface, _rx) = make_test_iface(dir.path());

        iface.set_active_profile_inner("__quiet__", "ac").unwrap();

        let assignments_toml = iface.get_profile_assignments().unwrap();
        let assignments: ProfileAssignments = toml::from_str(&assignments_toml).unwrap();
        assert_eq!(assignments.ac_profile, "__quiet__");
        // battery should be unchanged
        assert_eq!(assignments.battery_profile, "__quiet__");
    }

    #[test]
    fn set_active_profile_invalid_id_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (iface, _rx) = make_test_iface(dir.path());

        let err = iface
            .set_active_profile_inner("nonexistent", "ac")
            .unwrap_err();
        assert!(err.to_string().contains("ProfileNotFound"));
    }

    #[test]
    fn create_invalid_toml_fails() {
        let dir = tempfile::tempdir().unwrap();
        let (iface, _rx) = make_test_iface(dir.path());

        let err = iface.create_profile("not valid toml {{{").unwrap_err();
        assert!(err.to_string().contains("InvalidProfile"));
    }

    #[test]
    fn get_power_mode_state_default_and_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let (iface, _rx) = make_test_iface(dir.path());

        let resp: PowerModeStateResponse =
            toml::from_str(&iface.get_power_mode_state().unwrap()).unwrap();
        assert!(!resp.enabled);
        assert_eq!(resp.active_slot, "balanced");
        assert_eq!(resp.effective_profile_id, "__office__");
        assert_eq!(resp.manual_override, None);
        assert!(resp.holds.is_empty());
    }

    #[test]
    fn get_power_mode_state_with_override_and_holds() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(RwLock::new(ProfileStore::new(dir.path()).unwrap()));
        let (assignments_tx, assignments_rx) = watch::channel(ProfileAssignments::default());
        let (config_tx, _config_rx) = watch::channel(FanConfig::default());
        let applier = Arc::new(ProfileApplier::new(
            config_tx,
            None,
            None,
            None,
            None,
            vec![],
            None,
        ));
        let (_power_tx, power_rx) = watch::channel(crate::power_monitor::PowerState::Ac);
        let daemon_config = Arc::new(std::sync::RwLock::new(
            crate::config::DaemonConfig::default(),
        ));
        let mut pm = PowerModeState::new();
        pm.set_override(crate::power_mode::PowerProfileSlot::Performance);
        pm.hold(
            crate::power_mode::PowerProfileSlot::PowerSaver,
            "Low battery",
            "org.gnome.SettingsDaemon.Power",
            ":1.42",
        )
        .unwrap();
        let (pm_tx, _pm_rx) = watch::channel(pm);
        let pm_tx = Arc::new(pm_tx);

        let iface = ProfileInterface::new(
            store,
            Arc::new(assignments_tx),
            assignments_rx,
            applier,
            power_rx,
            daemon_config,
        )
        .with_power_mode(pm_tx, PowerProfilesConfig::default(), true);

        let resp: PowerModeStateResponse =
            toml::from_str(&iface.get_power_mode_state().unwrap()).unwrap();
        assert!(resp.enabled);
        assert_eq!(resp.active_slot, "power-saver");
        assert_eq!(resp.effective_profile_id, "__max_energy_save__");
        assert_eq!(resp.manual_override.as_deref(), Some("performance"));
        assert_eq!(resp.holds.len(), 1);
        assert_eq!(resp.holds[0].slot, "power-saver");
        assert_eq!(resp.holds[0].reason, "Low battery");
        assert_eq!(
            resp.holds[0].application_id,
            "org.gnome.SettingsDaemon.Power"
        );
    }

    #[test]
    fn update_profile_nudges_assignments_when_overridden_profile_updated() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(RwLock::new(ProfileStore::new(dir.path()).unwrap()));
        // AC points to __office__, but balanced slot is overridden to custom1.
        let (assignments_tx, mut assignments_rx) = watch::channel(ProfileAssignments::default());
        let _ = assignments_rx.borrow_and_update();
        let (config_tx, _config_rx) = watch::channel(FanConfig::default());
        let applier = Arc::new(ProfileApplier::new(
            config_tx,
            None,
            None,
            None,
            None,
            vec![],
            None,
        ));
        let (_power_tx, power_rx) = watch::channel(crate::power_monitor::PowerState::Ac);
        let daemon_config = Arc::new(std::sync::RwLock::new(
            crate::config::DaemonConfig::default(),
        ));
        let slots = PowerProfilesConfig {
            balanced: "custom1".into(),
            ..PowerProfilesConfig::default()
        };

        let pm_tx = Arc::new(watch::channel(PowerModeState::new()).0);

        let iface = ProfileInterface::new(
            store,
            Arc::new(assignments_tx),
            assignments_rx.clone(),
            applier,
            power_rx,
            daemon_config,
        )
        .with_power_mode(pm_tx.clone(), slots, true);

        let make_custom = |id: &str, brightness: u8| {
            format!(
                r#"
id = "{id}"
name = "Custom {id}"
description = "Test"
is_default = false

[fan]
enabled = true
mode = "Auto"
min_speed_percent = 0
max_speed_percent = 100
curve = []

[cpu]
governor = "powersave"
no_turbo = false

[keyboard]
brightness = {brightness}

[display]

[charging]
"#
            )
        };
        iface.create_profile(&make_custom("custom1", 30)).unwrap();
        iface.create_profile(&make_custom("custom_ac", 30)).unwrap();
        iface.set_active_profile_inner("custom_ac", "ac").unwrap();
        pm_tx.send_modify(|pm| {
            pm.set_override(crate::power_mode::PowerProfileSlot::Balanced);
        });
        let _ = assignments_rx.borrow_and_update();

        // Updating the overridden profile nudges assignments_rx.
        iface
            .update_profile("custom1", &make_custom("custom1", 60))
            .unwrap();
        assert!(assignments_rx.has_changed().unwrap());

        // Clear seen state, then update the underlying (non-effective) AC profile:
        // must NOT nudge while balanced override is active.
        let _ = assignments_rx.borrow_and_update();
        iface
            .update_profile("custom_ac", &make_custom("custom_ac", 80))
            .unwrap();
        assert!(!assignments_rx.has_changed().unwrap());
    }

    #[test]
    fn set_active_profile_for_current_power_clears_manual_override_and_keeps_holds() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(RwLock::new(ProfileStore::new(dir.path()).unwrap()));
        let (assignments_tx, assignments_rx) = watch::channel(ProfileAssignments::default());
        let (config_tx, _config_rx) = watch::channel(FanConfig::default());
        let applier = Arc::new(ProfileApplier::new(
            config_tx,
            None,
            None,
            None,
            None,
            vec![],
            None,
        ));
        let (_power_tx, power_rx) = watch::channel(PowerState::Ac);
        let daemon_config = Arc::new(std::sync::RwLock::new(
            crate::config::DaemonConfig::default(),
        ));

        let mut pm = PowerModeState::new();
        pm.set_override(crate::power_mode::PowerProfileSlot::Performance);
        let (pm_tx, pm_rx) = watch::channel(pm);
        let pm_tx = Arc::new(pm_tx);

        let iface = ProfileInterface::new(
            store,
            Arc::new(assignments_tx),
            assignments_rx,
            applier,
            power_rx,
            daemon_config,
        )
        .with_power_mode(pm_tx.clone(), PowerProfilesConfig::default(), true);

        // Changing AC profile while on AC must clear the manual override, and re-adding
        // a hold stays intact across an AC assignment change if hold was present beforehand.
        iface.set_active_profile_inner("__quiet__", "ac").unwrap();
        let state = pm_rx.borrow();
        assert_eq!(state.manual_override(), None);
        drop(state);

        // Now set manual override + acquire hold via channel, then change AC assignment:
        // manual_override clears while holds remain intact.
        pm_tx.send_modify(|pm| {
            pm.set_override(crate::power_mode::PowerProfileSlot::Balanced);
            pm.hold(
                crate::power_mode::PowerProfileSlot::PowerSaver,
                "battery saver",
                "org.example.Saver",
                ":1.55",
            )
            .unwrap();
        });
        iface.set_active_profile_inner("__office__", "ac").unwrap();
        let state = pm_rx.borrow();
        assert_eq!(state.manual_override(), None);
        assert_eq!(state.holds().len(), 1);
    }

    #[test]
    fn set_active_profile_for_other_power_preserves_manual_override() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(RwLock::new(ProfileStore::new(dir.path()).unwrap()));
        let (assignments_tx, assignments_rx) = watch::channel(ProfileAssignments::default());
        let (config_tx, _config_rx) = watch::channel(FanConfig::default());
        let applier = Arc::new(ProfileApplier::new(
            config_tx,
            None,
            None,
            None,
            None,
            vec![],
            None,
        ));
        let (_power_tx, power_rx) = watch::channel(PowerState::Ac);
        let daemon_config = Arc::new(std::sync::RwLock::new(
            crate::config::DaemonConfig::default(),
        ));

        let mut pm = PowerModeState::new();
        pm.set_override(crate::power_mode::PowerProfileSlot::Performance);
        let (pm_tx, pm_rx) = watch::channel(pm);
        let pm_tx = Arc::new(pm_tx);

        let iface = ProfileInterface::new(
            store,
            Arc::new(assignments_tx),
            assignments_rx,
            applier,
            power_rx,
            daemon_config,
        )
        .with_power_mode(pm_tx, PowerProfilesConfig::default(), true);

        iface
            .set_active_profile_inner("__quiet__", "battery")
            .unwrap();
        assert_eq!(
            pm_rx.borrow().manual_override(),
            Some(crate::power_mode::PowerProfileSlot::Performance)
        );
    }
}
