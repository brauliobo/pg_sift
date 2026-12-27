use crate::crt::host::pg;
use core::cell::Cell;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;

use sift_abi::ffi::CRelFileLocator;

use crate::abi::consts::ROLE_PG_READ_ALL_STATS;
use crate::abi::pg_types::CMetaRelInfoOut;
use crate::crt::dispatch::{sift_subxact_callback, sift_xact_callback};
use crate::crt::host::cb_sql::prog_exit_cb;
use crate::crt::host::cb_sql::prog_subxact_cb;
use crate::crt::host::cb_sql::prog_xact_cb;
use crate::crt::host::pg_syms::ACCESS_SHARE_LOCK;
use crate::crt::host::pg_syms::BufFileClose;
use crate::crt::host::pg_syms::CurrentResourceOwner;
use crate::crt::host::pg_syms::GetSessionUserId;
use crate::crt::host::pg_syms::GetUserId;
use crate::crt::host::pg_syms::MemoryContextAllocExtended;
use crate::crt::host::pg_syms::MemoryContextDelete;
use crate::crt::host::pg_syms::MemoryContextRegisterResetCallback;
use crate::crt::host::pg_syms::MemoryContextReset;
use crate::crt::host::pg_syms::MemoryContextSetParent;
use crate::crt::host::pg_syms::MyDatabaseId;
use crate::crt::host::pg_syms::MyProcPid;
use crate::crt::host::pg_syms::ResourceOwnerDelete;
use crate::crt::host::pg_syms::ResourceOwnerRelease;
use crate::crt::host::pg_syms::TopMemoryContext;
use crate::crt::host::pg_syms::hash_destroy;
use crate::crt::host::pg_syms::read_stream_end;
use crate::crt::host::pg_syms::relation_close;
use crate::crt::host::pg_syms::sift_catalog;
use crate::crt::host::pg_syms::sift_col_is_index;
use crate::crt::host::pg_syms::sift_dir_free;
use crate::crt::host::pg_syms::sift_directory_inspect_ops;
use crate::crt::host::pg_syms::sift_dsm_try;
use crate::crt::host::pg_syms::sift_f1_table_inspect_ops;
use crate::crt::host::pg_syms::sift_f2_inspect_ops;
use crate::crt::host::pg_syms::sift_f2_pace_pages;
use crate::crt::host::pg_syms::sift_page_init_data;
use crate::crt::host::pg_syms::sift_page_set_used;
use crate::crt::host::pg_syms::sift_tbl_is_table;
use crate::crt::host::pg_syms::work_mem;
use crate::csys::dsmreg_entry::sift_dsm_find;
use sift_pg_f2_storage::manifest::legacy_fsm::mf_rt_read::sift_struct_read_active;

const PROGRESS_TOTAL: usize = 4096 + 256 * 2048;

std::thread_local! {
    static PROG_HOOKS_DONE: Cell<bool> = const { Cell::new(false) };
    static HOR_CBS_DONE: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "C" fn progress_dsm_init(ptr: *mut c_void, _arg: *mut c_void) {
    // SAFETY: zeroes `Progress` (4096 + 256*2048 bytes) and initializes header/slot spinlocks and epoch.
    unsafe {
        ptr::write_bytes(ptr.cast::<u8>(), 0, PROGRESS_TOTAL);
        let now = crate::crt::host::sift_r3_host_now_us();
        *ptr.cast::<i64>() = now;
        // `header.data.lock` is at offset 8; `slots[i].data.lock` is at 4096 + i*2048.
        pg::sift_crt_pg_spin_init(ptr.cast::<u8>().add(8).cast());
        for i in 0..256usize {
            pg::sift_crt_pg_spin_init(ptr.cast::<u8>().add(4096 + i * 2048).cast());
        }
    }
}

#[cfg(feature = "testing")]
fn record_phase_visit(which: usize) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        use std::sync::OnceLock;
        const CRT_PHASE_NAMES: [&[u8]; 30] = [
            b"release_grant.visits",
            b"tracking_slot.visits",
            b"release_container_slot.visits",
            b"mark_children.visits",
            b"resolve_pending_resets_slow.visits",
            b"register_container.visits",
            b"container_lookup.visits",
            b"container_reserve.visits",
            b"find_any_tracked_entry.visits",
            b"claim.visits",
            b"snapshot.visits",
            b"progress_visit.visits",
            b"publish.visits",
            b"progress_exit.visits",
            b"progress_subxact.visits",
            b"transition.visits",
            b"progress_build_unit.visits",
            b"progress_enter.visits",
            b"record_value.visits",
            b"progress_finish.visits",
            b"limit_defaults.visits",
            b"resource_bounds.visits",
            b"sample_rows.visits",
            b"progress_sum.visits",
            b"report_row.visits",
            b"resource_usage.visits",
            b"progress_explain.visits",
            b"progress_rows.visits",
            b"object_access.visits",
            b"take_bytes.visits",
        ];
        static MAP: OnceLock<[usize; CRT_PHASE_NAMES.len()]> = OnceLock::new();
        if which >= CRT_PHASE_NAMES.len() {
            return;
        }
        let map = MAP.get_or_init(|| {
            let mut out = [usize::MAX; CRT_PHASE_NAMES.len()];

            {
                let n = pg::sift_crt_pg_resource_count() as usize;
                let res = pg::sift_crt_pg_resources() as usize
                    as *const crate::crt::host::cache_prog::CSiftResource;
                if !res.is_null() {
                    for i in 0..n {
                        let id_p = (*res.add(i)).id;
                        if id_p.is_null() {
                            continue;
                        }
                        let id_b = CStr::from_ptr(id_p).to_bytes();
                        for (k, &want) in CRT_PHASE_NAMES.iter().enumerate() {
                            if out[k] == usize::MAX && id_b == want {
                                out[k] = i;
                            }
                        }
                    }
                }
            }
            out
        });
        let rid = map[which];
        if rid < 4096 {
            crate::crt::host::pg_syms::sift_backend_visits[rid] =
                crate::crt::host::pg_syms::sift_backend_visits[rid].wrapping_add(1);
        }
    }
}

