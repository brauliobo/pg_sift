use crate::pg;
use crate::version::relation_get_smgr;

/// Checks whether a domain type has constraints across PG 17/18 and PG 19.
pub unsafe fn domain_has_constraints(typid: pg::Oid) -> bool {
    #[cfg(feature = "pg19")]
    unsafe {
        pg::DomainHasConstraints(typid, core::ptr::null_mut())
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        pg::DomainHasConstraints(typid)
    }
}

/// Calls `finish_heap_swap` across PG 17/18 and PG 19.
pub unsafe fn finish_heap_swap_compat(
    old_oid: pg::Oid,
    new_oid: pg::Oid,
    frozen_xid: pg::TransactionId,
    cutoff_multi: pg::MultiXactId,
    pers: core::ffi::c_char,
) {
    #[cfg(feature = "pg19")]
    unsafe {
        pg::finish_heap_swap(old_oid, new_oid, false, false, false, true, true, frozen_xid, cutoff_multi, pers);
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        pg::finish_heap_swap(old_oid, new_oid, false, false, false, true, frozen_xid, cutoff_multi, pers);
    }
}

/// Calls `ExecInsertIndexTuples` with default flags across PG 17/18 and PG 19.
pub unsafe fn exec_insert_index_tuples_plain(
    rri: *mut pg::ResultRelInfo,
    slot: *mut pg::TupleTableSlot,
    estate: *mut pg::EState,
) -> *mut pg::List {
    #[cfg(feature = "pg19")]
    unsafe {
        pg::ExecInsertIndexTuples(rri, estate, 0, slot, core::ptr::null_mut(), core::ptr::null_mut())
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        pg::ExecInsertIndexTuples(rri, slot, estate, false, false, core::ptr::null_mut(), core::ptr::null_mut(), false)
    }
}

/// Calls `table_beginscan` with default flags across PG 17/18 and PG 19.
pub unsafe fn table_beginscan_compat(rel: pg::Relation, snap: pg::Snapshot) -> pg::TableScanDesc {
    #[cfg(feature = "pg19")]
    unsafe {
        pg::table_beginscan(rel, snap, 0, core::ptr::null_mut(), 0)
    }
    #[cfg(not(feature = "pg19"))]
    unsafe {
        pg::table_beginscan(rel, snap, 0, core::ptr::null_mut())
    }
}

/// Sets `phs_locator` (PG 18+) or `phs_relid` (PG 17) on a `ParallelTableScanDesc`.
pub unsafe fn set_phs_rel(pscan: pg::ParallelTableScanDesc, rel: pg::Relation) {
    #[cfg(feature = "pg17")]
    unsafe {
        (*pscan).phs_relid = (*(*rel).rd_rel).oid;
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*pscan).phs_locator = (*rel).rd_locator;
    }
}

/// Ends a bitmap table scan iterator on PG 18+; no-op on PG 17.
pub unsafe fn end_bitmap_scan(scan: pg::TableScanDesc) {
    #[cfg(not(feature = "pg17"))]
    unsafe {
        if ((*scan).rs_flags & 2) != 0 {
            let iter = scan.cast::<u8>().add(32);
            // tbm_exhausted checks whether iterator->tbm == NULL (first pointer field)
            let first_ptr = core::ptr::read_unaligned(iter.cast::<*const core::ffi::c_void>());
            if !first_ptr.is_null() {
                pg::tbm_end_iterate(iter.cast());
            }
        }
    }
    #[cfg(feature = "pg17")]
    {
        let _ = scan;
    }
}

/// Iterates one page of a bitmap table scan on PG 18+; returns `None` on PG 17.
pub unsafe fn tbm_next_page(
    scan: pg::TableScanDesc,
    offsets: *mut pg::OffsetNumber,
) -> Option<(pg::BlockNumber, bool, bool, u32)> {
    #[cfg(not(feature = "pg17"))]
    unsafe {
        #[repr(C)]
        struct TbmRes {
            blockno: pg::BlockNumber,
            lossy: bool,
            recheck: bool,
            _pad: [u8; 10],
        }
        let mut r = TbmRes { blockno: 0, lossy: false, recheck: false, _pad: [0; 10] };
        let iter = scan.cast::<u8>().add(32);
        if !pg::tbm_iterate(iter.cast(), (&raw mut r).cast()) {
            return None;
        }
        let count = if r.lossy {
            0
        } else {
            pg::tbm_extract_page_tuple((&raw mut r).cast(), offsets, pg::MaxHeapTuplesPerPage as u32).max(0) as u32
        };
        Some((r.blockno, r.lossy, r.recheck, count))
    }
    #[cfg(feature = "pg17")]
    {
        let _ = (scan, offsets);
        None
    }
}

