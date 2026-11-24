#![cfg(target_os = "linux")]
//! Integration tests: full daemon D-Bus roundtrips on the session bus.
//!
//! These tests start a real D-Bus service with mock backends and exercise
//! the D-Bus API. They require a running D-Bus session bus (available on
//! any Linux desktop; in CI use `dbus-run-session`).

mod common;

use serial_test::serial;
use tux_core::backend::fan::FanBackend;
use tux_core::device_table;
use tux_core::dmi::{DetectedDevice, DmiInfo};
use tux_core::fan_curve::FanConfig;
use tux_core::platform::Platform;
use zbus::proxy;

/// D-Bus proxy for the Fan interface.
#[proxy(
    interface = "com.tuxedocomputers.tccd.Fan",
    default_service = "com.tuxedocomputers.tccd",
    default_path = "/com/tuxedocomputers/tccd"
)]
trait Fan {
    fn set_fan_speed(&self, fan_index: u32, pwm: u8) -> zbus::Result<()>;
    fn set_auto_mode(&self, fan_index: u32) -> zbus::Result<()>;
    fn get_fan_speed(&self, fan_index: u32) -> zbus::Result<u32>;
    fn get_temperature(&self, sensor_index: u32) -> zbus::Result<i32>;
    fn get_active_fan_curve(&self) -> zbus::Result<String>;
    fn set_fan_curve(&self, toml_str: &str) -> zbus::Result<()>;
    fn set_fan_mode(&self, mode: &str) -> zbus::Result<()>;
}

/// D-Bus proxy for the Profile interface.
#[proxy(
    interface = "com.tuxedocomputers.tccd.Profile",
    default_service = "com.tuxedocomputers.tccd",
    default_path = "/com/tuxedocomputers/tccd"
)]
trait Profile {
    fn list_profiles(&self) -> zbus::Result<String>;
    fn get_profile(&self, id: &str) -> zbus::Result<String>;
    fn create_profile(&self, toml_str: &str) -> zbus::Result<String>;
    fn delete_profile(&self, id: &str) -> zbus::Result<()>;
    fn copy_profile(&self, id: &str) -> zbus::Result<String>;
    fn set_active_profile(&self, id: &str, state: &str) -> zbus::Result<()>;
    fn get_power_mode_state(&self) -> zbus::Result<String>;

    #[zbus(signal)]
    fn power_mode_changed(
        &self,
        active_slot: String,
        effective_profile_id: String,
    ) -> zbus::Result<()>;
}

/// D-Bus proxy for the Device interface (properties only).
#[proxy(
    interface = "com.tuxedocomputers.tccd.Device",
    default_service = "com.tuxedocomputers.tccd",
    default_path = "/com/tuxedocomputers/tccd"
)]
trait Device {
    #[zbus(property)]
    fn device_name(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn platform(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn daemon_version(&self) -> zbus::Result<String>;
}

/// D-Bus proxy for the System interface.
#[proxy(
    interface = "com.tuxedocomputers.tccd.System",
    default_service = "com.tuxedocomputers.tccd",
    default_path = "/com/tuxedocomputers/tccd"
)]
trait System {
    fn get_power_state(&self) -> zbus::Result<String>;
    fn get_gpu_info(&self) -> zbus::Result<String>;
    fn get_active_profile_name(&self) -> zbus::Result<String>;
}

/// D-Bus proxy for the Settings interface.
#[proxy(
    interface = "com.tuxedocomputers.tccd.Settings",
    default_service = "com.tuxedocomputers.tccd",
    default_path = "/com/tuxedocomputers/tccd"
)]
trait Settings {
    fn get_capabilities(&self) -> zbus::Result<String>;
}

/// D-Bus proxy for the CPU interface.
#[proxy(
    interface = "com.tuxedocomputers.tccd.Cpu",
    default_service = "com.tuxedocomputers.tccd",
    default_path = "/com/tuxedocomputers/tccd"
)]
trait Cpu {
    fn get_tdp_bounds(&self) -> zbus::Result<String>;
}

