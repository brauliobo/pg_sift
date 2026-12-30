//! Direct `sift-pg-sys` and `sift-pg-base::pg` implementations replacing C leaf wrappers
//! for `sift-pg-f1`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use crate::leaf::reader_vtables::SiftF1ReaderOpsC;
use sift_abi::ffi::{CItemPointerData, CRelFileLocator, CSiftColDef, CSiftConnStamp, CSiftTomb};
use sift_abi::handles::{
    BoolExpr, BoundKey, Const, Expr, FromExpr, IndexPath, OrderCtx, Path, ScanKeyData,
    SiftAggBatch, SiftAggGranCounts, SiftBound, SiftCDict, SiftCPaggSpec, SiftCTest, SiftColBatch,
    SiftColFill, SiftColPred, SiftColRel, SiftColSample, SiftColSchema, SiftColSegment,
    SiftColUnit, SiftColValue, SiftConnKeySet, SiftDirSnapshot, SiftF1ReaderOps, SiftF1Rel,
    SiftF1Src, SiftF1TypeTest, SiftIxScan, SiftMergePolicy, SiftScopeStale, SiftSegEntry,
    SiftSrcLayout, SiftSrcLeaf, SiftSrcPrune, SiftSrcStats, SiftSrcUnit, SiftSrcVec, SiftSrcZone,
    SiftSrcZoneTests, SiftTidBridge, SiftTombEach, SiftTombWalk, TIDBitmap, Tuplestorestate,
};
use sift_abi::{
    HostCallInfo, HostF1Log, HostIndexOptInfo, HostMemCtx, HostPlannerInfo, HostRel,
    HostRelOptInfo, HostSlot, HostSnap, PgBitmapset, PgExecutorState, PgList, PgNode, PgTupleDesc,
    SiftErrBuf, SiftStatus,
};
use sift_host::SiftError;
use sift_pg_base::pg::{ast, buf, externs as pg_externs, server as pg_server};
use sift_pg_base::sys as pg_sys;

