//! Per-table options for Format 2 `sift_table` (`src/table/f2/options.c`).
//!
//! Covers all 13 documented Format 2 options and all 13 Format 1 compatibility
//! options accepted with a migration notice so upgraded 5.1 scripts keep running.

use sift_codec::validate_policy_list;
use sift_host::SiftError;

/// Number of documented Format 2 `sift_table` options (`SIFT_TBL_F2_OPTIONS`).
pub const SIFT_TBL_F2_OPTIONS: usize = 13;
/// Number of hidden Format 1 compatibility options (`SIFT_TBL_F2_HIDDEN_OPTIONS`).
pub const SIFT_TBL_F2_HIDDEN_OPTIONS: usize = 13;

/// Documented Format 2 `sift_table` option names.
pub const F2_OPTION_NAMES: [&str; SIFT_TBL_F2_OPTIONS] = [
    "compression",
    "key_order",
    "paths",
    "dead_rewrite_pct",
    "auto_defrag",
    "scope",
    "connect",
    "preagg",
    "sketches",
    "time_slice",
    "skip_index",
    "compact_l0_threshold",
    "dead_scale_factor",
];

/// Format 1 compatibility option names accepted and ignored by Format 2.
pub const F2_HIDDEN_OPTION_NAMES: [&str; SIFT_TBL_F2_HIDDEN_OPTIONS] = [
    "write_buffer_limit",
    "wide_rows",
    "inline_promote",
    "async_promote",
    "backpressure",
    "hot_update",
    "bulk_groups",
    "dict_lookup",
    "key_table",
    "auto_defrag_free_pct",
    "auto_defrag_budget",
    "auto_defrag_coalesce",
    "auto_defrag_indexes",
];

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum OptKind {
    Text,
    Bool,
    Pct,
    Kb,
    Mb,
    L0,
    Scale,
}

const DOCUMENTED_KINDS: [OptKind; SIFT_TBL_F2_OPTIONS] = [
    OptKind::Text,
    OptKind::Text,
    OptKind::Text,
    OptKind::Pct,
    OptKind::Bool,
    OptKind::Text,
    OptKind::Text,
    OptKind::Text,
    OptKind::Text,
    OptKind::Text,
    OptKind::Text,
    OptKind::L0,
    OptKind::Scale,
];

const HIDDEN_KINDS: [OptKind; SIFT_TBL_F2_HIDDEN_OPTIONS] = [
    OptKind::Kb,
    OptKind::Bool,
    OptKind::Bool,
    OptKind::Bool,
    OptKind::Bool,
    OptKind::Bool,
    OptKind::Bool,
    OptKind::Bool,
    OptKind::Bool,
    OptKind::Pct,
    OptKind::Mb,
    OptKind::Bool,
    OptKind::Bool,
];

/// Result of checking a `sift.table_set_option` call on a Format 2 table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OptionCheckOutcome {
    pub is_f1_compat: bool,
    pub notice: Option<String>,
}

/// Default setting metadata returned by [`option_default`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OptionDefault {
    pub value: String,
    pub cluster_setting: Option<&'static str>,
}

/// Parsed per-table Format 2 options stored on [`crate::am::F2TableRel`].
#[derive(Clone, Debug, PartialEq)]
pub struct F2TableOptions {
    pub compression: Option<String>,
    pub key_order: Option<String>,
    pub paths: Option<String>,
    pub dead_rewrite_pct: i32,
    pub auto_defrag: bool,
    pub scope: Option<String>,
    pub connect: Option<String>,
    pub preagg: Option<String>,
    pub sketches: Option<String>,
    pub time_slice: Option<String>,
    pub skip_index: Option<String>,
    pub compact_l0_threshold: i32,
    pub dead_scale_factor: f64,
}

impl Default for F2TableOptions {
    fn default() -> Self {
        Self {
            compression: None,
            key_order: None,
            paths: None,
            dead_rewrite_pct: 20,
            auto_defrag: true,
            scope: None,
            connect: None,
            preagg: None,
            sketches: None,
            time_slice: None,
            skip_index: None,
            compact_l0_threshold: -1,
            dead_scale_factor: -1.0,
        }
    }
}

