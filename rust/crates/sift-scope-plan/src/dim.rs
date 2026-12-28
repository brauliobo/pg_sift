//! Pure-Rust scope dimension layout matching, filter/qual compilation,
//! multi-dim rollup selection, and binary pack/unpack (`src/agg/scope/dim_compose.c`).

/// `SiftScopeLayoutDimKind` ordinals (`sift-abi`).
pub const SLDIM_INT: u8 = 0;
pub const SLDIM_DICT: u8 = 1;

/// `ScopeDimFilterOp` ordinals (`sift-abi`).
pub const SDFLT_EQ_INT: u8 = 0;
pub(crate) const SDFLT_EQ_STR: u8 = 1;
pub(crate) const SDFLT_KEY_EXISTS: u8 = 2;
pub const SDFLT_ARR_FLAG_HAS: u8 = 3;
pub const SDFLT_IS_NULL: u8 = 5;
pub(crate) const SDFLT_IS_NOT_NULL: u8 = 6;

/// `fclause` tags (`sift-abi` & `sift-abi`).
pub(crate) const FCLAUSE_DIST_NOTNULL: i32 = 0x0800;
pub(crate) const FCLAUSE_ARR_FLAG: i32 = 0x1000;
pub(crate) const FCLAUSE_DIM_EQ_STR: i32 = 0x2000;
pub(crate) const FCLAUSE_DIM_EQ_INT: i32 = 0x4000;
pub(crate) const FCLAUSE_DIM_NULL: i32 = 0x6000;
pub(crate) const FCLAUSE_DIM_KEY_EX: i32 = 0x8000;
pub(crate) const FCLAUSE_DIM_TAG_MASK: i32 = 0xE000;

/// Small-dimension join row budget (`dim_compose.c::SIFT_SCOPE_DIM_JOIN_PLAN_ROWS`).
pub(crate) const DIM_JOIN_PLAN_ROWS: f64 = 1024.0;

use crate::plan_core::GRAIN_DAY;
use sift_abi::agg::SAGG_COUNT_DISTINCT;

/// Encodes a per-aggregate dim filter `fclause` (`SCOPE_FCLAUSE_DIM_MAKE`).
#[inline]
pub const fn make_dim_fclause(tag: i32, dim: i32, neg: u8, idx: i32) -> i32 {
    tag | (dim & 0x7) | (((neg as i32) & 1) << 3) | ((idx & 0x7FFF) << 16)
}

/// Encodes a per-aggregate array-flag `fclause` (`dim_compose.c::sift_agg_scope_compile_arr_filter`).
#[inline]
pub const fn make_arr_fclause(dim: i32, neg: bool, bit: i32) -> i32 {
    FCLAUSE_ARR_FLAG | (dim << 4) | (if neg { 8 } else { 0 }) | bit
}

/// Flat descriptor of one `SiftScopeLayoutDim`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct LayoutDimDesc {
    pub col: i32,
    pub path: i32,
    pub kind: u8,
}

/// Finds a layout dimension matching `(col, path, kind)`, or `-1`.
pub fn find_layout_dim(dims: &[LayoutDimDesc], col: i32, path: i32, kind: u8) -> i32 {
    for (i, d) in dims.iter().enumerate() {
        if d.col == col && d.path == path && d.kind == kind {
            return i as i32;
        }
    }
    -1
}

/// True when `col` is a plain (`path == 0`) layout dimension.
pub fn is_dim_col(dims: &[LayoutDimDesc], col: i32) -> bool {
    dims.iter().any(|d| d.col == col && d.path == 0)
}

/// Checks whether a candidate `ARR_FLAGS` layout dim path matches `(arr_key, fld)`.
pub fn arr_flag_path_matches(
    parent_path: Option<&str>,
    col_path: &str,
    arr_key: Option<&str>,
    fld: &str,
) -> bool {
    let pdot = parent_path.and_then(|p| p.find('.').map(|i| &p[i + 1..]));
    match arr_key {
        None => {
            if pdot.is_some() {
                return false;
            }
        }
        Some(ak) => {
            let Some(rest) = pdot else {
                return false;
            };
            if !rest.starts_with(ak) || &rest[ak.len()..] != "[]" {
                return false;
            }
        }
    }
    let leaf = col_path.rsplit('.').next().unwrap_or(col_path);
    leaf == fld
}

