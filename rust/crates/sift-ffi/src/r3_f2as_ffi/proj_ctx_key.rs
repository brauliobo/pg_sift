//! C-ABI FFI cutover for:
//! - `src/col/f2/agg/proj/ctx.c` (`col/f2/agg/proj/ctx.h`)
//! - `src/col/f2/agg/proj/key.c` (`col/f2/agg/proj/key.h`)

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_f2_agg::proj::{
    ProjKeyClass, proj_cell_kind_of, proj_key_class_of, proj_part_binary_search,
    proj_query_pred_classify,
};

use crate::agg_exec_f2_ffi::f2_proj::{
    CSiftAggProjCand, CSiftAggProjChoice, CSiftAggProjCost, CSiftAggProjInput, CSiftAggProjPred,
    CSiftAggProjQuery, CSiftPartDesc, CSiftProjColumns, CSiftProjConst, CSiftProjKey,
    CSiftProjLink, CSiftProjPartServe, CSiftProjParts, CSiftProjPred, CSiftProjSpec, SIFT_KEY_DESC,
    SIFT_PROJ_MAX_COLS, SPO_IN, SPO_IS_NOT_NULL, SPO_IS_NULL, SPS_BASE, sift_agg_proj_choose,
};
use crate::f2_derived_compact_ffi::derived::{
    sift_proj_link_of, sift_proj_part_meets_pend, sift_proj_serve_part,
};
use crate::f2e_f2agg_ffi::host_alloc_in;
use sift_abi::format::SIFT_KEY_NULLS_FIRST;
use sift_abi::pg::{BPCHAROID, TEXTOID, VARCHAROID};

use crate::r3_f2as_ffi::{err_failed, err_status, finish_out};
use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};
const BTLESS_STRAT: u16 = 1;
const BTEQUAL_STRAT: u16 = 3;
const BTGREATER_STRAT: u16 = 5;
const COL_STRAT_NE: u16 = 6;
const SK_ISNULL: i32 = 0x0001;
const SK_SEARCHARRAY: i32 = 0x0020;
const SK_SEARCHNULL: i32 = 0x0040;
const SK_SEARCHNOTNULL: i32 = 0x0080;

/// C-ABI mirror of `SiftProjServeIn` (`src/col/f2/proj/proj.h`, 48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftProjServeIn {
    base: *const CSiftPartDesc,
    link: *const CSiftProjLink,
    vis: u32,
    part_has_pend: bool,
    col_delta_bloom: u64,
    proj_att_bloom: u64,
    proj_key_bloom: u64,
}

/// C-ABI mirror of `SiftAggProjSource` (`src/col/f2/agg/proj/ctx.h`, 408 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggProjSource {
    pub rel: *mut c_void,
    pub name: [c_char; 64],
    pub spec: CSiftProjSpec,
    pub parts: CSiftProjParts,
    pub att_bloom: u64,
    pub key_bloom: u64,
    pub serve: *mut CSiftProjPartServe,
    pub nserved: c_int,
}

/// C-ABI mirror of `SiftAggBaseParts` prefix/layout (`src/col/f2/agg/proj/host.h`, 104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggBaseParts {
    pub part: *mut CSiftPartDesc,
    pub part_id: *mut u32,
    pub part_seg: *mut c_int,
    pub vis: *mut u32,
    pub cd_bloom: *mut u64,
    pub n: c_int,
    pub seg_start: *mut c_int,
    pub seg_pdel: *mut *const c_void,
    pub dirty_pad: [u64; 4],
    pub nseg: c_int,
}

/// C-ABI mirror of `SiftAggProjCtx` (`src/col/f2/agg/proj/ctx.h`, 152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggProjCtx {
    pub h: *const c_void,
    pub cols: CSiftProjColumns,
    pub plan: *const c_void,
    pub base: CSiftAggBaseParts,
    pub src: *mut CSiftAggProjSource,
    pub nsrc: c_int,
}

const _: () = {
    assert!(size_of::<CSiftProjServeIn>() == 48);
    assert!(size_of::<CSiftAggProjSource>() == 408);
    assert!(size_of::<CSiftAggBaseParts>() == 104);
    assert!(size_of::<CSiftAggProjCtx>() == 152);
};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CKeyScanMeta {
    pub(crate) att: u32,
    pub(crate) arg: u32,
    pub(crate) leaf: c_int,
    pub(crate) flags: c_int,
    pub(crate) strategy: u16,
    pub(crate) collation: u32,
    pub(crate) headerless: bool,
    pub(crate) leaf_kind: u32,
    pub(crate) leaf_scale: c_int,
    pub(crate) array_nitems: c_int,
}

