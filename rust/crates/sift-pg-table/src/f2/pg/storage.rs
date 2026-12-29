use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
use sift_abi::handles::{
    ErrorContextCallback, SiftCPaggSpec, SiftCcPolicy, SiftColBatch, SiftColPred, SiftColRow,
    SiftColSchema, SiftColSegment, SiftColShredAdapter, SiftDirChange, SiftDirSnapshot, SiftErrCtx,
    SiftFreeStats, SiftOptions, SiftPageEdit, SiftParLeader, SiftParWorker, SiftSegEntry,
    SiftSrcConst, SiftSrcPrune, SiftSrcZoneTests, SiftTblRel, SiftTblSeg, SiftTestDamage,
    SiftTombAppend, SiftTombLog,
};
pub unsafe fn maint_lock(
    in_relation: *mut sift_abi::HostRel,
    in_bool: bool,
) -> Result<bool, SiftError> {
    let mut out = false;
    unsafe {
        sift_pg_base::host_result!(sift_table_pg_maint_lock(in_relation, in_bool, &mut out))
    }?;
    Ok(out)
}
sift_pg_base::pg_extern! {
    pub fn sift_table_pg_maint_unlock(relation: *mut sift_abi::HostRel);
    pub fn sift_table_pg_err_segment(in_errctx: *mut SiftErrCtx, in_amount: u64);
    pub fn sift_table_pg_write_expect(writetarget: *mut sift_abi::HostWriteTarget, in_amount: u64);
    pub fn sift_table_pg_unit_sb(colsegment: *mut SiftColSegment, in_number: u32, out_value: *mut u32);
}
sift_pg_base::pg_status! {
    pub fn sift_table_pg_maint_lock(in_relation: *mut sift_abi::HostRel, in_bool: bool, out_value: *mut bool);
    pub fn sift_table_pg_dir_copy(siftdirsnapshot: *mut SiftDirSnapshot, out_value: *mut *mut SiftDirSnapshot);
    pub fn sift_table_pg_dir_update(in_relation: *mut sift_abi::HostRel, siftdirchange: *mut SiftDirChange);
    pub fn sift_table_pg_lane_grow(in_relation: *mut sift_abi::HostRel, tablelinkfn: *mut c_void, in_arg: *mut c_void, in_block: u32, in_amount: u64, in_number: i32, in_buffer: i32, out_buffer: *mut i32, out_created: *mut bool);
    pub fn sift_table_pg_lane_tail(in_relation: *mut sift_abi::HostRel, in_block: u32, in_amount: u64, out_buffer: *mut i32, out_lane: *mut i32);
    pub fn sift_table_pg_read_locked(in_relation: *mut sift_abi::HostRel, in_block: u32, in_number: i32, out_value: *mut i32);
    pub fn sift_table_pg_tomb_append(in_relation: *mut sift_abi::HostRel, tomblog: *mut SiftTombLog, in_amount: u64, in_xid: u32, commandid: u32, in_uint16: u16, in_amount2: u64, tombkind: i32);
    pub fn sift_table_pg_tomb_edit(sifttombappend: *mut SiftTombAppend, sifttomb: *mut sift_abi::ffi::CSiftTomb, pageedit: *mut SiftPageEdit);
    pub fn sift_table_pg_tomb_init(tomblog: *mut SiftTombLog, in_parent: *mut sift_abi::HostMemCtx, dirsnapshot: *mut SiftDirSnapshot);
    pub fn sift_table_pg_tomb_segment(in_relation: *mut sift_abi::HostRel, segentry: *mut SiftSegEntry, in_flags: u8, segkind: i32);
    pub fn sift_table_pg_tomb_prepare(in_relation: *mut sift_abi::HostRel, tomblog: *mut SiftTombLog, tombappend: *mut SiftTombAppend, sifttomb: *mut sift_abi::ffi::CSiftTomb);
    pub fn sift_table_pg_tomb_release(in_relation: *mut sift_abi::HostRel, sifttombappend: *mut SiftTombAppend);
    pub fn sift_table_pg_maint_replace(in_relation: *mut sift_abi::HostRel, writetarget: *mut sift_abi::HostWriteTarget, in_uint64: *mut u64, siftsegentry: *mut SiftSegEntry, extent: *mut sift_abi::ffi::CSiftExtent, in_str: *mut core::ffi::c_char, in_number: i32, timestamptz: i64, in_amount: u64, in_number2: i32);
    pub fn sift_table_pg_request_worker(in_relation: *mut sift_abi::HostRel, workerkind: i32, out_value: *mut bool);
    pub fn sift_table_pg_worker_connect(errorcontextcallback: *mut ErrorContextCallback, in_datum: usize, out_value: *mut u32);
    pub fn sift_table_pg_free_stats(in_relation: *mut sift_abi::HostRel, freestats: *mut SiftFreeStats);
    pub fn sift_table_pg_init_meta(writetarget: *mut sift_abi::HostWriteTarget, siftoptions: *mut SiftOptions, in_str: *mut core::ffi::c_char, in_number: u32);
    pub fn sift_table_pg_net_refresh(in_relation: *mut sift_abi::HostRel, tblrel: *mut SiftTblRel);
    pub fn sift_table_pg_parallel_enter(in_bool: bool, out_value: *mut *mut SiftParLeader);
    pub fn sift_table_pg_parallel_setup(parleader: *mut SiftParLeader, in_str: *mut core::ffi::c_char, in_size: usize, in_size2: usize, in_number: i32, out_value: *mut bool);
    pub fn sift_table_pg_parallel_launch(parleader: *mut SiftParLeader, in_str: *mut core::ffi::c_char, in_relation: *mut sift_abi::HostRel, in_number: i32, out_value: *mut bool);
    pub fn sift_table_pg_launch_workers(parleader: *mut SiftParLeader, out_value: *mut i32);
    pub fn sift_table_pg_parallel_wait(parleader: *mut SiftParLeader);
    pub fn sift_table_pg_parallel_end(parleader: *mut SiftParLeader);
    pub fn sift_table_pg_worker_begin(parworker: *mut SiftParWorker, in_shm_toc: *mut c_void);
    pub fn sift_table_pg_worker_end(parworker: *mut SiftParWorker);
    pub fn sift_table_pg_lane_extents(in_relation: *mut sift_abi::HostRel, siftsegentry: *mut SiftSegEntry, out_extents: *mut *mut sift_abi::ffi::CSiftExtent, out_count: *mut i32);
    pub fn sift_table_pg_check_inspect(in_oid: u32);
    pub fn sift_table_pg_tomb_rewrite(in_relation: *mut sift_abi::HostRel, tomblog: *mut SiftTombLog, tombkeep: *mut c_void, in_arg: *mut c_void);
    pub fn sift_table_pg_recycle(in_relation: *mut sift_abi::HostRel, relocatepage: *mut c_void, in_bool: bool, in_amount: u64, in_number: i32);
    pub fn sift_table_pg_filter_mask(in_uint64: *mut u64, tidtest: *mut c_void, in_arg: *mut c_void, in_block: u32, out_value: *mut i32);
    pub fn sift_table_pg_load_vblock(in_relation: *mut sift_abi::HostRel, tblseg: *mut SiftTblSeg, in_page: *mut core::ffi::c_char, in_block: u32, in_number: i32, out_ok: *mut bool, out_generation: *mut u64);
    pub fn sift_table_pg_lock_segment(in_relation: *mut sift_abi::HostRel, sifttblseg: *mut SiftTblSeg, in_number: u32, out_value: *mut i32);
    pub fn sift_table_pg_schema_create(in_parent: *mut sift_abi::HostMemCtx, siftcoldef: *mut sift_abi::ffi::CSiftColDef, in_number: i32, out_value: *mut *mut SiftColSchema);
    pub fn sift_table_pg_batch_add(colbatch: *mut SiftColBatch, siftcolrow: *mut SiftColRow);
    pub fn sift_table_pg_batch_version(colbatch: *mut SiftColBatch, siftcolrow: *mut SiftColRow, in_xid: u32, commandid: u32);
    pub fn sift_table_pg_write_begin(in_relation: *mut sift_abi::HostRel, writemode: i32, out_value: *mut *mut sift_abi::HostWriteTarget);
    pub fn sift_table_pg_write_finish(writetarget: *mut sift_abi::HostWriteTarget);
    pub fn sift_table_pg_segment_dirty(colsegment: *mut SiftColSegment, in_number: u32, out_value: *mut bool);
    pub fn sift_table_pg_merge_segments(in_relation: *mut sift_abi::HostRel, siftcolschema: *mut SiftColSchema, siftccpolicy: *mut SiftCcPolicy, siftcpaggspec: *mut SiftCPaggSpec, siftsegentry: *mut SiftSegEntry, tablefinalfn: *mut c_void, in_arg: *mut c_void, in_number: i32, in_number2: i32);
    pub fn sift_table_pg_shred_create(in_parent: *mut sift_abi::HostMemCtx, in_descriptor: *mut sift_abi::PgTupleDesc, in_str: *mut core::ffi::c_char, in_number: i32, out_value: *mut *mut SiftColShredAdapter);
    pub fn sift_table_pg_cube_damage(siftcolschema: *mut SiftColSchema, in_uint8: *mut u8, in_parent: *mut sift_abi::HostMemCtx, testdamage: *mut SiftTestDamage, in_number: u32);
    pub fn sift_table_pg_batch_create(in_parent: *mut sift_abi::HostMemCtx, siftcolschema: *mut SiftColSchema, out_value: *mut *mut SiftColBatch);
    pub fn sift_table_pg_zone_preds(srczonetests: *mut SiftSrcZoneTests, in_parent: *mut sift_abi::HostMemCtx, in_int: *mut i32, siftsrcconst: *mut SiftSrcConst, siftsrcprune: *mut SiftSrcPrune, colpred: *mut SiftColPred, in_number: i32, out_value: *mut i32);
    pub fn sift_table_pg_shred_row(colshredadapter: *mut SiftColShredAdapter, in_datum: *mut u64, in_bool: *mut bool, colrow: *mut SiftColRow, in_int: *mut i32);
}
pg_call!(dir_copy(siftdirsnapshot: *mut SiftDirSnapshot) -> *mut SiftDirSnapshot => sift_table_pg_dir_copy);
pg_call!(dir_update(in_relation: *mut sift_abi::HostRel, siftdirchange: *mut SiftDirChange) => sift_table_pg_dir_update);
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
pg_call!(tomb_append(
    in_relation: *mut sift_abi::HostRel,
    tomblog: *mut SiftTombLog,
    in_amount: u64,
    in_xid: u32,
    commandid: u32,
    in_uint16: u16,
    in_amount2: u64,
    tombkind: i32
) => sift_table_pg_tomb_append);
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
pub fn err_segment(in_errctx: *mut c_void, in_amount: u64) -> Result<(), SiftError> {
    unsafe { sift_table_pg_err_segment(in_errctx.cast(), in_amount) };
    Ok(())
}
pg_call!(lane_extents(
    in_relation: *mut sift_abi::HostRel,
    siftsegentry: *mut SiftSegEntry
) -> LaneExtents { extents: *mut sift_abi::ffi::CSiftExtent, count: i32 } => sift_table_pg_lane_extents);
pg_call!(check_inspect(in_oid: u32) => sift_table_pg_check_inspect);
pg_call!(tomb_rewrite(
    in_relation: *mut sift_abi::HostRel,
    tomblog: *mut SiftTombLog,
    tombkeep: *mut c_void,
    in_arg: *mut c_void
) => sift_table_pg_tomb_rewrite);
pg_call!(recycle(
    in_relation: *mut sift_abi::HostRel,
    relocatepage: *mut c_void,
    in_bool: bool,
    in_amount: u64,
    in_number: i32
) => sift_table_pg_recycle);
pg_call!(filter_mask(
    in_uint64: *mut u64,
    tidtest: *mut c_void,
    in_arg: *mut c_void,
    in_block: u32
) -> i32 => sift_table_pg_filter_mask);
pg_call!(load_vblock(
    in_relation: *mut sift_abi::HostRel,
    tblseg: *mut SiftTblSeg,
    in_page: *mut core::ffi::c_char,
    in_block: u32,
    in_number: i32
) -> LoadVblock { ok: bool, generation: u64 } => sift_table_pg_load_vblock);
pg_call!(lock_segment(
    in_relation: *mut sift_abi::HostRel,
    sifttblseg: *mut SiftTblSeg,
    in_number: u32
) -> i32 => sift_table_pg_lock_segment);
pg_call!(schema_create(
    in_parent: *mut sift_abi::HostMemCtx,
    siftcoldef: *mut sift_abi::ffi::CSiftColDef,
    in_number: i32
) -> *mut SiftColSchema => sift_table_pg_schema_create);
pg_call!(batch_add(colbatch: *mut SiftColBatch, siftcolrow: *mut SiftColRow) => sift_table_pg_batch_add);
pg_call!(batch_version(
    colbatch: *mut SiftColBatch,
    siftcolrow: *mut SiftColRow,
    in_xid: u32,
    commandid: u32
) => sift_table_pg_batch_version);
pg_call!(write_begin(in_relation: *mut sift_abi::HostRel, writemode: i32) -> *mut sift_abi::HostWriteTarget => sift_table_pg_write_begin);
#[inline]
pub fn write_expect(writetarget: *mut c_void, in_amount: u64) -> Result<(), SiftError> {
    unsafe { sift_table_pg_write_expect(writetarget.cast(), in_amount) };
    Ok(())
}
pg_call!(write_finish(writetarget: *mut sift_abi::HostWriteTarget) => sift_table_pg_write_finish);
pg_call!(segment_dirty(colsegment: *mut SiftColSegment, in_number: u32) -> bool => sift_table_pg_segment_dirty);
#[inline]
pub fn unit_sb(colsegment: *mut c_void, in_number: u32) -> Result<u32, SiftError> {
    let mut output: u32 = Default::default();
    unsafe { sift_table_pg_unit_sb(colsegment.cast(), in_number, &mut output) };
    Ok(output)
}
pg_call!(merge_segments(
    in_relation: *mut sift_abi::HostRel,
    siftcolschema: *mut SiftColSchema,
    siftccpolicy: *mut SiftCcPolicy,
    siftcpaggspec: *mut SiftCPaggSpec,
    siftsegentry: *mut SiftSegEntry,
    tablefinalfn: *mut c_void,
    in_arg: *mut c_void,
    in_number: i32,
    in_number2: i32
) => sift_table_pg_merge_segments);
pg_call!(shred_create(
    in_parent: *mut sift_abi::HostMemCtx,
    in_descriptor: *mut sift_abi::PgTupleDesc,
    in_str: *mut core::ffi::c_char,
    in_number: i32
) -> *mut SiftColShredAdapter => sift_table_pg_shred_create);
pg_call!(cube_damage(
    siftcolschema: *mut SiftColSchema,
    in_uint8: *mut u8,
    in_parent: *mut sift_abi::HostMemCtx,
    testdamage: *mut SiftTestDamage,
    in_number: u32
) => sift_table_pg_cube_damage);
pg_call!(batch_create(
    in_parent: *mut sift_abi::HostMemCtx,
    siftcolschema: *mut SiftColSchema
) -> *mut SiftColBatch => sift_table_pg_batch_create);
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
