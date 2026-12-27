//! C-ABI FFI cutover for:
//! - `src/col/f2/agg/proj/ctx.c` (`col/f2/agg/proj/ffi.h`)
//! - `src/col/f2/agg/proj/key.c` (`col/f2/agg/proj/ffi.h`)

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::externs::sift_f2e_pg_collate_is_c;

use sift_abi::{HostMemCtx, HostRel};
use sift_f2_agg::proj::{
    ProjKeyClass, proj_cell_kind_of, proj_key_class_of, proj_part_binary_search,
    proj_query_pred_classify,
};

use crate::common::host_alloc_in;
use sift_abi::format::SIFT_KEY_NULLS_FIRST;
use sift_abi::pg::{BPCHAROID, TEXTOID, VARCHAROID};
use sift_pg_agg_exec::f2_proj::{
    CSiftAggProjCand, CSiftAggProjChoice, CSiftAggProjCost, CSiftAggProjInput, CSiftAggProjPred,
    CSiftAggProjQuery, CSiftPartDesc, CSiftProjColumns, CSiftProjConst, CSiftProjKey,
    CSiftProjLink, CSiftProjPartServe, CSiftProjParts, CSiftProjPred, CSiftProjSpec, SIFT_KEY_DESC,
    SIFT_PROJ_MAX_COLS, SPO_IN, SPO_IS_NOT_NULL, SPO_IS_NULL, SPS_BASE, sift_agg_proj_choose,
};
use sift_pg_f2_storage::storage::derived::core::{
    sift_proj_link_of, sift_proj_part_meets_pend, sift_proj_serve_part,
};

use crate::common::{err_failed, err_status, finish_out};
use crate::consts::BTEQUAL as BTEQUAL_STRAT;
use crate::consts::BTGREATER as BTGREATER_STRAT;
use crate::consts::BTLESS as BTLESS_STRAT;
use crate::consts::{SK_ISNULL, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL};
use sift_abi::pg::BLCKSZ;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::abi::consts_shared::COL_STRAT_NE;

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

/// C-ABI mirror of `SiftAggProjSource` (`src/col/f2/agg/proj/ffi.h`, 408 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggProjSource {
    pub rel: *mut HostRel,
    pub name: [c_char; 64],
    pub spec: CSiftProjSpec,
    pub parts: CSiftProjParts,
    pub att_bloom: u64,
    pub key_bloom: u64,
    pub serve: *mut CSiftProjPartServe,
    pub nserved: c_int,
}

/// C-ABI mirror of `SiftAggBaseParts` prefix/layout (`src/col/f2/agg/proj/ffi.h`, 104 bytes).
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

/// C-ABI mirror of `SiftAggProjCtx` (`src/col/f2/agg/proj/ffi.h`, 152 bytes).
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

use crate::proj::host::{
    sift_r3_pg_proj_ctx_choose_env, sift_r3_pg_proj_ctx_open_parts, sift_r3_pg_proj_key_fill_vals,
    sift_r3_pg_proj_key_meta, sift_r3_pg_proj_part_missing_err, sift_r3_pg_proj_plan_rest_rows,
    sift_r3_pg_proj_rest_stage_and_slabs,
};

#[allow(unused_imports)]
pub(crate) use sift_pg_base::pg::externs::sift_f2e_pg_collation_deterministic;

fn serve_source(c: &CSiftAggProjCtx, s: &mut CSiftAggProjSource) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let b = &c.base;
        let n = b.n.max(0) as usize;
        s.serve = host_alloc_in(
            ptr::null_mut(),
            n.max(1) * size_of::<CSiftProjPartServe>(),
            8,
            false,
        )
        .cast::<CSiftProjPartServe>();
        if s.serve.is_null() {
            return;
        }
        s.nserved = 0;
        for i in 0..n {
            let base_d = b.part.add(i);
            let gen_id = (*base_d).part_gen;
            let seg = (*b.part_seg.add(i)) as usize;
            let px = *b.seg_pdel.add(seg);
            let inp = CSiftProjServeIn {
                base: base_d,
                link: sift_proj_link_of(ptr::from_ref(&s.parts).cast(), gen_id).cast(),
                vis: *b.vis.add(i),
                part_has_pend: sift_proj_part_meets_pend(base_d.cast(), px.cast()),
                col_delta_bloom: *b.cd_bloom.add(i),
                proj_att_bloom: s.att_bloom,
                proj_key_bloom: s.key_bloom,
            };
            let srv = sift_proj_serve_part(ptr::from_ref(&inp).cast());

            *s.serve.add(i) = CSiftProjPartServe {
                serve: srv.serve,
                why: srv.why,
                proj_gen: srv.proj_gen,
            };

            if srv.serve != SPS_BASE {
                s.nserved += 1;
            }
        }
    }
}

