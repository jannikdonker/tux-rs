//! Pure state model for GNOME/ppd power profile slots, manual overrides, and holds.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::config::{PowerProfilesConfig, ProfileAssignments};
use crate::power_monitor::PowerState;

/// Slot value reported when the active tux profile has no mapped slot.
pub const CUSTOM_SLOT: &str = "custom";

/// Standard power-profiles-daemon slot names exposed to desktop environments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PowerProfileSlot {
    PowerSaver,
    Balanced,
    Performance,
}

impl PowerProfileSlot {
    /// All standard slots in display / reverse-lookup order (`power-saver`, `balanced`, `performance`).
    pub const ALL: [Self; 3] = [Self::PowerSaver, Self::Balanced, Self::Performance];

    /// Canonical D-Bus slot string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PowerSaver => "power-saver",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }

    /// Corresponding TOML key name under `[power_profiles]`.
    pub const fn config_key(self) -> &'static str {
        match self {
            Self::PowerSaver => "power_saver",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }

    /// Parse a canonical D-Bus slot string.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "power-saver" => Some(Self::PowerSaver),
            "balanced" => Some(Self::Balanced),
            "performance" => Some(Self::Performance),
            _ => None,
        }
    }

    /// Return the tux profile ID configured for this slot.
    pub fn profile_id(self, slots: &PowerProfilesConfig) -> &str {
        match self {
            Self::PowerSaver => &slots.power_saver,
            Self::Balanced => &slots.balanced,
            Self::Performance => &slots.performance,
        }
    }
}

impl fmt::Display for PowerProfileSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for PowerProfileSlot {
    type Err = PowerModeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| PowerModeError::UnknownSlot(s.to_string()))
    }
}

/// Errors returned by [`PowerModeState`] and slot parsing operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PowerModeError {
    UnknownSlot(String),
    BalancedNotHoldable,
}

impl fmt::Display for PowerModeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownSlot(slot) => write!(f, "unknown power profile slot '{slot}'"),
            Self::BalancedNotHoldable => f.write_str("'balanced' profile cannot be held"),
        }
    }
}

impl std::error::Error for PowerModeError {}

/// An active profile hold registered by a client (e.g. low-battery saver or game launcher).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileHold {
    pub cookie: u32,
    pub slot: PowerProfileSlot,
    pub reason: String,
    pub application_id: String,
    pub owner: String,
}

/// Runtime overlay on top of `[profiles]` AC/battery assignments:
/// `active hold (power-saver beats performance) > manual override > AC/battery assignment`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerModeState {
    manual_override: Option<PowerProfileSlot>,
    holds: Vec<ProfileHold>,
    next_cookie: u32,
}

impl Default for PowerModeState {
    fn default() -> Self {
        Self {
            manual_override: None,
            holds: Vec::new(),
            next_cookie: 1,
        }
    }
}

impl PowerModeState {
    /// Create a fresh state with no manual override and no holds.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the current manual override slot, if any.
    pub fn manual_override(&self) -> Option<PowerProfileSlot> {
        self.manual_override
    }

    /// Return all currently active holds in registration order.
    pub fn holds(&self) -> &[ProfileHold] {
        &self.holds
    }

    /// Return the winning hold slot, if any holds are active.
    ///
    /// Matches power-profiles-daemon precedence: `power-saver` beats `performance`.
    pub fn active_hold_slot(&self) -> Option<PowerProfileSlot> {
        if self
            .holds
            .iter()
            .any(|h| h.slot == PowerProfileSlot::PowerSaver)
        {
            Some(PowerProfileSlot::PowerSaver)
        } else if self
            .holds
            .iter()
            .any(|h| h.slot == PowerProfileSlot::Performance)
        {
            Some(PowerProfileSlot::Performance)
        } else {
            None
        }
    }

