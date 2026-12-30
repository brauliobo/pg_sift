use super::par::*;
use super::try_gran::{two_preagg_emit_reduced, two_preagg_fold_dist};
use crate::common::{err_failed, err_status, sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::source::totals::CAggAcc;
use crate::two::core::abi::{
    CMemoryContextCallback, CTwoKeyValue, CTwoPreaggCtx, TWO_AGGA_SUM_F64_ROW, TWO_DIST_BINS,
    TWO_MAX_AGGS, TWO_MAX_DIST, TWO_MAX_KEYS, TWO_MEM_INIT_BLOCK, TWO_PG_C_COLL,
    TWO_PG_DEFAULT_COLL, TWO_STAR_MAX_DIMS, preagg_span_ref, preagg_span_unref, stored_slot,
};
use crate::two::core::pg::{
    sift_f2agg_mcxt_create, sift_f2pg_two_agg_par_meta, sift_f2pg_two_exact_float,
    sift_f2pg_two_mcxt_alloc, sift_f2pg_two_mcxt_current, sift_f2pg_two_mcxt_reg_cb,
    sift_f2pg_two_par_pool_wait, sift_f2pg_two_pfree, sift_f2pg_two_rstat_inc,
    sift_f2pg_two_work_mem_budget,
};
use crate::two::shared::cache::{
    TwoSharedComp, TwoSharedSel, two_preagg_init_dist, two_preagg_read_dist,
    two_preagg_shared_attach_dims, two_preagg_shared_dist_get, two_shared_comp_ref,
    two_shared_comp_unref, two_shared_dim_ref, two_shared_dim_unref, two_shared_dist_ref,
    two_shared_dist_unref, two_shared_sel_ref, two_shared_sel_unref,
};
use core::ffi::c_int;
use core::mem::{align_of, size_of};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_preagg::par_reduce::{can_worker_reduce_keys, two_preagg_gran_bytes};
use sift_f2_agg::two_preagg::worker_pool::TwoParWorkerState;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
fn can_worker_reduce(ctx: &CTwoPreaggCtx, key_mask: u32) -> bool {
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
            let (mut is_gen, mut ext, mut ovf, mut op) = (false, false, false, 0u8);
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
pub(crate) unsafe fn two_preagg_batch_init(ctx: *mut CTwoPreaggCtx) {
    let _: Result<(), sift_host::SiftError> = (|| {
        if ctx.is_null() {
            return Ok(());
        }
        unsafe {
            let cr = &mut *ctx;
            let exact_float = sift_f2pg_two_exact_float();
            let mut threads = (crate::host().sift_par_pool_threads)();
            let naggs = (*cr.outer_spec).naggs.clamp(0, TWO_MAX_AGGS as c_int) as usize;
            let mut agg_op = [0u8; TWO_MAX_AGGS];
            let mut agg_nan = [0u8; TWO_MAX_AGGS];
            for j in 0..naggs {
                let (mut is_gen, mut ext, mut ovf) = (false, false, false);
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
                cx_pool: Vec::with_capacity(TWO_FOLD_GRANULES + 1),
            });
            let raw = (&mut *bx) as *mut TwoPreaggBatchBox;
            bx.cb.arg = raw.cast();
            let leaked = Box::into_raw(bx);
            sift_f2pg_two_mcxt_reg_cb(cr.gcx, &raw mut (*leaked).cb);
            cr.batch = leaked.cast();
        }
        Ok(())
    })();
}
#[inline]
pub(crate) fn two_preagg_batch_is_sync(ctx: &CTwoPreaggCtx) -> bool {
    ctx.batch.is_null() || unsafe { (*ctx.batch.cast::<TwoPreaggBatchBox>()).threads < 2 }
}
pub(crate) unsafe fn two_preagg_batch_sel_scratch(
    ctx: &mut CTwoPreaggCtx,
    ncells: u32,
    pass_out: &mut *mut bool,
    sel_out: &mut *mut u32,
    err: *mut SiftErrBuf,
) {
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
            return_on_error!(err);
            if !batch.pass_buf.is_null() {
                sift_f2pg_two_pfree(batch.pass_buf.cast());
                sift_f2pg_two_pfree(batch.sel_buf.cast());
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
pub(crate) unsafe fn two_preagg_batch_acquire_cx(
    ctx: &mut CTwoPreaggCtx,
    err: *mut SiftErrBuf,
) -> *mut HostMemCtx {
    unsafe {
        if !ctx.batch.is_null() {
            let batch = &mut *ctx.batch.cast::<TwoPreaggBatchBox>();
            if let Some(cx) = batch.cx_pool.pop() {
                let _ = sift_host_pg_mcxt_reset(cx, err);
                return cx;
            }
        }
        sift_f2agg_mcxt_create(ctx.gcx, c"sift agg two preagg granule".as_ptr(), err)
    }
}
pub(crate) unsafe fn two_preagg_batch_return_cx(
    ctx: &mut CTwoPreaggCtx,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) {
    if cx.is_null() {
        return;
    }
    unsafe {
        if !ctx.batch.is_null() {
            let batch = &mut *ctx.batch.cast::<TwoPreaggBatchBox>();
            if batch.cx_pool.len() < TWO_FOLD_GRANULES + 1 {
                batch.cx_pool.push(cx);
                return;
            }
        }
        let _ = sift_host_pg_mcxt_delete(cx, err);
    }
}
unsafe fn release_gran(
    batch: &mut TwoPreaggBatchBox,
    f_ptr: *mut TwoFoldGran,
    err: *mut SiftErrBuf,
) {
    let Some(f) = (unsafe { sift_pg_base::guard::take_raw_box(f_ptr) }) else {
        return;
    };
    unsafe {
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
            if batch.cx_pool.len() < TWO_FOLD_GRANULES + 1 {
                batch.cx_pool.push(f.cx);
            } else {
                let _ = sift_host_pg_mcxt_delete(f.cx, err);
            }
        }
    }
}
unsafe fn merge_gran(
    batch: &mut TwoPreaggBatchBox,
    ctx: &mut CTwoPreaggCtx,
    f_ptr: *mut TwoFoldGran,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch((*f_ptr).cx);
        let _ = sift_pg_f2_storage::storage::leaf::primitives::check_for_interrupts(err);
        if !err_failed(err) {
            fold_gran(ctx, &*f_ptr, err);
        }
        drop(_old_mcxt);
        release_gran(batch, f_ptr, err);
    }
}
unsafe fn run_batch(batch: &mut TwoPreaggBatchBox, err: *mut SiftErrBuf) {
    let nw = batch.threads.min(batch.n as i32);
    batch.next.store(0, Ordering::Release);
    for i in 0..(batch.n as usize) {
        batch.ready[i].store(0, Ordering::Release);
    }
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
            let raw = core::ptr::from_mut(batch).cast();
            (crate::host().sift_par_pool_start)(nw, batch_worker, batch_stop, raw);
            sift_f2pg_two_par_pool_wait(err);
            return_on_error!(err);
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
                    return_on_error!(err);
                    sift_f2pg_two_rstat_inc(7, w.reduced_cells);
                    sift_f2pg_two_rstat_inc(8, u64::from(ng));
                }
            }
            for i in 0..(batch.n as usize) {
                let f = batch.gran[i];
                batch.gran[i] = ptr::null_mut();
                if !(*f).reduced {
                    merge_gran(batch, ctx, f, err);
                    return_on_error!(err);
                } else {
                    if (*f).bind.has_dist {
                        let fr = &*f;
                        let cd = &(*fr.bind.pp).cube[fr.bind.cube as usize] as *const _
                            as *const CSiftPreaggCubeDesc;
                        let o = CSiftF2GranOffer {
                            g: fr.g,
                            gd: (&raw const fr.gd).cast(),
                            ..Default::default()
                        };
                        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(fr.cx);
                        let _ = sift_pg_f2_storage::storage::leaf::primitives::check_for_interrupts(
                            err,
                        );
                        if !err_failed(err) {
                            ctx.pb = fr.bind;
                            ctx.comp_ix = fr.comp;
                            two_preagg_fold_dist(ctx, &o, cd, fr, false, err);
                        }
                        drop(_old_mcxt);
                        if err_failed(err) {
                            release_gran(batch, f, err);
                            return;
                        }
                    }
                    release_gran(batch, f, err);
                }
            }
            return;
        }
        if batch.n > 1 {
            let raw = core::ptr::from_mut(batch).cast();
            (crate::host().sift_par_pool_start)(nw, batch_worker, batch_stop, raw);
        }
        let ctx = &mut *batch.ctx;
        for i in 0..(batch.n as usize) {
            while batch.ready[i].load(Ordering::Acquire) == 0 {
                if !prep_next(batch, -1) {
                    sift_f2pg_two_par_pool_wait(err);
                    return_on_error!(err);
                    break;
                }
            }
            let f = batch.gran[i];
            batch.gran[i] = ptr::null_mut();
            merge_gran(batch, ctx, f, err);
            return_on_error!(err);
        }
        if (crate::host().sift_par_pool_busy)() {
            sift_f2pg_two_par_pool_wait(err);
        }
    }
}
pub(crate) unsafe fn two_preagg_batch_flush_rs(ctx: &mut CTwoPreaggCtx, err: *mut SiftErrBuf) {
    if ctx.batch.is_null() {
        return;
    }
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
        let (bind, comp, use_month_cells) = (ctx.pb, ctx.comp_ix, ctx.use_month_cells);
        let (has_const_month, const_month) = (ctx.has_const_month, ctx.const_month);
        run_batch(batch, err);
        if (crate::host().sift_par_pool_busy)() {
            batch_stop(core::ptr::from_mut(batch).cast());
            (crate::host().sift_par_pool_drain)();
        }
        let mut cleanup_eb = SiftErrBuf::uninit_header();
        for i in 0..(batch.n as usize) {
            if !batch.gran[i].is_null() {
                let f = batch.gran[i];
                batch.gran[i] = ptr::null_mut();
                release_gran(batch, f, cleanup_eb.as_mut_ptr());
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
pub unsafe extern "C" fn sift_rs_two_preagg_batch_flush(
    arg: *mut CTwoPreaggCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _ = {
            let _f = || {
                if !arg.is_null() {
                    two_preagg_batch_flush_rs(&mut *arg, err);
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        err_status(err)
    }
}
unsafe fn batch_alloc<T>(n: usize, err: &mut SiftErrBuf) -> *mut T {
    unsafe { crate::two::core::abi::alloc_typed_mcxt(ptr::null_mut(), n, 0, false, err) }
}
pub(crate) unsafe fn two_preagg_batch_add(
    ctx: &mut CTwoPreaggCtx,
    offer: &CSiftF2GranOffer,
    gran: &CPreaggGran,
    nmatch: u32,
    pass: *mut bool,
    sel: *mut u32,
    nsel: u32,
    shared_sel: *mut TwoSharedSel,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        let batch_ptr = ctx.batch.cast::<TwoPreaggBatchBox>();
        let sync_only = (*batch_ptr).threads < 2;
        let (budget, key_mask) = ((*batch_ptr).budget, (*batch_ptr).key_mask);
        let gd = if offer.gd.is_null() {
            sift_pg_base::zero::FromZeros::new_zeroed()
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
            null_sub_overrides: ctx.null_sub_overrides,
            null_sub_noverrides: ctx.null_sub_noverrides,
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
                return_on_error!(err, false);
                if nmatch > 0 {
                    sift_pg_base::guard::copy_opt(ctx.match_rows, f.matches, nmatch as usize);
                }
            }
        }
        two_preagg_init_dist(&mut f, &*cd, ctx);
        if !ctx.shared.is_null() && !shared_sel.is_null() {
            for k in 0..(f.nsets as usize) {
                f.shared_dist[k] = two_preagg_shared_dist_get(
                    ctx,
                    &*cd,
                    gran,
                    read_rel.cast(),
                    read_gen,
                    read_slot,
                    f.input[k].dim,
                    f.input[k].bin,
                    f.input[k].cap,
                    shared_sel,
                    budget,
                    err,
                );
                return_on_error!(err, false);
            }
        }
        let mut nvalues = 0u64;
        let span = two_preagg_read_dist(&mut f, &*cd, budget, &mut nvalues, err);
        return_on_error!(err, false);
        if f.use_month_cells {
            f.month_stride = (*(*(*ctx.u).pipe).dim[ctx.range_dim as usize]).nrng;
        }
        let nmonth = u64::from(gran.ncells) * u64::from(f.month_stride);
        two_preagg_shared_attach_dims(
            ctx,
            &mut f,
            cd,
            read_rel.cast(),
            read_gen,
            read_slot,
            &mut *err,
        );
        return_on_error!(err, false);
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
            return_on_error!(err, false);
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
            return_on_error!(err, false);
            sift_pg_base::guard::copy_opt(pass, f.pass, gran.ncells as usize);
            if nsel > 0 {
                sift_pg_base::guard::copy_opt(sel, f.sel, nsel as usize);
            }
            f.shared_sel = ptr::null_mut();
        } else if !f.shared_sel.is_null() {
            two_shared_sel_ref(f.shared_sel);
        }
        if !f.gran.span.is_null() {
            preagg_span_ref(f.gran.span);
        } else if f.gran.borrowed && f.gran.ncells > 0 {
            let cell_bytes = (f.gran.ncells as usize) * (*cd).cell_size();
            let copy = sift_f2pg_two_mcxt_alloc(ptr::null_mut(), cell_bytes, 0, false, err);
            return_on_error!(err, false);
            sift_pg_base::guard::copy_opt(f.gran.cells.cast::<u8>(), copy.cast::<u8>(), cell_bytes);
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
            let cell_bytes = ((*f.comp.gran).ncells as usize) * (*f.comp.cd).cell_size();
            let copy = sift_f2pg_two_mcxt_alloc(ptr::null_mut(), cell_bytes, 0, false, err);
            return_on_error!(err, false);
            *cgran = *f.comp.gran;
            sift_pg_base::guard::copy_opt(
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
        if lookup {
            f.lookup = batch_alloc::<[u32; TWO_STAR_MAX_DIMS]>(gran.ncells as usize, &mut *err);
        }
        if nmonth != 0 {
            f.month_rows = batch_alloc::<u32>(nmonth as usize, &mut *err);
            f.month_count = batch_alloc::<u32>(gran.ncells as usize, &mut *err);
        }
        if nkeys != 0 {
            f.keys = crate::two::core::abi::alloc_typed_mcxt::<CTwoKeyValue>(
                ptr::null_mut(),
                nkeys as usize,
                align_of::<CTwoKeyValue>(),
                false,
                &mut *err,
            );
            f.key_valid = batch_alloc::<u32>(gran.ncells as usize, &mut *err);
            f.key_ok = batch_alloc::<bool>(gran.ncells as usize, &mut *err);
        }
        if nsets != 0 {
            f.sets = batch_alloc::<TwoDistSet>(nsets as usize, &mut *err);
            f.values = batch_alloc::<i64>(nvalues.max(1) as usize, &mut *err);
        }
        if err_failed(err) {
            release_gran(&mut *batch_ptr, Box::into_raw(f), err);
            return false;
        }
        let batch = &mut *batch_ptr;
        batch.gran[batch.n as usize] = Box::into_raw(f);
        batch.n += 1;
        batch.bytes += bytes;
        true
    }
}
