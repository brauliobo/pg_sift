use crate::preagg::pdl::derived_run::*;
pub(crate) unsafe fn sift_host_derived_status_run_pg(
    row: *mut c_void,
    heap: *mut sift_abi::HostRel,
    base: *mut c_void,
    index: *mut sift_abi::HostRel,
    read_cb: unsafe extern "C" fn(
        *mut sift_abi::HostRel,
        *mut c_void,
        *mut sift_abi::HostRel,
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
        *const crate::f2::preagg::derived::status::SiftDerivedDirty,
    ) -> *const c_char,
) {
    unsafe {
        pg_call(|| {
            let mut meta = { core::mem::zeroed::<CColMetaPageData>() };
            sift_pdl_pg_col_meta_read(index.cast(), (&raw mut meta).cast())?;
            let st = { crate::host::sift_f2_inspect_free(index) };
            let mut ctx = StatusSubCtx {
                kind: 4,
                check_lag: sift_pdl_check_lag(row) != 0,
                heap,
                base: base.cast(),
                index,
                meta: (&raw const meta).cast(),
                read_cb,
                out: { core::mem::zeroed::<CDerivedStatusReadOut>() },
            };
            let is_scope = rel_am(index.cast()) == sift_pdl_scope_am();
            let rel_blocks = i64::from(rel_nblocks(index.cast()));
            let size = rel_blocks * (BLCKSZ as i64);
            let reusable_bytes = st.reusable_blocks as i64 * (BLCKSZ as i64);
            let free_bytes = (st.reusable_blocks + st.quarantine_blocks + st.struct_pending_blocks)
                as i64
                * (BLCKSZ as i64);
            let info = sift_pdl_pg_api_shrink_blocked_by(
                index.cast(),
                u64::from(meta.shrink_blocked),
                u64::from(meta.high_water),
                rel_blocks as u64,
            )?;
            let shrink_blocked_by = info.0.cast::<c_char>();
            let busy = info.1 != 0;
            let tb = info.2 as i64;
            const SIFT_SUBXACT_ROLLBACK: u64 = 1;
            let sx = sift_pdl_pg_run_in_subxact(
                (&raw mut ctx).cast(),
                sift_pdl_current_context(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                SIFT_SUBXACT_ROLLBACK,
                0,
            )?;
            let e = sx;
            let mut format_note: *const c_char = ptr::null();
            let state_str: *const c_char;
            let mut due_str: *const c_char = ptr::null();
            let mut derived_lag: *const c_char = ptr::null();
            if !e.is_null() {
                let _ = { crate::host::sift_damage_caught(e) };
                let fn_a = sift_pdl_pg_psprintf(
                    e.cast(),
                    u64::from(meta.format_major),
                    u64::from(meta.format_minor),
                )?;
                format_note = fn_a.cast();
                state_str = c"failing".as_ptr();
                sift_pdl_pg_free_error_data(e)?;
            } else {
                let hw = i64::from({
                    crate::host::sift_fsm_effective_high_water(
                        index,
                        meta.high_water,
                        rel_blocks as u32,
                    )
                });
                due_str = {
                    due_cb(
                        ctx.out.state,
                        ctx.out.lagging,
                        is_scope,
                        st.reusable_blocks as i64,
                        hw,
                        rel_blocks,
                        tb,
                        &raw const ctx.out.dirty,
                    )
                };
                derived_lag = ctx.out.derived_lag;
                state_str = sift_derived_state_label(ctx.out.state, meta.failures_consec, busy);
            }
            let scopes = if e.is_null()
                && (ctx.out.state == PDL_DERIVED_READY || ctx.out.state == PDL_DERIVED_STALE)
            {
                1i64
            } else {
                0
            };
            let scope_stale =
                if scopes > 0 && (ctx.out.state == PDL_DERIVED_STALE || ctx.out.lagging) {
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
                ctx.out.dirty.dirty_rows,
                ctx.out.dirty.dirty_granules,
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
            sift_pdl_pg_status_row(
                row,
                (&raw const meta).cast_mut().cast(),
                vals.as_ptr().cast_mut().cast(),
                strs.as_ptr().cast_mut().cast(),
                fl,
            )
        });
    }
}
pub(crate) unsafe fn sift_host_derived_note_building(
    index: *mut sift_abi::HostRel,
    is_scope: bool,
) {
    let db = sift_pdl_my_database();
    unsafe {
        crate::host::sift_maint_note_derived_building(
            crate::host::sift_maint_table(),
            db,
            rel_oid(index.cast()),
            is_scope,
        );
    }
}
pub(crate) unsafe fn sift_host_derived_publish_hooks(
    _index: *mut c_void,
    info: *const sift_abi::PgIndexInfo,
    is_proj: bool,
    has_prev: bool,
    is_more: bool,
    after: bool,
) {
    pg_call(|| {
        if !after {
            if !info.is_null() {
                sift_pdl_pg_f2_progress_phase(12)?;
            }
            sift_pdl_pg_ledger_crash(u64::from(is_proj && has_prev))?;
        } else {
            unsafe {
                crate::host::sift_progress_build_count(1, 1);
                crate::host::sift_progress_build_phase(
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
pub(crate) fn sift_host_derived_now_and_io(io_snap_out: *mut c_void) -> i64 {
    pg_call_val(|| {
        let a = sift_pdl_pg_get_current_timestamp(io_snap_out)?;
        Ok(a)
    })
}
pub(crate) unsafe fn sift_host_derived_log_io_debug(has_io: bool, io_snap: *const c_void) {
    pg_call(|| sift_pdl_pg_elog(io_snap.cast_mut(), u64::from(has_io)));
}
pub(crate) unsafe fn sift_host_derived_step_open(
    indexoid: u32,
    is_manual: bool,
    out: *mut CStepOpen,
) -> bool {
    unsafe {
        pg_call_val(|| {
            {
                *out = CStepOpen::default()
            };
            let hr = sift_pdl_pg_index_get_relation(u64::from(indexoid), 1)?;
            let heapoid = hr as u32;
            {
                (*out).heapoid = heapoid
            };
            if heapoid == 0 {
                {
                    (*out).status = PDL_MSTEP_GONE
                };
                return Ok(false);
            }
            let lh = sift_pdl_pg_conditional_lock_relation_oid(
                u64::from(heapoid),
                PDL_ACCESS_SHARE_LOCK,
            )?;
            if lh == 0 {
                {
                    (*out).status = PDL_MSTEP_BUSY
                };
                return Ok(false);
            }
            let heap = sift_pdl_pg_try_relation_open(u64::from(heapoid), PDL_NO_LOCK)?;
            if heap.is_null() {
                sift_pdl_pg_unlock_relation_oid(u64::from(heapoid), PDL_ACCESS_SHARE_LOCK)?;
                {
                    (*out).status = PDL_MSTEP_GONE
                };
                return Ok(false);
            }
            let li = sift_pdl_pg_conditional_lock_relation_oid(
                u64::from(indexoid),
                PDL_SHARE_UPDATE_EXCL_LOCK,
            )?;
            if li == 0 {
                sift_pdl_pg_table_close(heap, PDL_ACCESS_SHARE_LOCK)?;
                {
                    (*out).status = PDL_MSTEP_BUSY
                };
                return Ok(false);
            }
            let index = sift_pdl_pg_try_index_open(u64::from(indexoid), PDL_NO_LOCK)?;
            let in_queue = (sift_pdl_maintenance_flags() & 64) != 0;
            let bad = index.is_null()
                || !{ sift_am_oid_is_derived(rel_am(index.cast())) }
                || (rel_indflags(index.cast()) & 1) == 0
                || (!is_manual
                    && in_queue
                    && (!{ crate::host::sift_maint_worker_options(index.cast()) }
                        || !derived_allows_async_refresh_rs(index.cast())?));
            if bad {
                if !index.is_null() {
                    sift_pdl_pg_index_close(index, PDL_SHARE_UPDATE_EXCL_LOCK)?;
                } else {
                    sift_pdl_pg_unlock_relation_oid(
                        u64::from(indexoid),
                        PDL_SHARE_UPDATE_EXCL_LOCK,
                    )?;
                }
                sift_pdl_pg_table_close(heap, PDL_ACCESS_SHARE_LOCK)?;
                {
                    (*out).status = PDL_MSTEP_GONE
                };
                return Ok(false);
            }
            let has_idx = || -> Result<bool, SiftError> {
                let il = sift_pdl_pg_relation_get_index_list(heap)?;
                let m = sift_pdl_pg_list_member_oid(il, u64::from(indexoid));
                Ok(m != 0)
            };
            if !has_idx()? {
                sift_pdl_pg_cache_invalidate_relcache(heap)?;
                if !has_idx()? {
                    sift_pdl_pg_index_close(index, PDL_SHARE_UPDATE_EXCL_LOCK)?;
                    sift_pdl_pg_table_close(heap, PDL_ACCESS_SHARE_LOCK)?;
                    {
                        (*out).status = PDL_MSTEP_BUSY
                    };
                    return Ok(false);
                }
            }
            let mut locks = ptr::null_mut();
            let locked = {
                crate::f2::scope::store::cur_rt::sift_derived_lock_inputs(
                    heap.cast(),
                    index.cast(),
                    &mut locks,
                )
            };
            if !locked {
                {
                    crate::f2::scope::store::cur_rt::sift_f2s_scope_tables_unlock(locks.cast())
                };
                sift_pdl_pg_index_close(index, PDL_SHARE_UPDATE_EXCL_LOCK)?;
                sift_pdl_pg_table_close(heap, PDL_ACCESS_SHARE_LOCK)?;
                {
                    (*out).status = PDL_MSTEP_BUSY
                };
                return Ok(false);
            }
            {
                (*out).heap = heap.cast();
                (*out).index = index.cast();
                (*out).locks = locks;
                (*out).blocks_before = rel_nblocks(index.cast());
                (*out).status = PDL_MSTEP_DONE;
            }
            Ok(true)
        })
    }
}
pub(crate) fn sift_host_derived_wal_bytes() -> u64 {
    sift_pdl_wal_bytes()
}
pub(crate) fn sift_host_derived_maintain_open(indexoid: u32) -> *mut c_void {
    pg_call_val(|| {
        let hr = sift_pdl_pg_index_get_relation(u64::from(indexoid), 0)?;
        let heap = sift_pdl_pg_table_open(
            u64::from(hr as u32),
            PDL_ACCESS_SHARE_LOCK,
            u64::from(false),
        )?;
        sift_pdl_pg_inspect_maintain_table_acl(heap, u64::from(indexoid))?;
        Ok(heap)
    })
}
pub(crate) unsafe fn sift_host_derived_maintain_close(heap: *mut sift_abi::HostRel) {
    pg_call(|| sift_pdl_pg_table_close(heap.cast(), PDL_ACCESS_SHARE_LOCK));
}
