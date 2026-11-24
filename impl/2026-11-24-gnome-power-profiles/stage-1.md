# Stage 1 — Daemon core: slots, override, holds (no D-Bus yet)

No root required. One commit per step. Existing D-Bus interfaces (`SystemInterface::get_active_profile_name`, `FanInterface`, `ProfileInterface`, `TccCompatInterface`) are intentionally untouched in Stage 1 and will be wired to `PowerModeState` alongside the new ppd interface in Stage 2/3.

## 1.1 feat(config): add `[power_profiles]` slot mapping section

Context: `tux-daemon/src/config.rs` — `DaemonConfig` holds `fan`, `daemon`, `profiles`, and `charging`.

Change:
- Add `PowerProfilesConfig` (`enabled: bool`, `power_saver: String`, `balanced: String`, `performance: String`) with `#[serde(default)]` and `Default` (`enabled = true`, `power_saver = "__max_energy_save__"`, `balanced = "__office__"`, `performance = "__high_performance__"`).
- Add `pub power_profiles: PowerProfilesConfig` to `DaemonConfig`.

Tests (`tux-daemon/src/config.rs`):
- `power_profiles_defaults`
- `old_config_without_power_profiles_parses`
- `power_profiles_partial_toml_uses_defaults`
- `power_profiles_toml_roundtrip`
- Extend `toml_roundtrip` to check `power_profiles`.

## 1.2 feat(daemon): add `PowerModeState` for slots, overrides, and holds

Context: New module `tux-daemon/src/power_mode.rs` (exported from `tux-daemon/src/lib.rs`) + `PowerProfilesConfig::slot_for_profile` helper in `tux-daemon/src/config.rs`.

Change:
- `PowerProfileSlot` (`PowerSaver`, `Balanced`, `Performance`) with `ALL`, `as_str`, `parse`, `profile_id`, `Display`, `FromStr`, plus `CUSTOM_SLOT = "custom"`.
- `PowerModeError` (`UnknownSlot(String)`, `BalancedNotHoldable`).
- `ProfileHold` (`cookie`, `slot`, `reason`, `application_id`, `owner`).
- `PowerModeState` (`manual_override`, `holds`, `next_cookie` starting at 1):
  - Precedence in `effective_profile` / `active_slot`: active hold (`power-saver` beats `performance`) > manual override > AC/battery assignment (`custom` when unmapped).
  - `set_override` releases all active holds (ppd semantics) and returns released cookies.
  - `clear_override_on_power_change` clears only `manual_override` (keeps holds).
  - `hold` rejects `Balanced`, allocates unique non-zero `u32` cookie.
  - `release`, `release_all`, `release_for_owner`.

Tests (`tux-daemon/src/power_mode.rs`):
- Table-driven precedence matrix across AC/Battery, override, single holds, and both holds in either insertion order.
- Unmapped assignment → `active_slot == "custom"`.
- Duplicate slot mapping edge case with explicit override.
- Override lifetime across plug/unplug (`clear_override_on_power_change` keeps holds).
- Hold lifecycle (`Balanced` error, fallback on release, unknown cookie, `set_override` releasing holds, `release_all`, `release_for_owner`, `parse`/`FromStr`/`Display`).

## 1.3 feat(daemon): wire `PowerModeState` into `auto_switch_loop` with deduplication

Context: `tux-daemon/src/main.rs` — `auto_switch_loop` and startup/resume profile resolution.

Change:
- Startup validation warns if any configured `[power_profiles]` slot profile ID is missing from `ProfileStore` (when `enabled`).
- Create `(power_mode_tx, power_mode_rx)` `watch::channel(PowerModeState::default())`.
- Update `resolve_profile_id` and `resume_hook` to resolve via `PowerModeState::effective_profile`.
- Group loop inputs in `AutoSwitchDeps` and pass `last_applied: Option<AppliedProfile>` (`profile: TuxProfile`, `power: PowerState`) seeded from initial startup apply.
- On `power_rx` change: clear manual override via `send_if_modified`, call `borrow_and_update()` on `power_mode_rx` to prevent self-wakeup.
- Listen on `power_mode_rx.changed()` alongside `power_rx` and `assignments_rx`.
- Deduplicate applies when `(profile, power)` equals `last_applied` (avoiding redundant EC writes).

Tests (`tux-daemon/src/main.rs`):
- Keep existing `auto_switch_*` tests passing.
- Add deterministic `CountingGpuBackend` tests for override + plug/unplug without double-apply, hold precedence & dedup, hold surviving power transition, skipping apply when effective profile unchanged, and re-applying when active profile contents change.

## Exit criteria

- `just check` green (`fmt`, `clippy -D warnings`, workspace tests).
- `cargo check -p tux-daemon --no-default-features --features tcc-compat` and `cargo clippy -p tux-daemon --no-default-features --features tcc-compat -- -D warnings` green.
- Existing behaviour unchanged when no overrides or holds are set.