/// Returns a `pstrdup`'d NOT NULL constraint name on PG 18+; null on PG 17.
pub unsafe fn find_not_null_constraint_name(relid: pg::Oid, col: *const core::ffi::c_char) -> *const core::ffi::c_char {
    #[cfg(not(feature = "pg17"))]
    unsafe {
        let tp = pg::findNotNullConstraint(relid, col);
        if tp.is_null() {
            core::ptr::null()
        } else {
            let con = &*pg::GETSTRUCT::<pg::FormData_pg_constraint>(tp);
            pg::pstrdup(con.conname.data.as_ptr())
        }
    }
    #[cfg(feature = "pg17")]
    {
        let _ = (relid, col);
        core::ptr::null()
    }
}

/// Returns true if `att` is a virtual generated column (PG 18+); false on PG 17.
#[inline]
pub unsafe fn attr_is_virtual(att: *const pg::FormData_pg_attribute) -> bool {
    #[cfg(not(feature = "pg17"))]
    unsafe {
        (*att).attgenerated == b'v' as core::ffi::c_char
    }
    #[cfg(feature = "pg17")]
    {
        let _ = att;
        false
    }
}

/// Sets `copy_minimal_tuple` on a Format 1 `TupleTableSlotOps` across PG 17 and PG 18+.
pub unsafe fn f1_slot_ops_set_mtup(ops: *mut pg::TupleTableSlotOps) {
    unsafe extern "C-unwind" {
        fn sift_rs_f1_slot_mtup(sl: *mut pg::TupleTableSlot, extra: u32) -> pg::MinimalTuple;
    }
    #[cfg(feature = "pg17")]
    unsafe extern "C-unwind" fn wrap_mtup(sl: *mut pg::TupleTableSlot) -> pg::MinimalTuple {
        unsafe { sift_rs_f1_slot_mtup(sl, 0) }
    }
    #[cfg(not(feature = "pg17"))]
    unsafe extern "C-unwind" fn wrap_mtup(sl: *mut pg::TupleTableSlot, extra: pg::Size) -> pg::MinimalTuple {
        unsafe { sift_rs_f1_slot_mtup(sl, extra as u32) }
    }
    unsafe {
        (*ops).copy_minimal_tuple = Some(wrap_mtup);
    }
}

