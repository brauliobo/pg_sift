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
use core::ffi::{c_char, c_void};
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
    pub(crate) fn new<T>(kind: i32, mode: i32, relation: *const T) -> Self {
        Self {
            kind,
            mode,
            relation: relation.cast_mut().cast(),
            ..Default::default()
        }
    }
    pub(crate) unsafe fn run_oid(kind: i32, mode: i32, oid: u32) -> Self {
        let mut r = Self {
            kind,
            mode,
            oid,
            ..Default::default()
        };
        unsafe { r.inspect() };
        r
    }
    pub unsafe fn inspect(&mut self) {
        unsafe {
            match self.kind {
                0 | 1 | 2 | 4 | 6 => sift_pg_f2_stor_fast1_pg(self),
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
    pub(crate) fn new<T>(kind: i32, mode: i32, store: *const T) -> Self {
        Self {
            kind,
            mode,
            store: store.cast_mut().cast(),
            ..Default::default()
        }
    }
    pub(crate) unsafe fn run(kind: i32, mode: i32) -> Self {
        let mut r = Self {
            kind,
            mode,
            ..Default::default()
        };
        unsafe { r.inspect() };
        r
    }
    pub(crate) unsafe fn run_store<T>(kind: i32, mode: i32, store: *const T) -> Self {
        let mut r = Self::new(kind, mode, store);
        unsafe { r.inspect() };
        r
    }
    pub unsafe fn inspect(&mut self) {
        unsafe {
            match self.kind {
                7 | 9 => sift_pg_f2_stor_fast2_wide(self),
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
    pub(crate) fn op(kind: i32, mode: i32) -> Self {
        Self {
            kind,
            mode,
            ..Default::default()
        }
    }
    pub(crate) fn new<T>(kind: i32, mode: i32, relation: *const T) -> Self {
        Self {
            kind,
            mode,
            relation: relation.cast_mut().cast(),
            ..Default::default()
        }
    }
    pub unsafe fn access_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.access(err) })
    }
    pub unsafe fn access_ptr<T>(&mut self, err: *mut SiftErrBuf) -> *mut T {
        if unsafe { self.access(err) } == SiftStatus::Ok {
            self.result.cast()
        } else {
            core::ptr::null_mut()
        }
    }
    pub unsafe fn access_ctx_ptr<T>(&mut self, err: *mut SiftErrBuf) -> *mut T {
        if unsafe { self.access(err) } == SiftStatus::Ok {
            self.context.cast()
        } else {
            core::ptr::null_mut()
        }
    }
    pub unsafe fn open(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { sift_pg_f2_stor_op2(self, err) }
    }
    pub unsafe fn open_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.open(err) })
    }
    pub unsafe fn access(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe {
            if self.kind <= 4 {
                sift_pg_f2_stor_op_mcxt(self, err)
            } else {
                sift_pg_f2_stor_op1(self, err)
            }
        }
    }
}
pub(crate) unsafe fn pg_rs_call_result<T>(
    rel: *mut HostRel,
    default: T,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> T {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(rel, default, |out, eb| {
            crate::guard::run_ffi(eb, || {
                *out = f()?;
                Ok(())
            })
        })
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
        Self {
            kind,
            mode,
            ..Default::default()
        }
    }
    pub(crate) fn new<T>(kind: i32, mode: i32, relation: *const T) -> Self {
        Self {
            kind,
            mode,
            relation: relation.cast_mut().cast(),
            ..Default::default()
        }
    }
    pub unsafe fn partition_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.partition(err) })
    }
    pub unsafe fn read_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.read(err) })
    }
    pub unsafe fn read(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { sift_pg_f2_stor_op4(self, err) }
    }
    pub unsafe fn partition(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe {
            if self.kind >= 8 {
                sift_pg_f2_stor_op3_io(self, err)
            } else {
                sift_pg_f2_stor_op3(self, err)
            }
        }
    }
    pub unsafe fn tier(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { sift_pg_f2_stor_op5(self, err) }
    }
    pub unsafe fn tier_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.tier(err) })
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
    pub(crate) fn new<T>(kind: i32, mode: i32, relation: *const T) -> Self {
        Self {
            kind,
            mode,
            relation: relation.cast_mut().cast(),
            ..Default::default()
        }
    }
    pub unsafe fn buffer(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { sift_pg_f2_stor_op6(self, err) }
    }
    pub unsafe fn buffer_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.buffer(err) })
    }
    pub unsafe fn project_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.project(err) })
    }
    pub unsafe fn project(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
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
    SiftError::new(sift_host::SiftErrorKind::HostSqlState {
        sqlstate: sift_col_am::am_orch::make_sqlstate(code[0], code[1], code[2], code[3], code[4])
            as u32,
        msg: msg.into(),
        detail: detail.into(),
        hint: hint.into(),
    })
}
#[inline]
pub(crate) unsafe fn stor_rel_info(rel: *mut HostRel, loc_out: *mut c_void) -> StorageMetadata {
    let mut r = StorageMetadata {
        name: loc_out.cast(),
        ..StorageMetadata::new(3, 0, rel)
    };
    unsafe { r.inspect() };
    r
}
#[inline]
pub(crate) unsafe fn stor_rel_att(rel: *mut HostRel, idx: i32) -> StorageMetadata {
    let mut r = StorageMetadata::new(8, idx, rel);
    unsafe { r.inspect() };
    r
}
#[inline]
pub(crate) unsafe fn stor_store_info(
    store: *const sift_pg_table::types::CSiftF2Store,
    part: i32,
) -> StoreLayout {
    let mut r = StoreLayout {
        kind: 9,
        mode: part,
        store: store.cast_mut().cast(),
        ..Default::default()
    };
    unsafe { r.inspect() };
    r
}
#[inline]
pub(crate) fn stor_globals() -> StorageMetadata {
    let mut r = StorageMetadata::default();
    unsafe { sift_pg_f2_stor_fast1_pg(&mut r) };
    r
}
#[inline]
pub(crate) fn stor_sift_globals() -> StorageMetadata {
    let mut r = StorageMetadata {
        kind: 11,
        ..Default::default()
    };
    unsafe { sift_pg_f2_stor_fast_gpu(&mut r) };
    r
}
#[inline]
pub(crate) unsafe fn stor_mcxt_alloc_zero(
    cx: *mut HostMemCtx,
    bytes: usize,
) -> Result<*mut c_void, SiftError> {
    let mut r = StorageAccess::new(2, 3, cx);
    r.value = bytes as u64;
    call_host(|eb| unsafe { sift_pg_f2_stor_op_mcxt(&mut r, eb) })?;
    Ok(r.result)
}
#[inline]
pub(crate) unsafe fn stor_mcxt_create(
    parent: *mut HostMemCtx,
    name: *const c_char,
    kind: i32,
) -> Result<*mut HostMemCtx, SiftError> {
    let r = sift_pg_base::guard::host_out(
        StorageAccess {
            context: name.cast_mut().cast(),
            ..StorageAccess::new(2, kind, parent)
        },
        |output, eb| unsafe { sift_pg_f2_stor_op_mcxt(output, eb) },
    )?;
    Ok(r.result.cast())
}
#[inline]
pub(crate) unsafe fn stor_mcxt_reg_cb(
    cx: *mut HostMemCtx,
    func: *mut c_void,
    arg: *mut c_void,
    slot: *mut sift_abi::HostSlot,
) -> Result<(), SiftError> {
    let mut r = StorageAccess {
        context: func.cast(),
        ..StorageAccess::new(3, 0, cx)
    };
    r.result = arg;
    r.source = slot.cast();
    call_host(|eb| unsafe { sift_pg_f2_stor_op_mcxt(&mut r, eb) })
}
#[inline]
pub(crate) unsafe fn stor_mcxt_delete(cx: *mut HostMemCtx) {
    let mut r = StorageAccess::new(4, 0, cx);
    let mut eb = SiftErrBuf::default();
    let _ = unsafe { sift_pg_f2_stor_op_mcxt(&mut r, &mut eb) };
}
