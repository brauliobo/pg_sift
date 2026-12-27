#![forbid(unsafe_code)]

//! Shared `sift_col` reloptions types, accessors, and canonical serialization
//! (`src/col/am/{options.c,options_read.c,key_order.c}`).

mod syntax;

pub use syntax::parse_compression_policy;

use sift_col_api::{ConnSpecs, KeyOrderItem, ListLookupDecl};
use sift_host::SiftError;

use crate::dispatch::FormatMajor;

/// Default Format 1 write buffer size in kB (`SIFT_DEFAULT_WRITE_BUFFER_LIMIT`).
pub const SIFT_DEFAULT_WRITE_BUFFER_LIMIT: i32 = 4096;
/// Automatic dead-rewrite threshold (`SIFT_COL_DEAD_AUTO`).
pub const SIFT_COL_DEAD_AUTO: i32 = 0;
/// Superunit fanout bounds (`SIFT_SUPER_{MIN,DEFAULT,MAX}_FAN`).
pub const SIFT_SUPER_MIN_FAN: i32 = 2;
pub const SIFT_SUPER_DEFAULT_FAN: i32 = 16;
pub const SIFT_SUPER_MAX_FAN: i32 = 256;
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

impl SiftColOptions {}
