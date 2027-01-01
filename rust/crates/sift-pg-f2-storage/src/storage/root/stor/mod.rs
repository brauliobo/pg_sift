pub mod compact_prune;
pub mod dyn_pg;
pub mod gbuf;
pub mod gpu;
pub mod hooks;
pub mod kll;
pub mod part_io;
pub mod proj;
pub mod proj_scan;
pub mod xform;
use crate::guard::call_host;
pub use compact_prune::*;
use core::ffi::c_void;
pub use dyn_pg::*;
pub use gbuf::*;
pub use gpu::*;
pub use hooks::*;
pub use kll::*;
pub use part_io::*;
pub use proj::*;
pub use proj_scan::*;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub use xform::*;
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct StorageMetadata {
    pub value: u64,
    pub size: u64,
    pub reserved_values: [u64; 4],
    pub reserved_positions: [i64; 2],
    pub reserved_costs: [f64; 2],
    pub relation: *mut sift_abi::HostRel,
    pub name: *mut core::ffi::c_char,
    pub descriptor: *mut sift_abi::PgTupleDesc,
    pub snapshot: *mut sift_abi::HostSnap,
    pub owner: *mut c_void,
    pub anchors: *mut c_void,
    pub reserved_pointers: [*mut c_void; 2],
    pub oid: u32,
    pub block: u32,
    pub part_id: u32,
    pub xid: u32,
    pub flags: u32,
    pub reserved_ids: [u32; 3],
    pub kind: i32,
    pub mode: i32,
    pub result_code: i32,
    pub count: i32,
    pub detail: i32,
    pub ordinal: i32,
    pub width: i32,
    pub status: i32,
}
const _: () = assert!(size_of::<StorageMetadata>() == 208);
impl StorageMetadata {
    pub(crate) unsafe fn run_oid(kind: i32, mode: i32, oid: u32) -> Self {
        let mut r = Self { kind, mode, oid, ..Default::default() };
        unsafe { r.inspect() };
        r
    }
    pub unsafe fn inspect(&mut self) {
        unsafe {
            match self.kind {
                1 | 2 | 4 | 6 => sift_pg_f2_stor_fast1_pg(self),
                5 if self.mode <= 3 => sift_pg_f2_stor_fast_vis(self),
                10 => sift_pg_f2_stor_fast_resown(self),
                11 => sift_pg_f2_stor_fast_gpu(self),
                _ => sift_pg_f2_stor_fast1_sift(self),
            }
        }
    }
}
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct StoreLayout {
    pub value: u64,
    pub reserved_values: [u64; 5],
    pub reserved_positions: [i64; 2],
    pub reserved_costs: [f64; 2],
    pub store: *mut c_void,
    pub host: *mut c_void,
    pub schema: *mut c_void,
    pub kinds: *mut c_void,
    pub columns: *mut c_void,
    pub keys: *mut c_void,
    pub parent: *mut c_void,
    pub metadata: *mut c_void,
    pub oid: u32,
    pub block: u32,
    pub reserved_ids: [u32; 6],
    pub kind: i32,
    pub mode: i32,
    pub result_code: i32,
    pub count: i32,
    pub detail: i32,
    pub ordinal: i32,
    pub width: i32,
    pub status: i32,
}
const _: () = assert!(size_of::<StoreLayout>() == 208);
impl StoreLayout {
    pub(crate) unsafe fn run(kind: i32, mode: i32) -> Self {
        let mut r = Self { kind, mode, ..Default::default() };
        unsafe { r.inspect() };
        r
    }
    pub(crate) unsafe fn run_store(mut self) -> Self {
        unsafe { self.inspect() };
        self
    }
    pub unsafe fn inspect(&mut self) {
        unsafe {
            match self.kind {
                7 => sift_pg_f2_stor_fast2_wide(self),
                8 if matches!(self.mode, 1..=5) => sift_pg_f2_stor_fast2_wide(self),
                _ => sift_pg_f2_stor_fast2(self),
            }
        }
    }
}
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct StorageAccess {
    pub value: u64,
    pub reserved_values: [u64; 5],
    pub reserved_positions: [i64; 2],
    pub rows_estimate: f64,
    pub reserved_costs: [f64; 1],
    pub relation: *mut sift_abi::HostRel,
    pub context: *mut sift_abi::HostMemCtx,
    pub result: *mut c_void,
    pub source: *mut c_void,
    pub reserved_pointers: [*mut c_void; 4],
    pub oid: u32,
    pub block: u32,
    pub reserved_ids: [u32; 6],
    pub kind: i32,
    pub mode: i32,
    pub result_code: i32,
    pub count: i32,
    pub reserved_indices: [i32; 4],
}
const _: () = assert!(size_of::<StorageAccess>() == 208);
impl StorageAccess {
    pub unsafe fn access_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.access(err) })
    }
    pub unsafe fn allocate<'a>(
        &mut self,
    ) -> Result<sift_pg_base::pg::PgSlice<'a, core::mem::MaybeUninit<u8>>, SiftError> {
        let bytes = self.value as usize;
        unsafe {
            self.access_result()?;
            sift_pg_base::pg::PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(self.context.cast(), bytes))
        }
        .ok_or_else(crate::storage::common::oom_err)
    }
    pub unsafe fn open_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { sift_pg_f2_stor_op2(self, err) })
    }
    pub unsafe fn access(&mut self, err: &mut SiftErrBuf) -> SiftStatus {
        unsafe { if self.kind <= 4 { sift_pg_f2_stor_op_mcxt(self, err) } else { sift_pg_f2_stor_op1(self, err) } }
    }
}
pub(crate) unsafe fn pg_rs_call_result<T>(
    rel: Option<&HostRel>,
    default: T,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> T {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(
            rel.map_or(core::ptr::null_mut(), HostRel::as_ptr),
            default,
            |out, eb| {
                crate::guard::run_ffi(eb, || {
                    *out = f()?;
                    Ok(())
                })
            },
        )
    }
}
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct PartitionTier {
    pub value: u64,
    pub size: u64,
    pub reserved_values: [u64; 4],
    pub position: i64,
    pub reserved_positions: [i64; 1],
    pub reserved_costs: [f64; 2],
    pub relation: *mut sift_abi::HostRel,
    pub partition: *mut c_void,
    pub data: *mut u8,
    pub source: *mut c_void,
    pub target: *mut sift_abi::PgNode,
    pub reserved_pointers: [*mut c_void; 3],
    pub oid: u32,
    pub block: u32,
    pub part_id: u32,
    pub xid: u32,
    pub flags: u32,
    pub length: u32,
    pub reserved_ids: [u32; 2],
    pub kind: i32,
    pub mode: i32,
    pub result_code: i32,
    pub count: i32,
    pub reserved_indices: [i32; 4],
}
const _: () = assert!(size_of::<PartitionTier>() == 208);
impl PartitionTier {
    pub(crate) fn op(kind: i32, mode: i32) -> Self {
        Self { kind, mode, ..Default::default() }
    }
    pub unsafe fn partition_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe {
            if self.kind >= 8 { sift_pg_f2_stor_op3_io(self, err) } else { sift_pg_f2_stor_op3(self, err) }
        })
    }
    pub unsafe fn read_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { sift_pg_f2_stor_op4(self, err) })
    }
    pub unsafe fn tier_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { sift_pg_f2_stor_op5(self, err) })
    }
}
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct ColumnProjection {
    pub value: u64,
    pub size: u64,
    pub offset: u64,
    pub reserved_values: [u64; 3],
    pub reserved_positions: [i64; 2],
    pub reserved_costs: [f64; 2],
    pub relation: *mut sift_abi::HostRel,
    pub index: *mut sift_abi::HostRel,
    pub predicate: *mut c_void,
    pub context: *mut sift_abi::HostMemCtx,
    pub values: *mut c_void,
    pub columns: *mut c_void,
    pub reserved_pointers: [*mut c_void; 2],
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
const _: () = assert!(size_of::<ColumnProjection>() == 208);
impl ColumnProjection {
    pub unsafe fn buffer(&mut self, err: &mut SiftErrBuf) -> SiftStatus {
        unsafe { sift_pg_f2_stor_op6(self, err) }
    }
    pub unsafe fn buffer_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.buffer(err) })
    }
    pub unsafe fn project_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.project(err) })
    }
    pub unsafe fn project(&mut self, err: &mut SiftErrBuf) -> SiftStatus {
        unsafe { sift_pg_f2_stor_op7(self, err) }
    }
}
unsafe extern "C" {
    pub(crate) fn sift_pg_f2_stor_fast1_pg(r: *mut StorageMetadata);
    pub(crate) fn sift_pg_f2_stor_fast_vis(r: *mut StorageMetadata);
    pub(crate) fn sift_pg_f2_stor_fast_resown(r: *mut StorageMetadata);
    pub(crate) fn sift_pg_f2_stor_fast_gpu(r: *mut StorageMetadata);
    pub(crate) fn sift_pg_f2_stor_fast1_sift(r: *mut StorageMetadata);
    pub(crate) fn sift_pg_f2_stor_fast2_wide(r: *mut StoreLayout);
    pub(crate) fn sift_pg_f2_stor_fast2(r: *mut StoreLayout);
}
sift_pg_base::pg_status! {
    pub(crate) fn sift_pg_f2_stor_op_mcxt(r: *mut StorageAccess);
    pub(crate) fn sift_pg_f2_stor_op1(r: *mut StorageAccess);
    pub(crate) fn sift_pg_f2_stor_op2(r: *mut StorageAccess);
    pub(crate) fn sift_pg_f2_stor_op3_io(r: *mut PartitionTier);
    pub(crate) fn sift_pg_f2_stor_op3(r: *mut PartitionTier);
    pub(crate) fn sift_pg_f2_stor_op4(r: *mut PartitionTier);
    pub(crate) fn sift_pg_f2_stor_op5(r: *mut PartitionTier);
    pub(crate) fn sift_pg_f2_stor_op6(r: *mut ColumnProjection);
    pub(crate) fn sift_pg_f2_stor_op7(r: *mut ColumnProjection);
}
#[inline]
pub(crate) fn sql_err(
    code: &[u8; 5],
    msg: impl Into<String>,
    detail: impl Into<String>,
    hint: impl Into<String>,
) -> SiftError {
    SiftError::host_sqlstate(
        sift_col_am::am_orch::make_sqlstate(code[0], code[1], code[2], code[3], code[4]) as u32,
        msg,
    )
    .with_detail(detail)
    .with_hint(hint)
}
#[inline]
pub(crate) unsafe fn stor_rel_att(rel: &HostRel, idx: i32) -> StorageMetadata {
    let mut r = StorageMetadata { kind: 8, mode: idx, relation: rel.as_ptr(), ..Default::default() };
    unsafe { r.inspect() };
    r
}
#[inline]
pub(crate) fn stor_sift_globals() -> StorageMetadata {
    let mut r = StorageMetadata { kind: 11, ..Default::default() };
    unsafe { sift_pg_f2_stor_fast_gpu(&mut r) };
    r
}
#[inline]
pub(crate) unsafe fn stor_mcxt_alloc_zero(
    cx: Option<&sift_abi::HostMemCtx>,
    bytes: usize,
) -> Result<sift_pg_base::pg::PgSlice<'_, u8>, SiftError> {
    let mut r = StorageAccess {
        kind: 2,
        mode: 3,
        relation: sift_pg_base::pg::mem::context_ptr(cx).cast(),
        ..Default::default()
    };
    r.value = bytes as u64;
    call_host(|eb| unsafe { sift_pg_f2_stor_op_mcxt(&mut r, eb) })?;
    unsafe { sift_pg_base::pg::PgSlice::from_raw(core::ptr::slice_from_raw_parts_mut(r.result.cast(), bytes)) }
        .ok_or_else(crate::storage::common::oom_err)
}
#[inline]
pub(crate) unsafe fn stor_mcxt_create<'a>(
    parent: Option<&'a HostMemCtx>,
    name: &core::ffi::CStr,
    kind: i32,
) -> Result<sift_pg_base::pg::PgMemCtx<'a>, SiftError> {
    let r = sift_pg_base::guard::host_out(
        StorageAccess {
            context: name.as_ptr().cast_mut().cast(),
            kind: 2,
            mode: kind,
            relation: sift_pg_base::pg::mem::context_ptr(parent).cast(),
            ..Default::default()
        },
        |output, eb| unsafe { sift_pg_f2_stor_op_mcxt(output, eb) },
    )?;
    unsafe { sift_pg_base::pg::PgMemCtx::from_owned(r.result.cast()) }
        .ok_or_else(|| SiftError::invariant("missing storage context"))
}
