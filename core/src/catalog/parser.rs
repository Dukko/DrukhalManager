//! Lightweight Clausewitz object summary extraction for the Encyclopedia
//! Entity Inspector.
//!
//! Adapted from Codex: Stellaris `catalog/parser.py`
//! (MIT, © 2026 Stellaris Codex Contributors / ozzifan,
//! https://github.com/ozzifan/codex-stellaris).

use std::collections::HashMap;

use crate::paradox::script::{self, Entry, Value};

const SUMMARY_SCALAR_KEYS: &[&str] = &[
    "area",
    "tier",
    "cost",
    "category",
    "icon",
    "is_rare",
    "is_dangerous",
    "levels",
    "base_buildtime",
    "base_cap_amount",
    "potential",
    "id",
    "title",
];

const MODIFIER_BLOCKS: &[&str] = &[
    "modifier",
    "ship_modifier",
    "planet_modifier",
    "country_modifier",
    "pop_modifier",
    "army_modifier",
    "leader_modifier",
    "station_modifier",
    "system_modifier",
];

/// Extracts compact `(field, value)` attributes from one Clausewitz object's
/// raw script for display in the Entity Inspector.
pub fn extract_summary_fields(raw_script: &str, vars: &HashMap<String, String>) -> Vec<(String, String)> {
    let Ok(entries) = script::parse(raw_script) else {
        return Vec::new();
    };
    let body = entries
        .iter()
        .find_map(|e| match e {
            Entry::Assign {
                key, value: Value::Block(b), ..
            } if !key.starts_with('@') => Some(b.as_slice()),
            _ => None,
        })
        .unwrap_or(entries.as_slice());

    let resolve_val = |v: &str| -> String {
        if v.starts_with('@')
            && let Some(resolved) = vars.get(v)
        {
            return format!("{resolved} ({v})");
        }
        v.to_owned()
    };

    let mut fields = Vec::new();
    for entry in body {
        let Entry::Assign { key, value, .. } = entry else { continue };
        let key_lc = key.to_ascii_lowercase();
        match value {
            Value::Scalar(s) if SUMMARY_SCALAR_KEYS.contains(&key_lc.as_str()) => {
                fields.push((key.clone(), resolve_val(s)));
            }
            Value::Block(items) if key_lc == "prerequisites" || key_lc == "category" => {
                let vals: Vec<String> = items
                    .iter()
                    .filter_map(|it| match it {
                        Entry::Item(Value::Scalar(s)) => Some(s.clone()),
                        _ => None,
                    })
                    .collect();
                if !vals.is_empty() {
                    fields.push((key.clone(), vals.join(", ")));
                }
            }
            Value::Block(mods) if MODIFIER_BLOCKS.contains(&key_lc.as_str()) => {
                for m in mods {
                    if let Entry::Assign {
                        key: mk,
                        value: Value::Scalar(mv),
                        ..
                    } = m
                    {
                        fields.push((mk.clone(), resolve_val(mv)));
                    }
                }
            }
            _ => {}
        }
        if fields.len() >= 24 {
            break;
        }
    }
    fields
}
