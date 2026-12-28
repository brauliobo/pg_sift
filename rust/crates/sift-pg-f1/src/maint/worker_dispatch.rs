use super::maintenance_hooks::*;
use crate::abi::bm::SIFT_SCOPE_MAX;
use crate::bm25::SiftSegEntry;
use crate::col::pg_prim::{
    sift_cpg_dir_free, sift_cpg_index_close, sift_cpg_log_maint, sift_cpg_maint_lock,
    sift_cpg_maint_unlock, sift_cpg_mcxt_create, sift_cpg_mcxt_current, sift_cpg_mcxt_switch,
    sift_cpg_mem_budget, sift_cpg_now_ts, sift_cpg_palloc, sift_cpg_rel_close,
    sift_cpg_rel_indrelid, sift_cpg_rel_nblocks, sift_cpg_rel_open, sift_cpg_table_close,
    sift_cpg_table_open, sift_cpg_wt_begin, sift_cpg_wt_finish,
};
use crate::core::batch::sift_cbatch_create;
use crate::leaf::helpers::{CpgDirRead, cpg_dir_read};
use crate::leaf::maintenance_callbacks::{seg_set_xstamp_entry, seg_xstamp_of_entry};
use crate::leaf::pg;
use crate::leaf::segment_callbacks::sift_r3_dir_segs;
use crate::maint::inspect_orch::ExtRowC;
use crate::maint::merge::driver::sift_rs_maint_rewrite_due_idx;
use crate::maint::merge::step::sift_rs_maint_scope_merge_step;
use crate::maint::scope_refill::{
    SiftRsMaintScopeRunWriteWrapArgs, sift_rs_maint_scope_refill, sift_rs_maint_scope_run_add,
    sift_rs_maint_scope_run_batch, sift_rs_maint_scope_run_begin, sift_rs_maint_scope_run_end,
    sift_rs_maint_scope_run_write_wrap,
};
use crate::maint::sql_worker::PromotePrepC;
use crate::pagg::types::SiftCPaggSpecC;
use crate::root::am::sift_col_format_minor;
use crate::scope::SiftScopeStampsC;
use crate::scope::fill::sift_scope_fill_stamps;
use crate::scope::floor_sample::sift_rs_scope_floor_lower;
use crate::seg::core_exports::sift_rs_col_dir_read;
use crate::store::eng::{sift_xstamp_make, sift_xstamp_settle};
use crate::table::col::api::SiftColSchema;
use crate::track::drop::sift_rs_col_track_clean_orphans;
use crate::track::track::{
    sift_rs_col_track_rearm, sift_rs_col_track_rearmable, sift_rs_col_track_rebaseline,
};
use crate::wbuf::arena::sift_rs_cwbuf_arena_drop;
use crate::wbuf::lookup::{sift_rs_cwbuf_pages, sift_rs_cwbuf_summary};
use crate::wbuf::pending::sift_rs_cwbuf_flag_sealed;
use crate::wbuf::stream::{
    sift_cwbuf_stream_batches, sift_cwbuf_stream_rows, sift_rs_cwbuf_stream_close,
    sift_rs_cwbuf_stream_next, sift_rs_cwbuf_stream_open, sift_rs_cwbuf_stream_rewind,
};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_core::sys::root::extent::SiftExtent;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
pub(super) unsafe fn open_inspect(
    relid: u32,
    usage: *const core::ffi::c_char,
    out: &mut *mut HostRel,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let (status, index) =
        unsafe { pg::raw::inspect_expect(u64::from(relid), usage.cast_mut().cast(), eb) };
    *out = index as usize as *mut HostRel;
    status
}
pub(super) unsafe fn close_inspection(index: *mut HostRel) {
    unsafe { sift_cpg_index_close(index, ACCESS_SHARE_LOCK) };
}
pub(super) unsafe fn prepare_promotion(
    index: *mut HostRel,
    snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot,
    pending: &[usize],
    sealed: Option<usize>,
    pp: *mut PromotePrepC,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut nsegs = 0;
        let segs = sift_r3_dir_segs(snap.cast(), &mut nsegs);
        for &k in pending {
            let e = &*segs.add(k);
            let mut chg = StampChg {
                seg_gen: e.seg_gen,
                stamp: seg_xstamp_of_entry(e),
            };
            if !sift_xstamp_settle(&mut chg.stamp) || chg.stamp.open == 0 {
                let mut ma = DirMutArg {
                    kind: 1,
                    data: (&raw mut chg).cast(),
                };
                crate::try_status!(ma.apply(index, eb));
            }
        }
        let Some(idx) = sealed else {
            return SiftStatus::Ok;
        };
        let s = segs.add(idx);
        let cur = sift_cpg_mcxt_current();
        let mut cx = ptr::null_mut();
        crate::try_status!(sift_cpg_mcxt_create(
            cur,
            c"sift_col promote".as_ptr(),
            false,
            &mut cx,
            eb
        ));
        let old = sift_cpg_mcxt_switch(cx);
        let rc = crate::pg_value!(pg::raw::private_relation(index.cast(), true, cx.cast(), eb));
        let schema = rc.2;
        let policy = rc.3;
        let pagg_ptr = rc.4.cast::<SiftCPaggSpecC>();
        let cut = rc.5.cast::<c_int>();
        let ncut = rc.7 as c_int;
        let key_cut = rc.10;
        let track = rc.11;
        let mut ps = Box::new(PromoteState {
            index: index,
            s,
            cx,
            track,
            neu: [SiftSegEntry::default(); 1 + SIFT_SCOPE_MAX],
            nneu: 1,
            nb: 0,
            records: 0,
            start: sift_cpg_now_ts(),
            rw: *pagg_ptr,
            xw: core::mem::zeroed(),
            stamps: SiftScopeStampsC::default(),
            st: ptr::null_mut(),
            ba: ptr::null_mut(),
            wt: ptr::null_mut(),
            fill: ptr::null_mut(),
            sf: ptr::null_mut(),
        });
        crate::try_status!(sift_rs_cwbuf_flag_sealed(index, s.cast(), eb));
        let mut bpages = 0u64;
        crate::try_status!(crate::guard::run_ffi(eb, || {
            sift_rs_cwbuf_summary(index, s.cast(), &mut ps.records, &mut bpages)
        }));
        let st = crate::guard::run_ffi(eb, || {
            sift_rs_cwbuf_stream_open(index, s.cast(), schema, &mut ps.xw, &mut ps.st)
        });
        sift_pg_base::try_status!(st);
        ps.nb = sift_cwbuf_stream_batches(&*ps.st);
        ps.ba = sift_cbatch_create(cx, schema);
        if ps.nb > 0 {
            crate::try_status!(sift_cpg_wt_begin(index, 1, &mut ps.wt, eb));
            let rows = sift_cwbuf_stream_rows(&*ps.st);
            crate::try_status!(crate::maint::merge::hooks::maint_scope_fill_begin_rs(
                index,
                cx,
                rows,
                &mut ps.sf,
                &mut ps.fill,
                eb,
            ));
        }
        let mut ufloor = 0u32;
        let _ = maint_floor_rows_rs(index, &mut ufloor, eb);
        let (_, ac) = pg::raw::colk_aim_rows(index.cast(), eb);
        let qc = crate::leaf::helpers::maintenance_index_info(index);
        let ps_ptr = Box::into_raw(ps);
        *pp = PromotePrepC {
            cx,
            old_cx: old,
            wt: (*ps_ptr).wt,
            st: (*ps_ptr).st,
            schema,
            policy: policy.cast(),
            pagg: &raw mut (*ps_ptr).rw,
            fill: (*ps_ptr).fill,
            s_flags: (*s).flags,
            is_index: qc.8,
            key_cut,
            cut,
            ncut,
            unit_floor: ufloor,
            aim: ac as u32,
            budget: sift_cpg_mem_budget(2, 1, 2),
            ba: (*ps_ptr).ba,
            neu0: &raw mut (*ps_ptr).neu[0],
            nb: (*ps_ptr).nb,
            fmt: sift_col_format_minor.load(core::sync::atomic::Ordering::Relaxed),
            ctx_state: ps_ptr.cast(),
        };
        SiftStatus::Ok
    }
}
pub(super) unsafe fn finish_write(
    state: *mut PromoteState,
    fmt: c_int,
    index_rows: u64,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ps = &mut *state.cast::<PromoteState>();
        if !ps.sf.is_null() {
            let mut run = ptr::null_mut();
            crate::try_status!(sift_rs_maint_scope_run_begin(
                ps.index, ps.sf, ps.cx, &mut run, eb
            ));
            crate::try_status!(crate::guard::run_ffi(eb, || sift_rs_cwbuf_stream_rewind(
                &mut *ps.st
            )));
            loop {
                let mut got = false;
                crate::try_status!(crate::guard::run_ffi(eb, || sift_rs_cwbuf_stream_next(
                    ps.st, ps.ba, &mut got
                )));
                if !got {
                    break;
                }
                crate::try_status!(sift_rs_maint_scope_run_batch(run.cast(), ps.ba, eb));
                let nr = (*ps.ba).nrows;
                crate::try_status!(sift_rs_maint_scope_run_add(run.cast(), ps.ba, 0, nr, eb));
            }
            let mut nw = 0;
            crate::try_status!(sift_rs_maint_scope_run_write_wrap(
                SiftRsMaintScopeRunWriteWrapArgs {
                    run_p: run.cast(),
                    wt: ps.wt,
                    fill: ps.fill,
                    idx_rows: index_rows,
                    fmt,
                    out: ps.neu.as_mut_ptr().add(1),
                    n_out: &mut nw,
                    eb
                }
            ));
            ps.nneu += nw;
            crate::try_status!(sift_rs_maint_scope_run_end(run.cast(), eb));
            for i in 1..(ps.nneu as usize) {
                ps.neu[i].flags |= ps.neu[0].flags & B2_SEG_ROOTS;
            }
            sift_scope_fill_stamps(ps.sf.cast(), &mut ps.stamps);
        }
        crate::conn::pg::dispatch::sift_conn_fill_end(ps.fill.cast());
        if ps.track {
            seg_set_xstamp_entry(&mut ps.neu[0], sift_xstamp_make((&raw mut ps.xw).cast()));
        }
        sift_cpg_wt_finish(ps.wt, eb)
    }
}
pub(super) unsafe fn commit_promotion(
    state: *mut PromoteState,
    rows: u64,
    success: bool,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let ps = unsafe { Box::from_raw(state.cast::<PromoteState>()) };
    crate::try_status!(unsafe { crate::guard::run_ffi(eb, || sift_rs_cwbuf_stream_close(ps.st)) });
    if success {
        unsafe {
            let (mut npages, mut pages) = (0, ptr::null_mut());
            crate::try_status!(crate::guard::run_ffi(eb, || {
                sift_rs_cwbuf_pages(ps.index, ps.s.cast(), &mut npages, &mut pages)
            }));
            if ps.stamps.n > 0 {
                crate::try_status!(sift_rs_scope_floor_lower(ps.index, &ps.stamps, eb));
            }
            crate::pg_value!(pg::raw::maint_promote_n(
                ps.index.cast(),
                (*ps.s).seg_gen,
                ps.records,
                ps.neu.as_ptr().cast_mut().cast(),
                if ps.nb > 0 { i64::from(ps.nneu) } else { 0 },
                pages.cast(),
                i64::from(npages),
                ps.start,
                rows,
                eb,
            ));
            return crate::guard::run_ffi(eb, || {
                sift_rs_cwbuf_arena_drop(ps.index, (*ps.s).seg_gen)
            });
        }
    }
    SiftStatus::Ok
}
pub(super) unsafe fn build_merge(
    index: *mut HostRel,
    gap: u32,
    gapn: u32,
    workers: c_int,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    if gapn > 0 {
        let mut ext = SiftExtent {
            start: gap,
            nblocks: gapn,
        };
        crate::pg_value!(unsafe {
            pg::raw::directory_change(
                index.cast(),
                core::ptr::null_mut(),
                (&raw mut ext).cast(),
                1,
                0,
                true,
                eb,
            )
        });
    }
    let mc = crate::pg_value!(unsafe {
        pg::raw::merge_transaction(i64::from(workers), index.cast(), eb)
    });
    if mc != 0 || gapn > 0 {
        crate::try_status!(unsafe { sift_cpg_maint_lock(index, true, ptr::null_mut(), eb) });
        let _ = unsafe { pg::raw::recycle(index.cast(), eb) };
        let _ = unsafe { pg::raw::maint_orphan_sweep(index.cast(), eb) }.0;
        let _ = unsafe { pg::raw::col_options(index.cast(), eb) }.0;
        return unsafe { sift_cpg_maint_unlock(index, eb) };
    }
    SiftStatus::Ok
}
pub(super) unsafe fn rebaseline_track(
    index: *mut HostRel,
    heap: *mut HostRel,
    start: i64,
    eb: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut done = false;
        let _ = crate::guard::run_ffi(eb, || sift_rs_col_track_rebaseline(index, heap, &mut done));
        if done {
            let msg = c"column track re-baseline finished";
            let _ = sift_cpg_log_maint(index, msg.as_ptr(), start, -1, -1, eb);
        }
        done
    }
}
pub(super) unsafe fn track_step(
    index: *mut HostRel,
    result: &mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let start = sift_cpg_now_ts();
        let mut step = 0; // SIFT_MSTEP_DONE
        let in_rec = pg::recovery_in_progress() != 0;
        let q = pg::index_state(index.cast());
        let ready = q.1 && pg::index_ready(index.cast()) != 0 && pg::indisvalid(index.cast()) != 0;
        let heapoid = sift_cpg_rel_indrelid(index);
        if !in_rec && ready && heapoid != 0 {
            let mut heap = ptr::null_mut();
            crate::try_status!(sift_cpg_table_open(
                heapoid,
                ACCESS_SHARE_LOCK,
                &mut heap,
                eb
            ));
            if !crate::track::sift_col_track_on(index) {
                let mut cl = false;
                let _ =
                    crate::guard::run_ffi(eb, || sift_rs_col_track_clean_orphans(heapoid, &mut cl));
                step = if cl { 0 } else { 2 };
            } else {
                let mut rable = false;
                let _ = crate::guard::run_ffi(eb, || {
                    sift_rs_col_track_rearmable(index, heap, &mut rable)
                });
                if rable {
                    let (_, lkc) = pg::raw::conditional_lock_relation_oid(
                        u64::from(heapoid),
                        i64::from(SHARE_ROW_EXCLUSIVE_LOCK),
                        eb,
                    );
                    let mut armed = false;
                    if lkc != 0 {
                        let _ = crate::guard::run_ffi(eb, || {
                            sift_rs_col_track_rearm(index, heap, &mut armed)
                        });
                    }
                    let log_and_note = |msg: &'static core::ffi::CStr| {
                        let _ = sift_cpg_log_maint(index, msg.as_ptr(), start, -1, -1, eb);
                        pg::raw::worker_ok(index.cast(), 3, start, eb);
                    };
                    if !armed {
                        step = 2;
                    } else {
                        log_and_note(c"column track triggers enabled again");
                        step = 1; // SIFT_MSTEP_MORE
                    }
                } else {
                    if rebaseline_track(index, heap, start, &mut *eb) {
                        pg::raw::worker_ok(index.cast(), 3, start, eb);
                    }
                    let mut cl = false;
                    let _ = crate::guard::run_ffi(eb, || {
                        sift_rs_col_track_clean_orphans(heapoid, &mut cl)
                    });
                    step = if cl { 0 } else { 2 };
                }
            }
            sift_cpg_table_close(heap, 0);
        }
        *result = step;
        SiftStatus::Ok
    }
}
pub(super) unsafe fn run_worker(main_arg: usize, kind: c_int, eb: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        let start = sift_cpg_now_ts();
        let mut errctx = [0u64; 4];
        let cc = crate::pg_value!(pg::raw::maint_worker_connect(
            main_arg as u64,
            errctx.as_mut_ptr().cast(),
            eb
        ));
        let indexoid = cc as u32;
        let cx = sift_cpg_mcxt_current();
        let oid_s = CString::new(format!("{indexoid}")).unwrap_or_default();
        let mut name: *const c_char = oid_s.as_ptr();
        if kind == 2 {
            return pg::raw::worker_transaction(
                u64::from(indexoid),
                cx.cast(),
                (&raw mut name).cast(),
                core::ptr::null_mut(),
                2,
                eb,
            )
            .0;
        }
        let (st, sc) =
            pg::raw::maint_stay_begin(u64::from(indexoid), if kind == 1 { 3 } else { 2 }, eb);
        if st != SiftStatus::Ok || sc == 0 {
            return st;
        }
        let wc = crate::pg_value!(pg::raw::worker_transaction(
            u64::from(indexoid),
            cx.cast(),
            (&raw mut name).cast(),
            core::ptr::null_mut(),
            i64::from(kind),
            eb,
        ));
        if wc == 0 {
            return pg::raw::maint_worker_stay(u64::from(indexoid), start, eb).0;
        }
        SiftStatus::Ok
    }
}
#[derive(Default)]
pub(super) struct Directory {
    pub(super) snapshot: *mut sift_abi::handles::SiftDirSnapshot,
    pub(super) segments: *mut SiftSegEntry,
    pub(super) blocked_name: *mut core::ffi::c_char,
    pub(super) schema: *mut SiftColSchema,
    pub(super) nsegs: c_int,
    pub(super) nblocks: i64,
    pub(super) high_water: i64,
    pub(super) blocked_code: i64,
    pub(super) last_shrink: i64,
    pub(super) tomb_segment: i64,
    pub(super) ncols: usize,
    pub(super) recovery: bool,
}
pub(super) unsafe fn directory_segments(
    index: *mut HostRel,
    column: bool,
    eb: &mut SiftErrBuf,
) -> Result<CpgDirRead, SiftStatus> {
    if !column {
        return unsafe { cpg_dir_read(index, eb) };
    }
    let mut dir = CpgDirRead::default();
    let status = unsafe {
        sift_rs_col_dir_read(index, 0, false, ptr::null(), (&raw mut dir.snap).cast(), eb)
    };
    status.into_result()?;
    dir.segs = unsafe { sift_r3_dir_segs(dir.snap.cast(), &mut dir.nsegs) };
    Ok(dir)
}
pub(super) unsafe fn read_directory(
    index: *mut HostRel,
    col_dir: bool,
    out: &mut Directory,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let CpgDirRead {
        snap, segs, nsegs, ..
    } = match unsafe { directory_segments(index, col_dir, eb) } {
        Ok(dir) => dir,
        Err(st) => return st,
    };
    let q = unsafe { crate::leaf::helpers::maintenance_index_info(index) };
    let mut sc_ptr = ptr::null_mut();
    let mut ncols = 0u64;
    if q.8 {
        let (_, rc) =
            unsafe { pg::raw::private_relation(index.cast(), false, core::ptr::null_mut(), eb) };
        sc_ptr = rc.2;
        if !sc_ptr.is_null() {
            ncols = unsafe { (*sc_ptr).ncols as u64 };
        }
    }
    let mut nblocks = 0u32;
    let _ = unsafe { sift_cpg_rel_nblocks(index, &mut nblocks, eb) };
    let (_, tc) = unsafe { pg::raw::tomb_find_seg(snap.cast(), index.cast(), eb) };
    let mq = unsafe { pg::maint_requested_at(snap.cast()) };
    let (hw, sb_blk, last_sh) = (mq.1 as u32, mq.2 as u32, mq.3);
    let (_, sbc) = (sift_abi::SiftStatus::Ok, unsafe {
        pg::shrink_block_name(i64::from(sb_blk))
    });
    *out = Directory {
        snapshot: snap.cast(),
        segments: segs,
        blocked_name: sbc.cast(),
        schema: sc_ptr,
        nsegs,
        nblocks: i64::from(nblocks),
        high_water: i64::from(hw),
        blocked_code: i64::from(sb_blk),
        last_shrink: last_sh,
        tomb_segment: tc as i64,
        ncols: ncols as usize,
        recovery: unsafe { pg::recovery_in_progress() != 0 },
    };
    SiftStatus::Ok
}
crate::col::maintenance_request!(SqlStatusAux { flag0: bool, flag1: bool, flag2: bool, flag3: bool, number0: i64, number1: i64, number2: i64, number3: i64, arg0: *mut c_void, arg1: *mut c_void, value0: u64 } |cr, eb| {
    let index = cr.arg0;
    let mut why = ptr::null();
    crate::try_status!(unsafe { crate::guard::run_ffi(eb, || sift_rs_maint_rewrite_due_idx(index.cast(), &mut why)) });
    cr.arg0 = why.cast_mut().cast();
    if !cr.flag0 {
        let heapoid = unsafe { sift_cpg_rel_indrelid(index.cast()) };
        let mut heap = ptr::null_mut();
        crate::try_status!(unsafe { sift_cpg_rel_open(heapoid, ACCESS_SHARE_LOCK, &mut heap, eb) });
        let CpgDirRead { snap, meta, .. } = match unsafe { cpg_dir_read(index.cast(), eb) } {
            Ok(d) => d,
            Err(st) => {
                unsafe { sift_cpg_rel_close(heap, ACCESS_SHARE_LOCK) };
                return st;
            }
        };
        let (_, rc) = unsafe { pg::raw::col_index_ref(index.cast(), eb) };
        let (_, tc) = unsafe { pg::raw::pgstat_fetch_stat_tabentry(heap.cast(), eb) };
        let env = unsafe { pg::worker_env() };
        cr.arg1 = rc.cast();
        cr.value0 = u64::from(heapoid);
        let mq = unsafe { pg::maint_requested_at(meta.cast()) };
        cr.number3 = mq.4;
        cr.flag0 = tc.0 != 0;
        cr.flag1 = env.5;
        cr.flag2 = unsafe { pg::recovery_in_progress() != 0 };
        cr.flag3 = unsafe { pg::relpersistence(index.cast()) != 0 };
        if cr.flag0 {
            cr.number0 = tc.1;
            cr.number1 = tc.2;
            cr.number2 = tc.3;
        }
        unsafe {
            sift_cpg_dir_free(snap);
            sift_cpg_rel_close(heap, ACCESS_SHARE_LOCK);
        }
    }
    SiftStatus::Ok
});
crate::col::maintenance_request!(SqlMaintain { flag0: bool, number0: i64, number1: i64, arg0: *mut c_void, value0: u64 } |cr, eb| {
    if cr.number1 == 1 {
        unsafe { pg::isnull(cr.arg0.cast()) };
        return SiftStatus::Ok;
    }
    if cr.number1 == 2 {
        let (st, ac) = unsafe { pg::raw::construct_array(cr.arg0.cast(), cr.number0, eb) };
        if st == SiftStatus::Ok {
            cr.value0 = ac;
        }
        return st;
    }
    crate::pg_value!(unsafe {
        pg::raw::prevent_command_if_read_only(c"sift.col_maintain()".as_ptr().cast_mut().cast(), eb)
    });
    let oc = crate::pg_value!(unsafe { pg::raw::mops_open_maintain(cr.value0, eb) });
    let idx = oc;
    let (st, rc) = unsafe { pg::raw::mops_rewrite(idx, eb) };
    unsafe { sift_cpg_index_close(idx.cast(), ROW_EXCLUSIVE_LOCK) };
    if st == SiftStatus::Ok {
        cr.flag0 = rc != 0;
    }
    st
});
crate::col::maintenance_request!(SqlRepairLock { flag0: bool, arg0: *mut c_void, value0: u64 } |cr, eb| {
    if cr.flag0 {
        crate::pg_value!(unsafe {
            pg::raw::prevent_command_if_read_only(
                c"sift.col_repair()".as_ptr().cast_mut().cast(),
                eb,
            )
        });
        let oc = crate::pg_value!(unsafe { pg::raw::mops_open_maintain(cr.value0, eb) });
        let idx = oc;
        let st = unsafe { sift_cpg_maint_lock(idx.cast(), true, ptr::null_mut(), eb) };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_index_close(idx.cast(), ROW_EXCLUSIVE_LOCK) };
            return st;
        }
        cr.arg0 = idx.cast();
        SiftStatus::Ok
    } else {
        let st = unsafe { sift_cpg_maint_unlock(cr.arg0.cast(), eb) };
        unsafe { sift_cpg_index_close(cr.arg0.cast(), ROW_EXCLUSIVE_LOCK) };
        st
    }
});
crate::col::maintenance_request!(SqlInfoAux { flag0: bool, flag1: bool, number0: i64, number1: i64, number2: i64, number3: i64, arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void } |cr, eb| {
    if !cr.flag0 {
        let index = cr.arg0;
        let ac = crate::pg_value!(unsafe { pg::raw::dir_alloc(cr.number0, eb) });
        let plain = ac;
        let fc = crate::pg_value!(unsafe { pg::raw::store_free_stats(index.cast(), eb) });
        let mut nsegs = 0;
        let segs = unsafe { sift_r3_dir_segs(plain.cast(), &mut nsegs) };
        let in_rec = unsafe { pg::recovery_in_progress() != 0 };
        let mut bc = 0;
        let _ = if !in_rec {
            unsafe {
                {
                    let (status, value) = pg::raw::maintenance_busy(index.cast(), eb);
                    bc = value;
                    status
                }
            }
        } else {
            SiftStatus::Ok
        };
        cr.arg0 = plain.cast();
        cr.arg1 = segs.cast();
        cr.arg2 = unsafe {
            (&raw mut (*plain.cast::<crate::store::ops::CSiftDirSnapshot>()).nsegs).cast()
        };
        cr.arg3 = core::ptr::with_exposed_provenance_mut(fc.0 as usize);
        cr.number0 = fc.1;
        cr.number1 = fc.2;
        cr.number2 = fc.3;
        cr.number3 = fc.4;
        cr.flag0 = in_rec;
        cr.flag1 = !in_rec && bc != 0;
    } else {
        let plain = cr.arg0;
        let uc = unsafe { pg::cseg_dir_units(plain.cast()) };
        unsafe { sift_cpg_dir_free(plain.cast()) };
        cr.number0 = uc as i64;
    }
    SiftStatus::Ok
});
crate::col::maintenance_request!(SqlExtents { number0: i64, arg0: *mut c_void, arg1: *mut c_void } |cr, eb| {
    let mut buf = ptr::null_mut();
    let st = unsafe {
        sift_cpg_palloc(
            ptr::null_mut(),
            256 * size_of::<ExtRowC>(),
            false,
            &mut buf,
            eb,
        )
    };
    sift_pg_base::try_status!(st);
    let mut rs = ExtRowsC {
        row: buf.cast(),
        n: 0,
        max: 256,
    };
    let (st, _) = unsafe { pg::raw::store_extent_map(cr.arg0.cast(), false, (&raw mut rs).cast(), eb) };
    if st == SiftStatus::Ok {
        cr.arg1 = rs.row.cast();
        cr.number0 = i64::from(rs.n);
    }
    st
});
crate::col::maintenance_request!(SqlSpace { number0: i64, number1: i64, number2: i64, number3: i64, number4: i64, number5: i64, arg0: *mut c_void, arg1: *mut c_void, value0: u64, value1: u64, value2: u64 } |cr, eb| {
    let mut t = SpaceC::default();
    crate::pg_value!(unsafe { pg::raw::store_extent_map(cr.arg0.cast(), true, (&raw mut t).cast(), eb) });
    let sc = crate::pg_value!(unsafe { pg::raw::maint_shrink_target(cr.arg0.cast(), eb) });
    cr.value2 = sc.0;
    cr.arg1 = t.tail_what.cast_mut().cast();
    cr.number0 = t.used;
    cr.number1 = t.reusable;
    cr.number2 = t.pending;
    cr.number3 = i64::from(t.extents);
    cr.number4 = t.largest;
    cr.number5 = sc.1;
    cr.value0 = t.tail_gen;
    cr.value1 = t.tail_end;
    SiftStatus::Ok
});
crate::col::maintenance_request!(SqlLeavesNames { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void } |cr, eb| {
    let (index, sc) = (cr.arg0, cr.arg1.cast::<SiftColSchema>());
    let (paths, types) = (
        cr.arg2.cast::<*const c_char>(),
        cr.arg3.cast::<*const c_char>(),
    );
    let ncols = unsafe { (*sc).ncols.max(0) as usize };
    for k in 0..ncols {
        let lc = crate::pg_value!(unsafe {
            pg::raw::col_leaf_path(index.cast(), (*sc).cols.add(k).cast(), eb)
        });
        unsafe {
            *paths.add(k) = lc.0.cast();
            *types.add(k) = lc.1.cast();
        }
    }
    SiftStatus::Ok
});
crate::col::maintenance_request!(ScopeStampConc { arg0: *mut c_void } |cr, eb| {
    crate::pg_value!(unsafe { pg::raw::fill_wait(eb) });
    let mut rf = false;
    let st = unsafe { sift_rs_maint_scope_refill(cr.arg0.cast(), true, &mut rf, eb) };
    if st != SiftStatus::Ok || !rf {
        return st;
    }
    loop {
        let mut more = false;
        let st = unsafe { sift_rs_maint_scope_merge_step(cr.arg0.cast(), true, &mut more, eb) };
        if st != SiftStatus::Ok || !more {
            return st;
        }
    }
});
crate::col::maintenance_request!(
    WorkerStepTx {
        flag0: bool,
        flag1: bool,
        number0: i64,
        value0: u64
    } | cr,
    eb | {
        let indexoid = cr.value0 as u32;
        let cx = unsafe { sift_cpg_mcxt_current() };
        let oid_s = CString::new(format!("{indexoid}")).unwrap_or_default();
        let mut name: *const c_char = oid_s.as_ptr();
        let mut ws = WorkerStepArg {
            last: cr.flag0,
            worked: cr.flag1,
            res: 0,
        };
        let wc = crate::pg_value!(unsafe {
            pg::raw::worker_transaction(
                u64::from(indexoid),
                cx.cast(),
                (&raw mut name).cast(),
                (&raw mut ws).cast(),
                3,
                eb,
            )
        });
        cr.number0 = i64::from(if wc != 0 { 2 } else { ws.res });
        SiftStatus::Ok
    }
);
crate::col::maintenance_request!(
    WorkerFailSweep {
        number0: i64,
        number1: i64,
        value0: u64
    } | cr,
    eb | {
        let indexoid = cr.value0 as u32;
        let cut = cr.number0 != 0;
        let mut freed = 0i64;
        let idx = crate::f1_b2_xact_open_rx!(indexoid, eb);
        if !idx.is_null() {
            let q = unsafe { pg::index_state(idx.cast()) };
            if q.1 && unsafe { pg::recovery_in_progress() == 0 } {
                if cut {
                    unsafe { pg::raw::mops_cut_free_end(idx.cast(), eb) };
                } else {
                    let mut got = false;
                    if unsafe {
                        sift_cpg_maint_lock(idx.cast(), false, &mut got, eb) == SiftStatus::Ok
                            && got
                    } {
                        let (_, swc) = unsafe { pg::raw::maint_orphan_sweep(idx.cast(), eb) };
                        freed = swc as i64;
                        let _ = unsafe { sift_cpg_maint_unlock(idx.cast(), eb) };
                        if freed > 0 {
                            let rname = unsafe { CStr::from_ptr(q.3.cast()) }.to_string_lossy();
                            let msg = format!(
                                "sift: returned {freed} blocks that no segment lists to index \"{rname}\""
                            );
                            let _ = unsafe {
                                let m = CString::new(msg).unwrap_or_default();
                                pg::raw::report(15, 0, m.as_ptr().cast_mut().cast(), c"A rewrite or merge that was shut down or failed had written them.".as_ptr().cast_mut().cast(), core::ptr::null_mut(), eb).0
                            };
                        }
                    }
                }
            }
            unsafe { sift_cpg_index_close(idx.cast(), ROW_EXCLUSIVE_LOCK) };
        }
        let (st, _) = unsafe { pg::raw::commit_transaction_command(eb) };
        cr.number1 = freed;
        st
    }
);