fn test_device() -> DetectedDevice {
    DetectedDevice {
        descriptor: device_table::fallback_for_platform(Platform::Uniwill),
        dmi: DmiInfo {
            board_vendor: "TUXEDO".to_string(),
            board_name: "TEST".to_string(),
            product_sku: "TEST_SKU".to_string(),
            sys_vendor: "TUXEDO".to_string(),
            product_name: "Test Laptop".to_string(),
            product_version: "1.0".to_string(),
        },
        exact_match: false,
    }
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn device_info_roundtrip() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let proxy = DeviceProxy::new(&daemon.connection).await.unwrap();
    let name = proxy.device_name().await.unwrap();
    assert_eq!(name, "Unknown Uniwill Device");

    let platform = proxy.platform().await.unwrap();
    assert!(!platform.is_empty());

    let version = proxy.daemon_version().await.unwrap();
    assert!(!version.is_empty());

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn fan_read_write_roundtrip() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let proxy = FanProxy::new(&daemon.connection).await.unwrap();

    // Read initial temperature (set to 45 in TestDaemon::start).
    let temp = proxy.get_temperature(0).await.unwrap();
    assert_eq!(temp, 45_000); // millidegrees

    // Read initial RPM.
    let rpm = proxy.get_fan_speed(0).await.unwrap();
    assert_eq!(rpm, 2400);

    // Switch to manual mode so the engine stops overwriting PWM.
    proxy.set_fan_mode("manual").await.unwrap();
    // Give the engine time to observe the mode change.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // Write PWM then verify via mock backend.
    proxy.set_fan_speed(0, 128).await.unwrap();
    assert_eq!(daemon.fan_backend.read_pwm(0).unwrap(), 128);
    assert!(!daemon.fan_backend.is_auto(0));

    // Restore auto mode.
    proxy.set_auto_mode(0).await.unwrap();
    assert!(daemon.fan_backend.is_auto(0));

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn profile_crud_roundtrip() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let proxy = ProfileProxy::new(&daemon.connection).await.unwrap();

    // List initial profiles (should have builtins).
    let list = proxy.list_profiles().await.unwrap();
    assert!(list.contains("__office__"));

    // Create a new profile.
    let new_profile_toml = r#"
id = "test-profile"
name = "Test Profile"

[fan]
mode = "CustomCurve"
min_speed_percent = 30

[[fan.curve]]
temp = 30
speed = 0

[[fan.curve]]
temp = 50
speed = 30

[[fan.curve]]
temp = 70
speed = 60

[[fan.curve]]
temp = 90
speed = 100

[cpu]
governor = "powersave"
"#;

    let id = proxy.create_profile(new_profile_toml).await.unwrap();
    assert_eq!(id, "test-profile");

    // Get the profile back.
    let profile_toml = proxy.get_profile("test-profile").await.unwrap();
    assert!(profile_toml.contains("Test Profile"));
    assert!(profile_toml.contains("min_speed_percent = 30"));

    // Delete the profile.
    proxy.delete_profile("test-profile").await.unwrap();

    // Verify it's gone.
    let result = proxy.get_profile("test-profile").await;
    assert!(result.is_err());

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn profile_copy_roundtrip() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let proxy = ProfileProxy::new(&daemon.connection).await.unwrap();

    // Copy one of the builtin profiles.
    let new_id = proxy.copy_profile("__office__").await.unwrap();
    assert!(!new_id.is_empty());
    assert_ne!(new_id, "__office__");

    // The copy should exist.
    let copy_toml = proxy.get_profile(&new_id).await.unwrap();
    assert!(copy_toml.contains("Office"));

    // Clean up.
    proxy.delete_profile(&new_id).await.unwrap();

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn system_power_state() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let proxy = SystemProxy::new(&daemon.connection).await.unwrap();
    let state = proxy.get_power_state().await.unwrap();
    // TestDaemon sets PowerState::Ac.
    assert_eq!(state, "ac");

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn settings_capabilities() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let proxy = SettingsProxy::new(&daemon.connection).await.unwrap();
    let caps = proxy.get_capabilities().await.unwrap();
    // Should be a TOML string with capabilities.
    assert!(caps.contains("fan") || caps.contains("keyboard") || caps.contains("charging"));

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn fan_curve_roundtrip() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let proxy = FanProxy::new(&daemon.connection).await.unwrap();

    // Get current curve.
    let curve = proxy.get_active_fan_curve().await.unwrap();
    assert!(curve.contains("mode"));

    // Set a new curve (must include all required FanConfig fields).
    let new_curve = r#"
mode = "Manual"
min_speed_percent = 50
active_poll_ms = 2000
idle_poll_ms = 10000
hysteresis_degrees = 3

[[curve]]
temp = 30
speed = 20

[[curve]]
temp = 60
speed = 50

[[curve]]
temp = 80
speed = 80

[[curve]]
temp = 95
speed = 100
"#;
    proxy.set_fan_curve(new_curve).await.unwrap();

    // Verify it changed.
    let updated = proxy.get_active_fan_curve().await.unwrap();
    assert!(updated.contains("Manual"));

    daemon.stop().await;
}

