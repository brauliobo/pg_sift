//! C-ABI FFI exports for Format 2 sorted projections (`src/col/f2/agg/proj/{in_seek,pred,proj,seek}.h`)
//! and partition leading-key range decoding (`src/col/f2/agg/lead.c`), replacing:
//! - `src/col/f2/agg/proj/in_seek.c`
//! - `src/col/f2/agg/proj/pred.c`
//! - `src/col/f2/agg/proj/proj.c`
//! - `src/col/f2/agg/proj/seek.c`
//! - `src/col/f2/agg/lead.c`
//!
//! Backed by `sift_f2_agg::proj` and `sift_vec::float_ord::f8_cmp`.

use core::ffi::{c_char, c_int, c_void};
use core::slice;
pub(crate) use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR};
#[cfg(feature = "host-pg")]
pub(crate) use sift_abi::format::SIFT_KEY_DESC;
pub(crate) use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_KEY_ORDER_MAX};

use sift_abi::SIFT_RS_BLCKSZ;
use sift_f2_agg::proj::ProjPredOp;

pub(crate) const SIFT_PROJ_MAX_COLS: usize = 32;
pub(crate) const SIFT_PROJ_LAYOUT_MAX: usize = 4 * SIFT_PROJ_MAX_COLS + 2;
pub(crate) const SIFT_KEY_COLS_MAX: usize = 8;
pub(crate) const SIFT_KEY_BYTES_MAX: u8 = 40;
pub(crate) const SIFT_CHINT_UUID: u8 = 3;
pub(crate) const SIFT_CHINT_ASTEXT: u8 = 0x80;

pub(crate) const SPO_LT: u8 = 0;
pub(crate) const SPO_LE: u8 = 1;
pub(crate) const SPO_EQ: u8 = 2;
pub(crate) const SPO_GE: u8 = 3;
pub(crate) const SPO_GT: u8 = 4;
pub(crate) const SPO_IN: u8 = 6;
pub(crate) const SPO_IS_NULL: u8 = 7;
pub(crate) const SPO_IS_NOT_NULL: u8 = 8;

pub(crate) const SRV_TAKE: u32 = 0;
pub(crate) const SRV_SKIP: u32 = 1;
pub(crate) const SRV_END: u32 = 2;

pub(crate) const SIFT_KK_INT8: u8 = 4;
pub(crate) const SIFT_KK_FLOAT8: u8 = 6;
pub(crate) const SIFT_KK_UUID: u8 = 7;
pub(crate) const SIFT_KK_TEXT: u8 = 9;

pub(crate) const SIFT_KOP_EQ: u8 = 1;
pub(crate) const SIFT_KOP_LT: u8 = 2;
pub(crate) const SIFT_KOP_LE: u8 = 3;
pub(crate) const SIFT_KOP_GT: u8 = 4;
pub(crate) const SIFT_KOP_GE: u8 = 5;
pub(crate) const SIFT_KOP_IN: u8 = 7;

pub(crate) const SPS_BASE: u8 = 0;
pub(crate) const SPW_COUNT: usize = 6;

/// C-ABI mirror of `SiftCell` (`src/col/f2/rowbuf/rowbuf.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCell {
    pub isnull: bool,
    pub tag: u8,
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
    pub slen: u32,
    pub xp: *const c_char,
    pub xplen: u32,
}

/// C-ABI mirror of `SiftProjConst` (`src/col/f2/agg/proj/pred.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjConst {
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
    pub len: u32,
}

/// C-ABI mirror of `SiftProjPred` (`src/col/f2/agg/proj/pred.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjPred {
    pub leaf: i16,
    pub op: u8,
    pub kind: u32,
    pub nvals: c_int,
    pub vals: *const CSiftProjConst,
}

/// C-ABI mirror of `SiftProjKey` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftProjKey {
    pub leaf: i16,
    pub desc: bool,
    pub nulls_first: bool,
    pub notnull: bool,
}

