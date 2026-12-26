//! Direct C-ABI exports and thin bridges for `src/agg/unnest/{month_shift,cells,recordset,
//! exists_lookup,array_test,test_dim,pairs_host}.c`, `src/agg/topn/{node,tbl_src}.c`,
//! and `src/agg/par/{node_pg,exec_pg_ext}.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_agg_exec::agg_tail`.

use crate::agg::exec::consts::SIFT_AGG_MAX_DERIVE;
use crate::agg::exec::par::wordsink::SAGG_SRC_ATTR;
use crate::agg2_planner_ffi::star_abi::SIFT_STAR_MAX_PAY;
use crate::agg2_planner_ffi::star_abi::SSC_INT;
use crate::agg2_planner_ffi::star_intersect::SAGG_SRC_ELEM;
use crate::r3_ajsp_ffi::unnest_pairs::{sift_rs_un_bs_set_all, sift_rs_un_gather_dict_strview};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::agg::SVEC_DICT32;
use sift_abi::agg::SVEC_STRVIEW;

use sift_agg_exec::agg_tail::{
    array_elem_type_ok, cells_f2_classify_key, exists_types_compatible, filter_dist_only_notnull,
    is_plain_date_col, par_groups_est_split, rdim_iv_pay_ok, recfn_col_vec_type,
    recfn_value_cast_fn, test_dim_rcol_attr_ok, topn_partition_payload, topn_tournament_rows,
    two_key_input_dim_ok,
};

use crate::agg::exec::abi::spec::{
    CSiftAggExt, CSiftAggScanStats, CSiftAggSpec, CSiftAggXElem, SIFT_STAR_MAX_DIMS,
};
use crate::agg::exec::abi::vec::CSiftVec;
use crate::agg::exec::common::agg_class_of_oid;
use crate::agg::exec::common::opt_slice;
use crate::agg::exec::scan::gather::sift_vec_gather;
use crate::agg::exec::scan::stats::CSiftAggParWorkerStats;
use crate::agg::exec::unnest::leaf::CPgInterval;
use crate::agg::exec::unnest::plan::{CSiftUnDeriveIns, CSiftUnEmit, sift_agg_elem_late};
use crate::agg::exec::vexpr::expr_str::CSiftAggCol;
use crate::agg2_planner_ffi::star_abi::CSiftStarDim;

pub(crate) use crate::abi::consts::SVD_PG_EXPR;
use crate::agg::exec::consts::SIFT_AGG_XFLAG_VATT;
use crate::agg::exec::consts::SIFT_AGG_XTESTS;
use crate::agg::exec::consts::SIFT_TOURN_MAX_K;

/// Prefix of `SiftAggPgExpr` (`src/agg/expr/pg.h`) through `nin` (offset 64).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftAggPgExprHead {
    pub cx: *mut c_void,
    pub result_cx: *mut c_void,
    pub restype: u32,
    pub res_of: u32,
    pub res_native: bool,
    pub eval_typlen: i16,
    pub eval_byval: bool,
    pub res_typlen: i16,
    pub res_typbyval: bool,
    pub state: *mut c_void,
    pub econtext: *mut c_void,
    pub slot: *mut c_void,
    pub nin: c_int,
}

/// Mirror of `SiftUnArith` (`src/agg/unnest/pairs.h`, `SIFT_AGG_MAX_CASE + 1 == 5`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftUnArithHdr {
    pub nin: c_int,
    pub r#in: [c_int; 5],
    pub f64_flags: [bool; 5],
}

#[inline]
unsafe fn star_pay_null(d: &CSiftStarDim, pay: usize, row: usize) -> bool {
    // SAFETY: caller ensures `pay` and `row` are in bounds for `d`.
    unsafe {
        if d.dense {
            ((*d.dnull[pay].add(row >> 6) >> (row & 63)) & 1) != 0
        } else {
            *d.null[d.shape.nkeys as usize + pay].add(row) != 0
        }
    }
}

