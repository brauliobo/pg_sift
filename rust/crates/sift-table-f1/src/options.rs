#![forbid(unsafe_code)]

//! Format 1 `sift_table` per-table options (all 17 F1 options), `key_order`
//! validation & drift detection, planner cost model, and diagnostic views.
//!
//! Mirrors `src/table/f1/{options.c, keyorder.c, cost.c, cost.h, funcs.c}`.

use std::collections::HashSet;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_col_api::{ColKind, ColSchema, ColStore};
use sift_f1_store::enc::{SiftCZone, parse_f1_chunk};
use sift_f1_store::live::live1_bits;
use sift_f1_store::seg::F1SegmentReader;
use sift_f1_store::store::{DirSnapshot, read_dir};
use sift_f1_store::wire::SiftSegKind;
use sift_host::{Host, RelHandle, SiftError};

pub use crate::inspect::{
    F1CostCol, F1CostModel, F1LayoutInfo, F1SegmentInfo, F1SpaceInfo, SIFT_TBL_COST_UNIT_US,
    SIFT_TBL_F1_BLOCK_US, SIFT_TBL_F1_BUILD_US, SIFT_TBL_F1_FETCH_NEXT_US, SIFT_TBL_F1_FETCH_US,
    SIFT_TBL_F1_NUMBER_US, SIFT_TBL_F1_SCAN_ROW_US, SIFT_TBL_F1_STRING_US,
    SIFT_TBL_F1_UNIT_BLOCK_US, SIFT_TBL_F1_UNIT_FETCH_US, SIFT_TBL_F1_VISIT_US, inspect_layouts,
    inspect_segments, inspect_space, seg_is_unfrozen,
};

/// Minimum `write_buffer_limit` in kB (`SIFT_TBL_WBUF_MIN_KB`).
pub const SIFT_TBL_WBUF_MIN_KB: i32 = 2048;
/// Maximum `write_buffer_limit` in kB.
pub const SIFT_TBL_WBUF_MAX_KB: i32 = 8192;
/// Maximum number of columns in `key_order` (`SIFT_TBL_KEY_MAX`).
pub const SIFT_TBL_KEY_MAX: usize = 8;
/// Default `dead_rewrite_pct` (`SIFT_TBL_DEAD_PCT`).
pub const SIFT_TBL_DEAD_PCT: i32 = 30;
/// Out-of-order percentage from which `VACUUM` reports `key_order` drift (`SIFT_TBL_KEY_DECAY_PCT`).
pub const SIFT_TBL_KEY_DECAY_PCT: f64 = 5.0;
/// Number of Format 1 per-table options (`SIFT_TBLOPT_N`).
pub const F1_OPT_COUNT: usize = 17;

/// All 17 per-table Format 1 options (`SiftTblOptId` in `src/table/f1/table.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum F1OptId {
    WriteBufferLimit = 0,
    WideRows = 1,
    InlinePromote = 2,
    AsyncPromote = 3,
    Backpressure = 4,
    HotUpdate = 5,
    BulkGroups = 6,
    DictLookup = 7,
    KeyTable = 8,
    Compression = 9,
    DeadRewritePct = 10,
    AutoDefrag = 11,
    AutoDefragFreePct = 12,
    AutoDefragBudget = 13,
    AutoDefragCoalesce = 14,
    AutoDefragIndexes = 15,
    KeyOrder = 16,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum OptKind {
    Bool,
    IntKb,
    IntMb,
    IntPlain,
    String,
}

#[derive(Copy, Clone, Debug)]
struct OptDesc {
    id: F1OptId,
    name: &'static str,
    kind: OptKind,
    min: i32,
    max: i32,
    default_int: i32,
    default_str: &'static str,
}

