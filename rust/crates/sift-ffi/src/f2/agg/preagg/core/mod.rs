//! Complete Rust cutover for `src/col/f2/agg/preagg*.c`
//! (`preagg.c`, `preagg_cost.c`, `preagg_plan.c`, `preagg_pred.c`, `preagg_source.c`, `preagg_stored.c`).

pub(crate) mod abi;
pub(crate) mod cost;
pub(crate) mod cost_memo;
pub(crate) mod granule;
pub(crate) mod host;
pub(crate) mod plan;
pub(crate) mod plan_lookup;
pub(crate) mod pred;
pub(crate) mod pred_vqual;
pub(crate) mod source;
pub(crate) mod source_ledger;
pub(crate) mod source_live;
pub(crate) mod stored;
pub(crate) mod stored_live;

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::SiftErrBuf;
use sift_abi::agg::{
    SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR, SAGG_GROUPING, SVEC_DICT32, SVEC_I64, SVEC_NUM64,
    SVEC_STRVIEW, SVEC_UUID,
};
use sift_abi::col::SIFT_COLT_NUMERIC;
use sift_abi::format::{SIFT_PCUBE_ELEMENTS, SIFT_PDIM_DICT32, SIFT_PDIM_IMAGE32, SIFT_PDIM_INT64};
use sift_abi::pg::{BYTEAOID, DATEOID, NUMERICOID, UUIDOID};
use sift_f2_agg::map_preagg::contract_emit::{SAGG_C_F64, SAGG_C_TEXT, agg_class_for_oid};
use sift_f2_agg::preagg::core_bind::{
    ASRC_DIM_DIST, ASRC_DIST, ASRC_MEAS, ColDefInfo, PreaggBindAggInput, SAGG_AVG, SAGG_BOOL_AND,
    SAGG_BOOL_OR, SAGG_MAX, SAGG_MIN, SAGG_SUM, bind_preagg_agg_core, find_cube_dim,
    preagg_dict_gen, preagg_finish_slug, preagg_path_count, preagg_row_dim,
};

pub use abi::{
    CPaAggBind, CPreaggMissEntry, CSiftPreaggMisses, CSiftPreaggReads, CSiftPreaggSketchSpec,
};
use abi::{
    CPartBind, CSiftAggPreagg, SIFT_PAG_DIST_BM_BITS, SIFT_VEC_ALIGN, SIFT_VEC_LEN, SIFT_VEC_PAD,
};
pub(crate) use granule::{
    preagg_bind_part_inner, preagg_granule_visible_inner, preagg_matches_inner,
};
use host::{
    has_err, offer_leaf_of, pg_alloc_aligned, pg_alloc_cur, pg_list_len, pg_list_nth,
    pg_mcxt_create_exact, pg_rel_oid, run_pg_ret, sift_agg_agg_linear, sift_agg_spec_cubeable,
    sift_agg_star_dim_try, sift_host_current_mcxt, sift_pg_pp_call_c, sift_pg_pp_rel_op,
    sift_stats_rollup_miss,
};
use pred::{compile_qual_inner, sift_agg_preagg_bind_preds};
use stored::close_stored_inner;

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2c_preagg_derived_ffi::preagg_path::sift_preagg_dimension_kind;
use crate::f2e_f2agg_ffi::agg_totals::{
    sift_agg_totals_begin, sift_agg_totals_end, sift_agg_totals_set_group,
};
use crate::f2e_f2agg_ffi::host_free_ptr;
use crate::f2e_f2agg_ffi::preagg_dist::bind::sift_agg_preagg_find_cal_dim;
use crate::f2e_f2agg_ffi::preagg_elem::dicts::sift_agg_preagg_find_dist;
use crate::f2e_f2agg_ffi::preagg_elem::range::sift_agg_preagg_range_month_aligned;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_filter::{
    sift_agg_preagg_bind_agg_filter, sift_agg_preagg_bind_cond_agg, sift_agg_preagg_fcols_begin,
    sift_agg_preagg_fcols_cubeable,
};
use crate::f2e_f2agg_ffi::preagg_map::sift_agg_preagg_bind_map;
use crate::f2e_f2agg_ffi::preagg_scope::sift_agg_preagg_scope_bind;
use crate::f2e_f2agg_ffi::preagg_time::CSiftPreaggQual;
use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use crate::r3_agv_ffi::misc::sift_agg_exact_float;
use crate::r3_apv_ffi::agg_root_ffi::{
    sift_rs_stats_rollup_advice, sift_rs_stats_rollup_needs_advice,
};
use crate::r3_f2as_ffi::sift_host_pg_mcxt_delete;

