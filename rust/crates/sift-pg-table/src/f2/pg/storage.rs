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
sift_pg_base::pg_extern! {
    pub fn sift_table_pg_err_segment(in_errctx: *mut SiftErrCtx, in_amount: u64);
    pub fn sift_table_pg_unit_sb(colsegment: *mut SiftColSegment, in_number: u32, out_value: *mut u32);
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
pg_call!(lane_grow(
    in_relation: *mut sift_abi::HostRel,
    tablelinkfn: *mut c_void,
    in_arg: *mut c_void,
    in_block: u32,
    in_amount: u64,
    in_number: i32,
    in_buffer: i32
) -> LaneGrow { buffer: i32, created: bool } => sift_table_pg_lane_grow);
pg_call!(lane_tail(
    in_relation: *mut sift_abi::HostRel,
    in_block: u32,
    in_amount: u64
) -> LaneTail { buffer: i32, lane: i32 } => sift_table_pg_lane_tail);
pg_call!(read_locked(
    in_relation: *mut sift_abi::HostRel,
    in_block: u32,
    in_number: i32
) -> i32 => sift_table_pg_read_locked);
pg_call!(tomb_edit(
    sifttombappend: *mut SiftTombAppend,
    sifttomb: *mut sift_abi::ffi::CSiftTomb,
    pageedit: *mut SiftPageEdit
) => sift_table_pg_tomb_edit);
pg_call!(tomb_init(
    tomblog: *mut SiftTombLog,
    in_parent: *mut sift_abi::HostMemCtx,
    dirsnapshot: *mut SiftDirSnapshot
) => sift_table_pg_tomb_init);
pg_call!(tomb_segment(
    in_relation: *mut sift_abi::HostRel,
    segentry: *mut SiftSegEntry,
    in_flags: u8,
    segkind: i32
) => sift_table_pg_tomb_segment);
pg_call!(tomb_prepare(
    in_relation: *mut sift_abi::HostRel,
    tomblog: *mut SiftTombLog,
    tombappend: *mut SiftTombAppend,
    sifttomb: *mut sift_abi::ffi::CSiftTomb
) => sift_table_pg_tomb_prepare);
pg_call!(tomb_release(in_relation: *mut sift_abi::HostRel, sifttombappend: *mut SiftTombAppend) => sift_table_pg_tomb_release);
pg_call!(maint_replace(
    in_relation: *mut sift_abi::HostRel,
    writetarget: *mut sift_abi::HostWriteTarget,
    in_uint64: *mut u64,
    siftsegentry: *mut SiftSegEntry,
    extent: *mut sift_abi::ffi::CSiftExtent,
    in_str: *mut core::ffi::c_char,
    in_number: i32,
    timestamptz: i64,
    in_amount: u64,
    in_number2: i32
) => sift_table_pg_maint_replace);
pg_call!(request_worker(in_relation: *mut sift_abi::HostRel, workerkind: i32) -> bool => sift_table_pg_request_worker);
pg_call!(worker_connect(
    errorcontextcallback: *mut ErrorContextCallback,
    in_datum: usize
) -> u32 => sift_table_pg_worker_connect);
pg_call!(free_stats(in_relation: *mut sift_abi::HostRel, freestats: *mut SiftFreeStats) => sift_table_pg_free_stats);
pg_call!(init_meta(
    writetarget: *mut sift_abi::HostWriteTarget,
    siftoptions: *mut SiftOptions,
    in_str: *mut core::ffi::c_char,
    in_number: u32
) => sift_table_pg_init_meta);
pg_call!(net_refresh(in_relation: *mut sift_abi::HostRel, tblrel: *mut SiftTblRel) => sift_table_pg_net_refresh);
pg_call!(parallel_enter(in_bool: bool) -> *mut SiftParLeader => sift_table_pg_parallel_enter);
pg_call!(parallel_setup(
    parleader: *mut SiftParLeader,
    in_str: *mut core::ffi::c_char,
    in_size: usize,
    in_size2: usize,
    in_number: i32
) -> bool => sift_table_pg_parallel_setup);
pg_call!(parallel_launch(
    parleader: *mut SiftParLeader,
    in_str: *mut core::ffi::c_char,
    in_relation: *mut sift_abi::HostRel,
    in_number: i32
) -> bool => sift_table_pg_parallel_launch);
pg_call!(launch_workers(parleader: *mut SiftParLeader) -> i32 => sift_table_pg_launch_workers);
pg_call!(parallel_wait(parleader: *mut SiftParLeader) => sift_table_pg_parallel_wait);
pg_call!(parallel_end(parleader: *mut SiftParLeader) => sift_table_pg_parallel_end);
pg_call!(worker_begin(parworker: *mut SiftParWorker, in_shm_toc: *mut c_void) => sift_table_pg_worker_begin);
pg_call!(worker_end(parworker: *mut SiftParWorker) => sift_table_pg_worker_end);
#[inline]
pub fn err_segment(in_errctx: &mut SiftErrCtx, in_amount: u64) {
    unsafe { sift_table_pg_err_segment(in_errctx, in_amount) };
}
pg_call!(lane_extents(
    in_relation: *mut sift_abi::HostRel,
    siftsegentry: *mut SiftSegEntry
) -> LaneExtents { extents: *mut sift_abi::ffi::CSiftExtent, count: i32 } => sift_table_pg_lane_extents);
pg_call!(tomb_rewrite(
    in_relation: *mut sift_abi::HostRel,
    tomblog: *mut SiftTombLog,
    tombkeep: *mut c_void,
    in_arg: *mut c_void
) => sift_table_pg_tomb_rewrite);
pg_call!(recycle(
    in_relation: *mut sift_abi::HostRel,
    in_bool: bool,
    in_amount: u64,
    in_number: i32
) => sift_table_pg_recycle);
pg_call!(schema_create(
    in_parent: *mut sift_abi::HostMemCtx,
    siftcoldef: *mut sift_abi::ffi::CSiftColDef,
    in_number: i32
) -> *mut SiftColSchema => sift_table_pg_schema_create);
#[inline]
pub fn write_expect(writetarget: &mut sift_abi::HostWriteTarget, in_amount: u64) {
    unsafe { sift_table_pg_write_expect(writetarget, in_amount) };
}
pg_call!(segment_dirty(colsegment: *mut SiftColSegment, in_number: u32) -> bool => sift_table_pg_segment_dirty);
#[inline]
pub fn unit_sb(colsegment: &SiftColSegment, in_number: u32) -> u32 {
    let mut output: u32 = Default::default();
    unsafe { sift_table_pg_unit_sb(core::ptr::from_ref(colsegment).cast_mut(), in_number, &mut output) };
    output
}
pg_call!(shred_create(
    in_parent: *mut sift_abi::HostMemCtx,
    in_descriptor: *mut sift_abi::PgTupleDesc,
    in_str: *mut core::ffi::c_char,
    in_number: i32
) -> *mut SiftColShredAdapter => sift_table_pg_shred_create);
pg_call!(zone_preds(
    srczonetests: *mut SiftSrcZoneTests,
    in_parent: *mut sift_abi::HostMemCtx,
    in_int: *mut i32,
    siftsrcconst: *mut SiftSrcConst,
    siftsrcprune: *mut SiftSrcPrune,
    colpred: *mut SiftColPred,
    in_number: i32
) -> i32 => sift_table_pg_zone_preds);
pg_call!(shred_row(
    colshredadapter: *mut SiftColShredAdapter,
    in_datum: *mut u64,
    in_bool: *mut bool,
    colrow: *mut SiftColRow,
    in_int: *mut i32
) => sift_table_pg_shred_row);