use super::migrated_host_proj::{
    sift_r3_pg_proj_ctx_choose_env, sift_r3_pg_proj_ctx_open_parts, sift_r3_pg_proj_key_fill_vals,
    sift_r3_pg_proj_key_meta, sift_r3_pg_proj_part_missing_err, sift_r3_pg_proj_plan_rest_rows,
    sift_r3_pg_proj_rest_stage_and_slabs,
};

unsafe extern "C" {
    fn sift_f2e_pg_collate_is_c(collid: u32) -> bool;
    fn sift_f2e_pg_collation_deterministic(collid: u32, err: *mut SiftErrBuf) -> bool;
}

unsafe fn serve_source(c: &CSiftAggProjCtx, s: &mut CSiftAggProjSource) {
    let b = &c.base;
    let n = b.n.max(0) as usize;
    // SAFETY: allocates `SiftProjPartServe[max(n, 1)]` in current context.
    s.serve = unsafe {
        host_alloc_in(
            ptr::null_mut(),
            n.max(1) * size_of::<CSiftProjPartServe>(),
            8,
            false,
        )
    }
    .cast::<CSiftProjPartServe>();
    if s.serve.is_null() {
        return;
    }
    s.nserved = 0;
    for i in 0..n {
        // SAFETY: `i < n` within `b.part`, `b.vis`, `b.part_seg`, `b.cd_bloom`.
        let base_d = unsafe { b.part.add(i) };
        // SAFETY: `base_d` is valid.
        let gen_id = unsafe { (*base_d).part_gen };
        // SAFETY: `i < n`.
        let seg = unsafe { *b.part_seg.add(i) } as usize;
        // SAFETY: `seg < b.nseg`.
        let px = unsafe { *b.seg_pdel.add(seg) };
        // SAFETY: pure binary search & pending-delete overlap check.
        let inp = CSiftProjServeIn {
            base: base_d,
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_proj_link_of`.
            link: unsafe { sift_proj_link_of(ptr::from_ref(&s.parts).cast(), gen_id) }.cast(),
            // SAFETY: `i < n`.
            vis: unsafe { *b.vis.add(i) },
            // SAFETY: pure check.
            part_has_pend: unsafe { sift_proj_part_meets_pend(base_d.cast(), px.cast()) },
            // SAFETY: `i < n`.
            col_delta_bloom: unsafe { *b.cd_bloom.add(i) },
            proj_att_bloom: s.att_bloom,
            proj_key_bloom: s.key_bloom,
        };
        // SAFETY: pure Rust serve policy in `f2_derived_compact_ffi`.
        let srv = unsafe { sift_proj_serve_part(ptr::from_ref(&inp).cast()) };
        // SAFETY: `i < n`.
        unsafe {
            *s.serve.add(i) = CSiftProjPartServe {
                serve: srv.serve,
                why: srv.why,
                proj_gen: srv.proj_gen,
            };
        }
        if srv.serve != SPS_BASE {
            s.nserved += 1;
        }
    }
}

/// Rust worker behind `sift_agg_proj_ctx_open` / `sift_agg_proj_ctx_open_ro` (`ctx.c`).
///
/// # Safety
/// `c` and `h` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_proj_ctx_open(
    c: *mut CSiftAggProjCtx,
    h: *const c_void,
    flush: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = 'body: {
        if c.is_null() || h.is_null() {
            break 'body false;
        }
        // SAFETY: guarded stage flush + plan open + host_base + am_source hook.
        let has_src = unsafe { sift_r3_pg_proj_ctx_open_parts(c, h, flush, err) };
        if err_failed(err) || !has_src {
            break 'body false;
        }
        // SAFETY: `c` and `(*c).src` are valid.
        let ctx = unsafe { &mut *c };
        // SAFETY: `ctx.src` is valid.
        let src = unsafe { &mut *ctx.src };
        // SAFETY: computes per-part serve decisions.
        unsafe { serve_source(ctx, src) };
        ctx.nsrc = c_int::from(src.nserved > 0);
        ctx.nsrc > 0
    };
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Direct export of `sift_agg_proj_ctx_choose` (`ctx.c`).
///
/// # Safety
/// `c` and `q` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_ctx_choose(
    c: *const CSiftAggProjCtx,
    q: *const CSiftAggProjQuery,
) -> CSiftAggProjChoice {
    if c.is_null() || q.is_null() {
        return CSiftAggProjChoice {
            cand: -1,
            ..Default::default()
        };
    }
    // SAFETY: `c` is valid.
    let ctx = unsafe { &*c };
    let nsrc = ctx.nsrc.max(0) as usize;
    let mut cands: Vec<CSiftAggProjCand> = Vec::with_capacity(nsrc.max(1));
    for i in 0..nsrc {
        // SAFETY: `i < nsrc`.
        let s = unsafe { &*ctx.src.add(i) };
        cands.push(CSiftAggProjCand {
            spec: &s.spec,
            parts: &s.parts,
            serve: s.serve,
        });
    }
    let mut cost = CSiftAggProjCost {
        seq_page: 1.0,
        random_page: 4.0,
        cpu_tuple: 0.01,
        cpu_operator: 0.0025,
        cpu_index_tuple: 0.005,
    };
    let mut base_order = CSiftProjSpec {
        nkeys: 0,
        key: [CSiftProjKey::default(); SIFT_PROJ_MAX_COLS],
        all_columns: false,
        ninclude: 0,
        include: [0; SIFT_PROJ_MAX_COLS],
    };
    let mut ncols = 0i32;
    // SAFETY: reads planner costs, store key_order, and store ncols.
    unsafe { sift_r3_pg_proj_ctx_choose_env(c, &mut cost, &mut base_order, &mut ncols) };
    let inp = CSiftAggProjInput {
        q,
        cost,
        base_order: if base_order.nkeys > 0 {
            &base_order
        } else {
            ptr::null()
        },
        base: ctx.base.part,
        nbase: ctx.base.n,
        ncols,
        ncand: ctx.nsrc,
        cand: cands.as_ptr(),
    };
    // SAFETY: pure Rust projection chooser in `agg_exec_f2_ffi::f2_proj`.
    let ch = unsafe { sift_agg_proj_choose(&inp, &ctx.cols) };
    let _ = (SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, BLCKSZ);
    ch
}

/// Rust worker behind `sift_agg_proj_rest_size` (`ctx.c`).
///
/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_proj_rest_size(
    c: *const CSiftAggProjCtx,
    s: *const CSiftAggProjSource,
    rows: *mut f64,
    bytes: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        // SAFETY: `c` and `s` are valid.
        let ctx = unsafe { &*c };
        // SAFETY: `s` is valid.
        let src = unsafe { &*s };
        let mut r = 0.0f64;
        let mut b = 0.0f64;
        for i in 0..ctx.base.n.max(0) as usize {
            // SAFETY: `i < ctx.base.n`.
            if unsafe { (*src.serve.add(i)).serve } == SPS_BASE {
                // SAFETY: `i < ctx.base.n`.
                let pd = unsafe { &*ctx.base.part.add(i) };
                r += pd.nrows.saturating_sub(pd.ndead) as f64;
                b += pd.nbytes as f64;
            }
        }
        // SAFETY: adds stage rows + unsealed L0 slab rows/bytes.
        unsafe { sift_r3_pg_proj_rest_stage_and_slabs(c, &mut r, &mut b, err) };
        if !rows.is_null() {
            // SAFETY: `rows` is valid.
            unsafe { *rows = r };
        }
        if !bytes.is_null() {
            // SAFETY: `bytes` is valid.
            unsafe { *bytes = b };
        }
    };
    err_status(err)
}

/// Rust worker behind `sift_agg_proj_plan_rest_rows` (`ctx.c`).
///
/// # Safety
/// `h_ptr` and `name` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_proj_plan_rest_rows(
    h_ptr: *const c_void,
    name: *const c_char,
    all: f64,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: f64 = {
        // SAFETY: guarded planner rest-rows helper.
        unsafe { sift_r3_pg_proj_plan_rest_rows(h_ptr, name, all, err) }
    };
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Rust worker behind `sift_agg_proj_part_of` (`ctx.c`).
///
/// # Safety
/// `s` must be a valid `SiftAggProjSource *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_proj_part_of(
    s: *const CSiftAggProjSource,
    gen_id: u64,
    out: *mut *const CSiftPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: *const CSiftPartDesc = 'body: {
        if s.is_null() {
            break 'body ptr::null();
        }
        // SAFETY: `s` is valid.
        let src = unsafe { &*s };
        let n = src.parts.nparts.max(0) as usize;
        if let Some(idx) = proj_part_binary_search(n, gen_id, |i| {
            // SAFETY: `i < n`.
            unsafe { (*src.parts.parts.add(i)).part_gen }
        }) {
            // SAFETY: `idx < n`.
            break 'body unsafe { src.parts.parts.add(idx) };
        }
        // SAFETY: guarded invariant violation error hook.
        unsafe { sift_r3_pg_proj_part_missing_err(src.name.as_ptr(), gen_id, err) };
        ptr::null()
    };
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Direct export of `sift_agg_proj_served_gens` (`ctx.c`).
///
/// # Safety
/// `c`, `s`, and `n_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_proj_served_gens(
    c: *const CSiftAggProjCtx,
    s: *const CSiftAggProjSource,
    n_out: *mut c_int,
) -> *mut u64 {
    // SAFETY: `c` and `s` are valid.
    let ctx = unsafe { &*c };
    // SAFETY: `s` is valid.
    let src = unsafe { &*s };
    let nb = ctx.base.n.max(0) as usize;
    // SAFETY: allocates `u64[max(nb, 1)]` in current context.
    let gens = unsafe { host_alloc_in(ptr::null_mut(), nb.max(1) * size_of::<u64>(), 8, false) }
        .cast::<u64>();
    let mut n = 0usize;
    if !gens.is_null() {
        for i in 0..nb {
            // SAFETY: `i < nb`.
            if unsafe { (*src.serve.add(i)).serve } != SPS_BASE {
                // SAFETY: `n < nb`.
                unsafe { *gens.add(n) = (*ctx.base.part.add(i)).part_gen };
                n += 1;
            }
        }
        // SAFETY: sorts `gens[..n]` ascending.
        unsafe { slice::from_raw_parts_mut(gens, n) }.sort_unstable();
    }
    if !n_out.is_null() {
        // SAFETY: `n_out` is valid.
        unsafe { *n_out = n as c_int };
    }
    gens
}

/// Direct export of `sift_agg_proj_query_pred` (`ctx.c`).
///
/// # Safety
/// `p` must be a valid `SiftProjPred *`.
pub(crate) unsafe fn sift_agg_proj_query_pred(p: *const CSiftProjPred) -> CSiftAggProjPred {
    // SAFETY: `p` is valid.
    let pr = unsafe { &*p };
    let (op, sel) = proj_query_pred_classify(pr.op, pr.nvals);
    CSiftAggProjPred {
        leaf: pr.leaf,
        op,
        nvals: pr.nvals,
        sel,
    }
}

/* ---- proj/key.c ---- */

/// Direct export of `sift_proj_type_supported` (`key.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_proj_type_supported(typid: u32, collid: u32, ordered: bool) -> bool {
    match typid {
        TEXTOID | VARCHAROID => {
            if collid == 0 {
                return false;
            }
            if ordered {
                // SAFETY: PG_TRY-guarded collation check in `f2e_pg_hooks.c`.
                unsafe { sift_f2e_pg_collate_is_c(collid) }
            } else {
                // SAFETY: PG_TRY-guarded collation check in `f2e_pg_hooks.c`.
                unsafe {
                    sift_f2e_pg_collation_deterministic(
                        collid,
                        SiftErrBuf::uninit_header().as_mut_ptr(),
                    )
                }
            }
        }
        BPCHAROID => false,
        _ => true,
    }
}

/// Rust worker behind `sift_agg_proj_pred_of_key` (`key.c`).
///
/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_proj_pred_of_key(
    store: *const c_void,
    td: *mut c_void,
    sk: *const c_void,
    out: *mut CSiftProjPred,
    cx: *mut HostMemCtx,
    ret_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = 'body: {
        let mut meta = CKeyScanMeta {
            att: 0,
            arg: 0,
            leaf: -1,
            flags: 0,
            strategy: 0,
            collation: 0,
            headerless: false,
            leaf_kind: 0,
            leaf_scale: 0,
            array_nitems: 1,
        };
        // SAFETY: reads `ScanKeyData` and `SiftF2Store` metadata.
        unsafe { sift_r3_pg_proj_key_meta(store, td, sk, &mut meta, err) };
        if err_failed(err) {
            break 'body false;
        }
        if (meta.flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) != 0 && meta.leaf >= 0 {
            // SAFETY: `out` is valid.
            unsafe {
                *out = CSiftProjPred {
                    leaf: meta.leaf as i16,
                    op: if (meta.flags & SK_SEARCHNULL) != 0 {
                        SPO_IS_NULL
                    } else {
                        SPO_IS_NOT_NULL
                    },
                    kind: 0,
                    nvals: 0,
                    vals: ptr::null(),
                };
            }
            break 'body true;
        }
        let is_array = (meta.flags & SK_SEARCHARRAY) != 0;
        let st = meta.strategy;
        if (meta.flags & !SK_SEARCHARRAY) != 0
            || st < BTLESS_STRAT
            || (st > BTGREATER_STRAT && st != COL_STRAT_NE)
            || (is_array && st != BTEQUAL_STRAT)
            || meta.leaf < 0
        {
            break 'body false;
        }
        let kc = proj_key_class_of(meta.att, meta.arg);
        let ck = proj_cell_kind_of(kc);
        if (kc == ProjKeyClass::Bytea && !meta.headerless)
            || kc == ProjKeyClass::None
            || meta.leaf_kind != ck
        {
            break 'body false;
        }
        if kc == ProjKeyClass::Text {
            // SAFETY: PG_TRY-guarded collation check.
            if meta.collation == 0
                // SAFETY: caller guarantees valid C-ABI pointers and bounds.
                || unsafe {
                    !sift_f2e_pg_collation_deterministic(
                        meta.collation,
                        SiftErrBuf::uninit_header().as_mut_ptr(),
                    )
                }
            {
                break 'body false;
            }
            if st != BTEQUAL_STRAT
            && st != COL_STRAT_NE
            // SAFETY: Caller guarantees valid pointers and ABI preconditions for `sift_f2e_pg_collate_is_c`.
            && unsafe { !sift_f2e_pg_collate_is_c(meta.collation) }
            {
                break 'body false;
            }
        }
        if kc == ProjKeyClass::Numeric && st == COL_STRAT_NE {
            break 'body false;
        }
        let nalloc = if is_array {
            meta.array_nitems.max(1)
        } else {
            1
        } as usize;
        // SAFETY: allocates `SiftProjConst[nalloc]` in `cx`.
        let vals = unsafe { host_alloc_in(cx, nalloc * size_of::<CSiftProjConst>(), 8, false) }
            .cast::<CSiftProjConst>();
        if vals.is_null() {
            break 'body false;
        }
        // SAFETY: populates `out` header.
        unsafe {
            *out = CSiftProjPred {
                leaf: meta.leaf as i16,
                op: if is_array {
                    SPO_IN
                } else {
                    (st - BTLESS_STRAT) as u8
                },
                kind: ck,
                nvals: 1,
                vals,
            };
        }
        let kc_u32 = kc as u32;
        let _ = (SK_ISNULL, CStr::from_bytes_with_nul);
        // SAFETY: fills `vals` from PG Datum / ArrayType / Numeric in `cx`.
        unsafe {
            sift_r3_pg_proj_key_fill_vals(
                sk,
                kc_u32,
                meta.leaf_scale,
                meta.arg,
                st,
                is_array,
                out,
                vals,
                cx,
                err,
            )
        }
    };
    // SAFETY: caller provides a valid writable `ret_out` pointer (or null).
    unsafe { finish_out(ret_out, err, _res) }
}