/// C-ABI mirror of `SiftProjSpec` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjSpec {
    pub nkeys: c_int,
    pub key: [CSiftProjKey; SIFT_PROJ_MAX_COLS],
    pub all_columns: bool,
    pub ninclude: c_int,
    pub include: [i16; SIFT_PROJ_MAX_COLS],
}

/// C-ABI mirror of `SiftProjColumn` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjColumn {
    pub name: *const c_char,
    pub kind: u32,
    pub scale: u8,
    pub numeric: bool,
    pub boolean: bool,
    pub usable: bool,
}

/// C-ABI mirror of `SiftProjColumns` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjColumns {
    pub n: c_int,
    pub col: *const CSiftProjColumn,
}

/// C-ABI mirror of `SiftAggProjPred` (`src/col/f2/agg/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggProjPred {
    pub leaf: i16,
    pub op: u8,
    pub nvals: c_int,
    pub sel: f64,
}

/// C-ABI mirror of `SiftAggProjQuery` (`src/col/f2/agg/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggProjQuery {
    pub npred: c_int,
    pub pred: [CSiftAggProjPred; SIFT_PROJ_MAX_COLS],
    pub norder: c_int,
    pub order: [CSiftProjKey; SIFT_PROJ_MAX_COLS],
    pub limit: i64,
    pub nread: c_int,
    pub read: [i16; SIFT_PROJ_MAX_COLS * 2],
}

/// C-ABI mirror of `SiftAggProjCost` (`src/col/f2/agg/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggProjCost {
    pub seq_page: f64,
    pub random_page: f64,
    pub cpu_tuple: f64,
    pub cpu_operator: f64,
    pub cpu_index_tuple: f64,
}

/// C-ABI mirror of `SiftProjLink` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjLink {
    pub src_gen: u64,
    pub proj_gen: u64,
    pub src_dv_gen: u64,
    pub src_ndead: u32,
    pub flags: u32,
}

/// C-ABI mirror of `SiftPartDesc` (`src/core/f2/manifest/manifest.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartDesc {
    pub part_gen: u64,
    pub level: u8,
    pub ext_flags: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub dv_blk: u32,
    pub dv_nblocks: u32,
    pub dv_gen: u64,
    pub min_xid: u64,
    pub max_xid: u64,
    pub dv_max_xid: u64,
    pub nrows: u64,
    pub ndead: u64,
    pub nbytes: u64,
    pub key_lo: [u8; SIFT_BOUND_BYTES],
    pub key_hi: [u8; SIFT_BOUND_BYTES],
    pub time_min: [i64; 2],
    pub time_max: [i64; 2],
    pub tid_min: u64,
    pub tid_max: u64,
    pub col_delta_blk: u32,
    pub col_delta_nblocks: u32,
    pub col_delta_gen: u64,
    pub ngranules: u32,
    pub section_flags: u32,
    pub dv_nrows: u64,
    pub dv_time_min: i64,
    pub dv_time_max: i64,
    pub variant_exact_mask: u64,
    pub member_min: i64,
    pub member_max: i64,
    pub member_bloom: [u64; 4],
}

/// C-ABI mirror of `SiftProjParts` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjParts {
    pub parts: *mut CSiftPartDesc,
    pub nparts: c_int,
    pub links: *mut CSiftProjLink,
    pub nlinks: c_int,
}

/// C-ABI mirror of `SiftProjPartServe` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjPartServe {
    pub serve: u8,
    pub why: u8,
    pub proj_gen: u64,
}

/// C-ABI mirror of `SiftAggProjCand` (`src/col/f2/agg/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggProjCand {
    pub spec: *const CSiftProjSpec,
    pub parts: *const CSiftProjParts,
    pub serve: *const CSiftProjPartServe,
}

/// C-ABI mirror of `SiftAggProjInput` (`src/col/f2/agg/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggProjInput {
    pub q: *const CSiftAggProjQuery,
    pub cost: CSiftAggProjCost,
    pub base_order: *const CSiftProjSpec,
    pub base: *const CSiftPartDesc,
    pub nbase: c_int,
    pub ncols: c_int,
    pub ncand: c_int,
    pub cand: *const CSiftAggProjCand,
}

