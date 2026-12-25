//! Two-level preagg batch init, flush, scratch reuse, and granule enqueue.

use super::par::*;

use core::ffi::{c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::two_preagg::par_reduce::{can_worker_reduce_keys, two_preagg_gran_bytes};
use sift_f2_agg::two_preagg::worker_pool::TwoParWorkerState;

use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::f2e_f2agg_ffi::agg_totals::CAggAcc;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::r3_csys_ffi::par_pool::{
    sift_par_pool_busy, sift_par_pool_drain, sift_par_pool_start, sift_par_pool_threads,
};
use crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggGran;
use crate::r3_f2as_ffi::agg_two_core_ffi::abi::{
    CMemoryContextCallback, CTwoKeyValue, CTwoPreaggCtx, TWO_AGGA_SUM_F64_ROW, TWO_DIST_BINS,
    TWO_MAX_AGGS, TWO_MAX_DIST, TWO_MAX_KEYS, TWO_MEM_INIT_BLOCK, TWO_PG_C_COLL,
    TWO_PG_DEFAULT_COLL, TWO_STAR_MAX_DIMS, pag_cell_size, preagg_span_ref, preagg_span_unref,
    stored_slot,
};
use crate::r3_f2as_ffi::agg_two_core_ffi::pg::{
    sift_f2pg_two_agg_par_meta, sift_f2pg_two_err_op, sift_f2pg_two_exact_float,
    sift_f2pg_two_mcxt_alloc, sift_f2pg_two_mcxt_current, sift_f2pg_two_mcxt_reg_cb,
    sift_f2pg_two_mcxt_switch, sift_f2pg_two_par_pool_wait, sift_f2pg_two_pfree,
    sift_f2pg_two_rstat_inc, sift_f2pg_two_work_mem_budget,
};
use crate::r3_f2as_ffi::agg_two_shared_ffi::cache::{
    TwoSharedComp, TwoSharedSel, two_preagg_init_dist, two_preagg_read_dist,
    two_preagg_shared_attach_dims, two_preagg_shared_dist_get, two_shared_comp_ref,
    two_shared_comp_unref, two_shared_dim_ref, two_shared_dim_unref, two_shared_dist_ref,
    two_shared_dist_unref, two_shared_sel_ref, two_shared_sel_unref,
};
use crate::r3_f2as_ffi::{err_failed, err_status, sift_host_pg_mcxt_delete};
use sift_abi::ffi::CSiftGranuleDesc;

use super::try_gran::{two_preagg_emit_reduced, two_preagg_fold_dist};

fn can_worker_reduce(ctx: &CTwoPreaggCtx, key_mask: u32) -> bool {
    // SAFETY: `ctx.outer_spec` and `ctx.keyvec` are valid.
    unsafe {
        let spec = &*ctx.outer_spec;
        if ctx.range_dim >= 0
            || !ctx.sp.hash.is_null()
            || spec.nsets > 1
            || ctx.sp.lookup_expand != 0
            || spec.nkeys >= 32
            || (spec.naggs as usize) > TWO_MAX_AGGS
        {
            return false;
        }
        let nk = spec.nkeys.max(0) as usize;
        let full_mask = if nk == 0 { 0 } else { (1u32 << nk) - 1 };
        if key_mask != full_mask {
            return false;
        }
        let mut ktypes = [0u32; TWO_MAX_KEYS];
        let mut colls = [0u32; TWO_MAX_KEYS];
        for i in 0..nk {
            ktypes[i] = (*ctx.keyvec[i]).r#type;
            colls[i] = (*spec.key.add(i)).collid;
        }
        if !can_worker_reduce_keys(
            &ktypes[..nk],
            &colls[..nk],
            TWO_PG_DEFAULT_COLL,
            TWO_PG_C_COLL,
        ) {
            return false;
        }
        for j in 0..(spec.naggs.max(0) as usize) {
            let mut is_gen = false;
            let mut ext = false;
            let mut ovf = false;
            let mut op = 0u8;
            let mut nan = 0u8;
            sift_f2pg_two_agg_par_meta(
                &*spec.agg.add(j),
                &mut is_gen,
                &mut ext,
                &mut ovf,
                &mut op,
                &mut nan,
            );
            if is_gen || ext || op == TWO_AGGA_SUM_F64_ROW {
                return false;
            }
        }
        true
    }
}

/// Initializes the per-context granule batch and parallel worker metadata (`two_preagg_batch_init`).
///
/// # Safety
/// `ctx` must be a valid `TwoPreaggCtx *` with `ctx.gcx`, `ctx.outer_spec`, and `ctx.keyvec` set.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn two_preagg_batch_init(ctx: *mut CTwoPreaggCtx) {
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        if ctx.is_null() {
            return Ok(());
        }
        // SAFETY: `ctx` checked non-null.
        unsafe {
            let cr = &mut *ctx;
            let exact_float = sift_f2pg_two_exact_float();
            let mut threads = sift_par_pool_threads();
            let naggs = (*cr.outer_spec).naggs.clamp(0, TWO_MAX_AGGS as c_int) as usize;
            let mut agg_op = [0u8; TWO_MAX_AGGS];
            let mut agg_nan = [0u8; TWO_MAX_AGGS];
            for j in 0..naggs {
                let mut is_gen = false;
                let mut ext = false;
                let mut ovf = false;
                sift_f2pg_two_agg_par_meta(
                    &*(*cr.outer_spec).agg.add(j),
                    &mut is_gen,
                    &mut ext,
                    &mut ovf,
                    &mut agg_op[j],
                    &mut agg_nan[j],
                );
                if exact_float && ovf {
                    threads = 1;
                }
            }
            let key_mask = native_keys(cr);
            let can_reduce = threads >= 2 && can_worker_reduce(cr, key_mask);
            let mut key_type = [0u8; TWO_MAX_KEYS];
            if can_reduce {
                let nk = (*cr.outer_spec).nkeys.clamp(0, TWO_MAX_KEYS as c_int) as usize;
                for i in 0..nk {
                    key_type[i] = (*cr.keyvec[i]).r#type as u8;
                }
            }
            let mut bx = Box::new(TwoPreaggBatchBox {
                cb: CMemoryContextCallback {
                    func: Some(two_batch_gone),
                    arg: ptr::null_mut(),
                    next: ptr::null_mut(),
                },
                ctx,
                gran: [ptr::null_mut(); TWO_FOLD_GRANULES],
                ready: core::array::from_fn(|_| AtomicU32::new(0)),
                threads,
                key_mask,
                n: 0,
                bytes: 0,
                budget: sift_f2pg_two_work_mem_budget(),
                next: AtomicU32::new(0),
                pass_buf: ptr::null_mut(),
                sel_buf: ptr::null_mut(),
                pass_cap: 0,
                can_reduce,
                exact_float,
                agg_op,
                agg_nan,
                key_type,
                workers: Vec::new(),
                nworkers_prepared: 0,
            });
            let raw = (&mut *bx) as *mut TwoPreaggBatchBox;
            bx.cb.arg = raw.cast::<c_void>();
            let leaked = Box::into_raw(bx);
            sift_f2pg_two_mcxt_reg_cb(cr.gcx, &raw mut (*leaked).cb);
            cr.batch = leaked.cast::<c_void>();
        }
        Ok(())
    });
}