/// Rust worker behind `sift_agg_proj_ctx_open` / `sift_agg_proj_ctx_open_ro` (`ctx.c`).
///
/// # Safety
/// `c` and `h` must be valid pointers.
pub(crate) unsafe fn sift_r3_rs_proj_ctx_open(
    c: *mut CSiftAggProjCtx,
    h: *const c_void,
    flush: bool,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _res: bool = 'body: {
            if c.is_null() || h.is_null() {
                break 'body false;
            }
            let has_src = sift_r3_pg_proj_ctx_open_parts(c, h, flush, err);
            if err_failed(err) || !has_src {
                break 'body false;
            }
            let ctx = &mut *c;
            let src = &mut *ctx.src;
            serve_source(ctx, src);
            ctx.nsrc = c_int::from(src.nserved > 0);
            ctx.nsrc > 0
        };
        finish_out(out, err, _res)
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if c.is_null() || q.is_null() {
            return CSiftAggProjChoice {
                cand: -1,
                ..Default::default()
            };
        }
        let ctx = &*c;
        let nsrc = ctx.nsrc.max(0) as usize;
        let mut cands: Vec<CSiftAggProjCand> = Vec::with_capacity(nsrc.max(1));
        for s in sift_pg_base::guard::opt_slice(ctx.src, nsrc) {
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
        sift_r3_pg_proj_ctx_choose_env(c, &mut cost, &mut base_order, &mut ncols);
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
        let ch = sift_agg_proj_choose(&inp, &ctx.cols);
        let _ = (SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, BLCKSZ);
        ch
    }
}

/// Rust worker behind `sift_agg_proj_rest_size` (`ctx.c`).
///
/// # Safety
/// Pointers must be valid.
pub(crate) unsafe fn sift_r3_rs_proj_rest_size(
    c: *const CSiftAggProjCtx,
    s: *const CSiftAggProjSource,
    rows: *mut f64,
    bytes: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let (ctx, src) = (&*c, &*s);
            let mut r = 0.0f64;
            let mut b = 0.0f64;
            for i in 0..ctx.base.n.max(0) as usize {
                if (*src.serve.add(i)).serve == SPS_BASE {
                    let pd = &*ctx.base.part.add(i);
                    r += pd.nrows.saturating_sub(pd.ndead) as f64;
                    b += pd.nbytes as f64;
                }
            }
            sift_r3_pg_proj_rest_stage_and_slabs(c, &mut r, &mut b, err);
            sift_pg_base::guard::write_opt(rows, r);
            sift_pg_base::guard::write_opt(bytes, b);
        };
        err_status(err)
    }
}

/// Rust worker behind `sift_agg_proj_plan_rest_rows` (`ctx.c`).
///
/// # Safety
/// `h_ptr` and `name` must be valid.
pub(crate) unsafe extern "C" fn sift_r3_rs_proj_plan_rest_rows(
    h_ptr: *const c_void,
    name: *const c_char,
    all: f64,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _res: f64 = { sift_r3_pg_proj_plan_rest_rows(h_ptr, name, all, err) };
        finish_out(out, err, _res)
    }
}