/// Rust worker behind `sift_agg_proj_preds_of_keys` (`key.c`).
///
/// # Safety
/// Pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_proj_preds_of_keys(
    store: *const c_void,
    td: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
    sk_stride: usize,
    out: *mut *mut CSiftProjPred,
    cx: *mut HostMemCtx,
    ret_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = 'body: {
        let n = nkeys.max(0) as usize;
        // SAFETY: allocates `SiftProjPred[max(n, 1)]` in `cx`.
        let preds = unsafe { host_alloc_in(cx, n.max(1) * size_of::<CSiftProjPred>(), 8, false) }
            .cast::<CSiftProjPred>();
        // SAFETY: stores output array pointer.
        unsafe { *out = preds };
        if preds.is_null() {
            break 'body false;
        }
        for i in 0..n {
            // SAFETY: `i < n` within `keys` (`sk_stride` bytes per `ScanKeyData`).
            let sk_i = unsafe { keys.cast::<u8>().add(i * sk_stride).cast::<c_void>() };
            // SAFETY: compiles key `i`.
            let mut ok = false;
            // SAFETY: caller guarantees valid C-ABI pointers and bounds.
            let _ = unsafe {
                sift_r3_rs_proj_pred_of_key(store, td, sk_i, preds.add(i), cx, &mut ok, err)
            };
            if err_failed(err) || !ok {
                break 'body false;
            }
        }
        true
    };
    // SAFETY: caller provides a valid writable `ret_out` pointer (or null).
    unsafe { finish_out(ret_out, err, _res) }
}
