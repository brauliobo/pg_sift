#![forbid(unsafe_code)]

//! Shared `sift_col` reloptions types, accessors, and canonical serialization
//! (`src/col/am/{options.c,options_read.c,key_order.c}`).

mod parse;
mod syntax;

pub use parse::{parse_col_options, warn_f2_deprecated_relopts};
pub use syntax::{
    expand_key_order, parse_compression_policy, parse_preagg_option, parse_scope_option,
    parse_sketches_option, parse_skip_index_option, parse_time_slice_option,
    validate_return_columns_syntax,
};

use sift_col_api::{ConnSpecs, KeyOrderItem, ListLookupDecl, format_ident};
use sift_host::SiftError;

use crate::dispatch::FormatMajor;

/// Default Format 1 write buffer size in kB (`SIFT_DEFAULT_WRITE_BUFFER_LIMIT`).
pub const SIFT_DEFAULT_WRITE_BUFFER_LIMIT: i32 = 4096;
/// Minimum allowed write buffer size in kB.
pub const SIFT_MIN_WRITE_BUFFER_LIMIT: i32 = 64;
/// Maximum allowed write buffer size in kB.
pub const SIFT_MAX_WRITE_BUFFER_LIMIT: i32 = 1_048_576;
/// Automatic dead-rewrite threshold (`SIFT_COL_DEAD_AUTO`).
pub const SIFT_COL_DEAD_AUTO: i32 = 0;
/// Superunit fanout bounds (`SIFT_SUPER_{MIN,DEFAULT,MAX}_FAN`).
pub const SIFT_SUPER_MIN_FAN: i32 = 2;
pub const SIFT_SUPER_DEFAULT_FAN: i32 = 16;
pub const SIFT_SUPER_MAX_FAN: i32 = 256;
/// KLL accuracy bounds (`SIFT_KLL_K_{MIN,DEFAULT,MAX}`).
pub const SIFT_KLL_K_MIN: u16 = 64;
pub const SIFT_KLL_K_DEFAULT: u16 = 200;
pub const SIFT_KLL_K_MAX: u16 = 1024;
/// Maximum KLL columns per part (`SIFT_F2_KLL_MAX_COLS`).
pub const SIFT_F2_KLL_MAX_COLS: usize = 256;

/// The 20 reloptions read only by Format 1 (`format1_only_relopts` in `options.c`).
pub const FORMAT1_ONLY_RELOPTS: &[&str] = &[
    "key_cut",
    "order_array_columns",
    "order_array_group",
    "order_layout",
    "calendar_columns",
    "cube_minmax",
    "rollup_columns",
    "rollup_leaves",
    "rollup_on_demand",
    "superunit",
    "hll_columns",
    "key_columns",
    "key_table",
    "count_columns",
    "dict_lookup",
    "array_lengths",
    "point_tid_columns",
    "return_columns",
    "cluster_advice",
    "write_buffer_limit",
];

/// Deprecated/removed reloption notices emitted during validation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OptionNotice {
    Alias {
        old: &'static str,
        new: &'static str,
    },
    Removed {
        name: String,
    },
}

/// Tri-state enum option (`auto` / `on` / `off`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ColTriState {
    #[default]
    Auto,
    On,
    Off,
}

impl ColTriState {
    pub fn parse(value: &str) -> Result<Self, SiftError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "on" | "true" | "1" => Ok(Self::On),
            "off" | "false" | "0" => Ok(Self::Off),
            _ => Err(SiftError::InvalidParam {
                msg: format!(
                    "invalid enum value \"{value}\": valid values are \"auto\", \"on\" and \"off\""
                ),
            }),
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }
}

/// Skipping index kind (`bloom` or `trigram`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum SkipIndexKind {
    Bloom,
    Trigram,
}

impl SkipIndexKind {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bloom => "bloom",
            Self::Trigram => "trigram",
        }
    }
}

/// One parsed `skip_index` entry (`column: bloom` or `column: trigram`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkipIndexItem {
    pub column: String,
    pub kind: SkipIndexKind,
}

/// Time slice unit (`day | week | month | quarter | year`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum TimeSliceUnit {
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

impl TimeSliceUnit {
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::Quarter => "quarter",
            Self::Year => "year",
        }
    }
}

/// Parsed `time_slice` specification (`[N] day|week|month|quarter|year`).
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct TimeSliceSpec {
    pub count: u32,
    pub unit: TimeSliceUnit,
}