// ── Error path tests ───────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn fan_invalid_index_returns_error() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let proxy = FanProxy::new(&daemon.connection).await.unwrap();

    // Fan index 99 is out of range (device has 1 fan).
    let result = proxy.set_fan_speed(99, 128).await;
    assert!(result.is_err());

    let result = proxy.get_fan_speed(99).await;
    assert!(result.is_err());

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn profile_delete_builtin_returns_error() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let proxy = ProfileProxy::new(&daemon.connection).await.unwrap();

    // Builtin profiles cannot be deleted.
    let result = proxy.delete_profile("__office__").await;
    assert!(result.is_err());

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn profile_create_invalid_toml_returns_error() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let proxy = ProfileProxy::new(&daemon.connection).await.unwrap();

    // Malformed TOML should fail.
    let result = proxy.create_profile("not valid toml {{{").await;
    assert!(result.is_err());

    daemon.stop().await;
}

/// Regression test for fan curve loss on profile switch.
///
/// Repro: create custom profile → edit fan curve → save → activate builtin
/// → re-activate custom → fan curve should retain the edited curve, not default.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn fan_curve_persists_across_profile_switch() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let profile_proxy = ProfileProxy::new(&daemon.connection).await.unwrap();
    let fan_proxy = FanProxy::new(&daemon.connection).await.unwrap();

    // 1. Create a custom profile with a default fan curve.
    let profile_toml = r#"
id = "curve-test-profile"
name = "curve-test"
description = "test fan curve persistence"

[fan]
mode = "CustomCurve"
min_speed_percent = 20

[[fan.curve]]
temp = 30
speed = 20

[[fan.curve]]
temp = 60
speed = 50

[[fan.curve]]
temp = 80
speed = 80

[[fan.curve]]
temp = 95
speed = 100

[cpu]
governor = "powersave"
"#;
    let profile_id = profile_proxy.create_profile(profile_toml).await.unwrap();

    // 2. Activate the custom profile (for AC power state).
    profile_proxy
        .set_active_profile(&profile_id, "ac")
        .await
        .unwrap();

    // 3. Set a custom 3-point fan curve via the Fan D-Bus interface.
    let custom_curve = r#"
mode = "CustomCurve"
min_speed_percent = 30
active_poll_ms = 2000
idle_poll_ms = 10000
hysteresis_degrees = 3

[[curve]]
temp = 40
speed = 25

[[curve]]
temp = 65
speed = 60

