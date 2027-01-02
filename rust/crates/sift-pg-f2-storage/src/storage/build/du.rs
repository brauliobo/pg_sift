use crate::f2::manifest::mf::rt_read::find_key_ver_inner;
use crate::f2::manifest::mf::rt_tail::part_tail_read_inner;
use crate::f2::storage::abi::base::CGranuleDesc;
use core::ffi::{c_int, c_void};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct DeleteMetadata {
    pub value: u64,
    pub size: u64,
    pub reserved_values: [u64; 4],
    pub reserved_positions: [i64; 2],
    pub relation: *mut sift_abi::HostRel,
    pub state: *mut c_void,
    pub context: *mut sift_abi::HostMemCtx,
    pub descriptor: *mut sift_abi::PgTupleDesc,
    pub reserved_pointers: [*mut c_void; 4],
    pub oid: u32,
    pub block: u32,
    pub part_id: u32,
    pub reserved_ids: [u32; 5],
    pub kind: i32,
    pub mode: i32,
    pub result_code: i32,
    pub count: i32,
    pub detail: i32,
    pub ordinal: i32,
    pub width: i32,
    pub status: i32,
}
const _: () = assert!(size_of::<DeleteMetadata>() == 192);
impl DeleteMetadata {
    pub(crate) fn run_op(op: u32, kind: i32) -> Self {
        let mut r = Self { kind, ..Default::default() };
        {
            r.inspect(op)
        };
        r
    }
    pub(crate) unsafe fn run<T>(op: u32, kind: i32, relation: *const T) -> Self {
        let mut r = Self { kind, relation: (relation).cast_mut().cast(), ..Default::default() };
        {
            r.inspect(op)
        };
        r
    }
    pub(crate) fn run_oid(op: u32, kind: i32, oid: u32) -> Self {
        let mut r = Self { kind, oid, ..Default::default() };
        {
            r.inspect(op)
        };
        r
    }
    pub fn inspect(&mut self, op: u32) {
        let sift = match op {
            1 => matches!(self.kind, 4 | 5),
            2 => true,
            4 => matches!(self.kind, 3 | 4 | 5),
            _ => false,
        };
        unsafe { if sift { sift_pg_f2_du_fast_sift(op, self) } else { sift_pg_f2_du_fast_pg(op, self) } }
    }
}
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct WriteDeletes {
    pub value: u64,
    pub size: u64,
    pub reserved_values: [u64; 4],
    pub reserved_positions: [i64; 2],
    pub relation: *mut sift_abi::HostRel,
    pub snapshot: *mut sift_abi::HostSnap,
    pub page: *mut c_void,
    pub records: *mut c_void,
    pub source: *mut c_void,
    pub reserved_pointers: [*mut c_void; 3],
    pub oid: u32,
    pub block: u32,
    pub part_id: u32,
    pub reserved_ids: [u32; 5],
    pub kind: i32,
    pub mode: i32,
    pub result_code: i32,
    pub reserved_indices: [i32; 5],
}
const _: () = assert!(size_of::<WriteDeletes>() == 192);
impl WriteDeletes {
    pub(crate) fn op(kind: i32, mode: i32) -> Self {
        Self { kind, mode, ..Default::default() }
    }
    pub(crate) fn new<T>(kind: i32, mode: i32, relation: *const T) -> Self {
        Self { kind, mode, relation: (relation).cast_mut().cast(), ..Default::default() }
    }
    pub(crate) unsafe fn granule_directory(
        rel: &HostRel,
        part: *mut sift_abi::handles::SiftPart,
    ) -> Result<*mut CGranuleDesc, SiftError> {
        let mut request = Self { kind: 12, relation: rel.as_ptr().cast(), snapshot: part.cast(), ..Default::default() };
        {
            request.delete_result()?
        };
        Ok(request.snapshot.cast())
    }
    pub fn delete_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.delete(err) })
    }
    pub fn pending_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.pending(err) })
    }
    pub unsafe fn pending(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { sift_pg_f2_du_op_del2(self, err) }
    }
    pub unsafe fn delete(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe {
            match self.kind {
                0 | 1 | 5 | 6 | 13 => sift_pg_f2_du_op_vis(self, err),
                _ => sift_pg_f2_du_op_del1(self, err),
            }
        }
    }
}
unsafe extern "C" {
    pub(crate) fn sift_pg_f2_du_fast_pg(op: u32, r: *mut DeleteMetadata);
    pub(crate) fn sift_pg_f2_du_fast_sift(op: u32, r: *mut DeleteMetadata);
}
sift_pg_base::pg_status! {
    pub(crate) fn sift_pg_f2_du_op_vis(r: *mut WriteDeletes);
    pub(crate) fn sift_pg_f2_du_op_del1(r: *mut WriteDeletes);
    pub(crate) fn sift_pg_f2_du_op_del2(r: *mut WriteDeletes);
}
#[inline]
pub(crate) unsafe fn res_to_status<T>(res: Result<T, SiftError>, err: *mut SiftErrBuf) -> (Option<T>, SiftStatus) {
    match res {
        Ok(v) => (Some(v), SiftStatus::Ok),
        Err(e) => (None, unsafe { sift_pg_base::guard::write_error(err, &e) }),
    }
}
#[inline]
pub(crate) unsafe fn unit_to_status(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { res_to_status(res, err).1 }
}
pub(crate) unsafe fn mf_find_entry_inner(
    rel: &HostRel,
    part_id: u64,
    key_lo: *const u8,
) -> Result<(bool, u64, sift_f2_manifest::wire::SiftPartitionEntry), SiftError> {
    let key = if key_lo.is_null() { None } else { Some(unsafe { &*key_lo.cast::<[u8; 40]>() }) };
    let (ver, entry) = find_key_ver_inner(rel, key, false)?;
    Ok((entry.part_id == part_id, ver, entry))
}
pub(crate) unsafe fn mf_part_tail_read_res(rel: &HostRel, entry: *const u8, tv: *mut u8) -> Result<(), SiftError> {
    unsafe {
        let ent = &*entry.cast::<sift_f2_manifest::wire::SiftPartitionEntry>();
        let view = &mut *tv.cast::<crate::f2::manifest::common::CSiftPartTailView>();
        part_tail_read_inner(rel, ent, view)
    }
}
pub(crate) fn maint_step_can_write_est(budget: u64, bytes: u64, force_one: bool) -> bool {
    let mut r =
        DeleteMetadata { kind: 4, mode: i32::from(force_one), value: budget, size: bytes, ..Default::default() };
    {
        r.inspect(1)
    };
    r.mode != 0
}
pub(crate) unsafe fn alloc_small_cx(
    parent: *mut c_void,
    name: *const core::ffi::c_char,
) -> Result<*mut c_void, SiftError> {
    let mut r = WriteDeletes { kind: 13, relation: parent.cast(), ..Default::default() };
    r.page = (name).cast_mut().cast();
    {
        r.delete_result()?
    };
    Ok(r.snapshot.cast())
}
pub(crate) unsafe fn reset_mcxt(cx: *mut sift_abi::HostMemCtx) {
    let mut r = DeleteMetadata { relation: cx.cast(), ..Default::default() };
    {
        r.inspect(4)
    };
}
pub(crate) fn unlock_release_buf(buf: c_int) {
    let mut r = DeleteMetadata { kind: 1, mode: buf, ..Default::default() };
    {
        r.inspect(4)
    };
}
pub(crate) fn buf_page_and_blk(buf: c_int) -> (*mut u8, u32) {
    let mut r = DeleteMetadata { kind: 2, mode: buf, ..Default::default() };
    {
        r.inspect(4)
    };
    (r.relation.cast(), r.oid)
}
