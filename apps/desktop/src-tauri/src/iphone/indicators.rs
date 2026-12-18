// SPDX-License-Identifier: GPL-3.0-only
//! Clean-room GPL-3.0-only configuration profile audit & STIX2 public indicator matcher.
//! Deliberately does NOT bundle or derive from Amnesty MVT code (incompatible license).
//! Always reports unmatched results neutrally: no match does NOT prove a device is clean.

use crate::iphone::types::*;
use std::collections::HashSet;

/// Parse a STIX2 JSON bundle (`objects[].pattern`) into lowercase domain / process indicator strings.
pub fn parse_stix2_indicators(json_text: &str) -> HashSet<String> {
    let mut out = HashSet::new();
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_text) else {
        return out;
    };
    let Some(objects) = val.get("objects").and_then(|v| v.as_array()) else {
        return out;
    };
    for obj in objects {
        if obj.get("type").and_then(|v| v.as_str()) != Some("indicator") {
            continue;
        }
        let Some(pattern) = obj.get("pattern").and_then(|v| v.as_str()) else {
            continue;
        };
        // Match standard STIX2 single-quoted literal values like `[domain-name:value = 'bad.example']`.
        for segment in pattern.split('\'').skip(1).step_by(2) {
            let trimmed = segment.trim().to_ascii_lowercase();
            if !trimmed.is_empty() && trimmed.len() <= 253 {
                out.insert(trimmed);
            }
        }
    }
    out
}

/// Match a set of observed hostnames / process names from an encrypted backup against STIX2 indicators.
/// When nothing was actually observed or no indicator set was loaded, returns `Unknown` (never pretends checked).
pub fn match_indicators(
    observed: &[String],
    indicators: &HashSet<String>,
    backup_at: Option<i64>,
) -> IphonePostureItem {
    if observed.is_empty() || indicators.is_empty() {
        return IphonePostureItem {
            id: "stix2_indicators".into(),
            state: IphonePostureState::Unknown,
            count: 0,
            backup_at,
            detail: None,
        };
    }
    let mut hits = Vec::new();
    for item in observed {
        let lower = item.trim().to_ascii_lowercase();
        if indicators.contains(&lower) {
            hits.push(lower);
        }
    }
    hits.sort();
    hits.dedup();

    if hits.is_empty() {
        IphonePostureItem {
            id: "stix2_indicators".into(),
            // Neutral `Info` tone — never `Ok` green — because absence of matches never proves clean.
            state: IphonePostureState::Info,
            count: 0,
            backup_at,
            detail: None,
        }
    } else {
        IphonePostureItem {
            id: "stix2_indicators".into(),
            state: IphonePostureState::Warn,
            count: hits.len() as u32,
            backup_at,
            detail: Some(hits.join(", ")),
        }
    }
}

/// Build the 4 read-only posture items for the Overview tab.
/// Unprobed items (`None`) MUST report `Unknown`, never green `Ok`.
pub fn build_posture(
    profile_count: Option<u32>,
    custom_cert_count: Option<u32>,
    developer_mode: Option<bool>,
    indicator_item: IphonePostureItem,
) -> Vec<IphonePostureItem> {
    build_posture_with_details(
        profile_count,
        None,
        custom_cert_count,
        None,
        developer_mode,
        indicator_item,
    )
}

/// Build the 4 read-only posture items with optional detail summaries (e.g., discovered profile/CA names).
pub fn build_posture_with_details(
    profile_count: Option<u32>,
    profile_detail: Option<String>,
    custom_cert_count: Option<u32>,
    cert_detail: Option<String>,
    developer_mode: Option<bool>,
    indicator_item: IphonePostureItem,
) -> Vec<IphonePostureItem> {
    vec![
        IphonePostureItem {
            id: "mdm_profiles".into(),
            state: match profile_count {
                None => IphonePostureState::Unknown,
                Some(0) => IphonePostureState::Ok,
                Some(_) => IphonePostureState::Warn,
            },
            count: profile_count.unwrap_or(0),
            backup_at: None,
            detail: profile_detail,
        },
        IphonePostureItem {
            id: "root_certs".into(),
            state: match custom_cert_count {
                None => IphonePostureState::Unknown,
                Some(0) => IphonePostureState::Ok,
                Some(_) => IphonePostureState::Warn,
            },
            count: custom_cert_count.unwrap_or(0),
            backup_at: None,
            detail: cert_detail,
        },
        IphonePostureItem {
            id: "developer_mode".into(),
            state: match developer_mode {
                None => IphonePostureState::Unknown,
                Some(_) => IphonePostureState::Info,
            },
            count: developer_mode.map(u32::from).unwrap_or(0),
            backup_at: None,
            detail: None,
        },
        indicator_item,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stix2_matcher_is_neutral_when_empty_and_warns_on_hit() {
        let bundle = r#"{
            "type": "bundle",
            "objects": [
                {"type": "indicator", "pattern": "[domain-name:value = 'evil.example.invalid']"},
                {"type": "indicator", "pattern": "[process:name = 'badproc']"}
            ]
        }"#;
        let iocs = parse_stix2_indicators(bundle);
        assert!(iocs.contains("evil.example.invalid"));
        assert!(iocs.contains("badproc"));

        let clean = match_indicators(&["apple.com".into()], &iocs, Some(1_700_000_000));
        assert_eq!(clean.state, IphonePostureState::Info);
        assert_eq!(clean.count, 0);

        let hit = match_indicators(&["evil.example.invalid".into()], &iocs, Some(1_700_000_000));
        assert_eq!(hit.state, IphonePostureState::Warn);
        assert_eq!(hit.count, 1);

        let unprobed = match_indicators(&[], &HashSet::new(), None);
        assert_eq!(unprobed.state, IphonePostureState::Unknown);
        let posture = build_posture(None, None, None, unprobed);
        assert!(
            posture
                .iter()
                .all(|p| p.state == IphonePostureState::Unknown)
        );
    }
}
