#![cfg(target_os = "linux")]
//! Session-bus integration tests for the ppd-compatible D-Bus service
//! (`org.freedesktop.UPower.PowerProfiles` and `net.hadess.PowerProfiles`).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use futures_util::StreamExt;
use serial_test::serial;
use tokio::sync::{broadcast, watch};
use zbus::connection::Builder;
use zbus::fdo::RequestNameFlags;
use zbus::proxy;
use zbus::zvariant::OwnedValue;

use tux_core::platform::Platform;
use tux_daemon::config::{PowerProfilesConfig, ProfileAssignments};
use tux_daemon::dbus::BusType;
use tux_daemon::dbus::power_profiles::{
    self, LEGACY_BUS_NAME, LEGACY_OBJECT_PATH, PowerProfilesDeps, PowerProfilesDrivers,
    PowerProfilesHandle, UPOWER_BUS_NAME, UPOWER_OBJECT_PATH,
};
use tux_daemon::power_mode::PowerModeState;
use tux_daemon::power_monitor::PowerState;
use tux_daemon::profile_store::ProfileStore;

#[proxy(
    interface = "org.freedesktop.UPower.PowerProfiles",
    default_service = "org.freedesktop.UPower.PowerProfiles",
    default_path = "/org/freedesktop/UPower/PowerProfiles"
)]
trait UPowerPowerProfiles {
    #[zbus(property)]
    fn active_profile(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn set_active_profile(&self, value: &str) -> zbus::Result<()>;

    #[zbus(property)]
    fn profiles(&self) -> zbus::Result<Vec<HashMap<String, OwnedValue>>>;

    #[zbus(property)]
    fn performance_degraded(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn performance_inhibited(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn active_profile_holds(&self) -> zbus::Result<Vec<HashMap<String, OwnedValue>>>;

    #[zbus(property)]
    fn actions(&self) -> zbus::Result<Vec<String>>;

    #[zbus(property)]
    fn actions_info(&self) -> zbus::Result<Vec<HashMap<String, OwnedValue>>>;

    #[zbus(property)]
    fn version(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn battery_aware(&self) -> zbus::Result<bool>;

    #[zbus(property)]
    fn set_battery_aware(&self, value: bool) -> zbus::Result<()>;

    fn hold_profile(&self, profile: &str, reason: &str, application_id: &str) -> zbus::Result<u32>;
    fn release_profile(&self, cookie: u32) -> zbus::Result<()>;
    fn set_action_enabled(&self, action: &str, enabled: bool) -> zbus::Result<()>;

    #[zbus(signal)]
    fn profile_released(&self, cookie: u32) -> zbus::Result<()>;
}

mod legacy {
    use std::collections::HashMap;
    use zbus::proxy;
    use zbus::zvariant::OwnedValue;

    #[proxy(
        interface = "net.hadess.PowerProfiles",
        default_service = "net.hadess.PowerProfiles",
        default_path = "/net/hadess/PowerProfiles"
    )]
    pub trait LegacyPowerProfiles {
        #[zbus(property)]
        fn active_profile(&self) -> zbus::Result<String>;

        #[zbus(property)]
        fn set_active_profile(&self, value: &str) -> zbus::Result<()>;

        #[zbus(property)]
        fn profiles(&self) -> zbus::Result<Vec<HashMap<String, OwnedValue>>>;

        #[zbus(property)]
        fn active_profile_holds(&self) -> zbus::Result<Vec<HashMap<String, OwnedValue>>>;

        #[zbus(property)]
        fn version(&self) -> zbus::Result<String>;

        fn hold_profile(
            &self,
            profile: &str,
            reason: &str,
            application_id: &str,
        ) -> zbus::Result<u32>;
        fn release_profile(&self, cookie: u32) -> zbus::Result<()>;

        #[zbus(signal)]
        fn profile_released(&self, cookie: u32) -> zbus::Result<()>;
    }
}

use legacy::LegacyPowerProfilesProxy;

struct TestPpHarness {
    _dir: tempfile::TempDir,
    handle: PowerProfilesHandle,
    client_conn: zbus::Connection,
    assignments_tx: watch::Sender<ProfileAssignments>,
    power_tx: watch::Sender<PowerState>,
    _power_mode_tx: Arc<watch::Sender<PowerModeState>>,
    _shutdown_tx: broadcast::Sender<()>,
}

impl TestPpHarness {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(RwLock::new(ProfileStore::new(dir.path()).unwrap()));
        let (power_mode_tx, power_mode_rx) = watch::channel(PowerModeState::default());
        let power_mode_tx = Arc::new(power_mode_tx);
        let (assignments_tx, assignments_rx) = watch::channel(ProfileAssignments {
            ac_profile: "__office__".to_string(),
            battery_profile: "__max_energy_save__".to_string(),
        });
        let (power_tx, power_rx) = watch::channel(PowerState::Ac);
        let (shutdown_tx, shutdown_rx) = broadcast::channel::<()>(1);

        let handle = power_profiles::serve_on_bus(PowerProfilesDeps {
            bus_type: BusType::Session,
            power_mode_tx: power_mode_tx.clone(),
            power_mode_rx,
            assignments_rx,
            power_rx,
            slots: PowerProfilesConfig::default(),
            store,
            drivers: PowerProfilesDrivers {
                cpu_driver: Some("intel_pstate".to_string()),
                platform_driver: Some("tux-daemon (uniwill)".to_string()),
            },
            shutdown_rx,
        })
        .await
        .expect("serve_on_bus failed")
        .expect("expected session bus names to be claimed");

        let client_conn = Builder::session().unwrap().build().await.unwrap();

        Self {
            _dir: dir,
            handle,
            client_conn,
            assignments_tx,
            power_tx,
            _power_mode_tx: power_mode_tx,
            _shutdown_tx: shutdown_tx,
        }
    }

    async fn shutdown(self) {
        let _ = self.client_conn.close().await;
        self.handle.shutdown().await;
    }
}

async fn wait_for_slot_signal(
    stream: &mut zbus::proxy::PropertyStream<'_, String>,
    expected: &str,
) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(changed) = stream.next().await {
            if let Ok(value) = changed.get().await
                && value == expected
            {
                return;
            }
        }
        panic!("property stream ended before receiving '{expected}'");
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for ActiveProfile='{expected}' signal"));
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn properties_and_legacy_interface_roundtrip() {
    let h = TestPpHarness::start().await;
    assert!(h.handle.claimed_upower());
    assert!(h.handle.claimed_legacy());

    let upower = UPowerPowerProfilesProxy::new(&h.client_conn).await.unwrap();
    let legacy = LegacyPowerProfilesProxy::new(&h.client_conn).await.unwrap();

    assert_eq!(upower.active_profile().await.unwrap(), "balanced");
    assert_eq!(legacy.active_profile().await.unwrap(), "balanced");

    let profiles = upower.profiles().await.unwrap();
    let names: Vec<String> = profiles
        .iter()
        .map(|p| String::try_from(p["Profile"].clone()).unwrap())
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

    assert_eq!(legacy.profiles().await.unwrap().len(), 3);
    assert_eq!(upower.performance_degraded().await.unwrap(), "");
    assert_eq!(upower.performance_inhibited().await.unwrap(), "");
    assert!(upower.active_profile_holds().await.unwrap().is_empty());
    assert!(upower.actions().await.unwrap().is_empty());
    assert!(upower.actions_info().await.unwrap().is_empty());
    assert!(upower.version().await.unwrap().starts_with("tux-daemon "));
    assert_eq!(
        legacy.version().await.unwrap(),
        upower.version().await.unwrap()
    );
    assert!(upower.battery_aware().await.unwrap());

    assert!(upower.set_battery_aware(false).await.is_err());
    assert!(
        upower
            .set_action_enabled("trickle_charge", true)
            .await
            .is_err()
    );

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn active_profile_write_and_properties_changed() {
    let h = TestPpHarness::start().await;
    let upower = UPowerPowerProfilesProxy::new(&h.client_conn).await.unwrap();
    let legacy = LegacyPowerProfilesProxy::new(&h.client_conn).await.unwrap();

    let mut upower_stream = upower.receive_active_profile_changed().await;
    let mut legacy_stream = legacy.receive_active_profile_changed().await;

    // Drain initial cached-value item yielded by zbus property stream if present.
    let _ = tokio::time::timeout(Duration::from_millis(50), upower_stream.next()).await;
    let _ = tokio::time::timeout(Duration::from_millis(50), legacy_stream.next()).await;

    // External power-state change emits PropertiesChanged on both interfaces.
    h.power_tx.send(PowerState::Battery).unwrap();
    wait_for_slot_signal(&mut upower_stream, "power-saver").await;
    wait_for_slot_signal(&mut legacy_stream, "power-saver").await;

    // External assignment to an unmapped profile reports "custom".
    h.assignments_tx
        .send_modify(|a| a.battery_profile = "__quiet__".to_string());
    wait_for_slot_signal(&mut upower_stream, "custom").await;
    wait_for_slot_signal(&mut legacy_stream, "custom").await;

    // Setting via UPower updates both interfaces and emits PropertiesChanged once per interface.
    upower.set_active_profile("performance").await.unwrap();
    wait_for_slot_signal(&mut upower_stream, "performance").await;
    wait_for_slot_signal(&mut legacy_stream, "performance").await;
    assert!(
        tokio::time::timeout(Duration::from_millis(100), upower_stream.next())
            .await
            .is_err(),
        "Set(ActiveProfile) must not emit duplicate PropertiesChanged on target interface"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), legacy_stream.next())
            .await
            .is_err(),
        "Set(ActiveProfile) must not emit duplicate PropertiesChanged on sibling interface"
    );
    assert_eq!(
        legacy
            .inner()
            .get_property::<String>("ActiveProfile")
            .await
            .unwrap(),
        "performance"
    );

