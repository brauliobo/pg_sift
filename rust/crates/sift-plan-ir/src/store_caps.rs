//! Store capabilities, schema/stats snapshots, and `ScopeLayout` decoupled from PG `Relation`.

use sift_f2_wire::caps::SiftAmKind;
use sift_f2_wire::meas_mask::SiftMeasMask;

use crate::types::IndexId;

pub const SCOPE_LAYOUT_DIMS: usize = 8;
pub const SCOPE_LAYOUT_ROLLUPS: usize = 4;
pub const SCOPE_LAYOUT_FLAGS: usize = 3;
pub const SCOPE_LAYOUT_LIST_CUBES: usize = 4;
pub const SCOPE_LAYOUT_LC_STR: usize = 3;
pub const SCOPE_LAYOUT_LC_VAL: usize = 2;
pub const SCOPE_MAX_BIN_BANDS: usize = 6;
pub const SCOPE_MAX_PER_INDEX: usize = 4;

/// Format-agnostic capabilities of a Sift store (`SiftStoreOps` 6+11 sub-vtables).
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub struct StoreCaps {
    pub am_kind: Option<SiftAmKind>,
    pub format_major: u16,
    pub format_minor: u16,
    pub supports_zone_scan: bool,
    pub supports_key_order: bool,
    pub supports_preagg_cubes: bool,
    pub supports_scope_summary: bool,
    pub supports_scope_router: bool,
    pub supports_hybrid: bool,
    pub supports_jsonb_shred: bool,
    pub jsonb_raise_after_quals: bool,
    pub supports_topn_walk: bool,
    pub supports_rows_totals: bool,
    pub supports_rows_derived: bool,
    pub supports_rows_star: bool,
    pub supports_rows_text: bool,
    pub supports_rows_morsels: bool,
    pub cached_open: bool,
    pub supports_parallel: bool,
}

impl StoreCaps {
    pub const fn f2_default() -> Self {
        Self {
            am_kind: Some(SiftAmKind::Col),
            format_major: 2,
            format_minor: 5,
            supports_zone_scan: true,
            supports_key_order: true,
            supports_preagg_cubes: true,
            supports_scope_summary: true,
            supports_scope_router: true,
            supports_hybrid: true,
            supports_jsonb_shred: true,
            jsonb_raise_after_quals: true,
            supports_topn_walk: true,
            supports_rows_totals: true,
            supports_rows_derived: true,
            supports_rows_star: true,
            supports_rows_text: true,
            supports_rows_morsels: true,
            cached_open: false,
            supports_parallel: true,
        }
    }
}

/// Per-attribute descriptor (`SiftStoreAtt`).
#[derive(Clone, Default, Eq, PartialEq, Debug)]
pub struct StoreAtt {
    pub attno: i16,
    pub typid: u32,
    pub typmod: i32,
    pub scale: i16,
    pub prec: u8,
    pub is_jsonb: bool,
    pub is_wide: bool,
    pub opfamily: u32,
    pub name: String,
    pub shredded_keys: Vec<String>,
}

/// Relation schema snapshot (`SiftStoreSchema`).
#[derive(Clone, Default, Eq, PartialEq, Debug)]
pub struct StoreSchema {
    pub is_table: bool,
    pub has_jsonb: bool,
    pub lead_att: i16,
    pub key_order_atts: Vec<i16>,
    pub atts: Vec<StoreAtt>,
}

impl StoreSchema {
    pub fn covers_att(&self, attno: i16) -> bool {
        self.atts.iter().any(|a| a.attno == attno)
    }

    pub fn att(&self, attno: i16) -> Option<&StoreAtt> {
        self.atts.iter().find(|a| a.attno == attno)
    }

    pub fn has_shredded_key(&self, attno: i16, key: &str) -> bool {
        self.att(attno)
            .is_some_and(|a| a.shredded_keys.iter().any(|k| k == key))
    }
}

/// Relation storage statistics snapshot (`SiftStoreStats`).
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct StoreStats {
    pub live_rows: f64,
    pub stored_bytes: u64,
    pub total_granules: u64,
    pub nparts: u32,
    pub nfiles: u32,
    pub allvis_frac: f64,
    pub row_frac: f64,
    pub addr_frac: f64,
    pub preagg_answered_share: f64,
}