pub(crate) mod raw_direct {
    use super::*;
    sift_pg_base::pg_try_eb_pair_fns! {
        pub(crate) predicate_lock_relation(heap: *mut HostRel, snapshot: *mut HostSnap) -> ((), ()) => pg_server::PredicateLockRelation(heap, snapshot);
        pub(crate) try_index_open(indexoid: u64, num: i64) -> (*mut HostRel, ptr::null_mut()) => pg_server::try_index_open(indexoid as u32, num as c_int);
        pub(crate) try_relation_open(oindex: u64, num: i64) -> (*mut HostRel, ptr::null_mut()) => pg_externs::try_relation_open(oindex as u32, num as c_int);
        pub(crate) memory_context_strdup(cx: *mut HostMemCtx, qc: *mut c_char) -> (*mut c_char, ptr::null_mut()) => pg_externs::MemoryContextStrdup(cx, qc);
        pub(crate) maint_release_buffer(vmbuf: i64) -> ((), ()) => { if (vmbuf as c_int) != 0 { pg_externs::ReleaseBuffer(vmbuf as c_int); } };
        pub(crate) list_free_deep(trigs: *mut PgList) -> ((), ()) => pg_externs::list_free_deep(trigs.cast());
        pub(crate) slot_drop(slot: *mut HostSlot) -> ((), ()) => pg_server::ExecDropSingleTupleTableSlot(slot);
        pub(crate) snapshot_slot_drop(slot: *mut HostSlot, tmp_snap: *mut HostSnap) -> ((), ()) => { pg_server::ExecDropSingleTupleTableSlot(slot); pg_externs::UnregisterSnapshot(tmp_snap); };
        pub(crate) table_open(relid: u64) -> (*mut HostRel, ptr::null_mut()) => pg_server::table_open(relid as u32, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw());
        pub(crate) index_open(pred_index: u64) -> (*mut HostRel, ptr::null_mut()) => pg_server::index_open(pred_index as u32, sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw());
        pub(crate) index_get_relation(indexoid: u64, flag: bool) -> (u64, 0) => pg_externs::IndexGetRelation(indexoid as u32, flag) as u64;
        pub(crate) relation_close(rel: *mut HostRel) -> ((), ()) => pg_externs::RelationClose(rel);
        pub(crate) ctest_make(def: *const CSiftColDef, dict: *mut SiftCDict, ptr: *const SiftColPred, ptr2: *mut SiftCTest) -> ((), ()) => crate::core::ctest::sift_ctest_make(def.cast(), dict.cast(), ptr.cast(), ptr2.cast());
        pub(crate) f1_src_filter_key(ptr: *mut SiftF1Src, ptr2: *const SiftF1TypeTest, bits: *mut u64) -> (u64, 0) => u64::from(crate::engine::pg::src_jsonb::sift_f1_src_filter_key(ptr.cast(), ptr2.cast(), bits));
        pub(crate) f1_src_filter_types(ptr: *mut SiftF1Src, ptr2: *const SiftSrcLeaf, types: u64, bits: *mut u64) -> (u64, 0) => u64::from(crate::engine::pg::src_docs::sift_f1_src_filter_types(ptr.cast(), ptr2.cast(), types as u32, bits));
        pub(crate) f1_src_put_f8_int(ptr: *mut SiftF1Src, num: i64, num2: i64, value: f64) -> ((), ()) => crate::engine::pg::src_docs::sift_f1_src_put_f8_int(ptr.cast(), num as c_int, num2 as c_int, value);
        pub(crate) f1_att_leaf(lay: *const SiftSrcLayout, col: i64) -> (*mut SiftSrcLeaf, ptr::null_mut()) => crate::store_run::sift_f1_att_leaf(lay.cast(), col as c_int).cast::<sift_abi::handles::SiftSrcLeaf>().cast_mut();
        pub(crate) col_choices_say(ptr: *mut HostRel) -> ((), ()) => crate::build::pg::choices_par::sift_col_choices_say(ptr::null_mut(), ptr, crate::build::SIFT_CHOICE_CAP, false);
        pub(crate) col_pagg_hash(ptr: *mut HostRel) -> (u64, 0) => u64::from(crate::root::rel::sift_col_pagg_hash(ptr));
        pub(crate) col_log(src: *mut HostRel) -> (*mut HostF1Log, ptr::null_mut()) => crate::root::tomblog::sift_col_log(src).cast();
        pub(crate) cdict_match(ptr: *mut SiftCDict, op: i64, c_val: *const SiftColValue, lut: *mut u64) -> ((), ()) => { sift_pg_table::col::dict_order::sift_cdict_match(ptr.cast(), op as c_int, c_val.cast(), 1, lut); };
        pub(crate) cgord_str_order(ptr: *const c_char, alen: u64, ptr2: *const c_char, blen: u64, collid: u64) -> (u64, 0) => sift_pg_table::col::gorder::meta::sift_cgord_str_order(ptr, alen as u32, ptr2, blen as u32, collid as u32) as i64 as u64;
        pub(crate) cseg_decode_unit_leaves(seg: *mut sift_pg_col::host::types::SiftColSegmentC, value: u64, want: *const bool, ptr: *mut SiftColBatch) -> ((), ()) => crate::leaf::segment_exports::sift_cseg_decode_unit_leaves(seg.cast(), value as u32, want, ptr.cast());
        pub(crate) dir_part_replace(ptr: *mut u64, num: i64, ptr2: *mut SiftSegEntry, num2: i64, ptr3: *mut c_void) -> ((), ()) => crate::core::dirpart::sift_dir_part_replace(ptr, num as c_int, ptr2.cast(), num2 as c_int, ptr3.cast());
        pub(crate) dir_alloc(ansegs: i64) -> (*mut SiftDirSnapshot, ptr::null_mut()) => crate::store::directory_exports::sift_dir_alloc(ansegs as c_int).cast();
        pub(crate) tomb_sync_all(ptr: *mut HostRel, log: *mut HostF1Log) -> ((), ()) => crate::tomb::entry::sift_tomb_sync_all(ptr, log.cast());
        pub(crate) tomb_walk_begin(ptr: *mut SiftTombWalk, log: *mut HostF1Log) -> ((), ()) => crate::tomb::entry::sift_tomb_walk_begin(ptr.cast(), log.cast());
        pub(crate) tomb_walk_next(ptr: *mut SiftTombWalk) -> (*mut CSiftTomb, ptr::null_mut()) => crate::tomb::entry::sift_tomb_walk_next(ptr.cast()).cast();
        pub(crate) tomb_each_begin(ptr: *mut SiftTombEach, log: *mut HostF1Log) -> ((), ()) => crate::tomb::entry::sift_tomb_each_begin(ptr.cast(), log.cast(), crate::pg::mcxt_current());
        pub(crate) lock_relation_oid(value: u64, num: i64) -> ((), ()) => pg_externs::LockRelationOid(value as u32, num as c_int);
        pub(crate) scope_journals_validate() -> ((), ()) => sift_pg_col::scope::tramps::sift_scope_journals_validate();
        pub(crate) scope_stale_begin(ptr: *mut HostRel, cx: *mut HostMemCtx) -> (*mut SiftScopeStale, ptr::null_mut()) => sift_pg_col::scope::tramps::sift_scope_stale_begin(ptr, cx);
        pub(crate) scope_stale(ptr: *mut SiftScopeStale, seg: *mut SiftColSegment) -> (u64, 0) => u64::from(sift_pg_col::scope::tramps::sift_scope_stale(ptr, seg.cast()));
        pub(crate) scope_floor_stale(st_p: *mut SiftScopeStale) -> (u64, 0) => u64::from(sift_pg_col::scope::tramps::sift_scope_floor_stale(st_p));
        pub(crate) scope_stale_end(scope: *mut SiftScopeStale) -> ((), ()) => sift_pg_col::scope::tramps::sift_scope_stale_end(scope);
        pub(crate) col_index_ref(ptr: *mut HostRel) -> (*mut c_char, ptr::null_mut()) => crate::build::pg::choices_par::sift_col_index_ref(ptr).cast_mut();
        pub(crate) col_final_name(ptr: *mut HostRel) -> (*mut c_char, ptr::null_mut()) => crate::build::pg::choices_par::sift_col_final_name(ptr).cast_mut();
        pub(crate) cseg_mirror_for(seg: *mut SiftColSegment, nlist: i64) -> ((*mut c_void, u64), (ptr::null_mut(), 0)) => { let mut len = 0u32; (crate::seg::verify::sift_cseg_mirror_for(seg.cast(), nlist as u32, &mut len).cast_mut(), u64::from(len)) };
        pub(crate) col_ric_origin(ptr: *mut HostRel) -> (u64, 0) => u64::from(sift_pg_col::track::swap::sift_col_ric_origin(ptr));
        pub(crate) colk_slice_bounds(ctx: *const OrderCtx, seg: *const SiftColSegment, nseg: i64) -> ((*mut BoundKey, u64), (ptr::null_mut(), 0)) => { let mut n = 0u64; (crate::store::eng::sift_colk_slice_bounds(ctx.cast(), seg.cast(), nseg as c_int, &mut n).cast(), n) };
        pub(crate) ixscan_init(ix: *mut SiftIxScan, rel: *mut HostRel, idx: *mut HostRel, snap: *mut HostSnap, num: i64, atts: *const i16, natts: i64) -> ((), ()) => sift_pg_col::am::tramps::sift_ixscan_init(ix.cast(), rel, idx, snap, num as c_int, atts.cast_mut(), natts as c_int);
        pub(crate) ixscan_rescan(ix: *mut SiftIxScan, ptr: *mut ScanKeyData) -> ((), ()) => sift_pg_col::am::tramps::sift_ixscan_rescan(ix.cast(), ptr);
        pub(crate) ixscan_end(ix: *mut SiftIxScan) -> ((), ()) => sift_pg_col::am::connection_api::sift_ixscan_end(ix.cast());
        pub(crate) col_row_key_unique(parent: *mut HostRel, key: i64) -> (u64, 0) => u64::from(crate::root::rowkey::sift_col_row_key_unique(parent, key as i16));
        pub(crate) conn_keyset_has_one(fc: *mut SiftConnKeySet, num: i64) -> (u64, 0) => u64::from(crate::conn::keys_probe::sift_conn_keyset_has_one(fc, num));
        pub(crate) reader_open(ptr: *const SiftF1ReaderOps, heap: *mut HostRel, ptr2: *mut HostRel, snap: *mut HostSnap, cx: *mut HostMemCtx, view: *const c_void) -> (*mut c_void, ptr::null_mut()) => ((*ptr.cast::<SiftF1ReaderOpsC>()).open)(heap, ptr2, snap, cx, view);
        pub(crate) reader_zone(ptr: *const SiftF1ReaderOps, src: *mut u8, unit: *const SiftSrcUnit, leaf: i64, ptr2: *mut SiftSrcZone) -> ((), ()) => { if let Some(f) = (*ptr.cast::<SiftF1ReaderOpsC>()).zone { f(src.cast(), unit.cast(), leaf as c_int, ptr2.cast()); } };
        pub(crate) reader_read(ptr: *const SiftF1ReaderOps, src: *mut u8, unit: *const SiftSrcUnit, leaf: i64, vec: *mut SiftSrcVec) -> ((), ()) => ((*ptr.cast::<SiftF1ReaderOpsC>()).read)(src.cast(), unit.cast(), leaf as c_int, vec.cast());
        pub(crate) keymap_hold(km: *mut sift_pg_base::abi::engine::CSiftKeyMap) -> ((), ()) => crate::host::sift_keymap_hold(km);
        pub(crate) keymap_release(km: *mut sift_pg_base::abi::engine::CSiftKeyMap) -> ((), ()) => crate::host::sift_keymap_release(km);
        pub(crate) col_log_header(flag: bool, ptr: *mut HostRel) -> (*mut HostF1Log, ptr::null_mut()) => if flag { crate::root::tomblog::sift_col_log_header(ptr).cast() } else { crate::root::tomblog::sift_col_log(ptr).cast() };
        pub(crate) tomb_walk_next_rec(ws: *mut SiftTombWalk, ptr: *mut CSiftTomb) -> ((*mut CSiftTomb, u64), (ptr::null_mut(), 0)) => { let mut n = 0u32; let e = crate::tomb::entry::sift_tomb_walk_next_rec(ws.cast(), ptr.cast(), &mut n); (e.cast(), u64::from(n)) };
        pub(crate) tomb_walk_end(ptr: *const SiftTombWalk) -> ((), ()) => crate::tomb::iter::sift_tomb_walk_end(ptr.cast::<crate::tomb::abi::CSiftTombWalk>().cast_mut());
        pub(crate) tomb_each_next(ptr: *mut SiftTombEach) -> ((*const CSiftTomb, u64), (ptr::null(), 0)) => { let mut n = 0u32; let a = crate::tomb::entry::sift_tomb_each_next(ptr.cast(), &mut n); (a.cast(), u64::from(n)) };
        pub(crate) tomb_each_end(ptr: *const SiftTombEach) -> ((), ()) => crate::tomb::iter::sift_tomb_each_end(ptr.cast::<crate::tomb::abi::CSiftTombEach>().cast_mut());
        pub(crate) tomb_find_seg(snap: *mut sift_pg_base::abi::engine::CSiftDirSnapshot, ptr: *mut HostRel) -> (u64, 0) => if !crate::tomb::runtime::sift_tomb_find_seg(snap.cast()).is_null() { crate::tomb::page_access::sift_tomb_entries(ptr, snap) } else { 0 };
        pub(crate) tomb_set_format(ptr: *mut HostRel, fmt: u64) -> ((), ()) => { crate::tomb::page_access::sift_tomb_set_format(ptr, fmt as u8); pg_externs::CacheInvalidateRelcache(ptr); };
        pub(crate) col_stmt_cid() -> (u64, 0) => u64::from(crate::root::am::sift_col_stmt_cid());
        pub(crate) maint_orphan_sweep(ptr: *mut HostRel) -> (u64, 0) => crate::store::entry::sift_maint_orphan_sweep(ptr) as u64;
        pub(crate) maint_shrink_target(ptr: *mut HostRel) -> ((u64, i64), (0, 0)) => { let mut num = 0i64; (u64::from(crate::store::entry::sift_maint_shrink_target(ptr, &mut num)), num) };
        pub(crate) maintenance_busy(ptr: *mut HostRel) -> (u64, 0) => u64::from(sift_pg_bm25::planner_maintenance::exports_plan::sift_maintenance_busy(ptr));
        pub(crate) recycle(ptr: *mut HostRel) -> (u64, 0) => crate::store::entry::sift_recycle(ptr) as i64 as u64;
        pub(crate) colk_segment_bound(seg: *mut SiftColSegment, hi: bool, ptr: *mut SiftBound) -> (u64, 0) => u64::from(crate::store::eng::sift_colk_segment_bound(seg, hi, ptr.cast()));
        pub(crate) colk_aim_rows(ptr: *mut HostRel) -> (u64, 0) => u64::from(crate::store::eng::sift_colk_aim_rows(ptr));
        pub(crate) colk_heap_sbs(idx: *mut HostRel) -> (u64, 0) => crate::store::eng::sift_colk_heap_sbs(idx);
        pub(crate) scope_report(ptr: *mut HostRel, ptr2: *mut SiftColRel, num: i64, value: u64, value2: u64, value3: u64, value4: u64) -> ((), ()) => crate::build::pg::ops::sift_scope_report(ptr, ptr2.cast(), num as c_int, value, value2, value3, value4);
        pub(crate) cschema_same_leaves(ptr: *const SiftColSchema, ptr2: *const SiftColSchema, idx: *mut HostRel) -> (u64, 0) => u64::from(sift_pg_table::col_am::rel::sift_cschema_same_leaves(ptr.cast(), ptr2.cast(), pg_sys::pg_relation_desc(idx.cast()).cast()));
        pub(crate) colp_merge(ptr: *mut HostRel, ptr2: *mut SiftSegEntry, num: i64, num2: i64, num3: i64, flag: bool) -> (u64, 0) => u64::from(crate::build::pg::par_build::sift_colp_merge(ptr, ptr2.cast(), num as c_int, num2 as c_int, num3 as c_int, pg_externs::GetCurrentTimestamp(), flag));
        pub(crate) col_index_defs(ptr: *mut HostRel) -> ((u64, i64, i64, *mut CSiftColDef, *mut PgTupleDesc), (0, 0, 0, ptr::null_mut(), ptr::null_mut())) => { let m = *sift_pg_col::am::index_api::sift_col_index_defs(ptr); (u64::from(m.heapoid), i64::from(m.natts), i64::from(m.ncols), m.cols.cast(), pg_sys::pg_relation_desc(ptr.cast()).cast()) };
        pub(crate) f1_rel_close(flag: bool, ptr: *const c_void, relid: u64, is_table: bool) -> ((u64, *mut SiftF1Rel), (0, ptr::null_mut())) => { if flag { crate::store::eng::sift_f1_rel_close(ptr.cast()); } else { *ptr.cast::<crate::abi::ws::SiftF1RelC>().cast_mut() = crate::store::eng::sift_f1_rel_open(relid as u32, is_table); } (0, ptr.cast::<sift_abi::handles::SiftF1Rel>().cast_mut()) };
        pub(crate) lane_lock_tail(ptr: *mut HostRel, seg_gen: u64, tails: *const u32) -> ((u64, i64), (0, 0)) => { let mut lane = 0 as c_int; let buf = crate::lane::write::sift_lane_lock_tail(ptr, seg_gen, tails, sift_pg_base::abi::consts::SIFT_LANES as c_int, &mut lane); (i64::from(buf) as u64, i64::from(lane)) };
        pub(crate) register_snapshot(snapshot: *mut HostSnap) -> (*mut HostSnap, ptr::null_mut()) => sift_pg_agg_exec::abi::pg_sys::RegisterSnapshot(snapshot);
        pub(crate) scope_take(ptr: *mut HostRel, num: i64, snap: *mut HostSnap, stamp0: *mut CSiftConnStamp) -> (u64, 0) => i64::from(sift_pg_col::scope::tramps::sift_scope_take(ptr, num as c_int, snap, stamp0.cast())) as u64;
        pub(crate) col_suggest_spec(heap: *mut HostRel, hatt: i64, ptr: *mut c_char, num: i64, ncols: *mut i32, ngroups: *mut i32, sample: *const SiftColSample) -> (*mut c_char, ptr::null_mut()) => sift_pg_col::names::sift_col_suggest_spec(heap, hatt as i16, ptr, num as c_int, ncols, ngroups, sample.cast());
    }
}

