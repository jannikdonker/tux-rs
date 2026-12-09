//! TOML configuration for tux-daemon.

use std::path::Path;

use serde::{Deserialize, Serialize};
use tracing::info;

use tux_core::fan_curve::FanConfig;

/// Default config file location.
pub const DEFAULT_CONFIG_PATH: &str = "/etc/tux-daemon/config.toml";

/// Top-level daemon configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonConfig {
    pub fan: FanConfig,
    pub daemon: DaemonSection,
    pub profiles: ProfileAssignments,
    pub power_profiles: PowerProfilesConfig,
    pub charging: Option<tux_core::profile::ChargingSettings>,
}

/// Configuration for the power-profiles-daemon compatible D-Bus interface
/// and slot-to-profile mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PowerProfilesConfig {
    /// Whether tux-daemon exposes `org.freedesktop.UPower.PowerProfiles`
    /// (and legacy `net.hadess.PowerProfiles`).
    pub enabled: bool,
    /// Tux profile ID mapped to the `power-saver` slot.
    pub power_saver: String,
    /// Tux profile ID mapped to the `balanced` slot.
    pub balanced: String,
    /// Tux profile ID mapped to the `performance` slot.
    pub performance: String,
}

impl Default for PowerProfilesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            power_saver: "__max_energy_save__".to_string(),
            balanced: "__office__".to_string(),
            performance: "__high_performance__".to_string(),
        }
    }
}

impl PowerProfilesConfig {
    /// Return the slot mapped to `profile_id`, if any.
    /// Checks `power_saver`, then `balanced`, then `performance`.
    pub fn slot_for_profile(
        &self,
        profile_id: &str,
    ) -> Option<crate::power_mode::PowerProfileSlot> {
        use crate::power_mode::PowerProfileSlot;
        PowerProfileSlot::ALL
            .into_iter()
            .find(|slot| slot.profile_id(self) == profile_id)
    }
}

/// Profile assignment for AC/battery auto-switching.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileAssignments {
    /// Profile ID to apply when on AC power.
    pub ac_profile: String,
    /// Profile ID to apply when on battery.
    pub battery_profile: String,
}

impl Default for ProfileAssignments {
    fn default() -> Self {
        Self {
            ac_profile: "__office__".to_string(),
            battery_profile: "__quiet__".to_string(),
        }
    }
}

/// General daemon settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonSection {
    /// Log level filter (e.g. "info", "debug", "warn").
    pub log_level: String,
    /// Seconds after last D-Bus client disconnects before switching to idle polling.
    pub idle_timeout_s: u64,
    /// Whether applying a profile sets the keyboard backlight brightness.
    /// `false` leaves the keyboard light entirely to the user.
    pub profile_keyboard_control: bool,
}

impl Default for DaemonSection {
    fn default() -> Self {
        Self {
            log_level: "info".to_string(),
            idle_timeout_s: 30,
            profile_keyboard_control: true,
        }
    }
}