const SIFT_STAT_UNITS_NO_ROLLUP: u32 = 13;
#[allow(unused_imports)]
use crate::abi::consts::SAGG_J_RANGE_SMALL;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_SCALE_DATUM;
pub(crate) use crate::f2::agg::consts::ASRC_RESIDUAL;
use crate::f2::agg::consts::SAGG_SRC_DIM;
pub(crate) use crate::f2::agg::consts::SIFT_GVIS_HEAP;
use crate::f2::agg::consts::SIFT_PDIM_DATE_MONTH;
pub(crate) use crate::f2::agg::consts::SIFT_PREAGG_DEAD_MAX;
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_GVIS_SETTLED;

#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SLUG_L0_PART;
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SLUG_NO_MATCHING_CUBE;
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SLUG_NO_PREAGG;
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SLUG_PRED_NOT_IN_CUBE;
pub(crate) const SLUG_COL_DELTA_PATCH: &[u8] = b"col_delta_patch\0";
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SLUG_UNSETTLED_VIS;
pub(crate) const SLUG_TOO_MANY_DEAD: &[u8] = b"too_many_dead_rows\0";
pub(crate) const SLUG_DEAD_UNSUB: &[u8] = b"dead_rows_unsubtractable\0";

#[inline]
pub(crate) unsafe fn col_def_info(d: &SiftColDef) -> ColDefInfo {
    // SAFETY: `d.path` is null or valid NUL-terminated string.
    let has_path = !d.path.is_null() && unsafe { *d.path != 0 };
    ColDefInfo {
        parent: d.parent,
        kind: d.kind,
        store: d.store,
        flags: d.flags,
        col_type: d.col_type,
        scale: d.scale,
        lanes: d.lanes,
        lane: d.lane,
        has_path,
    }
}

#[inline]
pub(crate) const fn preagg_dict_dim(kind: u32) -> bool {
    kind == (SIFT_PDIM_DICT32 as u32) || kind == (SIFT_PDIM_IMAGE32 as u32)
}

#[inline]
pub(crate) const fn vec_cell_size(t: u32) -> usize {
    match t {
        SVEC_DICT32 => 4,
        SVEC_UUID | SVEC_STRVIEW => 16,
        _ => 8,
    }
}

/// Direct C-ABI export of `sift_agg_preagg_row_dim`.
///
/// # Safety
/// `d` must be a valid `const SiftColDef *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_row_dim(d: *const SiftColDef) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: `d` checked non-null.
    preagg_row_dim(unsafe { col_def_info(&*d) })
}

/// Direct C-ABI export of `sift_agg_preagg_path_count`.
///
/// # Safety
/// `arg` and `d` must be valid pointers.
pub(crate) unsafe fn sift_agg_preagg_path_count(
    arg: *const CSiftAggCol,
    d: *const SiftColDef,
) -> bool {
    if arg.is_null() || d.is_null() {
        return false;
    }
    // SAFETY: pointers checked non-null.
    unsafe {
        let a = &*arg;
        preagg_path_count(a.typid, a.jtype, a.jsonb_cast, a.jint, col_def_info(&*d))
    }
}

/// Direct C-ABI export of `sift_agg_dict_gen`.
///
/// # Safety
/// `host` is a valid PG `Relation` when `part_gen != 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_dict_gen(host: *const c_void, part_gen: u64) -> u64 {
    if part_gen == 0 || host.is_null() {
        return 0;
    }
    // SAFETY: `host` checked non-null.
    preagg_dict_gen(unsafe { pg_rel_oid(host) }, part_gen)
}

