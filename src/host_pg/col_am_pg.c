/*
 * src/host_pg/col_am_pg.c - PostgreSQL AM bridge, executor hooks, and trigger/IOSS host for sift_col.
 */
#include "host_pg/col_f1_rs.h"
#include "access/reloptions.h"
#include "catalog/pg_index.h"
#include "col/am/conn_route.h"
#include "col/am/int.h"
#include "col/f2/kll/kll.h"
#include "col/f2/lookup/decl.h"
#include "col/track_hear.h"
#include "core/check.h"
#include "core/derived.h"
#include "core/sql/api.h"
#include "table/dispatch.h"
#include "catalog/pg_trigger.h"
#include "commands/trigger.h"
#include "storage/sinval.h"
#include "col/am/track.h"
#include "table/f2/slot.h"
const char *sift_key_order_parse(const char *text, SiftKeyOrderItem *items, int *n, bool table) { CF_RET(NULL, const char *, NULL, sift_rs_key_order_parse(text, items, n, table,&_cf_o, &_sift_eb)); }
bool sift_attr_is_fk(Relation heap, AttrNumber attno) {
	ListCell *lc;
	foreach(lc, RelationGetFKeyList(heap)) {
		const ForeignKeyCacheInfo *fk = lfirst(lc);
		for (int i = 0; i < fk->nkeys; i++)
			if (fk->conkey[i] == attno)
				return true;
	}
	return false;
}
bool sift_attr_is_unique(Relation heap, AttrNumber attno) {
	bool found = false;
	ListCell *lc;
	foreach(lc, RelationGetIndexList(heap)) {
		HeapTuple t = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(lfirst_oid(lc)));
		Form_pg_index ix;
		if (!HeapTupleIsValid(t))
			continue;
		ix = (Form_pg_index) GETSTRUCT(t);
		found |= ix->indisunique && ix->indnatts == 1 && ix->indkey.values[0] == attno && heap_attisnull(t, Anum_pg_index_indpred, NULL);
		ReleaseSysCache(t);
	}
	return found;
}
static ExecutorStart_hook_type prev_col_executor_start;
static ExecutorFinish_hook_type prev_col_executor_finish;
static void col_executor_start(QueryDesc *queryDesc, int eflags) {
	if (prev_col_executor_start)
		prev_col_executor_start(queryDesc, eflags);
	else
		standard_ExecutorStart(queryDesc, eflags);
	if (!(eflags & EXEC_FLAG_EXPLAIN_ONLY)) {
		sift_col_ioss_want(queryDesc);
		if (queryDesc->plannedstmt->parallelModeNeeded)
			sift_col_flush_held();
		sift_col_stmt_start(queryDesc);
	}
}
static void col_executor_finish(QueryDesc *queryDesc) {
	sift_col_stmt_finish(queryDesc);
	if (prev_col_executor_finish)
		prev_col_executor_finish(queryDesc);
	else
		standard_ExecutorFinish(queryDesc);
}
void sift_col_executor_init(void) {
	prev_col_executor_start = ExecutorStart_hook;
	ExecutorStart_hook = col_executor_start;
	prev_col_executor_finish = ExecutorFinish_hook;
	ExecutorFinish_hook = col_executor_finish;
}
const SiftColOptions *sift_col_options(Relation index) {
	static SiftColOptions defaults = {
		.compact_l0_threshold = -1, .dead_scale_factor = -1, .write_buffer_limit = SIFT_DEFAULT_WRITE_BUFFER_LIMIT,
		.dead_rewrite_pct = SIFT_COL_DEAD_AUTO, .rollup_on_demand = true, .vacuum_truncate = true,
		.cluster_advice = true, .dict_lookup = SIFT_COL_DICT_AUTO, .cube_minmax = true, .key_table = true,
		.superunit = SIFT_SUPER_DEFAULT_FAN
	};
	if (index->rd_options)
		return (const SiftColOptions *) index->rd_options;
	defaults.write_buffer_limit = (int) sift_limit(write_buffer_kb, SIFT_DEFAULT_WRITE_BUFFER_LIMIT);
	return &defaults;
}
COL_OPT_STR(sift_col_options_paths_raw, paths, "")
COL_OPT_STR(sift_col_options_compression, compression, "")
COL_OPT_STR(sift_col_options_preagg, preagg, "")
COL_OPT_STR(sift_col_options_buckets, buckets, "")
COL_OPT_STR(sift_col_options_key_columns, key_columns, NULL)
COL_OPT_STR(sift_col_options_count_columns, count_columns, "")
COL_OPT_STR(sift_col_options_point_tid_columns, point_tid_columns, "")
COL_OPT_STR(sift_col_options_key_order, key_order, "")
COL_OPT_STR(sift_col_options_connect, connect, "")
COL_OPT_STR(sift_col_options_scope, scope, "")
COL_OPT_STR(sift_col_options_time_slice, time_slice, "")
bool sift_col_paths_unresolved(Relation index) { return sift_rs_col_paths_unresolved(sift_col_options_paths_raw(index)); }
bool sift_col_paths_redecide(Relation index) {
	if (!sift_col_paths_unresolved(index))
		return false;
	for (int i = 0; i < IndexRelationGetNumberOfAttributes(index); i++)
		if (TupleDescAttr(RelationGetDescr(index), i)->atttypid == JSONBOID)
			return true;
	return false;
}
const char *sift_col_options_paths(Relation index) { return sift_rs_col_paths_strip(sift_col_options_paths_raw(index)); }
void sift_col_parse_compression(Relation index, char **names, int n, SiftCcPolicy *policies) {
	const char *opt = sift_col_options_compression(index);
	SiftCcPolicy *dst = policies ? policies : palloc(sizeof(SiftCcPolicy) * Max(n, 1));
	const char *err = sift_cc_policy_for_columns(opt, (const char *const *) names, n, dst, NULL);
	if (!policies)
		pfree(dst);
	if (err)
		sift_col_option_error("compression", opt, err);
}
uint32 sift_col_sketch_columns(const char *sketches, SiftKllSpecCol *cols) {
	uint32 n = 0;
	const char *err = sift_kll_spec_parse(sketches, cols, 2 * SIFT_KLL_COLUMNS_PER_PART, &n);
	bool flags[2 * SIFT_KLL_COLUMNS_PER_PART];
	uint16 ks[2 * SIFT_KLL_COLUMNS_PER_PART];
	if (err)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("invalid sketches option \"%s\": %s", sketches, err)));
	for (uint32 i = 0; i < n; i++) {
		flags[i] = cols[i].kll;
		ks[i] = cols[i].k;
	}
	SIFT_RS_CALL(NULL, sift_rs_col_sketch_validate(n, flags, ks, &_sift_eb));
	return n;
}
bool sift_col_track_ctid(Relation index) { return sift_rs_col_track_ctid(sift_col_ops(index)->tracks_addresses, sift_col_options_row_key(index)); }
void sift_col_alter_check(Relation index, Datum before) {
	if (!sift_col_is_index(index))
		return;
	if (RelationGetNumberOfBlocks(index) == 0)
		sift_col_track_reconcile(index);
	else
		sift_col_ops(index)->alter_check(index, before);
}
void sift_col_alter_reconcile(Relation index) {
	const SiftColFormatOps *ops = sift_col_ops(index);
	Relation heap;
	SiftListLookupSource lookup = sift_list_lookup_source(index);
	sift_col_row_key_check(index);
	sift_scope_journal_alter(index);
	sift_col_track_reconcile(index);
	heap = sift_col_open_heap_briefly(index, AccessShareLock, "resolve its connections and scopes");
	sift_conn_route_alter(heap, index);
	sift_derived_check_base_alter(heap, index);
	sift_scope_alter(heap, index);
	sift_list_lookup_ddl(&lookup);
	table_close(heap, NoLock);
	if (sift_col_rel(index)->stale && (ops->take_leaves == NULL || !ops->take_leaves(index)))
		sift_lane_alter_refuse(index, "column definitions");
}
bool sift_col_options_key_order_auto(Relation index) { return sift_rs_col_key_order_auto(sift_col_options_key_order(index)); }
const char *sift_col_options_row_key(Relation index) {
	const SiftColOptions *o = sift_col_options(index);
	return o->track_changes ? (const char *) o + o->track_changes : "auto";
}
bool sift_col_is_scope_journal(Relation index) { return sift_rs_col_is_scope_journal(sift_col_options_row_key(index), sift_col_options_connect(index)); }
const char *sift_col_options_key_cut(Relation index) {
	const SiftColOptions *o = sift_col_options(index);
	const char *v = o->key_cut ? (const char *) o + o->key_cut : o->ko_key ? (const char *) o + o->ko_key : "";
	return sift_rs_col_key_cut_strip(v);
}
bool sift_col_options_key_cut_auto(Relation index) {
	const SiftColOptions *o = sift_col_options(index);
	return sift_rs_col_key_cut_auto(o->key_cut, o->ko_key, o->key_cut ? (const char *) o + o->key_cut : NULL);
}
PG_FUNCTION_INFO_V1(sift_col_tracking);
PG_FUNCTION_INFO_V1(sift_col_refresh);
PG_FUNCTION_INFO_V1(sift_col_clustering);
PG_FUNCTION_INFO_V1(sift_index_choices);
static uint16 sql_table_major(Oid relid) {
	Relation rel = try_relation_open(relid, AccessShareLock);
	uint16 major = 0;
	if (rel == NULL)
		return 0;
	if (rel->rd_rel->relkind != RELKIND_INDEX && sift_tbl_is_table(rel))
		major = sift_meta_resolve_major(rel);
	relation_close(rel, AccessShareLock);
	return major;
}
static const SiftColFormatOps *sql_ops_of_index(Oid indexoid) {
	bool derived = sift_am_oid_is_derived(sift_relid_relam(indexoid));
	uint16 idx_maj = derived ? 0 : sift_col_index_oid_format(indexoid);
	uint16 tbl_maj = !derived && idx_maj == 0 ? sql_table_major(indexoid) : 0;
	return sift_col_ops_of_major(sift_rs_col_sql_resolve_major(derived, idx_maj, tbl_maj, SIFT_FORMAT_MAJOR, SIFT_FORMAT2_MAJOR));
}
static void sql_require_acl(Oid relid, SiftColSqlFn fn) {
	SiftApiAm am;
	if (get_rel_relkind(relid) == '\0' || !sift_api_am_by_oid(get_rel_relam(relid), &am))
		return;
	if (sift_rs_col_sql_requires_maintain((int) fn))
		sift_check_maintain(relid);
	else
		sift_check_inspect(relid);
}
static Datum sql_dispatch(SiftColSqlFn fn, FunctionCallInfo fcinfo) {
	Oid relid = PG_GETARG_OID(0);
	SiftErrCtx ctx;
	const SiftColFormatOps *ops;
	sql_require_acl(relid, fn);
	if (fn == SIFT_SQL_SECTIONS && sift_am_oid_is_derived(sift_relid_relam(relid)))
		return sift_col_ops_of_major(SIFT_FORMAT2_MAJOR)->sql(fn, fcinfo);
	sift_errctx_push_diagnostic(&ctx, relid);
	ops = sql_ops_of_index(relid);
	sift_errctx_pop(&ctx);
	return ops->sql(fn, fcinfo);
}
static Relation sql_open_stored(Oid relid, SiftColSqlFn fn) {
	Relation rel;
	if (fn == SIFT_SQL_CHOICES)
		LockRelationOid(relid, AccessShareLock);
	else if (!ConditionalLockRelationOid(relid, AccessShareLock))
		return NULL;
	rel = try_relation_open(relid, NoLock);
	if (rel == NULL)
		UnlockRelationOid(relid, AccessShareLock);
	return rel;
}
static Datum sql_dispatch_stored(SiftColSqlFn fn, FunctionCallInfo fcinfo) {
	Oid relid = PG_GETARG_OID(0);
	Relation rel;
	uint16 major = SIFT_FORMAT_MAJOR;
	SiftApiAm am;
	SiftErrCtx ctx;
	Datum result;
	sql_require_acl(relid, fn);
	rel = sql_open_stored(relid, fn);
	if (rel == NULL && fn != SIFT_SQL_CHOICES) {
		sift_inspect_expect(relid, NULL, NULL);
		PG_RETURN_NULL();
	}
	sift_errctx_push_diagnostic(&ctx, relid);
	if (rel != NULL) {
		if (sift_api_am_of(rel, &am) && am != SIFT_API_BM25) {
			if (fn == SIFT_SQL_CHOICES && sift_api_am_is_derived(am))
				ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is a %s index", RelationGetRelationName(rel), sift_api_am_name(am))));
			if (RELKIND_HAS_STORAGE(rel->rd_rel->relkind)) {
				SiftMetaPeek peek = sift_meta_peek_format(rel);
				if (peek.status == SIFT_FMT_KNOWN)
					major = peek.major;
			}
		}
		relation_close(rel, AccessShareLock);
	}
	result = sift_col_ops_of_major(major)->sql(fn, fcinfo);
	sift_errctx_pop(&ctx);
	return result;
}
typedef struct SqlOpsOf {
	Oid indexoid;
	const SiftColFormatOps *ops;
} SqlOpsOf;
static void sql_resolve_ops(void *arg) { ((SqlOpsOf *) arg)->ops = sql_ops_of_index(((SqlOpsOf *) arg)->indexoid); }
void sift_col_check(SiftCheck *ck, Oid indexoid, bool heapallindexed) {
	SiftErrCtx ctx;
	SqlOpsOf o = {.indexoid = indexoid};
	bool resolved;
	sift_inspect_expect(indexoid, "sift_col", NULL);
	sift_check_maintain(indexoid);
	sift_errctx_push_diagnostic(&ctx, indexoid);
	resolved = sift_check_step(ck, SIFT_CHECK_WHOLE, sql_resolve_ops, &o);
	sift_errctx_pop(&ctx);
	if (resolved)
		o.ops->check(ck, indexoid, heapallindexed);
}
#define SIFT_SQL_ENTRY(name, fn) \
	extern PGDLLEXPORT Datum name(PG_FUNCTION_ARGS); \
	Datum name(PG_FUNCTION_ARGS) { return sql_dispatch(fn, fcinfo); }