#[inline]
unsafe fn star_pay_bits(d: &CSiftStarDim, pay: usize, row: usize) -> u64 {
    // SAFETY: caller ensures `pay` and `row` are in bounds for `d`.
    unsafe {
        if !d.dense {
            return *d.col[d.shape.nkeys as usize + pay].add(row);
        }
        let width = if d.shape.pcls[pay] == SSC_INT && d.shape.pwidth[pay] != 0 {
            d.shape.pwidth[pay]
        } else {
            8
        };
        let p = d.dpay[pay];
        match width {
            1 => (*p.cast::<i8>().add(row)) as i64 as u64,
            2 => (*p.cast::<i16>().add(row)) as i64 as u64,
            4 => (*p.cast::<i32>().add(row)) as i64 as u64,
            _ => *p.cast::<u64>().add(row),
        }
    }
}

/* ---- 1. Direct C-ABI exports for month_shift.c & pairs_host.c (0 C lines!) ---- */

/// Direct C-ABI export of `sift_agg_ldim_keys_unique` (`src/agg/unnest/cells_int.h`).
///
/// # Safety
/// `dim` must point to a valid `SiftStarDim`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_ldim_keys_unique(dim: *const CSiftStarDim) -> bool {
    if dim.is_null() {
        return true;
    }
    // SAFETY: `dim` is a valid `SiftStarDim` with initialized hash arrays when `!dense`.
    unsafe {
        let d = &*dim;
        if d.shape.nkeys == 0 {
            return d.nrows <= 1;
        }
        if d.dense || d.unique_keys {
            return true;
        }
        let head = opt_slice(d.head, d.ht_cap as usize);
        let next = d.next;
        let null0 = d.null[0];
        let col0 = d.col[0];
        for &h in head {
            if h == 0 || *next.add((h - 1) as usize) == 0 {
                continue;
            }
            let mut ra = h;
            while ra != 0 {
                let a = (ra - 1) as usize;
                if *null0.add(a) == 0 {
                    let mut rb = *next.add(a);
                    while rb != 0 {
                        let b = (rb - 1) as usize;
                        if *null0.add(b) == 0 && *col0.add(a) == *col0.add(b) {
                            return false;
                        }
                        rb = *next.add(b);
                    }
                }
                ra = *next.add(a);
            }
        }
        true
    }
}

/// Direct C-ABI export of `sift_agg_rdim_shift_interval` (`src/agg/unnest/cells_int.h`).
///
/// # Safety
/// `dim` and `out` must be valid pointers with `pay`/`row` in bounds.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_rdim_shift_interval(
    dim: *const CSiftStarDim,
    pay: c_int,
    row: u32,
    out: *mut CPgInterval,
) -> bool {
    if dim.is_null() || out.is_null() || pay < 0 || (pay as usize) >= SIFT_STAR_MAX_PAY {
        return false;
    }
    // SAFETY: `dim` and `out` are valid; `pay` and `row` are in bounds.
    unsafe {
        let d = &*dim;
        let p = pay as usize;
        let r = row as usize;
        if star_pay_null(d, p, r) {
            return false;
        }
        let bits = star_pay_bits(d, p, r);
        if d.shape.pcls[p] == SSC_INT {
            *out = CPgInterval {
                time: 0,
                day: bits as i32,
                month: 0,
            };
        } else {
            ptr::copy_nonoverlapping(
                d.arena.add(bits as usize).cast::<u8>(),
                out.cast::<u8>(),
                core::mem::size_of::<CPgInterval>(),
            );
        }
        true
    }
}

/// Direct C-ABI export of `sift_un_emit_derive_ins` (`src/agg/unnest/pairs.h`).
///
/// # Safety
/// `em` must point to a valid `SiftUnEmit`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_un_emit_derive_ins(em: *const CSiftUnEmit) -> CSiftUnDeriveIns {
    let mut di = CSiftUnDeriveIns {
        ncols: 0,
        nel: 0,
        nderive: 0,
        late_elem: ptr::null(),
        nin: [0; SIFT_AGG_MAX_DERIVE],
        r#in: [ptr::null(); SIFT_AGG_MAX_DERIVE],
    };
    if em.is_null() {
        return di;
    }
    // SAFETY: `em` and its `spec`/`pg`/`pgslot`/`arith` pointers are valid.
    unsafe {
        let e = &*em;
        let sp = &*e.spec;
        let nd = sp.nderive.clamp(0, SIFT_AGG_MAX_DERIVE as c_int) as usize;
        di.ncols = e.ncols;
        di.nel = e.nel;
        di.nderive = sp.nderive;
        for k in 0..nd {
            let pg = sp.derive[k].kind == SVD_PG_EXPR;
            if pg {
                let pge = (*e.pg.add(k)).cast::<CSiftAggPgExprHead>();
                di.nin[k] = (*pge).nin;
                di.r#in[k] = *e.pgslot.add(k);
            } else {
                let ar = e.arith.cast::<CSiftUnArithHdr>().add(k);
                di.nin[k] = (*ar).nin;
                di.r#in[k] = (*ar).r#in.as_ptr();
            }
        }
    }
    di
}

