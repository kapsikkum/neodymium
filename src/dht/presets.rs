use serde::Serialize;

use crate::db::DhtSettingsRecord;

/// Minimum allowed custom UDP packet rate.
pub const CUSTOM_MIN_PPS: u32 = 1;
/// Maximum allowed custom UDP packet rate.
pub const CUSTOM_MAX_PPS: u32 = 500;
/// Minimum allowed custom concurrent TCP metadata fetches.
pub const CUSTOM_MIN_FETCHES: u32 = 1;
/// Maximum allowed custom concurrent TCP metadata fetches.
pub const CUSTOM_MAX_FETCHES: u32 = 128;

/// Static preset descriptor matching measured conntrack budgets.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct DhtPresetInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub max_pps: u32,
    pub max_fetches: u32,
    pub conntrack_steady: u32,
    pub conntrack_peak: u32,
    pub note: &'static str,
}

/// Built-in DHT crawler presets ordered from safest to highest throughput.
pub const PRESETS: &[DhtPresetInfo] = &[
    DhtPresetInfo {
        id: "off",
        label: "Off",
        max_pps: 0,
        max_fetches: 0,
        conntrack_steady: 0,
        conntrack_peak: 0,
        note: "Background DHT crawler disabled.",
    },
    DhtPresetInfo {
        id: "gentle",
        label: "Gentle",
        max_pps: 20,
        max_fetches: 8,
        conntrack_steady: 600,
        conntrack_peak: 900,
        note: "Default when enabled; safe for consumer routers.",
    },
    DhtPresetInfo {
        id: "normal",
        label: "Normal",
        max_pps: 75,
        max_fetches: 24,
        conntrack_steady: 2_000,
        conntrack_peak: 2_900,
        note: "Balanced throughput for capable home routers.",
    },
    DhtPresetInfo {
        id: "max",
        label: "Max",
        max_pps: 250,
        max_fetches: 64,
        conntrack_steady: 6_500,
        conntrack_peak: 8_950,
        note: "High throughput; VPS or VPN recommended.",
    },
];

/// Validated, clamped runtime DHT configuration derived from `DhtSettingsRecord`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveDhtConfig {
    pub enabled: bool,
    pub preset: String,
    pub max_pps: u32,
    pub max_fetches: u32,
}

impl Default for EffectiveDhtConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: "off".to_string(),
            max_pps: 0,
            max_fetches: 0,
        }
    }
}

/// Parse an active preset and its safe runtime limits. `off` and unknown names return `None`.
fn active_preset_config(
    raw_preset: &str,
    max_pps: u32,
    max_fetches: u32,
) -> Option<(String, u32, u32)> {
    match raw_preset.trim().to_ascii_lowercase().as_str() {
        "gentle" => Some(("gentle".to_string(), 20, 8)),
        "normal" => Some(("normal".to_string(), 75, 24)),
        "max" => Some(("max".to_string(), 250, 64)),
        "custom" => Some((
            "custom".to_string(),
            max_pps.clamp(CUSTOM_MIN_PPS, CUSTOM_MAX_PPS),
            max_fetches.clamp(CUSTOM_MIN_FETCHES, CUSTOM_MAX_FETCHES),
        )),
        _ => None,
    }
}

/// Resolve persisted settings into a safe, clamped runtime configuration.
pub fn resolve_settings(settings: &DhtSettingsRecord) -> EffectiveDhtConfig {
    let raw_preset = settings.preset.trim().to_ascii_lowercase();
    if !settings.enabled || raw_preset == "off" {
        return EffectiveDhtConfig::default();
    }

    let (preset, max_pps, max_fetches) =
        active_preset_config(&raw_preset, settings.max_pps, settings.max_fetches)
            .unwrap_or_else(|| ("gentle".to_string(), 20, 8));
    EffectiveDhtConfig {
        enabled: true,
        preset,
        max_pps,
        max_fetches,
    }
}