#[inline]
pub(crate) unsafe fn two_preagg_batch_is_sync(ctx: &CTwoPreaggCtx) -> bool {
    ctx.batch.is_null() || unsafe { (*ctx.batch.cast::<TwoPreaggBatchBox>()).threads < 2 }
}

/// Preserves `w26-opt-preagg-soa-and-rollup` pass/sel scratch buffer reuse across granules.
pub(crate) unsafe fn two_preagg_batch_sel_scratch(
    ctx: &mut CTwoPreaggCtx,
    ncells: u32,
    pass_out: &mut *mut bool,
    sel_out: &mut *mut u32,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `ctx.batch` is a valid `TwoPreaggBatchBox`.
    unsafe {
        let batch = &mut *ctx.batch.cast::<TwoPreaggBatchBox>();
        if ncells > batch.pass_cap {
            let ncap = ncells.max(batch.pass_cap.saturating_mul(2));
            let nb = sift_f2pg_two_mcxt_alloc(ctx.gcx, ncap as usize, 0, false, err).cast::<bool>();
            let ns = sift_f2pg_two_mcxt_alloc(
                ctx.gcx,
                (ncap as usize) * size_of::<u32>(),
                0,
                false,
                err,
            )
            .cast::<u32>();
            if err_failed(err) {
                return;
            }
            if !batch.pass_buf.is_null() {
                sift_f2pg_two_pfree(batch.pass_buf.cast::<c_void>());
                sift_f2pg_two_pfree(batch.sel_buf.cast::<c_void>());
            }
            batch.pass_buf = nb;
            batch.sel_buf = ns;
            batch.pass_cap = ncap;
            sift_f2pg_two_rstat_inc(6, 1);
        }
        *pass_out = batch.pass_buf;
        *sel_out = batch.sel_buf;
    }
}