/* ---- 2. Bridges for month_shift.c, cells.c, recordset.c, exists_lookup.c, array_test.c, test_dim.c ---- */

#[inline]
fn col_is_plain_date(c: &CSiftAggCol) -> bool {
    is_plain_date_col(
        c.derive,
        c.src,
        c.attno,
        c.scale,
        c.jleaf,
        c.jtype,
        c.jsonb_cast,
        c.jmember,
        c.jint,
        c.typid,
    )
}

/// Checks `is_plain_date_col` on a `SiftAggCol` (`month_shift.c`).
///
/// # Safety
/// `dc` must point to a valid `SiftAggCol`.
pub(crate) unsafe fn sift_rs_un_is_plain_date_col(dc: *const CSiftAggCol) -> bool {
    // SAFETY: `dc` is null or valid.
    unsafe { dc.as_ref().is_some_and(col_is_plain_date) }
}

/// Finds the unique plain DATE column (1-based index) among `cols[..nin]`, or `0` if none/multiple.
///
/// # Safety
/// `cols` must cover `nin` valid `SiftAggCol` entries.
pub(crate) unsafe fn sift_rs_un_single_date_col(cols: *const CSiftAggCol, nin: c_int) -> c_int {
    // SAFETY: caller provides `nin` valid `SiftAggCol`s.
    let sl = unsafe { opt_slice(cols, nin.max(0) as usize) };
    let mut found: c_int = 0;
    for (i, c) in sl.iter().enumerate() {
        if col_is_plain_date(c) {
            if found != 0 {
                return 0;
            }
            found = (i as c_int) + 1;
        }
    }
    found
}

/// Validates `rdim` interval payload var in `sift_agg_month_expr_jexpr` (`month_shift.c`).
/// Returns `iv_pay` slot `>= 0` or `-1` on mismatch.
///
/// # Safety
/// `x` must point to a valid `SiftAggExt`.
pub(crate) unsafe fn sift_rs_un_rdim_iv_pay(
    x: *const CSiftAggExt,
    rdim: c_int,
    attno: c_int,
) -> c_int {
    if x.is_null() {
        return -1;
    }
    // SAFETY: `x` and `x.rcol[..x.nrcol]` are valid.
    unsafe {
        let xe = &*x;
        if rdim < 0
            || rdim >= xe.ndims
            || attno < 1
            || attno > xe.nrcol
            || (attno as usize) > xe.rcol.len()
        {
            return -1;
        }
        let ic = &xe.rcol[(attno - 1) as usize];
        let rd = &xe.dim[rdim as usize];
        let ptype = if ic.slot >= 0 && (ic.slot as usize) < SIFT_STAR_MAX_PAY {
            rd.ptype[ic.slot as usize]
        } else {
            0
        };
        if rdim_iv_pay_ok(
            ic.derive, ic.src, ic.dim, rdim, ic.slot, ic.typid, ic.scale, rd.mode, rd.npay, ptype,
        ) {
            ic.slot
        } else {
            -1
        }
    }
}

/// Checks `two_key_input` dim branch and updates `*key_lookup_dims` (`src/agg/unnest/cells.c`).
///
/// # Safety
/// `col` and `key_lookup_dims` must be valid pointers.
pub(crate) unsafe fn sift_rs_un_two_key_dim_input(
    col: *const CSiftAggCol,
    lookup_dims: u32,
    key_lookup_dims: *mut u32,
) -> bool {
    if col.is_null() || key_lookup_dims.is_null() {
        return false;
    }
    // SAFETY: `col` and `key_lookup_dims` are valid.
    unsafe {
        let c = &*col;
        if two_key_input_dim_ok(
            c.derive,
            c.src,
            c.dim,
            lookup_dims,
            c.slot,
            SIFT_STAR_MAX_PAY as c_int,
        ) {
            *key_lookup_dims |= 1u32 << (c.dim as u32);
            return true;
        }
        false
    }
}

