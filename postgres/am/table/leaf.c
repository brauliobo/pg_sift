#include "postgres.h"
#include "access/detoast.h"
#include "access/multixact.h"
#include "access/relation.h"
#include "access/subtrans.h"
#include "access/table.h"
#include "access/tsmapi.h"
#include "access/visibilitymap.h"
#include "access/xlogutils.h"
#include "catalog/index.h"
#include "catalog/namespace.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_proc.h"
#include "catalog/storage.h"
#include "catalog/storage_xlog.h"
#include "storage/read_stream.h"
#include "utils/snapmgr.h"
#include "table/f1/ffi.h"
#if PG_VERSION_NUM >= 190000
#include "commands/repack.h"
#else
#include "commands/cluster.h"
#endif
#include "commands/progress.h"
#include "executor/instrument.h"
#include "funcapi.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/plancat.h"
#include "parser/parse_coerce.h"
#include "parser/parse_expr.h"
#include "parser/parse_relation.h"
#include "parser/parse_type.h"
#include "pgstat.h"
#include "storage/lock.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/inval.h"
#include "utils/timestamp.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/ffi.h"
#include "col/f2/tier/ffi.h"
#include "col/f2/part/ffi.h"
#include "col/granule/filter.h"
#include "col/pg.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/f2/ffi.h"
#include "core/sift.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "core/scan_types.h"
#include "postgres/ffi.h"
#include "table/f2/ffi.h"
#include "postgres/callbacks/am.h"
static inline SiftTblF2Extra * sift_tbl_extra(const SiftF2Store *store) { return (SiftTblF2Extra *) store->host_data; }
typedef struct F2ScanShell {
	TableScanDescData base;
	const SiftTableFormatOps *ops;
	void *rs;
} F2ScanShell;
StaticAssertDecl(offsetof(F2ScanShell, ops) == offsetof(SiftTblScanHeader, ops), "scan shell header");
#define sift_tbl_vm_clear_release_cb ((void (*)(bool is_top)) sift_vtbl_table_host_pg[63])
F2_LEAF(SiftStatus, sift_table_pg_point, (const char *in_name, SiftErrBuf *err)) { SIFT_LEAF_TRY(SIFT_POINT(in_name)); }
F2_LEAF(SiftStatus, sift_table_pg_gate, (int in_phase, SiftErrBuf *err)) { SIFT_LEAF_TRY(sift_test_phase_wait_id(in_phase)); }
F2_LEAF(SiftStatus, sift_table_pg_phase_visit_tbl, (int in_which, SiftErrBuf *err)) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		static const SiftResourceId ids[] = {
			sift_resource_id(table_visibility_pending, pending_dead_visits, count),
			sift_resource_id(core_cache_point, granule_idle_visits, count),
			sift_resource_id(col_tid_locate, tid_index_visit_visits, count),
			sift_resource_id(core_maint_partition, table_vacuum_visits, count),
			sift_resource_id(core_maint_partition, settle_all_visits, count),
		};
		sift_phase_visit(ids[in_which]);
#else
		(void) in_which;
#endif
	); }
F2_LEAF(SiftStatus, sift_table_pg_top_xact_cx, (MemoryContext *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = TopTransactionContext); }
F2_LEAF(bool, sift_f2_pg_xid_nonmvcc_sees, (Snapshot s, TransactionId xid, bool ins)) { return sift_xid_nonmvcc_sees(s, xid, ins); }
F2_LEAF(void, sift_f2_pg_rel_info, (Relation rel, RelFileLocator *loc, Oid *relid, uint32 *relhash, uint8 *flags)) {
	if (loc)
		*loc = rel->rd_locator;
	if (relid)
		*relid = RelationGetRelid(rel);
	if (relhash)
		*relhash = sift_f2_rel_hash(rel);
	if (flags)
		*flags = (rel->rd_rel->relpersistence == RELPERSISTENCE_TEMP ? 1u : 0u) | (RecoveryInProgress() ? 2u : 0u) |
				 (rel->rd_rel->relhasindex ? 4u : 0u) |
				 (rel->rd_rel->relpersistence == RELPERSISTENCE_UNLOGGED ? 8u : 0u) |
				 (rel->rd_rel->relkind == RELKIND_INDEX ? 16u : 0u) | (sift_vm_rmgr_active() ? 32u : 0u);
}
static bool f2_vm_rel_reg;
static void f2_vmc_rel_cb(ResourceReleasePhase ph, bool isCommit, bool isTopLevel, void *a pg_attribute_unused()) {
	if (ph == RESOURCE_RELEASE_BEFORE_LOCKS && (isTopLevel || !isCommit))
		sift_tbl_vm_clear_release_cb(isTopLevel);
}
static void f2_ddl_idx_exprs(Relation i, AttrNumber a, Bitmapset **bs) {
	bool n;
	Datum e = SysCacheGetAttr(INDEXRELID, i->rd_indextuple, a, &n);
	if (!n)
		pull_varattnos(stringToNode(TextDatumGetCString(e)), 1, bs);
}
static bool f2_ddl_tc_rewrites(Relation rel, AttrNumber an, Node *uexpr, Oid tid, int32 tm) {
	Form_pg_attribute at = TupleDescAttr(RelationGetDescr(rel), an - 1);
	ParseState *ps = make_parsestate(NULL);
	Node *e;
	addNSItemToQuery(ps, addRangeTableEntryForRelation(ps, rel, AccessShareLock, NULL, false, true), false, true, true);
	e = uexpr ? transformExpr(ps, copyObject(uexpr), EXPR_KIND_ALTER_COL_TRANSFORM) : (Node *) makeVar(1, an, at->atttypid, at->atttypmod, at->attcollation, 0);
	e = coerce_to_target_type(ps, e, exprType(e), tid, tm, COERCION_ASSIGNMENT, COERCE_IMPLICIT_CAST, -1);
	e = e ? (Node *) expression_planner((Expr *) e) : NULL;
	for (;;) {
		if (e && IsA(e, Var) && ((Var *) e)->varattno == an)
			return false;
		if (e && IsA(e, RelabelType))
			e = (Node *) ((RelabelType *) e)->arg;
		else if (e && IsA(e, CoerceToDomain) && !sift_domain_has_constraints(((CoerceToDomain *) e)->resulttype))
			e = (Node *) ((CoerceToDomain *) e)->arg;
		else
			return true;
	}
}
typedef struct F2CdFbCtx {
	EState *es;
	ResultRelInfo *rri;
	TupleTableSlot *fs, *vs;
} F2CdFbCtx;
F2_LEAF(SiftStatus, sift_table_pg_rel_attr, (Relation in_relation, int in_number, Form_pg_attribute *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = TupleDescAttr(RelationGetDescr(in_relation), in_number - 1)); }
F2_LEAF(SiftStatus, sift_table_pg_slot_attr, (TupleTableSlot *in_slot, int in_number, Form_pg_attribute *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = TupleDescAttr(in_slot->tts_tupleDescriptor, in_number - 1)); }
F2_LEAF(SiftStatus, sift_table_pg_bare_datum, (Form_pg_attribute in_attribute, const char *in_bytes, uint32 in_length, MemoryContext in_context, bool *out_ok, Datum *out_datum, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		*out_ok = sift_f2_attr_bare_bytes(in_attribute);
		*out_datum = *out_ok ? sift_f2_bare_datum(in_attribute, in_bytes, in_length, in_context) : 0;
	); }