const OPT_DESCS: [OptDesc; F1_OPT_COUNT] = [
    OptDesc {
        id: F1OptId::WriteBufferLimit,
        name: "write_buffer_limit",
        kind: OptKind::IntKb,
        min: SIFT_TBL_WBUF_MIN_KB,
        max: SIFT_TBL_WBUF_MAX_KB,
        default_int: 4096,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::WideRows,
        name: "wide_rows",
        kind: OptKind::Bool,
        min: 0,
        max: 1,
        default_int: 1,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::InlinePromote,
        name: "inline_promote",
        kind: OptKind::Bool,
        min: 0,
        max: 1,
        default_int: 1,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::AsyncPromote,
        name: "async_promote",
        kind: OptKind::Bool,
        min: 0,
        max: 1,
        default_int: 0,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::Backpressure,
        name: "backpressure",
        kind: OptKind::IntPlain,
        min: 0,
        max: 99,
        default_int: 0,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::HotUpdate,
        name: "hot_update",
        kind: OptKind::Bool,
        min: 0,
        max: 1,
        default_int: 1,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::BulkGroups,
        name: "bulk_groups",
        kind: OptKind::Bool,
        min: 0,
        max: 1,
        default_int: 1,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::DictLookup,
        name: "dict_lookup",
        kind: OptKind::Bool,
        min: 0,
        max: 1,
        default_int: 1,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::KeyTable,
        name: "key_table",
        kind: OptKind::Bool,
        min: 0,
        max: 1,
        default_int: 1,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::Compression,
        name: "compression",
        kind: OptKind::String,
        min: 0,
        max: 0,
        default_int: 0,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::DeadRewritePct,
        name: "dead_rewrite_pct",
        kind: OptKind::IntPlain,
        min: 1,
        max: 100,
        default_int: SIFT_TBL_DEAD_PCT,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::AutoDefrag,
        name: "auto_defrag",
        kind: OptKind::Bool,
        min: 0,
        max: 1,
        default_int: 1,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::AutoDefragFreePct,
        name: "auto_defrag_free_pct",
        kind: OptKind::IntPlain,
        min: 1,
        max: 100,
        default_int: 20,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::AutoDefragBudget,
        name: "auto_defrag_budget",
        kind: OptKind::IntMb,
        min: 0,
        max: 1_048_576,
        default_int: 256,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::AutoDefragCoalesce,
        name: "auto_defrag_coalesce",
        kind: OptKind::Bool,
        min: 0,
        max: 1,
        default_int: 1,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::AutoDefragIndexes,
        name: "auto_defrag_indexes",
        kind: OptKind::Bool,
        min: 0,
        max: 1,
        default_int: 1,
        default_str: "",
    },
    OptDesc {
        id: F1OptId::KeyOrder,
        name: "key_order",
        kind: OptKind::String,
        min: 0,
        max: 0,
        default_int: 0,
        default_str: "",
    },
];

impl F1OptId {
    /// Returns all 17 canonical option names (`sift_tbl_f1_option_names`).
    pub const fn all_names() -> [&'static str; F1_OPT_COUNT] {
        [
            "write_buffer_limit",
            "wide_rows",
            "inline_promote",
            "async_promote",
            "backpressure",
            "hot_update",
            "bulk_groups",
            "dict_lookup",
            "key_table",
            "compression",
            "dead_rewrite_pct",
            "auto_defrag",
            "auto_defrag_free_pct",
            "auto_defrag_budget",
            "auto_defrag_coalesce",
            "auto_defrag_indexes",
            "key_order",
        ]
    }

    pub fn from_name(name: &str) -> Result<Self, SiftError> {
        OPT_DESCS
            .iter()
            .find(|d| d.name == name)
            .map(|d| d.id)
            .ok_or_else(|| SiftError::InvalidParam {
                msg: format!(
                    "\"{name}\" is not a per-table option of a sift_table; options are: {}",
                    Self::all_names().join(", ")
                ),
            })
    }

    pub const fn name(self) -> &'static str {
        OPT_DESCS[self as usize].name
    }
}