impl DaemonConfig {
    /// Load configuration from a TOML file. Falls back to defaults on any error.
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(contents) => match toml::from_str::<DaemonConfig>(&contents) {
                Ok(mut config) => {
                    if let Err(e) = config.fan.validate() {
                        // Only the fan section is bad: keep profiles, power
                        // mode mapping etc. instead of discarding everything.
                        tracing::warn!(
                            "invalid fan config in {}: {e}, using default fan settings",
                            path.display()
                        );
                        config.fan = FanConfig::default();
                    }
                    info!("loaded config from {}", path.display());
                    config
                }
                Err(e) => {
                    tracing::warn!(
                        "failed to parse config {}: {e}, using defaults",
                        path.display()
                    );
                    Self::default()
                }
            },
            Err(_) => {
                info!("no config at {}, using defaults", path.display());
                Self::default()
            }
        }
    }

    /// Parse configuration from a TOML string.
    #[cfg(test)]
    fn from_toml(s: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(s)
    }

    /// Save configuration to the specified path.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let serialized = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, serialized)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tux_core::fan_curve::FanMode;

    #[test]
    fn default_config_is_valid() {
        let config = DaemonConfig::default();
        assert!(config.fan.validate().is_ok());
        assert_eq!(config.daemon.log_level, "info");
    }

    #[test]
    fn parse_full_toml() {
        let toml = r#"
[fan]
mode = "CustomCurve"
min_speed_percent = 30
active_poll_ms = 1500
idle_poll_ms = 8000
hysteresis_degrees = 2

[[fan.curve]]
temp = 35
speed = 0

[[fan.curve]]
temp = 55
speed = 25

[[fan.curve]]
temp = 75
speed = 70

[[fan.curve]]
temp = 95
speed = 100

[daemon]
log_level = "debug"
"#;
        let config = DaemonConfig::from_toml(toml).unwrap();
        assert_eq!(config.fan.mode, FanMode::CustomCurve);
        assert_eq!(config.fan.min_speed_percent, 30);
        assert_eq!(config.fan.curve.len(), 4);
        assert_eq!(config.fan.curve[0].temp, 35);
        assert_eq!(config.fan.active_poll_ms, 1500);
        assert_eq!(config.daemon.log_level, "debug");
    }

    #[test]
    fn parse_partial_toml_uses_defaults() {
        let toml = r#"
[daemon]
log_level = "warn"
"#;
        let config = DaemonConfig::from_toml(toml).unwrap();
        // Fan section should use defaults
        assert_eq!(config.fan.mode, FanMode::CustomCurve);
        assert_eq!(config.fan.min_speed_percent, 25);
        assert!(!config.fan.curve.is_empty());
        assert_eq!(config.daemon.log_level, "warn");
    }

    /// Regression (2026-12-09): a `[fan]` table with only some keys (e.g.
    /// just `[fan.smoothing]`) must not fail to parse and wipe the config.
    #[test]
    fn parse_smoothing_only_fan_section() {
        let toml = r#"
[fan.smoothing]
ramp_down_pct_per_s = 0.5

[profiles]
ac_profile = "balanced"
"#;
        let config = DaemonConfig::from_toml(toml).unwrap();
        assert_eq!(config.fan.smoothing.ramp_down_pct_per_s, 0.5);
        assert_eq!(config.fan.smoothing.spin_down_delay_s, 10.0);
        assert_eq!(config.fan.mode, FanMode::CustomCurve);
        assert!(!config.fan.curve.is_empty());
        assert!(config.fan.validate().is_ok());
    }

    #[test]
    fn invalid_fan_section_keeps_other_sections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
[fan.smoothing]
ramp_up_pct_per_s = 0.0