sift_pg_base::pg_plain_fns! {
    pub(crate) shrink_block_name(sb_blk: i64) -> *mut c_char => sift_pg_core::sys::crt::misc::sift_shrink_block_name(sb_blk as u32).cast_mut();
    pub(crate) reltuples(rel: *const HostRel) -> f64 => pg_sys::pg_pg_class_tuples(pg_sys::pg_relation_class(rel.cast())) as f64;
    pub(crate) reader_attname(desc: *const PgTupleDesc, attno: i64) -> *mut c_char => pg_sys::pg_tupdesc_full_attr(desc.cast(), (attno - 1) as usize).byte_add(pg_sys::pg_layout().att_name).cast::<c_char>().cast_mut();
    pub(crate) a_inval_counter() -> u64 => pg_externs::SharedInvalidMessageCounter;
    pub(crate) es_snapshot(estate: *mut PgExecutorState) -> (*mut HostMemCtx, *mut HostSnap) => (pg_sys::pg_estate_query_cxt(estate.cast()), pg_sys::pg_estate_snapshot(estate.cast()).cast());
    pub(crate) constvalue(c_ptr: *const Const) -> u64 => pg_sys::pg_const_value(c_ptr.cast()) as u64;
    pub(crate) varattno(ptr: *mut c_void) -> u64 => sift_pg_base::pg::ast::var_info(ptr.cast()).map_or(0, |v| i64::from(v.varattno) as u64);
    pub(crate) get_memory_chunk_context(ptr: *const c_void) -> *mut HostMemCtx => pg_externs::sift_r3_host_mcxt_chunk_ctx(ptr.cast::<u8>().cast_mut());
    pub(crate) reader_xmin(src: *mut HostSnap) -> (u64, i64) => (pg_sys::pg_snap_xmin(src.cast()) as u64, src.byte_add(pg_sys::pg_layout().snap_type).cast::<i32>().read() as i64);
    pub(crate) reltablespace(ptr: *const HostRel) -> u64 => pg_sys::pg_pg_class_tablespace(pg_sys::pg_relation_class(ptr.cast())) as u64;
    pub(crate) relation_needs_wal(ptr: *const HostRel) -> u64 => u64::from(pg_sys::pg_pg_class_persistence(pg_sys::pg_relation_class(ptr.cast())) == b'p');
    pub(crate) relation_uses_local_buffers(ptr: *const HostRel) -> u64 => u64::from(pg_sys::pg_pg_class_persistence(pg_sys::pg_relation_class(ptr.cast())) == b't');
    pub(crate) page_get_lsn(page: *const c_char) -> u64 => buf::page_lsn(page.cast());
    pub(crate) is_orclause(ptr: *const c_void) -> u64 => { let l = pg_sys::pg_layout(); u64::from(sift_pg_base::pg::ast::node_tag(ptr.cast()) == l.t_boolexpr && pg_sys::pg_bool_op(ptr.cast()) == l.or_expr) };
    pub(crate) args(ptr: *const BoolExpr) -> *mut PgList => pg_sys::pg_bool_args(ptr.cast()).cast();
    pub(crate) pseudoconstant(ptr: *mut c_void) -> (*mut Expr, *mut PgBitmapset, bool) => { let ri = ptr.cast::<pg_sys::RestrictInfo>(); (pg_sys::pg_rinfo_clause(ri).cast(), pg_sys::pg_rinfo_required_relids(ri).cast(), pg_sys::pg_rinfo_pseudoconstant(ri)) };
    pub(crate) resname(te0: *const PgNode) -> (*mut Expr, *mut c_char) => { let te = te0.cast::<pg_sys::TargetEntry>(); (pg_sys::pg_tle_expr(te).cast(), pg_sys::pg_tle_resname(te).cast()) };
    pub(crate) bms_is_member(num: i32, sc: *mut PgBitmapset) -> bool => pg_externs::bms_is_member(num, sc);
    pub(crate) bms_is_empty(ptr: *mut c_void) -> bool => ast::bms_is_empty(ptr.cast());
    #[cfg(feature = "testing")]
    pub(crate) scan_get_current_statement_start_timestamp() -> (i64, *mut HostMemCtx, u64) => { let top = pg_externs::TopMemoryContext; (pg_externs::GetCurrentStatementStartTimestamp(), top, pg_externs::MemoryContextMemAllocated(top, true) as u64) };
    pub(crate) attname(ptr: *mut HostRel, attno: i64) -> *mut c_char => reader_attname(pg_sys::pg_relation_desc(ptr.cast()).cast(), attno);
    pub(crate) atttypid(ptr: *mut HostRel, attno: i64) -> u64 => pg_sys::pg_att_type(pg_sys::pg_tupdesc_full_attr(pg_sys::pg_relation_desc(ptr.cast()), (attno - 1) as usize)) as u64;
    pub(crate) xmin(snap: *mut HostSnap) -> u64 => pg_sys::pg_snap_xmin(snap.cast()) as u64;
    pub(crate) pg_prng_uint64_range(state: *mut c_void, lo: u64, hi: u64) -> u64 => pg_externs::pg_prng_uint64_range(state.cast(), lo, hi);
    pub(crate) recovery_in_progress() -> u64 => u64::from(pg_externs::RecoveryInProgress());
    pub(crate) relam(rel: *mut HostRel) -> u64 => u64::from(pg_sys::pg_pg_class_am(pg_sys::pg_relation_class(rel.cast())) == 2);
    pub(crate) relpersistence(ptr: *mut HostRel) -> u64 => relation_uses_local_buffers(ptr);
    pub(crate) indisvalid(ptr: *mut HostRel) -> u64 => u64::from(pg_sys::pg_pg_index_isvalid(pg_sys::pg_relation_index(ptr.cast())));
    pub(crate) transaction_id_is_current_transaction_id(xid: u64) -> u64 => u64::from(pg_externs::TransactionIdIsCurrentTransactionId(xid as u32));
    pub(crate) get_top_transaction_id_if_any() -> u64 => pg_externs::GetTopTransactionIdIfAny() as u64;
    pub(crate) get_current_statement_start_timestamp() -> u64 => pg_externs::GetCurrentStatementStartTimestamp() as u64;
    pub(crate) isnull(ptr: *mut HostCallInfo) -> () => pg_sys::pg_set_fcinfo_isnull(ptr.cast(), true);
    pub(crate) col_unit_bridge_may(unit: *const SiftColUnit, bridge: *const SiftTidBridge) -> u64 => u64::from(crate::scan::filter::sift_col_unit_bridge_may(unit.cast(), bridge));
    pub(crate) merge_same_tier(pol: *const SiftMergePolicy, ptr: *const SiftSegEntry, num: i64) -> u64 => u64::from(crate::bm25::merge::sift_merge_same_tier(pol.cast(), ptr.cast(), num as c_int));
    pub(crate) cseg_dir_units(plain: *mut SiftDirSnapshot) -> u64 => crate::seg::core_exports::sift_cseg_dir_units(plain);
    pub(crate) datum_get_int16(ty: u64, datum: u64) -> u64 => match ty as u32 { sift_abi::pg::INT2OID => i64::from(datum as i16) as u64, sift_abi::pg::INT4OID => i64::from(datum as i32) as u64, _ => datum };
}

