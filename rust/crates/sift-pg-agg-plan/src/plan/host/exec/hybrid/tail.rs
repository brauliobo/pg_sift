use super::*;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer};
use crate::plan::host::{inlines, invoke, pg, snapshot};
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_base::pg::pg_try_call;
use sift_pg_sys::pg::{GetMemoryChunkSpace, ReinitializeParallelWorkers, ReleaseBuffer};

use crate::plan::node::direct;

use sift_pg_agg_abi::sys::hybrid_driver::{
    SiftHybridBatchCheck, SiftHybridHeapCheck, SiftHybridHitFn, SiftHybridPageFn, SiftHybridSink,
};
use sift_pg_agg_exec::abi::spec::{HybridParSbFn, HybridRecheckFn, HybridVerFn};
unsafe extern "C" {
    static sift_ap_hyb_vetted_later: SiftHybridHeapCheck;
    static sift_ap_hyb_heap_chk: SiftHybridHeapCheck;
    static sift_ap_hyb_vis_batch: SiftHybridBatchCheck;
    static sift_ap_hyb_next_hit: SiftHybridHitFn;
    static sift_ap_hyb_next_cand: SiftHybridHitFn;
    static sift_ap_hyb_match_pages: SiftHybridPageFn;
    static sift_ap_hyb_par_hit: SiftHybridHitFn;
    static sift_ap_hyb_fold_sink: SiftHybridSink;
    static sift_ap_hyb_iter_page: SiftHybridPageFn;
    static sift_ap_hyb_row_sink: SiftHybridSink;
    static sift_ap_hyb_or_scan: SiftHybridSink;
    static sift_ap_hyb_or_agg: SiftHybridSink;
    static sift_ap_hyb_agg_recheck: HybridRecheckFn;
    static sift_ap_hyb_par_sb: HybridParSbFn;
    static sift_ap_hyb_ver_a: HybridVerFn;
    static sift_ap_hyb_ver_b: HybridVerFn;
    static sift_ap_hyb_ver_pt: HybridVerFn;
    static sift_ap_hyb_ver_rest: HybridVerFn;
}

struct HybHostFns {
    ver_a: HybridVerFn,
    ver_b: HybridVerFn,
    ver_pt: HybridVerFn,
    ver_rest: HybridVerFn,
    par_sb: HybridParSbFn,
    recheck: HybridRecheckFn,
    fold: SiftHybridSink,
    row: SiftHybridSink,
    or_scan: SiftHybridSink,
    or_agg: SiftHybridSink,
}

fn hyb_host() -> HybHostFns {
    unsafe {
        HybHostFns {
            ver_a: sift_ap_hyb_ver_a,
            ver_b: sift_ap_hyb_ver_b,
            ver_pt: sift_ap_hyb_ver_pt,
            ver_rest: sift_ap_hyb_ver_rest,
            par_sb: sift_ap_hyb_par_sb,
            recheck: sift_ap_hyb_agg_recheck,
            fold: sift_ap_hyb_fold_sink,
            row: sift_ap_hyb_row_sink,
            or_scan: sift_ap_hyb_or_scan,
            or_agg: sift_ap_hyb_or_agg,
        }
    }
}

fn hyb_ver(flags: u32) -> HybridVerFn {
    let h = hyb_host();
    match flags.min(3) {
        0 => h.ver_a,
        1 => h.ver_b,
        2 => h.ver_pt,
        _ => h.ver_rest,
    }
}

fn hyb_or_sink(agg: bool) -> SiftHybridSink {
    let h = hyb_host();
    if agg { h.or_agg } else { h.or_scan }
}

fn hyb_par_sb() -> HybridParSbFn {
    hyb_host().par_sb
}

fn hyb_agg_recheck() -> HybridRecheckFn {
    hyb_host().recheck
}

