use crate::f2::storage::l0::ops::{
    CXlL0Append, SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SEALED, SIFT_PT_L0_SLAB,
    SIZEOF_L0_SLAB_HDR,
};
use crate::f2::storage::part::base::format_abi::{
    sift_r3_pf_page_data, sift_r3_pf_page_get_used, sift_r3_pf_page_init_part,
    sift_r3_pf_page_seal, sift_r3_pf_page_set_used,
};
use core::ffi::{CStr, c_char, c_int, c_void};
use sift_abi::format::SIFT_PAGE_PAYLOAD;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_l0::l0_wire::L0SlabPageHeader;
use sift_host::SiftError;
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
        Self {
            kind,
            mode,
            index: crate::host::input_ptr(index),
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
    pub(crate) unsafe fn run_code(kind: i32, mode: i32, result_code: i32) -> Self {
        let mut r = Self {
            kind,
            mode,
            result_code,
            ..Default::default()
        };
        unsafe { r.inspect() };
        r
    }
    pub unsafe fn inspect(&mut self) {
        unsafe { sift_pg_f2_bl_fast1(self) }
    }
}
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct BuildRuntime {
    pub value: u64,
    pub size: u64,
    pub reserved_values: [u64; 4],
    pub reserved_positions: [i64; 2],
    pub reserved_costs: [f64; 2],
    pub state: *mut c_void,
    pub relation: *mut sift_abi::HostRel,
    pub page: *mut c_void,
    pub reserved_pointers: [*mut c_void; 7],
    pub oid: u32,
    pub reserved_ids: [u32; 7],
    pub kind: i32,
    pub mode: i32,
    pub result_code: i32,
    pub count: i32,
    pub detail: i32,
    pub reserved_indices: [i32; 3],
}
const _: () = assert!(size_of::<BuildRuntime>() == 224);
impl BuildRuntime {
    pub(crate) unsafe fn run(kind: i32, mode: i32) -> Self {
        let mut r = Self {
            kind,
            mode,
            ..Default::default()
        };
        unsafe { r.inspect() };
        r
    }
    pub(crate) unsafe fn run_state<T>(kind: i32, mode: i32, state: *const T) -> Self {
        let mut r = Self {
            kind,
            mode,
            state: crate::host::input_ptr(state),
            ..Default::default()
        };
        unsafe { r.inspect() };
        r
    }
    pub unsafe fn inspect(&mut self) {
        unsafe { sift_pg_f2_bl_fast2(self) }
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
        Self {
            kind,
            mode,
            ..Default::default()
        }
    }
    pub(crate) fn new<T>(kind: i32, mode: i32, heap: *const T) -> Self {
        Self {
            kind,
            mode,
            heap: crate::host::input_ptr(heap),
            ..Default::default()
        }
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
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct StageRows {
    pub value: u64,
    pub size: u64,
    pub reserved_values: [u64; 4],
    pub reserved_positions: [i64; 2],
    pub reserved_costs: [f64; 2],
    pub relation: *mut sift_abi::HostRel,
    pub rows: *mut c_void,
    pub page: *mut c_void,
    pub buffer: *mut c_void,
    pub source: *mut c_void,
    pub target: *mut sift_abi::PgNode,
    pub entry: *mut c_void,
    pub reserved_pointers: [*mut c_void; 3],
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
    pub reserved_indices: [i32; 2],
}
const _: () = assert!(size_of::<StageRows>() == 224);
impl StageRows {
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
            relation: crate::host::input_ptr(relation),
            ..Default::default()
        }
    }
    pub(crate) fn by_oid(kind: i32, mode: i32, oid: u32) -> Self {
        Self {
            kind,
            mode,
            oid,
            ..Default::default()
        }
    }
    pub unsafe fn flush_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.flush(err) })
    }
    pub unsafe fn append_result(&mut self) -> Result<(), SiftError> {
        crate::guard::call_host(|err| unsafe { self.append(err) })
    }
    pub unsafe fn append(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { sift_pg_f2_bl_op4(self, err) }
    }
    pub unsafe fn flush(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        unsafe { sift_pg_f2_bl_op5(self, err) }
    }
}
unsafe extern "C" {
    pub fn sift_pg_f2_bl_fast1(r: *mut BuildMetadata);
    pub fn sift_pg_f2_bl_fast2(r: *mut BuildRuntime);
}
sift_pg_base::pg_status! {
    pub fn sift_pg_f2_bl_op1(r: *mut BuildIndex);
    pub fn sift_pg_f2_bl_op2(r: *mut BuildIndex);
    pub fn sift_pg_f2_bl_op3(r: *mut BuildIndex);
    pub fn sift_pg_f2_bl_op4(r: *mut StageRows);
    pub fn sift_pg_f2_bl_op5(r: *mut StageRows);
}
#[inline]
pub unsafe fn bl_dsm_fail(tag: &CStr) -> bool {
    unsafe { BuildRuntime::run_state(1, 14, tag.as_ptr()).result_code != 0 }
}
#[inline]
pub unsafe fn bl_phase_visit(group: i32, which: c_int) {
    unsafe { BuildMetadata::run_code(3, group, which) };
}
#[inline]
pub unsafe fn bl_guard_cmd(guard: *mut u8, rel: *mut HostRel, sub: i32, pub_flag: bool) {
    let mut r = BuildRuntime {
        kind: 2,
        mode: 9,
        state: guard.cast(),
        relation: rel.cast(),
        result_code: sub,
        count: i32::from(pub_flag),
        ..Default::default()
    };
    unsafe { r.inspect() };
}
#[inline]
pub unsafe fn bl_xlog_cmd(
    rel: *mut HostRel,
    x: *mut u8,
    sub: i32,
    buf: c_int,
    full: bool,
) -> Result<*mut c_char, SiftError> {
    let mut r = StageRows {
        rows: x.cast(),
        ..StageRows::new(1, 3, rel)
    };
    r.result_code = sub;
    r.count = buf;
    r.detail = i32::from(full);
    unsafe { r.flush_result()? };
    Ok(r.page.cast())
}
#[inline]
pub unsafe fn bl_blk_open(
    rel: *mut HostRel,
    blk: u32,
    mode: i32,
    expect: bool,
    pid: u32,
    ptype: u16,
) -> Result<(c_int, *mut c_char), SiftError> {
    let mut r = StageRows::new(1, 2, rel);
    r.result_code = mode;
    r.count = i32::from(expect);
    r.oid = blk;
    r.block = pid;
    r.part_id = u32::from(ptype);
    unsafe { r.flush_result()? };
    Ok((r.detail, r.rows.cast()))
}
pub(crate) unsafe fn l0_batch_rows(batch: *const c_char) -> u16 {
    unsafe { batch.cast::<u16>().read_unaligned() }
}
pub unsafe fn l0_write_batch_to_page(
    page: *mut c_char,
    batch: *const c_char,
    batch_bytes: u32,
    fxid: u64,
    chain_rows: u32,
    seal: bool,
) {
    unsafe {
        let b_nrows = l0_batch_rows(batch);
        let used = sift_r3_pf_page_get_used(page);
        assert!(
            (used as usize) + (batch_bytes as usize) <= SIFT_PAGE_PAYLOAD,
            "L0 slab batch {batch_bytes} does not fit page (used {used})"
        );
        {
            let data = sift_r3_pf_page_data(page).cast::<u8>();
            sift_pg_base::guard::copy_opt(
                batch.cast::<u8>(),
                data.add(used as usize),
                batch_bytes as usize,
            );
            let nb = data.add(6).cast::<u16>();
            *nb = (*nb).wrapping_add(1);
            let pr = data.add(16).cast::<u16>();
            *pr = (*pr).wrapping_add(b_nrows);
            let min_x = data.add(24).cast::<u64>();
            let max_x = data.add(32).cast::<u64>();
            if *min_x == 0 || fxid < *min_x {
                *min_x = fxid;
            }
            if *max_x == 0 || fxid > *max_x {
                *max_x = fxid;
            }
            let flags = data.add(4).cast::<u16>();
            if (*flags & SIFT_L0_SLAB_REV) != 0 {
                data.add(20).cast::<u32>().write_unaligned(chain_rows);
            }
            if seal {
                *flags |= SIFT_L0_SLAB_SEALED;
            }
            sift_r3_pf_page_set_used(page, used + batch_bytes);
            sift_r3_pf_page_seal(page);
        }
    }
}
pub unsafe extern "C" fn sift_rs_l0_apply_page(
    page: *mut c_char,
    rec_raw: *const c_void,
    batch: *const c_char,
) {
    unsafe {
        let rec = &*rec_raw.cast::<CXlL0Append>();
        if rec.is_new != 0 {
            sift_r3_pf_page_init_part(page, SIFT_PT_L0_SLAB, rec.part_gen, rec.part_id);
            let sl = sift_r3_pf_page_data(page).cast::<L0SlabPageHeader>();
            (*sl).magic = SIFT_L0_SLAB_MAGIC;
            (*sl).flags = rec.page_flags;
            (*sl).link_blk = rec.prev_blk;
            (*sl).chain_pages = rec.chain_pages;
            (*sl).min_xid = 0;
            (*sl).max_xid = 0;
            sift_r3_pf_page_set_used(page, SIZEOF_L0_SLAB_HDR);
        }
        l0_write_batch_to_page(
            page,
            batch,
            u32::from(rec.batch_bytes),
            rec.fxid,
            rec.chain_rows,
            rec.seal != 0,
        );
    }
}