F2_LEAF(SiftStatus, sift_table_pg_datum_copy, (Form_pg_attribute in_attribute, Datum in_datum, Datum *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = datumCopy(in_datum, in_attribute->attbyval, in_attribute->attlen)); }
F2_LEAF(SiftStatus, sift_table_pg_lazy_granule, (Relation in_relation, SiftF2GranuleBuf *in_granule, int in_chunk, SiftErrBuf *err)) { SIFT_LEAF_TRY(sift_lazy_granule_load(in_relation, in_granule->lazy, &in_chunk, 1)); }
F2_LEAF(SiftStatus, sift_table_pg_global_vis, (Relation in_relation, GlobalVisState **out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = GlobalVisTestFor(in_relation)); }
F2_LEAF(SiftStatus, sift_table_pg_snapshot_self, (Snapshot *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = SnapshotSelf); }
F2_LEAF(SiftStatus, sift_table_pg_snapshot_any, (Snapshot *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = SnapshotAny); }
F2_LEAF(SiftStatus, sift_table_pg_publish_lock, (Relation in_relation, LWLock **out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = sift_manifest_publish_lock(in_relation, LW_SHARED).lock); }
F2_LEAF(SiftStatus, sift_table_pg_create_rel, (const RelFileLocator *in_locator, char in_persistence, uint64 in_compat, TransactionId *out_xmin, MultiXactId *out_oldest, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		SMgrRelation sr = RelationCreateStorage(*in_locator, in_persistence, true);
		*out_xmin = RecentXmin;
		*out_oldest = GetOldestMultiXactId();
		if (in_persistence == RELPERSISTENCE_UNLOGGED) {
			smgrcreate(sr, INIT_FORKNUM, false);
			log_smgrcreate(in_locator, INIT_FORKNUM);
		}
		if (in_persistence == RELPERSISTENCE_TEMP)
			sift_col_meta_init_smgr(sr, MAIN_FORKNUM, false, SIFT_AM_TABLE, in_compat, 0, 0);
		smgrclose(sr);
	); }
F2_LEAF(SiftStatus, sift_table_pg_init_table_meta, (Relation in_relation, const RelFileLocator *in_locator, char in_persistence, uint64 in_compat, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		Relation target = in_locator ? CreateFakeRelcacheEntry(*in_locator) : in_relation;
		if (in_locator) {
			target->rd_rel->relpersistence = in_persistence;
			target->rd_createSubid = GetCurrentSubTransactionId();
		}
		sift_col_meta_init(target, SIFT_AM_TABLE, in_compat, 0, 0);
		if (target->rd_rel->relpersistence == RELPERSISTENCE_UNLOGGED)
			sift_col_meta_init_fork(target, SIFT_AM_TABLE, in_compat, 0, 0);
		sift_fsm_mark_clean_init(target);
		if (in_locator)
			FreeFakeRelcacheEntry(target);
	); }
F2_LEAF(SiftStatus, sift_table_pg_rel_blocks, (Relation in_relation, int32 *in_widths, BlockNumber *out_blocks, int64 *out_tuples, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		*out_blocks = RelationGetNumberOfBlocks(in_relation);
		*out_tuples = (int64) in_relation->rd_rel->reltuples;
		if (in_widths)
			(void) get_rel_data_width(in_relation, in_widths);
	); }
F2_LEAF(SiftStatus, sift_table_pg_top_xid,
	(TransactionId in_xid, TransactionId *out_value, SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = TransactionIdFollowsOrEquals(in_xid, TransactionXmin) ? SubTransGetTopmostTransaction(in_xid) : in_xid);
}
F2_LEAF(SiftStatus, sift_table_pg_rewrite_info, (Relation in_relation, TransactionId *out_xid, MultiXactId *out_oldest, uint32 *out_major, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		*out_xid = ReadNextTransactionId();
		*out_oldest = GetOldestMultiXactId();
		*out_major = (uint32) sift_tbl_ops(in_relation)->format_major;
	); }
F2_LEAF(SiftStatus, sift_table_pg_create_slot, (Relation in_relation, TupleTableSlot **out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = table_slot_create(in_relation, NULL)); }
F2_LEAF(SiftStatus, sift_table_pg_begin_table_scan, (Relation in_relation, Snapshot in_snapshot, uint32 in_kind, bool in_strategy, bool in_sync, TableScanDesc *out_scan, Snapshot *out_owned, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		Snapshot sn = in_snapshot;
		*out_owned = NULL;
		if (in_kind == 1)
			sn = SnapshotAny;
		else if (in_kind == 2) {
			SnapshotData *sd = (SnapshotData *) palloc0(sizeof(SnapshotData));
			InitNonVacuumableSnapshot(*sd, GlobalVisTestFor(in_relation));
			sn = *out_owned = sd;
		}
		*out_scan = in_strategy ? table_beginscan_strat(in_relation, sn, 0, NULL, true, in_sync) : sift_table_beginscan(in_relation, sn, 0, NULL);
	); }
F2_LEAF(SiftStatus, sift_table_pg_scan_next, (TableScanDesc in_scan, TupleTableSlot *in_slot, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = table_scan_getnextslot(in_scan, ForwardScanDirection, in_slot)); }
F2_LEAF(SiftStatus, sift_table_pg_end_table_scan, (TableScanDesc in_scan, SiftErrBuf *err)) { SIFT_LEAF_TRY(table_endscan(in_scan)); }
F2_LEAF(SiftStatus, sift_table_pg_fetch_version, (Relation in_relation, uint64 in_tid, Snapshot in_snapshot, TupleTableSlot *in_slot, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		ItemPointerData at;
		sift_tbl_tid_unpack(&at, in_tid);
		*out_value = table_tuple_fetch_row_version(in_relation, &at, in_snapshot, in_slot);
	); }
F2_LEAF(SiftStatus, sift_table_pg_self_visible, (Relation in_relation, TupleTableSlot *in_slot, TransactionId *out_xmin, CommandId *out_cmin, bool *out_dead, TransactionId *out_xmax, CommandId *out_cmax, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		bool isn = false;
		*out_xmin = DatumGetTransactionId(slot_getsysattr(in_slot, MinTransactionIdAttributeNumber, &isn));
		*out_cmin = DatumGetCommandId(slot_getsysattr(in_slot, MinCommandIdAttributeNumber, &isn));
		*out_dead = !table_tuple_satisfies_snapshot(in_relation, in_slot, SnapshotSelf);
		*out_xmax = 0;
		*out_cmax = 0;
		if (*out_dead) {
			*out_xmax = DatumGetTransactionId(slot_getsysattr(in_slot, MaxTransactionIdAttributeNumber, &isn));
			*out_cmax = DatumGetCommandId(slot_getsysattr(in_slot, MaxCommandIdAttributeNumber, &isn));
		}
	); }