/// C-ABI mirror of `SiftAggProjChoice` (`src/col/f2/agg/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggProjChoice {
    pub cand: c_int,
    pub cost: f64,
    pub base_cost: f64,
    pub served: c_int,
    pub fallback: [c_int; SPW_COUNT],
}

/// C-ABI mirror of `SiftAggSortUse` (`src/col/f2/agg/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggSortUse {
    pub prefix: c_int,
    pub prefix_sel: f64,
    pub order: bool,
    pub backward: bool,
    pub in_merge: bool,
    pub in_key_idx: c_int,
}

/// C-ABI mirror of `SiftKeyCol` (`src/col/f2/key/enc.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftKeyCol {
    pub kind: u8,
    pub flags: u8,
}

/// C-ABI mirror of `SiftKeySpec` (`src/col/f2/key/enc.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftKeySpec {
    pub ncols: u8,
    pub key_bytes: u8,
    pub cols: [CSiftKeyCol; SIFT_KEY_COLS_MAX],
}

/// C-ABI mirror of `SiftKeyVal` (`src/col/f2/key/enc.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyVal {
    pub isnull: bool,
    pub i: i64,
    pub f: f64,
    pub p: *const u8,
    pub len: u32,
}

/// C-ABI mirror of `SiftKeyPred` (`src/col/f2/key/plan.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftKeyPred {
    pub col: u8,
    pub op: u8,
    pub nan: bool,
    pub nvals: c_int,
    pub vals: *const CSiftKeyVal,
}

/// C-ABI mirror of `SiftPartSpec` (`src/col/f2/rowbuf/rowbuf.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartSpec {
    pub ncols: c_int,
    pub kinds: *const u32,
    pub nsort: c_int,
    pub sort_cols: *const u16,
    pub sort_flags: [u8; SIFT_KEY_ORDER_MAX],
    pub sort_without_tid: bool,
    pub preagg: bool,
    pub preagg_decl: *const c_void,
    pub hints: *const u8,
    pub scales: *const u8,
    pub key_leaf: *const bool,
    pub map_key: *const bool,
    pub time_col: c_int,
    pub time_cols: [c_int; 2],
    pub compress_alg: c_int,
    pub parent: *const i16,
    pub kll: *const c_void,
    pub skip_decl: *const u8,
    pub col_ids: *const c_void,
    pub ncol_ids: c_int,
    pub defaults: *const c_void,
    pub defaults_len: u64,
    pub defaults_stamp: u32,
    pub r#gen: u64,
}

/// C-ABI mirror of `SiftProjLayoutCol` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjLayoutCol {
    pub role: u8,
    pub kind: u32,
    pub leaf: i16,
}

/// C-ABI mirror of `SiftProjPartSpec` (`src/col/f2/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftProjPartSpec {
    pub spec: CSiftPartSpec,
    pub nlay: c_int,
    pub lay: [CSiftProjLayoutCol; SIFT_PROJ_LAYOUT_MAX],
    pub kinds: [u32; SIFT_PROJ_LAYOUT_MAX],
    pub hints: [u8; SIFT_PROJ_LAYOUT_MAX],
    pub scales: [u8; SIFT_PROJ_LAYOUT_MAX],
    pub sort: [u16; SIFT_KEY_ORDER_MAX],
}

const _: () = {
    assert!(core::mem::size_of::<CSiftPartSpec>() == 176);
    assert!(core::mem::size_of::<CSiftProjPartSpec>() == 2536);
    assert!(core::mem::offset_of!(CSiftProjPartSpec, nlay) == 176);
    assert!(core::mem::offset_of!(CSiftProjPartSpec, kinds) == 1740);
    assert!(core::mem::offset_of!(CSiftProjPartSpec, hints) == 2260);
    assert!(core::mem::size_of::<CSiftPartDesc>() == 312);
    assert!(core::mem::size_of::<CSiftProjSpec>() == 268);
    assert!(core::mem::size_of::<CSiftProjColumn>() == 16);
    assert!(core::mem::size_of::<CSiftProjPred>() == 24);
    assert!(core::mem::size_of::<CSiftProjConst>() == 32);
    assert!(core::mem::size_of::<CSiftCell>() == 56);
    assert!(core::mem::size_of::<CSiftKeySpec>() == 18);
    assert!(core::mem::size_of::<CSiftKeyPred>() == 16);
    assert!(core::mem::size_of::<CSiftKeyVal>() == 40);
    assert!(core::mem::size_of::<CSiftAggProjQuery>() == 864);
    assert!(core::mem::size_of::<CSiftAggProjInput>() == 88);
    assert!(core::mem::size_of::<CSiftAggProjChoice>() == 56);
    assert!(core::mem::size_of::<CSiftAggSortUse>() == 24);
};

