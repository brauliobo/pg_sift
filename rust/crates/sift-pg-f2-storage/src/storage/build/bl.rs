use crate::f2::storage::l0::ops::CXlL0Append;
use core::ffi::{c_char, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::page::BLCKSZ;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;

pub(crate) use crate::buf_page_pg::build::{
    sift_bl_build_gate_try, sift_bl_count_stream_part, sift_bl_debug_query_len, sift_bl_log_debug1,
    sift_bl_note_build_start, sift_bl_note_cic_tail, sift_bl_note_init_lsn, sift_bl_note_sample_bytes,
    sift_bl_par_add_worker_batches, sift_bl_par_beginscan, sift_bl_par_init_scan, sift_bl_par_merge_worker_batches,
    sift_bl_par_scan_est, sift_bl_par_set_col_workers, sift_bl_par_tuplesort_attach, sift_bl_par_tuplesort_init,
    sift_bl_par_workers_info, sift_bl_set_col_building, sift_bl_shred_reset_keys, sift_bl_spin_acquire,
    sift_bl_spin_init, sift_bl_spin_release, sift_bl_stage_stats_set_cur, sift_bl_stats_monotonic,
    sift_bl_stats_on_error, sift_bl_stats_set, sift_bl_tuplesort_est, sift_bl_val_heap_blocks,
    sift_bl_wait_event_par_build, sift_f2_progress_row,
};

sift_pg_base::pg_status! {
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