/// Direct C-ABI export of `sift_preagg_note_miss`.
///
/// # Safety
/// `ms` is valid mutable; `slug` is a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_note_miss(
    ms: *mut CSiftPreaggMisses,
    rel: *const c_void,
    slug: *const c_char,
    fixable: bool,
) {
    if ms.is_null() || slug.is_null() {
        return;
    }
    // SAFETY: `ms` and `slug` checked non-null.
    unsafe {
        let m = &mut *ms;
        if m.relid == 0 && !rel.is_null() {
            m.relid = pg_rel_oid(rel);
        }
        let target = CStr::from_ptr(slug).to_bytes();
        let n = m.n.clamp(0, 8) as usize;
        for entry in &mut m.at[..n] {
            if entry.fixable == fixable
                && !entry.slug.is_null()
                && CStr::from_ptr(entry.slug).to_bytes() == target
            {
                entry.units += 1;
                return;
            }
        }
        if n < m.at.len() {
            m.at[n] = CPreaggMissEntry {
                slug,
                fixable,
                _pad0: [0; 7],
                units: 1,
            };
            m.n = (n + 1) as c_int;
        }
    }
}

/// Direct C-ABI export of `sift_preagg_report_misses`.
///
/// # Safety
/// `ms` must be a valid `const SiftPreaggMisses *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_report_misses(ms: *const CSiftPreaggMisses) {
    if ms.is_null() {
        return;
    }
    // SAFETY: `ms` checked non-null.
    unsafe {
        let m = &*ms;
        let n = m.n.clamp(0, 8) as usize;
        let mut total = 0i64;
        for e in &m.at[..n] {
            sift_stats_rollup_miss(m.relid, e.slug, e.fixable, 1, e.units);
            total += e.units;
        }
        if total > 0 {
            let mut eb = SiftErrBuf::zeroed();
            sift_pg_pp_call_c(
                2,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                u64::from(SIFT_STAT_UNITS_NO_ROLLUP),
                total as u64,
                &mut eb,
            );
        }
    }
}

