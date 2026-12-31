use crate::f2::storage::l0::ops::CXlL0Append;
use core::ffi::{c_char, c_int, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BuildMetadata {
    pub value: u64,
    pub reserved_values: [u64; 5],
    pub position: i64,
    pub reserved_positions: [i64; 1],
    pub reserved_costs: [f64; 2],
    pub index: *mut sift_abi::HostRel,
    pub info: *mut sift_abi::PgIndexInfo,
    pub descriptor: *mut sift_abi::PgTupleDesc,
    pub reserved_pointers: [*mut c_void; 7],
    pub oid: u32,
    pub block: u32,
    pub reserved_ids: [u32; 6],
    pub kind: i32,
    pub mode: i32,
    pub result_code: i32,
    pub count: i32,
    pub detail: i32,
    pub reserved_indices: [i32; 3],
}
const _: () = assert!(size_of::<BuildMetadata>() == 224);
impl BuildMetadata {
    pub(crate) fn new<T>(kind: i32, mode: i32, index: *const T) -> Self {
        Self { kind, mode, index: crate::host::input_ptr(index), ..Default::default() }
    }
    pub(crate) unsafe fn run(kind: i32, mode: i32) -> Self {
        let mut r = Self { kind, mode, ..Default::default() };
        unsafe { r.inspect() };
        r
    }
    pub(crate) unsafe fn run_code(kind: i32, mode: i32, result_code: i32) -> Self {
        let mut r = Self { kind, mode, result_code, ..Default::default() };
        unsafe { r.inspect() };
        r
    }
    pub unsafe fn inspect(&mut self) {
        unsafe { sift_pg_f2_bl_fast1(self) }
    }
}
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
    pub unsafe fn parallel(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { sift_pg_f2_bl_op2(self, err) }
    }
    pub unsafe fn build(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { sift_pg_f2_bl_op1(self, err) }
    }
    pub unsafe fn build_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.build(err) })
    }
    pub unsafe fn parallel_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.parallel(err) })
    }
}
unsafe extern "C" {
    pub fn sift_pg_f2_bl_fast1(r: *mut BuildMetadata);
}
sift_pg_base::pg_status! {
    pub fn sift_pg_f2_bl_op1(r: *mut BuildIndex);
    pub fn sift_pg_f2_bl_op2(r: *mut BuildIndex);
    pub fn sift_pg_f2_bl_op3(r: *mut BuildIndex);
}
#[inline]
pub unsafe fn bl_phase_visit(group: i32, which: c_int) {
    unsafe { BuildMetadata::run_code(3, group, which) };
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