/// Checks `filter_dist_only_notnull` over `spec->agg[..spec->naggs]` (`src/agg/unnest/cells.c`).
///
/// # Safety
/// `spec` must point to a valid `SiftAggSpec`.
pub(crate) unsafe fn sift_rs_un_filter_dist_only_notnull(
    spec: *const CSiftAggSpec,
    fclause_1based: c_int,
) -> bool {
    if spec.is_null() {
        return false;
    }
    // SAFETY: `spec` and `spec.agg[..spec.naggs]` are valid.
    let aggs = unsafe {
        let sp = &*spec;
        opt_slice(sp.agg, sp.naggs.max(0) as usize)
    };
    let fcs: Vec<c_int> = aggs.iter().map(|a| a.fclause).collect();
    let ks: Vec<u32> = aggs.iter().map(|a| a.kind).collect();
    filter_dist_only_notnull(fclause_1based, &fcs, &ks)
}

/// Accumulates element slots read by `spec->ext` (`rcol` and `dim[].fsrc/fslot`) for
/// `sift_agg_elem_filter_only` (`src/agg/unnest/cells.c`).
///
/// # Safety
/// `x` may be null or valid `SiftAggExt`.
pub(crate) unsafe fn sift_rs_un_ext_elem_slots(x: *const CSiftAggExt) -> u64 {
    if x.is_null() {
        return 0;
    }
    // SAFETY: `x` is valid.
    let xe = unsafe { &*x };
    let mut mask = 0u64;
    let nr = xe.nrcol.clamp(0, xe.rcol.len() as c_int) as usize;
    for rc in &xe.rcol[..nr] {
        if rc.src == SAGG_SRC_ELEM && rc.derive == 0 && rc.slot >= 0 && rc.slot < 64 {
            mask |= 1u64 << (rc.slot as u32);
        }
    }
    let nd = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as c_int) as usize;
    for d in 0..nd {
        let dim = &xe.dim[d];
        let nk = dim.nkeys.clamp(0, 8) as usize;
        for k in 0..nk {
            if dim.fsrc[k] == SAGG_SRC_ELEM && dim.fslot[k] >= 0 && dim.fslot[k] < 64 {
                mask |= 1u64 << (dim.fslot[k] as u32);
            }
        }
    }
    mask
}

/// Classifies one key in `sift_agg_elem_cells_ok_f2` (`src/agg/unnest/cells.c`).
///
/// # Safety
/// `k` must point to a valid `SiftAggCol`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_cells_classify_key(
    k: *const CSiftAggCol,
    allow_month: bool,
    rdim: c_int,
    ldim: c_int,
    kdim: c_int,
    is_native: bool,
    is_generic: bool,
    has_bin: bool,
    attr_key_ok: bool,
) -> u32 {
    if k.is_null() {
        return 3;
    }
    // SAFETY: `k` is valid.
    let col = unsafe { &*k };
    cells_f2_classify_key(
        allow_month,
        rdim,
        ldim,
        kdim,
        col.derive,
        col.src,
        col.dim,
        col.scale,
        is_native,
        is_generic,
        has_bin,
        attr_key_ok,
    ) as u32
}

pub(crate) fn sift_rs_un_recfn_cast_fn(vread: u32, typid: u32) -> u32 {
    recfn_value_cast_fn(vread, typid)
}

pub(crate) fn sift_rs_un_recfn_col_type(typid: u32) -> u32 {
    recfn_col_vec_type(typid, agg_class_of_oid(typid))
}

pub(crate) fn sift_rs_un_exists_types_compat(
    fn_type: u32,
    fn_base: u32,
    lk_type: u32,
    lk_base: u32,
) -> bool {
    exists_types_compatible(fn_type, fn_base, lk_type, lk_base)
}

pub(crate) fn sift_rs_un_array_elem_type_ok(typid: u32) -> bool {
    array_elem_type_ok(typid)
}

/// Checks `test_dim_keys_ok` rcol attribute eligibility (`src/agg/unnest/test_dim.c`).
///
/// # Safety
/// `rc` must point to a valid `SiftAggCol`.
pub(crate) unsafe fn sift_rs_un_test_dim_rcol_attr_ok(
    rc: *const CSiftAggCol,
    is_json_vatt: bool,
) -> bool {
    if rc.is_null() {
        return false;
    }
    // SAFETY: `rc` is valid.
    let c = unsafe { &*rc };
    test_dim_rcol_attr_ok(
        c.src,
        c.jmember,
        c.jint,
        c.jleaf,
        c.jtype,
        is_json_vatt,
        c.typid,
    )
}