unsafe fn release_gran(f_ptr: *mut TwoFoldGran, err: *mut SiftErrBuf) {
    if f_ptr.is_null() {
        return;
    }
    // SAFETY: `f_ptr` was created via `Box::into_raw` in `two_preagg_batch_add`.
    unsafe {
        let f = Box::from_raw(f_ptr);
        preagg_span_unref(f.gran.span);
        if !f.shared_comp.is_null() {
            two_shared_comp_unref(f.shared_comp);
        } else if !f.comp.gran.is_null() {
            preagg_span_unref((*f.comp.gran).span);
        }
        two_shared_sel_unref(f.shared_sel);
        for i in 0..TWO_MAX_KEYS {
            two_shared_dim_unref(f.shared_dim[i]);
        }
        for k in 0..(f.nsets.max(0) as usize) {
            two_shared_dist_unref(f.shared_dist[k]);
        }
        if !f.cx.is_null() {
            let _ = sift_host_pg_mcxt_delete(f.cx, err);
        }
    }
}

unsafe fn merge_gran(ctx: &mut CTwoPreaggCtx, f_ptr: *mut TwoFoldGran, err: *mut SiftErrBuf) {
    // SAFETY: `f_ptr` is valid.
    unsafe {
        let old = sift_f2pg_two_mcxt_switch((*f_ptr).cx);
        sift_f2pg_two_err_op(0, ptr::null(), err);
        if !err_failed(err) {
            fold_gran(ctx, &*f_ptr, err);
        }
        sift_f2pg_two_mcxt_switch(old);
        release_gran(f_ptr, err);
    }
}