// ============================================================================
// 3. `proj.c` (`src/col/f2/agg/proj/proj.h`)
// ============================================================================

#[inline]
pub(crate) const fn same_order(a: CSiftProjKey, b: CSiftProjKey, backward: bool) -> bool {
    a.leaf == b.leaf
        && a.desc == (b.desc != backward)
        && (a.notnull || a.nulls_first == (b.nulls_first != backward))
}

fn matches_order(
    order: &CSiftProjSpec,
    q: &CSiftAggProjQuery,
    eqs: usize,
    in_key_idx: c_int,
    backward: bool,
) -> (bool, bool) {
    let mut j = 0usize;
    let mut includes_in = false;
    let nkeys = order.nkeys.clamp(0, SIFT_PROJ_MAX_COLS as c_int) as usize;
    let norder = q.norder.clamp(0, SIFT_PROJ_MAX_COLS as c_int) as usize;
    for i in 0..norder {
        while j < eqs && q.order[i].leaf != order.key[j].leaf {
            j += 1;
        }
        if j >= nkeys || !same_order(q.order[i], order.key[j], backward) {
            return (false, includes_in);
        }
        if j as c_int == in_key_idx {
            includes_in = true;
        }
        j += 1;
    }
    (norder > 0, includes_in)
}

/// Computes leading predicate prefix & `ORDER BY` alignment (`sift_agg_sort_use`).
///
/// # Safety
/// `order` and `q` must be valid readable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_sort_use(
    order: *const CSiftProjSpec,
    q: *const CSiftAggProjQuery,
) -> CSiftAggSortUse {
    let mut out = CSiftAggSortUse {
        prefix: 0,
        prefix_sel: 1.0,
        order: false,
        backward: false,
        in_merge: false,
        in_key_idx: 0,
    };
    if order.is_null() || q.is_null() {
        return out;
    }
    // SAFETY: caller guarantees valid pointers.
    let ord = unsafe { &*order };
    // SAFETY: caller guarantees valid pointer.
    let qr = unsafe { &*q };
    let nkeys = ord.nkeys.clamp(0, SIFT_PROJ_MAX_COLS as c_int) as usize;
    let npred = qr.npred.clamp(0, SIFT_PROJ_MAX_COLS as c_int) as usize;

    let mut eqs = 0usize;
    let mut ranged = false;
    for k in 0..nkeys {
        if ranged {
            break;
        }
        let mut hit: Option<&CSiftAggProjPred> = None;
        for p in &qr.pred[..npred] {
            if p.leaf == ord.key[k].leaf
                && (p.op == ProjPredOp::Eq as u8
                    || p.op == ProjPredOp::Range as u8
                    || p.op == ProjPredOp::In as u8)
            {
                hit = Some(p);
                break;
            }
        }
        let Some(p) = hit else {
            break;
        };
        out.prefix += 1;
        out.prefix_sel *= p.sel;
        if p.op == ProjPredOp::Eq as u8 && eqs == k {
            eqs += 1;
        } else if p.op == ProjPredOp::In as u8 && eqs == k && !out.in_merge && p.nvals > 0 {
            eqs += 1;
            out.in_merge = true;
            out.in_key_idx = k as c_int;
        } else {
            ranged = true;
        }
    }
    let (fwd, mut order_includes_in) = matches_order(ord, qr, eqs, out.in_key_idx, false);
    out.order = fwd;
    if !out.order && qr.norder > 0 {
        let (bwd, inc_in) = matches_order(ord, qr, eqs, out.in_key_idx, true);
        out.order = bwd;
        out.backward = bwd;
        order_includes_in = inc_in;
    }
    out.in_merge = out.in_merge && out.order && !order_includes_in;
    out
}