/// Chunk compression algorithm policy.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum CompressionAlgo {
    #[default]
    Auto,
    None,
    Lz4,
    Zstd(Option<i32>),
    Encodings,
}

impl CompressionAlgo {
    pub fn parse(s: &str) -> Result<Self, SiftError> {
        let t = s.trim().to_ascii_lowercase();
        match t.as_str() {
            "" | "auto" => Ok(Self::Auto),
            "none" | "off" => Ok(Self::None),
            "lz4" => Ok(Self::Lz4),
            "encodings" => Ok(Self::Encodings),
            "zstd" => Ok(Self::Zstd(None)),
            _ => {
                if let Some(lvl_str) = t.strip_prefix("zstd:") {
                    let lvl: i32 = lvl_str.parse().map_err(|_| SiftError::InvalidParam {
                        msg: format!("invalid zstd compression level \"{lvl_str}\""),
                    })?;
                    if !(1..=22).contains(&lvl) {
                        return Err(SiftError::InvalidParam {
                            msg: format!("zstd level {lvl} out of range 1..=22"),
                        });
                    }
                    Ok(Self::Zstd(Some(lvl)))
                } else {
                    Err(SiftError::InvalidParam {
                        msg: format!(
                            "invalid compression policy \"{s}\": expected auto, none, lz4, zstd[:1..22], or encodings"
                        ),
                    })
                }
            }
        }
    }

    pub fn format_canonical(self) -> String {
        match self {
            Self::Auto => "auto".to_owned(),
            Self::None => "none".to_owned(),
            Self::Lz4 => "lz4".to_owned(),
            Self::Zstd(None) => "zstd".to_owned(),
            Self::Zstd(Some(lvl)) => format!("zstd:{lvl}"),
            Self::Encodings => "encodings".to_owned(),
        }
    }
}

/// Parsed `compression` reloption (`'auto; col=zstd:9'`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CompressionPolicy {
    pub default: CompressionAlgo,
    pub per_column: Vec<(String, CompressionAlgo)>,
}

/// One parsed `preagg` cube arm (`dim1, dim2: measure1, measure2`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreaggCubeArm {
    pub dims: Vec<String>,
    pub measures: Vec<String>,
}

/// Parsed `preagg` reloption (`default`, `off`, `basic`, or `cube(...)`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum PreaggSpec {
    #[default]
    Default,
    Off,
    Basic,
    Cube(Vec<PreaggCubeArm>),
}

/// One parsed `scope` declaration (`key_name: fk -> [schema.]relation(member, scope_key) ...`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScopeDecl {
    pub key_name: String,
    pub fk: String,
    pub schema: Option<String>,
    pub relation: String,
    pub member_col: String,
    pub scope_col: String,
    pub cols: Vec<String>,
    pub max_multiplicity: Option<u32>,
}

/// One parsed `sketches` entry (`kll(col[, size(k=N)])` or `hll(col)`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SketchSpec {
    Kll { column: String, k: u16 },
    Hll { column: String },
}

/// Expanded `key_order` metadata matching `ko_*` fields in `SiftColOptions`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct KeyOrderExpanded {
    pub items: Vec<KeyOrderItem>,
    pub auto_chosen: bool,
    pub lead: Option<String>,
    pub last: Option<String>,
    pub group: Option<String>,
    pub key: Option<String>,
}

/// Complete parsed and validated `sift_col` reloptions structure.
#[derive(Clone, Debug, PartialEq)]
pub struct SiftColOptions {
    pub compact_l0_threshold: i32,
    pub dead_scale_factor: f64,
    pub write_buffer_limit: i32,
    pub dead_rewrite_pct: i32,
    pub vacuum_truncate: bool,
    pub paths: String,
    pub compression: String,
    pub compression_parsed: CompressionPolicy,
    pub preagg: String,
    pub preagg_parsed: PreaggSpec,
    pub buckets: String,
    pub rollup_leaves: String,
    pub rollup_columns: String,
    pub calendar_columns: String,
    pub rollup_on_demand: bool,
    pub cluster_advice: bool,
    pub cube_minmax: bool,
    pub key_table: bool,
    pub array_lengths: ColTriState,
    pub dict_lookup: ColTriState,
    pub return_columns: String,
    pub superunit: i32,
    pub order_array_columns: Option<String>,
    pub key_order: String,
    pub key_order_expanded: KeyOrderExpanded,
    pub order_layout: String,
    pub order_array_group: String,
    pub hll_columns: String,
    pub sketches: String,
    pub sketches_parsed: Vec<SketchSpec>,
    pub skip_index: String,
    pub skip_index_parsed: Vec<SkipIndexItem>,
    pub time_slice: String,
    pub time_slice_parsed: Option<TimeSliceSpec>,
    pub key_cut: Option<String>,
    pub key_columns: Option<String>,
    pub count_columns: String,
    pub point_tid_columns: String,
    pub track_changes: String,
    pub connect: String,
    pub connect_parsed: ConnSpecs,
    pub scope: String,
    pub scope_parsed: Vec<ScopeDecl>,
    pub list_lookup: Option<String>,
    pub list_lookup_parsed: Vec<ListLookupDecl>,
    pub projection: String,
    pub format: Option<FormatMajor>,
    pub cold_tier: String,
}