/// Per-table Format 1 option overrides (`SiftTblOpts`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct F1TableOptions {
    set_mask: u32,
    vals: [i32; F1_OPT_COUNT],
    texts: [String; F1_OPT_COUNT],
    /// Optional test-only lower bound for `write_buffer_limit` in kB (defaults to `SIFT_TBL_WBUF_MIN_KB`).
    pub wbuf_min_kb_override: Option<i32>,
    /// Test-only directory segment cap (`sift.table_max_segments`, defaults to `1024`).
    pub max_segments: usize,
    /// Test-only virtual block floor (`sift.table_vblock_floor`, defaults to `0`).
    pub vblock_floor: u64,
}

impl Default for F1TableOptions {
    fn default() -> Self {
        let vals = core::array::from_fn(|i| OPT_DESCS[i].default_int);
        let texts = core::array::from_fn(|i| default_text(OPT_DESCS[i]));
        Self {
            set_mask: 0,
            vals,
            texts,
            wbuf_min_kb_override: None,
            max_segments: sift_f1_store::wire::SIFT_DIR_POLICY_MAX,
            vblock_floor: 0,
        }
    }
}

impl F1TableOptions {
    /// Parses, validates, and stores a per-table option, returning its canonical text.
    pub fn set_option(
        &mut self,
        name: &str,
        value: &str,
        schema: Option<&ColSchema>,
    ) -> Result<String, SiftError> {
        let id = F1OptId::from_name(name)?;
        let desc = OPT_DESCS[id as usize];
        let (parsed_val, canonical) = match desc.kind {
            OptKind::Bool => {
                let b = parse_pg_bool(value).ok_or_else(|| SiftError::InvalidParam {
                    msg: format!(
                        "invalid value for the option \"{}\" of a sift_table: \"{value}\"",
                        desc.name
                    ),
                })?;
                (i32::from(b), if b { "on" } else { "off" }.to_owned())
            }
            OptKind::IntKb | OptKind::IntMb | OptKind::IntPlain => {
                let v = parse_pg_int(value, desc.kind).ok_or_else(|| SiftError::InvalidParam {
                    msg: format!(
                        "invalid value for the option \"{}\" of a sift_table: \"{value}\"",
                        desc.name
                    ),
                })?;
                let min = if id == F1OptId::WriteBufferLimit {
                    self.wbuf_min_kb_override.unwrap_or(desc.min)
                } else {
                    desc.min
                };
                if v < min || v > desc.max {
                    return Err(SiftError::Range {
                        msg: format!(
                            "invalid value for the option \"{}\" of a sift_table: \"{value}\" (valid range: {min}..={})",
                            desc.name, desc.max
                        ),
                    });
                }
                if id == F1OptId::Backpressure && v > 0 && v <= 50 {
                    return Err(SiftError::InvalidParam {
                        msg: format!(
                            "invalid value for \"backpressure\": \"{value}\" (must be 0 or 51..=99)"
                        ),
                    });
                }
                (v, format_int_text(v, desc.kind))
            }
            OptKind::String => {
                let canon = match id {
                    F1OptId::Compression => validate_compression(value)?,
                    F1OptId::KeyOrder => {
                        if value.trim().is_empty() {
                            String::new()
                        } else if let Some(sch) = schema {
                            check_key_order(sch, value)?
                        } else {
                            let names = split_key_names(value)?;
                            if names.len() > SIFT_TBL_KEY_MAX {
                                return Err(SiftError::limit(
                                    format!("key_order has more than {SIFT_TBL_KEY_MAX} columns"),
                                    format!("List at most {SIFT_TBL_KEY_MAX} columns."),
                                ));
                            }
                            names.join(", ")
                        }
                    }
                    _ => value.to_owned(),
                };
                (0, canon)
            }
        };
        let idx = id as usize;
        self.set_mask |= 1u32 << idx;
        self.vals[idx] = parsed_val;
        self.texts[idx] = canonical.clone();
        Ok(canonical)
    }