    // Invalid slot writes return errors.
    assert!(upower.set_active_profile("unknown").await.is_err());
    assert!(upower.set_active_profile("custom").await.is_err());

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn hold_release_precedence_and_manual_override_emits_profile_released() {
    let h = TestPpHarness::start().await;
    let upower = UPowerPowerProfilesProxy::builder(&h.client_conn)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .unwrap();
    let cached_upower = UPowerPowerProfilesProxy::new(&h.client_conn).await.unwrap();
    let legacy = LegacyPowerProfilesProxy::new(&h.client_conn).await.unwrap();
    let mut released_stream = upower.receive_profile_released().await.unwrap();
    let mut legacy_released_stream = legacy.receive_profile_released().await.unwrap();
    let mut holds_stream = cached_upower.receive_active_profile_holds_changed().await;
    let _ = tokio::time::timeout(Duration::from_millis(50), holds_stream.next()).await;

    assert!(
        upower
            .hold_profile("balanced", "not allowed", "app")
            .await
            .is_err()
    );
    assert!(upower.release_profile(9999).await.is_err());

    let perf_cookie = upower
        .hold_profile("performance", "building", "cargo")
        .await
        .unwrap();
    assert_eq!(upower.active_profile().await.unwrap(), "performance");
    let changed_holds = tokio::time::timeout(Duration::from_secs(2), holds_stream.next())
        .await
        .expect("timed out waiting for ActiveProfileHolds PropertiesChanged")
        .expect("holds stream ended")
        .get()
        .await
        .unwrap();
    assert_eq!(changed_holds.len(), 1);

    let saver_cookie = upower
        .hold_profile("power-saver", "low battery", "gsd-power")
        .await
        .unwrap();
    assert_eq!(upower.active_profile().await.unwrap(), "power-saver");
    let changed_holds_two = tokio::time::timeout(Duration::from_secs(2), holds_stream.next())
        .await
        .expect("timed out waiting for 2-hold ActiveProfileHolds PropertiesChanged")
        .expect("holds stream ended")
        .get()
        .await
        .unwrap();
    assert_eq!(changed_holds_two.len(), 2);

    let holds = upower.active_profile_holds().await.unwrap();
    assert_eq!(holds.len(), 2);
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
        "building"
    );