pub(crate) unsafe fn mcxt_parent(p0: *const sift_abi::HostMemCtx, i0: i64) -> u64 {
    unsafe {
        if i0 != 0 {
            TopMemoryContext as usize as u64
        } else {
            pg::sift_crt_pg_parent(p0)
        }
    }
}

pub(crate) unsafe fn mcxt_set_parent(p0: *const sift_abi::HostMemCtx, p1: *const c_void) -> u64 {
    unsafe {
        MemoryContextSetParent(p0.cast_mut(), p1.cast_mut().cast());
        0
    }
}

pub(crate) unsafe fn mcxt_delete(p0: *const sift_abi::HostMemCtx) -> u64 {
    unsafe {
        MemoryContextDelete(p0.cast_mut());
        0
    }
}

pub(crate) unsafe fn mcxt_reset(p0: *const sift_abi::HostMemCtx) -> u64 {
    unsafe {
        MemoryContextReset(p0.cast_mut());
        0
    }
}

pub(crate) unsafe fn mcxt_reg_cb(p0: *const sift_abi::HostMemCtx, p1: *const c_void) -> u64 {
    unsafe {
        MemoryContextRegisterResetCallback(p0.cast_mut(), p1.cast_mut());
        0
    }
}

pub(crate) unsafe fn mcxt_alloc_nooom(p0: *const c_void, i0: i64) -> u64 {
    unsafe { MemoryContextAllocExtended(p0.cast_mut().cast(), i0 as usize, 0x02) as usize as u64 }
}

pub(crate) unsafe fn pg_hash_destroy(p0: *const c_void) -> u64 {
    unsafe {
        hash_destroy(p0.cast_mut());
        0
    }
}

pub(crate) fn cache_stress() -> u64 {
    #[cfg(feature = "testing")]
    unsafe {
        u64::from(crate::crt::host::pg_syms::sift_cache_stress)
    }
    #[cfg(not(feature = "testing"))]
    {
        0
    }
}

pub(crate) fn prog_test_off() -> u64 {
    #[cfg(feature = "testing")]
    unsafe {
        u64::from(crate::crt::host::pg_syms::sift_test_progress_off)
    }
    #[cfg(not(feature = "testing"))]
    {
        0
    }
}

pub(crate) fn prog_phase_op(i0: i64) -> u64 {
    unsafe {
        let phases =
            pg::sift_crt_pg_phases() as usize as *const crate::crt::host::cache_prog::CSiftPhase;
        let n = pg::sift_crt_pg_phase_count() as i64;
        if i0 >= 0 && i0 < n && !phases.is_null() {
            (*phases.add(i0 as usize)).operation as usize as u64
        } else {
            0
        }
    }
}