/// Rust worker behind `sift_agg_proj_part_of` (`ctx.c`).
///
/// # Safety
/// `s` must be a valid `SiftAggProjSource *`.
pub(crate) unsafe fn sift_r3_rs_proj_part_of(
    s: *const CSiftAggProjSource,
    gen_id: u64,
    out: &mut *const CSiftPartDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _res: *const CSiftPartDesc = 'body: {
            if s.is_null() {
                break 'body ptr::null();
            }
            let src = &*s;
            let n = src.parts.nparts.max(0) as usize;
            if let Some(idx) =
                proj_part_binary_search(n, gen_id, |i| (*src.parts.parts.add(i)).part_gen)
            {
                break 'body src.parts.parts.add(idx);
            }
            sift_r3_pg_proj_part_missing_err(src.name.as_ptr(), gen_id, err);
            ptr::null()
        };
        finish_out(out, err, _res)
    }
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
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (ctx, src) = (&*c, &*s);
        let nb = ctx.base.n.max(0) as usize;
        let gens =
            host_alloc_in(ptr::null_mut(), nb.max(1) * size_of::<u64>(), 8, false).cast::<u64>();
        let mut n = 0usize;
        if !gens.is_null() {
            for i in 0..nb {
                if (*src.serve.add(i)).serve != SPS_BASE {
                    *gens.add(n) = (*ctx.base.part.add(i)).part_gen;
                    n += 1;
                }
            }
            slice::from_raw_parts_mut(gens, n).sort_unstable();
        }
        sift_pg_base::guard::write_opt(n_out, n as c_int);
        gens
    }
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        match typid {
            TEXTOID | VARCHAROID => {
                if collid == 0 {
                    return false;
                }
                if ordered {
                    sift_f2e_pg_collate_is_c(collid)
                } else {
                    sift_f2e_pg_collation_deterministic(
                        collid,
                        SiftErrBuf::uninit_header().as_mut_ptr(),
                    )
                }
            }
            BPCHAROID => false,
            _ => true,
        }
    }
}

/// Rust worker behind `sift_agg_proj_pred_of_key` (`key.c`).
///
/// # Safety
/// Pointers must be valid.
pub(crate) unsafe extern "C" fn sift_r3_rs_proj_pred_of_key(
    store: *const sift_pg_table::types::CSiftF2Store,
    td: *mut c_void,
    sk: *const c_void,
    out: *mut CSiftProjPred,
    cx: *mut HostMemCtx,
    ret_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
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
            sift_r3_pg_proj_key_meta(store, td, sk, &mut meta, err);
            if err_failed(err) {
                break 'body false;
            }
            if (meta.flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) != 0 && meta.leaf >= 0 {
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

                break 'body true;
            }
            let is_array = (meta.flags & SK_SEARCHARRAY) != 0;
            let st = meta.strategy;
            if (meta.flags & !SK_SEARCHARRAY) != 0
                || st < BTLESS_STRAT
                || (st > BTGREATER_STRAT && st != COL_STRAT_NE as u16)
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
                if meta.collation == 0
                    || !sift_f2e_pg_collation_deterministic(
                        meta.collation,
                        SiftErrBuf::uninit_header().as_mut_ptr(),
                    )
                {
                    break 'body false;
                }
                if st != BTEQUAL_STRAT
                    && st != COL_STRAT_NE as u16
                    && !sift_f2e_pg_collate_is_c(meta.collation)
                {
                    break 'body false;
                }
            }
            if kc == ProjKeyClass::Numeric && st == COL_STRAT_NE as u16 {
                break 'body false;
            }
            let nalloc = if is_array {
                meta.array_nitems.max(1)
            } else {
                1
            } as usize;
            let vals = host_alloc_in(cx, nalloc * size_of::<CSiftProjConst>(), 8, false)
                .cast::<CSiftProjConst>();
            if vals.is_null() {
                break 'body false;
            }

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

            let kc_u32 = kc as u32;
            let _ = (SK_ISNULL, CStr::from_bytes_with_nul);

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
        };
        finish_out(ret_out, err, _res)
    }
}

/// Rust worker behind `sift_agg_proj_preds_of_keys` (`key.c`).
///
/// # Safety
/// Pointers must be valid.
pub(crate) unsafe extern "C" fn sift_r3_rs_proj_preds_of_keys(
    store: *const sift_pg_table::types::CSiftF2Store,
    td: *mut c_void,
    keys: *const c_void,
    nkeys: c_int,
    sk_stride: usize,
    out: *mut *mut CSiftProjPred,
    cx: *mut HostMemCtx,
    ret_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let _res: bool = 'body: {
            let n = nkeys.max(0) as usize;
            let preds = host_alloc_in(cx, n.max(1) * size_of::<CSiftProjPred>(), 8, false)
                .cast::<CSiftProjPred>();
            *out = preds;
            if preds.is_null() {
                break 'body false;
            }
            for i in 0..n {
                let sk_i = keys.byte_add(i * sk_stride);
                let mut ok = false;
                let _ =
                    sift_r3_rs_proj_pred_of_key(store, td, sk_i, preds.add(i), cx, &mut ok, err);
                if err_failed(err) || !ok {
                    break 'body false;
                }
            }
            true
        };
        finish_out(ret_out, err, _res)
    }
}