unsafe fn run_batch(batch: &mut TwoPreaggBatchBox, err: *mut SiftErrBuf) {
    let nw = batch.threads.min(batch.n as i32);
    batch.next.store(0, Ordering::Release);
    for i in 0..(batch.n as usize) {
        batch.ready[i].store(0, Ordering::Release);
    }
    // SAFETY: `batch.ctx` and queued granules are valid; `batch_worker` is PG-free.
    unsafe {
        if batch.can_reduce && batch.n > 1 {
            let nwu = nw.max(0) as usize;
            if batch.workers.len() < nwu {
                batch.workers.resize_with(nwu, TwoParWorkerState::new);
            }
            for w in batch.workers.iter_mut().take(nwu) {
                w.reset();
            }
            batch.nworkers_prepared = nw;
            let raw = (batch as *mut TwoPreaggBatchBox).cast::<c_void>();
            sift_par_pool_start(nw, batch_worker, batch_stop, raw);
            sift_f2pg_two_par_pool_wait(err);
            if err_failed(err) {
                return;
            }
            let ctx = &mut *batch.ctx;
            for w in batch.workers.iter().take(nwu) {
                let ng = w.ngroups as u32;
                if ng > 0 {
                    let wkeys = if w.raw_keys.is_empty() {
                        ptr::null()
                    } else {
                        w.raw_keys.as_ptr().cast::<CTwoKeyValue>()
                    };
                    let wvalid = if w.valids.is_empty() {
                        ptr::null()
                    } else {
                        w.valids.as_ptr()
                    };
                    let wacc = if w.raw_accs.is_empty() {
                        ptr::null()
                    } else {
                        w.raw_accs.as_ptr().cast::<CAggAcc>()
                    };
                    two_preagg_emit_reduced(ctx, wkeys, wvalid, wacc, ng, err);
                    if err_failed(err) {
                        return;
                    }
                    sift_f2pg_two_rstat_inc(7, w.reduced_cells);
                    sift_f2pg_two_rstat_inc(8, u64::from(ng));
                }
            }
            for i in 0..(batch.n as usize) {
                let f = batch.gran[i];
                batch.gran[i] = ptr::null_mut();
                if !(*f).reduced {
                    merge_gran(ctx, f, err);
                    if err_failed(err) {
                        return;
                    }
                } else {
                    if (*f).bind.has_dist {
                        let fr = &*f;
                        let cd = &(*fr.bind.pp).cube[fr.bind.cube as usize] as *const _
                            as *const CSiftPreaggCubeDesc;
                        let mut o: CSiftF2GranOffer = core::mem::zeroed();
                        o.g = fr.g;
                        o.gd = (&raw const fr.gd).cast();
                        let old = sift_f2pg_two_mcxt_switch(fr.cx);
                        sift_f2pg_two_err_op(0, ptr::null(), err);
                        if !err_failed(err) {
                            ctx.pb = fr.bind;
                            ctx.comp_ix = fr.comp;
                            two_preagg_fold_dist(ctx, &o, cd, fr, err);
                        }
                        sift_f2pg_two_mcxt_switch(old);
                        if err_failed(err) {
                            release_gran(f, err);
                            return;
                        }
                    }
                    release_gran(f, err);
                }
            }
            return;
        }
        if batch.n > 1 {
            let raw = (batch as *mut TwoPreaggBatchBox).cast::<c_void>();
            sift_par_pool_start(nw, batch_worker, batch_stop, raw);
        }
        let ctx = &mut *batch.ctx;
        for i in 0..(batch.n as usize) {
            while batch.ready[i].load(Ordering::Acquire) == 0 {
                if !prep_next(batch, -1) {
                    sift_f2pg_two_par_pool_wait(err);
                    if err_failed(err) {
                        return;
                    }
                    break;
                }
            }
            let f = batch.gran[i];
            batch.gran[i] = ptr::null_mut();
            merge_gran(ctx, f, err);
            if err_failed(err) {
                return;
            }
        }
        if sift_par_pool_busy() {
            sift_f2pg_two_par_pool_wait(err);
        }
    }
}

pub(crate) unsafe fn two_preagg_batch_flush_rs(ctx: &mut CTwoPreaggCtx, err: *mut SiftErrBuf) {
    if ctx.batch.is_null() {
        return;
    }
    // SAFETY: `ctx.batch` is a live `TwoPreaggBatchBox`.
    unsafe {
        let batch = &mut *ctx.batch.cast::<TwoPreaggBatchBox>();
        if batch.n == 0 {
            let untouched = !ctx.progress.used_fallback
                && (*(*ctx.u).stats).grans_preagg == ctx.progress.grans0;
            if !ctx.ext.is_null() && (*ctx.ext).bail_no_cube && untouched && ctx.gran_data_rejected
            {
                ctx.progress.gran_bailed = true;
            }
            return;
        }
        let bind = ctx.pb;
        let comp = ctx.comp_ix;
        let use_month_cells = ctx.use_month_cells;
        let has_const_month = ctx.has_const_month;
        let const_month = ctx.const_month;
        run_batch(batch, err);
        // Equivalent to PG_FINALLY: always drain worker pool and release any remaining granules.
        if sift_par_pool_busy() {
            batch_stop((batch as *mut TwoPreaggBatchBox).cast::<c_void>());
            sift_par_pool_drain();
        }
        let mut cleanup_eb = SiftErrBuf::uninit_header();
        for i in 0..(batch.n as usize) {
            if !batch.gran[i].is_null() {
                let f = batch.gran[i];
                batch.gran[i] = ptr::null_mut();
                release_gran(f, cleanup_eb.as_mut_ptr());
            }
        }
        ctx.pb = bind;
        ctx.comp_ix = comp;
        ctx.use_month_cells = use_month_cells;
        ctx.has_const_month = has_const_month;
        ctx.const_month = const_month;
        batch.n = 0;
        batch.bytes = 0;
    }
}