/// Normalize a `DhtSettingsRecord` before persisting it to `fjall`.
///
/// Disabling keeps the last selected active preset and custom limits so enabling can restore
/// them. Runtime resolution still reports `off` while disabled.
pub fn normalize_settings(input: &DhtSettingsRecord, updated_at: i64) -> DhtSettingsRecord {
    if !input.enabled {
        if let Some((preset, max_pps, max_fetches)) =
            active_preset_config(&input.preset, input.max_pps, input.max_fetches)
        {
            return DhtSettingsRecord {
                enabled: false,
                preset,
                max_pps,
                max_fetches,
                updated_at,
            };
        }
    }

    let effective = resolve_settings(input);
    DhtSettingsRecord {
        enabled: effective.enabled,
        preset: effective.preset,
        max_pps: if effective.enabled {
            effective.max_pps
        } else {
            20
        },
        max_fetches: if effective.enabled {
            effective.max_fetches
        } else {
            8
        },
        updated_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_presets_and_clamps_custom_values() {
        let off = DhtSettingsRecord {
            enabled: false,
            preset: "normal".to_string(),
            max_pps: 75,
            max_fetches: 24,
            updated_at: 0,
        };
        assert!(!resolve_settings(&off).enabled);
        assert_eq!(resolve_settings(&off).preset, "off");

        let gentle = DhtSettingsRecord {
            enabled: true,
            preset: "gentle".to_string(),
            max_pps: 999,
            max_fetches: 999,
            updated_at: 0,
        };
        let eff = resolve_settings(&gentle);
        assert_eq!((eff.max_pps, eff.max_fetches), (20, 8));

        let normal = DhtSettingsRecord {
            enabled: true,
            preset: "normal".to_string(),
            max_pps: 0,
            max_fetches: 0,
            updated_at: 0,
        };
        let eff_n = resolve_settings(&normal);
        assert_eq!((eff_n.max_pps, eff_n.max_fetches), (75, 24));

        let max = DhtSettingsRecord {
            enabled: true,
            preset: "max".to_string(),
            max_pps: 0,
            max_fetches: 0,
            updated_at: 0,
        };
        let eff_m = resolve_settings(&max);
        assert_eq!((eff_m.max_pps, eff_m.max_fetches), (250, 64));

        let custom_high = DhtSettingsRecord {
            enabled: true,
            preset: "custom".to_string(),
            max_pps: 5000,
            max_fetches: 900,
            updated_at: 0,
        };
        let eff_ch = resolve_settings(&custom_high);
        assert_eq!((eff_ch.max_pps, eff_ch.max_fetches), (500, 128));

        let custom_low = DhtSettingsRecord {
            enabled: true,
            preset: "custom".to_string(),
            max_pps: 0,
            max_fetches: 0,
            updated_at: 0,
        };
        let eff_cl = resolve_settings(&custom_low);
        assert_eq!((eff_cl.max_pps, eff_cl.max_fetches), (1, 1));
    }

    #[test]
    fn disabled_settings_keep_last_preset_and_custom_limits() {
        let normal_off = DhtSettingsRecord {
            enabled: false,
            preset: "normal".to_string(),
            max_pps: 999,
            max_fetches: 999,
            updated_at: 0,
        };
        let stored = normalize_settings(&normal_off, 42);
        assert!(!stored.enabled);
        assert_eq!(stored.preset, "normal");
        assert_eq!((stored.max_pps, stored.max_fetches), (75, 24));
        assert_eq!(stored.updated_at, 42);
        let eff = resolve_settings(&stored);
        assert!(!eff.enabled);
        assert_eq!(eff.preset, "off");

        let custom_off = DhtSettingsRecord {
            enabled: false,
            preset: "custom".to_string(),
            max_pps: 5000,
            max_fetches: 900,
            updated_at: 0,
        };
        let stored = normalize_settings(&custom_off, 43);
        assert!(!stored.enabled);
        assert_eq!(stored.preset, "custom");
        assert_eq!((stored.max_pps, stored.max_fetches), (500, 128));
        assert_eq!(resolve_settings(&stored).preset, "off");

        let off = DhtSettingsRecord {
            enabled: false,
            preset: "off".to_string(),
            max_pps: 99,
            max_fetches: 99,
            updated_at: 0,
        };
        let stored = normalize_settings(&off, 44);
        assert!(!stored.enabled);
        assert_eq!(stored.preset, "off");
        assert_eq!((stored.max_pps, stored.max_fetches), (20, 8));

        let enabled = DhtSettingsRecord {
            enabled: true,
            preset: "normal".to_string(),
            max_pps: 0,
            max_fetches: 0,
            updated_at: 0,
        };
        let stored = normalize_settings(&enabled, 45);
        assert!(stored.enabled);
        assert_eq!(stored.preset, "normal");
        assert_eq!((stored.max_pps, stored.max_fetches), (75, 24));
    }
}