impl Default for SiftColOptions {
    fn default() -> Self {
        Self {
            compact_l0_threshold: -1,
            dead_scale_factor: -1.0,
            write_buffer_limit: SIFT_DEFAULT_WRITE_BUFFER_LIMIT,
            dead_rewrite_pct: SIFT_COL_DEAD_AUTO,
            vacuum_truncate: true,
            paths: String::new(),
            compression: String::new(),
            compression_parsed: CompressionPolicy::default(),
            preagg: String::new(),
            preagg_parsed: PreaggSpec::Default,
            buckets: String::new(),
            rollup_leaves: String::new(),
            rollup_columns: String::new(),
            calendar_columns: String::new(),
            rollup_on_demand: true,
            cluster_advice: true,
            cube_minmax: true,
            key_table: true,
            array_lengths: ColTriState::Auto,
            dict_lookup: ColTriState::Auto,
            return_columns: String::new(),
            superunit: SIFT_SUPER_DEFAULT_FAN,
            order_array_columns: None,
            key_order: String::new(),
            key_order_expanded: KeyOrderExpanded::default(),
            order_layout: String::new(),
            order_array_group: String::new(),
            hll_columns: String::new(),
            sketches: String::new(),
            sketches_parsed: Vec::new(),
            skip_index: String::new(),
            skip_index_parsed: Vec::new(),
            time_slice: String::new(),
            time_slice_parsed: None,
            key_cut: None,
            key_columns: None,
            count_columns: String::new(),
            point_tid_columns: String::new(),
            track_changes: "auto".to_owned(),
            connect: String::new(),
            connect_parsed: ConnSpecs::default(),
            scope: String::new(),
            scope_parsed: Vec::new(),
            list_lookup: None,
            list_lookup_parsed: Vec::new(),
            projection: String::new(),
            format: None,
            cold_tier: String::new(),
        }
    }
}

impl SiftColOptions {
    pub fn paths_auto(&self) -> bool {
        self.paths == "auto" || self.paths.starts_with("auto:")
    }

    pub fn paths_unresolved(&self) -> bool {
        self.paths.is_empty() || self.paths == "auto"
    }

    pub fn paths_redecide(&self, has_jsonb_col: bool) -> bool {
        has_jsonb_col && self.paths_unresolved()
    }

    pub fn paths_spec(&self) -> &str {
        if let Some(rest) = self.paths.strip_prefix("auto:") {
            rest.trim_start()
        } else if self.paths == "auto" {
            ""
        } else {
            &self.paths
        }
    }

    pub fn is_scope_journal(&self) -> bool {
        self.track_changes == "ctid" && self.connect == "off"
    }

    pub fn tracks_ctid(&self, major: FormatMajor) -> bool {
        if major.tracks_addresses() {
            self.track_changes != "off"
        } else {
            self.track_changes == "ctid"
        }
    }

    pub fn key_order_auto(&self) -> bool {
        self.key_order.starts_with("auto:")
    }

    pub fn key_order_auto_pending(&self) -> bool {
        self.key_order == "auto"
    }

    pub fn effective_key_cut(&self) -> &str {
        let v = self
            .key_cut
            .as_deref()
            .or(self.key_order_expanded.key.as_deref())
            .unwrap_or("");
        if let Some(after) = v.strip_prefix("auto:") {
            after.trim()
        } else if v == "auto" || v == "off" {
            ""
        } else {
            v
        }
    }

    pub fn key_cut_auto(&self) -> bool {
        match &self.key_cut {
            None => self.key_order_expanded.key.is_none(),
            Some(v) => v == "auto" || v.starts_with("auto:"),
        }
    }

    pub fn effective_order_array_columns(&self) -> Option<&str> {
        self.order_array_columns
            .as_deref()
            .or(self.key_order_expanded.last.as_deref())
    }

