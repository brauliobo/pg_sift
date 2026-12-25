//! Split submodule of `pdl_pg::derived_ops`.

use super::*;

pub(crate) unsafe fn sift_host_derived_status_run_pg(
    row: *mut c_void,
    heap: *mut c_void,
    base: *mut c_void,
    index: *mut c_void,
    read_cb: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        *mut c_void,
        *const c_void,
        bool,
        *mut CDerivedStatusReadOut,
    ),
    due_cb: unsafe extern "C" fn(
        u8,
        bool,
        bool,
        i64,
        i64,
        i64,
        i64,
        *const crate::f2c_preagg_derived_ffi::derived_status_ffi::SiftDerivedDirty,
    ) -> *const c_char,
) {
    pg_call(|| {
        let mut meta = unsafe { core::mem::zeroed::<CColMetaPageData>() };
        let ma = call_a(6, &[index, (&raw mut meta).cast()], &[], &[7])?;
        let st = unsafe { crate::f2_fsm_manifest_ffi::f2_rt_inspect::sift_f2_inspect_free(index) };
        let mut ctx = StatusSubCtx {
            kind: 4,
            check_lag: qa(2, row, ptr::null(), 14) != 0,
            heap,
            base,
            index,
            meta: (&raw const meta).cast(),
            read_cb,
            out: unsafe { core::mem::zeroed::<CDerivedStatusReadOut>() },
        };
        let is_scope = rel_am(index) == qa(1, ptr::null(), ptr::null(), 2) as u32;
        let rel_blocks = i64::from(rel_nblocks(index));
        let size = rel_blocks * (BLCKSZ as i64);
        let reusable_bytes = st.reusable_blocks as i64 * (BLCKSZ as i64);
        let free_bytes = (st.reusable_blocks + st.quarantine_blocks + st.struct_pending_blocks)
            as i64
            * (BLCKSZ as i64);
        let info = call_c(
            7,
            &[index],
            &[
                u64::from(meta.shrink_blocked),
                0,
                u64::from(meta.high_water),
                rel_blocks as u64,
            ],
            &[4, 6],
        )?;
        let shrink_blocked_by = info.p[1].cast::<c_char>();
        let busy = info.u[1] != 0;
        let tb = info.u[2] as i64;
        let mut sx = SiftPdlArgs::default();
        sx.i[0] = 11;
        sx.p[0] = (&raw mut ctx).cast();
        sx.p[1] = qa(1, ptr::null(), ptr::null(), 12) as *mut c_void; // CurrentMemoryContext
        leaf_a(6, &mut sx)?;
        let e = sx.p[0];
        let mut format_note: *const c_char = ptr::null();
        let state_str: *const c_char;
        let mut due_str: *const c_char = ptr::null();
        let mut derived_lag: *const c_char = ptr::null();
        if !e.is_null() {
            let _ = unsafe { crate::maint_pg_ffi::sift_damage_caught(e) };
            let fn_a = call_c(
                7,
                &[e],
                &[u64::from(meta.format_major), u64::from(meta.format_minor)],
                &[4, 7],
            )?;
            format_note = fn_a.p[1].cast();
            state_str = c"failing".as_ptr();
            let fe = call_a(2, &[e], &[], &[12])?;
        } else {
            let hw = i64::from(unsafe {
                crate::r3_f2_fm_ffi::fsm_entry_ffi::sift_fsm_effective_high_water(
                    index,
                    meta.high_water,
                    rel_blocks as u32,
                )
            });
            due_str = unsafe {
                due_cb(
                    ctx.out.state,
                    ctx.out.lagging,
                    is_scope,
                    st.reusable_blocks as i64,
                    hw,
                    rel_blocks,
                    tb,
                    (&raw const ctx.out.dirty).cast(),
                )
            };
            derived_lag = ctx.out.derived_lag;
            state_str =
                unsafe { sift_derived_state_label(ctx.out.state, meta.failures_consec, busy) };
        }
        let scopes = if e.is_null()
            && (ctx.out.state == PDL_DERIVED_READY || ctx.out.state == PDL_DERIVED_STALE)
        {
            1i64
        } else {
            0
        };
        let scope_stale = if scopes > 0 && (ctx.out.state == PDL_DERIVED_STALE || ctx.out.lagging) {
            1i64
        } else {
            0
        };
        let vals = [
            ctx.out.live_rows,
            size,
            free_bytes,
            ctx.out.slack_bytes,
            ctx.out.data_bytes,
            reusable_bytes,
            ctx.out.dirty.dirty_rows as i64,
            ctx.out.dirty.dirty_granules as i64,
            scopes,
            scope_stale,
            st.struct_pending_blocks as i64,
        ];
        let strs = [
            format_note,
            derived_lag,
            state_str,
            due_str,
            shrink_blocked_by,
        ];
        let fl = u64::from(ctx.out.has_slack)
            | (u64::from(ctx.out.dirty.dirty_known) << 1)
            | (u64::from(is_scope) << 2)
            | (u64::from(busy) << 3);
        let mut pw = SiftPdlArgs::default();
        pw.i[0] = 3;
        pw.i[1] = 3;
        pw.p[0] = row;
        pw.p[1] = (&raw const meta).cast_mut().cast();
        pw.p[2] = vals.as_ptr().cast_mut().cast();
        pw.p[3] = strs.as_ptr().cast_mut().cast();
        pw.u[0] = fl;
        leaf_c(7, &mut pw)
    });
}