    /// Resolve the effective tux profile ID using:
    /// `active hold > manual override > AC/battery assignment`.
    pub fn effective_profile<'a>(
        &self,
        assignments: &'a ProfileAssignments,
        power_state: PowerState,
        slots: &'a PowerProfilesConfig,
    ) -> &'a str {
        if let Some(slot) = self.active_hold_slot().or(self.manual_override) {
            return slot.profile_id(slots);
        }
        Self::assigned_profile(assignments, power_state)
    }

    /// Resolve the effective D-Bus slot string (`power-saver`, `balanced`,
    /// `performance`, or `custom` if the assigned profile is unmapped).
    pub fn active_slot(
        &self,
        assignments: &ProfileAssignments,
        power_state: PowerState,
        slots: &PowerProfilesConfig,
    ) -> &'static str {
        if let Some(slot) = self.active_hold_slot().or(self.manual_override) {
            return slot.as_str();
        }
        let assigned = Self::assigned_profile(assignments, power_state);
        slots
            .slot_for_profile(assigned)
            .map_or(CUSTOM_SLOT, PowerProfileSlot::as_str)
    }

    fn assigned_profile(assignments: &ProfileAssignments, power_state: PowerState) -> &str {
        match power_state {
            PowerState::Ac => &assignments.ac_profile,
            PowerState::Battery => &assignments.battery_profile,
        }
    }

    /// Select a manual override slot.
    ///
    /// Per power-profiles-daemon semantics, an explicit profile switch releases
    /// every active hold and returns their cookies so callers can emit `ProfileReleased`.
    pub fn set_override(&mut self, slot: PowerProfileSlot) -> Vec<u32> {
        let released = self.release_all();
        self.manual_override = Some(slot);
        released
    }

    /// Clear any manual override, returning `true` if one was active.
    ///
    /// Leaves active holds intact.
    pub fn clear_override(&mut self) -> bool {
        self.manual_override.take().is_some()
    }

    /// Clear any manual override when AC/battery power changes.
    ///
    /// Leaves active holds intact. Returns `true` if an override was cleared.
    pub fn clear_override_on_power_change(&mut self) -> bool {
        self.clear_override()
    }

    /// Register a profile hold for `power-saver` or `performance`.
    ///
    /// Returns a unique non-zero cookie, or [`PowerModeError::BalancedNotHoldable`]
    /// if `slot == PowerProfileSlot::Balanced`.
    pub fn hold(
        &mut self,
        slot: PowerProfileSlot,
        reason: impl Into<String>,
        application_id: impl Into<String>,
        owner: impl Into<String>,
    ) -> Result<u32, PowerModeError> {
        if slot == PowerProfileSlot::Balanced {
            return Err(PowerModeError::BalancedNotHoldable);
        }
        let cookie = self.allocate_cookie();
        self.holds.push(ProfileHold {
            cookie,
            slot,
            reason: reason.into(),
            application_id: application_id.into(),
            owner: owner.into(),
        });
        Ok(cookie)
    }

    /// Release the hold identified by `cookie`, returning it if found.
    pub fn release(&mut self, cookie: u32) -> Option<ProfileHold> {
        let pos = self.holds.iter().position(|h| h.cookie == cookie)?;
        Some(self.holds.remove(pos))
    }

    /// Release all active holds, returning their cookies.
    pub fn release_all(&mut self) -> Vec<u32> {
        self.holds.drain(..).map(|h| h.cookie).collect()
    }

    /// Release all holds belonging to D-Bus `owner`, returning their cookies.
    pub fn release_for_owner(&mut self, owner: &str) -> Vec<u32> {
        let mut released = Vec::new();
        self.holds.retain(|h| {
            if h.owner == owner {
                released.push(h.cookie);
                false
            } else {
                true
            }
        });
        released
    }

    fn allocate_cookie(&mut self) -> u32 {
        loop {
            let candidate = self.next_cookie;
            self.next_cookie = self.next_cookie.wrapping_add(1);
            if self.next_cookie == 0 {
                self.next_cookie = 1;
            }
            if candidate != 0 && !self.holds.iter().any(|h| h.cookie == candidate) {
                return candidate;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_slots() -> PowerProfilesConfig {
        PowerProfilesConfig {
            enabled: true,
            power_saver: "saver-prof".to_string(),
            balanced: "balanced-prof".to_string(),
            performance: "perf-prof".to_string(),
        }
    }

    fn test_assignments() -> ProfileAssignments {
        ProfileAssignments {
            ac_profile: "balanced-prof".to_string(),
            battery_profile: "saver-prof".to_string(),
        }
    }

    #[test]
    fn slot_parse_from_str_and_display() {
        for (raw, expected) in [
            ("power-saver", PowerProfileSlot::PowerSaver),
            ("balanced", PowerProfileSlot::Balanced),
            ("performance", PowerProfileSlot::Performance),
        ] {
            assert_eq!(PowerProfileSlot::parse(raw), Some(expected));
            assert_eq!(raw.parse::<PowerProfileSlot>().unwrap(), expected);
            assert_eq!(expected.as_str(), raw);
            assert_eq!(expected.to_string(), raw);
        }

        assert_eq!(PowerProfileSlot::parse("custom"), None);
        assert_eq!(
            "turbo".parse::<PowerProfileSlot>().unwrap_err(),
            PowerModeError::UnknownSlot("turbo".to_string())
        );
    }

    #[test]
    fn precedence_matrix_effective_profile_and_active_slot() {
        #[derive(Clone, Copy)]
        enum HoldSetup {
            None,
            Perf,
            Saver,
            PerfThenSaver,
            SaverThenPerf,
        }

        let cases = [
            // (power, override, holds, expected_profile, expected_slot)
            (
                PowerState::Ac,
                None,
                HoldSetup::None,
                "balanced-prof",
                "balanced",
            ),
            (
                PowerState::Battery,
                None,
                HoldSetup::None,
                "saver-prof",
                "power-saver",
            ),
            (
                PowerState::Ac,
                Some(PowerProfileSlot::PowerSaver),
                HoldSetup::None,
                "saver-prof",
                "power-saver",
            ),
            (
                PowerState::Battery,
                Some(PowerProfileSlot::Performance),
                HoldSetup::None,
                "perf-prof",
                "performance",
            ),
            (
                PowerState::Ac,
                Some(PowerProfileSlot::PowerSaver),
                HoldSetup::Perf,
                "perf-prof",
                "performance",
            ),
            (
                PowerState::Battery,
                Some(PowerProfileSlot::Performance),
                HoldSetup::Saver,
                "saver-prof",
                "power-saver",
            ),
            (
                PowerState::Ac,
                None,
                HoldSetup::PerfThenSaver,
                "saver-prof",
                "power-saver",
            ),
            (
                PowerState::Ac,
                None,
                HoldSetup::SaverThenPerf,
                "saver-prof",
                "power-saver",
            ),
            (
                PowerState::Battery,
                Some(PowerProfileSlot::Balanced),
                HoldSetup::PerfThenSaver,
                "saver-prof",
                "power-saver",
            ),
        ];

        let slots = test_slots();
        let assignments = test_assignments();

        for (idx, (power, manual, hold_setup, expected_profile, expected_slot)) in
            cases.into_iter().enumerate()
        {
            let mut state = PowerModeState::new();
            if let Some(slot) = manual {
                state.set_override(slot);
            }
            match hold_setup {
                HoldSetup::None => {}
                HoldSetup::Perf => {
                    state
                        .hold(PowerProfileSlot::Performance, "game", "app.game", ":1.1")
                        .unwrap();
                }
                HoldSetup::Saver => {
                    state
                        .hold(PowerProfileSlot::PowerSaver, "low bat", "gsd-power", ":1.2")
                        .unwrap();
                }
                HoldSetup::PerfThenSaver => {
                    state
                        .hold(PowerProfileSlot::Performance, "game", "app.game", ":1.1")
                        .unwrap();
                    state
                        .hold(PowerProfileSlot::PowerSaver, "low bat", "gsd-power", ":1.2")
                        .unwrap();
                }
                HoldSetup::SaverThenPerf => {
                    state
                        .hold(PowerProfileSlot::PowerSaver, "low bat", "gsd-power", ":1.2")
                        .unwrap();
                    state
                        .hold(PowerProfileSlot::Performance, "game", "app.game", ":1.1")
                        .unwrap();
                }
            }

            assert_eq!(
                state.effective_profile(&assignments, power, &slots),
                expected_profile,
                "case {idx} effective_profile mismatch"
            );
            assert_eq!(
                state.active_slot(&assignments, power, &slots),
                expected_slot,
                "case {idx} active_slot mismatch"
            );
        }
    }

    #[test]
    fn unmapped_assignment_reports_custom_slot() {
        let slots = test_slots();
        let assignments = ProfileAssignments {
            ac_profile: "my-custom-ac".to_string(),
            battery_profile: "saver-prof".to_string(),
        };
        let state = PowerModeState::new();

        assert_eq!(
            state.effective_profile(&assignments, PowerState::Ac, &slots),
            "my-custom-ac"
        );
        assert_eq!(
            state.active_slot(&assignments, PowerState::Ac, &slots),
            CUSTOM_SLOT
        );
        assert_eq!(
            state.active_slot(&assignments, PowerState::Battery, &slots),
            "power-saver"
        );
    }

    #[test]
    fn duplicate_slot_mapping_respects_explicit_override_slot() {
        let slots = PowerProfilesConfig {
            enabled: true,
            power_saver: "saver-prof".to_string(),
            balanced: "shared-prof".to_string(),
            performance: "shared-prof".to_string(),
        };
        let assignments = ProfileAssignments {
            ac_profile: "shared-prof".to_string(),
            battery_profile: "saver-prof".to_string(),
        };

        let mut state = PowerModeState::new();
        // Without override, reverse lookup picks first matching slot (balanced).
        assert_eq!(
            state.active_slot(&assignments, PowerState::Ac, &slots),
            "balanced"
        );

        // Explicit Performance override reports "performance" directly.
        state.set_override(PowerProfileSlot::Performance);
        assert_eq!(
            state.active_slot(&assignments, PowerState::Ac, &slots),
            "performance"
        );
        assert_eq!(
            state.effective_profile(&assignments, PowerState::Ac, &slots),
            "shared-prof"
        );
    }

    #[test]
    fn override_clears_on_power_change_while_holds_persist() {
        let slots = test_slots();
        let assignments = test_assignments();
        let mut state = PowerModeState::new();

        assert!(!state.clear_override_on_power_change());

        state.set_override(PowerProfileSlot::Performance);
        assert_eq!(state.manual_override(), Some(PowerProfileSlot::Performance));
        assert_eq!(
            state.effective_profile(&assignments, PowerState::Battery, &slots),
            "perf-prof"
        );

        // Power transition clears override and restores assignment.
        assert!(state.clear_override_on_power_change());
        assert_eq!(state.manual_override(), None);
        assert_eq!(
            state.effective_profile(&assignments, PowerState::Battery, &slots),
            "saver-prof"
        );
        assert!(!state.clear_override_on_power_change());

        // Active holds survive power transitions.
        state.set_override(PowerProfileSlot::Balanced);
        let c = state
            .hold(PowerProfileSlot::Performance, "compile", "cargo", ":1.9")
            .unwrap();
        assert!(state.clear_override_on_power_change());
        assert_eq!(state.holds().len(), 1);
        assert_eq!(state.holds()[0].cookie, c);
        assert_eq!(
            state.effective_profile(&assignments, PowerState::Battery, &slots),
            "perf-prof"
        );
    }

    #[test]
    fn hold_lifecycle_and_release_semantics() {
        let slots = test_slots();
        let assignments = test_assignments();
        let mut state = PowerModeState::new();

        // Balanced cannot be held.
        assert_eq!(
            state.hold(PowerProfileSlot::Balanced, "why", "app", ":1.1"),
            Err(PowerModeError::BalancedNotHoldable)
        );
        assert!(state.holds().is_empty());

        state.set_override(PowerProfileSlot::Balanced);
        let perf_cookie = state
            .hold(PowerProfileSlot::Performance, "game", "steam", ":1.10")
            .unwrap();
        let saver_cookie = state
            .hold(
                PowerProfileSlot::PowerSaver,
                "low battery",
                "upower",
                ":1.20",
            )
            .unwrap();
        assert_ne!(perf_cookie, 0);
        assert_ne!(saver_cookie, 0);
        assert_ne!(perf_cookie, saver_cookie);

        // PowerSaver wins while both are held.
        assert_eq!(
            state.active_slot(&assignments, PowerState::Ac, &slots),
            "power-saver"
        );

        // Releasing PowerSaver falls back to remaining Performance hold.
        let removed = state.release(saver_cookie).unwrap();
        assert_eq!(removed.slot, PowerProfileSlot::PowerSaver);
        assert_eq!(
            state.active_slot(&assignments, PowerState::Ac, &slots),
            "performance"
        );

        // Releasing unknown cookie returns None.
        assert_eq!(state.release(9999), None);

        // Releasing last hold restores manual override (Balanced).
        assert!(state.release(perf_cookie).is_some());
        assert_eq!(
            state.active_slot(&assignments, PowerState::Battery, &slots),
            "balanced"
        );

        // set_override releases every active hold and returns their cookies.
        let c1 = state
            .hold(PowerProfileSlot::Performance, "r1", "a1", ":1.1")
            .unwrap();
        let c2 = state
            .hold(PowerProfileSlot::PowerSaver, "r2", "a2", ":1.2")
            .unwrap();
        let released = state.set_override(PowerProfileSlot::PowerSaver);
        assert_eq!(released, vec![c1, c2]);
        assert!(state.holds().is_empty());
        assert_eq!(state.manual_override(), Some(PowerProfileSlot::PowerSaver));

        // release_for_owner removes only matching owner's holds.
        let ca = state
            .hold(PowerProfileSlot::Performance, "r1", "a1", ":1.50")
            .unwrap();
        let cb = state
            .hold(PowerProfileSlot::PowerSaver, "r2", "a2", ":1.60")
            .unwrap();
        let cc = state
            .hold(PowerProfileSlot::Performance, "r3", "a3", ":1.50")
            .unwrap();
        assert_eq!(state.release_for_owner(":1.50"), vec![ca, cc]);
        assert_eq!(state.holds().len(), 1);
        assert_eq!(state.holds()[0].cookie, cb);

        assert_eq!(state.release_all(), vec![cb]);
        assert!(state.holds().is_empty());
    }

    #[test]
    fn cookie_allocation_skips_zero_and_in_use_cookies_on_wraparound() {
        let mut state = PowerModeState::new();
        let c1 = state
            .hold(PowerProfileSlot::Performance, "first", "app1", ":1.1")
            .unwrap();
        assert_eq!(c1, 1);

        state.next_cookie = u32::MAX;
        let c_max = state
            .hold(PowerProfileSlot::PowerSaver, "wrap1", "app2", ":1.2")
            .unwrap();
        assert_eq!(c_max, u32::MAX);

        // Next allocation wraps past 0 and skips in-use cookie 1 -> picks 2.
        let c_after_wrap = state
            .hold(PowerProfileSlot::Performance, "wrap2", "app3", ":1.3")
            .unwrap();
        assert_eq!(c_after_wrap, 2);
    }
}
