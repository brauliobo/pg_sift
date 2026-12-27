//! Per-table options for Format 2 `sift_table` (`src/table/f2/options.c`).
//!
//! Covers all 13 documented Format 2 options and all 13 Format 1 compatibility
//! options accepted with a migration notice so upgraded 5.1 scripts keep running.

use core::ffi::CStr;
/// Number of documented Format 2 `sift_table` options (`SIFT_TBL_F2_OPTIONS`).
pub const SIFT_TBL_F2_OPTIONS: usize = 13;
/// Number of hidden Format 1 compatibility options (`SIFT_TBL_F2_HIDDEN_OPTIONS`).
pub const SIFT_TBL_F2_HIDDEN_OPTIONS: usize = 13;

/// Documented Format 2 `sift_table` option names.
pub const F2_OPTION_NAMES: [&CStr; SIFT_TBL_F2_OPTIONS] = [
    c"compression",
    c"key_order",
    c"paths",
    c"dead_rewrite_pct",
    c"auto_defrag",
    c"scope",
    c"connect",
    c"preagg",
    c"sketches",
    c"time_slice",
    c"skip_index",
    c"compact_l0_threshold",
    c"dead_scale_factor",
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

/// Value kind for each `sift_table` option (read by `scripts/gen/options/sources.py`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum OptKind {
    Text,
    Bool,
    Pct,
    Kb,
    Mb,
    L0,
    Scale,
}

/// Value kinds aligned with [`F2_OPTION_NAMES`].
pub const DOCUMENTED_KINDS: [OptKind; SIFT_TBL_F2_OPTIONS] = [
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

/// Value kinds aligned with [`F2_HIDDEN_OPTION_NAMES`].
pub const HIDDEN_KINDS: [OptKind; SIFT_TBL_F2_HIDDEN_OPTIONS] = [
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

/// Default setting metadata returned by [`option_default`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OptionDefault {
    pub value: String,
    pub cluster_setting: Option<&'static str>,
}

pub fn option_kind(name: &str) -> Option<usize> {
    F2_OPTION_NAMES
        .iter()
        .position(|n| n.to_bytes() == name.as_bytes())
        .or_else(|| {
            F2_HIDDEN_OPTION_NAMES
                .iter()
                .position(|&n| n == name)
                .map(|i| 100 + i)
        })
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
