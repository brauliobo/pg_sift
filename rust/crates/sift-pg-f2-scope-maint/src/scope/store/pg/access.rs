use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_FLAG_SCOPE};
use sift_abi::handles::{SiftManifestRead, SiftPartReadPage, SiftPartitionEntry, SiftSecInput, SiftSpool};
use sift_abi::{HostMemCtx, PgSharedFileSet, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_host::pg_consts::ERRCODE_FEATURE_NOT_SUPPORTED;
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::CSiftPartReadPage;
use sift_pg_core::sys::runtime::spool::{
    sift_spool_budget, sift_spool_close, sift_spool_read, sift_spool_rewind, sift_spool_write,
};
use sift_pg_f2_storage::storage::granule::part::write_abi::{CPartIn, CSecInput};
use sift_pg_sys::pg::{self, FileSet};

const SIFT_BUDGET_MAINT_MEM: c_int = 1;
const FROZEN_TRANSACTION_ID: u32 = 2;

#[repr(C)]
union FnCast<F: Copy> {
    raw: *mut c_void,
    func: F,
}

unsafe extern "C-unwind" {
    fn sift_tail_write_preferred(
        rel: *mut sift_abi::HostRel,
        ext: *const sift_abi::ffi::CSiftExtent,
        n: c_int,
        write_fn: Option<unsafe extern "C" fn(*mut c_void)>,
        arg: *mut c_void,
    );
}

sift_pg_base::pg_try_status_fns! {
    pub(super) sift_f2s_pg_gate_scope() => { #[cfg(feature = "testing")] sift_pg_base::pg::externs::sift_test_phase_wait(13); };
    pub(super) sift_f2s_pg_gate_scope_lookup() => { #[cfg(feature = "testing")] sift_pg_base::pg::externs::sift_test_phase_wait(66); };
    pub(super) sift_f2s_pg_gate_scope_handoff() => { #[cfg(feature = "testing")] sift_pg_base::pg::externs::sift_test_phase_wait(81); };
    pub(super) sift_f2s_pg_gate_scope_handoff_end() => { #[cfg(feature = "testing")] sift_pg_base::pg::externs::sift_test_phase_wait(110); };
    pub(super) sift_f2s_pg_gate_scope_next() => { #[cfg(feature = "testing")] sift_pg_base::pg::externs::sift_test_phase_wait(23); };
    pub(super) sift_f2s_pg_gate_build_scan() => { #[cfg(feature = "testing")] sift_pg_base::pg::externs::sift_test_phase_wait(2); };
    pub(super) sift_f2s_pg_gate_scope_deltas() => { #[cfg(feature = "testing")] sift_pg_base::pg::externs::sift_test_phase_wait(43); };
    pub(super) sift_f2s_pg_alloc_set_context_create_internal(p0: *mut HostMemCtx, p1: *const c_char, u1: u64, out_p2: *mut *mut HostMemCtx) => {
        *out_p2 = if u1 != 0 {
            pg::AllocSetContextCreateInternal(
                p0.cast(),
                p1,
                pg::ALLOCSET_SMALL_MINSIZE as usize,
                pg::ALLOCSET_SMALL_INITSIZE as usize,
                pg::ALLOCSET_SMALL_MAXSIZE as usize,
            ).cast()
        } else {
            crate::host::sift_mem_allocset_create(p0, p1)
        };
    };
    pub(super) sift_f2s_pg_mem_allocset_exact_create(p0: *mut HostMemCtx, p1: *const c_char, out_p2: *mut *mut HostMemCtx) => {
        *out_p2 = crate::host::sift_mem_allocset_exact_create(p0, p1);
    };
    pub(super) sift_f2s_pg_cache_create_context_in(p0: *const c_char, out_p2: *mut *mut HostMemCtx) => {
        *out_p2 = (sift_pg_f2_storage::host::bindings().crt.sift_cache_create_context_in)(pg::CurrentMemoryContext.cast(), p0);
    };
    pub(super) sift_f2s_pg_mem_delete_release(p0: *mut HostMemCtx) => {
        crate::host::sift_mem_delete_release(p0);
    };
    pub(super) sift_f2s_pg_memory_context_delete(p0: *mut HostMemCtx) => {
        pg::MemoryContextDelete(p0.cast());
    };
    pub(super) sift_f2s_pg_memory_context_alloc_huge(u1: u64, u2: u64, out_p0: *mut *mut c_void) => {
        let p = pg::MemoryContextAllocHuge(pg::CurrentMemoryContext, u1 as usize);
        if u2 != 0 {
            p.cast::<u8>().write_bytes(0, u1 as usize);
        }
        *out_p0 = p;
    };
    pub(super) sift_f2s_pg_repalloc_huge(p0: *mut c_void, u1: u64, out_p0: *mut *mut c_void) => {
        *out_p0 = if p0.is_null() {
            pg::MemoryContextAllocHuge(pg::CurrentMemoryContext, u1 as usize)
        } else {
            pg::repalloc_huge(p0, u1 as usize)
        };
    };
    pub(super) sift_f2s_pg_mem_alloc(p0: *mut sift_abi::HostMemTracker, p1: *mut HostMemCtx, u1: u64, out_p2: *mut *mut c_void) => {
        *out_p2 = if !p0.is_null() {
            crate::host::sift_mem_alloc(p0.cast(), p1, u1 as usize)
        } else {
            pg::MemoryContextAlloc(p1.cast(), u1 as usize)
        };
    };
    pub(super) sift_f2s_pg_mem_init(i0: i64, p0: *mut sift_abi::HostMemTracker, p1: *const c_char) => {
        crate::host::sift_mem_init(p0.cast(), p1, pg::CurrentMemoryContext.cast(), true, SIFT_BUDGET_MAINT_MEM, 1, i0 as c_int);
    };
    pub(super) sift_f2s_pg_mem_init_sub(p0: *mut sift_abi::HostMemTracker, p1: *const c_char, p2: *mut HostMemCtx, u1: u64) => {
        crate::host::sift_mem_init_sub(p0.cast(), p1, p2, false, u1 as usize);
    };
    pub(super) sift_f2s_pg_mem_used_fuse_par_merge_worker(p0: *mut sift_abi::HostMemTracker, out_u1: *mut u64) => {
        *out_u1 = crate::host::sift_mem_used(p0.cast()) as u64;
    };
    pub(super) sift_f2s_pg_mem_end(p0: *mut sift_abi::HostMemTracker) => {
        crate::host::sift_mem_end(p0.cast());
    };
    pub(super) sift_f2s_pg_init_string_info(p0: *mut sift_abi::ffi::CStringInfoData) => {
        pg::initStringInfo(p0.cast());
    };
    pub(super) sift_f2s_pg_file_set_create(p0: *mut PgSharedFileSet, p1: *const c_char, out_i0: *mut i64) => {
        *out_i0 = i64::from(pg::FileSetCreate(p0.cast(), p1));
    };
    pub(super) sift_f2s_pg_file_set_open(p0: *mut FileSet, p1: *const c_char, out_i0: *mut i64) => {
        *out_i0 = i64::from(pg::FileSetOpen(p0, p1, 0));
    };
    pub(super) sift_f2s_pg_check_for_interrupts(i0: i64, i1: i64, p0: *mut c_void, u1: u64, u3: u64) => {
        if (&raw const pg::InterruptPending).read() != 0 {
            pg::ProcessInterrupts();
        }
        let n = if u3 != 0 {
            pg::FileWrite(i0 as pg::File, p0.cast(), u1 as usize, i1, pg::WAIT_EVENT_BUFFILE_WRITE as u32)
        } else {
            pg::FileRead(i0 as pg::File, p0.cast(), u1 as usize, i1, pg::WAIT_EVENT_BUFFILE_READ as u32)
        };
        if n != u1 as isize {
            let msg = if u3 != 0 { "could not write scope pair page" } else { "could not read scope pair page" };
            sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err::<(), SiftError>(SiftError::host_sqlstate(pg::ERRCODE_IO_ERROR as u32, msg)));
        }
    };
    pub(super) sift_f2s_pg_colz_require(i0: i64, p0: *const c_char) => {
        if !sift_pg_base::colz::sift_colz_available(i0 as c_int) {
            let what = if p0.is_null() { "" } else { CStr::from_ptr(p0).to_string_lossy().into_owned().leak() };
            sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
                Err::<(), SiftError>(SiftError::host_sqlstate(
                    ERRCODE_FEATURE_NOT_SUPPORTED,
                    format!("sift: {what} uses unavailable compression algorithm {}", i0 as c_int),
                ))
            });
        }
    };
    pub(super) sift_f2s_pg_spool_write(p0: *mut SiftSpool, p1: *const c_void, u1: u64) => {
        sift_spool_write(p0.cast(), p1.cast(), u1 as usize);
    };
    pub(super) sift_f2s_pg_spool_rewind(p0: *mut SiftSpool) => {
        sift_spool_rewind(p0.cast());
    };
    pub(super) sift_f2s_pg_spool_read(p0: *mut SiftSpool, p1: *mut c_void, u1: u64) => {
        sift_spool_read(p0.cast(), p1.cast(), u1 as usize);
    };
    pub(super) sift_f2s_pg_spool_budget(u1: u64, out_p0: *mut *mut SiftSpool) => {
        *out_p0 = sift_spool_budget(u1 as usize).cast();
    };
    pub(super) sift_f2s_pg_spool_close(p0: *mut SiftSpool) => {
        sift_spool_close(p0.cast());
    };
    pub(super) sift_f2s_pg_xid_to_fxid(
        i0: i64,
        p0: *mut sift_abi::HostRel,
        p1: *const SiftSecInput,
        p2: *mut sift_pg_base::abi::CSiftPartDesc,
        p3: *mut c_void,
        p4: *mut sift_pg_base::abi::CSiftPartDesc,
        u1: u64,
        u2: u64,
        u3: u64,
        u4: u64,
        u5: u64,
    ) => {
        let fxid = sift_pg_f2_storage::storage::granule::core::sift_xid_to_fxid(FROZEN_TRANSACTION_ID);
        let mut part_in = CPartIn::new_zeroed();
        part_in.part_gen = u1;
        part_in.granule_rows = SIFT_GRANULE_ROWS as u32;
        part_in.inline_extent_cap = -1;
        part_in.min_xid = fxid;
        part_in.max_xid = fxid;
        part_in.bulk_tail = u5 != 0;
        if i0 < 0 {
            let mut sec = CSecInput::new_zeroed();
            sec.tag = u2 as u16;
            sec.flags = u3 as u16;
            sec.data = p1.cast();
            sec.len = u4;
            sec.fill_arg = p3;
            sec.fill = FnCast { raw: p2.cast() }.func;
            part_in.sections = &raw const sec;
            part_in.nsections = 1;
            let d = crate::host::sift_part_write(p0, (&raw const part_in).cast());
            p4.cast::<sift_pg_f2_storage::storage::abi::base::CPartDesc>().write(d);
        } else {
            let ring = pg::GetAccessStrategy(pg::BufferAccessStrategyType(2));
            let ring_slot = (&raw const sift_pg_base::pg::externs::sift_maint_ring).cast_mut();
            let prev = ring_slot.read();
            part_in.flags = SIFT_PART_FLAG_SCOPE;
            part_in.nrows = u2;
            part_in.sections = p1.cast();
            part_in.nsections = i0 as c_int;
            ring_slot.write(ring.cast());
            let mut d = sift_pg_f2_storage::storage::abi::base::CPartDesc::new_zeroed();
            let res = guard(|| {
                d = crate::host::sift_part_write(p0, (&raw const part_in).cast());
            });
            ring_slot.write(prev);
            pg::FreeAccessStrategy(ring);
            if let Err(err) = res {
                let loc = &*(&raw const (*p0.cast::<pg::RelationData>()).rd_locator).cast::<sift_abi::ffi::CRelFileLocator>();
                crate::host::sift_fsm_note_orphans(loc);
                sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err::<(), SiftError>(err.into()));
            }
            p2.cast::<sift_pg_f2_storage::storage::abi::base::CPartDesc>().write(d);
        }
    };
    pub(super) sift_f2s_pg_part_set_read_page_w5a_part_set_read_page(
        p0: *mut sift_pg_col::host::types::CSiftPart,
        p1: *mut c_void,
        u1: u64,
        u2: u64,
        out_p1: *mut *mut SiftPartReadPage,
        out_u2: *mut u64,
    ) => {
        *out_u2 = u2;
        *out_p1 = p1.cast();
        if u1 != 0 {
            *out_p1 = (*p0).read_page.cast();
            *out_u2 = u64::from((*p0).read_page_mask);
            (*p0).read_page = pg::palloc0(size_of::<CSiftPartReadPage>()).cast();
            (*p0).read_page_mask = 0;
        } else {
            let rp = (*out_p1).cast::<CSiftPartReadPage>();
            (*p0).read_page = rp;
            (*p0).read_page_mask = if rp.is_null() { 0 } else { *out_u2 as u8 };
        }
    };
    pub(super) sift_f2s_pg_manifest_new_gen(p0: *mut sift_abi::HostRel, u1: u64, out_u2: *mut u64) => {
        *out_u2 = sift_pg_base::pg::externs::sift_manifest_new_gen(p0, u1 as u32);
    };
    pub(super) sift_f2s_pg_manifest_read_parts(
        p0: *mut sift_abi::HostRel,
        p1: *const SiftPartitionEntry,
        out_i0: *mut i64,
        out_p2: *mut *mut sift_pg_base::abi::CSiftPartDesc,
    ) => {
        let mut np: c_int = 0;
        *out_p2 = crate::preagg::common::sift_manifest_read_parts(p0, p1.cast(), &mut np).cast();
        *out_i0 = i64::from(np);
    };
    pub(super) sift_f2s_pg_manifest_read_range(p0: *mut sift_abi::HostRel, p1: *mut SiftManifestRead) => {
        let r = sift_pg_f2_storage::storage::compact::runner::drop_api::sift_manifest_read_range(&*p0);
        p1.cast::<sift_pg_f2_storage::storage::abi::structs::CSiftManifestRead>().write(r);
    };
    pub(super) sift_f2s_pg_tail_write_preferred(
        i0: i64,
        p0: *mut sift_abi::HostRel,
        p1: *const sift_abi::ffi::CSiftExtent,
        p2: *mut c_void,
        p3: *mut c_void,
    ) => {
        let cb: Option<unsafe extern "C" fn(*mut c_void)> = FnCast { raw: p2 }.func;
        sift_tail_write_preferred(p0, p1, i0 as c_int, cb, p3);
    };
    pub(super) sift_f2s_pg_horizon_u64(p0: *mut sift_abi::HostRel, out_u1: *mut u64) => {
        *out_u1 = (sift_pg_f2_storage::host::bindings().crt.sift_horizon)(p0).value;
    };
    pub(super) sift_f2s_pg_horizon_vacuum_read_begin(p0: *mut sift_abi::HostRel) => {
        crate::host::sift_horizon_vacuum_read_begin(p0);
    };
    pub(super) sift_f2s_pg_xact_touch_bridge_pin_rel(p0: *mut sift_abi::HostRel, out_u1: *mut u64, out_u2: *mut u64) => {
        (sift_pg_f2_storage::host::bindings().crt.sift_xact_touch)();
        crate::host::sift_horizon_vacuum_read_pin(p0.as_ref());
        let lock_id = (*p0.cast::<pg::RelationData>()).rd_lockInfo.lockRelId;
        *out_u1 = u64::from(lock_id.relId) | (u64::from(lock_id.dbId) << 32);
        *out_u2 = u64::from(pg::GetCurrentSubTransactionId());
    };
    pub(super) sift_f2s_pg_horizon_read_guard(p0: *mut sift_abi::HostRel, out_u1: *mut u64) => {
        *out_u1 = u64::from(crate::host::sift_horizon_read_guard(p0));
    };
    pub(super) sift_f2s_pg_vacuum_delay_point() => {
        sift_pg_sys::version::vacuum_delay_point();
    };
    pub(super) sift_f2s_pg_f2_pace_pay() => {
        crate::host::sift_f2_pace_pay();
    };
}
sift_pg_base::pg_status! {
    pub(super) fn sift_f2s_pg_error_seg_corrupt(p0: *mut sift_abi::HostRel, p1: *const c_char, u1: u64);
    pub(super) fn sift_f2s_pg_error_corrupt(p0: *mut sift_abi::HostRel, p1: *const c_char);
    pub(super) fn sift_f2s_pg_error_invariant_fail(p0: *const c_char);
    pub(super) fn sift_f2s_pg_error_bad_opt_err(p0: *const c_char, p1: *const c_char);
    pub(super) fn sift_f2s_pg_error_unsupported_member_err(p0: *const c_char, p1: *mut sift_abi::HostRel, u1: u64);
    pub(super) fn sift_f2s_pg_error_limit_exceeded_err(p0: *const c_char, p1: *const c_char);
    pub(super) fn sift_f2s_pg_error_w4_unsupported_dims_err();
    pub(super) fn sift_f2s_pg_error_w5b_open_stale_err(i0: i64, p0: *mut sift_abi::HostRel, u1: u64, u2: u64);
    pub(super) fn sift_f2s_pg_error_w6a_err_budget_small(u1: u64, u2: u64);
    pub(super) fn sift_f2s_pg_error_w5b_check_pair_types(p0: *const c_char);
    pub(super) fn sift_f2s_pg_error_w6a_validate_index_shape(p0: *const c_char);
    pub(super) fn sift_f2s_pg_error_fileset_open_files(p0: *const c_char);
    pub(super) fn sift_f2s_pg_error_w5a_batch_alloc(u1: u64);
    pub(super) fn sift_f2s_pg_error_flip_page();
    pub(super) fn sift_f2s_pg_memory_context_alloc_zero(p0: *mut HostMemCtx, p1: *const c_void, p2: *const c_void, u1: u64);
    pub(super) fn sift_f2s_pg_file_set_init(p0: *mut PgSharedFileSet, p2: *mut HostMemCtx, u1: u64);
    pub(super) fn sift_f2s_pg_manifest_any_partition(p0: *mut sift_abi::HostRel, p1: *mut c_void);
    pub(super) fn sift_f2s_pg_struct_read_begin(p0: *mut sift_abi::HostRel, p1: *mut c_void, p2: *mut c_void, u1: u64, u3: u64, out_u2: *mut u64, out_u4: *mut u64);
    pub(super) fn sift_f2s_pg_maxalign(u1: u64, u2: u64, out_p0: *mut *mut c_void);
}