pub(crate) unsafe fn sift_host_derived_note_building(index: *mut c_void, is_scope: bool) {
    let db = qa(1, ptr::null(), ptr::null(), 8) as u32;
    unsafe {
        crate::tbc_rest_ffi::maint_claim::sift_maint_note_derived_building(
            crate::maint_pg_ffi::runtime::sift_maint_table().cast(),
            db,
            rel_oid(index),
            is_scope,
        );
    }
}

pub(crate) unsafe fn sift_host_derived_publish_hooks(
    _index: *mut c_void,
    info: *const c_void,
    is_proj: bool,
    has_prev: bool,
    is_more: bool,
    after: bool,
) {
    pg_call(|| {
        if !after {
            if !info.is_null() {
                let mut pp = SiftPdlArgs::default();
                pp.i[0] = 1;
                pp.i[1] = 4;
                pp.u[0] = 12; // SIFT_F2_PHASE_WRITE
                leaf_a(6, &mut pp)?;
            }
            let cp = call_c(7, &[], &[u64::from(is_proj && has_prev)], &[4, 2])?;
        } else {
            unsafe {
                crate::r3_core_ffi::progress_ops::sift_progress_build_count(1, 1);
                crate::r3_core_ffi::progress_ops::sift_progress_build_phase(
                    if is_more {
                        c"checkpoint".as_ptr()
                    } else {
                        c"publish".as_ptr()
                    },
                    0,
                );
            }
        }
        Ok(())
    });
}

pub(crate) unsafe fn sift_host_derived_now_and_io(io_snap_out: *mut c_void) -> i64 {
    pg_call_val(|| {
        let a = call_c(7, &[io_snap_out], &[], &[4, 4])?;
        Ok(a.i[2])
    })
}

pub(crate) unsafe fn sift_host_derived_log_io_debug(has_io: bool, io_snap: *const c_void) {
    pg_call(|| {
        let mut a = SiftPdlArgs::default();
        a.i[0] = 4;
        a.i[1] = 5;
        a.u[0] = u64::from(has_io);
        a.p[0] = io_snap.cast_mut();
        leaf_c(7, &mut a)
    });
}