/// Kind of extracted dimension predicate for unified `compile_dim_filter` / `compile_dim_qual`.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
#[repr(u8)]
pub enum DimPredKind {
    NullTest = 0,
    BoolVar = 1,
    KeyExists = 2,
    ArrFlag = 3,
    CmpInt = 4,
    CmpStr = 5,
}

/// Compiled dim filter result for `sift_agg_scope_compile_dim_filter`.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct DimFilterCompileOut {
    pub fclause: i32,
    pub dim_bit: u32,
    pub need_str: Option<String>,
    pub tag: i32,
    pub dim: i32,
    pub neg: u8,
}

impl DimFilterCompileOut {
    fn new(tag: i32, dim: i32, neg: u8, fclause: i32, need_str: Option<String>) -> Self {
        Self {
            fclause,
            dim_bit: 1u32 << (dim as u32),
            need_str,
            tag,
            dim,
            neg,
        }
    }
}

/// Compiles a classified dim predicate for an aggregate `FILTER (WHERE ...)` clause.
pub fn compile_dim_filter_pred(
    kind: DimPredKind,
    dim: i32,
    neg: bool,
    ival: i64,
    str_val: Option<&str>,
) -> Option<DimFilterCompileOut> {
    if !(0..32).contains(&dim) {
        return None;
    }
    let n = u8::from(neg);
    match kind {
        DimPredKind::NullTest => Some(DimFilterCompileOut::new(
            FCLAUSE_DIM_NULL,
            dim,
            n,
            make_dim_fclause(FCLAUSE_DIM_NULL, dim, n, 0),
            None,
        )),
        DimPredKind::BoolVar => Some(DimFilterCompileOut::new(
            FCLAUSE_DIM_EQ_INT,
            dim,
            0,
            0,
            Some(if neg { "0" } else { "1" }.to_owned()),
        )),
        DimPredKind::KeyExists => Some(DimFilterCompileOut::new(
            FCLAUSE_DIM_KEY_EX,
            dim,
            n,
            make_dim_fclause(FCLAUSE_DIM_KEY_EX, dim, n, 0),
            None,
        )),
        DimPredKind::CmpInt => Some(DimFilterCompileOut::new(
            FCLAUSE_DIM_EQ_INT,
            dim,
            n,
            0,
            Some(ival.to_string()),
        )),
        DimPredKind::CmpStr => Some(DimFilterCompileOut::new(
            FCLAUSE_DIM_EQ_STR,
            dim,
            n,
            0,
            Some(str_val?.to_owned()),
        )),
        DimPredKind::ArrFlag => None,
    }
}

/// Compiled `ScopeDimFilter` fields for `sift_agg_scope_compile_dim_qual`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct DimQualCompileOut {
    pub dim: i32,
    pub op: u8,
    pub neg: u8,
    pub ival: i64,
    pub need_str: bool,
}

/// Compiles a classified dim predicate for a fact-level `WHERE` qual.
pub fn compile_dim_qual_pred(
    kind: DimPredKind,
    dim: i32,
    neg: bool,
    ival: i64,
    bit: i32,
) -> Option<DimQualCompileOut> {
    if !(0..32).contains(&dim) {
        return None;
    }
    let n = if neg { 1 } else { 0 };
    match kind {
        DimPredKind::NullTest => Some(DimQualCompileOut {
            dim,
            op: if neg {
                SDFLT_IS_NOT_NULL
            } else {
                SDFLT_IS_NULL
            },
            neg: 0,
            ival: 0,
            need_str: false,
        }),
        DimPredKind::BoolVar => Some(DimQualCompileOut {
            dim,
            op: SDFLT_EQ_INT,
            neg: 0,
            ival: if neg { 0 } else { 1 },
            need_str: false,
        }),
        DimPredKind::KeyExists => Some(DimQualCompileOut {
            dim,
            op: SDFLT_KEY_EXISTS,
            neg: n,
            ival: 1,
            need_str: false,
        }),
        DimPredKind::ArrFlag => {
            if !(0..63).contains(&bit) {
                return None;
            }
            Some(DimQualCompileOut {
                dim,
                op: SDFLT_ARR_FLAG_HAS,
                neg: n,
                ival: 1i64 << (bit as u32),
                need_str: false,
            })
        }
        DimPredKind::CmpInt => Some(DimQualCompileOut {
            dim,
            op: SDFLT_EQ_INT,
            neg: n,
            ival,
            need_str: false,
        }),
        DimPredKind::CmpStr => Some(DimQualCompileOut {
            dim,
            op: SDFLT_EQ_STR,
            neg: n,
            ival: 0,
            need_str: true,
        }),
    }
}