    /// Resets an option back to its default value.
    pub fn reset_option(&mut self, name: &str) -> Result<(), SiftError> {
        let id = F1OptId::from_name(name)?;
        let idx = id as usize;
        self.set_mask &= !(1u32 << idx);
        self.vals[idx] = OPT_DESCS[idx].default_int;
        self.texts[idx] = default_text(OPT_DESCS[idx]);
        Ok(())
    }

    #[inline]
    pub fn is_set(&self, id: F1OptId) -> bool {
        (self.set_mask & (1u32 << (id as usize))) != 0
    }

    #[inline]
    pub fn get_bool(&self, id: F1OptId) -> bool {
        self.vals[id as usize] != 0
    }

    #[inline]
    pub fn get_int(&self, id: F1OptId) -> i32 {
        self.vals[id as usize]
    }

    #[inline]
    pub fn get_str(&self, id: F1OptId) -> &str {
        &self.texts[id as usize]
    }

    /// Effective text of `name` (either overridden or default).
    pub fn get_option(&self, name: &str) -> Result<&str, SiftError> {
        let id = F1OptId::from_name(name)?;
        Ok(&self.texts[id as usize])
    }

    /// Effective vblock capacity of a write buffer (`wbuf_vcap` in `wbuf.c`).
    pub fn wbuf_vcap(&self) -> u32 {
        let limit_kb = self.get_int(F1OptId::WriteBufferLimit).max(8) as u64;
        let pages = ((limit_kb * 1024) / SIFT_RS_BLCKSZ as u64)
            .min(sift_f1_store::enc::SIFT_TBL_MAX_WBUF_PAGES as u64) as u32;
        if (limit_kb as i32) < SIFT_TBL_WBUF_MIN_KB {
            pages.max(1)
        } else {
            let sbs = (pages / sift_f1_store::wire::SIFT_SB_PAGES as u32).max(1);
            sbs * sift_f1_store::wire::SIFT_SB_PAGES as u32
        }
    }

    /// Resolves `key_order` columns to schema column indices (skipping dropped columns).
    pub fn key_order_cols(&self, schema: &ColSchema) -> Vec<usize> {
        let spec = self.get_str(F1OptId::KeyOrder);
        if spec.trim().is_empty() {
            return Vec::new();
        }
        let Ok(names) = split_key_names(spec) else {
            return Vec::new();
        };
        let mut cols = Vec::new();
        for name in names {
            if let Some(pos) = schema
                .cols
                .iter()
                .position(|c| c.parent < 0 && c.name.as_deref() == Some(name.as_str()))
            {
                cols.push(pos);
                if cols.len() >= SIFT_TBL_KEY_MAX {
                    break;
                }
            }
        }
        cols
    }
}

fn default_text(d: OptDesc) -> String {
    match d.kind {
        OptKind::Bool => if d.default_int != 0 { "on" } else { "off" }.to_owned(),
        OptKind::IntKb | OptKind::IntMb | OptKind::IntPlain => {
            format_int_text(d.default_int, d.kind)
        }
        OptKind::String => d.default_str.to_owned(),
    }
}

fn format_int_text(v: i32, kind: OptKind) -> String {
    match kind {
        OptKind::IntKb if v != 0 => {
            if v % (1024 * 1024) == 0 {
                format!("{}GB", v / (1024 * 1024))
            } else if v % 1024 == 0 {
                format!("{}MB", v / 1024)
            } else {
                format!("{v}kB")
            }
        }
        OptKind::IntMb if v != 0 => {
            if v % 1024 == 0 {
                format!("{}GB", v / 1024)
            } else {
                format!("{v}MB")
            }
        }
        _ => v.to_string(),
    }
}

fn parse_pg_bool(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "t" | "yes" | "y" | "1" => Some(true),
        "off" | "false" | "f" | "no" | "n" | "0" => Some(false),
        _ => None,
    }
}