F2_LEAF(SiftStatus, sift_table_pg_index_setup,
	(Relation in_relation,
	IndexInfo *in_info, Relation in_index, TupleTableSlot *in_slot, EState **out_estate,
	ExprState **out_pred, bool *out_concurrent, bool *out_unique, bool *out_other,
	uint32 *out_derived,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(
		EState *es = CreateExecutorState();
		GetPerTupleExprContext(es)->ecxt_scantuple = in_slot;
		*out_estate = es;
		*out_pred = ExecPrepareQual(in_info->ii_Predicate, es);
		*out_concurrent = in_info->ii_Concurrent;
		*out_unique = in_info->ii_Unique || in_info->ii_ExclusionOps;
		*out_other = in_index && in_index->rd_rel->relam != sift_catalog()->am;
		*out_derived = in_index ? (uint32) sift_am_is_derived(sift_derived_kind(in_index->rd_rel->relam)) : 0;
		(void) in_relation;
	); }
F2_LEAF(SiftStatus, sift_table_pg_index_teardown, (IndexInfo *in_info, EState *in_estate, bool in_broken, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		if (in_broken)
			in_info->ii_BrokenHotChain = true;
		FreeExecutorState(in_estate);
		in_info->ii_ExpressionsState = NIL;
		in_info->ii_PredicateState = NULL;
	); }
F2_LEAF(SiftStatus, sift_table_pg_index_row,
	(Relation in_relation,
	EState *in_estate, ExprState *in_pred, IndexInfo *in_info, TupleTableSlot *in_slot,
	IndexBuildCallback in_callback, Relation in_index, void *in_state, uint32 in_validate,
	bool in_alive, bool *out_value,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(
		ExprContext *ec = GetPerTupleExprContext(in_estate);
		Datum vals[INDEX_MAX_KEYS];
		bool isn[INDEX_MAX_KEYS];
		MemoryContextReset(ec->ecxt_per_tuple_memory);
		if (in_pred && !ExecQual(in_pred, ec))
			*out_value = false;
		else {
			FormIndexDatum(in_info, in_slot, in_estate, vals, isn);
			if (in_validate == 0)
				in_callback(in_index, &in_slot->tts_tid, vals, isn, in_alive, in_state);
			else {
				SIFT_POINT("sift-tbl-validate-insert");
				index_insert(in_index, vals, isn, &in_slot->tts_tid, in_relation, in_info->ii_Unique ? UNIQUE_CHECK_YES : UNIQUE_CHECK_NO, false, in_info);
			}
			*out_value = true;
		}
	); }
F2_LEAF(SiftStatus, sift_table_pg_index_progress, (int64 in_delta, SiftErrBuf *err)) { SIFT_LEAF_TRY(pgstat_progress_parallel_incr_param(PROGRESS_CREATEIDX_TUPLES_DONE, in_delta)); }
F2_LEAF(SiftStatus, sift_table_pg_validate_next, (ValidateIndexState *in_state, bool *out_ok, uint64 *out_key, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		Datum iv = 0;
		bool in = false;
		*out_ok = tuplesort_getdatum(in_state->tuplesort, true, false, &iv, &in, NULL);
		*out_key = *out_ok ? (uint64) DatumGetInt64(iv) : 0;
	); }
F2_LEAF(SiftStatus, sift_table_pg_validate_count, (ValidateIndexState *in_state, uint64 in_htups, uint64 in_inserted, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		in_state->htups += (double) in_htups;
		in_state->tups_inserted += (double) in_inserted;
	); }
F2_LEAF(SiftStatus, sift_table_pg_sample_next_block, (SampleScanState *in_state, BlockNumber in_block, bool *out_ok, BlockNumber *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		TsmRoutine *t = in_state->tsmroutine;
		*out_ok = t->NextSampleBlock != NULL;
		*out_value = *out_ok ? t->NextSampleBlock(in_state, in_block) : InvalidBlockNumber;
	); }
F2_LEAF(SiftStatus, sift_table_pg_sample_next_tuple,
	(SampleScanState *in_state,
	BlockNumber in_block, OffsetNumber in_max, OffsetNumber *out_value,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = in_state->tsmroutine->NextSampleTuple(in_state, in_block, in_max));
}
F2_LEAF(SiftStatus, sift_table_pg_bitmap_page, (TableScanDesc in_scan, OffsetNumber *in_offsets, bool *out_ok, BlockNumber *out_block, bool *out_lossy, bool *out_recheck, uint32 *out_count, SiftErrBuf *err)) { SIFT_LEAF_TRY(
#if PG_VERSION_NUM >= 180000
		TBMIterateResult r;
		*out_ok = tbm_iterate(&in_scan->st.rs_tbmiterator, &r);
		*out_block = 0;
		*out_lossy = false;
		*out_recheck = false;
		*out_count = 0;
		if (*out_ok) {
			*out_block = r.blockno;
			*out_lossy = r.lossy;
			*out_recheck = r.recheck;
			if (!r.lossy)
				*out_count = (uint32) tbm_extract_page_tuple(&r, in_offsets, MaxHeapTuplesPerPage);
		}
#else
		*out_ok = false;
		*out_block = 0;
		*out_lossy = false;
		*out_recheck = false;
		*out_count = 0;
		(void) in_scan;
		(void) in_offsets;
#endif
	); }
F2_LEAF(SiftStatus, sift_table_pg_attr_layout, (Relation in_relation, int in_number, uint64 *out_flags, uint32 *out_kind, Oid *out_typid, uint8 *out_scale, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		Form_pg_attribute at = TupleDescAttr(RelationGetDescr(in_relation), in_number - 1);
		uint8 sc = 0;
		*out_flags = (sift_f2_attr_has_leaf(at) ? 1u : 0u) | (sift_f2_attr_num64(at, &sc) ? 2u : 0u) |
					 (sift_f2_attr_bare_bytes(at) ? 4u : 0u) | (!at->attbyval && at->attlen == -1 ? 8u : 0u) |
					 (at->attisdropped ? 16u : 0u);
		*out_kind = (uint32) sift_f2_kind_of_attribute(at);
		*out_typid = at->atttypid;
		*out_scale = sc;
	); }
F2_LEAF(SiftStatus, sift_table_pg_index_oids, (Relation in_relation, Oid *out_oids, uint32 in_capacity, uint32 *out_count, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		List *ix = RelationGetIndexList(in_relation);
		uint32 n = 0;
		foreach_oid(oid_i, ix) {
			if (n < in_capacity)
				out_oids[n++] = oid_i;
		}
		*out_count = (uint32) list_length(ix);
		list_free(ix);
	); }
F2_LEAF(SiftStatus, sift_table_pg_hot_index, (SiftF2Store *in_store, Oid in_index, Bitmapset *in_attrs, Bitmapset **out_attrs, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		SiftTblF2Extra *x = sift_tbl_extra(in_store);
		Bitmapset *hb = in_attrs;
		Relation idx = index_open(in_index, AccessShareLock);
		HeapTuple t2 = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(in_index));
		if (!idx->rd_indam->amsummarizing && !sift_am_oid_is_derived(idx->rd_rel->relam)) {
			for (int i = 0; i < idx->rd_index->indnatts; i++)
				if (idx->rd_index->indkey.values[i] != 0)
					hb = bms_add_member(hb, idx->rd_index->indkey.values[i] - FirstLowInvalidHeapAttributeNumber);
			f2_ddl_idx_exprs(idx, Anum_pg_index_indexprs, &hb);
			f2_ddl_idx_exprs(idx, Anum_pg_index_indpred, &hb);
		}
		index_close(idx, AccessShareLock);
		if (HeapTupleIsValid(t2)) {
			Form_pg_index fi = (Form_pg_index) GETSTRUCT(t2);
			x->has_unique |= fi->indisunique || fi->indisexclusion;
			x->has_exclusion |= fi->indisexclusion;
			ReleaseSysCache(t2);
		}
		*out_attrs = hb;
	); }
F2_LEAF(SiftStatus, sift_table_pg_store_index_attrs, (Relation in_relation, SiftF2Store *in_store, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		SiftTblF2Extra *x = sift_tbl_extra(in_store);
		x->key_attrs = bms_copy(RelationGetIndexAttrBitmap(in_relation, INDEX_ATTR_BITMAP_KEY));
		x->summarized_attrs = bms_copy(RelationGetIndexAttrBitmap(in_relation, INDEX_ATTR_BITMAP_SUMMARIZED));
	); }
F2_LEAF(SiftStatus, sift_table_pg_drop_derived, (Oid in_index, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		*out_value = sift_am_oid_is_derived(sift_relid_relam(in_index));
		if (*out_value) {
			ObjectAddress obj;
			ObjectAddressSet(obj, RelationRelationId, in_index);
			sift_drop_object(&obj);
		}
	); }
F2_LEAF(SiftStatus, sift_table_pg_scope_attrs, (Relation in_relation, const SiftF2Store *in_store, Oid in_index, Bitmapset *in_attrs, Bitmapset **out_attrs, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		*out_attrs = in_attrs;
		if (sift_derived_kind(sift_relid_relam(in_index)) == SIFT_AM_SCOPE) {
			Relation i = try_index_open(in_index, AccessShareLock);
			if (i) {
				SiftScopeOptions sop;
				SiftF2ScopeCfg cfg;
				sift_scope_am_options(i, &sop);
				if (sift_f2s_cfg_options(in_relation, in_store, 0, &sop, &cfg, true))
					*out_attrs = bms_join(in_attrs, sift_f2s_index_attrs(in_relation, in_store, &cfg));
				index_close(i, AccessShareLock);
			}
		}
	); }
F2_LEAF(SiftStatus, sift_table_pg_attr_bitmap, (const int16 *in_attrs, uint32 in_count, Bitmapset **out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		Bitmapset *s = NULL;
		for (uint32 i = 0; i < in_count; i++)
			s = bms_add_member(s, in_attrs[i] - FirstLowInvalidHeapAttributeNumber);
		*out_value = s;
	); }
F2_LEAF(SiftStatus, sift_table_pg_test_open, (Oid in_oid, LOCKMODE in_mode, bool in_require, Relation *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		Oid oid = sift_rel_must_exist(in_oid);
		*out_value = relation_open(oid, in_mode);
		if (in_require)
			sift_tbl_require(*out_value);
	); }
F2_LEAF(SiftStatus, sift_table_pg_alter_cmd, (AlterTableStmt *in_stmt, int in_index, bool *out_ok, uint32 *out_kind, const char **out_name, Node **out_def, const char **out_default_am, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		List *cmds = in_stmt->cmds;
		*out_ok = in_index < list_length(cmds);
		*out_kind = 0;
		*out_name = NULL;
		*out_def = NULL;
		*out_default_am = NULL;
		if (*out_ok) {
			AlterTableCmd *c = list_nth_node(AlterTableCmd, cmds, in_index);
			*out_kind = c->subtype == AT_AddColumn		   ? 1u
						: c->subtype == AT_DropNotNull	   ? 2u
						: c->subtype == AT_DropColumn	   ? 3u
						: c->subtype == AT_DropConstraint  ? 4u
						: c->subtype == AT_AlterColumnType ? 5u
						: c->subtype == AT_SetTableSpace   ? 6u
						: c->subtype == AT_SetLogged	   ? 7u
						: c->subtype == AT_SetUnLogged	   ? 8u
						: c->subtype == AT_SetAccessMethod ? 9u
														   : 0u;
			*out_name = c->name;
			*out_def = c->def;
			*out_default_am = default_table_access_method;
		}
	); }
F2_LEAF(SiftStatus, sift_table_pg_not_null_name, (Relation in_relation, const char *in_column, const char **out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
#if PG_VERSION_NUM >= 180000
		HeapTuple tp = findNotNullConstraint(RelationGetRelid(in_relation), in_column);
		*out_value = tp ? pstrdup(NameStr(((Form_pg_constraint) GETSTRUCT(tp))->conname)) : NULL;
#else
		*out_value = NULL;
		(void) in_relation;
		(void) in_column;
#endif
	); }
F2_LEAF(SiftStatus, sift_table_pg_alter_type,
	(Relation in_relation,
	ColumnDef *in_def, const char *in_column, Oid *out_base, AttrNumber *out_attnum,
	uint32 *out_flags, bool *out_rewrites, const char **out_type, const char **out_quoted,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(
		AttrNumber an = get_attnum(RelationGetRelid(in_relation), in_column);
		*out_base = getBaseType(typenameTypeId(NULL, in_def->typeName));
		*out_attnum = an;
		*out_flags = 0;
		*out_rewrites = false;
		*out_type = NULL;
		*out_quoted = NULL;
		if (an > 0) {
			Form_pg_attribute fr = TupleDescAttr(RelationGetDescr(in_relation), an - 1);
			FormData_pg_attribute to = *fr;
			uint8 sc = 0;
			typenameTypeIdAndMod(NULL, in_def->typeName, &to.atttypid, &to.atttypmod);
			get_typlenbyval(to.atttypid, &to.attlen, &to.attbyval);
			*out_flags = ((uint32) sift_f2_kind_of_attribute(fr)) |
						 (((uint32) sift_f2_kind_of_attribute(&to)) << 8) |
						 (sift_f2_attr_bare_bytes(fr) ? (1u << 16) : 0) |
						 (sift_f2_attr_bare_bytes(&to) ? (1u << 17) : 0) |
						 (sift_f2_attr_num64(fr, &sc) ? (1u << 18) : 0);
			*out_rewrites = f2_ddl_tc_rewrites(in_relation, an, in_def->raw_default, to.atttypid, to.atttypmod);
			*out_type = format_type_be(to.atttypid);
			*out_quoted = quote_identifier(in_column);
		}
	); }
F2_LEAF(SiftStatus, sift_table_pg_after_ddl, (Relation in_relation, Node *in_stmt, bool *out_table, bool *out_schema, bool *out_alter, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		*out_table = sift_tbl_is_table(in_relation);
		*out_schema = IsA(in_stmt, AlterObjectSchemaStmt) && castNode(AlterObjectSchemaStmt, in_stmt)->objectType == OBJECT_TABLE;
		*out_alter = IsA(in_stmt, AlterTableStmt);
	); }
F2_LEAF(SiftStatus, sift_table_pg_apply_key_order, (Relation in_relation, SiftF2Store *in_store, SiftErrBuf *err)) { SIFT_LEAF_TRY(sift_tbl_f2_apply_key_order(in_relation, in_store)); }
F2_LEAF(SiftStatus, sift_table_pg_slot_all, (TupleTableSlot *in_slot, SiftErrBuf *err)) { SIFT_LEAF_TRY(slot_getallattrs(in_slot)); }
F2_LEAF(SiftStatus, sift_table_pg_insert_triggers,
	(Relation in_relation, bool *out_value, SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = in_relation && in_relation->trigdesc && (in_relation->trigdesc->trig_insert_before_row || in_relation->trigdesc->trig_insert_after_row || in_relation->trigdesc->trig_insert_instead_row));
}
F2_LEAF(SiftStatus, sift_table_pg_lease_vblock,
	(Relation in_relation,
	uint64 in_want, uint64 in_min, SiftLeaseGrow in_grow, void *in_arg, uint64 *out_first,
	uint64 *out_got,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_first = sift_lease_take(SIFT_LEASE_VBLOCK, &in_relation->rd_locator, in_want, in_min, in_grow, in_arg, out_got));
}
F2_LEAF(SiftStatus, sift_table_pg_log_key, (Relation in_relation, TupleTableSlot *in_new, TupleTableSlot *in_old, uint32 in_action, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		bool fn = false;
		MinimalTuple nr = in_new ? sift_tbl_detoast_slot_tuple(in_relation, in_new, &fn) : NULL;
		HeapTuple ot = in_old ? sift_tbl_slot_old_key(in_relation, in_old) : NULL;
		sift_tbl_log_key(in_relation, (SiftTblOp) in_action, nr, ot);
		if (fn)
			pfree(nr);
		if (ot)
			heap_freetuple(ot);
	); }
F2_LEAF(SiftStatus, sift_table_pg_single_slot,
	(Relation in_relation, bool in_f2, TupleTableSlot **out_value, SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = MakeSingleTupleTableSlot(RelationGetDescr(in_relation), in_f2 ? sift_f2_slot_ops() : &TTSOpsVirtual));
}
F2_LEAF(SiftStatus, sift_table_pg_datum_equal, (Relation in_relation, int in_number, Datum in_left, bool in_left_null, Datum in_right, bool in_right_null, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		Form_pg_attribute at = TupleDescAttr(RelationGetDescr(in_relation), in_number - 1);
		if (in_left_null || in_right_null)
			*out_value = in_left_null == in_right_null;
		else if (at->attlen == -1) {
			struct varlena *da = PG_DETOAST_DATUM(in_left), *db = PG_DETOAST_DATUM(in_right);
			*out_value = datumIsEqual(PointerGetDatum(da), PointerGetDatum(db), false, -1);
			if ((Datum) da != in_left)
				pfree(da);
			if ((Datum) db != in_right)
				pfree(db);
		} else
			*out_value = datumIsEqual(in_left, in_right, at->attbyval, at->attlen);
	); }
F2_LEAF(SiftStatus, sift_table_pg_cell_of,
	(Relation in_relation,
	const SiftF2Store *in_store, TupleTableSlot *in_slot, int in_number, Datum in_datum,
	SiftCell *out_cell,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(sift_f2_cell_of_datum(in_store, TupleDescAttr(in_slot ? in_slot->tts_tupleDescriptor : RelationGetDescr(in_relation), in_number - 1), in_datum, CurrentMemoryContext, false, out_cell));
}
F2_LEAF(SiftStatus, sift_table_pg_scan_begin_rel, (Relation in_relation, Snapshot in_snapshot, uint32 in_flags, Snapshot *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		RelationIncrementReferenceCount(in_relation);
		if (in_flags & SO_TYPE_SEQSCAN)
			pgstat_count_heap_scan(in_relation);
		*out_value = (in_flags & SO_TYPE_ANALYZE) ? GetActiveSnapshot() : in_snapshot;
	); }
F2_LEAF(SiftStatus, sift_table_pg_scan_end_shell, (TableScanDesc in_scan, bool in_release, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		sift_end_bitmap_scan(in_scan);
		if (in_release) {
			if (in_scan->rs_flags & SO_TEMP_SNAPSHOT)
				UnregisterSnapshot(in_scan->rs_snapshot);
			RelationDecrementReferenceCount(in_scan->rs_rd);
		}
	); }
F2_LEAF(SiftStatus, sift_table_pg_parallel_scan, (Relation in_relation, SiftTblF2Parallel *in_parallel, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		sift_set_phs_rel(&in_parallel->base, in_relation);
		in_parallel->base.phs_syncscan = false;
		LWLockInitialize(&in_parallel->lock, sift_tranche_shared("sift table scan"));
	); }
F2_LEAF(SiftStatus, sift_table_pg_stream_block, (ReadStream *in_stream, BlockNumber *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = sift_read_stream_next_block(in_stream)); }
F2_LEAF(SiftStatus, sift_table_pg_slot_desc, (Relation in_relation, TupleTableSlot *in_slot, bool *out_differs, uint32 *out_natts, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		TupleDesc desc = in_slot->tts_tupleDescriptor;
		*out_differs = desc != RelationGetDescr(in_relation);
		*out_natts = (uint32) desc->natts;
	); }
F2_LEAF(SiftStatus, sift_table_pg_has_missing, (TupleTableSlot *in_slot, int in_number, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = TupleDescAttr(in_slot->tts_tupleDescriptor, in_number - 1)->atthasmissing); }
F2_LEAF(SiftStatus, sift_table_pg_fill_missing,
	(TupleTableSlot *in_slot, int in_number, SiftErrBuf *err)) {
	SIFT_LEAF_TRY(in_slot->tts_values[in_number - 1] = getmissingattr(in_slot->tts_tupleDescriptor, in_number, &in_slot->tts_isnull[in_number - 1]));
}
F2_LEAF(SiftStatus, sift_table_pg_gbuf_load,
	(Relation in_relation,
	SiftF2Store *in_store, SiftF2PartPin *in_pin, uint32 in_granule, bool in_sliced,
	MemoryContext in_context, SiftF2GranuleBuf **out_value,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = in_sliced ? sift_f2_gbuf_open_sliced(in_relation, in_store, in_pin, in_granule, in_context) : sift_f2_gbuf_load(in_relation, in_store, in_pin, in_granule));
}
F2_LEAF(SiftStatus, sift_table_pg_str_codes,
	(const SiftF2GranuleBuf *in_granule,
	int in_column, uint32 *out_codes, bool *out_nulls, SiftGranuleDict *out_dict, bool *out_value,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = sift_granule_str_codes(&in_granule->view, in_column, out_codes, out_nulls, out_dict));
}
F2_LEAF(SiftStatus, sift_table_pg_part_dict,
	(Relation in_relation,
	const SiftPart *in_part, int in_column, const SiftPartDict **out_value,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = sift_part_dict_load(in_relation, in_part, in_column, SIFT_DICT_KIND_STR));
}
F2_LEAF(SiftStatus, sift_table_pg_dict_pred,
	(const SiftColPred *in_pred,
	const SiftPartDict *in_dict, SiftDictPredCache **out_value,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = sift_dict_pred_prepare(in_pred, in_dict->n, in_dict->off, in_dict->bytes));
}
F2_LEAF(SiftStatus, sift_table_pg_serial_needed,
	(Relation in_relation, Snapshot in_snapshot, bool *out_value, SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = IsolationIsSerializable() && CheckForSerializableConflictOutNeeded(in_relation, in_snapshot));
}
F2_LEAF(SiftStatus, sift_table_pg_serial_out, (Relation in_relation, TransactionId in_xid, Snapshot in_snapshot, SiftErrBuf *err)) { SIFT_LEAF_TRY(CheckForSerializableConflictOut(in_relation, in_xid, in_snapshot)); }
F2_LEAF(SiftStatus, sift_table_pg_serial_rel, (Relation in_relation, Snapshot in_snapshot, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		if (IsolationIsSerializable())
			PredicateLockRelation(in_relation, in_snapshot);
	); }
F2_LEAF(SiftStatus, sift_table_pg_serial_page, (Relation in_relation, BlockNumber in_block, Snapshot in_snapshot, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		if (IsolationIsSerializable())
			PredicateLockPage(in_relation, in_block, in_snapshot);
	); }
F2_LEAF(SiftStatus, sift_table_pg_gbuf_hold, (SiftF2GranuleBuf *in_granule, SiftF2GranuleBuf **out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = sift_f2_gbuf_hold(in_granule)); }
F2_LEAF(SiftStatus, sift_table_pg_pin_hold, (SiftF2PartPin *in_pin, SiftF2PartPin **out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = sift_f2_pin_hold(in_pin)); }
F2_LEAF(SiftStatus, sift_table_pg_gbuf_hold_ref, (SiftF2GranuleBuf *in_granule, SiftF2GranuleBuf **out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = sift_f2_gbuf_hold_ref(in_granule)); }
F2_LEAF(SiftStatus, sift_table_pg_rel_gone, (Oid in_oid, RelFileNumber in_number, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		HeapTuple tup = SearchSysCache1(RELOID, ObjectIdGetDatum(in_oid));
		*out_value = !HeapTupleIsValid(tup);
		if (!*out_value) {
			*out_value = ((Form_pg_class) GETSTRUCT(tup))->relfilenode != in_number;
			ReleaseSysCache(tup);
		}
	); }
F2_LEAF(SiftStatus, sift_table_pg_meta_shm, (Relation in_relation, const SiftColMetaPageData *in_page, uint64 *out_total, uint32 *out_visible, uint32 *out_frozen, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		SiftShmIndexMeta peek = sift_col_meta_shm(in_relation, in_page);
		*out_total = peek.vm_total_vblocks;
		*out_visible = peek.vm_all_visible_vblocks;
		*out_frozen = peek.vm_all_frozen_vblocks;
	); }
F2_LEAF(SiftStatus, sift_table_pg_pd_lock,
	(Relation in_relation, BlockNumber in_block, uint32 in_part, int *out_value, SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = sift_pd_lock_page(in_relation, in_block, in_part, SIFT_BUF_LOCK_SHARE));
}
F2_LEAF(SiftStatus, sift_table_pg_gbuf_lazy,
	(Relation in_relation,
	SiftF2Store *in_store, SiftF2PartPin *in_pin, uint32 in_granule, SiftF2GranuleBuf **out_value,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = sift_f2_gbuf_load_lazy(in_relation, in_store, in_pin, in_granule, CurrentMemoryContext));
}
F2_LEAF(SiftStatus, sift_table_pg_allocset, (MemoryContext in_parent, const char *in_name, MemoryContext *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = sift_mem_allocset_create(in_parent, in_name)); }
F2_LEAF(SiftStatus, sift_table_pg_upgrade_open, (Oid in_oid, Relation *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		sift_require_writable("sift.upgrade_table()");
		*out_value = sift_open_target(in_oid, AccessExclusiveLock, ACL_MAINTAIN);
		sift_tbl_require(*out_value);
	); }
F2_LEAF(SiftStatus, sift_table_pg_upgrade_peek, (Relation in_relation, uint64 *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		SiftMetaPeek p = sift_meta_peek_format(in_relation);
		*out_value = ((uint64) (uint32) p.status << 32) | (uint64) p.major;
	); }
F2_LEAF(SiftStatus, sift_table_pg_upgrade_major, (Relation in_relation, uint64 *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = (uint64) sift_meta_resolve_major(in_relation)); }
F2_LEAF(SiftStatus, sift_table_pg_upgrade_rewrite, (Relation in_relation, Oid in_oid, TransactionId in_oldest, double *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		char pers = in_relation->rd_rel->relpersistence;
		double rows = 0;
		sift_tbl_push_new_format(SIFT_FORMAT2_MAJOR);
		PG_TRY();
		{
			Oid nid = make_new_heap(in_oid, in_relation->rd_rel->reltablespace, in_relation->rd_rel->relam, pers, AccessExclusiveLock);
			Relation nr = table_open(nid, AccessExclusiveLock);
			rows = sift_tbl_f2_rewrite_rows(in_relation, nr, in_oldest);
			table_close(nr, NoLock);
			table_close(in_relation, NoLock);
			finish_heap_swap(in_oid, nid, false, false, false, true, SIFT_HEAP_SWAP_REINDEX_ARG in_oldest, GetOldestMultiXactId(), pers);
		}
		PG_FINALLY();
		{
			sift_tbl_pop_new_format();
		}
		PG_END_TRY();
		*out_value = rows;
	); }
F2_LEAF(SiftStatus, sift_table_pg_rel_natts, (Relation in_relation, uint64 *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = (uint64) RelationGetDescr(in_relation)->natts); }
F2_LEAF(SiftStatus, sift_table_pg_def_attr, (Relation in_relation, int in_number, uint64 *out_flags, const char **out_name, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(in_relation), in_number - 1);
		*out_flags =
			(att->attisdropped ? 1u : 0u) | (att->atthasmissing ? 2u : 0u) |
			(sift_f2_attr_has_leaf(att) ? 4u : 0u) |
			((att->atttypid == JSONBOID || sift_shred_array_elem_ok(get_element_type(att->atttypid))) ? 8u : 0u) |
			(((uint64) (uint32) sift_f2_kind_of_attribute(att)) << 8);
		if (out_name)
			*out_name = NameStr(att->attname);
	); }
F2_LEAF(SiftStatus, sift_table_pg_missing_cell,
	(Relation in_relation,
	const SiftF2Store *in_store, MemoryContext in_context, int in_number, bool in_copy,
	SiftCell *out_cell, bool *out_null, Datum *out_datum,
	SiftErrBuf *err)) {
	SIFT_LEAF_TRY(
		TupleDesc d = RelationGetDescr(in_relation);
		Form_pg_attribute at = TupleDescAttr(d, in_number - 1);
		Datum val = getmissingattr(d, in_number, out_null);
		if (!*out_null) {
			if (in_copy)
				val = datumCopy(val, at->attbyval, at->attlen);
			sift_f2_cell_of_datum(in_store, at, val, in_context, false, out_cell);
		}
		*out_datum = val;
	); }

typedef void (*SiftTablePathRow) (void *arg, const char *col, const char *path);
F2_LEAF(SiftStatus, sift_table_pg_table_paths, (Oid in_oid, SiftTablePathRow in_visit, void *in_arg, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		Oid nsp = get_namespace_oid("sift", true), roid = OidIsValid(nsp) ? get_relname_relid("table_paths", nsp) : InvalidOid;
		if (OidIsValid(roid)) {
			Relation pr = table_open(roid, AccessShareLock);
			ScanKeyData key;
			SysScanDesc scan;
			HeapTuple tup;
			ScanKeyInit(&key, 1, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(in_oid));
			scan = systable_beginscan(pr, InvalidOid, false, NULL, 1, &key);
			while (HeapTupleIsValid(tup = systable_getnext(scan))) {
				bool isn;
				Name nm = DatumGetName(heap_getattr(tup, 2, RelationGetDescr(pr), &isn));
				in_visit(in_arg, NameStr(*nm), TextDatumGetCString(heap_getattr(tup, 3, RelationGetDescr(pr), &isn)));
			}
			systable_endscan(scan);
			table_close(pr, AccessShareLock);
		}
	); }
F2_LEAF(SiftStatus, sift_table_pg_read_options, (Oid in_oid, SiftTblOptionVisit in_visit, void *in_arg, SiftErrBuf *err)) { SIFT_LEAF_TRY(sift_tbl_read_rows(in_oid, true, in_visit, in_arg)); }
F2_LEAF(SiftStatus, sift_table_pg_shred_for_paths, (Relation in_relation, MemoryContext in_context, const char *in_paths, bool in_keep, SiftColShredAdapter **out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		TupleDesc d = RelationGetDescr(in_relation);
		SiftColShredAdapter *sh = sift_col_shred_create_for(in_context, d, d->natts, in_paths);
		if (in_keep)
			sift_col_shred_keep_payloads(sh);
		*out_value = sh;
	); }
F2_LEAF(SiftStatus, sift_table_pg_vm_lock_share, (Relation in_relation, uint32 in_stripe, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		LOCKTAG tag;
		if (!f2_vm_rel_reg) {
			RegisterResourceReleaseCallback(f2_vmc_rel_cb, NULL);
			f2_vm_rel_reg = true;
		}
		SET_LOCKTAG_PAGE(tag, in_relation->rd_lockInfo.lockRelId.dbId, in_relation->rd_lockInfo.lockRelId.relId, SIFT_VM_LOCK_BASE + in_stripe);
		*out_value = !LockHeldByMe(&tag, ShareLock, false);
		if (*out_value)
			LockPage(in_relation, SIFT_VM_LOCK_BASE + in_stripe, ShareLock);
	); }
F2_LEAF(SiftStatus, sift_table_pg_vm_clear_one, (Relation in_relation, BlockNumber in_block, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		Buffer vmbuf = InvalidBuffer;
		RelationGetSmgr(in_relation)->smgr_cached_nblocks[VISIBILITYMAP_FORKNUM] = InvalidBlockNumber;
		if (visibilitymap_get_status(in_relation, in_block, &vmbuf) != 0)
			(void) sift_vm_apply_clear(in_relation, vmbuf, in_block);
		if (BufferIsValid(vmbuf))
			ReleaseBuffer(vmbuf);
	); }
F2_LEAF(SiftStatus, sift_table_pg_vm_forget, (Relation in_relation, SiftErrBuf *err)) { SIFT_LEAF_TRY(RelationGetSmgr(in_relation)->smgr_cached_nblocks[VISIBILITYMAP_FORKNUM] = InvalidBlockNumber); }
F2_LEAF(SiftStatus, sift_table_pg_vm_clear_words, (Relation in_relation, BlockNumber in_block, Buffer *in_buffer, const uint64 *in_words, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		CHECK_FOR_INTERRUPTS();
		(void) visibilitymap_get_status(in_relation, in_block, in_buffer);
		*out_value = BufferIsValid(*in_buffer);
		if (*out_value)
			sift_vm_apply_clear_words(in_relation, *in_buffer, in_words);
	); }
F2_LEAF(SiftStatus, sift_table_pg_vm_release, (Buffer *in_buffer, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		if (BufferIsValid(*in_buffer))
			ReleaseBuffer(*in_buffer);
	); }
F2_LEAF(SiftStatus, sift_table_pg_vm_page, (Relation in_relation, BlockNumber in_block, Buffer *out_buffer, Page *out_page, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		*out_buffer = InvalidBuffer;
		(void) visibilitymap_get_status(in_relation, in_block, out_buffer);
		*out_value = BufferIsValid(*out_buffer);
		if (*out_value)
			*out_page = BufferGetPage(*out_buffer);
	); }
F2_LEAF(SiftStatus, sift_table_pg_vm_try_lock, (Relation in_relation, uint32 in_stripe, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(*out_value = ConditionalLockPage(in_relation, SIFT_VM_LOCK_BASE + in_stripe, ExclusiveLock)); }
F2_LEAF(SiftStatus, sift_table_pg_vm_unlock, (Relation in_relation, uint32 in_stripe, SiftErrBuf *err)) { SIFT_LEAF_TRY(UnlockPage(in_relation, SIFT_VM_LOCK_BASE + in_stripe, ExclusiveLock)); }
F2_LEAF(SiftStatus, sift_table_pg_vm_set, (Relation in_relation, BlockNumber in_block, uint8 in_flags, uint32 in_horizon, const uint16 *in_idx, const uint64 *in_bits, int in_count, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		Buffer vb = InvalidBuffer;
		visibilitymap_pin(in_relation, in_block, &vb);
		(void) sift_vm_apply_set(in_relation, vb, in_flags, in_horizon, in_idx, in_bits, in_count);
		ReleaseBuffer(vb);
	); }
F2_LEAF(SiftStatus, sift_table_pg_vm_count, (Relation in_relation, uint64 *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		BlockNumber av = 0, af = 0;
		visibilitymap_count(in_relation, &av, &af);
		*out_value = ((uint64) af << 32) | (uint64) av;
	); }
F2_LEAF(SiftStatus, sift_table_pg_vm_warn,
	(Relation in_relation, SiftErrBuf *err)) {
	SIFT_LEAF_TRY(ereport(WARNING, (errmsg("the visibility map of \"%s\" is left as it was: the parts take more memory than this VACUUM has", RelationGetRelationName(in_relation)), errhint("Raise maintenance_work_mem."))));
}
F2_LEAF(SiftStatus, sift_table_pg_cd_env, (uint64 *out_compl, uint64 *out_pages, uint32 *out_nest, uint32 *out_holdoff, bool *out_serial, int64 *out_xmin, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		*out_compl = TransamVariables->xactCompletionCount;
		*out_pages = sift_xlog_pages_written;
		*out_nest = (uint32) GetCurrentTransactionNestLevel();
		*out_holdoff = InterruptHoldoffCount;
		*out_serial = IsolationIsSerializable();
		*out_xmin = (int64) TransactionXmin;
	); }
F2_LEAF(SiftStatus, sift_table_pg_cd_flag, (const char *in_name, bool *out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		*out_value = false;
#ifdef SIFT_TESTING
		*out_value = sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, in_name) != NULL;
#else
		(void) in_name;
#endif
	); }
F2_LEAF(SiftStatus, sift_table_pg_cd_fault, (SiftErrBuf *err)) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		sift_shm_manifest_test_postwal_fault();
#endif
	); }