Datum sift_index_choices(PG_FUNCTION_ARGS) { return sql_dispatch_stored(SIFT_SQL_CHOICES, fcinfo); }
SIFT_SQL_ENTRY(sift_col_sections, SIFT_SQL_SECTIONS)
Datum sift_worker_state(PG_FUNCTION_ARGS) {
	if (PG_ARGISNULL(0) || !OidIsValid(PG_GETARG_OID(0)))
		PG_RETURN_NULL();
	if (sift_am_oid_is_derived(sift_relid_relam(PG_GETARG_OID(0))))
		return sql_dispatch_stored(SIFT_SQL_WORKER_STATE, fcinfo);
	return sql_dispatch(SIFT_SQL_WORKER_STATE, fcinfo);
}
SIFT_SQL_ENTRY(sift_col_space, SIFT_SQL_SPACE)
SIFT_SQL_ENTRY(sift_col_extents, SIFT_SQL_EXTENTS)
SIFT_SQL_ENTRY(sift_col_shrink_history, SIFT_SQL_SHRINK_HISTORY)
SIFT_SQL_ENTRY(sift_col_index_info, SIFT_SQL_INDEX_INFO)
SIFT_SQL_ENTRY(sift_col_segments, SIFT_SQL_SEGMENTS)
SIFT_SQL_ENTRY(sift_col_leaves, SIFT_SQL_LEAVES)
SIFT_SQL_ENTRY(sift_col_verify, SIFT_SQL_VERIFY)
SIFT_SQL_ENTRY(sift_col_maintain, SIFT_SQL_MAINTAIN)
SIFT_SQL_ENTRY(sift_col_maintenance_due, SIFT_SQL_MAINTENANCE_DUE)
SIFT_SQL_ENTRY(sift_col_maintenance_status, SIFT_SQL_MAINTENANCE_STATUS)
SIFT_SQL_ENTRY(sift_col_tracking, SIFT_SQL_TRACKING)
SIFT_SQL_ENTRY(sift_col_clustering, SIFT_SQL_CLUSTERING)
Datum sift_worker_history(PG_FUNCTION_ARGS) { return sql_dispatch_stored(SIFT_SQL_WORKER_HISTORY, fcinfo); }
Datum sift_col_refresh(PG_FUNCTION_ARGS) {
	if (PG_ARGISNULL(0))
		PG_RETURN_NULL();
	return sql_dispatch(SIFT_SQL_REFRESH, fcinfo);
}
PG_FUNCTION_INFO_V1(sift_col_track_old_rows);
static MemoryContext served_cx;
static bool track_hooked;
static void track_inval_cb(Datum arg pg_attribute_unused(), int cacheid pg_attribute_unused(), uint32 hv pg_attribute_unused()) { sift_rs_col_track_bump_gen(); }
static void track_subxact_cb(SubXactEvent ev, SubTransactionId sub pg_attribute_unused(), SubTransactionId par pg_attribute_unused(), void *arg pg_attribute_unused()) {
	if (ev == SUBXACT_EVENT_ABORT_SUB)
		sift_rs_col_track_bump_gen();
}
static void track_xact_cb(XactEvent ev, void *arg pg_attribute_unused()) {
	if (served_cx == NULL || !sift_rs_col_track_is_xact_end((int) ev))
		return;
	sift_rs_col_track_end_xact();
	MemoryContextDelete(served_cx);
	served_cx = NULL;
}
static const SiftColFormatOps *served_ops(Oid indexoid) {
	Relation index = OidIsValid(indexoid) && sift_col_track_index_live(indexoid) ? try_index_open(indexoid, AccessShareLock) : NULL;
	const SiftColFormatOps *ops = sift_col_ops_of_major(SIFT_FORMAT_MAJOR);
	if (index == NULL)
		return ops;
	if (index->rd_rel->relam == sift_col_am_oid())
		ops = sift_index_quarantined(index) ? NULL : sift_col_ops(index);
	index_close(index, AccessShareLock);
	return ops;
}
SiftColTrackEntry *sift_col_track_entry(Oid trigger) {
	bool needs = false;
	uint64 gen = 0;
	SiftColTrackEntry *entry;
	if (!track_hooked) {
		sift_syscache_register(RELOID, track_inval_cb, (Datum) 0);
		sift_xact_callback(track_xact_cb, NULL);
		sift_subxact_callback(track_subxact_cb, NULL);
		track_hooked = true;
	}
	sift_xact_touch();
	if (served_cx == NULL)
		served_cx = AllocSetContextCreate(TopTransactionContext, "sift_col track cache", ALLOCSET_SMALL_SIZES);
	entry = sift_rs_col_track_get(trigger, SharedInvalidMessageCounter, &needs, &gen);
	if (needs) {
		Oid index = sift_col_track_trigger_index(trigger);
		entry->index = index;
		entry->ops = served_ops(index);
		entry->generation = gen;
#ifdef SIFT_TESTING
		entry->muted = false;
#endif
		if (entry->cx == NULL)
			entry->cx = AllocSetContextCreate(served_cx, "sift_col track trigger", ALLOCSET_SMALL_SIZES);
	}
	return entry;
}
Datum sift_col_track_old_rows(PG_FUNCTION_ARGS) {
	TriggerData *td = (TriggerData *) fcinfo->context;
	const SiftColFormatOps *ops = CALLED_AS_TRIGGER(fcinfo) ? sift_col_track_entry(td->tg_trigger->tgoid)->ops : &sift_col_f1_ops;
	if (ops == NULL)
		ops = sift_col_ops_of_major(TRIGGER_FIRED_FOR_ROW(td->tg_event) ? SIFT_FORMAT2_MAJOR : SIFT_FORMAT_MAJOR);
	return ops->track_trigger(fcinfo);
}
void sift_col_track_reconcile(Relation index) { sift_col_ops(index)->track_reconcile(index); }
bool sift_col_track_index_live(Oid indexoid) {
	HeapTuple tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(indexoid));
	bool live = HeapTupleIsValid(tup) && ((Form_pg_index) GETSTRUCT(tup))->indislive;
	if (HeapTupleIsValid(tup))
		ReleaseSysCache(tup);
	return live;
}
OffsetNumber sift_chain_root(SiftChainRoots *memo, Relation heap, ItemPointer tid) {
	BlockNumber blk = ItemPointerGetBlockNumber(tid);
	CommandId cid = GetCurrentCommandId(false);
	OffsetNumber root;
	if (!sift_rs_col_chain_root_hit(memo->roots_read, memo->rel, RelationGetRelid(heap), memo->relnumber, heap->rd_locator.relNumber, memo->blk, blk, memo->cid, cid)) {
		Buffer buf = ReadBuffer(heap, blk);
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		heap_get_root_tuples(BufferGetPage(buf), memo->roots);
		UnlockReleaseBuffer(buf);
		memo->rel = RelationGetRelid(heap);
		memo->relnumber = heap->rd_locator.relNumber;
		memo->blk = blk;
		memo->cid = cid;
		memo->roots_read = true;
	}
	root = memo->roots[ItemPointerGetOffsetNumber(tid) - 1];
	return OffsetNumberIsValid(root) ? root : ItemPointerGetOffsetNumber(tid);
}
typedef struct IossWant {
	PlanState *ps;
	Bitmapset *want;
	bool project, ordered, ordpair, taken;
	MemoryContextCallback gone;
} IossWant;
static ExecProcNodeMtd ioss_real;
static void *ioss_get_ps(const void *w) { return ((const IossWant *) w)->ps; }
static void ioss_query_done(void *arg) { sift_rs_ioss_remove(arg); }
static TupleTableSlot *ioss_first(PlanState *ps) {
	IossWant *mine = sift_rs_ioss_take_for_ps(ps, ioss_get_ps);
	void *outer;
	TupleTableSlot *slot;
	if (ps->ExecProcNode == ioss_first)
		ps->ExecProcNode = ioss_real;
	if (ps->ExecProcNodeReal == ioss_first)
		ps->ExecProcNodeReal = ioss_real;
	if (mine == NULL)
		return ioss_real(ps);
	outer = sift_rs_ioss_swap_cur(mine);
	PG_TRY();
	{
		slot = ioss_real(ps);
	}
	PG_FINALLY();
	{
		(void) sift_rs_ioss_swap_cur(outer);
	}
	PG_END_TRY();
	return slot;
}
static void
f2_slot_apply_want(PlanState *ps, const PlannedStmt *stmt) {
	ScanState  *ss;
	Scan	   *scan;
	Bitmapset  *attrs = NULL;
	Bitmapset  *want = NULL;
	int			x = -1;
	if (stmt == NULL || stmt->commandType != CMD_SELECT || stmt->rowMarks != NIL ||
		ps->ps_ProjInfo == NULL || ps->subPlan != NIL || ps->initPlan != NIL)
		return;
	if (!IsA(ps, IndexScanState) && !IsA(ps, BitmapHeapScanState))
		return;
	ss = (ScanState *) ps;
	if (ss->ss_ScanTupleSlot == NULL || ss->ss_ScanTupleSlot->tts_ops != sift_f2_slot_ops())
		return;
	scan = (Scan *) ps->plan;
	pull_varattnos((Node *) scan->plan.targetlist, scan->scanrelid, &attrs);
	pull_varattnos((Node *) scan->plan.qual, scan->scanrelid, &attrs);
	if (IsA(ps, IndexScanState)) {
		IndexScan  *is = (IndexScan *) scan;
		pull_varattnos((Node *) is->indexqualorig, scan->scanrelid, &attrs);
		pull_varattnos((Node *) is->indexorderbyorig, scan->scanrelid, &attrs);
	}
	else if (IsA(ps, BitmapHeapScanState)) {
		BitmapHeapScan *bhs = (BitmapHeapScan *) scan;
		pull_varattnos((Node *) bhs->bitmapqualorig, scan->scanrelid, &attrs);
	}
	if (bms_is_member(0 - FirstLowInvalidHeapAttributeNumber, attrs)) {
		bms_free(attrs);
		return;
	}
	while ((x = bms_next_member(attrs, x)) >= 0) {
		AttrNumber	a = x + FirstLowInvalidHeapAttributeNumber;
		if (a > 0)
			want = bms_add_member(want, a);
	}
	sift_f2_slot_set_want(ss->ss_ScanTupleSlot, want);
	bms_free(want);
	bms_free(attrs);
}
static bool ioss_walk(PlanState *ps, void *context) {
	f2_slot_apply_want(ps, (const PlannedStmt *) context);
	if (IsA(ps, IndexOnlyScanState)) {
		IndexOnlyScanState *is = (IndexOnlyScanState *) ps;
		IndexOnlyScan *plan = (IndexOnlyScan *) ps->plan;
		if (is->ioss_ScanDesc == NULL && is->ioss_RelationDesc->rd_rel->relam == sift_col_am_oid() && (ioss_real == NULL || ioss_real == ps->ExecProcNodeReal)) {
			Bitmapset *attrs = NULL;
			MemoryContext old = MemoryContextSwitchTo(ps->state->es_query_cxt);
			IossWant *w = palloc0(sizeof(IossWant));
			int x = -1;
			w->ps = ps;
			w->project = true;
			w->ordpair = plan->indextlist != NIL && ((TargetEntry *) linitial(plan->indextlist))->resname != NULL && strcmp(((TargetEntry *) linitial(plan->indextlist))->resname, COL_ORDERED_PAIR_MARK) == 0;
			w->ordered = w->ordpair || (plan->indextlist != NIL && ((TargetEntry *) linitial(plan->indextlist))->resname != NULL && strcmp(((TargetEntry *) linitial(plan->indextlist))->resname, COL_ORDERED_MARK) == 0);
			pull_varattnos((Node *) plan->scan.plan.targetlist, INDEX_VAR, &attrs);
			pull_varattnos((Node *) plan->scan.plan.qual, INDEX_VAR, &attrs);
			pull_varattnos((Node *) plan->recheckqual, INDEX_VAR, &attrs);
			while ((x = bms_next_member(attrs, x)) >= 0) {
				AttrNumber a = x + FirstLowInvalidHeapAttributeNumber;
				w->project &= a > 0;
				w->want = bms_add_member(w->want, a);
			}
			if (w->ordered) {
				bms_free(w->want);
				w->want = bms_make_singleton(1);
				if (w->ordpair)
					w->want = bms_add_member(w->want, 2);
				w->project = true;
			}
			sift_rs_ioss_add(w);
			w->gone = (MemoryContextCallback) {ioss_query_done, w, NULL};
			MemoryContextRegisterResetCallback(ps->state->es_query_cxt, &w->gone);
			MemoryContextSwitchTo(old);
			bms_free(attrs);
			ioss_real = ps->ExecProcNodeReal;
			ps->ExecProcNodeReal = ioss_first;
		}
	}
	return planstate_tree_walker(ps, ioss_walk, context);
}
void sift_col_ioss_want(QueryDesc *queryDesc) { (void) ioss_walk(queryDesc->planstate, queryDesc->plannedstmt); }
bool sift_col_ioss_take(Relation index, bool *ordered, bool *ordpair, Bitmapset **want) {
	IossWant *cur = sift_rs_ioss_cur();
	*ordered = *ordpair = false;
	*want = NULL;
	if (cur == NULL || cur->taken || ((IndexOnlyScanState *) cur->ps)->ioss_RelationDesc != index)
		return false;
	cur->taken = true;
	*ordered = cur->ordered;
	*ordpair = cur->ordpair;
	*want = bms_copy(cur->want);
	return cur->project;
}
bool sift_col_key_order_auto_pending(Relation index) { return sift_rs_col_key_order_auto_pending(sift_col_options_key_order(index)); }
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_ioss_pending);
Datum sift_test_col_ioss_pending(PG_FUNCTION_ARGS) { PG_RETURN_INT32(sift_rs_ioss_pending_len()); }
#endif