sift_pg_base::pg_try_res_fns! {
    pub(crate) clauselist_selectivity(root: *mut HostPlannerInfo, clauses: *mut PgList, relid: u32) -> f64 => pg_server::clauselist_selectivity(root, clauses, relid as c_int, 0, ptr::null_mut());
    pub(crate) contain_volatile_functions(clause: *mut PgNode) -> bool => pg_server::contain_volatile_functions(clause);
    pub(crate) contain_vars_of_level(ptr: *mut PgNode) -> bool => pg_externs::contain_vars_of_level(ptr.cast(), 0);
    pub(crate) scan_equal(rom: *const c_void, path: *const c_void) -> bool => pg_server::equal(rom.cast(), path.cast());
    pub(crate) expr_type(clause: *mut PgNode) -> u32 => pg_server::exprType(clause);
    pub(crate) get_element_type(rtd: u32) -> u32 => pg_externs::get_element_type(rtd);
    pub(crate) get_opclass_family(ropc: u32) -> u32 => pg_externs::get_opclass_family(ropc);
    pub(crate) get_op_opfamily_strategy(opno: u32, ropf: u32) -> u32 => pg_externs::get_op_opfamily_strategy(opno, ropf) as u32;
    pub(crate) bms_union(ptr2: *mut PgBitmapset, ptr3: *mut PgBitmapset) -> *mut PgBitmapset => pg_externs::bms_union(ptr2.cast(), ptr3.cast()).cast();
    pub(crate) scan_lappend(stored: *mut PgList, ptr2: *mut c_void) -> *mut PgList => pg_server::lappend(stored, ptr2);
    pub(crate) list_concat(rhq: *mut PgList, rsq: *mut PgList) -> *mut PgList => pg_server::list_concat(rhq, rsq);
    pub(crate) list_make1(ptr2: *mut c_void) -> *mut PgList => pg_server::lappend(ptr::null_mut(), ptr2);
    pub(crate) list_delete_nth_cell(ptr2: *mut PgList, num: i32) -> *mut PgList => pg_externs::list_delete_nth_cell(ptr2.cast(), num).cast();
    pub(crate) lappend_oid(lst: *mut PgList, value: u32) -> *mut PgList => pg_server::lappend_oid(lst, value);
    pub(crate) add_path(rel: *mut HostRel, ptr: *mut Path) -> () => pg_server::add_path(rel.cast(), ptr);
    pub(crate) progress_increment(param: i32, delta: i64) -> () => pg_externs::pgstat_progress_parallel_incr_param(param, delta);
    pub(crate) progress_update(param: i32, value: i64) -> () => pg_externs::pgstat_progress_update_param(param, value);
    pub(crate) scan_free_executor_state(estate: *mut PgExecutorState) -> () => pg_externs::FreeExecutorState(estate);
    pub(crate) cstring_to_text_with_len(ptr: *const c_char, len: u64) -> u64 => pg_server::cstring_to_text_with_len(ptr, len as c_int) as u64;
    pub(crate) equal(path: *const PgList, lpath: *const c_void) -> u64 => { let len = pg_sys::pg_list_len(path.cast()) as c_int; u64::from(pg_server::equal(pg_server::list_copy_head(path.cast_mut(), len - 1).cast(), lpath.cast())) };
    pub(crate) get_typlenbyval(typid: u64, typlen: *mut i16, typbyval: *mut bool) -> () => pg_server::get_typlenbyval(typid as u32, typlen, typbyval);
    pub(crate) index_get_relation(indexoid: u64, flag: bool) -> u64 => pg_externs::IndexGetRelation(indexoid as u32, flag) as u64;
    pub(crate) relation_close(rel: *mut HostRel) -> () => pg_externs::RelationClose(rel);
    pub(crate) col_att_expr(ptr: *mut HostRel, attno: i64) -> *mut PgNode => sift_pg_col::am::index_api::sift_col_att_expr(ptr, attno as c_int);
    pub(crate) col_maint_tick(indexoid: u64, dirty_rows: i64) -> () => crate::store::eng_tbl::sift_col_maint_tick(indexoid as u32, dirty_rows);
    pub(crate) srczone_preds(zones: *mut SiftSrcZoneTests, mcxt: *mut HostMemCtx, prune: *const SiftSrcPrune, nprune: i64, preds: *mut SiftColPred) -> u64 => crate::core::src_zone::sift_srczone_preds(zones.cast(), mcxt, ptr::null(), ptr::null(), prune.cast(), nprune as c_int, preds.cast()) as i64 as u64;
    pub(crate) col_unit_split(cs: *mut crate::abi::src::SiftColSourceC, unit: *const SiftColUnit) -> () => crate::scan::source::ops::sift_col_unit_split(cs, unit.cast());
    pub(crate) col_unit_net_rows(unit: *const SiftColUnit) -> u64 => crate::store::eng::sift_col_unit_net_rows(unit.cast()) as i64 as u64;
    pub(crate) f1_found_leaf(rel: *mut HostRel, lay: *const SiftSrcLayout, attno: i64) -> *mut SiftSrcLeaf => crate::conn::pg::walk::sift_f1_found_leaf(rel, lay.cast(), attno as c_int).cast::<SiftSrcLeaf>().cast_mut();
    pub(crate) f1_src_bridge_unit(ptr: *mut SiftF1Src) -> u64 => u64::from(crate::store::eng_tbl::sift_f1_src_bridge_unit(ptr.cast()));
    pub(crate) f1_src_text_pass(ptr: *mut SiftF1Src) -> u64 => u64::from(crate::engine::pg::src_jsonb::sift_f1_src_text_pass(ptr.cast()));
    pub(crate) f1_src_read_types(ptr: *mut SiftF1Src, num: i64) -> () => crate::engine::pg::src_docs::sift_f1_src_read_types(ptr.cast(), num as c_int);
    pub(crate) f1_src_read_presence(ptr: *mut SiftF1Src, num: i64) -> () => crate::engine::pg::src_jsonb::sift_f1_src_read_presence(ptr.cast(), num as c_int);
    pub(crate) f1_src_put_num_match(ptr: *mut SiftF1Src, num: i64, value: u64, num2: i64) -> () => crate::engine::pg::src_docs::sift_f1_src_put_num_match(ptr.cast(), num as c_int, value as u32, num2 as c_int);
    pub(crate) f1_src_fill_docs(ptr: *mut SiftF1Src, ptr2: *const SiftAggBatch) -> () => crate::engine::pg::src_docs::sift_f1_src_fill_docs(ptr.cast(), ptr2.cast());
    pub(crate) f1_src_tid_narrow(ptr: *mut SiftF1Src, ptr2: *mut SiftAggBatch) -> u64 => u64::from(crate::engine::pg::src_jsonb::sift_f1_src_tid_narrow(ptr.cast(), ptr2.cast()));
    pub(crate) f1_src_bridge_begin(ptr: *mut SiftF1Src, bridge: *const SiftTidBridge) -> () => crate::store::eng_tbl::sift_f1_src_bridge_begin(ptr.cast(), bridge.cast_mut());
    pub(crate) parallel_quals(ptr: *mut HostRel, keys: *const ScanKeyData, nkeys: i64) -> *mut PgList => sift_pg_col::fold_driver::sift_srcfold_scankey_quals(ptr, keys.cast_mut(), nkeys as c_int);
    pub(crate) col_log_create(ptr: *mut HostRel) -> () => crate::root::tomblog::sift_col_log_create(ptr);
    pub(crate) col_track_index_live(indexoid: u64) -> u64 => u64::from(sift_pg_col::am::connection_api::sift_col_track_index_live(indexoid as u32));
    pub(crate) col_track_old_keys(ptr: *mut HostRel, heap: *mut HostRel, old_rel: *mut HostRel, old_rows: *mut Tuplestorestate, tombstone: bool) -> () => crate::root::rowkey::sift_col_track_old_keys(ptr, heap, old_rel, old_rows, tombstone);
    pub(crate) ktab_spec(schema: *const SiftColSchema, spec: *mut SiftCPaggSpec) -> () => sift_pg_table::col::ktab::sift_ktab_spec(schema.cast(), spec.cast());
    pub(crate) colk_first_unit(ctx: *const OrderCtx, seg: *mut SiftColSegment, lo: *const BoundKey) -> u64 => u64::from(crate::store::eng::sift_colk_first_unit(ctx.cast(), seg, lo.cast()));
    pub(crate) colk_unit_head(ctx: *const OrderCtx, seg: *mut SiftColSegment, value: u64, bk: *mut BoundKey) -> () => crate::store::eng::sift_colk_unit_head(ctx.cast(), seg, value as u32, bk.cast());
    pub(crate) col_begin(ptr: *mut crate::abi::src::SiftColSourceC, ptr2: *mut SiftColPred, num: i32) -> () => crate::leaf::reader_exports::sift_col_begin(ptr, ptr2.cast(), num, 0, u32::MAX);
    pub(crate) tomb_verdict(snap: *mut HostSnap, ptr: *const CSiftTomb) -> i32 => crate::tomb::entry::sift_tomb_verdict(snap, ptr.cast()) as i32;
    pub(crate) col_index_oid_engine(value2: u32) -> u32 => u32::from(sift_pg_col::am::index_api::sift_col_index_oid_engine(value2));
    pub(crate) col_merge_from(ptr2: *mut HostRel, ptr3: *mut HostRel, in_arr: *mut SiftSegEntry, nin: i32, n_base: i32) -> (*mut SiftSegEntry, i32) => { let mut n = 0i32; (crate::maint::maintenance_exports::sift_col_merge_from(ptr2, ptr3, in_arr.cast(), nin, n_base, &mut n).cast(), n) };
    pub(crate) conn_fill_begin(ptr2: *mut HostRel, cx: *mut HostMemCtx, br: u64) -> *mut SiftColFill => crate::conn::pg::fill::sift_conn_fill_begin(ptr2, cx, br).cast();
    pub(crate) conn_fill_end(fl: *mut SiftColFill) -> () => crate::conn::pg::fill::sift_conn_fill_end(fl.cast());
    pub(crate) col_track_reconcile(ptr: *mut HostRel) -> () => sift_pg_col::am::connection_api::sift_col_track_reconcile(ptr);
    pub(crate) col_merge_slice(idx: *mut HostRel, inputs: *mut SiftSegEntry, n: i32, slice: u32, nslices: i32, npart: i32, nmax: i32, dst: *mut SiftSegEntry) -> () => crate::maint::maintenance_exports::sift_col_merge_slice(idx, inputs.cast(), n, slice as c_int, nslices, npart, nmax, dst.cast());
    pub(crate) col_merge_switch(idx: *mut HostRel, inputs: *const SiftSegEntry, n: i32, dst: *mut SiftSegEntry, nout: i32, start: i64, npart: i32) -> () => crate::maint::maintenance_exports::sift_col_merge_switch(idx, inputs.cast(), n, dst.cast(), nout, start, 0, npart, ptr::null(), ptr::null());
    pub(crate) col_merge_writer_budget(workers: i32) -> u64 => crate::maint::maintenance_exports::sift_col_merge_writer_budget(workers) as u64;
    pub(crate) col_rel_file_view(ptr: *mut HostRel, spc: u32, db: u32, relnum: u32) -> *mut HostRel => { let loc = CRelFileLocator { spc_oid: spc, db_oid: db, rel_number: relnum }; sift_pg_col::am::index_api::sift_col_rel_file_view(ptr, (&raw const loc).cast()) };
    pub(crate) col_rel_file_view_close(ptr: *mut HostRel) -> () => sift_pg_col::am::index_api::sift_col_rel_file_view_close(ptr);
    pub(crate) reader_view_export(ptr: *const SiftF1ReaderOps, src: *mut c_void, buf: *mut c_void) -> () => ((*ptr.cast::<SiftF1ReaderOpsC>()).view_export)(src, buf);
    pub(crate) reader_close(ptr: *const SiftF1ReaderOps, src: *mut u8) -> () => ((*ptr.cast::<SiftF1ReaderOpsC>()).close)(src.cast());
    pub(crate) reader_nsb(ptr: *const SiftF1ReaderOps, src: *mut u8) -> u64 => u64::from(((*ptr.cast::<SiftF1ReaderOpsC>()).nsb)(src.cast()));
    pub(crate) reader_begin(ptr: *const SiftF1ReaderOps, src: *mut u8, sb_lo: u64, sb_hi: u64, prune: *const SiftSrcPrune, nprune: i64) -> () => ((*ptr.cast::<SiftF1ReaderOpsC>()).begin)(src.cast(), sb_lo as u32, sb_hi as u32, prune.cast(), nprune as c_int);
    pub(crate) reader_next(ptr: *const SiftF1ReaderOps, src: *mut u8, unit: *mut SiftSrcUnit) -> u64 => u64::from(((*ptr.cast::<SiftF1ReaderOpsC>()).next)(src.cast(), unit.cast()));
    pub(crate) reader_layout(ptr: *const SiftF1ReaderOps, rel: *mut HostRel) -> *mut SiftSrcLayout => ((*ptr.cast::<SiftF1ReaderOpsC>()).layout)(rel).cast();
    pub(crate) reader_stats(ptr: *const SiftF1ReaderOps, rel: *mut HostRel, st_out: *mut SiftSrcStats) -> () => ((*ptr.cast::<SiftF1ReaderOpsC>()).stats)(rel, st_out.cast());
    pub(crate) reader_pruned(ptr: *const SiftF1ReaderOps, src: *mut u8, ptr2: *mut SiftAggGranCounts) -> () => ((*ptr.cast::<SiftF1ReaderOpsC>()).pruned)(src.cast(), ptr2.cast());
    pub(crate) reader_split(ptr: *const SiftF1ReaderOps, src: *mut u8, unit: *const SiftSrcUnit) -> () => { if let Some(f) = (*ptr.cast::<SiftF1ReaderOpsC>()).split { f(src.cast(), unit.cast()); } };
    pub(crate) reader_vet_needed(ptr: *const SiftF1ReaderOps, src: *mut u8, unit: *const SiftSrcUnit) -> u64 => u64::from(((*ptr.cast::<SiftF1ReaderOpsC>()).vet_needed)(src.cast(), unit.cast()));
    pub(crate) reader_tids(ptr: *const SiftF1ReaderOps, src: *mut u8, unit: *const SiftSrcUnit, ords: *const u32, num: i64, ptr2: *mut CItemPointerData) -> () => ((*ptr.cast::<SiftF1ReaderOpsC>()).tids)(src.cast(), unit.cast(), ords, num as c_int, ptr2);
    pub(crate) reader_filter_types(ptr: *const SiftF1ReaderOps, src: *mut u8, unit: *const SiftSrcUnit, leaf: i64, types: u64, bits: *mut u64, known: *mut bool) -> () => { ((*ptr.cast::<SiftF1ReaderOpsC>()).filter_types)(src.cast(), unit.cast(), leaf as c_int, types as u32, bits, known); };
    pub(crate) unlock_release_buffer(buf: i64) -> () => { if (buf as c_int) != 0 { pg_externs::UnlockReleaseBuffer(buf as c_int); } };
    pub(crate) operator_name(operator_oid: u32) -> *mut c_char => sift_pg_agg_exec::abi::pg_sys::get_opname(operator_oid);
    pub(crate) bms_copy(ptr2: *mut PgBitmapset) -> *mut PgBitmapset => sift_pg_agg_exec::shared::externs::bms_copy(ptr2);
    pub(crate) bms_del_member(fk: *mut PgBitmapset, num: i32) -> *mut PgBitmapset => sift_pg_agg_exec::shared::externs::bms_del_member(fk, num);
}