/// Builds the `const` Format 1 `TableAmRoutine` across PG 17, 18, and 19.
pub const fn build_f1_tam_routine(
    slot_callbacks: unsafe extern "C-unwind" fn(pg::Relation) -> *const pg::TupleTableSlotOps,
) -> pg::TableAmRoutine {
    unsafe extern "C-unwind" {
        fn sift_tbl_scan_begin(
            rel: pg::Relation,
            snapshot: pg::Snapshot,
            nkeys: core::ffi::c_int,
            key: *mut pg::ScanKeyData,
            pscan: pg::ParallelTableScanDesc,
            flags: u32,
        ) -> pg::TableScanDesc;
        fn sift_tbl_scan_end(scan: pg::TableScanDesc);
        fn sift_tbl_scan_rescan(
            scan: pg::TableScanDesc,
            key: *mut pg::ScanKeyData,
            set_params: bool,
            allow_strat: bool,
            allow_sync: bool,
            allow_pagemode: bool,
        );
        fn sift_tbl_scan_getnextslot(
            scan: pg::TableScanDesc,
            direction: pg::ScanDirection,
            slot: *mut pg::TupleTableSlot,
        ) -> bool;
        fn sift_tbl_scan_set_tidrange(scan: pg::TableScanDesc, mintid: pg::ItemPointer, maxtid: pg::ItemPointer);
        fn sift_tbl_parallelscan_estimate(rel: pg::Relation) -> pg::Size;
        fn sift_tbl_parallelscan_initialize(rel: pg::Relation, pscan: pg::ParallelTableScanDesc) -> pg::Size;
        fn sift_tbl_parallelscan_reinitialize(rel: pg::Relation, pscan: pg::ParallelTableScanDesc);
        fn sift_rs_f1_index_fetch_begin(rel: pg::Relation) -> *mut pg::IndexFetchTableData;
        fn sift_tbl_index_fetch_reset(data: *mut pg::IndexFetchTableData);
        fn sift_tbl_index_fetch_end(data: *mut pg::IndexFetchTableData);
        fn sift_tbl_index_fetch_tuple(
            scan: *mut pg::IndexFetchTableData,
            tid: pg::ItemPointer,
            snapshot: pg::Snapshot,
            slot: *mut pg::TupleTableSlot,
            call_again: *mut bool,
            all_dead: *mut bool,
        ) -> bool;
        fn sift_tbl_tuple_fetch_row_version(
            rel: pg::Relation,
            tid: pg::ItemPointer,
            snapshot: pg::Snapshot,
            slot: *mut pg::TupleTableSlot,
        ) -> bool;
        fn sift_tbl_tuple_tid_valid(scan: pg::TableScanDesc, tid: pg::ItemPointer) -> bool;
        fn sift_tbl_tuple_get_latest_tid(scan: pg::TableScanDesc, tid: pg::ItemPointer);
        fn sift_tbl_tuple_satisfies_snapshot(
            rel: pg::Relation,
            slot: *mut pg::TupleTableSlot,
            snapshot: pg::Snapshot,
        ) -> bool;
        fn sift_tbl_index_delete_tuples(rel: pg::Relation, delstate: *mut pg::TM_IndexDeleteOp) -> pg::TransactionId;
        fn sift_rs_f1_tbl_ins(
            rel: pg::Relation,
            slot: *mut pg::TupleTableSlot,
            cid: pg::CommandId,
            options: core::ffi::c_int,
            bistate: *mut pg::BulkInsertStateData,
        );
        fn sift_rs_f1_tbl_ins_spec(
            rel: pg::Relation,
            slot: *mut pg::TupleTableSlot,
            cid: pg::CommandId,
            options: core::ffi::c_int,
            bistate: *mut pg::BulkInsertStateData,
            spec_token: u32,
        );
        fn sift_tbl_f1_complete_spec_rs(
            rel: pg::Relation,
            slot: *mut pg::TupleTableSlot,
            spec_token: u32,
            succeeded: bool,
        );
        fn sift_rs_f1_tbl_multi_ins(
            rel: pg::Relation,
            slots: *mut *mut pg::TupleTableSlot,
            nslots: core::ffi::c_int,
            cid: pg::CommandId,
            options: core::ffi::c_int,
            bistate: *mut pg::BulkInsertStateData,
        );
        fn sift_tbl_f1_tuple_delete_rs(
            rel: pg::Relation,
            tid: pg::ItemPointer,
            cid: pg::CommandId,
            snapshot: pg::Snapshot,
            crosscheck: pg::Snapshot,
            wait: bool,
            tmfd: *mut pg::TM_FailureData,
            changing_part: bool,
        ) -> pg::TM_Result;
        fn sift_tbl_f1_tuple_update_rs(
            rel: pg::Relation,
            otid: pg::ItemPointer,
            slot: *mut pg::TupleTableSlot,
            cid: pg::CommandId,
            snapshot: pg::Snapshot,
            crosscheck: pg::Snapshot,
            wait: bool,
            tmfd: *mut pg::TM_FailureData,
            lockmode: *mut pg::LockTupleMode,
            update_indexes: *mut pg::TU_UpdateIndexes,
        ) -> pg::TM_Result;
        fn sift_tbl_f1_tuple_lock_rs(
            rel: pg::Relation,
            tid: pg::ItemPointer,
            snapshot: pg::Snapshot,
            slot: *mut pg::TupleTableSlot,
            cid: pg::CommandId,
            mode: pg::LockTupleMode,
            wait_policy: pg::LockWaitPolicy,
            flags: u8,
            tmfd: *mut pg::TM_FailureData,
        ) -> pg::TM_Result;
        fn sift_rs_f1_tbl_finish_bulk(rel: pg::Relation, options: core::ffi::c_int);
        fn sift_rs_f1_tbl_new_loc(
            rel: pg::Relation,
            newrlocator: *const pg::RelFileLocator,
            persistence: core::ffi::c_char,
            freeze_xid: *mut pg::TransactionId,
            minmulti: *mut pg::MultiXactId,
        );
        fn sift_rs_f1_tbl_trunc(rel: pg::Relation);
        fn sift_rs_f1_tbl_copy_data(rel: pg::Relation, newrlocator: *const pg::RelFileLocator);
        fn sift_tbl_relation_copy_for_cluster_rs(
            o: pg::Relation,
            n: pg::Relation,
            oi: pg::Relation,
            ox: pg::TransactionId,
            xc: *mut pg::TransactionId,
            mc: *mut pg::MultiXactId,
            nt: *mut f64,
            tv: *mut f64,
            trd: *mut f64,
        );
        #[cfg(feature = "pg19")]
        fn sift_tbl_relation_vacuum(
            rel: pg::Relation,
            params: *const pg::VacuumParams,
            bstrategy: pg::BufferAccessStrategy,
        );
        #[cfg(not(feature = "pg19"))]
        fn sift_tbl_relation_vacuum(
            rel: pg::Relation,
            params: *mut pg::VacuumParams,
            bstrategy: pg::BufferAccessStrategy,
        );
        fn sift_tbl_scan_analyze_next_block(scan: pg::TableScanDesc, stream: *mut pg::ReadStream) -> bool;
        fn sift_tbl_scan_analyze_next_tuple_rs(
            scan: pg::TableScanDesc,
            lr: *mut f64,
            dr: *mut f64,
            sl: *mut pg::TupleTableSlot,
        ) -> bool;
        fn sift_tbl_index_build_range_scan(
            table_rel: pg::Relation,
            index_rel: pg::Relation,
            index_info: *mut pg::IndexInfo,
            allow_sync: bool,
            anyvisible: bool,
            progress: bool,
            start_blockno: pg::BlockNumber,
            numblocks: pg::BlockNumber,
            callback: pg::IndexBuildCallback,
            callback_state: *mut core::ffi::c_void,
            scan: pg::TableScanDesc,
        ) -> f64;
        fn sift_tbl_index_validate_scan(
            table_rel: pg::Relation,
            index_rel: pg::Relation,
            index_info: *mut pg::IndexInfo,
            snapshot: pg::Snapshot,
            state: *mut pg::ValidateIndexState,
        );
        fn sift_rs_f1_tbl_est_size(
            rel: pg::Relation,
            attr_widths: *mut i32,
            pages: *mut pg::BlockNumber,
            tuples: *mut f64,
            allvisfrac: *mut f64,
        );
        #[cfg(not(feature = "pg17"))]
        fn sift_tbl_scan_bitmap_next_tuple(
            scan: pg::TableScanDesc,
            slot: *mut pg::TupleTableSlot,
            recheck: *mut bool,
            lossy_pages: *mut u64,
            exact_pages: *mut u64,
        ) -> bool;
        fn sift_tbl_scan_sample_next_block(scan: pg::TableScanDesc, scanstate: *mut pg::SampleScanState) -> bool;
        fn sift_tbl_scan_sample_next_tuple(
            scan: pg::TableScanDesc,
            scanstate: *mut pg::SampleScanState,
            slot: *mut pg::TupleTableSlot,
        ) -> bool;
    }

    #[cfg(feature = "pg19")]
    unsafe extern "C-unwind" fn f1_fetch_begin(rel: pg::Relation, _flags: u32) -> *mut pg::IndexFetchTableData {
        unsafe { sift_rs_f1_index_fetch_begin(rel) }
    }
    #[cfg(not(feature = "pg19"))]
    unsafe extern "C-unwind" fn f1_fetch_begin(rel: pg::Relation) -> *mut pg::IndexFetchTableData {
        unsafe { sift_rs_f1_index_fetch_begin(rel) }
    }

    #[cfg(feature = "pg19")]
    unsafe extern "C-unwind" fn f1_delete(
        r: pg::Relation,
        t: pg::ItemPointer,
        c: pg::CommandId,
        opts: u32,
        s: pg::Snapshot,
        cc: pg::Snapshot,
        w: bool,
        f: *mut pg::TM_FailureData,
    ) -> pg::TM_Result {
        unsafe { sift_tbl_f1_tuple_delete_rs(r, t, c, s, cc, w, f, (opts & 1) != 0) }
    }
    #[cfg(not(feature = "pg19"))]
    unsafe extern "C-unwind" fn f1_delete(
        r: pg::Relation,
        t: pg::ItemPointer,
        c: pg::CommandId,
        s: pg::Snapshot,
        cc: pg::Snapshot,
        w: bool,
        f: *mut pg::TM_FailureData,
        cp: bool,
    ) -> pg::TM_Result {
        unsafe { sift_tbl_f1_tuple_delete_rs(r, t, c, s, cc, w, f, cp) }
    }

    #[cfg(feature = "pg19")]
    unsafe extern "C-unwind" fn f1_update(
        r: pg::Relation,
        t: pg::ItemPointer,
        sl: *mut pg::TupleTableSlot,
        c: pg::CommandId,
        _opts: u32,
        s: pg::Snapshot,
        cc: pg::Snapshot,
        w: bool,
        f: *mut pg::TM_FailureData,
        lm: *mut pg::LockTupleMode,
        ui: *mut pg::TU_UpdateIndexes,
    ) -> pg::TM_Result {
        unsafe { sift_tbl_f1_tuple_update_rs(r, t, sl, c, s, cc, w, f, lm, ui) }
    }
    #[cfg(not(feature = "pg19"))]
    unsafe extern "C-unwind" fn f1_update(
        r: pg::Relation,
        t: pg::ItemPointer,
        sl: *mut pg::TupleTableSlot,
        c: pg::CommandId,
        s: pg::Snapshot,
        cc: pg::Snapshot,
        w: bool,
        f: *mut pg::TM_FailureData,
        lm: *mut pg::LockTupleMode,
        ui: *mut pg::TU_UpdateIndexes,
    ) -> pg::TM_Result {
        unsafe { sift_tbl_f1_tuple_update_rs(r, t, sl, c, s, cc, w, f, lm, ui) }
    }

    #[cfg(feature = "pg19")]
    unsafe extern "C-unwind" fn f1_cluster(
        o: pg::Relation,
        n: pg::Relation,
        oi: pg::Relation,
        _us: bool,
        ox: pg::TransactionId,
        _s: pg::Snapshot,
        xc: *mut pg::TransactionId,
        mc: *mut pg::MultiXactId,
        nt: *mut f64,
        tv: *mut f64,
        trd: *mut f64,
    ) {
        unsafe { sift_tbl_relation_copy_for_cluster_rs(o, n, oi, ox, xc, mc, nt, tv, trd) };
    }
    #[cfg(not(feature = "pg19"))]
    unsafe extern "C-unwind" fn f1_cluster(
        o: pg::Relation,
        n: pg::Relation,
        oi: pg::Relation,
        _us: bool,
        ox: pg::TransactionId,
        xc: *mut pg::TransactionId,
        mc: *mut pg::MultiXactId,
        nt: *mut f64,
        tv: *mut f64,
        trd: *mut f64,
    ) {
        unsafe { sift_tbl_relation_copy_for_cluster_rs(o, n, oi, ox, xc, mc, nt, tv, trd) };
    }

    #[cfg(feature = "pg19")]
    unsafe extern "C-unwind" fn f1_ana_tup(
        scan: pg::TableScanDesc,
        lr: *mut f64,
        dr: *mut f64,
        sl: *mut pg::TupleTableSlot,
    ) -> bool {
        unsafe { sift_tbl_scan_analyze_next_tuple_rs(scan, lr, dr, sl) }
    }
    #[cfg(not(feature = "pg19"))]
    unsafe extern "C-unwind" fn f1_ana_tup(
        scan: pg::TableScanDesc,
        _ox: pg::TransactionId,
        lr: *mut f64,
        dr: *mut f64,
        sl: *mut pg::TupleTableSlot,
    ) -> bool {
        unsafe { sift_tbl_scan_analyze_next_tuple_rs(scan, lr, dr, sl) }
    }

    pg::TableAmRoutine {
        type_: pg::NodeTag::T_TableAmRoutine,
        slot_callbacks: Some(slot_callbacks),
        scan_begin: Some(sift_tbl_scan_begin),
        scan_end: Some(sift_tbl_scan_end),
        scan_rescan: Some(sift_tbl_scan_rescan),
        scan_getnextslot: Some(sift_tbl_scan_getnextslot),
        scan_set_tidrange: Some(sift_tbl_scan_set_tidrange),
        scan_getnextslot_tidrange: Some(sift_tbl_scan_getnextslot),
        parallelscan_estimate: Some(sift_tbl_parallelscan_estimate),
        parallelscan_initialize: Some(sift_tbl_parallelscan_initialize),
        parallelscan_reinitialize: Some(sift_tbl_parallelscan_reinitialize),
        index_fetch_begin: Some(f1_fetch_begin),
        index_fetch_reset: Some(sift_tbl_index_fetch_reset),
        index_fetch_end: Some(sift_tbl_index_fetch_end),
        index_fetch_tuple: Some(sift_tbl_index_fetch_tuple),
        tuple_fetch_row_version: Some(sift_tbl_tuple_fetch_row_version),
        tuple_tid_valid: Some(sift_tbl_tuple_tid_valid),
        tuple_get_latest_tid: Some(sift_tbl_tuple_get_latest_tid),
        tuple_satisfies_snapshot: Some(sift_tbl_tuple_satisfies_snapshot),
        index_delete_tuples: Some(sift_tbl_index_delete_tuples),
        tuple_insert: Some(sift_rs_f1_tbl_ins),
        tuple_insert_speculative: Some(sift_rs_f1_tbl_ins_spec),
        tuple_complete_speculative: Some(sift_tbl_f1_complete_spec_rs),
        multi_insert: Some(sift_rs_f1_tbl_multi_ins),
        tuple_delete: Some(f1_delete),
        tuple_update: Some(f1_update),
        tuple_lock: Some(sift_tbl_f1_tuple_lock_rs),
        finish_bulk_insert: Some(sift_rs_f1_tbl_finish_bulk),
        relation_set_new_filelocator: Some(sift_rs_f1_tbl_new_loc),
        relation_nontransactional_truncate: Some(sift_rs_f1_tbl_trunc),
        relation_copy_data: Some(sift_rs_f1_tbl_copy_data),
        relation_copy_for_cluster: Some(f1_cluster),
        relation_vacuum: Some(sift_tbl_relation_vacuum),
        scan_analyze_next_block: Some(sift_tbl_scan_analyze_next_block),
        scan_analyze_next_tuple: Some(f1_ana_tup),
        index_build_range_scan: Some(sift_tbl_index_build_range_scan),
        index_validate_scan: Some(sift_tbl_index_validate_scan),
        relation_size: None,
        relation_needs_toast_table: None,
        relation_toast_am: None,
        relation_fetch_toast_slice: None,
        relation_estimate_size: Some(sift_rs_f1_tbl_est_size),
        #[cfg(feature = "pg17")]
        scan_bitmap_next_block: None,
        #[cfg(feature = "pg17")]
        scan_bitmap_next_tuple: None,
        #[cfg(not(feature = "pg17"))]
        scan_bitmap_next_tuple: Some(sift_tbl_scan_bitmap_next_tuple),
        scan_sample_next_block: Some(sift_tbl_scan_sample_next_block),
        scan_sample_next_tuple: Some(sift_tbl_scan_sample_next_tuple),
    }
}