enum ColumnDatum<'a> {
    Null(bool),
    Tagged,
    Text(&'a [u8]),
    Binary(&'a [u8]),
    Float(f64),
    Integer(i64),
}

fn handle_col_view_datum(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    let row = a.flags as usize;
    let ty = a.count as u32;
    // SAFETY: this operation supplies a live ColView and an in-range row. Only the
    // column selected by the type is populated for non-null, untagged values.
    let value = unsafe {
        let view = &*a.input.cast::<ColView>();
        let tagged = !view.tag.is_null() && *view.tag.add(row) != 0;
        if !view.isnull.is_null() && *view.isnull.add(row) {
            ColumnDatum::Null(!tagged)
        } else if tagged {
            ColumnDatum::Tagged
        } else {
            match ty {
                25 | 1043 | 2950 | 1009 | 1007 | 1016 => {
                    let len = if ty == 2950 { 16 } else { *view.slen.add(row) as usize };
                    let bytes = sift_pg_base::guard::opt_slice((*view.s.add(row)).cast(), len);
                    if matches!(ty, 25 | 1043) { ColumnDatum::Text(bytes) } else { ColumnDatum::Binary(bytes) }
                }
                700 | 701 => ColumnDatum::Float(*view.f.add(row)),
                _ => ColumnDatum::Integer(*view.i.add(row)),
            }
        }
    };
    let datum = match value {
        ColumnDatum::Null(accepted) => {
            *a = crate::plan::host::operations::ApStarExec::default().with_u(&[u64::from(accepted), 1]);
            return Ok(true);
        }
        ColumnDatum::Tagged => {
            a.action = 0;
            return Ok(true);
        }
        ColumnDatum::Text(bytes) => direct::cstring_to_text(bytes)? as u64,
        ColumnDatum::Binary(bytes) => {
            let copy = pg::alloc(bytes.len() as u64)?;
            // SAFETY: a fresh allocation of precisely the source length.
            unsafe { sift_pg_base::guard::write_slice(copy.cast(), bytes) };
            crate::pg::p2u(copy)
        }
        ColumnDatum::Float(value) if ty == 700 => sift_pg_base::pg::float4::datum(value) as u64,
        ColumnDatum::Float(value) => value.to_bits(),
        ColumnDatum::Integer(value) if ty == 1700 => direct::scaled_numeric(value as u64, value >> 63, a.index as i32)?,
        ColumnDatum::Integer(value) => unsafe { pg_try_call(|| group_int_datum(ty, value)) }?,
    };
    *a = crate::plan::host::operations::ApStarExec::default().with_u(&[1, 0, datum]);
    Ok(true)
}

fn handle_rank_and_par(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    let p0 = a.state;
    let p1 = a.input;
    let p2 = a.context.cast::<u8>();
    let p3 = a.output;

    match a.value {
        1 => {
            let hp = a.hybrid_fields();
            let hs = hp.heapslot.get();
            if a.flags == 1 {
                let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(a.context.cast()) };
                let mut d = ptr::null_mut();
                let ok = inlines::sift_rank_verify_doc(
                    hp.vis.as_ptr().cast(),
                    hs.cast(),
                    a.input.cast(),
                    true,
                    &mut d,
                    core::ptr::null_mut(),
                    a.state.cast(),
                )? && crate::plan::host::invoke::caught!(sift_plan_recheck, p3.cast(), d.cast())?;
                drop(_mcxt);
                unsafe {
                    pg_try_call(|| {
                        MemoryContextReset(p2.cast());
                    })
                }?;
                a.action = u64::from(ok);
            } else {
                a.action = u64::from(inlines::sift_rank_verify_doc(
                    hp.vis.as_ptr().cast(),
                    hs.cast(),
                    a.input.cast(),
                    a.count != 0,
                    a.context.cast(),
                    core::ptr::null_mut(),
                    a.state.cast(),
                )?);
            }
            Ok(true)
        }
        2 => {
            let hp = a.hybrid_fields();
            a.state = if a.flags == 1 {
                let mut bl: usize = 0;
                let bind = crate::plan::host::invoke::caught!(sift_par_get_bind, hp.par.as_ptr().cast(), &raw mut bl,)?;
                let sd = unsafe { pg_try_call(|| (sift_shared_dir(bind.cast())).cast::<PgNode>()) }?;
                crate::plan::host::invoke::caught!(sift_state_open_dir, p1.cast(), p2.cast(), sd.cast())?.cast()
            } else if a.flags == 2 {
                crate::plan::host::invoke::caught!(sift_state_open_shared, p1.cast(), p2.cast(), p3.cast())?.cast()
            } else {
                crate::plan::host::invoke::caught!(sift_state_open, p1.cast(), p2.cast())?.cast()
            };
            Ok(true)
        }
        3 => {
            let ver = Some(hyb_ver(a.flags as u32));
            let rk = crate::plan::host::invoke::caught!(sift_rank_begin, p1.cast(), a.index, ver, p0.cast())?;
            if a.count != 0 {
                crate::plan::host::invoke::caught!(sift_rank_ties, rk)?;
            }
            a.state = rk.cast();
            Ok(true)
        }
        4 => {
            let it = crate::plan::host::invoke::caught!(sift_iter_begin, p1.cast())?;
            if a.flags == 1 {
                crate::plan::host::invoke::caught!(
                    sift_iter_ranges,
                    it.cast(),
                    Some(sift_pg_bm25::parallel::sift_par_next_range),
                    a.hybrid_fields().par.as_ptr().cast(),
                )?;
            } else if a.flags != 0 {
                crate::plan::host::invoke::caught!(sift_iter_ranges, it.cast(), Some(hyb_par_sb()), p0.cast(),)?;
            }
            a.state = it.cast();
            Ok(true)
        }
        5 => {
            let hp = a.hybrid_fields();
            let r = unsafe {
                let check = if a.size != 0 { sift_ap_hyb_vetted_later } else { sift_ap_hyb_heap_chk };
                let run = pg_try_call(|| {
                    sift_hybrid_begin(
                        p1.cast(),
                        a.flags as c_int,
                        hp.store.cast(),
                        a.count as usize,
                        Some(check),
                        p0.cast(),
                    )
                })?;
                if a.limit & 1 != 0 {
                    sift_hybrid_set_batch_check(run.cast(), Some(sift_ap_hyb_vis_batch));
                }
                if a.limit >> 1 != 0 {
                    sift_hybrid_set_limit(run.cast(), (a.limit >> 1) as i64);
                }
                run
            };
            a.state = r.cast();
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn handle_chunk_scan(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    let run = a.input.cast();
    let arg = a.state.cast();
    let scores = a.size != 0;
    unsafe {
        match a.flags {
            0 => {
                let next = if a.count != 0 { sift_ap_hyb_next_hit } else { sift_ap_hyb_next_cand };
                a.action = u64::from(pg_try_call(|| sift_hybrid_b_chunk(run, next, arg, scores))?);
            }
            1 => {
                let matches = a.hybrid_fields().matches.as_ptr().cast();
                a.action = u64::from(pg_try_call(|| sift_hybrid_b_chunk_pages(run, sift_ap_hyb_match_pages, matches))?);
            }
            2 => {
                pg_try_call(|| sift_hybrid_b_emit(run, sift_ap_hyb_row_sink, arg))?;
                if !a.context.is_null() {
                    let tids = fd_get(a.input.cast(), FD_SIFTHYBRIDRUN_STATS_BRIDGE_TIDS);
                    let rows = fd_get(a.input.cast(), FD_SIFTHYBRIDRUN_STATS_ROWS_EMITTED);
                    pg_try_call(|| sift_rank_feedback(a.context.cast(), tids as i64, rows as i64, a.index as i64))?;
                }
            }
            3 => {
                let next = match a.count {
                    0 => sift_ap_hyb_next_hit,
                    1 => sift_ap_hyb_next_cand,
                    _ => sift_ap_hyb_par_hit,
                };
                while pg_try_call(|| sift_hybrid_b_chunk(run, next, arg, scores))? {
                    pg_try_call(|| sift_hybrid_b_emit(run, sift_ap_hyb_fold_sink, arg))?;
                }
            }
            _ => {
                while pg_try_call(|| sift_hybrid_b_chunk_pages(run, sift_ap_hyb_iter_page, arg))? {
                    pg_try_call(|| sift_hybrid_b_emit(run, sift_ap_hyb_fold_sink, arg))?;
                }
            }
        }
    }
    Ok(true)
}

fn hybrid_sink(addr: usize) -> SiftHybridSink {
    let h = hyb_host();
    if addr == h.fold as *const () as usize {
        h.fold
    } else if addr == h.row as *const () as usize {
        h.row
    } else if addr == h.or_scan as *const () as usize {
        h.or_scan
    } else {
        h.or_agg
    }
}

fn handle_store_quals(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    let p0 = a.state;
    let p2 = a.context.cast::<u8>();
    let p3 = a.output;

    if a.flags == 7 {
        let st = a.hybrid_fields().store;
        let store = invoke::live!(st.cast::<sift_pg_agg_exec::abi::spec::CSiftHybridStore>())
            .ok_or_else(|| sift_host::SiftError::invariant("hybrid store is missing"))?;
        let scan = invoke::need(store.scan_quals, "hybrid store has no scan quals")?;
        let sink = hyb_or_sink(a.count != 0);
        invoke::caught!(scan, store.arg, sink, p0.cast())?;
        return Ok(true);
    }
    let hy = invoke::live!(a.input.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>())
        .and_then(|ops| invoke::live!(ops.hybrid))
        .ok_or_else(|| sift_host::SiftError::invariant("store has no hybrid operations"))?;
    match a.flags {
        0 => {
            let es = fd_ptr(a.state.cast_const().cast(), FD_PLANSTATE_STATE);
            let snap = fd_ptr(es, FD_ESTATE_ES_SNAPSHOT);
            let begin = invoke::need(hy.fold_begin, "hybrid has no fold begin")?;
            let f = invoke::caught!(
                begin,
                p2.cast(),
                p3.cast(),
                a.slot.cast(),
                a.plan.cast(),
                snap.cast(),
                a.hybrid_fields().fstats.as_ptr().cast(),
                Some(hyb_agg_recheck()),
                p0.cast(),
            )?;
            let mut nc: c_int = 0;
            let cols_fn = invoke::need(hy.fold_cols, "hybrid has no fold cols")?;
            let cols = invoke::caught!(cols_fn, f.cast(), &raw mut nc)?;
            *a = crate::plan::host::operations::ApStarExec::default()
                .ptrs((f.cast::<PgNode>(), cols.cast_mut().cast::<PgNode>()))
                .with_u(&[nc as u32 as u64]);
        }
        1 => {
            let end = invoke::need(hy.fold_end, "hybrid has no fold end")?;
            invoke::caught!(end, p2.cast())?;
        }
        2 => {
            let batch = invoke::live!(a.output.cast::<sift_pg_agg_exec::abi::spec::CSiftHybridBatch>())
                .ok_or_else(|| sift_host::SiftError::invariant("hybrid batch is missing"))?;
            let fold = invoke::need(hy.fold_batch_scored, "hybrid scored fold is missing")?;
            invoke::caught!(
                fold,
                p2.cast(),
                batch.tid,
                a.slot.cast(),
                a.plan.cast(),
                batch.cols,
                batch.score,
                batch.n,
                batch.vm_trusted,
                batch.vm_arg,
            )?;
        }
        3 => {
            let fold = invoke::need(hy.fold_batch_scored, "hybrid has no fold batch")?;
            invoke::caught!(
                fold,
                p2.cast(),
                p3.cast(),
                a.slot.cast(),
                core::ptr::null_mut(),
                a.plan.cast(),
                a.keys.cast(),
                a.index as i32,
                None,
                core::ptr::null_mut(),
            )?;
        }
        4 => {
            let survey = invoke::need(hy.survey, "hybrid has no survey")?;
            a.rows = invoke::caught!(survey, p2.cast())? as f64
        }
        5 => {
            let scan = invoke::need(hy.scan, "hybrid has no scan")?;
            invoke::caught!(scan, a.context.cast(), hybrid_sink(p3 as usize), a.slot.cast())?;
        }
        _ => {
            let preds = invoke::need(hy.table_has_preds, "hybrid has no table preds")?;
            a.action = u64::from(invoke::caught!(preds, p2.cast())?)
        }
    }
    Ok(true)
}

fn handle_state_flags_low(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    let p0 = a.state;
    let p1 = a.input;
    let p2 = a.context.cast::<u8>();
    let p3 = a.output;

    match a.flags {
        3 => {
            let hdr = typealign(256, (p1 as usize as u64) as usize) as *mut u8;
            if a.count == 0 {
                a.state = hdr.cast();
            } else {
                let ah = sift_agg_par_dsm_block(unsafe { hdr.add(a.count as usize) }.cast());
                let magic = fd_get(ah.cast_const().cast(), FD_SIFTAGGPARDSMHDR_MAGIC);
                let coff = fd_get(ah.cast_const().cast(), FD_SIFTAGGPARDSMHDR_COORD_OFF);
                let sh = fd_get(ah.cast_const().cast(), FD_SIFTAGGPARDSMHDR_SEG_HANDLE);
                debug_assert_eq!(magic, 0x5336_5041);
                unsafe {
                    let seg = pg_try_call(|| (dsm_find_mapping((sh) as u32)).cast::<PgNode>())?;
                    let coord = sift_pg_agg_exec::par::shared::ParCoord::from_raw(ah.byte_add(coff as usize).cast());
                    sift_pg_agg_exec::par::radix::attach_worker(coord, seg.cast())?;
                }
                *a = crate::plan::host::operations::ApStarExec::default().ptrs((hdr, ah));
            }
        }
        2 => {
            let hp = a.hybrid_fields();
            let (owner, shape) = (hp.owner.as_ptr(), hp.shape.as_ptr());
            let hdr = typealign(256, (p2 as usize as u64) as usize) as *mut u8;
            let off = typealign(256, a.index as usize);
            let g: [u32; 1] = [a.count as u32];
            if p3.is_null() {
                unsafe { sift_pg_base::guard::opt_slice_mut(hdr, a.index.max(0) as usize).fill(0) };
            } else {
                let mb = fd_get(shape.cast_const().cast(), FD_SIFTAGGPARSHAPE_MEM_BUDGET);
                unsafe {
                    pg_try_call(|| {
                        sift_mem_commit(
                            (crate::plan::host::client::fd_addr(owner.cast(), FD_SIFTAGGPAROWNER_GRANT)).cast(),
                            p3.cast(),
                            (mb) as usize,
                        );
                    })
                }?;
            }
            fd_set_ptr(owner.cast(), FD_SIFTAGGPAROWNER_LAUNCH, p1);
            let blk_p = unsafe { hdr.add(off) }.cast::<c_void>();
            let ah = if !p3.is_null() {
                let b = sift_agg_par_dsm_block(blk_p);
                unsafe {
                    pg_try_call(|| {
                        sift_agg_par_dsm_reinit(b.cast(), g.as_ptr().cast_mut());
                    })
                }?;
                // A worker of a rerun would stop at the tuple bound of the first run and take its groups with it.
                unsafe {
                    if sift_pg_agg_exec::par::node_exec::workers_keep_a_tuple_bound(a.input.cast()) {
                        pg_try_call(|| ReinitializeParallelWorkers(a.input.cast(), 0))?;
                    }
                }
                b
            } else {
                let seg = fd_ptr(a.input.cast_const().cast(), FD_PARALLELCONTEXT_SEG);
                (unsafe {
                    pg_try_call(|| {
                        (sift_agg_par_dsm_init(blk_p.cast(), seg.cast(), shape.cast(), g.as_ptr().cast_mut()))
                            .cast::<PgNode>()
                    })
                }?)
                .cast()
            };
            *a = crate::plan::host::operations::ApStarExec::default().ptrs((hdr, ah)).with_u(&[off as u64]);
        }
        9 => {
            let hp = a.hybrid_fields();
            let mut t = tid_of_key(a.count);
            if a.size == 0 {
                let hs = hp.heapslot.get();
                let ok = unsafe {
                    pg_try_call(|| u64::from(sift_vis_fetch(hp.vis.as_ptr().cast(), t.as_mut_ptr().cast(), hs.cast())))
                }?;
                *a = crate::plan::host::operations::ApStarExec::default().with_u(&[ok, key_of_tid(t)]);
            } else if a.size == 1 {
                let mut sc = 0.0f32;
                a.action = u64::from(crate::plan::host::invoke::caught!(
                    sift_rank_next,
                    p1.cast(),
                    t.as_mut_ptr().cast(),
                    &raw mut sc,
                )?);
                a.value = key_of_tid(t);
                a.rows = f64::from(sc);
            } else {
                hp.out_tid.set(t);
            }
        }
        0 => {
            let owner = a.hybrid_fields().owner.as_ptr();
            let base = a.context;
            let ps = fd_get(base.cast_const().cast(), FD_SIFTAGGSPEC_PAR_STRATEGY);
            let na = fd_get(base.cast_const().cast(), FD_SIFTAGGSPEC_NAGGS);
            let ge = fd_get(base.cast_const().cast(), FD_SIFTAGGSPEC_GROUPS_EST);
            let s = if ps != 0 { ps } else { 1 };
            let nb = unsafe {
                pg_try_call(|| {
                    let bytes = sift_mem_raw_bytes(1);
                    sift_mem_commit(fd_addr(owner.cast(), FD_SIFTAGGPAROWNER_GRANT).cast(), p3.cast(), bytes as usize);
                    sift_vis_nblocks(a.slot.cast()) as u64
                })
            }?;
            let nw = fd_get(a.input.cast_const().cast(), FD_PARALLELCONTEXT_NWORKERS);
            let rp = u64::from(sift_agg_par_radix_parts(s as u32, nw as i32));
            let hml = pg::hash_limit()?;
            *a = crate::plan::host::operations::ApStarExec::default()
                .with_u(&[(nb & 0xFFFF_FFFF) | ((nw & 0xFFFF_FFFF) << 32), (na & 0xFFFF_FFFF) | (rp << 32), hml, s])
                .with_d(&[f64::from_bits(ge)]);
        }
        1 => {
            let shape = a.hybrid_fields().shape.as_ptr();
            let nw = fd_get(a.input.cast_const().cast(), FD_PARALLELCONTEXT_NWORKERS);
            let lb = unsafe {
                pg_try_call(|| {
                    sift_agg_par_shape_fill(
                        shape.cast(),
                        &*p2.cast(),
                        a.count as u32,
                        nw as i32,
                        1,
                        0,
                        0,
                        0,
                        a.rows,
                        0,
                    );
                    if p3.is_null() { 0 } else { GetMemoryChunkSpace(p3.cast()) as u64 }
                })
            }?;
            let pb = 256 + typealign(256, a.index as usize);
            let sb = typealign(8, a.size as usize);
            fd_set(shape.cast(), FD_SIFTAGGPARSHAPE_PREFIX_BYTES, pb as u64);
            fd_set(shape.cast(), FD_SIFTAGGPARSHAPE_LEADER_BYTES, lb);
            fd_set(shape.cast(), FD_SIFTAGGPARSHAPE_SHARED_BYTES, sb as u64);
            a.action = crate::plan::host::invoke::caught!(sift_agg_par_admit, shape.cast(), 0)? as u64;
        }
        4 => {
            let eng = a.hybrid_fields().eng.as_ptr();
            if !p1.is_null() {
                crate::plan::host::invoke::caught!(sift_agg_par_run_end, p1.cast())?;
                crate::plan::host::invoke::caught!(sift_agg_par_engine_end, eng.cast())?;
            }
            let esc = !p2.is_null() && fd_get(a.context.cast_const().cast(), FD_SIFTAGGPARDSMHDR_ESCALATED) != 0;
            let is_pw = u64::from(inlines::is_parallel_worker()?);
            *a = crate::plan::host::operations::ApStarExec::default().with_u(&[u64::from(esc), is_pw]);
        }
        5 => {
            let mut len: usize = 0;
            a.state = (unsafe {
                pg_try_call(|| sift_index_dir_export(sift_pg_base::pg::held(p1.cast()), (&raw mut len).cast()))
            }?
            .cast::<sift_abi::PgNode>())
            .cast();
            a.action = len as u64;
        }
        6 => {
            let hp = a.hybrid_fields();
            let (owner, shape) = (hp.owner.as_ptr(), hp.shape.as_ptr());
            a.action = unsafe { sift_agg_par_dsm_size(shape.cast()) } as u64;
            if a.count != 0 {
                unsafe {
                    pg_try_call(|| {
                        sift_mem_commit(
                            (crate::plan::host::client::fd_addr(owner.cast(), FD_SIFTAGGPAROWNER_GRANT)).cast(),
                            core::ptr::null_mut(),
                            (0) as usize,
                        );
                    })
                }?;
            }
        }
        7 => {
            let fs = a.hybrid_fields().fstats.as_ptr();
            let rw = fd_get(fs.cast_const().cast(), FD_SIFTAGGSCANSTATS_ROWS);
            let hv = fd_get(fs.cast_const().cast(), FD_SIFTAGGSCANSTATS_HEAP_VET_ROWS);
            if a.count != 0 {
                fd_set(fs.cast(), FD_SIFTAGGSCANSTATS_ROWS, 0);
                fd_set(fs.cast(), FD_SIFTAGGSCANSTATS_HEAP_VET_ROWS, 0);
            }
            *a = crate::plan::host::operations::ApStarExec::default().with_u(&[rw, hv]);
        }
        _ => {
            let st = a.hybrid_fields().store;
            fd_set(st.cast(), FD_SIFTHYBRIDSTORE_HOST, a.count);
            fd_set(st.cast(), FD_SIFTHYBRIDSTORE_HOT_CHAINS, u64::from(a.size == 0));
            fd_set(st.cast(), FD_SIFTHYBRIDSTORE_EXACT_QUALS, u64::from(a.limit != 0));
            fd_set_ptr(st.cast(), FD_SIFTHYBRIDSTORE_ARG, p0);
            fd_set_ptr(st.cast(), FD_SIFTHYBRIDSTORE_SCAN_QUALS, s1_cb(24));
            fd_set_ptr(st.cast(), FD_SIFTHYBRIDSTORE_SCAN_BRIDGE, s1_cb(25));
        }
    }
    Ok(true)
}

fn handle_state_flags_high(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    let p1 = a.input;
    let p2 = a.context.cast::<u8>();
    let p3 = a.output;

    if a.count == 1 {
        let hp = a.hybrid_fields();
        let vb = hp.vmbuf.get();
        if vb != 0 {
            unsafe {
                pg_try_call(|| {
                    ReleaseBuffer(vb);
                })
            }?;
            hp.vmbuf.set(0);
        }
        return Ok(true);
    }
    if a.count > 9 {
        let hp = a.hybrid_fields();
        a.state = hp.heapslot.get().cast();
        return Ok(true);
    }
    match a.count {
        2 => {
            let settings = snapshot::planner_settings();
            let wm = (settings.work_mem / 2).max(64);
            a.state = (unsafe {
                pg_try_call(|| (tuplestore_begin_heap(false, false, (wm as u64) as i32)).cast::<PgNode>())
            }?)
            .cast();
        }
        3..=7 => {
            // SAFETY: these operations borrow a tuple store and slot, a descriptor, or the scan relation and snapshot.
            unsafe {
                pg_try_call(|| match a.count {
                    3 => tuplestore_puttupleslot(p1.cast(), p2.cast()),
                    4 => a.action = u64::from(tuplestore_gettupleslot(p1.cast(), true, false, p2.cast())),
                    5 => tuplestore_end(p1.cast()),
                    6 => {
                        let slot = field_pointer(a.state, FD_SCANSTATE_SS_SCANTUPLESLOT);
                        let desc = fd_ptr(slot.cast(), FD_TUPLETABLESLOT_TTS_TUPLEDESCRIPTOR);
                        TupleDescCopyEntry(p1.cast(), a.size as i16, desc.cast(), a.size as i16);
                    }
                    _ => {
                        let estate = fd_ptr(a.state.cast(), FD_PLANSTATE_STATE);
                        let snap = fd_ptr(estate, FD_ESTATE_ES_SNAPSHOT);
                        PredicateLockRelation(p1.cast(), snap.cast());
                    }
                })
            }?;
        }
        8 => {
            let sz = struct_size(SZ_SCANKEYDATA) as usize;
            unsafe {
                sift_pg_base::guard::copy_opt(
                    a.context.cast::<u8>().add(a.limit as usize * sz),
                    a.input.cast::<u8>().add(a.size as usize * sz),
                    sz,
                );
            }
        }
        _ => {
            let dc = fd_ptr(a.state.cast_const().cast(), FD_EXPLAINSTATE_DEPARSE_CXT);
            a.state = unsafe {
                pg_try_call(|| {
                    let ctx = set_deparse_context_plan(dc.cast(), p1.cast(), p3.cast());
                    let expr = make_ands_explicit(p2.cast());
                    deparse_expression(expr.cast(), ctx.cast(), false, false).cast()
                })
            }?;
        }
    }
    let _ = dsa_allocate_extended as *const PgNode;
    Ok(true)
}

pub fn handle_part(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    if a.action != 4 || a.kind != 10 {
        return Ok(false);
    }
    match a.value {
        0 => handle_col_view_datum(a),
        1..=5 => handle_rank_and_par(a),
        6 => handle_chunk_scan(a),
        7 => handle_store_quals(a),
        8 if matches!(a.flags, 0..=9) => handle_state_flags_low(a),
        8 if a.flags == 10 && a.count != 0 => handle_state_flags_high(a),
        _ => Ok(false),
    }
}