    pub fn effective_order_array_group(&self) -> &str {
        if !self.order_array_group.is_empty() {
            &self.order_array_group
        } else {
            self.key_order_expanded.group.as_deref().unwrap_or("")
        }
    }

    /// Serializes all non-default options into canonically sorted `(name, value)` pairs.
    pub fn to_canonical_pairs(&self) -> Vec<(String, String)> {
        let def = Self::default();
        let mut out = Vec::new();
        let mut push_ne = |k: &str, v: String, d: String| {
            if v != d {
                out.push((k.to_owned(), v));
            }
        };
        push_ne(
            "compact_l0_threshold",
            self.compact_l0_threshold.to_string(),
            def.compact_l0_threshold.to_string(),
        );
        push_ne(
            "write_buffer_limit",
            self.write_buffer_limit.to_string(),
            def.write_buffer_limit.to_string(),
        );
        push_ne(
            "dead_rewrite_pct",
            self.dead_rewrite_pct.to_string(),
            def.dead_rewrite_pct.to_string(),
        );
        push_ne(
            "vacuum_truncate",
            self.vacuum_truncate.to_string(),
            def.vacuum_truncate.to_string(),
        );
        push_ne(
            "rollup_on_demand",
            self.rollup_on_demand.to_string(),
            def.rollup_on_demand.to_string(),
        );
        push_ne(
            "cluster_advice",
            self.cluster_advice.to_string(),
            def.cluster_advice.to_string(),
        );
        push_ne(
            "cube_minmax",
            self.cube_minmax.to_string(),
            def.cube_minmax.to_string(),
        );
        push_ne(
            "key_table",
            self.key_table.to_string(),
            def.key_table.to_string(),
        );
        push_ne(
            "array_lengths",
            self.array_lengths.as_str().to_owned(),
            def.array_lengths.as_str().to_owned(),
        );
        push_ne(
            "dict_lookup",
            self.dict_lookup.as_str().to_owned(),
            def.dict_lookup.as_str().to_owned(),
        );
        push_ne(
            "superunit",
            self.superunit.to_string(),
            def.superunit.to_string(),
        );
        if (self.dead_scale_factor - def.dead_scale_factor).abs() > f64::EPSILON {
            out.push((
                "dead_scale_factor".to_owned(),
                format!("{}", self.dead_scale_factor),
            ));
        }
        for (k, v) in [
            ("paths", self.paths.as_str()),
            ("compression", self.compression.as_str()),
            ("preagg", self.preagg.as_str()),
            ("buckets", self.buckets.as_str()),
            ("rollup_leaves", self.rollup_leaves.as_str()),
            ("rollup_columns", self.rollup_columns.as_str()),
            ("calendar_columns", self.calendar_columns.as_str()),
            ("return_columns", self.return_columns.as_str()),
            ("key_order", self.key_order.as_str()),
            ("order_layout", self.order_layout.as_str()),
            ("order_array_group", self.order_array_group.as_str()),
            ("hll_columns", self.hll_columns.as_str()),
            ("sketches", self.sketches.as_str()),
            ("skip_index", self.skip_index.as_str()),
            ("time_slice", self.time_slice.as_str()),
            ("count_columns", self.count_columns.as_str()),
            ("point_tid_columns", self.point_tid_columns.as_str()),
            ("connect", self.connect.as_str()),
            ("scope", self.scope.as_str()),
            ("projection", self.projection.as_str()),
            ("cold_tier", self.cold_tier.as_str()),
        ] {
            if !v.is_empty() {
                out.push((k.to_owned(), v.to_owned()));
            }
        }
        for (k, v) in [
            ("order_array_columns", self.order_array_columns.as_deref()),
            ("key_cut", self.key_cut.as_deref()),
            ("key_columns", self.key_columns.as_deref()),
            ("list_lookup", self.list_lookup.as_deref()),
        ] {
            if let Some(val) = v {
                out.push((k.to_owned(), val.to_owned()));
            }
        }
        if self.track_changes != def.track_changes {
            out.push((
                "track_changes".to_owned(),
                format_ident(&self.track_changes),
            ));
        }
        if let Some(fmt) = self.format {
            out.push(("format".to_owned(), fmt.as_u16().to_string()));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    pub fn to_canonical_string(&self) -> String {
        self.to_canonical_pairs()
            .into_iter()
            .map(|(k, v)| format!("{k}='{}'", v.replace('\'', "''")))
            .collect::<Vec<_>>()
            .join(", ")
    }
}