/* ---- 3. Pairs gather / late mask helpers (`pairs_host.c`) ---- */

/// Computes `late_elem_mask_of` (`src/agg/unnest/pairs_host.c`).
///
/// # Safety
/// `e` may be null or valid `SiftAggXElem`.
pub(crate) unsafe fn sift_rs_un_late_elem_mask(e: *const CSiftAggXElem) -> u64 {
    if e.is_null() {
        return 0;
    }
    // SAFETY: `e` is valid.
    let el = unsafe { &*e };
    let nc = el.ncols.clamp(0, 64);
    let mut mask = 0u64;
    for i in 0..nc {
        // SAFETY: `e` is valid.
        if unsafe { sift_agg_elem_late(e, i) } {
            mask |= 1u64 << (i as u32);
        }
    }
    mask
}

/// Gathers fact + element vectors for `sift_un_pairs_emit` and sets `bs` (`pairs_host.c`).
///
/// # Safety
/// All arrays must be valid for `ncols`, `nel`, and `m`.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_un_pairs_gather(
    ncols: c_int,
    nel: c_int,
    eused: u32,
    pipe_types: *const u32,
    out: *const *mut CSiftVec,
    out_valid: *const *mut u64,
    out_data: *const *mut c_void,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    pidx: *const u32,
    eidx: *const u32,
    bs: *mut crate::agg::exec::abi::vec::CSiftBatchSel,
    m: u32,
) {
    // SAFETY: caller provides valid arrays covering `ncols + nel` slots and `m` indices.
    unsafe {
        let nc = ncols.max(0) as usize;
        let ne = nel.max(0) as usize;
        for i in 0..nc {
            sift_vec_gather(
                *out.add(i),
                *out_valid.add(i),
                *out_data.add(i),
                fact.add(i),
                pidx,
                m,
            );
        }
        for c in 0..ne {
            if ((eused >> (c as u32)) & 1) == 0 {
                continue;
            }
            let s = nc + c;
            let ev = &*elems.add(c);
            if ev.r#type == SVEC_DICT32 && !ev.dict.is_null() && *pipe_types.add(s) == SVEC_STRVIEW
            {
                sift_rs_un_gather_dict_strview(
                    *out.add(s),
                    *out_valid.add(s),
                    *out_data.add(s),
                    ev,
                    eidx,
                    m,
                );
            } else {
                sift_vec_gather(
                    *out.add(s),
                    *out_valid.add(s),
                    *out_data.add(s),
                    ev,
                    eidx,
                    m,
                );
            }
        }
        sift_rs_un_bs_set_all(bs, m);
    }
}

/// Resolves non-attr/non-dim slot index for `sift_un_slot_of` (`pairs_host.c`); returns `-1` for attr/dim.
///
/// # Safety
/// `c`, `flag_used`, `eused` must be valid pointers.
pub(crate) unsafe fn sift_rs_un_non_attr_slot(
    c: *const CSiftAggCol,
    ncols: c_int,
    nel: c_int,
    nderive: c_int,
    flag_used: *mut bool,
    eused: *mut bool,
) -> c_int {
    if c.is_null() {
        return -1;
    }
    // SAFETY: caller provides valid pointers.
    unsafe {
        let col = &*c;
        if col.src == SAGG_SRC_ATTR
            && col.derive == 0
            && col.jleaf == 0
            && col.attno >= SIFT_AGG_XFLAG_VATT
            && col.attno < SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS as i32
        {
            let k = col.attno - SIFT_AGG_XFLAG_VATT;
            if !flag_used.is_null() {
                *flag_used.add(k as usize) = true;
            }
            return ncols + nel + nderive + k;
        }
        if col.derive > 0 {
            return ncols + nel + col.derive - 1;
        }
        if col.src == SAGG_SRC_ELEM {
            if !eused.is_null() && col.slot >= 0 {
                *eused.add(col.slot as usize) = true;
            }
            return ncols + col.slot;
        }
        -1
    }
}

/* ---- 4. Top-N helpers (`topn/node.c`, `topn/tbl_src.c`) ---- */