fn parse_pg_int(raw: &str, kind: OptKind) -> Option<i32> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '-' && c != '+')
        .unwrap_or(s.len());
    let num: i64 = s[..split].trim().parse().ok()?;
    let unit = s[split..].trim().to_ascii_lowercase();
    let scaled = match (kind, unit.as_str()) {
        (_, "") | (OptKind::IntKb, "kb") | (OptKind::IntMb, "mb") => num,
        (OptKind::IntKb, "mb") | (OptKind::IntMb, "gb") => num.checked_mul(1024)?,
        (OptKind::IntKb, "gb") => num.checked_mul(1024 * 1024)?,
        (OptKind::IntMb, "kb") => num / 1024,
        _ => return None,
    };
    i32::try_from(scaled).ok()
}

fn validate_compression(raw: &str) -> Result<String, SiftError> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || matches!(s.as_str(), "none" | "lz4" | "zstd") {
        return Ok(s);
    }
    if let Some(lvl_s) = s.strip_prefix("zstd:") {
        let lvl: i32 = lvl_s.parse().map_err(|_| SiftError::InvalidParam {
            msg: format!("invalid zstd compression level in \"{raw}\""),
        })?;
        if !(1..=22).contains(&lvl) {
            return Err(SiftError::Range {
                msg: format!("zstd compression level {lvl} out of range 1..=22"),
            });
        }
        return Ok(format!("zstd:{lvl}"));
    }
    Err(SiftError::InvalidParam {
        msg: format!(
            "invalid compression spec \"{raw}\" (expected '', 'none', 'lz4', or 'zstd[:1..22]')"
        ),
    })
}

fn split_key_names(spec: &str) -> Result<Vec<String>, SiftError> {
    let mut out = Vec::new();
    for part in spec.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            return Err(SiftError::InvalidParam {
                msg: format!("key_order is a list of column names: \"{spec}\""),
            });
        }
        let ident = if trimmed.starts_with('"') && trimmed.ends_with('"') && trimmed.len() >= 2 {
            trimmed[1..trimmed.len() - 1].replace("\"\"", "\"")
        } else {
            trimmed.to_ascii_lowercase()
        };
        if ident.is_empty() {
            return Err(SiftError::InvalidParam {
                msg: format!("empty identifier in key_order: \"{spec}\""),
            });
        }
        out.push(ident);
    }
    if out.is_empty() {
        return Err(SiftError::InvalidParam {
            msg: format!("key_order is a list of column names: \"{spec}\""),
        });
    }
    Ok(out)
}

/// Validates and canonicalizes a `key_order` spec against `schema` (`sift_tbl_key_order_check`).
pub fn check_key_order(schema: &ColSchema, spec: &str) -> Result<String, SiftError> {
    let names = split_key_names(spec)?;
    if names.len() > SIFT_TBL_KEY_MAX {
        return Err(SiftError::limit(
            format!("key_order has more than {SIFT_TBL_KEY_MAX} columns"),
            format!("List at most {SIFT_TBL_KEY_MAX} columns."),
        ));
    }
    let mut seen = HashSet::new();
    let mut canonical = Vec::with_capacity(names.len());
    for name in names {
        let Some(col) = schema
            .cols
            .iter()
            .find(|c| c.parent < 0 && c.name.as_deref() == Some(name.as_str()))
        else {
            return Err(SiftError::InvalidParam {
                msg: format!("column \"{name}\" does not exist in table schema"),
            });
        };
        if !seen.insert(name.clone()) {
            return Err(SiftError::InvalidParam {
                msg: format!("column \"{name}\" is listed twice in key_order"),
            });
        }
        if col.kind != ColKind::Scalar || col.store == ColStore::Var {
            return Err(SiftError::InvalidParam {
                msg: format!(
                    "column \"{name}\" has a type with no btree order and cannot be in key_order"
                ),
            });
        }
        canonical.push(name);
    }
    Ok(canonical.join(", "))
}

// ============================================================================
// key_order Drift Measurement (`table/f1/keyorder.c`)
// ============================================================================

/// How far the table's immutable units have drifted from its `key_order` (`SiftTblKeyState`).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct F1KeyState {
    pub known: bool,
    pub rows: i64,
    pub units: i64,
    pub units_per_key: f64,
    pub out_of_order_pct: f64,
}