/// Flushes queued granules in `TwoPreaggBatch` (`two_preagg_batch_flush`).
///
/// # Safety
/// `arg` (`TwoPreaggCtx *`) and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_preagg_batch_flush(
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = crate::ffi_guard!(err, {
        if !arg.is_null() {
            // SAFETY: `arg` is `TwoPreaggCtx *`.
            unsafe { two_preagg_batch_flush_rs(&mut *arg.cast::<CTwoPreaggCtx>(), err) };
        }
        Ok(())
    });
    err_status(err)
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn two_preagg_batch_add(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    gran: &CPreaggGran,
    nmatch: u32,
    pass: *mut bool,
    sel: *mut u32,
    nsel: u32,
    shared_sel: *mut TwoSharedSel,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `ctx`, `ctx.batch`, `o` are valid.
    unsafe {
        let batch_ptr = ctx.batch.cast::<TwoPreaggBatchBox>();
        let sync_only = (*batch_ptr).threads < 2;
        let budget = (*batch_ptr).budget;
        let key_mask = (*batch_ptr).key_mask;
        let offer = &*o;
        let gd = if offer.gd.is_null() {
            core::mem::zeroed()
        } else {
            *offer.gd.cast::<CSiftGranuleDesc>()
        };
        let mut f = Box::new(TwoFoldGran {
            cx: sift_f2pg_two_mcxt_current(),
            bind: ctx.pb,
            comp: ctx.comp_ix,
            shared_comp: ctx.shared_comp.cast::<TwoSharedComp>(),
            shared_sel,
            gran: *gran,
            gd,
            g: offer.g,
            nmatch,
            matches: ptr::null_mut(),
            use_month_cells: ctx.use_month_cells,
            has_const_month: ctx.has_const_month,
            const_month: ctx.const_month,
            pass,
            sel,
            nsel,
            null_sub_zero_mask: ctx.null_sub_zero_mask,
            reduced: false,
            dist_off: 0,
            dist_bytes: ptr::null(),
            acc: ptr::null_mut(),
            acc_ok: ptr::null_mut(),
            lookup: ptr::null_mut(),
            month_rows: ptr::null_mut(),
            month_count: ptr::null_mut(),
            month_stride: 0,
            key_mask,
            nkeys: key_mask.count_ones() as i32,
            key_valid: ptr::null_mut(),
            key_ok: ptr::null_mut(),
            keys: ptr::null_mut(),
            shared_dim: [ptr::null_mut(); TWO_MAX_KEYS],
            sets: ptr::null_mut(),
            values: ptr::null_mut(),
            nsets: 0,
            set_slot: [[-1; TWO_DIST_BINS]; TWO_MAX_DIST],
            input: [TwoDistInput::default(); TWO_MAX_DIST * TWO_DIST_BINS],
            shared_dist: [ptr::null_mut(); TWO_MAX_DIST * TWO_DIST_BINS],
        });
        let cd = &(*f.bind.pp).cube[f.bind.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        let read_rel = if !gran.rel.is_null() {
            gran.rel
        } else {
            offer.rel
        };
        let read_gen = if !f.bind.record.is_null() {
            (*f.bind.record).link.derived_gen
        } else {
            (*offer.desc.cast::<CSiftPartDesc>()).part_gen
        };
        let read_slot = stored_slot(f.bind.record, offer.g);
        let lookup = !ctx.ext.is_null() && (*ctx.ext).lookup_dims != 0;
        if ctx.range_dim >= 0 && !ctx.use_month_cells {
            if sync_only {
                f.matches = ctx.match_rows;
            } else {
                f.matches = sift_f2pg_two_mcxt_alloc(
                    ptr::null_mut(),
                    (nmatch as usize) * size_of::<u32>(),
                    0,
                    false,
                    err,
                )
                .cast::<u32>();
                if err_failed(err) {
                    return false;
                }
                if nmatch > 0 {
                    ptr::copy_nonoverlapping(ctx.match_rows, f.matches, nmatch as usize);
                }
            }
        }
        two_preagg_init_dist(&mut f, &*cd, ctx);
        if !ctx.shared.is_null() && !shared_sel.is_null() {
            for k in 0..(f.nsets as usize) {
                f.shared_dist[k] = two_preagg_shared_dist_get(
                    ctx,
                    cd,
                    gran,
                    read_rel,
                    read_gen,
                    read_slot,
                    f.input[k].dim,
                    f.input[k].bin,
                    f.input[k].cap,
                    shared_sel,
                    budget,
                    err,
                );
                if err_failed(err) {
                    return false;
                }
            }
        }
        let mut nvalues = 0u64;
        let span = two_preagg_read_dist(&mut f, &*cd, budget, &mut nvalues, err);
        if err_failed(err) {
            return false;
        }
        if f.use_month_cells {
            f.month_stride = (*(*(*ctx.u).pipe).dim[ctx.range_dim as usize]).nrng;
        }
        let nmonth = u64::from(gran.ncells) * u64::from(f.month_stride);
        two_preagg_shared_attach_dims(ctx, &mut f, cd, read_rel, read_gen, read_slot, err);
        if err_failed(err) {
            return false;
        }
        let nkeys = u64::from(gran.ncells) * (f.nkeys as u64);
        let nacc = u64::from(gran.ncells) * ((*ctx.outer_spec).naggs as u64);
        let nsets = if !f.dist_bytes.is_null() {
            u64::from(gran.ncells) * (f.nsets as u64)
        } else {
            0
        };
        let bytes = two_preagg_gran_bytes(
            span,
            u64::from(gran.ncells),
            nacc,
            nsets,
            nvalues,
            lookup,
            size_of::<[u32; TWO_STAR_MAX_DIMS]>() as u64,
            nmonth,
            nkeys,
            !f.comp.gran.is_null() && f.shared_comp.is_null(),
            f.comp.mask,
            u64::from(f.nmatch),
            size_of::<CAggAcc>() as u64,
            size_of::<TwoDistSet>() as u64,
            size_of::<TwoFoldGran>() as u64,
            size_of::<CTwoKeyValue>() as u64,
            TWO_MEM_INIT_BLOCK,
        );
        if ((*batch_ptr).n as usize) == TWO_FOLD_GRANULES || bytes + (*batch_ptr).bytes > budget {
            two_preagg_batch_flush_rs(ctx, err);
            if err_failed(err) {
                return false;
            }
        }
        if sync_only || bytes > budget {
            fold_gran(ctx, &f, err);
            return false;
        }
        if !f.shared_sel.is_null() && (lookup || f.use_month_cells) {
            f.pass = sift_f2pg_two_mcxt_alloc(ptr::null_mut(), gran.ncells as usize, 0, false, err)
                .cast::<bool>();
            f.sel = sift_f2pg_two_mcxt_alloc(
                ptr::null_mut(),
                (nsel.max(1) as usize) * size_of::<u32>(),
                0,
                false,
                err,
            )
            .cast::<u32>();
            if err_failed(err) {
                return false;
            }
            ptr::copy_nonoverlapping(pass, f.pass, gran.ncells as usize);
            if nsel > 0 {
                ptr::copy_nonoverlapping(sel, f.sel, nsel as usize);
            }
            f.shared_sel = ptr::null_mut();
        } else if !f.shared_sel.is_null() {
            two_shared_sel_ref(f.shared_sel);
        }
        if !f.gran.span.is_null() {
            preagg_span_ref(f.gran.span);
        } else if f.gran.borrowed && f.gran.ncells > 0 {
            let cell_bytes = (f.gran.ncells as usize) * pag_cell_size(&*cd);
            let copy = sift_f2pg_two_mcxt_alloc(ptr::null_mut(), cell_bytes, 0, false, err);
            if err_failed(err) {
                return false;
            }
            ptr::copy_nonoverlapping(f.gran.cells.cast::<u8>(), copy.cast::<u8>(), cell_bytes);
            f.gran.cells = copy;
            f.gran.borrowed = false;
            sift_f2pg_two_rstat_inc(9, 1);
        }
        if !f.shared_comp.is_null() {
            two_shared_comp_ref(f.shared_comp);
        } else if !f.comp.gran.is_null() && !(*f.comp.gran).span.is_null() {
            preagg_span_ref((*f.comp.gran).span);
        } else if !f.comp.gran.is_null() && (*f.comp.gran).borrowed && (*f.comp.gran).ncells > 0 {
            let cgran =
                sift_f2pg_two_mcxt_alloc(ptr::null_mut(), size_of::<CPreaggGran>(), 0, false, err)
                    .cast::<CPreaggGran>();
            let cell_bytes = ((*f.comp.gran).ncells as usize) * pag_cell_size(&*f.comp.cd);
            let copy = sift_f2pg_two_mcxt_alloc(ptr::null_mut(), cell_bytes, 0, false, err);
            if err_failed(err) {
                return false;
            }
            *cgran = *f.comp.gran;
            ptr::copy_nonoverlapping(
                (*f.comp.gran).cells.cast::<u8>(),
                copy.cast::<u8>(),
                cell_bytes,
            );
            (*cgran).cells = copy;
            (*cgran).borrowed = false;
            f.comp.gran = cgran;
            sift_f2pg_two_rstat_inc(9, 1);
        }
        for i in 0..TWO_MAX_KEYS {
            two_shared_dim_ref(f.shared_dim[i]);
        }
        for k in 0..(f.nsets as usize) {
            two_shared_dist_ref(f.shared_dist[k]);
        }
        f.acc = sift_f2pg_two_mcxt_alloc(
            ptr::null_mut(),
            (nacc as usize) * size_of::<CAggAcc>(),
            0,
            false,
            err,
        )
        .cast::<CAggAcc>();
        f.acc_ok = sift_f2pg_two_mcxt_alloc(ptr::null_mut(), gran.ncells as usize, 0, false, err)
            .cast::<bool>();
        use crate::r3_f2as_ffi::agg_two_core_ffi::abi::alloc_typed_mcxt;
        if lookup {
            f.lookup = alloc_typed_mcxt::<[u32; TWO_STAR_MAX_DIMS]>(
                ptr::null_mut(),
                gran.ncells as usize,
                0,
                false,
                err,
            );
        }
        if nmonth != 0 {
            f.month_rows = alloc_typed_mcxt::<u32>(ptr::null_mut(), nmonth as usize, 0, false, err);
            f.month_count =
                alloc_typed_mcxt::<u32>(ptr::null_mut(), gran.ncells as usize, 0, false, err);
        }
        if nkeys != 0 {
            f.keys = alloc_typed_mcxt::<CTwoKeyValue>(
                ptr::null_mut(),
                nkeys as usize,
                align_of::<CTwoKeyValue>(),
                false,
                err,
            );
            f.key_valid =
                alloc_typed_mcxt::<u32>(ptr::null_mut(), gran.ncells as usize, 0, false, err);
            f.key_ok =
                alloc_typed_mcxt::<bool>(ptr::null_mut(), gran.ncells as usize, 0, false, err);
        }
        if nsets != 0 {
            f.sets = alloc_typed_mcxt::<TwoDistSet>(ptr::null_mut(), nsets as usize, 0, false, err);
            f.values =
                alloc_typed_mcxt::<i64>(ptr::null_mut(), nvalues.max(1) as usize, 0, false, err);
        }
        if err_failed(err) {
            release_gran(Box::into_raw(f), err);
            return false;
        }
        let batch = &mut *batch_ptr;
        batch.gran[batch.n as usize] = Box::into_raw(f);
        batch.n += 1;
        batch.bytes += bytes;
        true
    }
}