pub(crate) fn prog_am_op(i0: i64) -> u64 {
    unsafe {
        let am = i0 as u32;
        let cat = sift_catalog();
        let s = if !cat.is_null() && am == (*cat).col_am {
            c"col".as_ptr()
        } else if !cat.is_null() && am == (*cat).am {
            c"bm25".as_ptr()
        } else if !cat.is_null() && am == (*cat).tbl_am {
            c"table".as_ptr()
        } else {
            c"sift".as_ptr()
        };
        s as usize as u64
    }
}

pub(crate) fn prog_res_phase(i0: i64) -> u64 {
    unsafe {
        let res = pg::sift_crt_pg_resources() as usize
            as *const crate::crt::host::cache_prog::CSiftResource;
        let n = pg::sift_crt_pg_resource_count() as i64;
        if i0 >= 0 && i0 < n && !res.is_null() {
            i64::from((*res.add(i0 as usize)).phase) as u64
        } else {
            (-1i64) as u64
        }
    }
}

pub(crate) fn prog_table_try() -> u64 {
    unsafe {
        sift_dsm_try(
            c"sift_progress_3".as_ptr(),
            PROGRESS_TOTAL,
            progress_dsm_init,
        ) as usize as u64
    }
}

pub(crate) unsafe fn prog_table_find(p0: *const c_void) -> u64 {
    unsafe { sift_dsm_find(c"sift_progress_3".as_ptr(), p0.cast_mut().cast()) as usize as u64 }
}

pub(crate) fn prog_reg_hooks() -> u64 {
    unsafe {
        if !PROG_HOOKS_DONE.with(Cell::get) {
            PROG_HOOKS_DONE.with(|c| c.set(true));
            crate::crt::host::shm_budget::sift_shm_register_before_exit(prog_exit_cb, 0);
            sift_xact_callback(Some(prog_xact_cb), ptr::null_mut());
            sift_subxact_callback(Some(prog_subxact_cb), ptr::null_mut());
        }
        0
    }
}

pub(crate) unsafe fn prog_rel_start(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let mut raw = [0u8; 16 + 64];
        pg::sift_crt_pg_relation_info(p0, raw.as_mut_ptr().cast());
        let u = core::slice::from_raw_parts(raw.as_ptr().cast::<u32>(), 4);
        let out = &mut *p1.cast_mut().cast::<crate::crt::progress::CRelStartInfo>();
        out.db = MyDatabaseId;
        out.role = GetUserId();
        out.session = GetSessionUserId();
        out.rel = u[0];
        out.heap = u[1];
        out.file = u[2];
        out.leader = MyProcPid;
        out.proc_num = crate::crt::host::pg_syms::MyProcNumber;
        out.leader_start = crate::crt::host::pg_syms::MyStartTimestamp;
        out.am = u[3];
        ptr::copy_nonoverlapping(raw.as_ptr().add(16).cast(), out.name.as_mut_ptr(), 64);
        0
    }
}

pub(crate) unsafe fn prog_rel_name_am(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        let mut raw = [0u8; 16 + 64];
        pg::sift_crt_pg_relation_info(p0, raw.as_mut_ptr().cast());
        let u = core::slice::from_raw_parts(raw.as_ptr().cast::<u32>(), 4);
        if !p1.is_null() {
            ptr::copy_nonoverlapping(raw.as_ptr().add(16), p1.cast_mut().cast(), 64);
        }
        let am_out = i0 as usize as *mut u32;
        if !am_out.is_null() {
            *am_out = u[3];
        }
        0
    }
}

pub(crate) fn phase_visit(_i0: i64) -> u64 {
    #[cfg(feature = "testing")]
    record_phase_visit(_i0 as usize);
    0
}

pub(crate) fn prog_test_gate() -> u64 {
    #[cfg(feature = "testing")]
    unsafe {
        i64::from(crate::crt::host::pg_syms::sift_test_progress_gate) as u64
    }
    #[cfg(not(feature = "testing"))]
    {
        0
    }
}

pub(crate) unsafe fn prog_close_rel(p0: *const c_void) -> u64 {
    unsafe {
        relation_close(p0.cast_mut().cast(), ACCESS_SHARE_LOCK);
        0
    }
}

pub(crate) fn may_read_stats() -> u64 {
    unsafe {
        u64::from(crate::crt::host::pg_syms::has_privs_of_role(
            GetUserId(),
            ROLE_PG_READ_ALL_STATS,
        ))
    }
}

pub(crate) unsafe fn verify_dir_free(p0: *const c_void) -> u64 {
    unsafe {
        sift_dir_free(p0.cast_mut());
        0
    }
}