unsafe fn proj_match_sort(
    p: &CSiftProjSpec,
    cols: &CSiftProjColumns,
    q: &CSiftAggProjQuery,
) -> Option<CSiftAggSortUse> {
    let nread = q.nread.clamp(0, (SIFT_PROJ_MAX_COLS * 2) as c_int) as usize;
    let nkeys = p.nkeys.clamp(0, SIFT_PROJ_MAX_COLS as c_int) as usize;
    let ninc = p.ninclude.clamp(0, SIFT_PROJ_MAX_COLS as c_int) as usize;
    for &leaf in &q.read[..nread] {
        let mut kept = p.all_columns
            && leaf >= 0
            && c_int::from(leaf) < cols.n
            && !cols.col.is_null()
            // SAFETY: `leaf < cols.n` within `cols.col`.
            && unsafe { (*cols.col.add(leaf as usize)).usable };
        for k in 0..nkeys {
            kept |= p.key[k].leaf == leaf;
        }
        for k in 0..ninc {
            kept |= p.include[k] == leaf;
        }
        if !kept {
            return None;
        }
    }
    // SAFETY: `p` and `q` are valid references.
    let use_info = unsafe { sift_agg_sort_use(p, q) };
    if use_info.prefix > 0 || use_info.order {
        Some(use_info)
    } else {
        None
    }
}

/// Picks the best sort projection among `spec[0..n]` (`sift_agg_proj_pick_sort`).
///
/// # Safety
/// `spec` must hold `n` valid `CSiftProjSpec` pointers; `cols` and `q` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_pick_sort(
    spec: *const *const CSiftProjSpec,
    n: c_int,
    cols: *const CSiftProjColumns,
    q: *const CSiftAggProjQuery,
) -> c_int {
    if spec.is_null() || cols.is_null() || q.is_null() || n <= 0 {
        return -1;
    }
    // SAFETY: caller guarantees valid pointers.
    let cols_ref = unsafe { &*cols };
    // SAFETY: caller guarantees valid pointer.
    let q_ref = unsafe { &*q };
    let mut best: c_int = -1;
    let mut best_use = CSiftAggSortUse::default();
    for i in 0..n as usize {
        // SAFETY: `i < n` within `spec`.
        let sp = unsafe { *spec.add(i) };
        if sp.is_null() {
            continue;
        }
        // SAFETY: `sp` is a valid `CSiftProjSpec`.
        let Some(use_info) = (unsafe { proj_match_sort(&*sp, cols_ref, q_ref) }) else {
            continue;
        };
        if q_ref.norder > 0 && !use_info.order {
            continue;
        }
        if best < 0
            || (use_info.order && !best_use.order)
            || (use_info.order == best_use.order && use_info.prefix > best_use.prefix)
        {
            best = i as c_int;
            best_use = use_info;
        }
    }
    best
}

#[derive(Copy, Clone, Default)]
struct StreamCostIn {
    rows: f64,
    bytes: f64,
    col_frac: f64,
    prune: f64,
    order_ok: bool,
    width: c_int,
}

fn overall_sel(q: &CSiftAggProjQuery) -> f64 {
    let npred = q.npred.clamp(0, SIFT_PROJ_MAX_COLS as c_int) as usize;
    let mut sel = 1.0f64;
    for p in &q.pred[..npred] {
        sel *= p.sel;
    }
    sel
}