#[inline]
pub(crate) unsafe fn relation_locator(
    loc: *mut c_void,
    ptr: *const HostRel,
) -> (u64, *mut CRelFileLocator) {
    unsafe {
        let l = pg_sys::pg_layout();
        let out = loc.cast::<CRelFileLocator>();
        (*out).spc_oid = ptr.byte_add(l.relation_spc).cast::<u32>().read_unaligned();
        (*out).db_oid = ptr.byte_add(l.relation_db).cast::<u32>().read_unaligned();
        (*out).rel_number = ptr
            .byte_add(l.relation_number)
            .cast::<u32>()
            .read_unaligned();
        (0, out)
    }
}

pub(crate) unsafe fn inspect_node(
    ptr: *const PgNode,
) -> Result<(i32, u32, u32, *mut c_void, bool, bool, u64, i32, i32, i32), SiftError> {
    if ptr.is_null() {
        return Ok((0, 0, 0, ptr::null_mut(), false, false, 0, 0, 0, 0));
    }
    let l = pg_sys::pg_layout();
    let tag = unsafe { sift_pg_base::pg::ast::node_tag(ptr.cast()) };
    let kind = match tag {
        t if t == l.t_opexpr => 1,
        t if t == l.t_scalararrayopexpr => 2,
        t if t == l.t_nulltest => 3,
        t if t == l.t_const => 4,
        t if t == l.t_var => 5,
        t if t == l.t_relabeltype => 6,
        t if t == l.t_boolexpr => 7,
        t if t == l.t_list => 8,
        t if t == l.t_indexpath => 9,
        t if t == l.t_restrictinfo => 10,
        t if t == l.t_param => 11,
        _ => -1,
    };
    let (mut v1, mut v2, mut p2, mut f1, mut f2, mut v3, mut n2, mut n3, mut n4) = (
        0u32,
        0u32,
        ptr::null_mut(),
        false,
        false,
        0u64,
        0i32,
        0i32,
        0i32,
    );
    unsafe {
        match kind {
            1 | 2 => {
                v1 = if kind == 1 {
                    pg_sys::pg_op_no(ptr.cast())
                } else {
                    pg_sys::pg_saop_opno(ptr.cast())
                };
                v2 = if kind == 1 {
                    pg_sys::pg_op_inputcollid(ptr.cast())
                } else {
                    pg_sys::pg_saop_inputcollid(ptr.cast())
                };
                p2 = if kind == 1 {
                    pg_sys::pg_op_args(ptr.cast()).cast()
                } else {
                    pg_sys::pg_saop_args(ptr.cast()).cast()
                };
                f1 = kind == 2 && pg_sys::pg_saop_use_or(ptr.cast());
                if v2 != 0 {
                    let mut eb = SiftErrBuf::default();
                    let det = pg_externs::sift_f2e_pg_collation_deterministic(v2, &mut eb);
                    if eb.status != 0 {
                        return Err(crate::common::err_from_buf(
                            SiftStatus::from_u32(eb.status),
                            &eb,
                        ));
                    }
                    f2 = det;
                }
            }
            3 => {
                p2 = pg_sys::pg_null_arg(ptr.cast()).cast();
                f1 = pg_sys::pg_null_row(ptr.cast());
                f2 = pg_sys::pg_null_test(ptr.cast()) == l.is_null;
            }
            4 => {
                v1 = pg_sys::pg_const_type(ptr.cast());
                v3 = pg_sys::pg_const_value(ptr.cast()) as u64;
                f1 = pg_sys::pg_const_isnull(ptr.cast());
            }
            5 => {
                n2 = pg_sys::pg_var_no(ptr.cast());
                n3 = pg_sys::pg_var_attno(ptr.cast()) as i32;
                n4 = pg_sys::pg_var_levelsup(ptr.cast()) as i32;
                v1 = pg_sys::pg_var_type(ptr.cast());
            }
            6 | 7 | 10 => {
                p2 = match kind {
                    6 => pg_sys::pg_relabel_arg(ptr.cast()).cast(),
                    7 => pg_sys::pg_bool_args(ptr.cast()).cast(),
                    _ => pg_sys::pg_rinfo_clause(ptr.cast()).cast(),
                };
                v1 = if kind == 6 {
                    pg_sys::pg_relabel_resulttype(ptr.cast())
                } else {
                    0
                };
                f1 = kind == 7 && pg_sys::pg_bool_op(ptr.cast()) == l.and_expr;
                f2 = kind == 7 && pg_sys::pg_bool_op(ptr.cast()) == l.or_expr;
            }
            _ => {}
        }
    }
    Ok((kind, v1, v2, p2, f1, f2, v3, n2, n3, n4))
}