F2_LEAF(SiftStatus, sift_table_pg_cd_visit, (uint32 in_id, SiftErrBuf *err)) { SIFT_LEAF_TRY(
#ifdef SIFT_TESTING
		static const SiftResourceId ids[] = {
			sift_resource_id(table_delta_lookup, col_delta_index_pages_visits, count),
			sift_resource_id(table_delta_lookup, col_delta_point_visits, count),
			sift_resource_id(table_delta_maintenance, col_delta_fold_gens_visits, count),
			sift_resource_id(col_granule_refresh, fold_idx_part_digest_visits, count),
			sift_resource_id(col_granule_refresh, fold_idx_state_visits, count),
			sift_resource_id(col_granule_refresh, fold_state_visits, count),
			sift_resource_id(col_granule_refresh, fold_part_digest_visits, count),
			sift_resource_id(table_delta_maintenance, fold_value_visits, count),
			sift_resource_id(table_delta_maintenance, carry_plan_visits, count),
			sift_resource_id(table_delta_maintenance, fold_page_visits, count),
			sift_resource_id(col_derived_inputs, directory_format_visits, count),
			sift_resource_id(col_derived_inputs, directory_add_visits, count),
			sift_resource_id(table_delta_lookup, build_run_visits, count),
			sift_resource_id(table_delta_lookup, matches_visits, count),
			sift_resource_id(table_delta_lookup, visit_page_visits, count),
			sift_resource_id(table_delta_lookup, visit_page_records, count),
			sift_resource_id(table_delta_lookup, visit_page_batches_skipped, count),
			sift_resource_id(table_delta_lookup, visit_page_granule_records, count),
			sift_resource_id(col_stage_update, flush_part_visits, count),
			sift_resource_id(col_preagg_overlay, stage_visits, count),
			sift_resource_id(col_delta_snapshot, subxact_visits, count),
			sift_resource_id(col_preagg_overlay, flush_visits, count),
			sift_resource_id(table_delta_maintenance, replace_segment_visits, count),
			sift_resource_id(table_visibility_probe, pd_pages_visits, count),
			sift_resource_id(table_visibility_probe, pd_next_visits, count),
			sift_resource_id(table_delta_maintenance, fold_store_new_visits, count),
			sift_resource_id(table_delta_maintenance, fold_store_free_visits, count),
			sift_resource_id(table_delta_maintenance, fold_lower_visits, count),
			sift_resource_id(table_delta_maintenance, fold_split_visits, count),
			sift_resource_id(col_derived_inputs, directory_widen_visits, count),
		};
		if (in_id < lengthof(ids))
			sift_phase_visit(ids[in_id]);
#else
		(void) in_id;
#endif
	); }