fn stream_cost(input: &CSiftAggProjInput, q: &CSiftAggProjQuery, s: &StreamCostIn) -> f64 {
    let c = &input.cost;
    let sel_in = (overall_sel(q) / s.prune.max(1e-9)).min(1.0);
    let mut scanned = s.rows * s.prune;
    if q.limit >= 0 && s.order_ok {
        scanned = scanned.min(((q.limit as f64) / sel_in.max(1e-9)).max(1.0));
    }
    let out = scanned * sel_in;
    let row_share = if s.rows > 0.0 { scanned / s.rows } else { 0.0 };
    let mut cost = c.seq_page * (s.bytes * s.col_frac * row_share / (SIFT_RS_BLCKSZ as f64))
        + c.cpu_tuple * scanned
        + c.cpu_operator * scanned * f64::from(s.width + 1);
    if q.norder > 0 && !s.order_ok {
        let sort_term = if q.limit >= 0 {
            out * ((q.limit as f64) + 2.0).log2()
        } else {
            2.0 * out * (out + 2.0).log2()
        };
        cost += c.cpu_operator * sort_term;
    }
    cost
}

fn find_proj_part(parts: &[CSiftPartDesc], part_gen: u64) -> Option<&CSiftPartDesc> {
    parts
        .binary_search_by_key(&part_gen, |p| p.part_gen)
        .ok()
        .map(|i| &parts[i])
}

fn first_proj_link(links: &[CSiftProjLink], src_gen: u64) -> Option<usize> {
    let idx = links.partition_point(|l| l.src_gen < src_gen);
    if idx < links.len() && links[idx].src_gen == src_gen {
        Some(idx)
    } else {
        None
    }
}

fn base_cost(
    input: &CSiftAggProjInput,
    q: &CSiftAggProjQuery,
    base: &[CSiftPartDesc],
    serve: Option<&[CSiftProjPartServe]>,
    use_info: &CSiftAggSortUse,
) -> (f64, f64) {
    let mut s = StreamCostIn {
        rows: 0.0,
        bytes: 0.0,
        col_frac: (f64::from(q.nread.max(1)) / f64::from(input.ncols.max(1))).min(1.0),
        prune: if input.base_order.is_null() {
            1.0
        } else {
            use_info.prefix_sel
        },
        order_ok: use_info.order,
        width: q.npred,
    };
    for (i, d) in base.iter().enumerate() {
        let take = serve.is_none_or(|sv| sv[i].serve == SPS_BASE);
        if take {
            s.rows += d.nrows.saturating_sub(d.ndead) as f64;
            s.bytes += d.nbytes as f64;
        }
    }
    (stream_cost(input, q, &s), s.rows)
}

unsafe fn sort_cost(
    input: &CSiftAggProjInput,
    q: &CSiftAggProjQuery,
    base: &[CSiftPartDesc],
    c: &CSiftAggProjCand,
    use_info: &CSiftAggSortUse,
    base_use: &CSiftAggSortUse,
) -> (f64, c_int) {
    if c.spec.is_null() || c.parts.is_null() || c.serve.is_null() {
        return (f64::INFINITY, 0);
    }
    // SAFETY: caller guarantees valid candidate pointers.
    let spec = unsafe { &*c.spec };
    // SAFETY: caller guarantees valid `c.parts`.
    let parts_hdr = unsafe { &*c.parts };
    let nparts = parts_hdr.nparts.max(0) as usize;
    let nlinks = parts_hdr.nlinks.max(0) as usize;
    // SAFETY: `parts_hdr.parts` holds `nparts` entries.
    let parts = unsafe { crate::guard::opt_slice(parts_hdr.parts, nparts) };
    // SAFETY: `parts_hdr.links` holds `nlinks` entries.
    let links = unsafe { crate::guard::opt_slice(parts_hdr.links, nlinks) };
    // SAFETY: `c.serve` holds `base.len()` entries.
    let serve = unsafe { slice::from_raw_parts(c.serve, base.len()) };

    let denom_cols = if spec.all_columns {
        input.ncols
    } else {
        spec.nkeys + spec.ninclude
    };
    let cfrac = (f64::from(q.nread.max(1)) / f64::from(denom_cols.max(1))).min(1.0);
    let mut cost = 0.0f64;
    let mut served_rows = 0.0f64;
    let mut served: c_int = 0;

    for (i, bd) in base.iter().enumerate() {
        if serve[i].serve == SPS_BASE {
            continue;
        }
        if let Some(mut li) = first_proj_link(links, bd.part_gen) {
            while li < links.len() && links[li].src_gen == bd.part_gen {
                if let Some(pp) = find_proj_part(parts, links[li].proj_gen) {
                    let s = StreamCostIn {
                        rows: pp.nrows as f64,
                        bytes: pp.nbytes as f64,
                        col_frac: cfrac,
                        prune: use_info.prefix_sel,
                        order_ok: use_info.order,
                        width: q.npred,
                    };
                    cost += stream_cost(input, q, &s);
                    served_rows += s.rows * s.prune;
                }
                li += 1;
            }
        }
        served += 1;
    }
    let (bc, base_rows) = base_cost(input, q, base, Some(serve), base_use);
    cost += bc;
    if base_rows > 0.0 && served_rows > 0.0 && q.norder > 0 {
        cost += input.cost.cpu_operator * (served_rows + base_rows * overall_sel(q));
    }
    (cost, served)
}