/// Scope summary readiness status (`SiftScopeReadiness`).
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub enum ScopeReadiness {
    #[default]
    Ready,
    Stale,
    Serializable,
    TrackingUnsealed,
    Snapshot,
    Staged,
    Unlinked,
    Detached,
}

/// Dimension kind inside a scope summary (`SiftScopeLayoutDimKind`).
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub enum ScopeLayoutDimKind {
    #[default]
    Int,
    Dict,
    KeyExists,
    ArrFlags,
}

/// Single dimension column inside [`ScopeLayout`] (`SiftScopeLayoutDim`).
#[derive(Clone, Default, Eq, PartialEq, Debug)]
pub struct ScopeLayoutDim {
    pub col: i32,
    pub path: i32,
    pub kind: ScopeLayoutDimKind,
    pub flags: Vec<String>,
}

/// Multi-dimensional rollup descriptor (`SiftScopeLayoutRollup`).
#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct ScopeLayoutRollup {
    pub nd: u8,
    pub dims: [u8; 3],
}

/// Stored `SLC1` list-cube descriptor (`SiftScopeLayoutListCube`).
#[derive(Copy, Clone, Default, Eq, PartialEq, Debug)]
pub struct ScopeLayoutListCube {
    pub parent_leaf: u16,
    pub nstr: u8,
    pub nval: u8,
    pub complete: bool,
    pub str_leaf: [u16; SCOPE_LAYOUT_LC_STR],
    pub val_leaf: [u16; SCOPE_LAYOUT_LC_VAL],
    pub val_is_float: [bool; SCOPE_LAYOUT_LC_VAL],
}

/// Scope summary measure descriptor.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct ScopeLayoutMeas {
    pub col: i32,
    pub path: i32,
    pub key: String,
    pub is_float: bool,
    pub is_bin: bool,
    pub is_complete_map: bool,
    pub bin_cut: [f64; 2],
    pub scale: u8,
}

/// Layout of a scope summary index (`SiftScopeLayout`).
#[derive(Clone, Default, PartialEq, Debug)]
pub struct ScopeLayout {
    pub ord: u32,
    pub key_name: String,
    pub decl_text: String,
    pub summary_oid: u32,
    pub summary_gen: u64,
    pub readiness: ScopeReadiness,
    pub ring_cols: Vec<i32>,
    pub topk: i32,
    pub member_col: i32,
    pub time_col: i32,
    pub has_entity_month: bool,
    pub has_em_day_masks: bool,
    pub has_dsets: bool,
    pub meas: Vec<ScopeLayoutMeas>,
    pub float_meas: SiftMeasMask,
    pub bin_meas: SiftMeasMask,
    pub complete_map_meas: SiftMeasMask,
    pub dims: Vec<ScopeLayoutDim>,
    pub rollups: Vec<ScopeLayoutRollup>,
    pub list_cubes: Vec<ScopeLayoutListCube>,
    pub excl_cols: Vec<i32>,
    pub pairs_rel_oid: u32,
    pub pairs_member_att: i16,
    pub pairs_key_att: i16,
    pub pairs_multiset: bool,
    pub via_rel_oid: Option<u32>,
    pub via_join_att: i16,
    pub via_member_att: i16,
}

impl ScopeLayout {
    pub fn has_ring_col(&self, col: i32) -> bool {
        self.ring_cols.contains(&col)
    }
}

/// Single Sift index / `sift_table` snapshot in [`StoreCatalogSnapshot`].
#[derive(Clone, Default, PartialEq, Debug)]
pub struct StoreIndexSnapshot {
    pub index_oid: u32,
    pub rel_oid: u32,
    pub name: String,
    pub am_name: String,
    pub is_table: bool,
    pub is_partial: bool,
    pub predicate_implied: bool,
    pub caps: StoreCaps,
    pub schema: StoreSchema,
    pub stats: StoreStats,
    pub scopes: Vec<ScopeLayout>,
}

/// Immutable per-planning-pass snapshot of all Sift stores referenced by a query.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct StoreCatalogSnapshot {
    pub indexes: Vec<StoreIndexSnapshot>,
}

impl StoreCatalogSnapshot {
    pub fn push(&mut self, idx: StoreIndexSnapshot) -> IndexId {
        let id = IndexId(self.indexes.len() as u32);
        self.indexes.push(idx);
        id
    }

    pub fn get(&self, id: IndexId) -> Option<&StoreIndexSnapshot> {
        self.indexes.get(id.0 as usize)
    }
}