pub(crate) unsafe fn preagg_begin_inner(
    spec: *const CSiftAggSpec,
    g: *mut c_void,
    first: *const c_int,
    vet: *mut c_void,
    vis: *mut c_void,
    stats: *mut CSiftAggScanStats,
    err: *mut SiftErrBuf,
) -> *mut CSiftAggPreagg {
    // SAFETY: `spec` is valid.
    unsafe {
        let sr = &*spec;
        let cubeable = sift_agg_spec_cubeable(spec.cast(), sr.derived_preagg != 0, true, true);
        if !cubeable || !sift_agg_preagg_fcols_cubeable(spec.cast()) {
            return ptr::null_mut();
        }
        let nquals = if sr.derived_quals_implied {
            0
        } else {
            pg_list_len(sr.vqual)
        };
        let mut quals: *mut CSiftPreaggQual = ptr::null_mut();
        let mut nqual_leaves = 0;
        let mut quals_unusable = false;
        if nquals > 0 {
            quals = pg_alloc_cur((nquals as usize) * size_of::<CSiftPreaggQual>(), true).cast();
            for i in 0..nquals {
                if !compile_qual_inner(
                    pg_list_nth(sr.vqual, i),
                    quals.add(i as usize),
                    &mut nqual_leaves,
                    err,
                ) || has_err(err)
                {
                    host_free_ptr(quals.cast());
                    quals = ptr::null_mut();
                    if has_err(err) || sr.derived_preagg == 0 {
                        return ptr::null_mut();
                    }
                    quals_unusable = true;
                    break;
                }
            }
        }
        let pa = pg_alloc_cur(size_of::<CSiftAggPreagg>(), true).cast::<CSiftAggPreagg>();
        let par = &mut *pa;
        par.quals = quals;
        par.nquals = if !quals.is_null() { nquals } else { 0 };
        par.nqual_leaves = if !quals.is_null() { nqual_leaves } else { 0 };
        par.quals_unusable = quals_unusable;
        par.stored_quals = par.quals;
        par.stored_nquals = par.nquals;
        par.stored_nqual_leaves = par.nqual_leaves;
        par.stored_quals_unusable = par.quals_unusable;
        par.fc = sift_agg_preagg_fcols_begin(spec.cast()).cast();
        par.first = first;
        par.spec = spec;
        par.group = g;
        par.vet = vet.cast();
        par.vis = vis;
        par.stats = stats;
        par.agg_leaf = pg_alloc_cur((sr.naggs.max(1) as usize) * size_of::<c_int>(), false).cast();
        for i in 0..(sr.nkeys.max(0) as usize) {
            let k = &*sr.key.add(i);
            let ty = k.typid;
            if k.src == SAGG_SRC_DIM {
                par.key_leaf[i] = -1;
                par.key_type[i] = if agg_class_for_oid(ty) == SAGG_C_TEXT {
                    SVEC_STRVIEW
                } else {
                    SVEC_I64
                };
                continue;
            }
            par.key_leaf[i] = if k.jleaf > 0 {
                k.jleaf - 1
            } else {
                *first.add(k.attno as usize)
            };
            par.key_type[i] = if agg_class_for_oid(ty) == SAGG_C_TEXT {
                SVEC_DICT32
            } else if ty == UUIDOID {
                SVEC_UUID
            } else if ty == BYTEAOID {
                SVEC_STRVIEW
            } else if ty == NUMERICOID {
                SVEC_NUM64
            } else {
                SVEC_I64
            };
        }
        let mut dist = false;
        for j in 0..(sr.naggs.max(0) as usize) {
            let a = &*sr.agg.add(j);
            *par.agg_leaf.add(j) = if a.kind == SAGG_COUNT_STAR || a.kind == SAGG_GROUPING {
                -1
            } else if a.arg.jleaf > 0 {
                a.arg.jleaf - 1
            } else {
                *first.add(a.arg.attno as usize)
            };
            dist |= a.kind == SAGG_COUNT_DISTINCT;
        }
        let cur_cx = sift_host_current_mcxt();
        par.pcx = pg_mcxt_create_exact(cur_cx, c"sift agg preagg part".as_ptr(), err);
        par.gcx = pg_mcxt_create_exact(cur_cx, c"sift agg preagg granule".as_ptr(), err);
        if has_err(err) {
            return ptr::null_mut();
        }
        par.kb = pg_alloc_cur(10792, true).cast(); // sizeof(KeyBatch) == 10792, data@2312
        let kb_data = par.kb.cast::<u8>().add(2312).cast::<*mut c_void>();
        for i in 0..(sr.nkeys.max(0) as usize) {
            let sz = SIFT_VEC_LEN * vec_cell_size(par.key_type[i]) + SIFT_VEC_PAD;
            *kb_data.add(i) = pg_alloc_aligned(sz, SIFT_VEC_ALIGN, err);
            let mut bin: *const c_void = ptr::null();
            sift_pg_pp_call_c(
                4,
                spec.cast_mut().cast(),
                ptr::addr_of_mut!(bin).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                i as u64,
                0,
                err,
            );
            if !bin.is_null() && !has_err(err) {
                par.bin_out[i] = pg_alloc_aligned(
                    SIFT_VEC_LEN * size_of::<i64>() + SIFT_VEC_PAD,
                    SIFT_VEC_ALIGN,
                    err,
                )
                .cast();
            }
            if has_err(err) {
                return ptr::null_mut();
            }
        }
        if dist {
            par.ddata = pg_alloc_aligned(SIFT_VEC_LEN * 16 + SIFT_VEC_PAD, SIFT_VEC_ALIGN, err);
            if has_err(err) {
                return ptr::null_mut();
            }
            par.scratch = pg_alloc_cur(SIFT_PAG_DIST_BM_BITS * size_of::<i64>(), false).cast();
        }
        par.totals = sift_agg_totals_begin(spec.cast(), g, first, vet, vis, stats.cast()).cast();
        pa
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_begin(
    spec: *const CSiftAggSpec,
    g: *mut c_void,
    first: *const c_int,
    vet: *mut c_void,
    vis: *mut c_void,
    stats: *mut CSiftAggScanStats,
) -> *mut CSiftAggPreagg {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null_mut(), |eb| {
            preagg_begin_inner(spec, g, first, vet, vis, stats, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_set_group(pa: *mut CSiftAggPreagg, g: *mut c_void) {
    // SAFETY: `pa` is valid.
    unsafe {
        (*pa).group = g;
        sift_agg_totals_set_group((*pa).totals.cast(), g);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_set_star(pa: *mut CSiftAggPreagg, star: *const c_void) {
    // SAFETY: `pa` is valid.
    unsafe { (*pa).star = star };
}

pub(crate) unsafe fn preagg_end_inner(pa: *mut CSiftAggPreagg, err: *mut SiftErrBuf) {
    // SAFETY: `pa` is valid.
    unsafe {
        let par = &mut *pa;
        sift_preagg_report_misses(&par.misses);
        let n = par.misses.n.clamp(0, 8) as usize;
        for i in 0..n {
            let e = par.misses.at[i];
            if e.fixable && !e.slug.is_null() {
                let b = CStr::from_ptr(e.slug).to_bytes();
                // CRITICAL PRESERVATION (perf1): skip redundant sift_agg_index_advice when already recorded!
                if (b == b"no_preagg" || b == b"no_matching_cube")
                    && sift_rs_stats_rollup_needs_advice(par.misses.relid, e.slug)
                {
                    let mut adv: *const c_char = ptr::null();
                    let mut tbl: u32 = 0;
                    sift_pg_pp_rel_op(
                        10,
                        par.misses.relid,
                        par.spec.cast_mut().cast(),
                        0,
                        ptr::addr_of_mut!(adv).cast(),
                        ptr::addr_of_mut!(tbl).cast(),
                        err,
                    );
                    if !has_err(err) {
                        sift_rs_stats_rollup_advice(par.misses.relid, e.slug, tbl, adv);
                    }
                }
            }
        }
        sift_agg_totals_end(par.totals.cast());
        par.totals = ptr::null_mut();
        close_stored_inner(pa, err);
        if !par.pcx_alt.is_null() {
            sift_host_pg_mcxt_delete(par.pcx_alt.cast(), err);
        }
        sift_host_pg_mcxt_delete(par.pcx.cast(), err);
        sift_host_pg_mcxt_delete(par.gcx.cast(), err);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_end(pa: *mut CSiftAggPreagg) {
    // SAFETY: runs inside PG FFI frame.
    unsafe { run_pg_ret(ptr::null_mut(), (), |eb| preagg_end_inner(pa, eb)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_finish(
    pa: *mut CSiftAggPreagg,
    spec: *const CSiftAggSpec,
    index: *const c_void,
    elig: bool,
    scanned: u64,
) {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), (), |err| {
            if !pa.is_null() {
                preagg_end_inner(pa, err);
                return;
            }
            if !elig || index.is_null() || scanned == 0 || spec.is_null() {
                return;
            }
            let sr = &*spec;
            let cubeable = sift_agg_spec_cubeable(spec.cast(), sr.derived_preagg != 0, true, true);
            let slug = preagg_finish_slug(sr.tid_range, sr.nfilters, cubeable);
            sift_stats_rollup_miss(
                pg_rel_oid(index),
                slug.as_ptr().cast::<c_char>(),
                false,
                1,
                scanned as i64,
            );
            sift_pg_pp_call_c(
                2,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                u64::from(SIFT_STAT_UNITS_NO_ROLLUP),
                scanned,
                err,
            );
        });
    }
}

pub(crate) unsafe fn bind_cube(
    pa: *const CSiftAggPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    sketches: *const CSiftPreaggSketchSpec,
    allow_residual: bool,
    pb: *mut CPartBind,
    err: *mut SiftErrBuf,
) -> c_int {
    // SAFETY: pointers valid.
    unsafe {
        let par = &*pa;
        let sr = &*par.spec;
        let or = &*o;
        let cdr = &*cd;
        let pbr = &mut *pb;
        let ncols = (*or.schema).ncols.max(0) as usize;
        let cols = opt_slice((*or.schema).cols.cast::<SiftColDef>(), ncols);
        let ndims = usize::from(cdr.ndims);
        let nmeas = usize::from(cdr.nmeasures);
        let nsk = usize::from(cdr.nsketches);

        pbr.map_dim = -1;
        pbr.eval_fclause_mask = 0;
        pbr.residual_fclause_mask = 0;
        pbr.has_cond_stream = false;
        for c in 0..(sr.nfcols.max(0) as usize) {
            *pbr.fcol_dim.add(c) = -1;
        }
        let sleaf = if !sr.scope_weights.is_null() {
            // SiftScopeWeights.col.attno is at offset 4 (col is SiftAggCol at offset 0, attno at offset 4)
            let satt = (*sr.scope_weights.cast::<CSiftAggCol>()).attno;
            if satt > 0 {
                *par.first.add(satt as usize)
            } else {
                -1
            }
        } else {
            -1
        };
        if !sift_agg_preagg_scope_bind(
            sr.scope_weights,
            o,
            cd,
            sleaf,
            pbr.scope.as_mut_ptr().cast(),
        ) {
            return -1;
        }
        for i in 0..(sr.nkeys.max(0) as usize) {
            let key = &*sr.key.add(i);
            if key.src == SAGG_SRC_DIM {
                pbr.key_dim[i] = -2;
                pbr.key_scale[i] = 0;
                continue;
            }
            let kl = par.key_leaf[i];
            let d = &cols[kl as usize];
            let dinfo = col_def_info(d);
            let kind = sift_preagg_dimension_kind(ptr::from_ref(d).cast()) as u8;
            let leaf = offer_leaf_of(or, kl);
            let mut kd = find_cube_dim(&cdr.dim_leaf[..ndims], &cdr.dim_kind[..ndims], leaf, kind);
            if kd < 0 {
                let mut bin_p: *const c_void = ptr::null();
                sift_pg_pp_call_c(
                    4,
                    par.spec.cast_mut().cast(),
                    ptr::addr_of_mut!(bin_p).cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    i as u64,
                    0,
                    err,
                );
                if !bin_p.is_null() {
                    // SiftAggBin: stride_us@8(i64), origin@16(i64), date_source@24(bool), status@28(i32)
                    let b = bin_p.cast::<u8>();
                    let status = *b.add(28).cast::<c_int>();
                    if status == 0 {
                        let stride = *b.add(8).cast::<i64>();
                        let origin = *b.add(16).cast::<i64>();
                        let ds = *b.add(24).cast::<bool>();
                        kd = sift_agg_preagg_find_cal_dim(o, cd, kl, leaf, stride, origin, ds);
                    }
                }
            }
            let kt = par.key_type[i];
            let bad_num = key.typid == NUMERICOID
                && (d.col_type != SIFT_COLT_NUMERIC
                    || kind != SIFT_PDIM_INT64
                    || (key.scale != SIFT_AGG_SCALE_DATUM && key.scale != c_int::from(d.scale)));
            if kd < 0
                || !preagg_row_dim(dinfo)
                || bad_num
                || (kt == SVEC_DICT32 && kind != SIFT_PDIM_DICT32)
                || ((kt == SVEC_UUID || kt == SVEC_STRVIEW) && kind != SIFT_PDIM_IMAGE32)
            {
                return -1;
            }
            pbr.key_dim[i] = kd;
            pbr.key_scale[i] = if key.typid == NUMERICOID {
                c_int::from(d.scale)
            } else {
                0
            };
        }
        if !sr.ext.is_null() {
            let ext = &*sr.ext;
            for dim in 0..(ext.ndims.max(0) as usize) {
                let xd = &ext.dim[dim];
                for k in 0..(xd.nkeys.max(0) as usize) {
                    let fleaf = *par.first.add(xd.fatt[k] as usize);
                    if fleaf < 0 || (fleaf as usize) >= ncols {
                        return -1;
                    }
                    let d = &cols[fleaf as usize];
                    let dinfo = col_def_info(d);
                    let kind = sift_preagg_dimension_kind(ptr::from_ref(d).cast()) as u8;
                    if !preagg_row_dim(dinfo) || kind == 0 {
                        return -1;
                    }
                    let leaf = offer_leaf_of(or, fleaf);
                    let mut sd =
                        find_cube_dim(&cdr.dim_leaf[..ndims], &cdr.dim_kind[..ndims], leaf, kind);
                    if sd < 0 && xd.mode == SAGG_J_RANGE_SMALL && xd.ftype[k] == DATEOID {
                        if !par.star.is_null() {
                            let sdim = sift_agg_star_dim_try(par.star, dim as c_int);
                            if sdim.is_null() || !sift_agg_preagg_range_month_aligned(sdim) {
                                return -1;
                            }
                        }
                        sd = find_cube_dim(
                            &cdr.dim_leaf[..ndims],
                            &cdr.dim_kind[..ndims],
                            leaf,
                            SIFT_PDIM_DATE_MONTH,
                        );
                    }
                    if sd < 0 {
                        return -1;
                    }
                    pbr.star_key_dim[dim][k] = sd;
                }
            }
        }
        pbr.reads = CSiftPreaggReads::default();
        pbr.has_dist = false;
        let exact_float = sift_agg_exact_float.load(Ordering::Relaxed);
        let elements = (cdr.flags & SIFT_PCUBE_ELEMENTS) != 0;
        let mut sk_leaves = [0u16; 16];
        let mut sk_kinds = [0u8; 16];
        let nsk_c = nsk.min(16);
        if !sketches.is_null() {
            for k in 0..nsk_c {
                sk_leaves[k] = (*sketches.add(k)).leaf;
                sk_kinds[k] = (*sketches.add(k)).kind as u8;
            }
        }
        for j in 0..(sr.naggs.max(0) as usize) {
            let a = &*sr.agg.add(j);
            let out = pbr.agg.add(j);
            let bound = if !elements
                && sift_agg_preagg_bind_cond_agg(pa.cast(), o, pb.cast(), j as c_int, out.cast())
            {
                true
            } else {
                let today = *par.agg_leaf.add(j);
                let leaf = if today < 0 {
                    today
                } else {
                    offer_leaf_of(or, today)
                };
                let (cinfo, dk) = if today >= 0 && (today as usize) < ncols {
                    let cd_col = &cols[today as usize];
                    (
                        Some(col_def_info(cd_col)),
                        sift_preagg_dimension_kind(ptr::from_ref(cd_col).cast()) as u8,
                    )
                } else {
                    (None, 0)
                };
                let dist_idx = if leaf >= 0 {
                    sift_agg_preagg_find_dist(cd, leaf)
                } else {
                    -1
                };
                let inp = PreaggBindAggInput {
                    agg_kind: a.kind,
                    arg_typid: a.arg.typid,
                    arg_scale: a.arg.scale,
                    arg_jleaf: a.arg.jleaf,
                    arg_jtype: a.arg.jtype,
                    arg_jsonb_cast: a.arg.jsonb_cast,
                    arg_jint: a.arg.jint,
                    arg_derive: a.arg.derive,
                    phys_leaf: leaf,
                    col_def: cinfo,
                    dim_kind_for_col: dk,
                    dist_idx,
                    cube_flags: cdr.flags,
                    dim_leaf: &cdr.dim_leaf[..ndims],
                    dim_kind: &cdr.dim_kind[..ndims],
                    meas_leaf: &cdr.meas_leaf[..nmeas],
                    meas_kind: &cdr.meas_kind[..nmeas],
                    sketch_leaves: &sk_leaves[..nsk_c],
                    sketch_kinds: &sk_kinds[..nsk_c],
                    exact_float,
                };
                if let Some(dec) = bind_preagg_agg_core(&inp) {
                    ptr::write_bytes(out, 0, 1);
                    (*out).src = dec.src;
                    (*out).idx = dec.idx;
                    (*out).leaf = dec.leaf;
                    (*out).dist_kind = u32::from(dec.dist_kind);
                    if dec.check_linear {
                        (*out).linear = sift_agg_agg_linear(
                            par.spec.cast(),
                            ptr::from_ref(a).cast(),
                            (*out).lin.as_mut_ptr().cast(),
                        );
                    }
                    true
                } else {
                    false
                }
            };
            if !sift_agg_preagg_bind_agg_filter(
                pa.cast(),
                o,
                cd,
                pb.cast(),
                j as c_int,
                bound,
                allow_residual,
            ) {
                return -1;
            }
            let src = (*out).src;
            if src == ASRC_DIST || src == ASRC_DIM_DIST {
                pbr.has_dist = true;
            }
            if src == ASRC_DIST {
                pbr.reads.dist |= 1u32 << ((*out).idx as u32);
            }
            if src == ASRC_MEAS {
                let bit = 1u32 << ((*out).idx as u32);
                let is_sum = a.kind == SAGG_SUM || a.kind == SAGG_AVG;
                pbr.reads.meas |= bit;
                if matches!(a.kind, SAGG_MIN | SAGG_MAX | SAGG_BOOL_OR | SAGG_BOOL_AND)
                    || (*out).linear
                {
                    pbr.reads.minmax |= bit;
                }
                if is_sum && agg_class_for_oid(a.arg.typid) == SAGG_C_F64 {
                    pbr.reads.float_sum |= bit;
                }
            }
        }
        if elements && !sift_agg_preagg_bind_map(par.spec.cast(), par.agg_leaf, o, cd, pb.cast()) {
            return -1;
        }
        let preds = sift_agg_preagg_bind_preds(o, cd, pb.cast());
        if preds < 0 {
            -1
        } else {
            c_int::from(cdr.ndims) + preds
        }
    }
}