/// Flat descriptor of an aggregate call for `finalize_dims`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct DimAggCheck {
    pub kind: u32,
    pub attno: i32,
    pub fclause: i32,
}

/// Flat descriptor of one layout rollup (`SiftScopeLayoutRollup`).
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct LayoutRollupDesc {
    pub dim_mask: u32,
}

#[derive(Debug)]
pub struct FinalizeDimsArgs<'a0, 'a1> {
    pub dim_mask: u32,
    pub has_leaf: bool,
    pub by_month: bool,
    pub month_grain: u8,
    pub map_each: bool,
    pub map_has_cuts: bool,
    pub map_agg_mask: u32,
    pub bin_meas: [u64; 2],
    pub aggs: &'a0 [DimAggCheck],
    pub rollups: &'a1 [LayoutRollupDesc],
}
/// Finalizes scope dimension usage and selects a matching multi-dim rollup (`dim_compose.c::sift_agg_scope_finalize_dims`).
///
/// Returns `Some((has_dim_usage, use_rollup))` on success.
pub fn finalize_dims(
    FinalizeDimsArgs {
        dim_mask,
        has_leaf,
        by_month,
        month_grain,
        map_each,
        map_has_cuts,
        map_agg_mask,
        bin_meas,
        aggs,
        rollups,
    }: FinalizeDimsArgs<'_, '_>,
) -> Option<(bool, i32)> {
    let nb = dim_mask.count_ones();
    if nb == 0 {
        return Some((false, -1));
    }
    if has_leaf || (by_month && month_grain == GRAIN_DAY) {
        return None;
    }
    for (j, a) in aggs.iter().enumerate() {
        let is_map = j < 32 && ((map_agg_mask >> (j as u32)) & 1) != 0;
        let att_in_bin = a.attno >= 0
            && a.attno < 128
            && ((bin_meas[(a.attno as usize) >> 6] >> ((a.attno as u32) & 63)) & 1) != 0;
        let bin_ok =
            a.fclause >= 1 && a.fclause <= 63 && if is_map { map_has_cuts } else { att_in_bin };
        let dist_ok = is_map
            && map_each
            && a.kind == SAGG_COUNT_DISTINCT
            && a.fclause == FCLAUSE_DIST_NOTNULL;
        if a.fclause > 0
            && (a.fclause & (FCLAUSE_ARR_FLAG | FCLAUSE_DIM_TAG_MASK)) == 0
            && !dist_ok
            && !bin_ok
        {
            return None;
        }
    }
    if nb == 1 {
        return Some((true, -1));
    }
    for (r, rl) in rollups.iter().enumerate() {
        if (rl.dim_mask & dim_mask) == dim_mask {
            return Some((true, r as i32));
        }
    }
    None
}

/// Checks row budget for small-dim join composition (`dim_compose.c::sift_agg_scope_add_dim_rel`).
#[inline]
pub fn dim_rel_budget_ok(drel_rows: f64, pairs_rows: f64, fact_rows: f64) -> bool {
    let scoped = pairs_rows.min(fact_rows);
    drel_rows.min(scoped) <= DIM_JOIN_PLAN_ROWS
}