[[curve]]
temp = 85
speed = 100
"#;
    fan_proxy.set_fan_curve(custom_curve).await.unwrap();

    // 4. Verify the curve was applied at runtime.
    let active = fan_proxy.get_active_fan_curve().await.unwrap();
    let active_config: FanConfig = toml::from_str(&active).unwrap();
    assert_eq!(active_config.curve.len(), 3);
    assert_eq!(active_config.curve[0].temp, 40);
    assert_eq!(active_config.curve[1].speed, 60);

    // 5. Switch to a builtin profile.
    profile_proxy
        .set_active_profile("__quiet__", "ac")
        .await
        .unwrap();

    // 6. Switch back to the custom profile.
    profile_proxy
        .set_active_profile(&profile_id, "ac")
        .await
        .unwrap();

    // 7. The custom fan curve should be restored from disk, not reset to default.
    let restored = fan_proxy.get_active_fan_curve().await.unwrap();
    let restored_config: FanConfig = toml::from_str(&restored).unwrap();
    assert_eq!(
        restored_config.curve.len(),
        3,
        "curve should have 3 points after profile re-activation"
    );
    assert_eq!(restored_config.curve[0].temp, 40);
    assert_eq!(restored_config.curve[0].speed, 25);
    assert_eq!(restored_config.curve[1].temp, 65);
    assert_eq!(restored_config.curve[1].speed, 60);
    assert_eq!(restored_config.curve[2].temp, 85);
    assert_eq!(restored_config.curve[2].speed, 100);
    assert_eq!(restored_config.min_speed_percent, 30);

    // Clean up.
    profile_proxy.delete_profile(&profile_id).await.unwrap();
    daemon.stop().await;
}

// ── TDP capability contract ───────────────────────────────────────────────────

/// When the daemon is started with a TDP backend, capabilities must report
/// `tdp_control = true` and `GetTdpBounds` must return parseable bounds.
///
/// This test exists to prevent regressions where `tdp_control` is derived from
/// the wrong source of truth (e.g. `descriptor.tdp.is_some()` instead of
/// `tdp_backend.is_some()`), which caused the TUI to hide PL1/PL2 fields even
/// when the daemon had a working RAPL backend.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn capabilities_reflect_tdp_backend() {
    use std::sync::Arc;
    use tux_core::device::TdpBounds;
    use tux_daemon::cpu::tdp::RaplTdp;

    let profile_dir = tempfile::tempdir().unwrap();
    let rapl_dir = tempfile::tempdir().unwrap();

    // Build a minimal RAPL sysfs tree.
    std::fs::write(rapl_dir.path().join("name"), "package-0\n").unwrap();
    std::fs::write(rapl_dir.path().join("constraint_0_name"), "long_term\n").unwrap();
    std::fs::write(
        rapl_dir.path().join("constraint_0_power_limit_uw"),
        "15000000\n",
    )
    .unwrap();
    std::fs::write(
        rapl_dir.path().join("constraint_0_max_power_uw"),
        "45000000\n",
    )
    .unwrap();
    std::fs::write(rapl_dir.path().join("constraint_1_name"), "short_term\n").unwrap();
    std::fs::write(
        rapl_dir.path().join("constraint_1_power_limit_uw"),
        "28000000\n",
    )
    .unwrap();
    std::fs::write(
        rapl_dir.path().join("constraint_1_max_power_uw"),
        "60000000\n",
    )
    .unwrap();

    let rapl = RaplTdp::probe_at(rapl_dir.path()).expect("probe should succeed");
    let tdp: Arc<dyn tux_daemon::cpu::tdp::TdpBackend> = Arc::new(rapl);

    let device = test_device();
    let daemon = common::TestDaemonBuilder::new(&device, profile_dir.path())
        .with_tdp(tdp)
        .build()
        .await;

    // Capabilities must report TDP as available.
    let settings_proxy = SettingsProxy::new(&daemon.connection).await.unwrap();
    let caps_toml = settings_proxy.get_capabilities().await.unwrap();
    let caps: tux_core::dbus_types::CapabilitiesResponse = toml::from_str(&caps_toml).unwrap();
    assert!(
        caps.tdp_control,
        "capabilities must report tdp_control=true when a TDP backend is active"
    );

    // GetTdpBounds must return non-empty, parseable TOML.
    let cpu_proxy = CpuProxy::new(&daemon.connection).await.unwrap();
    let bounds_toml = cpu_proxy.get_tdp_bounds().await.unwrap();
    assert!(
        !bounds_toml.is_empty(),
        "get_tdp_bounds must return non-empty TOML"
    );
    let bounds: TdpBounds = toml::from_str(&bounds_toml).expect("bounds must be valid TOML");
    assert_eq!(bounds.pl1_max, 45, "PL1 max should be 45 W");
    assert_eq!(bounds.pl2_max, 60, "PL2 max should be 60 W");

    daemon.stop().await;
}

