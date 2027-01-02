use crate::consts::{BTEQUAL as BTEQUAL_STRAT, BTGREATER as BTGREATER_STRAT, BTLESS as BTLESS_STRAT};
use crate::consts::{SK_ISNULL, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL};
use crate::preagg::core::abi::CSiftAggProjHost;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::SIFT_KEY_NULLS_FIRST;
use sift_abi::pg::{BLCKSZ, BPCHAROID, TEXTOID, VARCHAROID};
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_agg::proj::{
    ProjKeyClass, proj_cell_kind_of, proj_key_class_of, proj_part_binary_search, proj_query_pred_classify,
};
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::{
    CSiftAggProjCand, CSiftAggProjChoice, CSiftAggProjCost, CSiftAggProjInput, CSiftAggProjPred, CSiftAggProjQuery,
    CSiftPartDesc, CSiftProjColumns, CSiftProjConst, CSiftProjKey, CSiftProjLink, CSiftProjPartServe, CSiftProjParts,
    CSiftProjPred, CSiftProjSpec, SIFT_KEY_DESC, SIFT_PROJ_MAX_COLS, SPO_IN, SPO_IS_NOT_NULL, SPO_IS_NULL, SPS_BASE,
    sift_agg_proj_choose,
};
#[cfg(feature = "host-pg")]
pub use sift_pg_agg_exec::shared::externs::sift_f2e_pg_collate_is_c;
use sift_pg_base::abi::consts_shared::COL_STRAT_NE;
use sift_pg_base::pg::mem::{alloc_typed, alloc_typed_in};
use sift_pg_f2_storage::storage::derived::core::{proj_link_of, sift_proj_part_meets_pend, sift_proj_serve_part};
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
    pub dirty: sift_pg_f2_storage::storage::compact::vacuum_vm::CVmDirtySet,
    pub nseg: c_int,
}
sift_pg_base::from_zeros!(CSiftAggBaseParts);
/// C-ABI mirror of `SiftAggProjCtx` (`src/col/f2/agg/proj/ffi.h`, 152 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggProjCtx {
    pub h: *const CSiftAggProjHost,
    pub cols: CSiftProjColumns,
    pub plan: *const c_void,
    pub base: CSiftAggBaseParts,
    pub src: *mut CSiftAggProjSource,
    pub nsrc: c_int,
}
sift_pg_base::from_zeros!(CSiftAggProjCtx);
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
    sift_r3_pg_proj_key_meta, sift_r3_pg_proj_part_missing_err, sift_r3_pg_proj_rest_stage_and_slabs,
};
use crate::source::pred::collation_deterministic;
crate::scan::pg_safe_fns! {
    serve_source(c: &CSiftAggProjCtx, s: &mut CSiftAggProjSource) -> Result<(), SiftError> => {
        let b = &c.base;
        let n = b.n.max(0) as usize;
        let nseg = b.nseg.max(0) as usize;
        s.serve = alloc_typed::<CSiftProjPartServe>(n.max(1), false)?;
        let links = sift_pg_base::guard::opt_slice(s.parts.links.cast(), s.parts.nlinks.max(0) as usize);
        let (parts, part_segs, seg_pdels, vis_arr, cd_blooms, serves) = (
            sift_pg_base::guard::opt_slice(b.part, n),
            sift_pg_base::guard::opt_slice(b.part_seg, n),
            sift_pg_base::guard::opt_slice(b.seg_pdel, nseg),
            sift_pg_base::guard::opt_slice(b.vis, n),
            sift_pg_base::guard::opt_slice(b.cd_bloom, n),
            sift_pg_base::guard::opt_slice_mut(s.serve, n),
        );
        s.nserved = 0;
        for i in 0..n {
            let base_d = &parts[i];
            let px = seg_pdels[part_segs[i] as usize];
            let inp = CSiftProjServeIn {
                base: ptr::from_ref(base_d),
                link: proj_link_of(links, base_d.part_gen).map_or(ptr::null(), |link| ptr::from_ref(link).cast()),
                vis: vis_arr[i],
                part_has_pend: sift_proj_part_meets_pend(&*ptr::from_ref(base_d).cast(), (!px.is_null()).then(|| &*px.cast())),
                col_delta_bloom: cd_blooms[i],
                proj_att_bloom: s.att_bloom,
                proj_key_bloom: s.key_bloom,
            };
            let srv = sift_proj_serve_part(ptr::from_ref(&inp).cast());
            serves[i] = CSiftProjPartServe { serve: srv.serve, why: srv.why, proj_gen: srv.proj_gen };
            if srv.serve != SPS_BASE {
                s.nserved += 1;
            }
        }
        Ok(())
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_rs_proj_ctx_open(ctx: &mut CSiftAggProjCtx, h: &CSiftAggProjHost, flush: bool,) -> Result<bool, SiftError> => {
        if !sift_r3_pg_proj_ctx_open_parts(ctx, h, flush)? {
            return Ok(false);
        }
        let src = &mut *ctx.src;
        serve_source(ctx, src)?;
        ctx.nsrc = c_int::from(src.nserved > 0);
        Ok(ctx.nsrc > 0)
    };
}
pub extern "C" fn sift_agg_proj_ctx_choose(
    c: Option<&CSiftAggProjCtx>,
    q: Option<&CSiftAggProjQuery>,
) -> CSiftAggProjChoice {
    let (Some(ctx), Some(q)) = (c, q) else {
        return CSiftAggProjChoice { cand: -1, ..Default::default() };
    };
    unsafe {
        let nsrc = ctx.nsrc.max(0) as usize;
        let mut cands: Vec<CSiftAggProjCand> = Vec::with_capacity(nsrc.max(1));
        for s in sift_pg_base::guard::opt_slice(ctx.src, nsrc) {
            cands.push(CSiftAggProjCand { spec: &s.spec, parts: &s.parts, serve: s.serve });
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
        let ncols = crate::preagg::core::host::run_pg_res(0, || {
            sift_r3_pg_proj_ctx_choose_env(ctx, &mut cost, &mut base_order)
        });
        let inp = CSiftAggProjInput {
            q: ptr::from_ref(q),
            cost,
            base_order: if base_order.nkeys > 0 { &base_order } else { ptr::null() },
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
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_rs_proj_rest_size(ctx: &CSiftAggProjCtx, src: &CSiftAggProjSource,) -> Result<(f64, f64), SiftError> => {
        let (mut r, mut b) = (0.0f64, 0.0f64);
        let n = ctx.base.n.max(0) as usize;
        for (srv, pd) in sift_pg_base::guard::opt_slice(src.serve, n).iter().zip(sift_pg_base::guard::opt_slice(ctx.base.part, n)) {
            if srv.serve == SPS_BASE {
                r += pd.nrows.saturating_sub(pd.ndead) as f64;
                b += pd.nbytes as f64;
            }
        }
        sift_r3_pg_proj_rest_stage_and_slabs(ctx, &mut r, &mut b)?;
        Ok((r, b))
    };
}

crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_rs_proj_part_of(src: &CSiftAggProjSource, gen_id: u64,) -> Result<*const CSiftPartDesc, SiftError> => {
        let parts = sift_pg_base::guard::opt_slice(src.parts.parts, src.parts.nparts.max(0) as usize);
        if let Some(idx) = proj_part_binary_search(parts.len(), gen_id, |i| parts[i].part_gen) {
            return Ok(ptr::from_ref(&parts[idx]));
        }
        Err(sift_r3_pg_proj_part_missing_err(sift_pg_base::cstr::c_str(src.name.as_ptr()), gen_id))
    };
}
pub extern "C" fn sift_agg_proj_served_gens(
    c: Option<&CSiftAggProjCtx>,
    s: Option<&CSiftAggProjSource>,
    n_out: Option<&mut c_int>,
) -> *mut u64 {
    let (Some(ctx), Some(src)) = (c, s) else {
        if let Some(out) = n_out {
            *out = 0;
        }
        return ptr::null_mut();
    };
    // SAFETY: `ctx.base` and `src.serve` hold `nb` entries; `gens` is allocated in the current PG memory context.
    unsafe {
        let result = (|| -> Result<*mut u64, SiftError> {
            let nb = ctx.base.n.max(0) as usize;
            let gens = alloc_typed::<u64>(nb.max(1), false)?;
            let out_sl = sift_pg_base::guard::opt_slice_mut(gens, nb);
            let serves = sift_pg_base::guard::opt_slice(src.serve, nb);
            let parts = sift_pg_base::guard::opt_slice(ctx.base.part, nb);
            let mut n = 0usize;
            for (sv, pt) in serves.iter().zip(parts) {
                if sv.serve != SPS_BASE {
                    out_sl[n] = pt.part_gen;
                    n += 1;
                }
            }
            out_sl[..n].sort_unstable();
            if let Some(out) = n_out {
                *out = n as c_int;
            }
            Ok(gens)
        })();
        sift_pg_base::pg::error::callback_result(result)
    }
}
pub(crate) fn sift_agg_proj_query_pred(p: &CSiftProjPred) -> CSiftAggProjPred {
    let pr = p;
    let (op, sel) = proj_query_pred_classify(pr.op, pr.nvals);
    CSiftAggProjPred { leaf: pr.leaf, op, nvals: pr.nvals, sel }
}
/* ---- proj/key.c ---- */
pub extern "C" fn sift_proj_type_supported(typid: u32, collid: u32, ordered: bool) -> bool {
    unsafe {
        match typid {
            TEXTOID | VARCHAROID => {
                if collid == 0 {
                    return false;
                }
                if ordered {
                    sift_f2e_pg_collate_is_c(collid)
                } else {
                    crate::preagg::core::host::run_pg_res(false, || collation_deterministic(collid))
                }
            }
            BPCHAROID => false,
            _ => true,
        }
    }
}
pub(crate) fn sift_r3_rs_proj_pred_of_key(
    store: &sift_pg_table::types::CSiftF2Store,
    td: Option<&sift_abi::PgTupleDesc>,
    sk: &sift_pg_sys::pg::ScanKeyData,
    out: &mut CSiftProjPred,
    cx: &HostMemCtx,
) -> Result<bool, SiftError> {
    unsafe {
        let meta = sift_r3_pg_proj_key_meta(store, td, sk)?;
        if (meta.flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) != 0 && meta.leaf >= 0 {
            *out = CSiftProjPred {
                leaf: meta.leaf as i16,
                op: if (meta.flags & SK_SEARCHNULL) != 0 { SPO_IS_NULL } else { SPO_IS_NOT_NULL },
                kind: 0,
                nvals: 0,
                vals: ptr::null(),
            };
            return Ok(true);
        }
        let is_array = (meta.flags & SK_SEARCHARRAY) != 0;
        let st = meta.strategy;
        if (meta.flags & !SK_SEARCHARRAY) != 0
            || st < BTLESS_STRAT
            || (st > BTGREATER_STRAT && st != COL_STRAT_NE as u16)
            || (is_array && st != BTEQUAL_STRAT)
            || meta.leaf < 0
        {
            return Ok(false);
        }
        let kc = proj_key_class_of(meta.att, meta.arg);
        let ck = proj_cell_kind_of(kc);
        if (kc == ProjKeyClass::Bytea && !meta.headerless) || kc == ProjKeyClass::None || meta.leaf_kind != ck {
            return Ok(false);
        }
        if kc == ProjKeyClass::Text {
            if meta.collation == 0 || !collation_deterministic(meta.collation)? {
                return Ok(false);
            }
            if st != BTEQUAL_STRAT && st != COL_STRAT_NE as u16 && !sift_f2e_pg_collate_is_c(meta.collation) {
                return Ok(false);
            }
        }
        if kc == ProjKeyClass::Numeric && st == COL_STRAT_NE as u16 {
            return Ok(false);
        }
        let nalloc = if is_array { meta.array_nitems.max(1) } else { 1 } as usize;
        let vals = alloc_typed_in::<CSiftProjConst>(cx.as_ptr(), nalloc, false)?;

        *out = CSiftProjPred {
            leaf: meta.leaf as i16,
            op: if is_array { SPO_IN } else { (st - BTLESS_STRAT) as u8 },
            kind: ck,
            nvals: 1,
            vals,
        };
        let _ = (SK_ISNULL, CStr::from_bytes_with_nul);
        let vals_sl = sift_pg_base::guard::opt_slice_mut(vals, nalloc);
        sift_r3_pg_proj_key_fill_vals(sk, kc as u32, meta.leaf_scale, meta.arg, st, is_array, out, vals_sl, cx)
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_r3_rs_proj_preds_of_keys(store: &sift_pg_table::types::CSiftF2Store, td: Option<&sift_abi::PgTupleDesc>, keys: &[sift_pg_sys::pg::ScanKeyData], cx: &HostMemCtx,) -> Result<Option<*mut CSiftProjPred>, SiftError> => {
        let preds = alloc_typed_in::<CSiftProjPred>(cx.as_ptr(), keys.len().max(1), false)?;
        for (sk_i, dst) in keys.iter().zip(sift_pg_base::guard::opt_slice_mut(preds, keys.len())) {
            if !sift_r3_rs_proj_pred_of_key(store, td, sk_i, dst, cx)? {
                return Ok(None);
            }
        }
        Ok(Some(preds))
    };
}