F2_LEAF(SiftStatus, sift_table_pg_cd_crash, (uint32 in_kind, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		if (in_kind == 0)
			SIFT_CRASH_POINT(f2_col_delta_post_append_pre_commit);
		else
			SIFT_CRASH_POINT(f2_col_delta_fold_pre_p2);
	); }
F2_LEAF(SiftStatus, sift_table_pg_cd_error, (Relation in_relation, uint32 in_kind, const char *in_msg, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		if (in_kind == 0)
			SIFT_CORRUPT(in_relation, "%s", in_msg);
		else if (in_kind == 1)
			SIFT_DAMAGE_OTHER_DATA(errmsg("%s", in_msg));
		else if (in_kind == 2)
			SIFT_INVARIANT(false, "%s", in_msg);
		else if (in_kind == 3)
			ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE), errmsg("sift table \"%s\": %s", RelationGetRelationName(in_relation), in_msg)));
		else
			ereport(ERROR, (errcode(in_kind == 4 ? ERRCODE_NO_DATA_FOUND : ERRCODE_DISK_FULL), errmsg(in_kind == 4 ? "%s" : "sift test: %s", in_msg)));
	); }
F2_LEAF(SiftStatus, sift_table_pg_cd_pack, (Relation in_relation, TupleTableSlot *in_slot, int in_number, const SiftF2Store *in_store, bool in_fits, SiftCell *out_cell, bool *out_too_big, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(in_relation), in_number - 1);
		Datum d = in_slot->tts_values[in_number - 1];
		*out_too_big = att->attlen <= 0 && (att->attlen == -1 ? toast_raw_datum_size(d) > SIFT_COL_DELTA_MAX_PAYLOAD : strlen(DatumGetCString(d)) + 1 > SIFT_COL_DELTA_MAX_PAYLOAD);
		if (in_fits && !*out_too_big)
			sift_f2_cell_of_datum(in_store, att, d, CurrentMemoryContext, false, out_cell);
	); }
