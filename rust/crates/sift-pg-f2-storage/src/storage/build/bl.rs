use crate::f2::storage::l0::ops::CXlL0Append;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostRel, PgIndexInfo, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::BLCKSZ;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
unsafe extern "C" {
    pub fn sift_bl_note_sample_bytes(cx: *mut sift_abi::HostMemCtx);
    pub fn sift_bl_note_build_start();
    pub fn sift_bl_note_init_lsn(lsn: u64);
    pub fn sift_bl_note_cic_tail(held: bool);
    pub fn sift_f2_progress_row(t: *mut crate::f2::manifest::prog_vm_rt::CSiftF2RowTicker);
    pub fn sift_bl_set_col_building(oid: u32) -> u32;
    pub fn sift_bl_spin_init(lock: *mut u8);
    pub fn sift_bl_spin_acquire(lock: *mut u8);
    pub fn sift_bl_spin_release(lock: *mut u8);
    pub fn sift_bl_debug_query_len() -> usize;
    pub fn sift_bl_stats_monotonic();
    pub fn sift_bl_stats_set(
        stats: *const sift_abi::handles::SiftAggScanStats,
        ranges: i32,
        parts_written: i32,
        workers: i32,
    );
    pub fn sift_bl_stats_on_error();
    pub fn sift_bl_par_add_worker_batches(slot: *mut c_int);
    pub fn sift_bl_par_merge_worker_batches(val: c_int);
    pub fn sift_bl_par_set_col_workers(n: c_int);
    pub fn sift_bl_stage_stats_set_cur(stats: *mut sift_abi::handles::SiftAggScanStats);
    pub fn sift_bl_wait_event_par_build() -> u32;
    pub fn sift_bl_shared_fileset_fs(sfs: *mut c_void) -> *mut sift_pg_sys::pg::FileSet;
}
unsafe extern "C-unwind" {
    pub fn sift_bl_shred_reset_keys(rel: *mut HostRel);
}
sift_pg_base::pg_status! {
    pub fn sift_bl_count_stream_part();
    pub fn sift_bl_tuplesort_est(np: c_int, out: *mut usize);
    pub fn sift_bl_val_heap_blocks(heap: *mut HostRel, out: *mut u64);
    pub fn sift_bl_log_debug1(msg: *const c_char);
    pub fn sift_bl_par_workers_info(
        heap: *mut HostRel,
        info: *const PgIndexInfo,
        req_out: *mut c_int,
        blocks_out: *mut u32,
        tuples_out: *mut f64,
    );
    pub fn sift_bl_par_scan_est(heap: *mut HostRel, snap: *mut sift_abi::HostSnap, out: *mut usize);
    pub fn sift_bl_par_init_scan(heap: *mut HostRel, pscan: *mut c_void, snap: *mut sift_abi::HostSnap);
    pub fn sift_bl_par_beginscan(heap: *mut HostRel, pscan: *mut c_void, out: *mut *mut c_void);
    pub fn sift_bl_par_tuplesort_init(ss: *mut c_void, np: c_int, seg: *mut c_void);
    pub fn sift_bl_par_tuplesort_attach(ss: *mut c_void, seg: *mut c_void);
    pub fn sift_bl_build_gate_try();
    pub fn sift_hot_chain_ends_try(
        page: sift_pg_sys::pg::Page,
        root: u16,
        first: *mut sift_pg_sys::pg::HeapTupleHeader,
        last: *mut sift_pg_sys::pg::HeapTupleHeader,
    );
}
/// The page in the buffer at `page`.
///
/// # Safety
/// `page` is a page which this backend holds exclusively, for as long as the reference lives.
#[inline]
pub(crate) unsafe fn page_mut<'a>(page: *mut c_char) -> &'a mut [u8; BLCKSZ] {
    // SAFETY: as the caller promises.
    unsafe { &mut *page.cast::<[u8; BLCKSZ]>() }
}
/// # Safety
/// `page` is held exclusively, and `batch` has as many bytes as the record says.
pub unsafe extern "C" fn sift_rs_l0_apply_page(page: *mut c_char, rec_raw: *const c_void, batch: *const c_char) {
    // SAFETY: as the caller promises; only borrowed and plain values are alive when the error is raised.
    unsafe {
        let rec = &*rec_raw.cast::<CXlL0Append>();
        let append = rec.append(opt_slice(batch.cast::<u8>(), usize::from(rec.batch_bytes)));
        pg_global::result(|| append.ready(page_mut(page)).map(|ready| ready.apply()));
    }
}