pub(crate) unsafe fn verify_snap_info(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let mut o = [0u64; 5];
        pg::sift_crt_pg_dir_info(p0, o.as_mut_ptr().cast());
        #[repr(C)]
        struct CSnapOut {
            segs: *const c_void,
            nsegs: i32,
            nchain: i32,
            chain: *const u32,
            version: u32,
            hwm: u32,
            next_gen: u64,
        }
        let out = &mut *p1.cast_mut().cast::<CSnapOut>();
        out.segs = o[0] as usize as *const c_void;
        out.nsegs = (o[1] & 0xFFFF_FFFF) as i32;
        out.nchain = (o[1] >> 32) as i32;
        out.chain = o[2] as usize as *const u32;
        out.version = (o[3] & 0xFFFF_FFFF) as u32;
        out.hwm = (o[3] >> 32) as u32;
        out.next_gen = o[4];
        0
    }
}

pub(crate) unsafe fn resowner_leave(p0: *const c_void) -> u64 {
    unsafe {
        CurrentResourceOwner = p0.cast_mut();
        0
    }
}

pub(crate) unsafe fn resowner_release(p0: *const c_void) -> u64 {
    unsafe {
        if !p0.is_null() {
            let o = p0.cast_mut();
            ResourceOwnerRelease(o, 1, false, true);
            ResourceOwnerRelease(o, 2, false, true);
            ResourceOwnerRelease(o, 3, false, true);
            ResourceOwnerDelete(o);
        }
        0
    }
}

pub(crate) unsafe fn buffile_close_quiet(p0: *const c_void) -> u64 {
    unsafe {
        if !p0.is_null() {
            BufFileClose(p0.cast_mut());
        }
        0
    }
}

pub(crate) fn meta_test_f1() -> u64 {
    #[cfg(feature = "testing")]
    unsafe {
        u64::from(crate::crt::host::pg_syms::sift_test_create_format1)
    }
    #[cfg(not(feature = "testing"))]
    {
        0
    }
}

pub(crate) unsafe fn meta_rel_info(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        let mut o = [0u32; 5];
        pg::sift_crt_pg_locator(p0, o.as_mut_ptr().cast());
        let out = &mut *p1.cast_mut().cast::<CMetaRelInfoOut>();
        out.oid = o[0];
        out.loc = CRelFileLocator {
            spc_oid: o[1],
            db_oid: o[2],
            rel_number: o[3],
        };
        out.rk = (o[4] & 0xFF) as u8 as c_char;
        out.pers = ((o[4] >> 8) & 0xFF) as u8 as c_char;
        out.has_storage = ((o[4] >> 16) & 1) != 0;
        0
    }
}

pub(crate) unsafe fn meta_ops_ptrs(p0: *const c_void) -> u64 {
    unsafe {
        let ptrs = core::slice::from_raw_parts_mut(p0.cast_mut().cast::<*const c_void>(), 3);
        ptrs[0] = (&raw const sift_f2_inspect_ops).cast();
        ptrs[1] = (&raw const sift_f1_table_inspect_ops).cast();
        ptrs[2] = (&raw const sift_directory_inspect_ops).cast();
        0
    }
}

pub(crate) unsafe fn tbl_is_table(p0: *const c_void) -> u64 {
    unsafe { u64::from(sift_tbl_is_table(p0.cast_mut().cast())) }
}

pub(crate) unsafe fn col_is_index(p0: *const c_void) -> u64 {
    unsafe { u64::from(sift_col_is_index(p0.cast_mut().cast())) }
}

pub(crate) unsafe fn plan_cache_peek(p0: *const c_void, p1: *const c_void) -> u64 {
    unsafe {
        u64::from(
            sift_pg_f2_storage::storage::meta::plan::sift_col_meta_plan_cache_peek(
                p0.cast(),
                p1.cast_mut().cast(),
            ),
        )
    }
}

pub(crate) fn struct_read_active() -> u64 {
    u64::from(sift_struct_read_active())
}

pub(crate) unsafe fn wt_is_bulk(p0: *const sift_abi::HostWriteTarget) -> u64 {
    unsafe {
        let wt = &*p0.cast::<crate::crt::host::pg_syms::CSiftWriteTarget>();
        u64::from(!wt.bulk.is_null())
    }
}

pub(crate) unsafe fn wt_expect(p0: *const c_void) -> u64 {
    unsafe { (*p0.cast::<crate::crt::host::pg_syms::CSiftWriteTarget>()).expect }
}

pub(crate) unsafe fn wt_index(p0: *const sift_abi::HostWriteTarget) -> u64 {
    unsafe { (*p0.cast::<crate::crt::host::pg_syms::CSiftWriteTarget>()).index as usize as u64 }
}