pub(crate) unsafe fn sift_host_derived_step_open(
    indexoid: u32,
    is_manual: bool,
    out: *mut CStepOpen,
) -> bool {
    pg_call_val(|| {
        unsafe { *out = CStepOpen::default() };
        let hr = call_a(4, &[], &[u64::from(indexoid), 1], &[1])?;
        let heapoid = hr.u[0] as u32;
        unsafe { (*out).heapoid = heapoid };
        if heapoid == 0 {
            unsafe { (*out).status = PDL_MSTEP_GONE };
            return Ok(false);
        }
        let lh = call_a(3, &[], &[u64::from(heapoid), PDL_ACCESS_SHARE_LOCK], &[10])?;
        if lh.u[0] == 0 {
            unsafe { (*out).status = PDL_MSTEP_BUSY };
            return Ok(false);
        }
        let heap = rel_open_op(6, heapoid, PDL_NO_LOCK, false)?;
        if heap.is_null() {
            let ul = call_a(3, &[], &[u64::from(heapoid), PDL_ACCESS_SHARE_LOCK], &[11])?;
            unsafe { (*out).status = PDL_MSTEP_GONE };
            return Ok(false);
        }
        let li = call_a(
            3,
            &[],
            &[u64::from(indexoid), PDL_SHARE_UPDATE_EXCL_LOCK],
            &[10],
        )?;
        if li.u[0] == 0 {
            rel_close_op(1, heap, PDL_ACCESS_SHARE_LOCK)?;
            unsafe { (*out).status = PDL_MSTEP_BUSY };
            return Ok(false);
        }
        let index = rel_open_op(7, indexoid, PDL_NO_LOCK, false)?;
        let in_queue = (qa(1, ptr::null(), ptr::null(), 21) & 64) != 0;
        let bad = index.is_null()
            || !unsafe { sift_am_oid_is_derived(rel_am(index)) }
            || (rel_indflags(index) & 1) == 0
            || (!is_manual
                && in_queue
                && (!unsafe { crate::maint_pg_ffi::pacer::sift_maint_worker_options(index) }
                    || !derived_allows_async_refresh_rs(index)?));
        if bad {
            if !index.is_null() {
                rel_close_op(3, index, PDL_SHARE_UPDATE_EXCL_LOCK)?;
            } else {
                let ul = call_a(
                    3,
                    &[],
                    &[u64::from(indexoid), PDL_SHARE_UPDATE_EXCL_LOCK],
                    &[11],
                )?;
            }
            rel_close_op(1, heap, PDL_ACCESS_SHARE_LOCK)?;
            unsafe { (*out).status = PDL_MSTEP_GONE };
            return Ok(false);
        }
        let mut has_idx = || -> Result<bool, SiftError> {
            let il = call_a(4, &[heap], &[], &[0])?;
            let m = call_c(
                7,
                &[il.u[0] as *mut c_void],
                &[u64::from(indexoid)],
                &[6, 6],
            )?;
            Ok(m.u[0] != 0)
        };
        if !has_idx()? {
            let inv = call_a(3, &[heap], &[], &[15])?;
            if !has_idx()? {
                rel_close_op(3, index, PDL_SHARE_UPDATE_EXCL_LOCK)?;
                rel_close_op(1, heap, PDL_ACCESS_SHARE_LOCK)?;
                unsafe { (*out).status = PDL_MSTEP_BUSY };
                return Ok(false);
            }
        }
        let mut locks = ptr::null_mut();
        let locked = unsafe {
            crate::f2b_scope_ffi::cur_rt::sift_derived_lock_inputs(heap, index, &mut locks)
        };
        if !locked {
            unsafe { crate::f2b_scope_ffi::cur_rt::sift_f2s_scope_tables_unlock(locks) };
            rel_close_op(3, index, PDL_SHARE_UPDATE_EXCL_LOCK)?;
            rel_close_op(1, heap, PDL_ACCESS_SHARE_LOCK)?;
            unsafe { (*out).status = PDL_MSTEP_BUSY };
            return Ok(false);
        }
        unsafe {
            (*out).heap = heap;
            (*out).index = index;
            (*out).locks = locks;
            (*out).blocks_before = rel_nblocks(index);
            (*out).status = PDL_MSTEP_DONE;
        }
        Ok(true)
    })
}

pub(crate) unsafe fn sift_host_derived_wal_bytes() -> u64 {
    qa(1, ptr::null(), ptr::null(), 16)
}

pub(crate) unsafe fn sift_host_derived_maintain_open(indexoid: u32) -> *mut c_void {
    pg_call_val(|| {
        let hr = call_a(4, &[], &[u64::from(indexoid)], &[1])?;
        let heap = rel_open_op(0, hr.u[0] as u32, PDL_ACCESS_SHARE_LOCK, false)?;
        let acl = call_c(7, &[heap], &[u64::from(indexoid)], &[3, 0])?;
        Ok(heap)
    })
}

pub(crate) unsafe fn sift_host_derived_maintain_close(heap: *mut c_void) {
    pg_call(|| rel_close_op(1, heap, PDL_ACCESS_SHARE_LOCK));
}