#[inline]
pub(crate) unsafe fn path_info(
    ptr: *mut IndexPath,
) -> (
    *mut HostIndexOptInfo,
    *mut PgList,
    *mut PgList,
    *mut PgList,
    *mut PgList,
    *mut PgBitmapset,
    bool,
    bool,
    i32,
    f64,
) {
    unsafe {
        let l = pg_sys::pg_layout();
        let (ip, path) = (ptr.cast::<pg_sys::IndexPath>(), ptr.cast::<pg_sys::Path>());
        let param = pg_sys::pg_path_param(path);
        let req_outer = if param.is_null() {
            ptr::null_mut()
        } else {
            pg_sys::pg_param_outer(param).cast()
        };
        let ptype = pg_sys::pg_path_type(path);
        (
            pg_sys::pg_idxpath_indexinfo(ip).cast(),
            pg_sys::pg_idxpath_indexclauses(ip).cast(),
            pg_sys::pg_idxpath_indexorderbys(ip).cast(),
            pg_sys::pg_idxpath_indexorderbycols(ip).cast(),
            pg_sys::pg_path_keys(path).cast(),
            req_outer,
            ptype == l.t_indexscan,
            ptype == l.t_indexonlyscan,
            pg_sys::pg_idxpath_indexscandir(ip),
            pg_sys::pg_path_total(path),
        )
    }
}

