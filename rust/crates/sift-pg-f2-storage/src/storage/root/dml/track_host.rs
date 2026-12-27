//! Rust-owned track trigger orchestration (`op 103`), `TrackCtx`/`TrackTarget` lifecycle,
//! and test SQL helpers for `f2_root_pg.c`.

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
pub(crate) fn sift_f2s3_write_cells_take_rs(reset: bool, det_out: *mut u64, lvs_out: *mut u64) {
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
    unsafe {
        *det_out = d;
        *lvs_out = l;
    }
}

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::storage::abi::base::pg_free;
use crate::f2::storage::root::dml::track::sift_f2s3_trk_unchanged_take_rs;
use crate::f2::storage::root::host::F2rCall;
use crate::f2::storage::root::journal::lookup::journal_ended_inner;
use crate::f2::storage::root::rel::meta_api::set_heard_inner;
use crate::f2::storage::root::rel::meta_ops::{meta_copies_trigger_inner, read_meta_inner};
use crate::guard::{host_try, run_ffi};

use sift_abi::format::SIFT_KEY_ORDER_MAX;

use crate::f2::storage::abi::consts::SIFT_META_FLAG_DELETES_HEARD;

struct TrackTargetRs {
    index: u32,
    stage: *mut c_void,
    cells: *mut c_void,
    direct: bool,
    plain: bool,
    index_att: [i16; SIFT_KEY_ORDER_MAX],
    heap_att: [i16; SIFT_KEY_ORDER_MAX],
    info: *mut c_void,
    estate: *mut c_void,
    slot: *mut c_void,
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
            let mut c = F2rCall::new()
                .with_i([4])
                .with_ptrs([self.slot, self.estate]);
            unsafe { c.r_void(103) };
            self.slot = ptr::null_mut();
            self.estate = ptr::null_mut();
        }
    }
}

struct TrackCtxRs {
    cid: u32,
    generation: u64,
    epoch: u64,
    cx: *mut c_void,
    busy: bool,
    live: bool,
    own: TrackTargetRs,
    copies: Vec<TrackTargetRs>,
    diff_cx: *mut c_void,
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
    cx: *mut c_void,
    idx: *mut c_void,
    heap: *mut c_void,
    t: &mut TrackTargetRs,
) -> Result<(), sift_host::SiftError> {
    let mut c = F2rCall::new().with_i([1]).with_ptrs([
        cx,
        idx,
        heap,
        t.index_att.as_mut_ptr().cast(),
        t.heap_att.as_mut_ptr().cast(),
    ]);
    unsafe { c.r_res(103) }?;
    t.index = c.u[0] as u32;
    let spec = c.p[5];
    let mut st = ptr::null_mut();
    host_try(|eb| unsafe {
        crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_get(idx, spec, &mut st, eb)
    })?;
    t.stage = st;
    t.cells = c.p[6];
    t.direct = c.b[0];
    t.plain = c.b[1];
    t.journal_att = c.i[1] as i16;
    if !t.plain {
        let mut e = F2rCall::new().with_i([2]).with_ptrs([cx, idx, heap]);
        unsafe { e.r_res(103) }?;
        t.info = e.p[3];
        t.estate = e.p[4];
        t.slot = e.p[5];
        t.pred = e.p[6];
    }
    Ok(())
}

unsafe fn extract_leaf_call(
    t: &TrackTargetRs,
    td: *mut c_void,
    ip: *const c_void,
    idx: *mut c_void,
    key: *mut u8,
    rb: *mut c_void,
    is_new: bool,
) -> Result<(bool, bool), sift_host::SiftError> {
    let mut c = F2rCall::new();
    c.i[0] = 3;
    c.p[0] = td;
    c.p[1] = ip.cast_mut();
    c.p[2] = idx;
    c.p[3] = t.cells;
    c.p[4] = key.cast();
    c.p[5] = t.info;
    c.p[6] = t.estate;
    c.p[7] = t.slot;
    c.i[1] = t.pred as usize as i64;
    c.i[2] = t.index_att.as_ptr() as usize as i64;
    c.i[3] = t.heap_att.as_ptr() as usize as i64;
    c.u[0] = rb as usize as u64;
    c.b[0] = t.direct;
    c.b[3] = is_new;
    unsafe { c.r_res(103) }?;
    Ok((c.b[1], c.b[2]))
}

