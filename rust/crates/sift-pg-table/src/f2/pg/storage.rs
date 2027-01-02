use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
use sift_abi::handles::{
    SiftColBatch, SiftColPred, SiftColRow, SiftColSchema, SiftColSegment, SiftColShredAdapter, SiftDirChange,
    SiftDirSnapshot, SiftErrCtx, SiftFreeStats, SiftOptions, SiftPageEdit, SiftParLeader, SiftParWorker, SiftSegEntry,
    SiftSrcConst, SiftSrcPrune, SiftSrcZoneTests, SiftTblRel, SiftTombAppend, SiftTombLog,
};
use sift_pg_base::sys::pg::ErrorContextCallback;
sift_pg_base::pg_plain_fns! {
    pub sift_table_pg_write_expect(writetarget: *mut sift_abi::HostWriteTarget, in_amount: u64) -> () => sift_pg_col::pg_prim::sift_cpg_wt_expect(writetarget.cast(), in_amount);
}
pub fn maint_lock(in_relation: &sift_abi::HostRel, in_bool: bool) -> Result<bool, SiftError> {
    sift_pg_base::guard::host_out(false, |out, eb| unsafe {
        sift_pg_col::pg_prim::sift_cpg_maint_lock(in_relation, in_bool, &mut *out, eb)
    })
}
#[inline]
pub unsafe fn sift_table_pg_maint_unlock(relation: *mut sift_abi::HostRel) {
    unsafe { crate::host::sift_maint_unlock(relation) };
}
pg_try! {
    dir_copy(siftdirsnapshot: *mut SiftDirSnapshot) -> *mut SiftDirSnapshot => crate::host::sift_dir_copy(siftdirsnapshot.cast()).cast();
    dir_update(in_relation: *mut sift_abi::HostRel, siftdirchange: *mut SiftDirChange) => crate::host::sift_dir_update(in_relation, siftdirchange.cast());
    check_inspect(in_oid: u32) => crate::host::sift_check_inspect(in_oid);
    batch_create(in_parent: *mut sift_abi::HostMemCtx, siftcolschema: *mut SiftColSchema) -> *mut SiftColBatch => crate::host::sift_cbatch_create(in_parent, siftcolschema.cast()).cast();
}
#[inline]
pub fn batch_add(colbatch: *mut SiftColBatch, siftcolrow: *mut SiftColRow) -> Result<(), SiftError> {
    batch_version(colbatch, siftcolrow, 0, 0)
}
#[inline]
pub fn batch_version(
    colbatch: *mut SiftColBatch,
    siftcolrow: *mut SiftColRow,
    in_xid: u32,
    commandid: u32,
) -> Result<(), SiftError> {
    unsafe { batch_version_raw(colbatch, siftcolrow, in_xid, commandid) }
}
#[inline]
unsafe fn batch_version_raw(
    colbatch: *mut SiftColBatch,
    siftcolrow: *mut SiftColRow,
    in_xid: u32,
    commandid: u32,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(crate::host::sift_cbatch_add_ver(
            colbatch.cast(),
            siftcolrow.cast(),
            in_xid,
            commandid
        ))
    }
}
sift_pg_base::pg_plain_fns! {
    pub safe tomb_append(in_relation: *mut sift_abi::HostRel, tomblog: *mut SiftTombLog, in_amount: u64, in_xid: u32, commandid: u32, in_uint16: u16, in_amount2: u64, tombkind: i32) -> Result<(), SiftError> => sift_pg_base::guard::call_host(|eb| sift_pg_col::pg_prim::sift_cpg_tomb_append(&*in_relation, &mut *tomblog, in_amount, in_xid, commandid, tombkind as u8, in_uint16, in_amount2 as u32, eb));
    pub safe write_begin(in_relation: *mut sift_abi::HostRel, writemode: i32) -> Result<*mut sift_abi::HostWriteTarget, SiftError> => { let mut out = core::ptr::null_mut(); sift_pg_base::guard::call_host(|eb| sift_pg_col::pg_prim::sift_cpg_wt_begin(&*in_relation, writemode, &mut out, eb))?; Ok(out.cast()) };
    pub safe write_finish(writetarget: *mut sift_abi::HostWriteTarget) -> Result<(), SiftError> => sift_pg_base::guard::call_host(|eb| sift_pg_col::pg_prim::sift_cpg_wt_finish(writetarget.cast(), eb));
}
#[derive(Debug, Default)]
pub struct LaneGrow {
    pub buffer: i32,
    pub created: bool,
}
#[derive(Debug, Default)]
pub struct LaneTail {
    pub buffer: i32,
    pub lane: i32,
}
#[derive(Debug, Default)]
pub struct LaneExtents {
    pub extents: *mut sift_abi::ffi::CSiftExtent,
    pub count: i32,
}
#[inline]
pub fn err_segment(in_errctx: &mut SiftErrCtx, in_amount: u64) {
    unsafe { (crate::host::page().err_segment)(in_errctx, in_amount) };
}
#[inline]
pub fn write_expect(writetarget: &mut sift_abi::HostWriteTarget, in_amount: u64) {
    unsafe { sift_table_pg_write_expect(writetarget, in_amount) };
}
#[inline]
pub fn unit_sb(colsegment: &SiftColSegment, in_number: u32) -> u32 {
    unsafe { (crate::host::page().unit_sb)(core::ptr::from_ref(colsegment).cast_mut(), in_number) }
}
#[inline]
pub fn schema_create(
    in_parent: *mut sift_abi::HostMemCtx,
    siftcoldef: *mut sift_abi::ffi::CSiftColDef,
    in_number: i32,
) -> Result<*mut SiftColSchema, SiftError> {
    let mut eb = SiftErrBuf::default();
    let s = unsafe { crate::col::api::sift_rs_cschema_create(in_parent, siftcoldef.cast(), in_number, &raw mut eb) };
    if s.is_null() {
        return Err(sift_pg_base::guard::err_from_buf(SiftStatus::ErrInvalidParam, &eb));
    }
    Ok(s.cast())
}
pg_try! {
    lane_grow(
        in_relation: *mut sift_abi::HostRel,
        tablelinkfn: *mut c_void,
        in_arg: *mut c_void,
        in_block: u32,
        in_amount: u64,
        in_number: i32,
        in_buffer: i32,
    ) -> LaneGrow => {
        let mut created = false;
        let buffer = (crate::host::page().lane_grow)(in_relation, tablelinkfn.cast(), in_arg.cast(), in_block, in_amount, in_number, in_buffer, &raw mut created);
        LaneGrow { buffer, created }
    };
    lane_tail(in_relation: *mut sift_abi::HostRel, in_block: u32, in_amount: u64) -> LaneTail => {
        let mut lane = 0i32;
        let buffer = (crate::host::page().lane_tail)(in_relation, in_block, in_amount, &raw mut lane);
        LaneTail { buffer, lane }
    };
    read_locked(in_relation: *mut sift_abi::HostRel, in_block: u32, in_number: i32) -> i32 => {
        (crate::host::page().lane_read_locked)(in_relation, in_block, in_number)
    };
    tomb_edit(sifttombappend: *mut SiftTombAppend, sifttomb: *mut sift_abi::ffi::CSiftTomb, pageedit: *mut SiftPageEdit) => {
        (crate::host::page().tomb_edit)(sifttombappend, sifttomb, pageedit)
    };
    tomb_init(tomblog: *mut SiftTombLog, in_parent: *mut sift_abi::HostMemCtx, dirsnapshot: *mut SiftDirSnapshot) => {
        (crate::host::page().tomb_init)(tomblog, in_parent, dirsnapshot)
    };
    tomb_segment(in_relation: *mut sift_abi::HostRel, segentry: *mut SiftSegEntry, in_flags: u8, segkind: i32) => {
        (crate::host::page().tomb_segment)(in_relation, segentry, in_flags, segkind)
    };
    tomb_prepare(in_relation: *mut sift_abi::HostRel, tomblog: *mut SiftTombLog, tombappend: *mut SiftTombAppend, sifttomb: *mut sift_abi::ffi::CSiftTomb) => {
        (crate::host::page().tomb_prepare)(in_relation, tomblog, tombappend, sifttomb)
    };
    tomb_release(in_relation: *mut sift_abi::HostRel, sifttombappend: *mut SiftTombAppend) => {
        (crate::host::page().tomb_release)(in_relation, sifttombappend)
    };
    maint_replace(
        in_relation: *mut sift_abi::HostRel,
        writetarget: *mut sift_abi::HostWriteTarget,
        in_uint64: *mut u64,
        siftsegentry: *mut SiftSegEntry,
        extent: *mut sift_abi::ffi::CSiftExtent,
        in_str: *mut core::ffi::c_char,
        in_number: i32,
        timestamptz: i64,
        in_amount: u64,
        in_number2: i32,
    ) => (crate::host::page().maint_replace)(in_relation, writetarget, in_uint64, in_number2, siftsegentry, extent, in_number, in_str, timestamptz, in_amount);
    request_worker(in_relation: *mut sift_abi::HostRel, workerkind: i32) -> bool => (crate::host::page().request_worker)(in_relation, workerkind);
    worker_connect(errorcontextcallback: *mut ErrorContextCallback, in_datum: usize) -> u32 => (crate::host::page().worker_connect)(errorcontextcallback, in_datum);
    free_stats(in_relation: *mut sift_abi::HostRel, freestats: *mut SiftFreeStats) => (crate::host::page().free_stats)(in_relation, freestats);
    init_meta(writetarget: *mut sift_abi::HostWriteTarget, siftoptions: *mut SiftOptions, in_str: *mut core::ffi::c_char, in_number: u32) => {
        (crate::host::page().init_meta)(writetarget, siftoptions, in_str, in_number)
    };
    net_refresh(in_relation: *mut sift_abi::HostRel, tblrel: *mut SiftTblRel) => (crate::host::page().net_refresh)(in_relation, tblrel);
    parallel_enter(in_bool: bool) -> *mut SiftParLeader => (crate::host::page().parallel_enter)(in_bool);
    parallel_setup(parleader: *mut SiftParLeader, in_str: *mut core::ffi::c_char, in_size: usize, in_size2: usize, in_number: i32) -> bool => {
        (crate::host::page().parallel_setup)(parleader, in_str, in_size, in_size2, in_number)
    };
    parallel_launch(parleader: *mut SiftParLeader, in_str: *mut core::ffi::c_char, in_relation: *mut sift_abi::HostRel, in_number: i32) -> bool => {
        (crate::host::page().parallel_launch)(parleader, in_str, in_relation, in_number)
    };
    launch_workers(parleader: *mut SiftParLeader) -> i32 => (crate::host::page().launch_workers)(parleader);
    parallel_wait(parleader: *mut SiftParLeader) => (crate::host::page().parallel_wait)(parleader);
    parallel_end(parleader: *mut SiftParLeader) => (crate::host::page().parallel_end)(parleader);
    worker_begin(parworker: *mut SiftParWorker, in_shm_toc: *mut c_void) => (crate::host::page().worker_begin)(parworker, in_shm_toc.cast());
    worker_end(parworker: *mut SiftParWorker) => (crate::host::page().worker_end)(parworker);
    lane_extents(in_relation: *mut sift_abi::HostRel, siftsegentry: *mut SiftSegEntry) -> LaneExtents => {
        let mut count = 0i32;
        let extents = (crate::host::page().lane_extents)(in_relation, siftsegentry, &raw mut count);
        LaneExtents { extents, count }
    };
    recycle(in_relation: *mut sift_abi::HostRel, in_bool: bool, in_amount: u64, in_number: i32) => {
        (crate::host::page().recycle)(in_relation, in_bool, in_amount, in_number)
    };
    segment_dirty(colsegment: *mut SiftColSegment, in_number: u32) -> bool => (crate::host::page().segment_dirty)(colsegment, in_number);
    shred_create(in_parent: *mut sift_abi::HostMemCtx, in_descriptor: *mut sift_abi::PgTupleDesc, in_str: *mut core::ffi::c_char, in_number: i32) -> *mut SiftColShredAdapter => {
        sift_pg_col::shred::jsonb_values::sift_col_shred_create_for(in_parent, in_descriptor, in_number, in_str).cast()
    };
    zone_preds(
        srczonetests: *mut SiftSrcZoneTests,
        in_parent: *mut sift_abi::HostMemCtx,
        in_int: *mut i32,
        siftsrcconst: *mut SiftSrcConst,
        siftsrcprune: *mut SiftSrcPrune,
        colpred: *mut SiftColPred,
        in_number: i32,
    ) -> i32 => (crate::host::page().zone_preds)(srczonetests, in_parent, in_int, siftsrcconst, siftsrcprune, colpred, in_number);
    shred_row(
        colshredadapter: *mut SiftColShredAdapter,
        in_datum: *mut u64,
        in_bool: *mut bool,
        colrow: *mut SiftColRow,
        in_int: *mut i32,
    ) => {
        sift_pg_col::shred::jsonb_values::sift_col_shred_row(
            colshredadapter.cast(),
            in_datum.cast(),
            in_bool,
            colrow.cast(),
            in_int,
            sift_pg_sys::pg::CurrentMemoryContext.cast(),
        )
    };
}
