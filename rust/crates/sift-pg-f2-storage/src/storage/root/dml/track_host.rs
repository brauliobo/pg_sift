use core::ffi::{c_int, c_void};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "testing")]
static WRITE_DETOASTS: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
static WRITE_LEAVES: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "testing")]
pub(crate) fn add_write_cells(detoasts: u64, leaves: u64) {
    WRITE_DETOASTS.fetch_add(detoasts, Ordering::Relaxed);
    WRITE_LEAVES.fetch_add(leaves, Ordering::Relaxed);
}
#[cfg(feature = "testing")]
pub(crate) fn sift_f2s3_write_cells_take_rs(reset: bool, det_out: &mut u64, lvs_out: &mut u64) {
    let d = if reset {
        WRITE_DETOASTS.swap(0, Ordering::Relaxed)
    } else {
        WRITE_DETOASTS.load(Ordering::Relaxed)
    };
    let l = if reset {
        WRITE_LEAVES.swap(0, Ordering::Relaxed)
    } else {
        WRITE_LEAVES.load(Ordering::Relaxed)
    };
    *det_out = d;
    *lvs_out = l;
}
use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::abi::consts::SIFT_META_FLAG_DELETES_HEARD;
use crate::f2::storage::l0::ops::CL0Bounds;
use crate::f2::storage::root::dml::track::sift_f2s3_trk_unchanged_take_rs;
use crate::f2::storage::root::journal::lookup::journal_ended_inner;
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::rel::meta_api::set_heard_inner;
use crate::f2::storage::root::rel::meta_ops::{meta_copies_trigger_inner, read_meta_inner};
use crate::guard::{call_host, run_ffi};
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
struct TrackTargetRs {
    index: u32,
    stage: *mut sift_abi::HostTransactionStage,
    cells: *mut c_void,
    direct: bool,
    plain: bool,
    index_att: [i16; SIFT_KEY_ORDER_MAX],
    heap_att: [i16; SIFT_KEY_ORDER_MAX],
    info: *mut sift_abi::PgIndexInfo,
    estate: *mut sift_abi::PgExecutorState,
    slot: *mut sift_abi::HostSlot,
    pred: *mut c_void,
    journal_att: i16,
}
impl Default for TrackTargetRs {
    fn default() -> Self {
        Self {
            index: 0,
            stage: ptr::null_mut(),
            cells: ptr::null_mut(),
            direct: false,
            plain: false,
            index_att: [0; SIFT_KEY_ORDER_MAX],
            heap_att: [0; SIFT_KEY_ORDER_MAX],
            info: ptr::null_mut(),
            estate: ptr::null_mut(),
            slot: ptr::null_mut(),
            pred: ptr::null_mut(),
            journal_att: 0,
        }
    }
}
impl TrackTargetRs {
    unsafe fn release_pg(&mut self) {
        if !self.slot.is_null() || !self.estate.is_null() {
            unsafe {
                let _ = leaf::f2r_free_track(self.slot, self.estate, &mut SiftErrBuf::default());
            }
            self.slot = ptr::null_mut();
            self.estate = ptr::null_mut();
        }
    }
}
struct TrackCtxRs {
    cid: u32,
    generation: u64,
    epoch: u64,
    cx: *mut sift_abi::HostMemCtx,
    busy: bool,
    live: bool,
    own: TrackTargetRs,
    copies: Vec<TrackTargetRs>,
    diff_cx: *mut sift_abi::HostMemCtx,
    hot: *mut c_void,
    recursive: bool,
}
impl Drop for TrackCtxRs {
    fn drop(&mut self) {
        unsafe {
            self.own.release_pg();
            for cp in &mut self.copies {
                cp.release_pg();
            }
        }
    }
}
unsafe extern "C" fn trk_ctx_release_cb(state: *mut c_void) {
    if !state.is_null() {
        unsafe { drop(Box::from_raw(state.cast::<TrackCtxRs>())) };
    }
}
unsafe fn setup_target(
    cx: *mut sift_abi::HostMemCtx,
    idx: *mut HostRel,
    heap: *mut HostRel,
    t: &mut TrackTargetRs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut c = leaf::RootTrackTarget::default();
        {
            crate::guard::call_host(|eb| {
                leaf::f2r_track_target(
                    cx,
                    idx.cast(),
                    heap,
                    t.index_att.as_mut_ptr(),
                    t.heap_att.as_mut_ptr(),
                    &mut c,
                    eb,
                )
            })
        }?;
        t.index = c.index_oid;
        let spec = c.spec;
        let st = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_get(
                idx,
                spec.cast(),
                output,
                eb,
            )
        })?;
        t.stage = st;
        t.cells = c.cells;
        t.direct = c.direct;
        t.plain = c.plain;
        t.journal_att = c.journal_att;
        if !t.plain {
            let mut e = leaf::RootPrepareTrack::default();
            {
                crate::guard::call_host(|eb| {
                    leaf::f2r_prepare_track(cx, idx.cast(), heap, &mut e, eb)
                })
            }?;
            t.info = e.info;
            t.estate = e.estate;
            t.slot = e.slot;
            t.pred = e.pred.cast();
        }
        Ok(())
    }
}
unsafe fn extract_leaf_call(
    t: &TrackTargetRs,
    td: *mut sift_abi::PgTupleDesc,
    ip: *const c_void,
    idx: *mut HostRel,
    key: *mut u8,
    rb: *mut CL0Bounds,
    is_new: bool,
) -> Result<(bool, bool), sift_host::SiftError> {
    let mut c = leaf::RootExtractKey::default();
    unsafe {
        crate::guard::call_host(|eb| {
            leaf::f2r_extract_key(
                td,
                ip,
                idx.cast(),
                t.cells,
                key,
                t.info,
                t.estate,
                t.slot,
                t.pred,
                t.index_att.as_ptr(),
                t.heap_att.as_ptr(),
                rb,
                t.direct,
                is_new,
                &mut c,
                eb,
            )
        })
    }?;
    Ok((c.held, c.has_bounds))
}
unsafe fn stage_for_target(
    t: &TrackTargetRs,
    diff_cx: *mut sift_abi::HostMemCtx,
    td: *mut sift_abi::PgTupleDesc,
    tid_ptr: *const c_void,
    is_update: bool,
) -> Result<(), sift_host::SiftError> {
    use crate::f2::storage::l0::ops::stage::part::sift_r3_stage_take_update;
    use crate::f2::storage::l0::ops::{
        CStageBy, SiftR3StageAddArgs, sift_r3_stage_add, sift_r3_stage_delete,
    };
    let mut errctx = [0u64; 25];
    let mut oc = leaf::RootStageOpen::default();
    unsafe {
        crate::guard::call_host(|eb| {
            leaf::f2r_stage_open(
                td,
                errctx.as_mut_ptr().cast(),
                tid_ptr,
                t.index,
                &mut oc,
                eb,
            )
        })
    }?;
    let idx = oc.idx;
    let spec = oc.spec;
    let tid_u64 = oc.tid;
    let next_tid_u64 = oc.next_id;
    let cmax = oc.cmax;
    let next_ip = oc.next_tid;
    struct CloseGuard {
        idx: *mut HostRel,
        errctx: *mut c_void,
    }
    impl Drop for CloseGuard {
        fn drop(&mut self) {
            unsafe { leaf::f2r_stage_close(self.idx, self.errctx.cast()) };
        }
    }
    let _cg = CloseGuard {
        idx: idx.cast(),
        errctx: errctx.as_mut_ptr().cast(),
    };
    let mut key = [0u8; sift_abi::format::SIFT_BOUND_BYTES];
    let (held, _) = unsafe {
        extract_leaf_call(
            t,
            td,
            tid_ptr,
            idx.cast(),
            key.as_mut_ptr(),
            ptr::null_mut(),
            false,
        )?
    };
    let mut staged = false;
    if is_update {
        let mut by = CStageBy::default();
        let mut queued = false;
        sift_r3_stage_take_update(t.stage, next_tid_u64, &mut by, &mut queued)?;
        let kept = if queued {
            by.unchanged
        } else {
            unsafe { sift_f2s3_trk_unchanged_take_rs(idx.cast(), next_ip) }
        };
        let mut range = crate::f2::storage::part::prune::CF2KeyRange::default();
        let mut has_range = false;
        if held {
            unsafe {
                crate::f2::storage::part::prune::sift_rs_f2_row_key_range(
                    spec.cast(),
                    t.cells,
                    &mut range,
                    &mut has_range,
                )
            }?;
        }
        let mut uc = false;
        unsafe {
            crate::guard::call_host(|eb| {
                leaf::f2r_stage_update(
                    td,
                    idx.cast(),
                    t.stage,
                    if has_range {
                        (&raw mut range).cast()
                    } else {
                        ptr::null_mut()
                    },
                    diff_cx,
                    t.info,
                    t.estate,
                    t.slot.cast(),
                    t.pred,
                    tid_u64,
                    queued,
                    t.plain,
                    kept,
                    &mut uc,
                    eb,
                )
            })
        }?;
        staged = uc;
        if queued && !staged {
            let mut nkey = [0u8; sift_abi::format::SIFT_BOUND_BYTES];
            let mut rb = CL0Bounds::default();
            let (ok, has_rb) = unsafe {
                extract_leaf_call(t, td, next_ip, idx.cast(), nkey.as_mut_ptr(), &mut rb, true)?
            };
            if !ok {
                return Err(crate::f2::storage::root::host::pg_sqlstate_err(
                    *b"XX000",
                    "a queued replacement satisfies its index predicate".to_owned(),
                    "",
                ));
            }
            by.row_bounds = if has_rb { &rb } else { ptr::null() };
            call_host(|eb| unsafe {
                sift_r3_stage_add(SiftR3StageAddArgs {
                    rel: idx.cast(),
                    st: t.stage,
                    key: nkey.as_ptr(),
                    tid: next_tid_u64,
                    by,
                    cells: ptr::null(),
                    elem: ptr::null(),
                    err: eb,
                })
            })?;
        }
        unsafe { leaf::f2r_reset_diff(t.slot, diff_cx.cast()) };
    }
    if !staged && held {
        let mut fc = leaf::RootFlushDelete::default();
        unsafe {
            sift_pg_base::host_result!(leaf::f2r_flush_delete(
                idx.cast(),
                t.stage,
                tid_u64,
                &mut fc
            ))
        }?;
        let cur_xid = fc.xid;
        let sub_id = fc.subid;
        let by = CStageBy {
            xid: cur_xid,
            cid: cmax,
            sub: sub_id,
            ..CStageBy::default()
        };
        call_host(|eb| unsafe { sift_r3_stage_delete(t.stage, key.as_ptr(), tid_u64, by, eb) })?;
    }
    Ok(())
}
struct BusyGuard {
    ctx: *mut TrackCtxRs,
    entry: *mut c_void,
    old_cx: *mut sift_abi::HostMemCtx,
}
impl Drop for BusyGuard {
    fn drop(&mut self) {
        unsafe {
            let ctx = &mut *self.ctx;
            ctx.busy = false;
            if ctx.recursive {
                let rcx = ctx.cx;
                drop(Box::from_raw(self.ctx));
                leaf::f2r_delete_recursive(self.old_cx.cast(), rcx);
            }
            let _ = self.entry;
        }
    }
}
pub(super) unsafe fn trk_trigger_rust(
    fcinfo: *mut sift_abi::HostCallInfo,
    datum_out: *mut usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *datum_out = 0;
        run_ffi(err, || {
            let h = sift_pg_base::guard::host_out(leaf::RootTrigger::default(), |output, eb| {
                leaf::f2r_trigger(fcinfo, output, eb)
            })?;
            if !h.is_row {
                return Ok(());
            }
            let leaf::RootTrigger {
                td,
                entry,
                tg_rel,
                trig_tup,
                new_tup,
                entry_cx,
                old_state,
                is_update,
                test_no_track,
                muted,
                ..
            } = h;
            let entry_index = h.index_oid;
            let entry_gen = h.generation;
            let cur_cid = h.cid;
            let stage_ep = h.epoch;
            let tgoid = h.tgoid;
            if test_no_track {
                if !muted && entry_index != 0 {
                    let oc = sift_pg_base::guard::host_out(core::ptr::null_mut(), |output, eb| {
                        leaf::f2r_open_track(entry_index, output, eb)
                    })?;
                    let idx = oc;
                    let m = read_meta_inner(idx.cast())?;
                    if (m.state_flags & SIFT_META_FLAG_DELETES_HEARD) != 0 {
                        set_heard_inner(idx.cast(), false, 0, 0)?;
                    }
                    leaf::f2r_mute_track(idx.cast(), entry);
                }
                return Ok(());
            }
            let mut cur_cx = ptr::null_mut();
            let mut ctx_ptr: *mut TrackCtxRs = old_state.cast();
            if !ctx_ptr.is_null() && (*ctx_ptr).busy {
                let rc = sift_pg_base::guard::host_out(
                    leaf::RootRecursiveTrack::default(),
                    |output, eb| leaf::f2r_recursive_track(output, eb),
                )?;
                cur_cx = rc.old;
                let boxed = Box::new(TrackCtxRs {
                    cid: 0,
                    generation: 0,
                    epoch: 0,
                    cx: rc.cx,
                    busy: false,
                    live: false,
                    own: TrackTargetRs::default(),
                    copies: Vec::new(),
                    diff_cx: ptr::null_mut(),
                    hot: rc.hot,
                    recursive: true,
                });
                ctx_ptr = Box::into_raw(boxed);
            } else if ctx_ptr.is_null()
                || (*ctx_ptr).generation != entry_gen
                || (*ctx_ptr).cid != cur_cid
                || (*ctx_ptr).epoch != stage_ep
            {
                if !ctx_ptr.is_null() {
                    drop(Box::from_raw(ctx_ptr));
                }
                let rc = sift_pg_base::guard::host_out(core::ptr::null_mut(), |output, eb| {
                    leaf::f2r_reset_track(entry, output, eb)
                })?;
                let boxed = Box::new(TrackCtxRs {
                    cid: 0,
                    generation: 0,
                    epoch: 0,
                    cx: entry_cx.cast(),
                    busy: false,
                    live: false,
                    own: TrackTargetRs::default(),
                    copies: Vec::new(),
                    diff_cx: ptr::null_mut(),
                    hot: rc,
                    recursive: false,
                });
                ctx_ptr = Box::into_raw(boxed);
                leaf::f2r_publish_track(entry, ctx_ptr.cast(), trk_ctx_release_cb);
            }
            (*ctx_ptr).busy = true;
            let _guard = BusyGuard {
                ctx: ctx_ptr,
                entry,
                old_cx: cur_cx.cast(),
            };
            let ctx = &mut *ctx_ptr;
            if ctx.generation == 0 {
                let lc = sift_pg_base::guard::host_out(
                    leaf::RootLiveTarget::default(),
                    |output, eb| leaf::f2r_live_target(entry_index, output, eb),
                )?;
                let live = lc.live;
                if live {
                    let idx = lc.idx;
                    if lc.ready {
                        setup_target(ctx.cx, idx.cast(), tg_rel.cast(), &mut ctx.own)?;
                    }
                    use crate::f2::storage::root::journal::host::sift_jrnl_index_oids;
                    let mut oids = core::ptr::null_mut();
                    let noids = sift_pg_base::guard::host_out(0, |output, eb| {
                        sift_jrnl_index_oids(tg_rel.cast(), &mut oids, output, eb)
                    })?;
                    for &cand in sift_pg_base::guard::opt_slice(oids, noids) {
                        if cand == entry_index {
                            continue;
                        }
                        let cc = sift_pg_base::guard::host_out(
                            leaf::RootCopyTarget::default(),
                            |output, eb| leaf::f2r_copy_target(cand, output, eb),
                        )?;
                        let cr = cc.idx;
                        if cr.is_null() {
                            continue;
                        }
                        let copy = cc.copy && meta_copies_trigger_inner(cr.cast(), tgoid)?;
                        if copy && !cc.skip {
                            let mut ct = TrackTargetRs::default();
                            setup_target(ctx.cx, cr.cast(), tg_rel.cast(), &mut ct)?;
                            ctx.copies.push(ct);
                        }
                        leaf::f2r_close_copy(cr.cast(), copy);
                    }
                    if !oids.is_null() {
                        pg_free(oids);
                    }
                    ctx.live = ctx.own.index != 0 || !ctx.copies.is_empty();
                    let dc = sift_pg_base::guard::host_out(core::ptr::null_mut(), |output, eb| {
                        leaf::f2r_diff_context(ctx.cx, idx.cast(), ctx.live, output, eb)
                    })?;
                    ctx.diff_cx = dc.cast();
                }
                ctx.cid = cur_cid;
                ctx.epoch = stage_ep;
                ctx.generation = entry_gen;
            }
            if ctx.live {
                if ctx.own.index != 0 && ctx.own.journal_att != 0 {
                    journal_ended_inner(
                        ctx.own.index,
                        ctx.own.journal_att,
                        tg_rel.cast(),
                        trig_tup.cast(),
                        new_tup.cast(),
                    )?;
                }
                for cp in &ctx.copies {
                    if cp.journal_att != 0 {
                        journal_ended_inner(
                            cp.index,
                            cp.journal_att,
                            tg_rel.cast(),
                            trig_tup.cast(),
                            new_tup.cast(),
                        )?;
                    }
                }
                let tc =
                    sift_pg_base::guard::host_out(leaf::RootChainTid::default(), |output, eb| {
                        leaf::f2r_chain_tid(td.cast(), ctx.hot, output, eb)
                    })?;
                if !tc.heap_only {
                    let tid_buf = [tc.hi, tc.lo, tc.offset];
                    if ctx.own.index != 0 {
                        stage_for_target(
                            &ctx.own,
                            ctx.diff_cx,
                            td.cast(),
                            tid_buf.as_ptr().cast(),
                            is_update,
                        )?;
                    }
                    for cp in &ctx.copies {
                        stage_for_target(
                            cp,
                            ctx.diff_cx,
                            td.cast(),
                            tid_buf.as_ptr().cast(),
                            is_update,
                        )?;
                    }
                }
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_f2r_sql_rs(
    id: c_int,
    fcinfo: *mut sift_abi::HostCallInfo,
    out: *mut usize,
    isnull: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _ = fcinfo;
        *out = 0;
        *isnull = false;
        run_ffi(err, || {
            match id {
                #[cfg(feature = "testing")]
                2 => {
                    let c = sift_pg_base::guard::host_out(
                        leaf::RootTestInitHash::default(),
                        |output, eb| leaf::f2r_test_init_hash(fcinfo, output, eb),
                    )?;
                    let idx = c.idx;
                    let init_hash = c.hash;
                    let m = read_meta_inner(idx.cast())?;
                    leaf::f2r_index_close(idx.cast(), true);
                    *out = usize::from(init_hash == m.schema_hash);
                }
                #[cfg(feature = "testing")]
                3 => {
                    let c = leaf::f2r_test_reset(fcinfo);
                    let mut d = 0u64;
                    let mut l = 0u64;
                    sift_f2s3_write_cells_take_rs(c, &mut d, &mut l);
                    use crate::f2::storage::root::maint::sql::{F2eField, emit_fields};
                    let fs = [F2eField::i64(d as i64), F2eField::i64(l as i64)];
                    *out = emit_fields(fcinfo, ptr::null_mut(), &fs)?;
                }
                #[cfg(feature = "testing")]
                4 | 5 => {
                    let c = sift_pg_base::guard::host_out(
                        leaf::RootTestSeal::default(),
                        |output, eb| leaf::f2r_test_seal(fcinfo, id == 5, output, eb),
                    )?;
                    if c.is_null {
                        *isnull = true;
                        return Ok(());
                    }
                    let idx = c.idx;
                    let heap = c.heap;
                    let allow_rearm = c.allow_rearm;
                    let ts = c.ts;
                    let mut step: c_int = 0;
                    let sr = call_host(|eb| {
                        super::track_prims::sift_f2s3_trk_seal_step_try(
                            idx.cast(),
                            allow_rearm,
                            true,
                            ts,
                            &mut step,
                            eb,
                        )
                    });
                    leaf::f2r_index_close(idx.cast(), true);
                    if !heap.is_null() {
                        leaf::f2r_close_heap(heap);
                    }
                    sr?;
                    let name = match step {
                        2 => c"busy",
                        0 => c"done",
                        1 => c"more",
                        5 => c"gone",
                        _ => c"other",
                    };
                    sift_pg_base::host_result!(crate::f2::storage::root::maint::sql::f2e_text(
                        name.as_ptr(),
                        out
                    ))?;
                }
                #[cfg(feature = "testing")]
                6 => {
                    let c = sift_pg_base::guard::host_out(
                        leaf::RootTestTrackXid::default(),
                        |output, eb| leaf::f2r_test_track_xid(fcinfo, output, eb),
                    )?;
                    let idx = c.idx;
                    let heap = c.heap;
                    let snap = c.snap;
                    let m = read_meta_inner(idx.cast());
                    let heard = m.as_ref().ok().and_then(|_| {
                        super::track::track_readiness_ver(
                            idx.cast(),
                            heap,
                            snap,
                            ptr::null_mut(),
                            ptr::null_mut(),
                        )
                        .ok()
                    });
                    leaf::f2r_index_close(idx.cast(), true);
                    leaf::f2r_close_heap(heap);
                    let m = m?;
                    let h = heard == Some(0);
                    use crate::f2::storage::root::maint::sql::{F2eField, emit_fields};
                    let fs = [F2eField::xid(m.track_xid), F2eField::bool(h)];
                    *out = emit_fields(fcinfo, ptr::null_mut(), &fs)?;
                }
                _ => {}
            }
            Ok(())
        })
    }
}