pub(crate) unsafe fn query_info(
    ptr: *mut HostPlannerInfo,
) -> (
    *mut HostPlannerInfo,
    *mut HostRelOptInfo,
    *mut PgList,
    *mut FromExpr,
    *mut PgNode,
    *mut PgNode,
    *mut PgList,
    bool,
    bool,
    bool,
    bool,
    bool,
) {
    unsafe {
        let root = ptr.cast::<pg_sys::PlannerInfo>();
        let (q, parent, sra) = (
            pg_sys::pg_planner_parse(root),
            pg_sys::pg_planner_parent(root),
            pg_sys::pg_planner_rels(root),
        );
        let jt = pg_sys::pg_query_jointree(q);
        let (jt_quals, jt_from) = if jt.is_null() {
            (ptr::null_mut(), ptr::null_mut())
        } else {
            (
                pg_sys::pg_from_quals(jt).cast(),
                pg_sys::pg_from_list(jt).cast(),
            )
        };
        let (group, gsets, dist, sort) = (
            pg_sys::pg_query_group_clause(q),
            pg_sys::pg_query_grouping_sets(q),
            pg_sys::pg_query_distinct_clause(q),
            pg_sys::pg_query_sort_clause(q),
        );
        let has_wf = pg_sys::pg_query_has_window_funcs(q);
        let has_agg_like = pg_sys::pg_query_has_aggs(q)
            || !group.is_null()
            || !gsets.is_null()
            || !dist.is_null()
            || has_wf;
        let simple_order =
            group.is_null() && gsets.is_null() && dist.is_null() && !has_wf && sort.is_null();
        let has_topn = !sort.is_null()
            && (!pg_sys::pg_query_limit_count(q).is_null()
                || !pg_sys::pg_query_limit_offset(q).is_null());
        let has_sub_or_rls =
            pg_sys::pg_query_has_sub_links(q) || pg_sys::pg_query_has_row_security(q);
        (
            parent.cast(),
            sra.cast(),
            pg_sys::pg_query_target_list(q).cast(),
            jt.cast(),
            pg_sys::pg_query_having_qual(q).cast(),
            jt_quals,
            jt_from,
            !parent.is_null() && pg_sys::pg_planner_rels(parent).is_null(),
            has_agg_like,
            simple_order,
            has_topn,
            has_sub_or_rls,
        )
    }
}

