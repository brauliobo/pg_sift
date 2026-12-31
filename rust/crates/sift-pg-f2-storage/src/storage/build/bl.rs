use crate::f2::storage::l0::ops::CXlL0Append;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostBufFile, HostF2Build, HostRel, PgIndexInfo, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BuildIndex {
    pub value: u64,
    pub size: u64,
    pub offset: u64,
    pub reserved_values: [u64; 3],
    pub position: i64,
    pub reserved_positions: [i64; 1],
    pub rows_estimate: f64,
    pub reserved_costs: [f64; 1],
    pub heap: *mut sift_abi::HostRel,
    pub index: *mut sift_abi::HostRel,
    pub info: *mut sift_abi::PgIndexInfo,
    pub state: *mut c_void,
    pub slot: *mut sift_abi::HostSlot,
    pub fetch: *mut c_void,
    pub context: *mut sift_abi::HostMemCtx,
    pub snapshot: *mut sift_abi::HostSnap,
    pub worker: *mut c_void,
    pub reserved_pointers: [*mut c_void; 1],
    pub oid: u32,
    pub block: u32,
    pub part_id: u32,
    pub reserved_ids: [u32; 5],
    pub kind: i32,
    pub mode: i32,
    pub result_code: i32,
    pub count: i32,
    pub detail: i32,
    pub reserved_indices: [i32; 3],
}
const _: () = assert!(size_of::<BuildIndex>() == 224);
impl BuildIndex {
    pub(crate) fn op(kind: i32, mode: i32) -> Self {
        Self { kind, mode, ..Default::default() }
    }
    pub(crate) fn new<T>(kind: i32, mode: i32, heap: *const T) -> Self {
        Self { kind, mode, heap: crate::host::input_ptr(heap), ..Default::default() }
    }
    pub unsafe fn validate(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { sift_pg_f2_bl_op3(self, err) }
    }
    pub unsafe fn validate_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.validate(err) })
    }
    pub unsafe fn build(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { sift_pg_f2_bl_op1(self, err) }
    }
    pub unsafe fn build_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.build(err) })
    }
}
unsafe extern "C" {
    pub fn sift_f2_progress_row(t: *mut crate::f2::manifest::prog_vm_rt::CSiftF2RowTicker);
    pub fn sift_bl_set_col_building(oid: u32) -> u32;
    pub fn sift_bl_dsa_min_size() -> usize;
    pub fn sift_bl_max_safe_fds() -> c_int;
    pub fn sift_bl_spin_init(lock: *mut u8);
    pub fn sift_bl_spin_acquire(lock: *mut u8);
    pub fn sift_bl_spin_release(lock: *mut u8);
    pub fn sift_bl_phase_visit(which: i32);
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
    pub fn sift_bl_stage_in_validation() -> bool;
    pub fn sift_bl_wait_event_par_build() -> u32;
    pub fn sift_bl_shared_fileset_fs(sfs: *mut c_void) -> *mut sift_pg_sys::pg::FileSet;
}
unsafe extern "C-unwind" {
    pub fn sift_bl_shred_reset_keys(rel: *mut HostRel);
}
sift_pg_base::pg_status! {
    pub fn sift_bl_worker_abort_set(bs: *mut HostF2Build);
    pub fn sift_bl_tuplesort_est(np: c_int, out: *mut usize);
    pub fn sift_bl_buffile_close_slot(slot: *mut *mut HostBufFile, unwind: bool);
    pub fn sift_bl_val_heap_blocks(heap: *mut HostRel, out: *mut u64);
    pub fn sift_bl_file_close(fd: c_int);
    pub fn sift_bl_table_endscan(scan: *mut c_void);
    pub fn sift_bl_val_ins_end(ins: *mut c_void, info: *mut PgIndexInfo);
    pub fn sift_bl_log_debug1(msg: *const c_char);
    pub fn sift_bl_stage_stats_add(field_id: i32, count: u64);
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
    pub fn sift_bl_par_dsa_create_in_place(
        place: *mut c_void,
        sz: usize,
        tranche: c_int,
        seg: *mut c_void,
        init_seg: usize,
        max_seg: usize,
    );
    pub fn sift_bl_par_dsa_attach_in_place(place: *mut c_void, seg: *mut c_void, out: *mut *mut sift_abi::PgDsaArea);
    pub fn sift_bl_par_tuplesort_init(ss: *mut c_void, np: c_int, seg: *mut c_void);
    pub fn sift_bl_par_tuplesort_attach(ss: *mut c_void, seg: *mut c_void);
    pub fn sift_bl_buffile_export_close(bf: *mut HostBufFile);
    pub fn sift_bl_buffile_delete_fileset(sfs: *mut sift_abi::PgSharedFileSet, name: *const c_char);
    pub fn sift_bl_buffile_open_fileset(
        sfs: *mut sift_abi::PgSharedFileSet,
        name: *const c_char,
        out: *mut *mut HostBufFile,
    );
    pub fn sift_pg_f2_bl_op1(r: *mut BuildIndex);
    pub fn sift_pg_f2_bl_op3(r: *mut BuildIndex);
}
#[inline]
pub unsafe fn bl_phase_visit(_group: i32, which: c_int) {
    unsafe { sift_bl_phase_visit(which) };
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