/// Validates `(limit, offset)` for tournament sizing (`tournament_rows` in `topn/node.c`).
///
/// # Safety
/// `rows_out` must be writable.
pub(crate) unsafe fn sift_rs_topn_tournament_rows(
    limit: i64,
    offset: i64,
    rows_out: *mut u64,
) -> bool {
    let Some(r) = topn_tournament_rows(limit, offset, SIFT_TOURN_MAX_K as i64) else {
        return false;
    };
    if !rows_out.is_null() {
        // SAFETY: `rows_out` is writable.
        unsafe { *rows_out = r };
    }
    true
}

/// Partitions `attnos[..nattrs]` into key columns vs payload columns (`topn_sort_rows`).
///
/// # Safety
/// All array pointers must cover their respective lengths.
pub(crate) unsafe fn sift_rs_topn_partition_payload(
    attnos: *const i16,
    nattrs: c_int,
    key_att: *const i16,
    nkeys: c_int,
    keycol_out: *mut c_int,
    payload_out: *mut i16,
    payload_pos_out: *mut c_int,
) -> c_int {
    let na = nattrs.max(0) as usize;
    let nk = nkeys.max(0) as usize;
    if na == 0 {
        return 0;
    }
    // SAFETY: caller provides valid buffers for `na` and `nk`.
    unsafe {
        let at = slice::from_raw_parts(attnos, na);
        let ka = opt_slice(key_att, nk);
        let kc = slice::from_raw_parts_mut(keycol_out, na);
        let po = slice::from_raw_parts_mut(payload_out, na);
        let pp = slice::from_raw_parts_mut(payload_pos_out, na);
        topn_partition_payload(at, ka, kc, po, pp) as c_int
    }
}

/* ---- 5. Parallel scan stats & engine init (`par/node_pg.c`, `par/exec_pg_ext.c`) ---- */

/// Accumulates one `SiftAggParWorkerStats` into `SiftAggScanStats` (`sift_agg_par_run`).
///
/// # Safety
/// `stats` and `ws` must be valid pointers.
pub(crate) unsafe fn sift_rs_par_accum_worker_to_scan_stats(
    stats: *mut CSiftAggScanStats,
    ws: *const CSiftAggParWorkerStats,
) {
    if stats.is_null() || ws.is_null() {
        return;
    }
    // SAFETY: `stats` and `ws` are valid pointers.
    unsafe {
        let st = &mut *stats;
        let s = &*ws;
        st.heap_reread_rows = st.heap_reread_rows.wrapping_add(s.heap_reread_rows);
        st.heap_vet_rows = st.heap_vet_rows.wrapping_add(s.heap_vet_rows);
        st.heap_rows_dead = st.heap_rows_dead.wrapping_add(s.heap_rows_dead);
        st.heap_vet_blocks = st.heap_vet_blocks.wrapping_add(s.heap_vet_blocks);
        st.rows = st.rows.wrapping_add(s.rows_scanned);
        st.grans = st.grans.wrapping_add(s.grans_scanned);
        st.grans_pruned_zone = st.grans_pruned_zone.wrapping_add(s.grans_pruned_zone);
        st.grans_pruned_skip = st.grans_pruned_skip.wrapping_add(s.grans_pruned_skip);
        st.grans_pruned_dict = st.grans_pruned_dict.wrapping_add(s.grans_pruned_dict);
        for (dst, &src) in st.heap_vet_why.iter_mut().zip(s.heap_vet_why.iter()) {
            *dst = dst.wrapping_add(src);
        }
    }
}

/// Computes `part_spec.groups_est` and `scan_spec.groups_est` (`sift_agg_par_engine_make`).
///
/// # Safety
/// `part_out` and `scan_out` must be writable when non-null.
pub(crate) unsafe fn sift_rs_par_groups_est_split(
    groups_est: u64,
    radix_nparts: u32,
    share: u64,
    scan_group_bytes: u64,
    part_out: *mut u32,
    scan_out: *mut u32,
) {
    let (p, s) = par_groups_est_split(groups_est, radix_nparts, share, scan_group_bytes);
    if !part_out.is_null() {
        // SAFETY: `part_out` is writable.
        unsafe { *part_out = p as u32 };
    }
    if !scan_out.is_null() {
        // SAFETY: `scan_out` is writable.
        unsafe { *scan_out = s as u32 };
    }
}
