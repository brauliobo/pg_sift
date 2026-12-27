use super::{SiftErrBuf, SiftError, SiftStatus, c_void};
unsafe extern "C" {
    pub fn sift_table_pg_dir_copy(
        siftdirsnapshot: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_dir_update(
        in_relation: *mut sift_abi::HostRel,
        siftdirchange: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_lane_grow(
        in_relation: *mut sift_abi::HostRel,
        tablelinkfn: *mut c_void,
        in_arg: *mut c_void,
        in_block: u32,
        in_amount: u64,
        in_number: i32,
        in_buffer: i32,
        out_buffer: *mut i32,
        out_created: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_lane_tail(
        in_relation: *mut sift_abi::HostRel,
        in_block: u32,
        in_amount: u64,
        out_buffer: *mut i32,
        out_lane: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_read_locked(
        in_relation: *mut sift_abi::HostRel,
        in_block: u32,
        in_number: i32,
        out_value: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_tomb_append(
        in_relation: *mut sift_abi::HostRel,
        tomblog: *mut c_void,
        in_amount: u64,
        in_xid: u32,
        commandid: u32,
        in_uint16: u16,
        in_amount2: u64,
        tombkind: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_tomb_edit(
        sifttombappend: *mut c_void,
        sifttomb: *mut c_void,
        pageedit: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_tomb_init(
        tomblog: *mut c_void,
        in_parent: *mut c_void,
        dirsnapshot: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_tomb_segment(
        in_relation: *mut sift_abi::HostRel,
        segentry: *mut c_void,
        in_flags: u8,
        segkind: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_tomb_prepare(
        in_relation: *mut sift_abi::HostRel,
        tomblog: *mut c_void,
        tombappend: *mut c_void,
        sifttomb: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_tomb_release(
        in_relation: *mut sift_abi::HostRel,
        sifttombappend: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_maint_lock(
        in_relation: *mut sift_abi::HostRel,
        in_bool: bool,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_maint_unlock(relation: *mut c_void);
    pub fn sift_table_pg_maint_replace(
        in_relation: *mut sift_abi::HostRel,
        writetarget: *mut c_void,
        in_uint64: *mut c_void,
        siftsegentry: *mut c_void,
        extent: *mut c_void,
        in_str: *mut c_void,
        in_number: i32,
        timestamptz: i64,
        in_amount: u64,
        in_number2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_request_worker(
        in_relation: *mut sift_abi::HostRel,
        workerkind: i32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_worker_connect(
        errorcontextcallback: *mut c_void,
        in_datum: usize,
        out_value: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_free_stats(
        in_relation: *mut sift_abi::HostRel,
        freestats: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_init_meta(
        writetarget: *mut c_void,
        siftoptions: *mut c_void,
        in_str: *mut c_void,
        in_number: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_net_refresh(
        in_relation: *mut sift_abi::HostRel,
        tblrel: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_parallel_enter(
        in_bool: bool,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_parallel_setup(
        parleader: *mut c_void,
        in_str: *mut c_void,
        in_size: usize,
        in_size2: usize,
        in_number: i32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_parallel_launch(
        parleader: *mut c_void,
        in_str: *mut c_void,
        in_relation: *mut sift_abi::HostRel,
        in_number: i32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_launch_workers(
        parleader: *mut c_void,
        out_value: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_parallel_wait(parleader: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_parallel_end(parleader: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_worker_begin(
        parworker: *mut c_void,
        in_shm_toc: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_worker_end(parworker: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_err_segment(in_errctx: *mut c_void, in_amount: u64);
    pub fn sift_table_pg_lane_extents(
        in_relation: *mut sift_abi::HostRel,
        siftsegentry: *mut c_void,
        out_extents: *mut *mut c_void,
        out_count: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_check_inspect(in_oid: u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_table_pg_tomb_rewrite(
        in_relation: *mut sift_abi::HostRel,
        tomblog: *mut c_void,
        tombkeep: *mut c_void,
        in_arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_recycle(
        in_relation: *mut sift_abi::HostRel,
        relocatepage: *mut c_void,
        in_bool: bool,
        in_amount: u64,
        in_number: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_filter_mask(
        in_uint64: *mut c_void,
        tidtest: *mut c_void,
        in_arg: *mut c_void,
        in_block: u32,
        out_value: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_load_vblock(
        in_relation: *mut sift_abi::HostRel,
        tblseg: *mut c_void,
        in_page: *mut c_void,
        in_block: u32,
        in_number: i32,
        out_ok: *mut bool,
        out_generation: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_lock_segment(
        in_relation: *mut sift_abi::HostRel,
        sifttblseg: *mut c_void,
        in_number: u32,
        out_value: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_schema_create(
        in_parent: *mut c_void,
        siftcoldef: *mut c_void,
        in_number: i32,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_batch_add(
        colbatch: *mut c_void,
        siftcolrow: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_batch_version(
        colbatch: *mut c_void,
        siftcolrow: *mut c_void,
        in_xid: u32,
        commandid: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_write_begin(
        in_relation: *mut sift_abi::HostRel,
        writemode: i32,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_write_expect(writetarget: *mut c_void, in_amount: u64);
    pub fn sift_table_pg_write_finish(writetarget: *mut c_void, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub fn sift_table_pg_segment_dirty(
        colsegment: *mut c_void,
        in_number: u32,
        out_value: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_unit_sb(colsegment: *mut c_void, in_number: u32, out_value: *mut u32);
    pub fn sift_table_pg_merge_segments(
        in_relation: *mut sift_abi::HostRel,
        siftcolschema: *mut c_void,
        siftccpolicy: *mut c_void,
        siftcpaggspec: *mut c_void,
        siftsegentry: *mut c_void,
        tablefinalfn: *mut c_void,
        in_arg: *mut c_void,
        in_number: i32,
        in_number2: i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_shred_create(
        in_parent: *mut c_void,
        in_descriptor: *mut c_void,
        in_str: *mut c_void,
        in_number: i32,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_cube_damage(
        siftcolschema: *mut c_void,
        in_uint8: *mut c_void,
        in_parent: *mut c_void,
        testdamage: *mut c_void,
        in_number: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_batch_create(
        in_parent: *mut c_void,
        siftcolschema: *mut c_void,
        out_value: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_zone_preds(
        srczonetests: *mut c_void,
        in_parent: *mut c_void,
        in_int: *mut c_void,
        siftsrcconst: *mut c_void,
        siftsrcprune: *mut c_void,
        colpred: *mut c_void,
        in_number: i32,
        out_value: *mut i32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_table_pg_shred_row(
        colshredadapter: *mut c_void,
        in_datum: *mut c_void,
        in_bool: *mut c_void,
        colrow: *mut c_void,
        in_int: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pg_call!(dir_copy(siftdirsnapshot: *mut c_void) -> *mut c_void => sift_table_pg_dir_copy);
pg_call!(dir_update(in_relation: *mut sift_abi::HostRel, siftdirchange: *mut c_void) => sift_table_pg_dir_update);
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
    tomblog: *mut c_void,
    in_amount: u64,
    in_xid: u32,
    commandid: u32,
    in_uint16: u16,
    in_amount2: u64,
    tombkind: i32
) => sift_table_pg_tomb_append);
pg_call!(tomb_edit(
    sifttombappend: *mut c_void,
    sifttomb: *mut c_void,
    pageedit: *mut c_void
) => sift_table_pg_tomb_edit);
pg_call!(tomb_init(
    tomblog: *mut c_void,
    in_parent: *mut c_void,
    dirsnapshot: *mut c_void
) => sift_table_pg_tomb_init);
pg_call!(tomb_segment(
    in_relation: *mut sift_abi::HostRel,
    segentry: *mut c_void,
    in_flags: u8,
    segkind: i32
) => sift_table_pg_tomb_segment);
pg_call!(tomb_prepare(
    in_relation: *mut sift_abi::HostRel,
    tomblog: *mut c_void,
    tombappend: *mut c_void,
    sifttomb: *mut c_void
) => sift_table_pg_tomb_prepare);
pg_call!(tomb_release(in_relation: *mut sift_abi::HostRel, sifttombappend: *mut c_void) => sift_table_pg_tomb_release);
pg_call!(maint_lock(in_relation: *mut sift_abi::HostRel, in_bool: bool) -> bool => sift_table_pg_maint_lock);

pg_call!(maint_replace(
    in_relation: *mut sift_abi::HostRel,
    writetarget: *mut c_void,
    in_uint64: *mut c_void,
    siftsegentry: *mut c_void,
    extent: *mut c_void,
    in_str: *mut c_void,
    in_number: i32,
    timestamptz: i64,
    in_amount: u64,
    in_number2: i32
) => sift_table_pg_maint_replace);
pg_call!(request_worker(in_relation: *mut sift_abi::HostRel, workerkind: i32) -> bool => sift_table_pg_request_worker);
pg_call!(worker_connect(
    errorcontextcallback: *mut c_void,
    in_datum: usize
) -> u32 => sift_table_pg_worker_connect);
pg_call!(free_stats(in_relation: *mut sift_abi::HostRel, freestats: *mut c_void) => sift_table_pg_free_stats);
pg_call!(init_meta(
    writetarget: *mut c_void,
    siftoptions: *mut c_void,
    in_str: *mut c_void,
    in_number: u32
) => sift_table_pg_init_meta);
pg_call!(net_refresh(in_relation: *mut sift_abi::HostRel, tblrel: *mut c_void) => sift_table_pg_net_refresh);
pg_call!(parallel_enter(in_bool: bool) -> *mut c_void => sift_table_pg_parallel_enter);
pg_call!(parallel_setup(
    parleader: *mut c_void,
    in_str: *mut c_void,
    in_size: usize,
    in_size2: usize,
    in_number: i32
) -> bool => sift_table_pg_parallel_setup);
pg_call!(parallel_launch(
    parleader: *mut c_void,
    in_str: *mut c_void,
    in_relation: *mut sift_abi::HostRel,
    in_number: i32
) -> bool => sift_table_pg_parallel_launch);
pg_call!(launch_workers(parleader: *mut c_void) -> i32 => sift_table_pg_launch_workers);
pg_call!(parallel_wait(parleader: *mut c_void) => sift_table_pg_parallel_wait);
pg_call!(parallel_end(parleader: *mut c_void) => sift_table_pg_parallel_end);
pg_call!(worker_begin(parworker: *mut c_void, in_shm_toc: *mut c_void) => sift_table_pg_worker_begin);
pg_call!(worker_end(parworker: *mut c_void) => sift_table_pg_worker_end);
#[inline]
pub fn err_segment(in_errctx: *mut c_void, in_amount: u64) -> Result<(), SiftError> {
    unsafe { sift_table_pg_err_segment(in_errctx, in_amount) };
    Ok(())
}
pg_call!(lane_extents(
    in_relation: *mut sift_abi::HostRel,
    siftsegentry: *mut c_void
) -> LaneExtents { extents: *mut c_void, count: i32 } => sift_table_pg_lane_extents);
pg_call!(check_inspect(in_oid: u32) => sift_table_pg_check_inspect);
pg_call!(tomb_rewrite(
    in_relation: *mut sift_abi::HostRel,
    tomblog: *mut c_void,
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
    in_uint64: *mut c_void,
    tidtest: *mut c_void,
    in_arg: *mut c_void,
    in_block: u32
) -> i32 => sift_table_pg_filter_mask);
pg_call!(load_vblock(
    in_relation: *mut sift_abi::HostRel,
    tblseg: *mut c_void,
    in_page: *mut c_void,
    in_block: u32,
    in_number: i32
) -> LoadVblock { ok: bool, generation: u64 } => sift_table_pg_load_vblock);
pg_call!(lock_segment(
    in_relation: *mut sift_abi::HostRel,
    sifttblseg: *mut c_void,
    in_number: u32
) -> i32 => sift_table_pg_lock_segment);
pg_call!(schema_create(
    in_parent: *mut c_void,
    siftcoldef: *mut c_void,
    in_number: i32
) -> *mut c_void => sift_table_pg_schema_create);
pg_call!(batch_add(colbatch: *mut c_void, siftcolrow: *mut c_void) => sift_table_pg_batch_add);
pg_call!(batch_version(
    colbatch: *mut c_void,
    siftcolrow: *mut c_void,
    in_xid: u32,
    commandid: u32
) => sift_table_pg_batch_version);
pg_call!(write_begin(in_relation: *mut sift_abi::HostRel, writemode: i32) -> *mut c_void => sift_table_pg_write_begin);
#[inline]
pub fn write_expect(writetarget: *mut c_void, in_amount: u64) -> Result<(), SiftError> {
    unsafe { sift_table_pg_write_expect(writetarget, in_amount) };
    Ok(())
}
pg_call!(write_finish(writetarget: *mut c_void) => sift_table_pg_write_finish);
pg_call!(segment_dirty(colsegment: *mut c_void, in_number: u32) -> bool => sift_table_pg_segment_dirty);
#[inline]
pub fn unit_sb(colsegment: *mut c_void, in_number: u32) -> Result<u32, SiftError> {
    let mut output: u32 = Default::default();
    unsafe { sift_table_pg_unit_sb(colsegment, in_number, &mut output) };
    Ok(output)
}
pg_call!(merge_segments(
    in_relation: *mut sift_abi::HostRel,
    siftcolschema: *mut c_void,
    siftccpolicy: *mut c_void,
    siftcpaggspec: *mut c_void,
    siftsegentry: *mut c_void,
    tablefinalfn: *mut c_void,
    in_arg: *mut c_void,
    in_number: i32,
    in_number2: i32
) => sift_table_pg_merge_segments);
pg_call!(shred_create(
    in_parent: *mut c_void,
    in_descriptor: *mut c_void,
    in_str: *mut c_void,
    in_number: i32
) -> *mut c_void => sift_table_pg_shred_create);
pg_call!(cube_damage(
    siftcolschema: *mut c_void,
    in_uint8: *mut c_void,
    in_parent: *mut c_void,
    testdamage: *mut c_void,
    in_number: u32
) => sift_table_pg_cube_damage);
pg_call!(batch_create(
    in_parent: *mut c_void,
    siftcolschema: *mut c_void
) -> *mut c_void => sift_table_pg_batch_create);
pg_call!(zone_preds(
    srczonetests: *mut c_void,
    in_parent: *mut c_void,
    in_int: *mut c_void,
    siftsrcconst: *mut c_void,
    siftsrcprune: *mut c_void,
    colpred: *mut c_void,
    in_number: i32
) -> i32 => sift_table_pg_zone_preds);
pg_call!(shred_row(
    colshredadapter: *mut c_void,
    in_datum: *mut c_void,
    in_bool: *mut c_void,
    colrow: *mut c_void,
    in_int: *mut c_void
) => sift_table_pg_shred_row);