unsafe fn stage_for_target(
    t: &TrackTargetRs,
    diff_cx: *mut c_void,
    td: *mut c_void,
    tid_ptr: *const c_void,
    is_update: bool,
) -> Result<(), sift_host::SiftError> {
    use crate::f2::storage::l0::ops::stage_part::sift_r3_stage_take_update;
    use crate::f2::storage::l0::ops::{CStageBy, sift_r3_stage_add, sift_r3_stage_delete};
    let mut errctx = [0u64; 25];
    let mut oc = F2rCall::new()
        .with_i([14])
        .with_u([u64::from(t.index)])
        .with_ptrs([td, errctx.as_mut_ptr().cast(), tid_ptr.cast_mut()]);
    unsafe { oc.r_res(103) }?;
    let idx = oc.p[3];
    let spec = oc.p[4];
    let tid_u64 = oc.u[1];
    let next_tid_u64 = oc.u[2];
    let cmax = oc.u[3] as u32;
    let next_ip = oc.p[5];
    struct CloseGuard {
        idx: *mut c_void,
        errctx: *mut c_void,
    }
    impl Drop for CloseGuard {
        fn drop(&mut self) {
            let mut cc = F2rCall::new()
                .with_i([15])
                .with_ptrs([self.idx, self.errctx]);
            unsafe { cc.r_void(103) };
        }
    }
    let _cg = CloseGuard {
        idx,
        errctx: errctx.as_mut_ptr().cast(),
    };
    let mut key = [0u8; sift_abi::format::SIFT_BOUND_BYTES];
    let (held, _) = unsafe {
        extract_leaf_call(
            t,
            td,
            tid_ptr,
            idx,
            key.as_mut_ptr(),
            ptr::null_mut(),
            false,
        )?
    };
    let mut staged = false;
    if is_update {
        let mut by = CStageBy::default();
        let mut queued = false;
        unsafe { sift_r3_stage_take_update(t.stage, next_tid_u64, &mut by, &mut queued) }?;
        let kept = if queued {
            by.unchanged
        } else {
            unsafe { sift_f2s3_trk_unchanged_take_rs(idx, next_ip) }
        };
        let mut range = crate::f2::storage::part::prune::CF2KeyRange::default();
        let mut has_range = false;
        if held {
            unsafe {
                crate::f2::storage::part::prune::sift_rs_f2_row_key_range(
                    spec,
                    t.cells,
                    &mut range,
                    &mut has_range,
                )
            }?;
        }
        let mut uc = F2rCall::new().with_i([16]).with_ptrs([td, idx, t.stage]);
        uc.p[3] = if has_range {
            (&raw mut range).cast()
        } else {
            ptr::null_mut()
        };
        uc.p[4] = diff_cx;
        uc.p[5] = t.info;
        uc.p[6] = t.estate;
        uc.p[7] = t.slot;
        uc.i[1] = t.pred as usize as i64;
        uc.u[0] = tid_u64;
        uc.b[0] = queued;
        uc.b[1] = t.plain;
        uc.b[2] = kept;
        unsafe { uc.r_res(103) }?;
        staged = uc.b[3];
        if queued && !staged {
            let mut nkey = [0u8; sift_abi::format::SIFT_BOUND_BYTES];
            let mut rb = [0u64; 12];
            let (ok, has_rb) = unsafe {
                extract_leaf_call(
                    t,
                    td,
                    next_ip,
                    idx,
                    nkey.as_mut_ptr(),
                    rb.as_mut_ptr().cast(),
                    true,
                )?
            };
            if !ok {
                return Err(crate::f2::storage::root::host::pg_sqlstate_err(
                    *b"XX000",
                    "a queued replacement satisfies its index predicate".to_owned(),
                    "",
                ));
            }
            by.row_bounds = if has_rb {
                rb.as_ptr().cast()
            } else {
                ptr::null()
            };
            host_try(|eb| unsafe {
                sift_r3_stage_add(
                    idx,
                    t.stage,
                    nkey.as_ptr(),
                    next_tid_u64,
                    by,
                    ptr::null(),
                    ptr::null(),
                    eb,
                )
            })?;
        }
        let mut rc = F2rCall::new().with_i([17]).with_ptrs([t.slot, diff_cx]);
        unsafe { rc.r_void(103) };
    }
    if !staged && held {
        let mut fc = F2rCall::new().with_i([15]).with_ptrs([idx]);
        fc.p[2] = t.stage;
        fc.u[0] = tid_u64;
        fc.b[0] = true;
        unsafe { fc.r_res(103) }?;
        let cur_xid = fc.u[1] as u32;
        let sub_id = fc.u[2] as u32;
        let by = CStageBy {
            xid: cur_xid,
            cid: cmax,
            sub: sub_id,
            ..CStageBy::default()
        };
        host_try(|eb| unsafe { sift_r3_stage_delete(t.stage, key.as_ptr(), tid_u64, by, eb) })?;
    }
    Ok(())
}