impl F2TableOptions {
    /// Applies a validated `(name, value)` pair to this options struct.
    pub fn set_option(
        &mut self,
        rel_name: &str,
        name: &str,
        value: &str,
        is_binary_upgrade: bool,
    ) -> Result<OptionCheckOutcome, SiftError> {
        let outcome = check_set_option(rel_name, name, value, is_binary_upgrade)?;
        if outcome.is_f1_compat {
            return Ok(outcome);
        }
        match name {
            "compression" => self.compression = Some(value.to_owned()),
            "key_order" => self.key_order = Some(value.to_owned()),
            "paths" => self.paths = Some(value.to_owned()),
            "dead_rewrite_pct" => {
                if let Some(v) = parse_int_in(value, 1, 100) {
                    self.dead_rewrite_pct = v;
                }
            }
            "auto_defrag" => {
                if let Some(b) = parse_pg_bool(value) {
                    self.auto_defrag = b;
                }
            }
            "scope" => self.scope = Some(value.to_owned()),
            "connect" => self.connect = Some(value.to_owned()),
            "preagg" => self.preagg = Some(value.to_owned()),
            "sketches" => self.sketches = Some(value.to_owned()),
            "time_slice" => self.time_slice = Some(value.to_owned()),
            "skip_index" => self.skip_index = Some(value.to_owned()),
            "compact_l0_threshold" => {
                if let Some(v) = parse_l0_threshold(value) {
                    self.compact_l0_threshold = v;
                }
            }
            "dead_scale_factor" => {
                if let Some(s) = parse_dead_scale(value) {
                    self.dead_scale_factor = s;
                }
            }
            _ => {}
        }
        Ok(outcome)
    }

    /// Resets a known option back to its default value.
    pub fn reset_option(&mut self, name: &str) -> Result<(), SiftError> {
        if !option_known(name) {
            return Err(SiftError::InvalidParam {
                msg: format!("unknown sift_table option \"{name}\""),
            });
        }
        let def = Self::default();
        match name {
            "compression" => self.compression = def.compression,
            "key_order" => self.key_order = def.key_order,
            "paths" => self.paths = def.paths,
            "dead_rewrite_pct" => self.dead_rewrite_pct = def.dead_rewrite_pct,
            "auto_defrag" => self.auto_defrag = def.auto_defrag,
            "scope" => self.scope = def.scope,
            "connect" => self.connect = def.connect,
            "preagg" => self.preagg = def.preagg,
            "sketches" => self.sketches = def.sketches,
            "time_slice" => self.time_slice = def.time_slice,
            "skip_index" => self.skip_index = def.skip_index,
            "compact_l0_threshold" => self.compact_l0_threshold = def.compact_l0_threshold,
            "dead_scale_factor" => self.dead_scale_factor = def.dead_scale_factor,
            _ => {}
        }
        Ok(())
    }
}

/// Returns true if `name` is one of the 13 documented F2 or 13 hidden F1 options.
pub fn option_known(name: &str) -> bool {
    F2_OPTION_NAMES.contains(&name) || F2_HIDDEN_OPTION_NAMES.contains(&name)
}

/// Returns the default value and optional backing cluster GUC name for `name`.
pub fn option_default(
    name: &str,
    cluster_dead_rewrite_pct: i32,
    cluster_async_maintenance: bool,
) -> OptionDefault {
    match name {
        "compact_l0_threshold" | "dead_scale_factor" => OptionDefault {
            value: "-1".to_owned(),
            cluster_setting: None,
        },
        "dead_rewrite_pct" => OptionDefault {
            value: cluster_dead_rewrite_pct.to_string(),
            cluster_setting: Some("sift.dead_rewrite_pct"),
        },
        "auto_defrag" => OptionDefault {
            value: if cluster_async_maintenance {
                "on".to_owned()
            } else {
                "off".to_owned()
            },
            cluster_setting: Some("sift.async_maintenance"),
        },
        _ => OptionDefault {
            value: String::new(),
            cluster_setting: None,
        },
    }
}