/// Chooses the lowest-cost source among the base relation and projection candidates
/// (`sift_agg_proj_choose`).
///
/// # Safety
/// `input` and `cols` and their referenced arrays must be valid.
pub unsafe extern "C" fn sift_agg_proj_choose(
    input: *const CSiftAggProjInput,
    cols: *const CSiftProjColumns,
) -> CSiftAggProjChoice {
    let mut ch = CSiftAggProjChoice {
        cand: -1,
        ..CSiftAggProjChoice::default()
    };
    if input.is_null() || cols.is_null() {
        return ch;
    }
    // SAFETY: caller guarantees valid pointers.
    let inp = unsafe { &*input };
    if inp.q.is_null() {
        return ch;
    }
    // SAFETY: `inp.q` is non-null and valid.
    let q = unsafe { &*inp.q };
    // SAFETY: `cols` is valid.
    let cols_ref = unsafe { &*cols };
    let nbase = inp.nbase.max(0) as usize;
    let base = if nbase == 0 || inp.base.is_null() {
        &[][..]
    } else {
        // SAFETY: `inp.base` holds `nbase` valid `CSiftPartDesc`s.
        unsafe { slice::from_raw_parts(inp.base, nbase) }
    };

    let mut base_use = if inp.base_order.is_null() {
        CSiftAggSortUse {
            prefix_sel: 1.0,
            ..CSiftAggSortUse::default()
        }
    } else {
        // SAFETY: `inp.base_order` and `inp.q` are valid pointers.
        unsafe { sift_agg_sort_use(inp.base_order, inp.q) }
    };
    base_use.order = base_use.order && !base_use.in_merge && !base_use.backward && inp.nbase <= 1;

    let (bc, _) = base_cost(inp, q, base, None, &base_use);
    ch.base_cost = bc;
    let mut best = bc;
    ch.cost = best;

    let ncand = inp.ncand.max(0) as usize;
    let cands = if ncand == 0 || inp.cand.is_null() {
        &[][..]
    } else {
        // SAFETY: `inp.cand` holds `ncand` valid candidates.
        unsafe { slice::from_raw_parts(inp.cand, ncand) }
    };
    for (k, c) in cands.iter().enumerate() {
        if c.spec.is_null() {
            continue;
        }
        // SAFETY: `c.spec` is valid.
        let Some(use_info) = (unsafe { proj_match_sort(&*c.spec, cols_ref, q) }) else {
            continue;
        };
        // SAFETY: candidate arrays are valid.
        let (cost, served) = unsafe { sort_cost(inp, q, base, c, &use_info, &base_use) };
        if served > 0 && cost < best {
            best = cost;
            ch.cand = k as c_int;
            ch.cost = cost;
            ch.served = served;
        }
    }
    if ch.cand >= 0 {
        let c = &cands[ch.cand as usize];
        if !c.serve.is_null() {
            // SAFETY: `c.serve` holds `nbase` entries.
            let sv = unsafe { slice::from_raw_parts(c.serve, nbase) };
            for item in sv {
                if item.serve == SPS_BASE && usize::from(item.why) < SPW_COUNT {
                    ch.fallback[usize::from(item.why)] += 1;
                }
            }
        }
    }
    ch
}