impl F1KeyState {
    #[inline]
    pub fn has_drifted(&self) -> bool {
        self.known && self.out_of_order_pct >= SIFT_TBL_KEY_DECAY_PCT
    }
}

/// Computes `F1KeyState` purely from unit zone maps of the leading `key_order` column
/// (never decoding chunks), matching `sift_tbl_key_state` in `src/table/f1/keyorder.c`.
pub fn compute_key_state<H: Host>(
    host: &H,
    rel: RelHandle,
    schema: &ColSchema,
    opts: &F1TableOptions,
    dir: Option<&DirSnapshot>,
) -> Result<F1KeyState, SiftError> {
    let key_cols = opts.key_order_cols(schema);
    if key_cols.is_empty() {
        return Ok(F1KeyState::default());
    }
    let lead_col = key_cols[0];
    let def = &schema.cols[lead_col];
    let owned_dir;
    let snap = match dir {
        Some(d) => d,
        None => {
            owned_dir = read_dir(host, rel, None)?;
            &owned_dir
        }
    };

    let mut intervals: Vec<(i64, i64)> = Vec::new();
    let mut total_rows = 0i64;
    let mut total_units = 0i64;

    for seg in &snap.segs {
        if seg.seg_kind() != Some(SiftSegKind::Immutable) {
            continue;
        }
        let mut reader = F1SegmentReader::open(host, rel, *seg)?;
        let nsb = reader.sbdir.len();
        total_units += nsb as i64;
        for u in 0..nsb {
            let sbref = reader.sbdir[u];
            let live_bm = live1_bits(host, rel, &reader.live, sbref.rank_base, sbref.nrows)?;
            total_rows += live_bm
                .iter()
                .map(|w| i64::from(w.count_ones()))
                .sum::<i64>();
            if def.store == ColStore::Int && def.kind == ColKind::Scalar {
                let urec = reader.read_unit(u)?;
                if let Some(raw_ch) = &urec.chunks[lead_col] {
                    let ch = parse_f1_chunk(raw_ch)?;
                    let vals = ch.decode_i64(host)?;
                    let z = SiftCZone::from_i64(
                        &vals,
                        ch.nulls.as_deref(),
                        ch.ovf.as_deref(),
                        sift_f1_store::enc::ColStore::Int,
                    );
                    if z.nnull < z.nvals {
                        intervals.push((z.min, z.max));
                    }
                }
            }
        }
    }

    let mut ks = F1KeyState {
        rows: total_rows,
        units: total_units,
        ..F1KeyState::default()
    };
    if def.store == ColStore::Int && def.kind == ColKind::Scalar && !intervals.is_empty() {
        let upk = zone_overlap_units_per_key(&intervals);
        ks.known = true;
        ks.units_per_key = upk;
        ks.out_of_order_pct = if total_units > 1 {
            (100.0 * (upk - 1.0) / (total_units as f64 - 1.0)).clamp(0.0, 100.0)
        } else {
            0.0
        };
    }
    Ok(ks)
}

/// Computes expected units read by a point equality on `[min, max]` unit intervals
/// (1.0 when completely disjoint/sorted, `N` when all `N` units overlap every key).
fn zone_overlap_units_per_key(intervals: &[(i64, i64)]) -> f64 {
    if intervals.len() <= 1 {
        return intervals.len() as f64;
    }
    let mut probes: Vec<i64> = Vec::with_capacity(intervals.len() * 3);
    for &(lo, hi) in intervals {
        probes.push(lo);
        probes.push(hi);
        probes.push(lo + (hi - lo) / 2);
    }
    probes.sort_unstable();
    probes.dedup();
    let mut sum = 0u64;
    for &p in &probes {
        let hits = intervals
            .iter()
            .filter(|&&(lo, hi)| p >= lo && p <= hi)
            .count() as u64;
        sum += hits;
    }
    (sum as f64) / (probes.len() as f64)
}