F2_LEAF(SiftStatus, sift_table_pg_update_triggers,
	(Relation in_relation, bool *out_value, SiftErrBuf *err)) {
	SIFT_LEAF_TRY(*out_value = in_relation->trigdesc && (in_relation->trigdesc->trig_update_after_row || in_relation->trigdesc->trig_update_old_table || in_relation->trigdesc->trig_update_new_table));
}
F2_LEAF(SiftStatus, sift_table_pg_flush_open, (Relation in_relation, TupleTableSlot *in_fetched, TupleTableSlot *in_virtual, F2CdFbCtx **out_value, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		F2CdFbCtx *fb = palloc0(sizeof(*fb));
		fb->es = CreateExecutorState();
		fb->rri = makeNode(ResultRelInfo);
		fb->fs = in_fetched;
		fb->vs = in_virtual;
		InitResultRelInfo(fb->rri, in_relation, 1, NULL, 0);
		ExecOpenIndices(fb->rri, false);
		*out_value = fb;
	); }
F2_LEAF(SiftStatus, sift_table_pg_flush_insert, (F2CdFbCtx *in_ctx, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		if (in_ctx->rri->ri_NumIndices > 0)
			list_free(sift_exec_insert_index_tuples(in_ctx->rri, in_ctx->vs, in_ctx->es, false, false, NULL, NIL, false));
	); }