sift_pg_base::pg_try_res_fns! {
    pub(crate) tomb_append_many(ws: *mut HostRel, ptr: *mut HostF1Log, ents: *const CSiftTomb, num: i64) -> () => crate::tomb::page_access::sift_tomb_append_many(ws, ptr.cast(), ents.cast(), num as c_int);
    pub(crate) col_open_heap_briefly(ptr: *mut HostRel, lockmode: i64, what: *const c_char) -> *mut HostRel => sift_pg_col::track::host::sift_col_open_heap_briefly(ptr, lockmode as c_int, what);
    pub(crate) get_base_type(typid: u64) -> u64 => u64::from(sift_pg_agg_exec::abi::pg_sys::getBaseType(typid as u32));
    pub(crate) get_attname(relid: u64, attno: i64) -> *mut c_char => sift_pg_agg_exec::abi::pg_sys::get_attname(relid as u32, attno as i16, false);
    pub(crate) attr_is_unique(flag: bool, heap: *mut HostRel, hatt: i64) -> u64 => u64::from(if flag { sift_pg_col::am::connection_api::sift_attr_is_unique(heap, hatt as i16) } else { sift_pg_col::am::connection_api::sift_attr_is_fk(heap, hatt as i16) });
    pub(crate) f1_rel_close(flag: bool, ptr: *const c_void, relid: u64, is_table: bool) -> (u64, *mut SiftF1Rel) => { if flag { crate::store::eng::sift_f1_rel_close(ptr.cast()); } else { *ptr.cast::<crate::abi::ws::SiftF1RelC>().cast_mut() = crate::store::eng::sift_f1_rel_open(relid as u32, is_table); } (0, ptr.cast::<SiftF1Rel>().cast_mut()) };
    pub(crate) recycle(ptr: *mut HostRel) -> u64 => crate::store::entry::sift_recycle(ptr) as i64 as u64;
    pub(crate) register_snapshot(snapshot: *mut HostSnap) -> *mut HostSnap => sift_pg_agg_exec::abi::pg_sys::RegisterSnapshot(snapshot);
}

#[inline]
pub(crate) unsafe fn tbm_add_tuples(
    tbm: *mut TIDBitmap,
    tids: *const CItemPointerData,
    ntids: i32,
    recheck: bool,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            pg_externs::tbm_add_tuples(tbm, tids.cast_mut(), ntids as c_int, recheck);
        })
    }
}