// ── GpuInfo D-Bus contract ───────────────────────────────────────────────────

/// Regression: `GetGpuInfo` previously did `toml::to_string(&Vec<GpuInfo>)`,
/// which the `toml` crate rejects with "unsupported rust type" because TOML
/// requires a table at the root. Every call returned an error and the TUI
/// silently dropped it, leaving the Power tab's iGPU/dGPU panels empty even
/// on hardware where GPUs were present.
///
/// The contract is `GpuInfoResponse { gpus: Vec<GpuData> }`. On a CI host
/// the gpus list will typically be empty, but the response must still parse.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn gpu_info_returns_parseable_response() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let proxy = SystemProxy::new(&daemon.connection).await.unwrap();
    let toml_str = proxy
        .get_gpu_info()
        .await
        .expect("GetGpuInfo must not return a D-Bus error");
    let resp: tux_core::dbus_types::GpuInfoResponse =
        toml::from_str(&toml_str).expect("GetGpuInfo must return a parseable GpuInfoResponse");
    for gpu in &resp.gpus {
        assert!(
            gpu.gpu_type == "discrete" || gpu.gpu_type == "integrated",
            "gpu_type must be 'discrete' or 'integrated', got {:?}",
            gpu.gpu_type
        );
    }

    daemon.stop().await;
}

/// When the daemon has no TDP backend, capabilities must report `tdp_control = false`.
/// The Cpu interface is not registered in this case (no governor, no TDP), so we
/// only check the capability flag — not the Cpu interface directly.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn capabilities_no_tdp_when_no_backend() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let settings_proxy = SettingsProxy::new(&daemon.connection).await.unwrap();
    let caps_toml = settings_proxy.get_capabilities().await.unwrap();
    let caps: tux_core::dbus_types::CapabilitiesResponse = toml::from_str(&caps_toml).unwrap();
    assert!(
        !caps.tdp_control,
        "capabilities must report tdp_control=false when no TDP backend is present"
    );

    daemon.stop().await;
}

// ── GPU capability contract ──────────────────────────────────────────────────

/// When the daemon is started with a GPU power backend, capabilities must
/// report `gpu_control = true`.
///
/// Regression for the pre-Stage-2 bug where `gpu_control` was hardcoded
/// `false` in `SettingsInterface::new`, so the TUI had no honest signal to
/// gate the cTGP-offset slider on. Mirrors the `tdp_control` pair above.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn capabilities_reflect_gpu_backend() {
    use std::sync::Arc;

    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let gpu: Arc<dyn tux_daemon::gpu::GpuPowerBackend> =
        Arc::new(common::MockGpuPowerBackend::new(0));
    let daemon = common::TestDaemonBuilder::new(&device, profile_dir.path())
        .with_gpu(gpu)
        .build()
        .await;

    let settings_proxy = SettingsProxy::new(&daemon.connection).await.unwrap();
    let caps_toml = settings_proxy.get_capabilities().await.unwrap();
    let caps: tux_core::dbus_types::CapabilitiesResponse = toml::from_str(&caps_toml).unwrap();
    assert!(
        caps.gpu_control,
        "capabilities must report gpu_control=true when a GPU backend is active"
    );

    daemon.stop().await;
}