F2_LEAF(SiftStatus, sift_table_pg_flush_indexes, (F2CdFbCtx *in_ctx, Relation **out_indexes, uint32 *out_count, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		*out_indexes = in_ctx->rri->ri_IndexRelationDescs;
		*out_count = (uint32) in_ctx->rri->ri_NumIndices;
	); }
F2_LEAF(SiftStatus, sift_table_pg_flush_close, (F2CdFbCtx *in_ctx, SiftErrBuf *err)) { SIFT_LEAF_TRY(
		ExecCloseIndices(in_ctx->rri);
		FreeExecutorState(in_ctx->es);
	); }
typedef struct SiftTblSlot {
	VirtualTupleTableSlot base;
	uint64 state[3];
} SiftTblSlot;
StaticAssertDecl(sizeof(SiftTblSlot) - offsetof(SiftTblSlot, state) == 24, "SiftTblSlot tail layout must match Rust");
StaticAssertDecl(sizeof(SiftTblScan) - offsetof(SiftTblScan, ops) == 4392, "SiftTblScan tail layout must match Rust");
char *sift_tbl_compression_spec = "";
extern void sift_rs_f1_slot_release(TupleTableSlot *sl);
extern void sift_rs_f1_slot_clear(TupleTableSlot *sl);
extern void sift_rs_f1_slot_getsomeattrs(TupleTableSlot *sl, int natts);
extern Datum sift_rs_f1_slot_getsysattr(TupleTableSlot *sl, int attnum, bool *isnull);
extern bool sift_rs_f1_slot_is_curr(TupleTableSlot *sl);
extern void sift_rs_f1_slot_mat(TupleTableSlot *sl);
extern void sift_rs_f1_slot_cpy(TupleTableSlot *dst, TupleTableSlot *src);
extern HeapTuple sift_rs_f1_slot_htup(TupleTableSlot *sl);
extern MinimalTuple sift_rs_f1_slot_mtup(TupleTableSlot *sl, uint32 extra);
extern void sift_rs_f1_tbl_ins(Relation r, TupleTableSlot *sl, CommandId c, SiftTamOptions o, BulkInsertState b);
extern void sift_rs_f1_tbl_ins_spec(Relation r, TupleTableSlot *sl, CommandId c, SiftTamOptions o, BulkInsertState b, uint32 t);
extern void sift_rs_f1_tbl_multi_ins(Relation r, TupleTableSlot **sl, int n, CommandId c, SiftTamOptions o, BulkInsertState b);
extern void sift_rs_f1_tbl_finish_bulk(Relation r, SiftTamOptions o);
extern void sift_rs_f1_tbl_new_loc(Relation r, const RelFileLocator *n, char p, TransactionId *fx, MultiXactId *mm);
extern void sift_rs_f1_tbl_trunc(Relation r);
extern void sift_rs_f1_tbl_copy_data(Relation r, const RelFileLocator *n);
extern void sift_rs_f1_tbl_est_size(Relation r, int32 *aw, BlockNumber *p, double *t, double *av);
extern IndexFetchTableData *sift_rs_f1_index_fetch_begin(Relation r);
extern bool sift_tbl_scan_analyze_next_tuple_rs(TableScanDesc scan, double *lr, double *dr, TupleTableSlot *sl);
extern void sift_tbl_relation_copy_for_cluster_rs(Relation o, Relation n, Relation oi, TransactionId ox, TransactionId *xc, MultiXactId *mc, double *nt, double *tv, double *trd);
extern uint64 sift_f1_tbl_cache_oldest_cb(void *arg);
extern bool sift_f1_tbl_cache_evict_cb(void *arg);
extern const SiftCacheKind sift_f1_tbl_cache_kind;
extern void sift_tbl_f1_complete_spec_rs(Relation r, TupleTableSlot *sl, uint32 st, bool ok);
extern TM_Result sift_tbl_f1_tuple_delete_rs(Relation r, ItemPointer t, CommandId c, Snapshot s, Snapshot cc, bool w, TM_FailureData *f, bool cp);
extern TM_Result sift_tbl_f1_tuple_update_rs(Relation r, ItemPointer t, TupleTableSlot *sl, CommandId c, Snapshot s, Snapshot cc, bool w, TM_FailureData *f, LockTupleMode *lm, TU_UpdateIndexes *ui);
extern TM_Result sift_tbl_f1_tuple_lock_rs(Relation r, ItemPointer t, Snapshot s, TupleTableSlot *sl, CommandId c, LockTupleMode m, LockWaitPolicy wp, uint8 fl, TM_FailureData *f);
SIFT_TAM_DELETE_ADAPTER(sift_tbl_f1_tuple_delete_rs)
SIFT_TAM_UPDATE_ADAPTER(sift_tbl_f1_tuple_update_rs)
static TupleTableSlotOps sift_slot_ops;
const SiftCacheKind sift_f1_tbl_cache_kind = {"table_f1_store", sift_f1_tbl_cache_oldest_cb, sift_f1_tbl_cache_evict_cb, NULL};
const TupleTableSlotOps *sift_tbl_slot_ops(void) {
	return &sift_slot_ops;
}
static MinimalTuple slot_mtup_wrap(TupleTableSlot *sl SIFT_SLOT_COPY_EXTRA_PARAM) {
#if PG_VERSION_NUM >= 180000
	return sift_rs_f1_slot_mtup(sl, extra);
#else
	return sift_rs_f1_slot_mtup(sl, 0);
#endif
}
void sift_tbl_slot_init(void) {
	sift_slot_ops = TTSOpsVirtual;
	sift_slot_ops.base_slot_size = sizeof(SiftTblSlot);
	sift_slot_ops.release = sift_rs_f1_slot_release;
	sift_slot_ops.clear = sift_rs_f1_slot_clear;
	sift_slot_ops.getsomeattrs = sift_rs_f1_slot_getsomeattrs;
	sift_slot_ops.getsysattr = sift_rs_f1_slot_getsysattr;
	sift_slot_ops.is_current_xact_tuple = sift_rs_f1_slot_is_curr;
	sift_slot_ops.materialize = sift_rs_f1_slot_mat;
	sift_slot_ops.copyslot = sift_rs_f1_slot_cpy;
	sift_slot_ops.copy_heap_tuple = sift_rs_f1_slot_htup;
	sift_slot_ops.copy_minimal_tuple = slot_mtup_wrap;
}
static const TupleTableSlotOps *f1_slot_cbs(Relation rel pg_attribute_unused()) {
	return &sift_slot_ops;
}
static IndexFetchTableData *f1_fetch_begin(Relation r SIFT_TAM_FLAGS_PARAM) {
	return sift_rs_f1_index_fetch_begin(r);
}
static bool f1_ana_tup(TableScanDesc scan, SIFT_TAM_ANALYZE_XMIN double *lr, double *dr, TupleTableSlot *sl) {
	return sift_tbl_scan_analyze_next_tuple_rs(scan, lr, dr, sl);
}
static void f1_cluster_wrap(Relation o, Relation n, Relation oi, bool us pg_attribute_unused(), TransactionId ox, SIFT_TAM_CLUSTER_SNAPSHOT TransactionId *xc, MultiXactId *mc, double *nt, double *tv, double *trd) {
	sift_tbl_relation_copy_for_cluster_rs(o, n, oi, ox, xc, mc, nt, tv, trd);
}
void sift_tbl_f1_init(void) {
	sift_tbl_slot_init();
	sift_tbl_f1_cost_init();
}
const TableAmRoutine sift_tbl_f1_methods = {
	.type = T_TableAmRoutine,
	.slot_callbacks = f1_slot_cbs,
	.scan_begin = sift_tbl_scan_begin,
	.scan_end = sift_tbl_scan_end,
	.scan_rescan = sift_tbl_scan_rescan,
	.scan_getnextslot = sift_tbl_scan_getnextslot,
	.scan_set_tidrange = sift_tbl_scan_set_tidrange,
	.scan_getnextslot_tidrange = sift_tbl_scan_getnextslot,
	.parallelscan_estimate = sift_tbl_parallelscan_estimate,
	.parallelscan_initialize = sift_tbl_parallelscan_initialize,
	.parallelscan_reinitialize = sift_tbl_parallelscan_reinitialize,
	.index_fetch_begin = f1_fetch_begin,
	.index_fetch_reset = sift_tbl_index_fetch_reset,
	.index_fetch_end = sift_tbl_index_fetch_end,
	.index_fetch_tuple = sift_tbl_index_fetch_tuple,
	.tuple_fetch_row_version = sift_tbl_tuple_fetch_row_version,
	.tuple_tid_valid = sift_tbl_tuple_tid_valid,
	.tuple_get_latest_tid = sift_tbl_tuple_get_latest_tid,
	.tuple_satisfies_snapshot = sift_tbl_tuple_satisfies_snapshot,
	.index_delete_tuples = sift_tbl_index_delete_tuples,
	.tuple_insert = sift_rs_f1_tbl_ins,
	.tuple_insert_speculative = sift_rs_f1_tbl_ins_spec,
	.tuple_complete_speculative = sift_tbl_f1_complete_spec_rs,
	.multi_insert = sift_rs_f1_tbl_multi_ins,
	.tuple_delete = SIFT_TAM(sift_tbl_f1_tuple_delete_rs),
	.tuple_update = SIFT_TAM(sift_tbl_f1_tuple_update_rs),
	.tuple_lock = sift_tbl_f1_tuple_lock_rs,
	.finish_bulk_insert = sift_rs_f1_tbl_finish_bulk,
	.relation_set_new_filelocator = sift_rs_f1_tbl_new_loc,
	.relation_nontransactional_truncate = sift_rs_f1_tbl_trunc,
	.relation_copy_data = sift_rs_f1_tbl_copy_data,
	.relation_copy_for_cluster = f1_cluster_wrap,
	.relation_vacuum = sift_tbl_relation_vacuum,
	.scan_analyze_next_block = sift_tbl_scan_analyze_next_block,
	.scan_analyze_next_tuple = f1_ana_tup,
	.index_build_range_scan = sift_tbl_index_build_range_scan,
	.index_validate_scan = sift_tbl_index_validate_scan,
	.relation_estimate_size = sift_rs_f1_tbl_est_size,
	SIFT_TAM_BITMAP_TUPLE(sift_tbl_scan_bitmap_next_tuple).scan_sample_next_block = sift_tbl_scan_sample_next_block,
	.scan_sample_next_tuple = sift_tbl_scan_sample_next_tuple,
};