/// Calls `read_stream_next_block` (PG 18+) or `read_stream_next_buffer` (PG 17) and returns the block number.
pub unsafe fn read_stream_next_block_compat(stream: *mut pg::ReadStream) -> pg::BlockNumber {
    #[cfg(not(feature = "pg17"))]
    unsafe {
        let mut strategy: pg::BufferAccessStrategy = core::ptr::null_mut();
        pg::read_stream_next_block(stream, &mut strategy)
    }
    #[cfg(feature = "pg17")]
    unsafe {
        let buf = pg::read_stream_next_buffer(stream, core::ptr::null_mut());
        if buf == 0 {
            return pg::InvalidBlockNumber;
        }
        let blk = pg::BufferGetBlockNumber(buf);
        pg::ReleaseBuffer(buf);
        blk
    }
}

/// Patches version-varying callbacks on the scope key-store `TableAmRoutine`.
pub unsafe fn patch_values_tam(m: *mut pg::TableAmRoutine) {
    unsafe fn cluster_body(
        o: pg::Relation,
        n: pg::Relation,
        ox: pg::TransactionId,
        xc: *mut pg::TransactionId,
        mc: *mut pg::MultiXactId,
        nt: *mut f64,
        tv: *mut f64,
        trd: *mut f64,
    ) {
        unsafe {
            *nt = 0.0;
            *tv = 0.0;
            *trd = 0.0;
            *xc = ox;
            *mc = pg::GetOldestMultiXactId();
            pg::FlushRelationBuffers(o);
            let src = relation_get_smgr(o);
            let dst = relation_get_smgr(n);
            pg::RelationCopyStorage(src, dst, pg::ForkNumber::MAIN_FORKNUM, (*(*n).rd_rel).relpersistence);
        }
    }

    #[cfg(feature = "pg19")]
    unsafe extern "C-unwind" fn tramp_cluster(
        o: pg::Relation,
        n: pg::Relation,
        _oi: pg::Relation,
        _us: bool,
        ox: pg::TransactionId,
        _s: pg::Snapshot,
        xc: *mut pg::TransactionId,
        mc: *mut pg::MultiXactId,
        nt: *mut f64,
        tv: *mut f64,
        trd: *mut f64,
    ) {
        unsafe { cluster_body(o, n, ox, xc, mc, nt, tv, trd) };
    }
    #[cfg(not(feature = "pg19"))]
    unsafe extern "C-unwind" fn tramp_cluster(
        o: pg::Relation,
        n: pg::Relation,
        _oi: pg::Relation,
        _us: bool,
        ox: pg::TransactionId,
        xc: *mut pg::TransactionId,
        mc: *mut pg::MultiXactId,
        nt: *mut f64,
        tv: *mut f64,
        trd: *mut f64,
    ) {
        unsafe { cluster_body(o, n, ox, xc, mc, nt, tv, trd) };
    }

    #[cfg(feature = "pg19")]
    unsafe extern "C-unwind" fn tramp_vacuum(
        _rel: pg::Relation,
        _params: *const pg::VacuumParams,
        _bstrategy: pg::BufferAccessStrategy,
    ) {
    }

    #[cfg(not(feature = "pg19"))]
    unsafe extern "C-unwind" fn tramp_vacuum(
        _rel: pg::Relation,
        _params: *mut pg::VacuumParams,
        _bstrategy: pg::BufferAccessStrategy,
    ) {
    }

    #[cfg(feature = "pg17")]
    unsafe extern "C-unwind" fn tramp_bitmap_block(
        _scan: pg::TableScanDesc,
        _tbmres: *mut pg::TBMIterateResult,
    ) -> bool {
        false
    }

    #[cfg(feature = "pg17")]
    unsafe extern "C-unwind" fn tramp_bitmap_tuple(
        _scan: pg::TableScanDesc,
        _tbmres: *mut pg::TBMIterateResult,
        _slot: *mut pg::TupleTableSlot,
    ) -> bool {
        false
    }

    #[cfg(not(feature = "pg17"))]
    unsafe extern "C-unwind" fn tramp_bitmap_tuple(
        _scan: pg::TableScanDesc,
        _slot: *mut pg::TupleTableSlot,
        _recheck: *mut bool,
        _lossy: *mut u64,
        _exact: *mut u64,
    ) -> bool {
        false
    }

    unsafe extern "C-unwind" fn tramp_analyze_tuple(
        _scan: pg::TableScanDesc,
        #[cfg(not(feature = "pg19"))] _oldest: pg::TransactionId,
        _live: *mut f64,
        _dead: *mut f64,
        _slot: *mut pg::TupleTableSlot,
    ) -> bool {
        false
    }

    unsafe {
        (*m).relation_copy_for_cluster = Some(tramp_cluster);
        (*m).relation_vacuum = Some(tramp_vacuum);
        (*m).scan_analyze_next_tuple = Some(tramp_analyze_tuple);
        (*m).scan_bitmap_next_tuple = Some(tramp_bitmap_tuple);
        #[cfg(feature = "pg17")]
        {
            (*m).scan_bitmap_next_block = Some(tramp_bitmap_block);
        }
    }
}