/// Validates a `(name, value)` option assignment, matching `sift_tbl_f2_option_check_set`.
pub fn check_set_option(
    rel_name: &str,
    name: &str,
    value: &str,
    is_binary_upgrade: bool,
) -> Result<OptionCheckOutcome, SiftError> {
    let doc_idx = F2_OPTION_NAMES.iter().position(|&n| n == name);
    let hid_idx = F2_HIDDEN_OPTION_NAMES.iter().position(|&n| n == name);

    let kind = match (doc_idx, hid_idx) {
        (Some(i), _) => DOCUMENTED_KINDS[i],
        (None, Some(h)) => HIDDEN_KINDS[h],
        (None, None) => {
            return Err(SiftError::InvalidParam {
                msg: format!("no such option \"{name}\""),
            });
        }
    };

    if !value_ok(kind, value) {
        return Err(SiftError::InvalidParam {
            msg: format!("value \"{value}\" does not fit the type of option \"{name}\""),
        });
    }

    if doc_idx == Some(0) && validate_policy_list(value).is_err() {
        return Err(SiftError::InvalidParam {
            msg: "compression is a policy (auto, none, lz4[:level], zstd[:level]) or a list \"policy; column=policy; ...\"".to_owned(),
        });
    }

    if hid_idx.is_some() {
        let notice = if is_binary_upgrade {
            None
        } else {
            Some(format!(
                "option \"{name}\" of sift_table \"{rel_name}\" is an option of Format 1 that Format 2.0 ignores"
            ))
        };
        return Ok(OptionCheckOutcome {
            is_f1_compat: true,
            notice,
        });
    }

    Ok(OptionCheckOutcome {
        is_f1_compat: false,
        notice: None,
    })
}

fn value_ok(kind: OptKind, value: &str) -> bool {
    match kind {
        OptKind::Text => !value.is_empty(),
        OptKind::Bool => parse_pg_bool(value).is_some(),
        OptKind::Pct => parse_int_in(value, 1, 100).is_some(),
        OptKind::Kb => parse_mem_unit(value, "kb").is_some(),
        OptKind::Mb => parse_mem_unit(value, "mb").is_some(),
        OptKind::L0 => parse_l0_threshold(value).is_some(),
        OptKind::Scale => parse_dead_scale(value).is_some(),
    }
}

fn parse_pg_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "t" | "yes" | "y" | "1" => Some(true),
        "off" | "false" | "f" | "no" | "n" | "0" => Some(false),
        _ => None,
    }
}

fn parse_int_in(s: &str, lo: i32, hi: i32) -> Option<i32> {
    let v = s.trim().parse::<i32>().ok()?;
    (lo..=hi).contains(&v).then_some(v)
}

fn parse_l0_threshold(s: &str) -> Option<i32> {
    let v = s.trim().parse::<i32>().ok()?;
    (v == -1 || v >= 2).then_some(v)
}

fn parse_dead_scale(s: &str) -> Option<f64> {
    let v = s.trim().parse::<f64>().ok()?;
    if !v.is_finite() {
        return None;
    }
    (v == -1.0 || (0.0..=1.0).contains(&v)).then_some(v)
}

fn parse_mem_unit(s: &str, default_unit: &str) -> Option<i64> {
    let t = s.trim();
    let split_at = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
    let num = t[..split_at].parse::<i64>().ok()?;
    if num < 0 {
        return None;
    }
    let unit = t[split_at..].trim().to_ascii_lowercase();
    let u = if unit.is_empty() {
        default_unit
    } else {
        unit.as_str()
    };
    let mult = match u {
        "kb" => 1_i64,
        "mb" => 1024_i64,
        "gb" => 1024_i64 * 1024_i64,
        _ => return None,
    };
    num.checked_mul(mult)
}