pub(crate) unsafe fn page_init_data(p0: *const c_void, p1: *const c_void, i0: i64) -> u64 {
    unsafe {
        sift_page_init_data(p0.cast_mut(), i0 as u16, *p1.cast::<u64>());
        0
    }
}

pub(crate) unsafe fn page_set_used(p0: *const c_void, i0: i64) -> u64 {
    unsafe {
        sift_page_set_used(p0.cast_mut(), i0 as u16);
        0
    }
}

pub(crate) unsafe fn page_data_ptr(p0: *const c_void) -> u64 {
    unsafe {
        // `SiftPageGetData(page)` = `page + MAXALIGN(SizeOfPageHeaderData)` = `page + 24`.
        p0.cast::<u8>().add(24) as usize as u64
    }
}

pub(crate) unsafe fn wt_bm25_f21(p0: *const sift_abi::HostWriteTarget) -> u64 {
    unsafe {
        if p0.is_null() {
            return 0;
        }
        let wt = &*p0.cast::<crate::crt::host::pg_syms::CSiftWriteTarget>();
        if wt.have_meta {
            let flags = *wt.meta.as_ptr().add(20).cast::<u32>();
            return u64::from((flags & 2048) != 0);
        }
        if wt.index.is_null() {
            return 0;
        }
        let (mut h, mut fl) = (0u32, 0u32);
        u64::from(
            crate::f1::store::entry::sift_store_meta_peek(wt.index, &mut h, &mut fl)
                && (fl & 2048) != 0,
        )
    }
}

pub(crate) unsafe fn wt_set_bulk_pages(p0: *const sift_abi::HostWriteTarget, i0: i64) -> u64 {
    unsafe {
        let wt = &mut *p0
            .cast_mut()
            .cast::<crate::crt::host::pg_syms::CSiftWriteTarget>();
        let bytes = i0 as usize;
        let pages = (bytes / 8192).clamp(1, 64) as u16;
        wt.bulk_pages = pages;
        0
    }
}

pub(crate) unsafe fn wt_set_expect(p0: *const sift_abi::HostWriteTarget, i0: i64) -> u64 {
    unsafe {
        let wt = &mut *p0
            .cast_mut()
            .cast::<crate::crt::host::pg_syms::CSiftWriteTarget>();
        wt.expect = i0 as u64 / sift_abi::pg::BLCKSZ as u64;
        0
    }
}

pub(crate) unsafe fn wt_pace_worker(p0: *const sift_abi::HostWriteTarget, i0: i64) -> u64 {
    unsafe {
        let wt = &mut *p0
            .cast_mut()
            .cast::<crate::crt::host::pg_syms::CSiftWriteTarget>();
        wt.paced = i0 != 0;
        0
    }
}

pub(crate) unsafe fn wt_charge(p0: *const sift_abi::HostWriteTarget, i0: i64) -> u64 {
    unsafe {
        let wt = &*p0.cast::<crate::crt::host::pg_syms::CSiftWriteTarget>();
        if wt.paced {
            sift_f2_pace_pages(i0 as u64);
        }
        0
    }
}

pub(crate) fn test_max_extents() -> u64 {
    const SIFT_MAX_EXTENTS_WORD: u64 = sift_f1_store::wire::SIFT_MAX_EXTENTS as u64;
    #[cfg(feature = "testing")]
    unsafe {
        let v = crate::crt::host::pg_syms::sift_test_max_extents;
        if v > 0 {
            v as u64
        } else {
            SIFT_MAX_EXTENTS_WORD
        }
    }
    #[cfg(not(feature = "testing"))]
    {
        SIFT_MAX_EXTENTS_WORD
    }
}

pub(crate) fn sr_test_ahead_cold() -> u64 {
    #[cfg(feature = "testing")]
    unsafe {
        u64::from(crate::crt::host::pg_syms::sift_test_ahead_cold)
    }
    #[cfg(not(feature = "testing"))]
    {
        0
    }
}

pub(crate) fn sr_prefetch_lim() -> u64 {
    unsafe {
        let wm = work_mem.max(64) as usize * 1024;
        (wm / 8192).clamp(16, 4096) as u64
    }
}

pub(crate) unsafe fn sr_stream_end(p0: *const c_void) -> u64 {
    unsafe {
        let sr = &mut *p0
            .cast_mut()
            .cast::<crate::crt::host::pg_syms::CSiftStreamReader>();
        if !sr.stream.is_null() {
            read_stream_end(sr.stream);
            sr.stream = ptr::null_mut();
        }
        0
    }
}