[daemon]
log_level = "warn"
"#,
        )
        .unwrap();
        let config = DaemonConfig::load(&path);
        assert_eq!(config.fan, FanConfig::default());
        assert_eq!(config.daemon.log_level, "warn");
    }

    #[test]
    fn parse_empty_toml_uses_defaults() {
        let config = DaemonConfig::from_toml("").unwrap();
        assert_eq!(config.fan.mode, FanMode::CustomCurve);
        assert_eq!(config.daemon.log_level, "info");
    }

    #[test]
    fn toml_roundtrip() {
        let original = DaemonConfig::default();
        let serialized = toml::to_string_pretty(&original).unwrap();
        let deserialized = DaemonConfig::from_toml(&serialized).unwrap();
        assert_eq!(original.fan.mode, deserialized.fan.mode);
        assert_eq!(
            original.fan.min_speed_percent,
            deserialized.fan.min_speed_percent
        );
        assert_eq!(original.fan.curve.len(), deserialized.fan.curve.len());
        assert_eq!(original.daemon.log_level, deserialized.daemon.log_level);
        assert_eq!(original.power_profiles, deserialized.power_profiles);
    }

    #[test]
    fn load_missing_file_returns_defaults() {
        let config = DaemonConfig::load(Path::new("/nonexistent/path/config.toml"));
        assert_eq!(config.fan.mode, FanMode::CustomCurve);
    }

    #[test]
    fn profile_assignments_toml_roundtrip() {
        let original = ProfileAssignments {
            ac_profile: "custom_ac".to_string(),
            battery_profile: "custom_battery".to_string(),
        };
        let toml = format!("[profiles]\n{}", toml::to_string(&original).unwrap());
        let config: DaemonConfig = toml::from_str(&toml).unwrap();
        assert_eq!(config.profiles.ac_profile, "custom_ac");
        assert_eq!(config.profiles.battery_profile, "custom_battery");
    }

    #[test]
    fn profile_assignments_defaults() {
        let config = DaemonConfig::default();
        assert_eq!(config.profiles.ac_profile, "__office__");
        assert_eq!(config.profiles.battery_profile, "__quiet__");
    }

    #[test]
    fn power_profiles_defaults() {
        let config = DaemonConfig::default();
        assert!(config.power_profiles.enabled);
        assert_eq!(config.power_profiles.power_saver, "__max_energy_save__");
        assert_eq!(config.power_profiles.balanced, "__office__");
        assert_eq!(config.power_profiles.performance, "__high_performance__");
    }

    #[test]
    fn old_config_without_power_profiles_parses() {
        let toml = r#"
[fan]
mode = "CustomCurve"
min_speed_percent = 25
active_poll_ms = 2000
idle_poll_ms = 10000
hysteresis_degrees = 3

[[fan.curve]]
temp = 50
speed = 30

[daemon]
log_level = "info"
idle_timeout_s = 30
profile_keyboard_control = true

[profiles]
ac_profile = "office-copy"
battery_profile = "max-energy-save-copy"
"#;
        let config = DaemonConfig::from_toml(toml).unwrap();
        assert_eq!(config.profiles.ac_profile, "office-copy");
        assert_eq!(config.profiles.battery_profile, "max-energy-save-copy");
        assert_eq!(config.power_profiles, PowerProfilesConfig::default());
    }

    #[test]
    fn power_profiles_partial_toml_uses_defaults() {
        let toml = r#"
[power_profiles]
enabled = false
balanced = "my-balanced"
"#;
        let config = DaemonConfig::from_toml(toml).unwrap();
        assert!(!config.power_profiles.enabled);
        assert_eq!(config.power_profiles.power_saver, "__max_energy_save__");
        assert_eq!(config.power_profiles.balanced, "my-balanced");
        assert_eq!(config.power_profiles.performance, "__high_performance__");
    }

    #[test]
    fn power_profiles_toml_roundtrip() {
        let original = DaemonConfig {
            power_profiles: PowerProfilesConfig {
                enabled: false,
                power_saver: "max-energy-save-copy".to_string(),
                balanced: "balanced-copy".to_string(),
                performance: "office-copy".to_string(),
            },
            ..DaemonConfig::default()
        };
        let serialized = toml::to_string_pretty(&original).unwrap();
        let deserialized = DaemonConfig::from_toml(&serialized).unwrap();
        assert_eq!(original.power_profiles, deserialized.power_profiles);
    }

    #[test]
    fn slot_for_profile_matches_configured_slots() {
        use crate::power_mode::PowerProfileSlot;

        let cfg = PowerProfilesConfig {
            enabled: true,
            power_saver: "saver".to_string(),
            balanced: "balanced".to_string(),
            performance: "perf".to_string(),
        };
        assert_eq!(
            cfg.slot_for_profile("saver"),
            Some(PowerProfileSlot::PowerSaver)
        );
        assert_eq!(
            cfg.slot_for_profile("balanced"),
            Some(PowerProfileSlot::Balanced)
        );
        assert_eq!(
            cfg.slot_for_profile("perf"),
            Some(PowerProfileSlot::Performance)
        );
        assert_eq!(cfg.slot_for_profile("other"), None);
    }
}
