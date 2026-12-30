use crate::preagg::pdl::{SiftErrBuf, SiftError, SiftStatus, c_void};
use core::ffi::{c_char, c_int};
use sift_abi::handles::{SiftParBarrier, SiftParLeader, SiftParMember, SiftSpool, SiftSpoolArena};
use sift_abi::{HostMemCtx, HostRel, PgList, PgSharedFileSet};
use sift_pg_base::pg::{externs as pge, server as pgs};
leaf!(sift_pdl_pg_read_link(p0: *mut HostRel, p1: *mut c_void, u0: u64, u1: u64) -> (out_u2: u64, out_u3: u64));
leaf!(sift_pdl_pg_verify_link(p0: *mut HostRel, p1: *mut c_void, u0: u64, u1: u64) -> (out_u2: u64, out_u3: u64));
leaf!(sift_pdl_pg_page_type(p0: *mut HostRel, u0: u64) -> (out_u2: u64, out_u3: u64));
leaf!(sift_pdl_pg_predicate_init(p0: *mut c_void, p1: *mut c_void, p2: *mut c_void) -> ());
leaf!(sift_pdl_pg_f2_slot_patch_datum(i2: i64, p0: *const c_void, p1: *mut c_void, p2: *const c_void, p3: *mut c_void, u0: u64) -> (out_u1: u64));
leaf!(sift_pdl_pg_predicate_eval(i2: i64, p0: *const c_void, p1: *const c_void, p2: *const c_void, p3: *mut c_void) -> (out_u0: u64));
leaf!(sift_pdl_pg_pdl_bad_pred_walk(p0: *mut c_void, u0: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_col_meta_lock(p0: *mut HostRel, p1: *mut c_void, p2: *mut c_void) -> (out_p3: *mut c_void));
leaf!(sift_pdl_pg_inspect_maintain_table_acl(p0: *mut HostRel, u0: u64) -> ());
leaf!(
    sift_pdl_pg_inspect_require_ready(
        p0: *mut c_void,
        p1: *mut HostRel,
        p2: *mut HostRel,
        p3: *mut c_void,
        u0: u64,
    ) -> ()
);
leaf!(sift_pdl_pg_agg_arms_noted(p0: *mut HostRel, p1: *const c_void, u0: u64) -> ());
leaf!(
    sift_pdl_pg_status_row(
        p0: *mut c_void,
        p1: *const c_void,
        p2: *const c_void,
        p3: *const c_void,
        u0: u64,
    ) -> ()
);
leaf!(sift_pdl_pg_tail_move_crash(u0: u64) -> ());
leaf!(sift_pdl_pg_crash_point() -> ());
leaf!(sift_pdl_pg_ledger_crash(u0: u64) -> ());
leaf!(sift_pdl_pg_test_phase_wait(u0: u64) -> ());
leaf!(sift_pdl_pg_get_current_timestamp(p0: *mut c_void) -> (out_i2: i64));
leaf!(sift_pdl_pg_elog(p0: *const c_void, u0: u64) -> ());
leaf!(sift_pdl_pg_api_shrink_blocked_by(p0: *mut c_void, u0: u64, u2: u64, u3: u64) -> (out_p1: *mut c_void, out_u1: u64, out_u2: u64));
leaf!(sift_pdl_pg_psprintf(p0: *mut c_void, u0: u64, u1: u64) -> (out_p1: *mut c_void));
leaf!(
    sift_pdl_pg_buf_file_create_file_set(
        p0: *mut c_void,
        p1: *const c_char,
        p2: *const c_void,
        p3: *const c_void,
        p4: *mut c_void,
        u0: u64,
        u1: u64,
        u2: u64,
    ) -> ()
);
leaf!(sift_pdl_pg_read_range(p0: *mut PgSharedFileSet, p1: *const c_char, u0: u64) -> (out_p2: *mut u8));
leaf!(sift_pdl_pg_read_links(p0: *mut PgSharedFileSet, p1: *const c_char) -> (out_i2: i64, out_p2: *mut u8, out_u0: u64));
leaf!(sift_pdl_pg_shared_file_set_init(p0: *mut PgSharedFileSet, p1: *mut SiftParLeader) -> ());
leaf!(sift_pdl_pg_shared_file_set_attach(p0: *mut PgSharedFileSet, p1: *mut c_void) -> ());
leaf!(sift_pdl_pg_par_enter(u0: u64) -> (out: *mut SiftParLeader));
leaf!(sift_pdl_pg_par_setup(i2: i64, p0: *mut SiftParLeader, p1: *const c_char, p2: *mut sift_abi::HostSnap, u0: u64, u1: u64) -> (out_u0: u64));
leaf!(sift_pdl_pg_par_launch(i2: i64, p0: *mut SiftParLeader, p1: *const c_char, p2: *mut HostRel, p3: *mut SiftParMember) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_par_wait(p0: *mut SiftParLeader) -> () => crate::host::sift_par_wait(p0.cast()));
pg_try_fn!(sift_pdl_pg_par_end(p0: *mut SiftParLeader) -> () => crate::host::sift_par_end(p0.cast()));
pg_try_fn!(sift_pdl_pg_par_worker_begin(p0: *mut SiftParMember, p1: *mut c_void) -> () => crate::host::sift_par_worker_begin(p0.cast(), p1));
pg_try_fn!(sift_pdl_pg_par_worker_end(p0: *mut SiftParMember) -> () => crate::host::sift_par_worker_end(p0.cast()));
pg_try_fn!(sift_pdl_pg_par_barrier_init(p0: *mut SiftParBarrier) -> () => crate::host::sift_par_barrier_init(p0.cast()));
pg_try_fn!(sift_pdl_pg_par_barrier_join(p0: *mut SiftParMember, p1: *mut SiftParBarrier, p2: *mut SiftParLeader) -> () => crate::host::sift_par_barrier_join(p0.cast(), p1.cast(), p2.cast()));
leaf!(sift_pdl_pg_par_barrier_await(i2: i64, p0: *mut SiftParMember) -> ());
leaf!(sift_pdl_pg_par_barrier_arrive(p0: *mut SiftParMember) -> (out_u0: u64));
leaf!(sift_pdl_pg_par_barrier_lead(p0: *mut SiftParMember) -> ());
pg_try_fn!(sift_pdl_pg_par_barrier_finish(p0: *mut SiftParMember) -> () => crate::host::sift_par_barrier_finish(p0.cast()));
pg_try_fn!(sift_pdl_pg_par_barrier_leave(p0: *mut SiftParMember) -> () => crate::host::sift_par_barrier_leave(p0.cast()));
pg_try_fn!(sift_pdl_pg_spool_arena_init(p0: *mut SiftSpoolArena, u0: u64) -> () => sift_pg_core::sys::runtime::spool::sift_spool_arena_init(p0.cast(), u0 as usize));
leaf!(sift_pdl_pg_spool_shared(p0: *mut SiftSpoolArena, p1: *mut PgSharedFileSet, p3: *const c_char) -> (out: *mut SiftSpool));
leaf!(sift_pdl_pg_spool_open(p0: *mut SiftSpoolArena, p1: *mut PgSharedFileSet, p3: *const c_char, p4: *const c_char) -> (out: *mut SiftSpool));
leaf!(
    sift_pdl_pg_spool_delete(
        p0: *mut SiftSpoolArena,
        p1: *mut PgSharedFileSet,
        p3: *const c_char,
        p4: *const c_char,
    ) -> ()
);
pg_try_fn!(sift_pdl_pg_struct_read_begin(p0: *mut HostRel, p1: *mut c_void) -> () => sift_pg_f2_storage::manifest::mf::rt_read::sift_struct_read_begin(p0, p1.cast()));
pg_try_fn!(sift_pdl_pg_struct_read_end(p0: *mut c_void) -> () => sift_pg_f2_storage::manifest::mf::rt_read::sift_struct_read_end(p0.cast()));
pg_try_fn!(sift_pdl_pg_manifest_walk_open(p0: *mut c_void, p1: *mut c_void) -> () => core::ptr::write(p1.cast(), sift_pg_f2_storage::manifest::mf::rt_read::sift_manifest_walk_open(p0.cast())));
pg_try_fn!(sift_pdl_pg_manifest_walk_close(p0: *mut c_void) -> () => sift_pg_f2_storage::manifest::mf::rt_read::sift_manifest_walk_close(p0.cast()));
leaf!(sift_pdl_pg_fsm_note_orphans(p0: *mut HostRel) -> ());
leaf!(sift_pdl_pg_f2_gate() -> ());
pg_try_fn!(sift_pdl_pg_mem_init_sub(p0: *mut c_void, p1: *const c_char, p2: *mut HostMemCtx, u0: u64, u1: u64) -> () => crate::host::sift_mem_init_sub(p0.cast(), p1, p2, u0 != 0, u1 as usize));
pg_try_fn!(sift_pdl_pg_mem_end(p0: *mut c_void) -> () => crate::host::sift_mem_end(p0.cast()));
pg_try_fn!(sift_pdl_pg_spool_arena_size(u0: u64) -> u64 => sift_pg_core::sys::runtime::spool::sift_spool_arena_size(u0 as usize) as u64);
leaf!(sift_pdl_pg_buffer_is_valid(p0: *mut c_void) -> (out_u0: u64));
pg_try_fn!(sift_pdl_pg_list_make1_oid(u0: u64) -> *mut PgList => pgs::lappend_oid(core::ptr::null_mut(), u0 as u32));
pg_try_fn!(sift_pdl_pg_list_make2_oid(u0: u64, u1: u64) -> *mut PgList => pgs::lappend_oid(pgs::lappend_oid(core::ptr::null_mut(), u0 as u32), u1 as u32));
pg_try_fn!(sift_pdl_pg_lappend(p0: *mut PgList, p1: *mut c_void) -> *mut PgList => pgs::lappend(p0, p1));
pg_try_fn!(sift_pdl_pg_list_concat(p0: *mut PgList, p1: *mut PgList) -> *mut PgList => pgs::list_concat(p0, p1));
pg_try_fn!(list_free_pg(l: *mut sift_abi::PgList) -> () => if !l.is_null() { pge::list_free(l); });
pg_try_fn!(bms_add_pg(b: *mut sift_abi::PgBitmapset, m: i32) -> *mut sift_abi::PgBitmapset => pgs::bms_add_member(b, m as c_int));
pg_try_fn!(bms_free_pg(b: *mut sift_abi::PgBitmapset) -> () => if !b.is_null() { pge::bms_free(b); });
leaf!(sift_pdl_pg_palloc0(u0: u64, u1: u64) -> (out_u0: u64));
pub(crate) fn sift_pdl_pg_repalloc(p0: *mut c_void, u0: u64) -> Result<*mut c_void, SiftError> {
    if p0.is_null() {
        return sift_pg_base::pg::mcxt::pg_alloc_cur(u0 as usize, false).map(|p| p.cast());
    }
    let mut eb = sift_abi::SiftErrBuf::default();
    let ptr = unsafe {
        sift_pg_base::c::sift_host_realloc(
            p0.cast(),
            core::ptr::null_mut(),
            (u0 as usize).max(1),
            &mut eb,
        )
    };
    if ptr.is_null() {
        return Err(sift_pg_base::pg::err_from_buf(
            sift_abi::SiftStatus::ErrOom,
            &eb,
        ));
    }
    Ok(ptr.cast())
}
pg_try_fn!(pfree_pg(p: *mut c_void) -> () => if !p.is_null() { pge::pfree(p.cast()); });
pg_try_fn!(sift_pdl_pg_pstrdup(p0: *const c_char) -> *mut c_char => pge::MemoryContextStrdup(pge::CurrentMemoryContext, p0));
pg_try_fn!(sift_pdl_pg_memory_context_alloc_zero(p0: *mut sift_abi::HostMemCtx, u0: u64) -> *mut c_void => pgs::MemoryContextAllocZero(p0, u0 as usize).cast());
pg_try_fn!(mcxt_create(parent: *mut sift_abi::HostMemCtx, name: &core::ffi::CStr, exact: bool) -> *mut sift_abi::HostMemCtx => if exact { crate::host::sift_mem_allocset_exact_create(parent, name.as_ptr()) } else { crate::host::sift_mem_allocset_create(parent, name.as_ptr()) });
pg_try_fn!(mcxt_reset(cx: *mut sift_abi::HostMemCtx) -> () => pge::MemoryContextReset(cx));
pg_try_fn!(mcxt_delete(cx: *mut sift_abi::HostMemCtx) -> () => pge::MemoryContextDelete(cx));
pg_try_fn!(sift_pdl_pg_memory_context_register_reset_callback(p0: *mut sift_abi::HostMemCtx, p1: *mut c_void) -> () => pge::MemoryContextRegisterResetCallback(p0, p1.cast()));
pg_try_fn!(sift_pdl_pg_list_append_unique_oid(p0: *mut PgList, u0: u64) -> *mut PgList => pge::list_append_unique_oid(p0.cast(), u0 as u32).cast());
pg_try_fn!(sift_pdl_pg_uncommitted_guard_init(p0: *mut c_void, p1: *mut HostRel) -> () => crate::host::sift_uncommitted_guard_init(p0.cast(), p1));
pg_try_fn!(sift_pdl_pg_uncommitted_guard_disarm(p0: *mut c_void) -> () => crate::host::sift_uncommitted_guard_disarm(p0.cast()));
leaf!(sift_pdl_pg_uncommitted_guard_rethrow(p0: *mut c_void, u0: u64) -> ());
pg_try_fn!(sift_pdl_pg_uncommitted_guard_finish(p0: *mut c_void, u0: u64) -> () => crate::host::sift_uncommitted_guard_finish(p0.cast(), u0 != 0));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_palloc_object(p0: *mut c_void, p1: *mut c_void) -> ());
pg_try_fn!(#[cfg(feature = "testing")] sift_pdl_pg_result_row(p0: *mut sift_abi::HostCallInfo, p1: *const u64, p2: *const bool) -> u64 => sift_pg_agg_plan_cold::plan::quarantine::pg_entry::sift_result_row(p0.cast(), p1.cast_mut(), p2.cast_mut()));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_tuple_result(p0: *mut sift_abi::HostCallInfo, p1: *const u64, p2: *const bool) -> (out_u0: u64));
pg_try_fn!(#[cfg(feature = "testing")] sift_pdl_pg_f2t_open_index(p0: *mut sift_abi::HostCallInfo, u0: u64) -> *mut HostRel => sift_pg_f2_storage_maint::storage::test_sql::common_capi::f2t_open_index(p0, u0 as c_int));
pg_try_fn!(#[cfg(feature = "testing")] sift_pdl_pg_f2t_open_col_index(p0: *mut sift_abi::HostCallInfo, u0: u64) -> *mut HostRel => sift_pg_f2_storage_maint::storage::test_sql::common_capi::f2t_open_col_index(p0, u0 as c_int));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_f2t_srf_begin(p0: *mut sift_abi::HostCallInfo) -> (out_u0: u64));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_f2t_srf_put(p0: *mut c_void, p1: *const u64, p2: *const bool) -> ());
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_f2t_record_result(p0: *mut sift_abi::HostCallInfo, p1: *const u64, p2: *const bool) -> (out_u0: u64));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_f2t_find_parts(i1: i64, i2: i64, p0: *mut c_void, p1: *mut c_void, p2: *mut c_void) -> (out_i3: i64, out_p3: *mut c_void));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_f2t_find_gen(i1: i64, p0: *mut c_void, u0: u64) -> (out_u0: u64));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_f2t_compact_gens(p0: *mut sift_abi::HostCallInfo, p1: *mut HostRel) -> (out_i1: i64, out_p2: *mut c_void));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_f2t_spec(p0: *mut HostRel, p1: *mut c_void, u0: u64, u1: u64) -> ());
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_f2t_arg_bound(i1: i64, p0: *mut sift_abi::HostCallInfo, p1: *mut u8) -> (out_u0: u64));
pg_try_fn!(#[cfg(feature = "testing")] sift_pdl_pg_f2t_check_compact_locks(p0: *mut HostRel, u0: u64) -> () => sift_pg_f2_storage_maint::storage::test_sql::common_capi::f2t_check_compact_locks(p0, u0));
#[cfg(feature = "testing")]
leaf!(
    sift_pdl_pg_f2t_require_nonnull(
        i1: i64,
        p0: *mut sift_abi::HostCallInfo,
        p1: *const c_char,
    ) -> ()
);
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_test_for_each_part(p0: *mut HostRel, p1: *mut c_void, p2: *mut c_void) -> ());
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_construct_array_builtin(i1: i64, p0: *mut c_void, u0: u64) -> (out_u0: u64));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_test_text(i1: i64, p0: *const c_char) -> (out_u0: u64));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_text_to_cstring(u0: u64) -> (out: *const c_char));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_palloc(p0: *mut c_void, u0: u64) -> (out_u1: u64));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_compact_candidates(i1: i64, p0: *mut c_void) -> (out_i2: i64, out_p1: *mut c_void));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_compact_hot_cut(i1: i64, p0: *mut HostRel, p1: *mut c_void, p2: *mut c_void, p3: *mut c_void, p4: *mut c_void, u1: u64, u2: u64, u3: u64) -> (out_u0: u64));
#[cfg(feature = "testing")]
leaf!(
    sift_pdl_pg_compact_test_delete_aborted(
        i1: i64,
        p0: *mut HostRel,
        p1: *mut c_void,
        u0: u64,
        u1: u64,
    ) -> ()
);
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_test_index(i1: i64, p0: *mut HostRel, p1: *mut c_void) -> (out_i2: i64, out_p2: *mut c_void));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_qset_add(p0: *mut HostRel) -> ());
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_f4_datum_wide(u0: u64, u1: u64, u2: u64) -> (out_u3: u64));
#[cfg(feature = "testing")]
leaf!(sift_pdl_pg_test_spec(i1: i64, p0: *mut HostRel) -> (out_u0: u64, out_u1: u64));