    // Explicit ReleaseProfile must NOT emit ProfileReleased, and updates ActiveProfileHolds.
    upower.release_profile(saver_cookie).await.unwrap();
    assert_eq!(upower.active_profile().await.unwrap(), "performance");
    let changed_holds = tokio::time::timeout(Duration::from_secs(2), holds_stream.next())
        .await
        .expect("timed out waiting for ActiveProfileHolds PropertiesChanged on release")
        .expect("holds stream ended")
        .get()
        .await
        .unwrap();
    assert_eq!(changed_holds.len(), 1);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), released_stream.next())
            .await
            .is_err(),
        "explicit ReleaseProfile must not emit ProfileReleased"
    );

    // Manual override drops remaining hold and emits ProfileReleased(perf_cookie) on both interfaces.
    upower.set_active_profile("balanced").await.unwrap();
    let sig = tokio::time::timeout(Duration::from_secs(2), released_stream.next())
        .await
        .expect("timed out waiting for ProfileReleased signal")
        .expect("ProfileReleased stream ended");
    assert_eq!(sig.args().unwrap().cookie, perf_cookie);
    let legacy_sig = tokio::time::timeout(Duration::from_secs(2), legacy_released_stream.next())
        .await
        .expect("timed out waiting for legacy ProfileReleased signal")
        .expect("legacy ProfileReleased stream ended");
    assert_eq!(legacy_sig.args().unwrap().cookie, perf_cookie);
    assert!(upower.active_profile_holds().await.unwrap().is_empty());
    assert_eq!(upower.active_profile().await.unwrap(), "balanced");

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn hold_auto_releases_when_holder_disconnects() {
    let h = TestPpHarness::start().await;
    let observer = UPowerPowerProfilesProxy::new(&h.client_conn).await.unwrap();
    let live_observer = UPowerPowerProfilesProxy::builder(&h.client_conn)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
        .unwrap();
    let mut released_stream = observer.receive_profile_released().await.unwrap();
    let mut active_stream = observer.receive_active_profile_changed().await;
    let _ = tokio::time::timeout(Duration::from_millis(50), active_stream.next()).await;

    // Independent second connection acts as the holding client.
    let holder_conn = Builder::session().unwrap().build().await.unwrap();
    let holder = UPowerPowerProfilesProxy::new(&holder_conn).await.unwrap();
    let cookie = holder
        .hold_profile("performance", "game running", "steam")
        .await
        .unwrap();
    wait_for_slot_signal(&mut active_stream, "performance").await;
    assert_eq!(live_observer.active_profile_holds().await.unwrap().len(), 1);

    // Claiming and releasing an unrelated well-known name must NOT drop the hold
    // while the unique connection stays open.
    holder_conn
        .request_name("com.tuxedocomputers.tccd.TestTempHold")
        .await
        .unwrap();
    holder_conn
        .release_name("com.tuxedocomputers.tccd.TestTempHold")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(live_observer.active_profile_holds().await.unwrap().len(), 1);

    // Closing the holder's connection must drop its hold and emit ProfileReleased(cookie).
    holder_conn.close().await.unwrap();
    let sig = tokio::time::timeout(Duration::from_secs(2), released_stream.next())
        .await
        .expect("timed out waiting for ProfileReleased after disconnect")
        .expect("ProfileReleased stream ended");
    assert_eq!(sig.args().unwrap().cookie, cookie);
    wait_for_slot_signal(&mut active_stream, "balanced").await;
    assert!(
        live_observer
            .active_profile_holds()
            .await
            .unwrap()
            .is_empty()
    );

    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn backs_off_gracefully_when_bus_names_already_owned() {
    let blocker = Builder::session().unwrap().build().await.unwrap();
    blocker
        .request_name_with_flags(UPOWER_BUS_NAME, RequestNameFlags::DoNotQueue.into())
        .await
        .unwrap();
    blocker
        .request_name_with_flags(LEGACY_BUS_NAME, RequestNameFlags::DoNotQueue.into())
        .await
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(RwLock::new(ProfileStore::new(dir.path()).unwrap()));
    let (power_mode_tx, power_mode_rx) = watch::channel(PowerModeState::default());
    let (_assignments_tx, assignments_rx) = watch::channel(ProfileAssignments::default());
    let (_power_tx, power_rx) = watch::channel(PowerState::Ac);
    let (_shutdown_tx, shutdown_rx) = broadcast::channel::<()>(1);

    let result = power_profiles::serve_on_bus(PowerProfilesDeps {
        bus_type: BusType::Session,
        power_mode_tx: Arc::new(power_mode_tx),
        power_mode_rx,
        assignments_rx,
        power_rx,
        slots: PowerProfilesConfig::default(),
        store,
        drivers: PowerProfilesDrivers::detect(Platform::Uniwill),
        shutdown_rx,
    })
    .await
    .expect("backing off must not return Err");
    assert!(
        result.is_none(),
        "expected Ok(None) when both names are already owned"
    );

    blocker.close().await.unwrap();

    // Once released, serve_on_bus succeeds cleanly.
    let h = TestPpHarness::start().await;
    assert!(h.handle.claimed_upower());
    assert!(h.handle.claimed_legacy());
    h.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn claims_remaining_name_when_only_legacy_is_taken() {
    let blocker = Builder::session().unwrap().build().await.unwrap();
    blocker
        .request_name_with_flags(LEGACY_BUS_NAME, RequestNameFlags::DoNotQueue.into())
        .await
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(RwLock::new(ProfileStore::new(dir.path()).unwrap()));
    let (power_mode_tx, power_mode_rx) = watch::channel(PowerModeState::default());
    let (_assignments_tx, assignments_rx) = watch::channel(ProfileAssignments::default());
    let (_power_tx, power_rx) = watch::channel(PowerState::Ac);
    let (_shutdown_tx, shutdown_rx) = broadcast::channel::<()>(1);

    let handle = power_profiles::serve_on_bus(PowerProfilesDeps {
        bus_type: BusType::Session,
        power_mode_tx: Arc::new(power_mode_tx),
        power_mode_rx,
        assignments_rx,
        power_rx,
        slots: PowerProfilesConfig::default(),
        store,
        drivers: PowerProfilesDrivers::detect(Platform::Uniwill),
        shutdown_rx,
    })
    .await
    .expect("serve_on_bus must succeed for partial claim")
    .expect("expected UPower name to be claimed");

    assert!(handle.claimed_upower());
    assert!(!handle.claimed_legacy());

    handle.shutdown().await;
    blocker.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn busctl_user_smoke_test() {
    let has_busctl = tokio::process::Command::new("busctl")
        .arg("--version")
        .output()
        .await
        .is_ok_and(|o| o.status.success());
    if !has_busctl {
        return;
    }

    let h = TestPpHarness::start().await;

    let out = tokio::process::Command::new("busctl")
        .args([
            "--user",
            "get-property",
            UPOWER_BUS_NAME,
            UPOWER_OBJECT_PATH,
            UPOWER_BUS_NAME,
            "ActiveProfile",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "busctl get-property failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "s \"balanced\""
    );

    let out = tokio::process::Command::new("busctl")
        .args([
            "--user",
            "set-property",
            UPOWER_BUS_NAME,
            UPOWER_OBJECT_PATH,
            UPOWER_BUS_NAME,
            "ActiveProfile",
            "s",
            "performance",
        ])
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "busctl set-property failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = tokio::process::Command::new("busctl")
        .args([
            "--user",
            "get-property",
            LEGACY_BUS_NAME,
            LEGACY_OBJECT_PATH,
            LEGACY_BUS_NAME,
            "ActiveProfile",
        ])
        .output()
        .await
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "s \"performance\""
    );

    // Short-lived `busctl` HoldProfile returns a cookie and is automatically released when busctl exits.
    let out = tokio::process::Command::new("busctl")
        .args([
            "--user",
            "call",
            UPOWER_BUS_NAME,
            UPOWER_OBJECT_PATH,
            UPOWER_BUS_NAME,
            "HoldProfile",
            "sss",
            "power-saver",
            "smoke",
            "busctl",
        ])
        .output()
        .await
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let _busctl_cookie: u32 = stdout
        .trim()
        .strip_prefix("u ")
        .expect("expected 'u <cookie>' from HoldProfile")
        .trim()
        .parse()
        .expect("cookie should be u32");

    let out = tokio::process::Command::new("busctl")
        .args([
            "--user",
            "get-property",
            UPOWER_BUS_NAME,
            UPOWER_OBJECT_PATH,
            UPOWER_BUS_NAME,
            "ActiveProfileHolds",
        ])
        .output()
        .await
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "aa{sv} 0",
        "short-lived busctl hold should be released immediately after process exit"
    );

    // Hold from our persistent test connection so we can verify `busctl` get-property and ReleaseProfile.
    let upower = UPowerPowerProfilesProxy::new(&h.client_conn).await.unwrap();
    let cookie = upower
        .hold_profile("power-saver", "persistent smoke", "test")
        .await
        .unwrap();

    let out = tokio::process::Command::new("busctl")
        .args([
            "--user",
            "get-property",
            UPOWER_BUS_NAME,
            UPOWER_OBJECT_PATH,
            UPOWER_BUS_NAME,
            "ActiveProfile",
        ])
        .output()
        .await
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "s \"power-saver\""
    );

    let out = tokio::process::Command::new("busctl")
        .args([
            "--user",
            "call",
            UPOWER_BUS_NAME,
            UPOWER_OBJECT_PATH,
            UPOWER_BUS_NAME,
            "ReleaseProfile",
            "u",
            &cookie.to_string(),
        ])
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "busctl ReleaseProfile failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = tokio::process::Command::new("busctl")
        .args([
            "--user",
            "get-property",
            UPOWER_BUS_NAME,
            UPOWER_OBJECT_PATH,
            UPOWER_BUS_NAME,
            "ActiveProfile",
        ])
        .output()
        .await
        .unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "s \"performance\""
    );

    h.shutdown().await;
}