/// When the daemon has no GPU backend, capabilities must report
/// `gpu_control = false`.
#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn capabilities_no_gpu_when_no_backend() {
    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let settings_proxy = SettingsProxy::new(&daemon.connection).await.unwrap();
    let caps_toml = settings_proxy.get_capabilities().await.unwrap();
    let caps: tux_core::dbus_types::CapabilitiesResponse = toml::from_str(&caps_toml).unwrap();
    assert!(
        !caps.gpu_control,
        "capabilities must report gpu_control=false when no GPU backend is present"
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn power_mode_state_signal_and_active_profile_name() {
    use futures_util::StreamExt;
    use std::time::Duration;
    use tux_daemon::power_mode::PowerProfileSlot;

    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let profile_proxy = ProfileProxy::new(&daemon.connection).await.unwrap();
    let system_proxy = SystemProxy::new(&daemon.connection).await.unwrap();

    // Initial state on AC defaults to __office__, which maps to the balanced slot.
    let initial_toml = profile_proxy.get_power_mode_state().await.unwrap();
    let initial: tux_core::dbus_types::PowerModeStateResponse =
        toml::from_str(&initial_toml).unwrap();
    assert!(initial.enabled);
    assert_eq!(initial.active_slot, "balanced");
    assert_eq!(initial.effective_profile_id, "__office__");
    assert_eq!(initial.manual_override, None);
    assert!(initial.holds.is_empty());
    assert_eq!(
        system_proxy.get_active_profile_name().await.unwrap(),
        "Office"
    );

    let mut signals = profile_proxy.receive_power_mode_changed().await.unwrap();

    // Manual override to power-saver must emit PowerModeChanged and update System name.
    daemon.power_mode_tx.send_modify(|pm| {
        pm.set_override(PowerProfileSlot::PowerSaver);
    });

    let sig = tokio::time::timeout(Duration::from_secs(2), signals.next())
        .await
        .expect("timed out waiting for PowerModeChanged")
        .expect("signal stream ended");
    let args = sig.args().unwrap();
    assert_eq!(args.active_slot, "power-saver");
    assert_eq!(args.effective_profile_id, "__max_energy_save__");

    let overridden: tux_core::dbus_types::PowerModeStateResponse =
        toml::from_str(&profile_proxy.get_power_mode_state().await.unwrap()).unwrap();
    assert_eq!(overridden.manual_override.as_deref(), Some("power-saver"));
    assert_eq!(
        system_proxy.get_active_profile_name().await.unwrap(),
        "Max Energy Save"
    );

    // Performance hold overrides manual power-saver override (__high_performance__ / "High Performance").
    daemon.power_mode_tx.send_modify(|pm| {
        pm.hold(
            PowerProfileSlot::Performance,
            "benchmark",
            "org.example.Bench",
            ":1.99",
        )
        .unwrap();
    });

    let sig2 = tokio::time::timeout(Duration::from_secs(2), signals.next())
        .await
        .expect("timed out waiting for PowerModeChanged after hold")
        .expect("signal stream ended");
    let args2 = sig2.args().unwrap();
    assert_eq!(args2.active_slot, "performance");
    assert_eq!(args2.effective_profile_id, "__high_performance__");

    let held: tux_core::dbus_types::PowerModeStateResponse =
        toml::from_str(&profile_proxy.get_power_mode_state().await.unwrap()).unwrap();
    assert_eq!(held.holds.len(), 1);
    assert_eq!(held.holds[0].slot, "performance");
    assert_eq!(held.holds[0].application_id, "org.example.Bench");
    assert_eq!(
        system_proxy.get_active_profile_name().await.unwrap(),
        "High Performance"
    );

    // power-saver hold beats performance hold.
    daemon.power_mode_tx.send_modify(|pm| {
        let cookie = pm
            .hold(
                PowerProfileSlot::PowerSaver,
                "low battery",
                "org.gnome.SettingsDaemon.Power",
                ":1.100",
            )
            .unwrap();
        assert!(cookie > 0);
    });
    let sig3 = tokio::time::timeout(Duration::from_secs(2), signals.next())
        .await
        .expect("timed out waiting for PowerModeChanged on power-saver hold")
        .expect("signal stream ended");
    let args3 = sig3.args().unwrap();
    assert_eq!(args3.active_slot, "power-saver");
    assert_eq!(args3.effective_profile_id, "__max_energy_save__");

    // Power transition + clearing manual override + releasing all holds falls back
    // to the battery assignment (__quiet__ -> unmapped -> "custom" slot).
    daemon
        .power_tx
        .send(tux_daemon::power_monitor::PowerState::Battery)
        .unwrap();
    daemon.power_mode_tx.send_modify(|pm| {
        pm.release_all();
        assert!(pm.clear_override_on_power_change());
    });
    let sig4 = tokio::time::timeout(Duration::from_secs(2), signals.next())
        .await
        .expect("timed out waiting for PowerModeChanged after hold release on battery")
        .expect("signal stream ended");
    let args4 = sig4.args().unwrap();
    assert_eq!(args4.active_slot, "custom");
    assert_eq!(args4.effective_profile_id, "__quiet__");
    assert_eq!(
        system_proxy.get_active_profile_name().await.unwrap(),
        "Quiet"
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
#[serial]
async fn set_active_profile_clears_manual_override_on_current_power_state() {
    use futures_util::StreamExt;
    use std::time::Duration;
    use tux_daemon::power_mode::PowerProfileSlot;

    let profile_dir = tempfile::tempdir().unwrap();
    let device = test_device();
    let daemon = common::TestDaemon::start(&device, profile_dir.path()).await;

    let profile_proxy = ProfileProxy::new(&daemon.connection).await.unwrap();
    let system_proxy = SystemProxy::new(&daemon.connection).await.unwrap();

    // Activate manual desktop override on AC.
    daemon.power_mode_tx.send_modify(|pm| {
        pm.set_override(PowerProfileSlot::Performance);
    });
    assert_eq!(
        system_proxy.get_active_profile_name().await.unwrap(),
        "High Performance"
    );

    // Changing the OTHER power state ("battery" while on AC) keeps the override.
    profile_proxy
        .set_active_profile("__quiet__", "battery")
        .await
        .unwrap();
    let after_battery: tux_core::dbus_types::PowerModeStateResponse =
        toml::from_str(&profile_proxy.get_power_mode_state().await.unwrap()).unwrap();
    assert_eq!(
        after_battery.manual_override.as_deref(),
        Some("performance")
    );
    assert_eq!(
        system_proxy.get_active_profile_name().await.unwrap(),
        "High Performance"
    );

    // Changing the CURRENT power state ("ac") clears manual_override and emits PowerModeChanged.
    let mut signals = profile_proxy.receive_power_mode_changed().await.unwrap();
    profile_proxy
        .set_active_profile("__quiet__", "ac")
        .await
        .unwrap();

    let sig = tokio::time::timeout(Duration::from_secs(2), signals.next())
        .await
        .expect("timed out waiting for PowerModeChanged after SetActiveProfile(ac)")
        .expect("signal stream ended");
    let args = sig.args().unwrap();
    assert_eq!(args.active_slot, "custom");
    assert_eq!(args.effective_profile_id, "__quiet__");

    let after_ac: tux_core::dbus_types::PowerModeStateResponse =
        toml::from_str(&profile_proxy.get_power_mode_state().await.unwrap()).unwrap();
    assert_eq!(after_ac.manual_override, None);
    assert_eq!(after_ac.effective_profile_id, "__quiet__");
    assert_eq!(
        system_proxy.get_active_profile_name().await.unwrap(),
        "Quiet"
    );

    daemon.stop().await;
}