/// Header fields for `sift_agg_scope_dim_pack` / `sift_agg_scope_dim_unpack`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct DimPackHdr {
    pub group_dim: i32,
    pub group_dim_type: u32,
    pub use_rollup: i32,
    pub ndim_filters: i32,
    pub ndim_joins: i32,
    pub dim_mask: u32,
    pub has_dim_usage: bool,
    pub ngroup_dims: i32,
    pub ngroup_key_dims: i32,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct DimFilterPack {
    pub dim: i32,
    pub op: u8,
    pub neg: u8,
    pub str_idx: i32,
    pub ival: i64,
    pub funcid: u32,
    pub collid: u32,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct DimGroupPack {
    pub dim: i32,
    pub ty: u32,
    pub coll: u32,
    pub join: i32,
    pub attr: i32,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct DimJoinPack {
    pub dim: i32,
    pub nout: i32,
    pub nfilters: i32,
    pub left: bool,
    pub check_dup: bool,
}

/// Packs scope dimension metadata into the exact integer list wire format of `sift_agg_scope_dim_pack`.
pub fn pack_dims(
    hdr: &DimPackHdr,
    filters: &[DimFilterPack],
    groups: &[DimGroupPack],
    joins: &[DimJoinPack],
) -> Vec<i32> {
    let mut out = Vec::with_capacity(9 + filters.len() * 8 + groups.len() * 5 + joins.len() * 5);
    out.extend_from_slice(&[
        hdr.group_dim,
        hdr.group_dim_type as i32,
        hdr.use_rollup,
        filters.len() as i32,
        joins.len() as i32,
        hdr.dim_mask as i32,
        i32::from(hdr.has_dim_usage),
        groups.len() as i32,
        hdr.ngroup_key_dims,
    ]);
    for f in filters {
        let u = f.ival as u64;
        out.extend_from_slice(&[
            f.dim,
            i32::from(f.op),
            i32::from(f.neg),
            f.str_idx,
            (u & 0xFFFF_FFFF) as u32 as i32,
            (u >> 32) as u32 as i32,
            f.funcid as i32,
            f.collid as i32,
        ]);
    }
    for g in groups {
        out.extend_from_slice(&[g.dim, g.ty as i32, g.coll as i32, g.join, g.attr]);
    }
    for j in joins {
        out.extend_from_slice(&[
            j.dim,
            j.nout,
            j.nfilters,
            i32::from(j.left),
            i32::from(j.check_dup),
        ]);
    }
    out
}

/// Unpacked dim pack bundle `(hdr, filters, groups, joins)`.
pub(crate) type UnpackedDims = (
    DimPackHdr,
    Vec<DimFilterPack>,
    Vec<DimGroupPack>,
    Vec<DimJoinPack>,
);

/// Unpacks and validates the integer wire format of `sift_agg_scope_dim_unpack`.
pub fn unpack_dims(ints: &[i32]) -> Option<UnpackedDims> {
    if ints.len() < 9 {
        return None;
    }
    let nf = ints[3];
    let nj = ints[4];
    let ng = ints[7];
    if nf < 0 || nj < 0 || ng < 0 {
        return None;
    }
    let expected = 9i64 + i64::from(nf) * 8 + i64::from(ng) * 5 + i64::from(nj) * 5;
    if expected != ints.len() as i64 {
        return None;
    }
    let hdr = DimPackHdr {
        group_dim: ints[0],
        group_dim_type: ints[1] as u32,
        use_rollup: ints[2],
        ndim_filters: nf,
        ndim_joins: nj,
        dim_mask: ints[5] as u32,
        has_dim_usage: ints[6] != 0,
        ngroup_dims: ng,
        ngroup_key_dims: ints[8],
    };
    let mut at = 9usize;
    let mut filters = Vec::with_capacity(nf as usize);
    for _ in 0..nf {
        let lo = ints[at + 4] as u32 as u64;
        let hi = ints[at + 5] as u32 as u64;
        filters.push(DimFilterPack {
            dim: ints[at],
            op: ints[at + 1] as u8,
            neg: ints[at + 2] as u8,
            str_idx: ints[at + 3],
            ival: ((hi << 32) | lo) as i64,
            funcid: ints[at + 6] as u32,
            collid: ints[at + 7] as u32,
        });
        at += 8;
    }
    let mut groups = Vec::with_capacity(ng as usize);
    for _ in 0..ng {
        groups.push(DimGroupPack {
            dim: ints[at],
            ty: ints[at + 1] as u32,
            coll: ints[at + 2] as u32,
            join: ints[at + 3],
            attr: ints[at + 4],
        });
        at += 5;
    }
    let mut joins = Vec::with_capacity(nj as usize);
    for _ in 0..nj {
        joins.push(DimJoinPack {
            dim: ints[at],
            nout: ints[at + 1],
            nfilters: ints[at + 2],
            left: ints[at + 3] != 0,
            check_dup: ints[at + 4] != 0,
        });
        at += 5;
    }
    Some((hdr, filters, groups, joins))
}