struct BusyGuard {
    ctx: *mut TrackCtxRs,
    entry: *mut c_void,
    old_cx: *mut c_void,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        unsafe {
            let ctx = &mut *self.ctx;
            ctx.busy = false;
            if ctx.recursive {
                let rcx = ctx.cx;
                drop(Box::from_raw(self.ctx));
                let mut dc = F2rCall::new().with_i([5]).with_ptrs([self.old_cx, rcx]);
                dc.r_void(103);
            }
            let _ = self.entry;
        }
    }
}

pub(super) unsafe fn trk_trigger_rust(
    fcinfo: *mut c_void,
    datum_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *datum_out = 0;
        run_ffi(err, || {
            let mut h = F2rCall::new().with_i([0]).with_ptrs([fcinfo]);
            h.r_res(103)?;
            if !h.b[0] {
                return Ok(());
            }
            let [_, td, entry, tg_rel, trig_tup, new_tup, entry_cx, old_state] = h.p;
            let [_, is_update, test_no_track, muted] = h.b;
            let entry_index = h.u[0] as u32;
            let entry_gen = h.u[1];
            let cur_cid = h.u[2] as u32;
            let stage_ep = h.u[3];
            let tgoid = h.u[4] as u32;

            if test_no_track {
                if !muted && entry_index != 0 {
                    let mut oc = F2rCall::new()
                        .with_i([6])
                        .with_u([u64::from(entry_index)])
                        .with_b([true]);
                    oc.r_res(103)?;
                    let idx = oc.p[0];
                    let m = read_meta_inner(idx)?;
                    if (m.state_flags & SIFT_META_FLAG_DELETES_HEARD) != 0 {
                        set_heard_inner(idx, false, 0, 0)?;
                    }
                    let mut cc = F2rCall::new()
                        .with_i([6])
                        .with_ptrs([idx, entry])
                        .with_b([false, true]);
                    cc.r_res(103)?;
                }
                return Ok(());
            }

            let mut cur_cx = ptr::null_mut();
            let mut ctx_ptr: *mut TrackCtxRs = old_state.cast();
            if !ctx_ptr.is_null() && (*ctx_ptr).busy {
                let mut rc = F2rCall::new().with_i([7]).with_b([true]);
                rc.r_res(103)?;
                cur_cx = rc.p[0];
                let boxed = Box::new(TrackCtxRs {
                    cid: 0,
                    generation: 0,
                    epoch: 0,
                    cx: rc.p[1],
                    busy: false,
                    live: false,
                    own: TrackTargetRs::default(),
                    copies: Vec::new(),
                    diff_cx: ptr::null_mut(),
                    hot: rc.p[2],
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
                let mut rc = F2rCall::new()
                    .with_i([7])
                    .with_b([false])
                    .with_ptrs([entry]);
                rc.r_res(103)?;
                let boxed = Box::new(TrackCtxRs {
                    cid: 0,
                    generation: 0,
                    epoch: 0,
                    cx: entry_cx,
                    busy: false,
                    live: false,
                    own: TrackTargetRs::default(),
                    copies: Vec::new(),
                    diff_cx: ptr::null_mut(),
                    hot: rc.p[2],
                    recursive: false,
                });
                ctx_ptr = Box::into_raw(boxed);
                let mut sc = F2rCall::new().with_i([8]).with_ptrs([
                    entry,
                    ctx_ptr.cast(),
                    trk_ctx_release_cb as *mut c_void,
                ]);
                sc.r_void(103);
            }

            (*ctx_ptr).busy = true;
            let _guard = BusyGuard {
                ctx: ctx_ptr,
                entry,
                old_cx: cur_cx,
            };
            let ctx = &mut *ctx_ptr;

            if ctx.generation == 0 {
                let mut lc = F2rCall::new()
                    .with_i([9])
                    .with_u([u64::from(entry_index)])
                    .with_ptrs([tg_rel, ctx.cx]);
                lc.r_res(103)?;
                let live = lc.b[0];
                if live {
                    let idx = lc.p[2];
                    if lc.b[1] {
                        setup_target(ctx.cx, idx, tg_rel, &mut ctx.own)?;
                    }
                    let mut ilc = F2rCall::new().with_ptrs([tg_rel]);
                    ilc.jt_res(64)?;
                    let oids: *mut u32 = ilc.p[1].cast();
                    let noids = ilc.i[0] as usize;
                    for i in 0..noids {
                        let cand = *oids.add(i);
                        if cand == entry_index {
                            continue;
                        }
                        let mut cc = F2rCall::new().with_i([10]).with_u([u64::from(cand)]);
                        cc.r_res(103)?;
                        let cr = cc.p[0];
                        if cr.is_null() {
                            continue;
                        }
                        let copy = cc.b[0] && meta_copies_trigger_inner(cr, tgoid)?;
                        if copy && !cc.b[1] {
                            let mut ct = TrackTargetRs::default();
                            setup_target(ctx.cx, cr, tg_rel, &mut ct)?;
                            ctx.copies.push(ct);
                        }
                        let mut cl = F2rCall::new().with_i([11]).with_ptrs([cr]).with_b([copy]);
                        cl.r_res(103)?;
                    }
                    if !oids.is_null() {
                        pg_free(oids.cast());
                    }
                    ctx.live = ctx.own.index != 0 || !ctx.copies.is_empty();
                    let mut dc = F2rCall::new()
                        .with_i([12])
                        .with_ptrs([ctx.cx, idx])
                        .with_b([ctx.live]);
                    dc.r_res(103)?;
                    ctx.diff_cx = dc.p[2];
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
                        tg_rel,
                        trig_tup,
                        new_tup,
                    )?;
                }
                for cp in &ctx.copies {
                    if cp.journal_att != 0 {
                        journal_ended_inner(cp.index, cp.journal_att, tg_rel, trig_tup, new_tup)?;
                    }
                }
                let mut tc = F2rCall::new().with_i([13]).with_ptrs([td, ctx.hot]);
                tc.r_res(103)?;
                if !tc.b[0] {
                    let mut tid_buf = [0u16; 3];
                    tid_buf[0] = (tc.u[0] & 0xFFFF) as u16;
                    tid_buf[1] = ((tc.u[0] >> 16) & 0xFFFF) as u16;
                    tid_buf[2] = tc.u[1] as u16;
                    if ctx.own.index != 0 {
                        stage_for_target(
                            &ctx.own,
                            ctx.diff_cx,
                            td,
                            tid_buf.as_ptr().cast(),
                            is_update,
                        )?;
                    }
                    for cp in &ctx.copies {
                        stage_for_target(cp, ctx.diff_cx, td, tid_buf.as_ptr().cast(), is_update)?;
                    }
                }
            }
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2r_sql_rs(
    id: c_int,
    fcinfo: *mut c_void,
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
                    // sift_test_f2_init_fork_hash_agrees
                    let mut c = F2rCall::new().with_i([4]).with_ptrs([fcinfo]);
                    c.r_res(18)?;
                    let idx = c.p[1];
                    let init_hash = c.u[0] as u32;
                    let m = read_meta_inner(idx)?;
                    let mut cc = F2rCall::new().with_i([3]).with_ptrs([idx]);
                    cc.r_void(19);
                    *out = usize::from(init_hash == m.schema_hash);
                }
                #[cfg(feature = "testing")]
                3 => {
                    // sift_test_f2_write_cells
                    let mut c = F2rCall::new().with_i([5]).with_ptrs([fcinfo]);
                    c.r_res(18)?;
                    let mut d = 0u64;
                    let mut l = 0u64;
                    sift_f2s3_write_cells_take_rs(c.b[0], &mut d, &mut l);
                    use crate::f2::storage::root::maint::maint_sql::{F2eField, emit_fields};
                    let fs = [F2eField::i64(d as i64), F2eField::i64(l as i64)];
                    *out = emit_fields(fcinfo, ptr::null_mut(), &fs)?;
                }
                #[cfg(feature = "testing")]
                4 | 5 => {
                    // sift_test_f2_track_seal_step / sift_test_f2_track_seal_step_at
                    let mut c = F2rCall::new()
                        .with_i([if id == 4 { 7 } else { 8 }])
                        .with_ptrs([fcinfo]);
                    c.r_res(18)?;
                    if c.b[0] {
                        *isnull = true;
                        return Ok(());
                    }
                    let idx = c.p[1];
                    let heap = c.p[2];
                    let allow_rearm = c.b[1];
                    let ts = c.i[1];
                    let mut step: c_int = 0;
                    let sr = host_try(|eb| {
                        super::track_prims::sift_f2s3_trk_seal_step_try(
                            idx,
                            allow_rearm,
                            true,
                            ts,
                            &mut step,
                            eb,
                        )
                    });
                    let mut ci = F2rCall::new().with_i([3]).with_ptrs([idx]);
                    ci.r_void(19);
                    if !heap.is_null() {
                        let mut ch = F2rCall::new().with_i([7]).with_ptrs([heap]);
                        ch.r_void(105);
                    }
                    sr?;
                    let name = match step {
                        2 => c"busy",
                        0 => c"done",
                        1 => c"more",
                        5 => c"gone",
                        _ => c"other",
                    };
                    let mut tc = F2rCall::new()
                        .with_i([8])
                        .with_ptrs([name.as_ptr().cast_mut().cast()]);
                    tc.e_res(49)?;
                    *out = tc.u[0] as usize;
                }
                #[cfg(feature = "testing")]
                6 => {
                    // sift_test_f2_track_xid
                    let mut c = F2rCall::new().with_i([11]).with_ptrs([fcinfo]);
                    c.r_res(18)?;
                    let idx = c.p[1];
                    let heap = c.p[2];
                    let snap = c.p[3];
                    let m = read_meta_inner(idx);
                    let heard = m.as_ref().ok().and_then(|_| {
                        super::track::track_readiness_ver(
                            idx,
                            heap,
                            snap,
                            ptr::null_mut(),
                            ptr::null_mut(),
                        )
                        .ok()
                    });
                    let mut ci = F2rCall::new().with_i([3]).with_ptrs([idx]);
                    ci.r_void(19);
                    let mut ch = F2rCall::new().with_i([7]).with_ptrs([heap]);
                    ch.r_void(105);
                    let m = m?;
                    let h = heard == Some(0);
                    use crate::f2::storage::root::maint::maint_sql::{F2eField, emit_fields};
                    let fs = [F2eField::xid(m.track_xid), F2eField::bool(h)];
                    *out = emit_fields(fcinfo, ptr::null_mut(), &fs)?;
                }
                _ => {}
            }
            Ok(())
        })
    }
}
