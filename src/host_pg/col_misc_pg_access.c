/*
 * src/host_pg/col_misc_pg_access.c - Thin PG AM/relopt/executor/SQL trampolines and flat
 * SIFT_HOST_TRY PG leaf dispatchers for col admin, AM, track-hear, and names/suggest.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "bm25/am.h"
#include "access/visibilitymap.h"
#include "catalog/pg_am.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_subscription_rel.h"
#include "catalog/pg_trigger.h"
#include "col/am/conn_route.h"
#include "col/am/int.h"
#include "col/am/preds.h"
#include "col/f1/build.h"
#include "col/f2/lookup/decl.h"
#include "col/names.h"
#include "col/track_hear.h"
#include "commands/event_trigger.h"
#include "commands/extension.h"
#include "commands/tablecmds.h"
#include "core/check.h"
#include "core/derived.h"
#include "core/maint/options.h"
#include "core/sql/api.h"
#include "executor/spi.h"
#include "parser/parse_clause.h"
#include "parser/parse_collate.h"
#include "parser/parse_relation.h"
#include "table/f2/slot.h"
#include "table/utility/build.h"
#include "tcop/pquery.h"
#include "utils/typcache.h"
#include "utils/rls.h"
#include "utils/varlena.h"

#define HEAR_NAME_MAX (NAMEDATALEN - 1 - (1 + 10))
#define J_OF(idx) (sift_col_ops(idx)->journal)
#define SCAN_OPS(scan) (((SiftColScanHeader *) (scan)->opaque)->ops)
#define SAMPLE_CHUNKS 16
#define CHUNK_BLOCKS 32

int sift_col_unit_rows = 0;
Oid sift_col_building = InvalidOid;
static relopt_kind col_relopt_kind;
static MemoryContextCallback plan_memo_cb = {.func = sift_rs_col_plan_memo_reset};
static MemoryContext served_cx;
static bool track_hooked;
static ExecutorStart_hook_type prev_col_executor_start;
static ExecutorFinish_hook_type prev_col_executor_finish;
static ExecProcNodeMtd ioss_real;

typedef struct CDefPair {
	const char *name, *val;
} CDefPair;
typedef struct CScanKeyView {
	int sk_flags;
	AttrNumber sk_attno;
	StrategyNumber sk_strategy;
	Oid sk_subtype, sk_collation;
	Datum sk_argument;
	Oid coltype, argtype;
	int32 typmod, att_typmod;
	bool is_range_type;
} CScanKeyView;
typedef struct IossWant {
	PlanState *ps;
	Bitmapset *want;
	bool project, ordered, ordpair, taken;
	MemoryContextCallback gone;
} IossWant;
typedef struct CListLookupItem {
	const char *list_path, *fk, *schema0, *rel0, *entity_pk, *entity_attr, *schema1, *rel1, *lk_attr, *key0, *key1, *raw0, *raw1, *out0, *out1, *where_sql, *bypass;
} CListLookupItem;
typedef struct ExprRefs {
	const char *from;
	int *locs, n, cap;
} ExprRefs;

extern int sift_shm_notes_snapshot(void *dst);
extern SiftStatus sift_rs_col_am_sql_dispatch(int32 id, FunctionCallInfo fcinfo, Datum *out, bool *isnull, SiftErrBuf *eb);
extern void sift_rs_col_am_fns(void **fns);
extern validate_string_relopt sift_rs_col_opt_validator_fn(int id);
extern bytea *am_col_amoptions(Datum ro, bool validate);

static const Oid cache_types[8] = {TEXTOID, TEXTOID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID};
static relopt_enum_elt_def arrlen_names[] = {{"auto", SIFT_COL_ARRLEN_AUTO}, {"on", SIFT_COL_ARRLEN_ON}, {"true", SIFT_COL_ARRLEN_ON}, {"off", SIFT_COL_ARRLEN_OFF}, {"false", SIFT_COL_ARRLEN_OFF}, {NULL}};
static relopt_enum_elt_def dictlk_names[] = {{"auto", SIFT_COL_DICT_AUTO}, {"on", SIFT_COL_DICT_ON}, {"true", SIFT_COL_DICT_ON}, {"off", SIFT_COL_DICT_OFF}, {"false", SIFT_COL_DICT_OFF}, {NULL}};
static const relopt_parse_elt col_relopt_tab[] = {
	SIFT_MAINT_RELOPTS,
	{"compact_l0_threshold", RELOPT_TYPE_INT, offsetof(SiftColOptions, compact_l0_threshold)}, {"dead_scale_factor", RELOPT_TYPE_REAL, offsetof(SiftColOptions, dead_scale_factor)}, {"write_buffer_limit", RELOPT_TYPE_INT, offsetof(SiftColOptions, write_buffer_limit)}, {"dead_rewrite_pct", RELOPT_TYPE_INT, offsetof(SiftColOptions, dead_rewrite_pct)}, {"vacuum_truncate", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, vacuum_truncate)},
	{"paths", RELOPT_TYPE_STRING, offsetof(SiftColOptions, paths)}, {"compression", RELOPT_TYPE_STRING, offsetof(SiftColOptions, compression)}, {"preagg", RELOPT_TYPE_STRING, offsetof(SiftColOptions, preagg)}, {"buckets", RELOPT_TYPE_STRING, offsetof(SiftColOptions, buckets)}, {"rollup", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup)},
	{"rollup_dims", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup_dims)}, {"rollup_leaves", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup_leaves)}, {"rollup_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup_columns)}, {"calendar_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, calendar_columns)}, {"rollup_on_demand", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, rollup_on_demand)},
	{"cluster_advice", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, cluster_advice)}, {"cube_minmax", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, cube_minmax)}, {"key_table", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, key_table)}, {"array_lengths", RELOPT_TYPE_ENUM, offsetof(SiftColOptions, array_lengths)}, {"dict_lookup", RELOPT_TYPE_ENUM, offsetof(SiftColOptions, dict_lookup)},
	{"return_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, return_columns)}, {"superunit", RELOPT_TYPE_INT, offsetof(SiftColOptions, superunit)}, {"order_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_columns)}, {"order_array_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_array_columns)}, {"key_order", RELOPT_TYPE_STRING, offsetof(SiftColOptions, key_order)},
	{"order_layout", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_layout)}, {"order_array_group", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_array_group)}, {"hll_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, hll_columns)}, {"sketches", RELOPT_TYPE_STRING, offsetof(SiftColOptions, sketches)}, {"skip_index", RELOPT_TYPE_STRING, offsetof(SiftColOptions, skip_index)},
	{"time_slice", RELOPT_TYPE_STRING, offsetof(SiftColOptions, time_slice)}, {"key_cut", RELOPT_TYPE_STRING, offsetof(SiftColOptions, key_cut)}, {"key_cut_rows", RELOPT_TYPE_INT, offsetof(SiftColOptions, key_cut_rows)}, {"key_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, key_columns)}, {"point_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, point_columns)},
	{"count_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, count_columns)}, {"point_tid_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, point_tid_columns)}, {"track_changes", RELOPT_TYPE_STRING, offsetof(SiftColOptions, track_changes)}, {"connect", RELOPT_TYPE_STRING, offsetof(SiftColOptions, connect)}, {"scope", RELOPT_TYPE_STRING, offsetof(SiftColOptions, scope)},
	{"list_lookup", RELOPT_TYPE_STRING, offsetof(SiftColOptions, list_lookup)}, {"projection", RELOPT_TYPE_STRING, offsetof(SiftColOptions, projection)},
};
static const uint16 col_opt_offs[] = {
	offsetof(SiftColOptions, paths), offsetof(SiftColOptions, compression), offsetof(SiftColOptions, preagg), offsetof(SiftColOptions, buckets), offsetof(SiftColOptions, key_columns), offsetof(SiftColOptions, count_columns), offsetof(SiftColOptions, point_tid_columns), offsetof(SiftColOptions, key_order), offsetof(SiftColOptions, connect), offsetof(SiftColOptions, scope),
	offsetof(SiftColOptions, time_slice), offsetof(SiftColOptions, order_array_group), offsetof(SiftColOptions, order_array_columns), offsetof(SiftColOptions, order_layout), offsetof(SiftColOptions, hll_columns), offsetof(SiftColOptions, sketches), offsetof(SiftColOptions, skip_index), offsetof(SiftColOptions, return_columns), offsetof(SiftColOptions, rollup_leaves), offsetof(SiftColOptions, rollup_columns),
	offsetof(SiftColOptions, calendar_columns), offsetof(SiftColOptions, track_changes), offsetof(SiftColOptions, key_cut), offsetof(SiftColOptions, ko_lead), offsetof(SiftColOptions, ko_last), offsetof(SiftColOptions, ko_group), offsetof(SiftColOptions, ko_key), offsetof(SiftColOptions, array_lengths),
};

const char *sift_r3_module_version(void) { return SIFT_MODULE_VERSION; }
SiftStatus sift_r3_raise_err_try(int code_tag, const char *msg, const char *detail, const char *hint, SiftErrBuf *err) { CF_TRY(err, ereport(ERROR, (errcode(sift_rs_col_sqlstate_for_tag(code_tag)), errmsg("%s", msg), detail ? errdetail("%s", detail) : 0, hint ? errhint("%s", hint) : 0))); }
static const TypeCacheEntry *key_base_type_c(Oid type, int32 *typmod) {
	const TypeCacheEntry *e = lookup_type_cache(type, TYPECACHE_DOMAIN_BASE_INFO);
	return !OidIsValid(e->domainBaseType) ? e : (typmod ? (*typmod = e->domainBaseTypmod) : 0, lookup_type_cache(e->domainBaseType, 0));
}
static IndexStmt *proj_parse_stmt(const char *sql, int nleaves, bool with, bool filtered) {
	List *raw = raw_parser(sql, RAW_PARSE_DEFAULT);
	IndexStmt *stmt = list_length(raw) == 1 ? (IndexStmt *) ((RawStmt *) linitial(raw))->stmt : NULL;
	if (!stmt || !IsA(stmt, IndexStmt) || list_length(stmt->indexParams) != nleaves || (stmt->options != NIL) != with || (stmt->whereClause != NULL) != filtered || stmt->indexIncludingParams != NIL || stmt->tableSpace != NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("a projection is not one CREATE INDEX statement: %s", sql), errdetail("Each column of a projection is one index element and its filter one expression.")));
	return stmt;
}
static Oid *oids_from_list(List *lst, int *n_out) {
	int n = list_length(lst), i = 0;
	Oid *arr = n > 0 ? palloc(n * sizeof(Oid)) : NULL;
	foreach_oid(o, lst)
		arr[i++] = o;
	(void) (list_free(lst), (*n_out = n));
	return arr;
}
static int gord_strcmp(const char *a, uint32 la, const char *b, uint32 lb, uint32 collid) { return varstr_cmp(a, (int) la, b, (int) lb, (Oid) collid); }
static void default_class_inval(Datum a pg_attribute_unused(), int c pg_attribute_unused(), uint32 h pg_attribute_unused()) { sift_rs_col_default_class_inval(); }
static void track_inval_cb(Datum a pg_attribute_unused(), int c pg_attribute_unused(), uint32 h pg_attribute_unused()) { sift_rs_col_track_bump_gen(); }
static void track_subxact_cb(SubXactEvent ev, SubTransactionId s pg_attribute_unused(), SubTransactionId p pg_attribute_unused(), void *a pg_attribute_unused()) { (void) (ev == SUBXACT_EVENT_ABORT_SUB ? (sift_rs_col_track_bump_gen(), 0) : 0); }
static void track_xact_cb(XactEvent ev, void *a pg_attribute_unused()) { (void) (served_cx && sift_rs_col_track_is_xact_end((int) ev) ? (sift_rs_col_track_end_xact(), MemoryContextDelete(served_cx), (served_cx = NULL), 0) : 0); }
static void *ioss_get_ps(const void *w) { return ((const IossWant *) w)->ps; }
static void ioss_query_done(void *arg) { sift_rs_ioss_remove(arg); }
static TupleTableSlot *ioss_first(PlanState *ps) {
	IossWant *mine = sift_rs_ioss_take_for_ps(ps, ioss_get_ps);
	TupleTableSlot *slot;
	(void) ((ps->ExecProcNode == ioss_first ? (ps->ExecProcNode = ioss_real) : NULL), (ps->ExecProcNodeReal == ioss_first ? (ps->ExecProcNodeReal = ioss_real) : NULL));
	if (!mine)
		return ioss_real(ps);
	void *outer = sift_rs_ioss_swap_cur(mine);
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
static bool bms_pos_attrs(Bitmapset *attrs, Bitmapset **want_out) {
	Bitmapset *want = NULL;
	bool all_pos = true;
	for (int x = -1; (x = bms_next_member(attrs, x)) >= 0;)
		(void) ((all_pos &= x + FirstLowInvalidHeapAttributeNumber > 0), (want = x + FirstLowInvalidHeapAttributeNumber > 0 ? bms_add_member(want, x + FirstLowInvalidHeapAttributeNumber) : want));
	return bms_free(attrs), (*want_out = want), all_pos;
}
static bool ioss_walk(PlanState *ps, void *context) {
	const PlannedStmt *stmt = context;
	if (stmt && stmt->commandType == CMD_SELECT && stmt->rowMarks == NIL && ps->ps_ProjInfo && ps->subPlan == NIL && ps->initPlan == NIL && (IsA(ps, IndexScanState) || IsA(ps, BitmapHeapScanState)) && ((ScanState *) ps)->ss_ScanTupleSlot && ((ScanState *) ps)->ss_ScanTupleSlot->tts_ops == sift_f2_slot_ops()) {
		Scan *scan = (Scan *) ps->plan;
		Bitmapset *attrs = NULL, *want = NULL;
		(void) (pull_varattnos((Node *) scan->plan.targetlist, scan->scanrelid, &attrs), pull_varattnos((Node *) scan->plan.qual, scan->scanrelid, &attrs), pull_varattnos((Node *) (IsA(ps, IndexScanState) ? ((IndexScan *) scan)->indexqualorig : ((BitmapHeapScan *) scan)->bitmapqualorig), scan->scanrelid, &attrs), IsA(ps, IndexScanState) ? (pull_varattnos((Node *) ((IndexScan *) scan)->indexorderbyorig, scan->scanrelid, &attrs), 0) : 0, !bms_is_member(0 - FirstLowInvalidHeapAttributeNumber, attrs) ? (bms_pos_attrs(attrs, &want), sift_f2_slot_set_want(((ScanState *) ps)->ss_ScanTupleSlot, want), bms_free(want), 0) : (bms_free(attrs), 0));
	}
	if (IsA(ps, IndexOnlyScanState) && !((IndexOnlyScanState *) ps)->ioss_ScanDesc && ((IndexOnlyScanState *) ps)->ioss_RelationDesc->rd_rel->relam == sift_col_am_oid() && (!ioss_real || ioss_real == ps->ExecProcNodeReal)) {
		IndexOnlyScan *plan = (IndexOnlyScan *) ps->plan;
		Bitmapset *attrs = NULL;
		MemoryContext old = MemoryContextSwitchTo(ps->state->es_query_cxt);
		IossWant *iw = palloc0(sizeof(IossWant));
		const char *rn = plan->indextlist != NIL ? ((TargetEntry *) linitial(plan->indextlist))->resname : NULL;
		(void) ((iw->ps = ps), (iw->ordpair = rn && strcmp(rn, COL_ORDERED_PAIR_MARK) == 0), (iw->ordered = iw->ordpair || (rn && strcmp(rn, COL_ORDERED_MARK) == 0)), pull_varattnos((Node *) plan->scan.plan.targetlist, INDEX_VAR, &attrs), pull_varattnos((Node *) plan->scan.plan.qual, INDEX_VAR, &attrs), pull_varattnos((Node *) plan->recheckqual, INDEX_VAR, &attrs), (iw->project = bms_pos_attrs(attrs, &iw->want) || iw->ordered), iw->ordered ? (bms_free(iw->want), (iw->want = iw->ordpair ? bms_add_member(bms_make_singleton(1), 2) : bms_make_singleton(1))) : NULL, sift_rs_ioss_add(iw), (iw->gone = (MemoryContextCallback) {ioss_query_done, iw, NULL}), MemoryContextRegisterResetCallback(ps->state->es_query_cxt, &iw->gone), MemoryContextSwitchTo(old), (ioss_real = ps->ExecProcNodeReal), (ps->ExecProcNodeReal = ioss_first));
	}
	return planstate_tree_walker(ps, ioss_walk, context);
}
void sift_col_ioss_want(QueryDesc *qd) { (void) ioss_walk(qd->planstate, qd->plannedstmt); }
bool sift_col_ioss_take(Relation index, bool *ordered, bool *ordpair, Bitmapset **want) {
	IossWant *cur = sift_rs_ioss_cur();
	return (*ordered = *ordpair = false), (*want = NULL), cur && !cur->taken && ((IndexOnlyScanState *) cur->ps)->ioss_RelationDesc == index ? ((cur->taken = true), (*ordered = cur->ordered), (*ordpair = cur->ordpair), (*want = bms_copy(cur->want)), cur->project) : false;
}
static void col_executor_start(QueryDesc *qd, int eflags) {
	(void) (prev_col_executor_start ? (prev_col_executor_start(qd, eflags), 0) : (standard_ExecutorStart(qd, eflags), 0), !(eflags & EXEC_FLAG_EXPLAIN_ONLY) ? (sift_col_ioss_want(qd), (qd->plannedstmt->parallelModeNeeded ? (sift_col_flush_held(), 0) : 0), sift_col_stmt_start(qd), 0) : 0);
}
static void col_executor_finish(QueryDesc *qd) { (void) (sift_col_stmt_finish(qd), prev_col_executor_finish ? (prev_col_executor_finish(qd), 0) : (standard_ExecutorFinish(qd), 0)); }
static void sql_check_step_cb(void *arg) { ((void **) arg)[1] = (void *) sift_col_ops_of_major((uint16) (uintptr_t) ((void **) arg)[0]); }

void sift_cm_a_q(int32 op, CpgCall *c) {
	if (op == 1)
		c->i[0] = sift_shm_notes_snapshot(c->p[0]);
	else if (op == 2) {
		(void) ((c->b[0] = c->p[0] && ((Relation) c->p[0])->rd_rel->relam == HEAP_TABLE_AM_OID && c->p[1] && ((Snapshot) c->p[1])->snapshot_type == SNAPSHOT_MVCC), (c->b[1] = GetDatabaseEncoding() == PG_UTF8 || pg_database_encoding_max_length() <= 1), (c->i[0] = sift_limit(super_fan_max, SIFT_SUPER_MAX_FAN)), (c->u[0] ? (c->b[2] = CheckRelationOidLockedByMe((Oid) c->u[0], (LOCKMODE) c->i[1], true)) : 0), (c->p[2] ? (int) (c->u[1] = hash_bytes(c->p[2], (int) c->i[2])) : 0));
#ifdef SIFT_TESTING
		if (c->b[3])
			sift_test_col_workers = 0;
#endif
	} else if (op == 14) {
		SiftColOptions *o = c->p[0];
		(void) (c->i[0] == 0 ? ((c->i[2] = *(const int *) ((const char *) o + col_opt_offs[c->i[1]])), (int) (uintptr_t) (c->p[1] = c->i[2] ? (char *) o + c->i[2] : NULL)) : c->i[0] == 1 ? ((c->i[1] = o->compact_l0_threshold), (c->d[0] = o->dead_scale_factor), (c->i[2] = o->superunit), (c->p[1] = o->key_order ? (char *) o + o->key_order : NULL), (int) (uintptr_t) (c->p[2] = o->track_changes ? (char *) o + o->track_changes : NULL)) : ((o->rollup && *((const char *) o + o->rollup) && !(o->rollup_leaves && *((const char *) o + o->rollup_leaves)) ? (o->rollup_leaves = o->rollup) : 0), (o->rollup_dims && *((const char *) o + o->rollup_dims) && !(o->rollup_columns && *((const char *) o + o->rollup_columns)) ? (o->rollup_columns = o->rollup_dims) : 0)));
	} else if (op == 18) {
		Relation r = c->p[0];
		(void) ((c->u[0] = r->rd_rel->relam), (c->u[1] = r->rd_index ? r->rd_index->indrelid : InvalidOid), (c->u[2] = sift_catalog()->col_am), (c->u[3] = r->rd_locator.relNumber), (c->u[4] = sift_catalog()->am), (c->i[0] = r->rd_index ? r->rd_index->indnatts : 0), (c->i[1] = r->rd_index ? r->rd_index->indnkeyatts : 0), (c->i[2] = r->rd_createSubid != InvalidSubTransactionId), (c->b[0] = r->rd_rel->relkind == RELKIND_RELATION && r->rd_rel->relam == HEAP_TABLE_AM_OID), (c->b[1] = r->rd_index && r->rd_index->indisvalid), (c->b[2] = r->rd_index && r->rd_index->indisready && r->rd_index->indislive), (c->b[3] = r->rd_rel->relkind == RELKIND_PARTITIONED_INDEX), (c->p[1] = RelationGetDescr(r)), (c->p[2] = r->rd_index ? r->rd_index->indkey.values : NULL), (c->p[3] = r->rd_amcache), (c->p[4] = (void *) sift_col_options(r)), (c->p[5] = r->rd_indexcxt));
	} else if (op == 20) {
		Form_pg_attribute a = TupleDescAttr((TupleDesc) c->p[0], (int) c->i[0] - 1);
		(void) ((c->p[1] = a), (c->p[2] = NameStr(a->attname)), (c->u[0] = a->atttypid), (c->u[1] = a->attcollation), (c->i[1] = a->attlen), (c->i[2] = a->atttypmod), (c->b[0] = a->attbyval), (c->b[1] = a->attnotnull));
	} else if (op == 21) {
		Relation r = c->p[0];
		PGPROC *proc = c->i[0] >= 0 && (int) c->i[0] != INVALID_PROC_NUMBER ? ProcNumberGetProc((int) c->i[0]) : NULL;
		(void) (r ? ((c->b[0] = !heap_attisnull(r->rd_indextuple, Anum_pg_index_indpred, NULL)), (c->p[2] ? (r->rd_amcache = c->p[2]) : NULL)) : NULL, c->i[0] >= 0 ? (c->i[1] = proc ? proc->pid : 0) : 0);
	} else {
		const SiftColFormatOps *ops = c->p[0];
		Node *p = c->p[0];
		FunctionCallInfo fc = c->p[0];
		Snapshot snap = c->p[0] ? (Snapshot) c->p[0] : (ActiveSnapshotSet() ? GetActiveSnapshot() : NULL);
		(void) (op == 4 ? ((c->i[0] = ops->first_build_phase), (c->u[0] = ops->major), (c->b[0] = ops->journal && ops->journal->ready), (c->b[1] = ops->tracks_addresses), (c->b[2] = ops->infer_paths), (c->b[3] = ops->journal && ops->journal->accepts_auto_key)) : op == 5 ? ((c->p[1] = p && IsA(p, IndexStmt) && !castNode(IndexStmt, p)->concurrent && castNode(IndexStmt, p)->accessMethod && strcmp(castNode(IndexStmt, p)->accessMethod, "sift_col") == 0 ? p : NULL), (c->p[2] = c->p[1] ? (void *) castNode(IndexStmt, p)->idxname : NULL), 0) : op == 8 ? ((c->b[0] = CALLED_AS_EVENT_TRIGGER(fc)), (c->p[1] = c->b[0] ? ((EventTriggerData *) fc->context)->parsetree : NULL), (c->b[1] = CALLED_AS_TRIGGER(fc)), (c->u[0] = c->b[1] ? ((TriggerData *) fc->context)->tg_trigger->tgoid : 0), (c->b[2] = c->b[1] && TRIGGER_FIRED_FOR_ROW(((TriggerData *) fc->context)->tg_event) != 0), (c->p[2] = (void *) &sift_col_f1_ops), 0) : op == 9 ? ((c->u[0] = SharedInvalidMessageCounter), (c->u[1] = GetCurrentCommandId(false)), (c->u[2] = snap ? snap->xmin : InvalidTransactionId), (c->u[3] = snap ? snap->xmax : InvalidTransactionId), (c->u[4] = snap ? snap->xcnt : 0), 0) : op == 23 ? ((c->p[1] = fc->resultinfo), (c->i[0] >= 0 && c->i[0] < fc->nargs ? (int) (c->u[0] = fc->args[c->i[0]].value) : 0)) : op == 24 ? (int) (c->u[0] = sift_catalog()->col_am) : ((c->p[1] = ((IndexScanDesc) c->p[0])->keyData), (c->i[0] = ((IndexScanDesc) c->p[0])->numberOfKeys), 0));
	}
}

static void cm_a_ops_1(int32 op, CpgCall *c) {
	int w = (int) c->i[0];
	if (op == 5) {
		Relation heap = c->p[0], idx = c->p[1];
		Oid uid;
		int sec, nest, x = -1;
		if (!sift_may_inspect_as(GetOuterUserId(), RelationGetRelid(heap)))
			aclcheck_error(ACLCHECK_NO_PRIV, OBJECT_TABLE, RelationGetRelationName(heap));
		(void) (GetUserIdAndSecContext(&uid, &sec), SetUserIdAndSecContext(heap->rd_rel->relowner, sec | SECURITY_RESTRICTED_OPERATION), (nest = NewGUCNestLevel()), RestrictSearchPath());
		List *pred = RelationGetIndexPredicate(idx);
		char *sql = psprintf("CREATE INDEX ON t USING sift_col (x) WHERE %s", (const char *) c->p[2]);
		ParseState *ps = make_parsestate(NULL);
		(void) ((ps->p_sourcetext = sql), addNSItemToQuery(ps, addRangeTableEntryForRelation(ps, heap, AccessShareLock, NULL, false, true), true, true, true));
		Node *expr = transformWhereClause(ps, proj_parse_stmt(sql, 1, false, true)->whereClause, EXPR_KIND_INDEX_PREDICATE, "WHERE");
		assign_expr_collations(ps, expr);
		List *conj = make_ands_implicit((Expr *) canonicalize_qual((Expr *) eval_const_expressions(NULL, expr), true));
		free_parsestate(ps);
		Bitmapset *attrs = NULL;
		bool holds = true;
		pull_varattnos((Node *) conj, 1, &attrs);
		while (holds && (x = bms_next_member(attrs, x)) >= 0) {
			bool h = false;
			for (int i = 0; i < idx->rd_index->indnatts; i++)
				h |= idx->rd_index->indkey.values[i] == x + FirstLowInvalidHeapAttributeNumber;
			holds = h;
		}
		(void) ((c->b[0] = pred == NIL ? holds : predicate_implied_by(pred, conj, false) && (predicate_implied_by(conj, pred, false) || holds)), AtEOXact_GUC(false, nest), SetUserIdAndSecContext(uid, sec));
	} else if (op == 10) {
		SiftIxScan *s = c->p[0];
		if (w == 0) {
			if (!s->scan)
				(void) ((s->scan = sift_index_beginscan(s->rel, s->ix, s->snap, s->nkeys)), (s->scan->xs_want_itup = s->ios), (s->slot = table_slot_create(s->rel, NULL)), (s->islot = s->ios ? MakeSingleTupleTableSlot(RelationGetDescr(s->rel), &TTSOpsVirtual) : NULL));
			index_rescan(s->scan, c->p[1], s->nkeys, NULL, 0);
		} else if (w == 4) {
			TupleTableSlot *slot = s->islot;
			(void) (PredicateLockPage(s->rel, (BlockNumber) c->u[0], s->snap), ExecClearTuple(slot), memset(slot->tts_isnull, true, slot->tts_tupleDescriptor->natts * sizeof(bool)));
			for (int i = 0; i < s->natts; i++)
				slot->tts_values[s->att[i] - 1] = index_getattr(s->scan->xs_itup, s->pos[i], s->scan->xs_itupdesc, &slot->tts_isnull[s->att[i] - 1]);
			c->p[1] = ExecStoreVirtualTuple(slot);
		} else if (w == 5) {
			c->b[0] = false;
			while (!c->b[0] && ((c->b[0] = index_fetch_heap(s->scan, s->slot)) || s->scan->xs_heap_continue))
				;
		} else if (w == 7)
			(void) (BufferIsValid(s->vmbuf) ? (ReleaseBuffer(s->vmbuf), 0) : 0, s->islot ? (ExecDropSingleTupleTableSlot(s->islot), 0) : 0, s->slot ? (ExecDropSingleTupleTableSlot(s->slot), 0) : 0, s->scan ? (index_endscan(s->scan), 0) : 0);
		else {
			ItemPointer tid = w == 2 ? index_getnext_tid(s->scan, ForwardScanDirection) : NULL;
			(void) (w == 1 ? (int) (uintptr_t) (c->p[1] = index_getnext_slot(s->scan, ForwardScanDirection, s->slot) ? s->slot : NULL) : w == 2 ? ((c->b[0] = tid != NULL), (int) (c->u[0] = tid ? ItemPointerGetBlockNumber(tid) : InvalidBlockNumber)) : w == 3 ? (c->b[0] = VM_ALL_VISIBLE(s->rel, (BlockNumber) c->u[0], &s->vmbuf)) : ((c->u[0] = slot_getattr(c->p[0], (AttrNumber) c->i[1], &c->b[0])), (int) (c->u[1] = slot_getattr(c->p[0], (AttrNumber) c->i[2], &c->b[1]))));
		}
	} else if (op == 11) {
		const SiftColFormatOps *ops = c->p[0];
		if (w == 3) {
			IndexInfo *info = c->p[3];
			if (info->ii_Concurrent && ops->major == SIFT_FORMAT_MAJOR && OidIsValid(sift_col_ric_origin(c->p[2])))
				ereport(NOTICE, (errmsg("sift_col index \"%s\" will stay in Format 1", sift_col_final_name(c->p[2]))));
			(void) ((c->p[4] = ops->ambuild(c->p[1], c->p[2], info)), sift_tbl_track_reindex_build(RelationGetRelid((Relation) c->p[2]), info->ii_Concurrent));
		} else if (w == 10) {
			IndexPath *path = c->p[1];
			Relation idx = index_open(path->indexinfo->indexoid, AccessShareLock);
			bool q = sift_quarantine_cost(idx, path->indexinfo->pages, c->p[2], c->p[3], c->p[4], c->p[5], (double *) (uintptr_t) c->u[0]);
			const SiftColFormatOps *iops = q ? NULL : sift_col_ops(idx);
			index_close(idx, NoLock);
			if (!q)
				(void) (iops->amcostestimate(c->p[0], path, c->d[0], c->p[2], c->p[3], c->p[4], c->p[5], (double *) (uintptr_t) c->u[0]), (path->path.pathkeys == NIL ? (*(double *) c->p[5] = 0.0) : 0.0));
		} else
			(void) (w == 0 ? (ops->flush_held(), 0) : w == 2 ? (ops->check_build_features ? (ops->check_build_features(c->p[1], c->p[2]), 0) : 0) : w == 4 ? (ops->ambuildempty(c->p[1]), 0) : w == 6 ? (c->b[0] = sift_col_ops(c->p[0])->aminsert(c->p[0], c->p[1], c->p[2], c->p[3], c->p[4], (IndexUniqueCheck) c->i[1], c->b[1], c->p[5])) : w == 8 ? (int) (uintptr_t) (c->p[4] = sift_col_ops(((IndexVacuumInfo *) c->p[0])->index)->ambulkdelete(c->p[0], c->p[1], c->p[2], c->p[3])) : w == 9 ? (int) (uintptr_t) (c->p[2] = sift_col_ops(((IndexVacuumInfo *) c->p[0])->index)->amvacuumcleanup(c->p[0], c->p[1])) : w == 11 ? (int) (uintptr_t) (c->p[1] = ops->ambuildphasename(c->i[1])) : w == 12 ? ((sift_index_quarantined(c->p[0]) ? (sift_quarantine_net(c->p[0], (uint32) c->u[0]), 0) : 0), (int) (uintptr_t) (c->p[1] = sift_col_ops(c->p[0])->ambeginscan(c->p[0], (int) c->i[1], (int) c->i[2]))) : w == 13 ? (c->b[0] = !sift_index_quarantined(c->p[0]) && sift_col_ops(c->p[0])->amcanreturn(c->p[0], (int) c->i[1])) : w == 14 ? (c->b[0] = OidIsValid(GetDefaultOpClass(ANYELEMENTOID, get_index_am_oid("sift_col", true)))) : w == 15 ? (c->b[0] = ops->journal->ready(c->p[1], c->p[2])) : w == 16 ? (int) (c->i[1] = ops->max_leaves()) : w == 17 ? (int) (c->i[2] = ops->derived_leaves ? ops->derived_leaves(c->p[1], c->p[2], c->p[3], (int) c->i[1], (int) c->i[2]) : (int) c->i[1]) : w == 18 ? (ops->init_rel(c->p[1], c->p[2], c->p[3], c->p[4]), 0) : w == 19 ? (c->b[0] = ops->stored_layout(c->p[1], (uint32 *) &c->u[0], (uint32 *) &c->u[1])) : w == 20 ? (c->b[0] = ops->rekey_layout(c->p[1], c->p[2], (uint32) c->u[0], (int) c->i[1], c->p[3], c->p[4])) : w == 23 ? (ops->alter_check(c->p[1], (Datum) c->u[0]), 0) : w == 24 ? (c->b[0] = ops->take_leaves && ops->take_leaves(c->p[1])) : w == 25 ? (int) (c->u[0] = ops->track_trigger(c->p[1])) : (ops->track_reconcile(c->p[1]), 0));
	} else
		(void) (op == 1 ? (sift_require_stats_reader(c->p[0]), 0) : op == 2 ? (sift_api_check_desc(((ReturnSetInfo *) ((FunctionCallInfo) c->p[0])->resultinfo)->setDesc, cache_types, 8, 8), 0) : op == 6 ? ((void) proj_parse_stmt(c->p[0], w, c->b[0], c->b[1]), 0) : op == 7 ? (int) (uintptr_t) (c->p[1] = (void *) (c->b[0] ? quote_qualified_identifier(sift_namespace_name(get_rel_namespace(sift_rel_must_exist((Oid) c->u[0]))), sift_rel_name((Oid) c->u[0])) : quote_identifier(c->p[0]))) : (c->b[0] = index_can_return(c->p[0], w)));
}

static void cm_a_ops_2(int32 op, CpgCall *c) {
	int w = (int) c->i[0];
	if (op == 12) {
		if (w == 1) {
			const char *val = "";
			foreach_node(DefElem, opt, ((const IndexStmt *) c->p[0])->options)
				if (!opt->defnamespace && strcmp(opt->defname, c->p[1]) == 0 && opt->arg)
					val = defGetString(opt);
			c->p[2] = (void *) val;
		} else if (w == 4) {
			HeapTuple t = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) c->u[0]));
			c->b[0] = HeapTupleIsValid(t) && ((Form_pg_class) GETSTRUCT(t))->relkind == RELKIND_RELATION && ((Form_pg_class) GETSTRUCT(t))->relam == HEAP_TABLE_AM_OID && !((Form_pg_class) GETSTRUCT(t))->relispartition;
			if (HeapTupleIsValid(t))
				ReleaseSysCache(t);
		} else if (w == 9) {
			Oid child = (Oid) c->u[0];
			int cap = 16, n = 0;
			uint64 *arr = NULL;
			Bitmapset *cols = NULL;
			foreach_node(IndexElem, elem, ((IndexStmt *) c->p[0])->indexParams) {
				AttrNumber a = elem->name ? get_attnum(child, elem->name) : InvalidAttrNumber;
				if (a > 0 && sift_conn_integer_type(get_atttype(child, a)))
					cols = bms_add_member(cols, a);
			}
			if (cols) {
				Relation cat;
				SysScanDesc scan = sift_host_oid_scan_begin(ConstraintRelationId, ConstraintRelidTypidNameIndexId, Anum_pg_constraint_conrelid, child, &cat);
				HeapTuple tup;
				while (HeapTupleIsValid(tup = systable_getnext(scan))) {
					Form_pg_constraint fk = (Form_pg_constraint) GETSTRUCT(tup);
					int nf;
					AttrNumber from[INDEX_MAX_KEYS], to[INDEX_MAX_KEYS];
					if (fk->contype == CONSTRAINT_FOREIGN && fk->convalidated && fk->confrelid != child) {
						DeconstructFkConstraintRow(tup, &nf, from, to, NULL, NULL, NULL, NULL, NULL);
						if (nf == 1 && bms_is_member(from[0], cols) && sift_conn_integer_type(get_atttype(fk->confrelid, to[0])))
							(void) ((arr = !arr ? palloc(cap * sizeof(uint64)) : n >= cap ? repalloc(arr, (cap *= 2) * sizeof(uint64)) : arr), (arr[n++] = ((uint64) fk->confrelid << 16) | (uint16) to[0]));
					}
				}
				(void) (systable_endscan(scan), table_close(cat, AccessShareLock), bms_free(cols));
			}
			(void) ((c->p[1] = arr), (c->i[1] = n));
		} else if (w == 10 || w == 12) {
			LOCKTAG tag;
			int count = 0;
			SET_LOCKTAG_RELATION(tag, MyDatabaseId, (Oid) c->u[0]);
			(void) (w == 10 ? (int) (uintptr_t) (c->p[0] = GetLockConflicts(&tag, (LOCKMODE) c->i[1], &count)) : (WaitForLockers(tag, (LOCKMODE) c->i[1], false), 0), (c->i[2] = count));
		} else if (w == 11)
			ereport(LOG, (errmsg("waiting for %d active writer(s) on %s: %s", (int) c->i[1], sift_rel_label((Oid) c->u[0]), (const char *) c->p[0])));
		else if (w == 16) {
			HeapTuple t = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) c->u[0]));
			if ((c->b[0] = HeapTupleIsValid(t))) {
				Form_pg_index ix = (Form_pg_index) GETSTRUCT(t);
				bool nopred = heap_attisnull(t, Anum_pg_index_indpred, NULL);
				(void) ((c->b[1] = ix->indislive), (c->b[2] = ix->indisunique && ix->indnatts == 1 && ix->indkey.values[0] == (AttrNumber) c->i[1] && nopred), (c->b[3] = ix->indnatts == 2 && ix->indnkeyatts == 2 && !ix->indisunique && nopred), ReleaseSysCache(t));
				if (c->b[3]) {
					HeapTuple ct = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) c->u[0]));
					(void) ((c->b[3] = HeapTupleIsValid(ct) && !heap_attisnull(ct, Anum_pg_class_reloptions, NULL)), (HeapTupleIsValid(ct) ? (ReleaseSysCache(ct), 0) : 0));
				}
			}
		} else if (w == 17) {
			c->b[0] = false;
			foreach_ptr(ForeignKeyCacheInfo, fk, RelationGetFKeyList(c->p[0]))
				for (int i = 0; i < fk->nkeys; i++)
					c->b[0] |= fk->conkey[i] == (AttrNumber) c->i[1];
		} else {
			int k = (int) c->i[2];
			(void) (w == 0 ? (c->b[0] = sift_db_has_extension()) : w == 2 ? (int) (c->u[0] = RangeVarGetRelidExtended(((IndexStmt *) c->p[0])->relation, (LOCKMODE) c->i[1], RVR_MISSING_OK, RangeVarCallbackOwnsRelation, NULL)) : w == 3 ? (int) (c->u[1] = get_rel_relam((Oid) c->u[0])) : w == 15 ? (int) (uintptr_t) (c->p[1] = try_relation_open((Oid) c->u[0], (LOCKMODE) c->i[1])) : w == 18 ? (int) (c->u[1] = sift_conn_relation_oid((Oid) c->u[0], c->p[0], c->p[1], (LOCKMODE) c->i[1], c->b[0])) : k == 0 ? (c->b[0] = ConditionalLockRelationOid((Oid) c->u[0], (LOCKMODE) c->i[1])) : k == 1 ? (LockRelationOid((Oid) c->u[0], (LOCKMODE) c->i[1]), 0) : k == 2 ? (UnlockRelationOid((Oid) c->u[0], (LOCKMODE) c->i[1]), 0) : k == 3 ? (c->b[0] = ConditionalLockRelation(c->p[0], (LOCKMODE) c->i[1])) : k == 4 ? (LockRelation(c->p[0], (LOCKMODE) c->i[1]), 0) : (int) (uintptr_t) (c->p[0] = get_rel_name((Oid) c->u[0])));
		}
	} else if (op == 13) {
		if (w == 9) {
			SiftErrCtx ctx;
			const SiftColJournalOps *j = sift_col_ops_of_major((uint16) c->u[0])->journal;
			uint64 lin = 0, recs = 0;
			SiftConnStamp st;
			sift_errctx_push_diagnostic(&ctx, RelationGetRelid((Relation) c->p[0]));
			(void) (c->b[0] ? (int) (c->u[1] = j->fill(c->p[0], c->p[1])) : ((c->b[1] = j->state(c->p[0], &lin, &recs)), (c->i[1] = (int) j->take(c->p[1], c->p[0], GetTransactionSnapshot(), &st)), (c->u[1] = lin), (int) (c->u[2] = recs)));
			sift_errctx_pop(&ctx);
		} else {
			int n = 0;
			(void) (w == 0 ? (c->b[0] = !sift_index_quarantined(c->p[0]) && J_OF(c->p[0])->on(c->p[0])) : w == 1 ? (int) (c->i[1] = (int) J_OF(c->p[1])->take(c->p[0], c->p[1], c->p[2], c->p[3])) : w == 2 ? (int) (c->i[1] = (int) J_OF(c->p[1])->vouches(c->p[0], c->p[1], c->p[2], c->p[3])) : w == 3 ? (int) (c->u[0] = J_OF(c->p[1])->inserted_rows(c->p[0], c->p[1], c->p[2])) : w == 4 ? (int) (c->i[1] = (int) J_OF(c->p[1])->changed(c->p[0], c->p[1], c->p[2], c->p[3], (uint32) c->u[0], c->b[0], c->p[4])) : w == 5 ? ((c->b[1] = J_OF(c->p[1])->unchanged != NULL), (c->b[0] = c->b[1] && J_OF(c->p[1])->unchanged(c->p[0], c->p[1], c->p[2], c->p[3]))) : w == 6 ? (J_OF(c->p[1])->alter(c->p[0], c->p[1]), 0) : w == 7 ? ((c->p[1] = oids_from_list(RelationGetIndexList(c->p[0]), &n)), (int) (c->i[1] = n)) : (c->b[0] = RelationGetIndexPredicate(c->p[0]) != NIL));
		}
	} else if (op == 14) {
		if (w == 4) {
			ArrayType *arr = DatumGetArrayTypeP((Datum) c->u[0]);
			Oid at = ARR_ELEMTYPE(arr);
			int16 len;
			bool byval, *nl;
			char align;
			Datum *el;
			int n;
			(void) ((c->u[1] = key_base_type_c(at, NULL)->type_id), get_typlenbyvalalign(at, &len, &byval, &align), deconstruct_array(arr, at, len, byval, align, &el, &nl, &n), (c->p[0] = el), (c->p[1] = nl), (c->i[1] = n));
		} else if (w == 7) {
			const ScanKeyData *k = &((const ScanKeyData *) c->p[0])[(int) c->i[1]];
			Form_pg_attribute att = TupleDescAttr((TupleDesc) c->p[1], k->sk_attno - 1);
			int32 tm = att->atttypmod;
			const TypeCacheEntry *ty = key_base_type_c(att->atttypid, &tm);
			Oid ct = ty->type_id, at = OidIsValid(k->sk_subtype) && k->sk_subtype != ct ? key_base_type_c(k->sk_subtype, NULL)->type_id : ct;
			*(CScanKeyView *) c->p[2] = (CScanKeyView) {k->sk_flags, k->sk_attno, k->sk_strategy, k->sk_subtype, k->sk_collation, k->sk_argument, ct, at, tm, att->atttypmod, ty->typtype == TYPTYPE_RANGE};
		} else if (w == 8) {
			const Node *q = c->p[0];
			const List *args = IsA(q, OpExpr) ? ((const OpExpr *) q)->args : IsA(q, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) q)->useOr ? ((const ScalarArrayOpExpr *) q)->args : NIL;
			bool flip = IsA(q, OpExpr) && list_length(args) == 2 && IsA(linitial(args), Const);
			const Var *v = list_length(args) == 2 ? list_nth(args, flip) : NULL;
			const Const *cn = v ? list_nth(args, !flip) : NULL;
			if ((c->p[2] = v && IsA(v, Var) && IsA(cn, Const) && !cn->constisnull ? (void *) v : NULL))
				(void) ((c->b[0] = IsA(q, OpExpr)), (c->u[0] = c->b[0] ? (flip ? get_commutator(((const OpExpr *) q)->opno) : ((const OpExpr *) q)->opno) : ((const ScalarArrayOpExpr *) q)->opno), (c->u[1] = cn->constvalue));
		} else if (w == 9) {
			const IndexPath *path = c->p[1];
			List *quals = NIL;
			foreach_node(IndexClause, ic, path->indexclauses)
				foreach_node(RestrictInfo, ri, ic->indexquals) {
					const OpExpr *oe = (const OpExpr *) ri->clause;
					Expr *handed = NULL;
					if (IsA(oe, OpExpr) && list_length(oe->args) == 2 && IsA(lsecond(oe->args), Const) && !((const Const *) lsecond(oe->args))->constisnull && get_op_opfamily_strategy(oe->opno, path->indexinfo->opfamily[ic->indexcol]) == COL_STRAT_LIKE) {
						const Const *cn = lsecond(oe->args);
						const char *pat = TextDatumGetCString(cn->constvalue);
						char *hpat = NULL;
						int kind = 0;
						SIFT_RS_CALL(NULL, sift_rs_col_like_handed_pattern(pat, (int) strlen(pat), c->b[0], &hpat, &kind, &_sift_eb));
						if (kind == 1)
							handed = make_opclause(oe->opno, oe->opresulttype, false, linitial(oe->args), (Expr *) makeConst(cn->consttype, cn->consttypmod, cn->constcollid, -1, CStringGetTextDatum(hpat), false, false), oe->opcollid, oe->inputcollid);
						else if (kind == 2) {
							NullTest *nt = makeNode(NullTest);
							(void) ((nt->arg = linitial(oe->args)), (nt->nulltesttype = IS_NOT_NULL), (nt->location = -1), (handed = (Expr *) nt));
						}
					}
					quals = lappend(quals, handed ? (Node *) handed : (Node *) ri);
				}
			c->d[0] = quals == NIL ? 1.0 : clauselist_selectivity(c->p[0], quals, path->indexinfo->rel->relid, JOIN_INNER, NULL);
		} else {
			struct varlena *t = w == 0 ? pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) c->u[0])) : NULL;
			DateADT day = w == 2 ? DatumGetDateADT(DirectFunctionCall1(timestamptz_date, (Datum) c->u[0])) : 0;
			const Const *k = w == 10 ? lsecond(((const OpExpr *) c->p[0])->args) : NULL;
			int ovf = 0;
			(void) (w == 0 ? ((c->p[0] = VARDATA_ANY(t)), (c->i[1] = VARSIZE_ANY_EXHDR(t))) : w == 1 ? (c->i[2] = pg_mbstrlen_with_len(c->p[0], (int) c->i[1])) : w == 2 ? ((c->i[1] = day), (c->b[0] = IS_VALID_DATE(day - 1) && IS_VALID_DATE(day + 1))) : w == 3 ? (c->b[0] = get_collation_isdeterministic((Oid) c->u[0])) : w == 6 ? (c->i[3] = ((int (*)(const void *, int, const char *, int)) c->p[0])(c->p[1], (int) c->i[1], c->p[2], (int) c->i[2])) : w == 10 ? ((c->u[0] = ((const OpExpr *) c->p[0])->inputcollid), (c->u[1] = getBaseType(k->consttype)), (c->i[1] = k->consttypmod), (int64) (c->u[2] = k->constvalue)) : w == 11 ? (int64) (c->u[1] = getBaseType((Oid) c->u[0])) : ((c->i[3] = c->i[1] == 0 ? sift_date_to_ts((DateADT) c->i[2], &ovf) : c->i[1] == 1 ? sift_date_to_tz((DateADT) c->i[2], &ovf) : sift_ts_to_tz((Timestamp) c->i[2], &ovf)), (c->i[4] = ovf)));
		}
	} else if (op == 15) {
		if (w == 1) {
			SIFT_TEST_GATE(c->b[0] && sift_test_alter_gate, 14);
		} else if (w == 3) {
			SiftColOptions *o = c->p[0];
			const SiftKeyOrderItem *items = c->p[1];
			int n = (int) c->i[1];
			size_t base = VARSIZE(o), need = 0;
			for (int i = 0; i < n; i++)
				need += strlen(items[i].name) + 1;
			o = repalloc(o, base + need + 1);
			char *dst = (char *) o + base;
			o->ko_n = n;
			for (int i = 0; i < n; i++)
				(void) ((o->ko_name[i] = dst - (char *) o), (o->ko_flags[i] = items[i].flags), (dst += sprintf(dst, "%s", items[i].name) + 1), pfree(items[i].name));
			(void) (sift_rs_col_expand_ko_offsets(o->ko_name, n, c->b[0], &o->ko_lead, &o->ko_last, &o->ko_group, &o->ko_key), (o->ko_auto = c->b[0]), SET_VARSIZE(o, dst - (char *) o), (c->p[0] = o));
		} else if (w == 4) {
			List *l = untransformRelOptions((Datum) c->u[0]);
			int n = list_length(l), i = 0;
			CDefPair *arr = n > 0 ? palloc(n * sizeof(CDefPair)) : NULL;
			foreach_ptr(DefElem, def, l)
				arr[i++] = (CDefPair) {def->defname, defGetString(def)};
			(void) ((c->p[0] = arr), (c->i[1] = n));
		} else if (w == 5) {
			Oid rid = RelationGetRelid((Relation) c->p[0]);
			HeapTuple t = SearchSysCache1(RELOID, ObjectIdGetDatum(rid));
			SIFT_INVARIANT(HeapTupleIsValid(t), "sift_col: the pg_class row of index %u exists", rid);
			Datum d = SysCacheGetAttr(RELOID, t, Anum_pg_class_reloptions, &c->b[0]);
			(void) ((c->u[0] = c->b[0] ? 0 : PointerGetDatum(PG_DETOAST_DATUM_COPY(d))), ReleaseSysCache(t));
		} else if (w == 13) {
			SIFT_NOTE_FOREIGN_PROBE();
		} else {
			LOCKMODE lm = c->b[1] ? AccessExclusiveLock : ShareUpdateExclusiveLock;
			uint32 k = (uint32) c->u[0];
			int kind = (int) c->i[1];
			double mx;
			memcpy(&mx, &c->u[1], sizeof(double));
			(void) (w == 0 ? (kind == 0 ? (add_int_reloption(k, c->p[0], c->p[1], (int) c->i[2], (int) c->i[3], (int) c->i[4], lm), 0) : kind == 1 ? (add_real_reloption(k, c->p[0], c->p[1], c->d[0], c->d[1], mx, lm), 0) : kind == 2 ? (add_bool_reloption(k, c->p[0], c->p[1], c->b[0], lm), 0) : kind == 3 ? (add_string_reloption(k, c->p[0], c->p[1], c->p[2], c->i[2] == 26 ? sift_list_lookup_validate : sift_rs_col_opt_validator_fn((int) c->i[2]), lm), 0) : (add_enum_reloption(k, c->p[0], c->p[1], kind == 4 ? arrlen_names : dictlk_names, kind == 4 ? SIFT_COL_ARRLEN_AUTO : SIFT_COL_DICT_AUTO, "Valid values are \"auto\", \"on\" and \"off\".", lm), 0)) : w == 2 ? (int) (uintptr_t) (c->p[0] = build_reloptions((Datum) c->u[0], c->b[0], col_relopt_kind, sizeof(SiftColOptions), col_relopt_tab, lengthof(col_relopt_tab))) : w == 6 ? (c->b[0] = ReindexIsProcessingIndex(RelationGetRelid((Relation) c->p[0]))) : w == 7 ? (c->p[1] ? sift_relopt_alias_notice(c->p[0], c->p[1]) : sift_relopt_removed_notice(c->p[0]), 0) : w == 9 ? (CacheInvalidateRelcache(c->p[0]), 0) : w == 10 ? ((c->p[0] = c->b[0] ? sift_cache_create_context("sift cache plan memo") : sift_mem_allocset_create(TopTransactionContext, "sift planning memo")), (!c->b[0] ? (MemoryContextRegisterResetCallback(c->p[0], &plan_memo_cb), 0) : 0)) : (int) (uintptr_t) (c->p[1] = c->b[0] ? (void *) makeVar(1, (AttrNumber) c->i[1], (Oid) c->u[0], (int32) c->i[2], (Oid) c->u[1], 0) : copyObject(list_nth(RelationGetIndexExpressions(c->p[0]), (int) c->i[1]))));
		}
	} else if (op == 16) {
		if (w == 1 || w == 3) {
			SiftApiAm am;
			Relation rel = c->p[0];
			Oid relid = (Oid) c->u[0];
			if (w == 1 && get_rel_relkind(relid) != '\0' && sift_api_am_by_oid(get_rel_relam(relid), &am))
				(void) (c->b[1] ? (sift_check_maintain(relid), 0) : (sift_check_inspect(relid), 0));
			else if (w == 3)
				(void) ((c->b[0] = sift_api_am_of(rel, &am) && am != SIFT_API_BM25), (c->b[1] = c->b[0] && sift_api_am_is_derived(am)), (c->b[2] = RELKIND_HAS_STORAGE(rel->rd_rel->relkind)), (c->p[1] = c->b[1] ? (void *) sift_api_am_name(am) : NULL));
		} else if (w == 2 || w == 4) {
			SiftErrCtx ctx;
			void *arg[2] = {(void *) (uintptr_t) c->u[1], NULL};
			if (w == 2)
				(void) (c->b[2] ? (sift_errctx_push_diagnostic(&ctx, (Oid) c->u[0]), 0) : 0, (c->u[2] = sift_col_ops_of_major((uint16) c->u[1])->sql((SiftColSqlFn) c->i[1], c->p[0])), c->b[2] ? (sift_errctx_pop(&ctx), 0) : 0);
			else {
				sift_inspect_expect((Oid) c->u[0], c->p[1], NULL);
				if (c->b[1]) {
					(void) (sift_check_maintain((Oid) c->u[0]), sift_errctx_push_diagnostic(&ctx, (Oid) c->u[0]));
					bool ok = sift_check_step(c->p[0], SIFT_CHECK_WHOLE, sql_check_step_cb, arg);
					sift_errctx_pop(&ctx);
					if (ok)
						((const SiftColFormatOps *) arg[1])->check(c->p[0], (Oid) c->u[0], c->b[0]);
				}
			}
		} else if (w == 5) {
			if (!track_hooked && (track_hooked = true))
				(void) (sift_syscache_register(RELOID, track_inval_cb, 0), sift_xact_callback(track_xact_cb, NULL), sift_subxact_callback(track_subxact_cb, NULL));
			(void) (sift_xact_touch(), (c->p[0] = served_cx = served_cx ? served_cx : AllocSetContextCreate(TopTransactionContext, "sift_col track cache", ALLOCSET_SMALL_SIZES)));
		} else if (w == 6) {
			Buffer buf = ReadBuffer(c->p[0], (BlockNumber) c->u[0]);
			(void) (LockBuffer(buf, BUFFER_LOCK_SHARE), heap_get_root_tuples(BufferGetPage(buf), c->p[1]), UnlockReleaseBuffer(buf));
		} else if (w == 9) {
			Relation v = c->p[0];
			if (c->b[0])
				(void) (RelationCloseSmgr(v), MemoryContextDelete(v->rd_indexcxt), pfree(v));
			else {
				Size osz = v->rd_options ? VARSIZE(v->rd_options) : 0;
				Relation nv = memcpy(palloc(MAXALIGN(sizeof(RelationData)) + osz), v, sizeof(RelationData));
				(void) ((nv->rd_options = osz > 0 ? memcpy((char *) nv + MAXALIGN(sizeof(RelationData)), v->rd_options, osz) : NULL), (nv->rd_locator = *(const RelFileLocator *) c->p[1]), (nv->rd_refcnt = 0), (nv->rd_smgr = NULL), (nv->rd_amcache = NULL), (nv->pgstat_enabled = false), (nv->pgstat_info = NULL), (nv->rd_indexcxt = AllocSetContextCreate(CurrentMemoryContext, "sift_col replaced file", ALLOCSET_SMALL_SIZES)), (c->p[2] = nv));
			}
		} else if (w == 7) {
			SiftListLookupSource lk = sift_list_lookup_source(c->p[0]);
			(void) (sift_derived_check_base_alter(c->p[1], c->p[0]), sift_list_lookup_ddl(&lk));
		} else
			(void) (w == 0 ? (int) (uintptr_t) (c->p[1] = sift_col_open_inspect((Oid) c->u[0], NULL)) : w == 8 ? (sift_lane_alter_refuse(c->p[0], c->p[1]), 0) : (int) (uintptr_t) (c->p[1] = c->b[0] ? (RelationClose(c->p[0]), (Relation) NULL) : RelationIdGetRelation((Oid) c->u[0])));
	} else if (op == 17) {
		SiftMetaPeek p = w == 0 ? sift_meta_peek_format(c->p[0]) : (SiftMetaPeek) {0};
		Oid origin = InvalidOid, am = w == 11 ? sift_relid_relam((Oid) c->u[0]) : InvalidOid;
		int n = 0;
		(void) (w == 0 ? ((c->u[0] = p.status), (c->u[1] = p.major), (int) (c->u[2] = p.flags)) : w == 1 ? (int) (c->u[0] = sift_meta_resolve_major(c->p[0])) : w == 4 ? (int) (c->i[1] = sift_conn_index_column(c->p[0], (AttrNumber) c->i[1])) : w == 5 ? (c->b[0] = sift_att_notnull_validated((Oid) c->u[0], (AttrNumber) c->i[1])) : w == 7 ? (int) (uintptr_t) (c->p[1] = sift_conn_specs(c->p[0])) : w == 8 ? (int) (uintptr_t) (c->p[1] = (void *) sift_conn_text(c->p[0])) : w == 10 ? (c->b[0] = sift_tbl_is_table(c->p[0])) : w == 11 ? ((c->u[1] = am), (c->b[0] = sift_am_oid_is_derived(am))) : ((c->p[2] = oids_from_list(sift_conn_build_children(c->p[0], c->p[1], &origin), &n)), (c->i[1] = n), (int) (c->u[0] = origin)));
	}
}
SiftStatus sift_cm_a_op(int32 op, CpgCall *c, SiftErrBuf *eb) { CF_TRY(eb, op <= 11 ? cm_a_ops_1(op, c) : cm_a_ops_2(op, c)); }

/* ---- Track-hear leaves ---- */
static Oid th_lookup_func(bool missing_ok) {
	Oid nsp = get_namespace_oid("sift", missing_ok), fn = OidIsValid(nsp) ? GetSysCacheOid3(PROCNAMEARGSNSP, Anum_pg_proc_oid, CStringGetDatum(HEAR_FUNCTION), PointerGetDatum(buildoidvector(NULL, 0)), ObjectIdGetDatum(nsp)) : InvalidOid;
	SIFT_INVARIANT(OidIsValid(fn) || missing_ok, "sift: function sift.%s() does not exist", HEAR_FUNCTION);
	return fn;
}
static void th_read_trigger(Oid funcoid, Oid toid, List **trigs, bool row) {
	Relation trel = table_open(TriggerRelationId, AccessShareLock);
	ScanKeyData key;
	ScanKeyInit(&key, Anum_pg_trigger_oid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(toid));
	SysScanDesc scan = systable_beginscan(trel, TriggerOidIndexId, true, NULL, 1, &key);
	HeapTuple tp = systable_getnext(scan);
	if (HeapTupleIsValid(tp) && (((Form_pg_trigger) GETSTRUCT(tp))->tgtype & (TRIGGER_TYPE_DELETE | TRIGGER_TYPE_UPDATE))) {
		Form_pg_trigger tg = (Form_pg_trigger) GETSTRUCT(tp);
		HearTrig *h = palloc0(sizeof(HearTrig));
		bool shape = tg->tgfoid == funcoid && !tg->tgdeferrable && (tg->tgtype & (TRIGGER_TYPE_BEFORE | TRIGGER_TYPE_INSTEAD)) == 0 && ((tg->tgtype & TRIGGER_TYPE_ROW) != 0) == row && tg->tgattr.dim1 == 0;
		(void) ((*h = (HearTrig) {.oid = toid, .relid = tg->tgrelid, .name = tg->tgname, .events = ((tg->tgtype & TRIGGER_TYPE_DELETE) ? HEAR_EVENT(0) : 0) | ((tg->tgtype & TRIGGER_TYPE_UPDATE) ? HEAR_EVENT(1) : 0), .witness = HeapTupleHeaderGetRawXmin(tp->t_data), .frozen = HeapTupleHeaderXminFrozen(tp->t_data), .shape = shape, .ok = shape && tg->tgenabled == TRIGGER_FIRES_ALWAYS, .origin = shape && tg->tgenabled == TRIGGER_FIRES_ON_ORIGIN}), (*trigs = lappend(*trigs, h)));
	}
	(void) (systable_endscan(scan), table_close(trel, AccessShareLock));
}
static void r3_hear_swap_xact_cb(XactEvent ev, void *a) { CF_CALL(NULL, sift_rs_col_hear_swap_xact(ev == XACT_EVENT_PRE_COMMIT, ev == XACT_EVENT_ABORT, TransactionIdIsValid(GetTopTransactionIdIfAny()), &_sift_eb)); }
static void r3_clear_ric_cb(void *a) { sift_rs_col_ric_clear(); }
static void move_trigger_dep(Oid from, Oid to, Oid trigger) {
	ObjectAddress idx, trg;
	ObjectAddressSet(idx, RelationRelationId, to);
	ObjectAddressSet(trg, TriggerRelationId, trigger);
	(void) (sift_undepend(RelationRelationId, from, DEPENDENCY_NORMAL, TriggerRelationId, trigger), sift_undepend(TriggerRelationId, trigger, DEPENDENCY_AUTO, RelationRelationId, from), sift_depend(&idx, &trg, DEPENDENCY_NORMAL));
}
void sift_cm_th_q(int32 op, CpgCall *c) { (void) (op == 1 ? (list_free_deep(c->p[0]), 0) : op == 2 ? (pg_usleep(c->i[0]), 0) : op == 3 ? (c->b[0] ? RegisterXactCallback(r3_hear_swap_xact_cb, NULL) : UnregisterXactCallback(r3_hear_swap_xact_cb, NULL), 0) : (c->b[0] = IsBinaryUpgrade)); }
static void th_op_body(int32 op, CpgCall *c) {
	if (op == 1) {
		Relation rel = table_open(InheritsRelationId, AccessShareLock);
		ScanKeyData key;
		List *dir = NIL;
		ScanKeyInit(&key, Anum_pg_inherits_inhrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) c->u[0]));
		SysScanDesc scan = systable_beginscan(rel, InheritsRelidSeqnoIndexId, true, NULL, 1, &key);
		HeapTuple tup;
		while (HeapTupleIsValid(tup = systable_getnext(scan)))
			dir = lappend_oid(dir, ((Form_pg_inherits) GETSTRUCT(tup))->inhparent);
		int n = 0;
		(void) (systable_endscan(scan), table_close(rel, AccessShareLock), (c->p[0] = oids_from_list(dir, &n)), (c->i[0] = n));
	} else if (op == 2 || op == 3) {
		int n = op == 2 ? (int) c->i[0] : list_length(c->p[0]), i = 0;
		List *l = NIL;
		void **arr = op == 3 && n > 0 ? palloc(n * sizeof(void *)) : NULL;
		if (op == 2)
			for (int k = 0; k < n; k++)
				l = lappend_oid(l, ((const Oid *) c->p[0])[k]);
		else
			foreach_ptr(void, p, (const List *) c->p[0])
				arr[i++] = p;
		(void) ((c->p[1] = op == 2 ? (void *) l : (void *) arr), (c->i[0] = n));
	} else if (op == 5) {
		Oid fn = th_lookup_func(true);
		List *trigs = NIL;
		if (OidIsValid(fn)) {
			Relation drel = table_open(DependRelationId, AccessShareLock);
			for (int pass = 0; pass < 2 && trigs == NIL; pass++) {
				ScanKeyData key[2];
				ScanKeyInit(&key[0], pass == 0 ? Anum_pg_depend_classid : Anum_pg_depend_refclassid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
				ScanKeyInit(&key[1], pass == 0 ? Anum_pg_depend_objid : Anum_pg_depend_refobjid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationGetRelid((Relation) c->p[0])));
				SysScanDesc scan = systable_beginscan(drel, pass == 0 ? DependDependerIndexId : DependReferenceIndexId, true, NULL, 2, key);
				HeapTuple tup;
				while (HeapTupleIsValid(tup = systable_getnext(scan))) {
					Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);
					if (d->refobjsubid == 0 && ((pass == 0 && d->refclassid == TriggerRelationId && d->deptype == DEPENDENCY_NORMAL) || (pass == 1 && d->classid == TriggerRelationId && d->deptype == DEPENDENCY_AUTO)))
						th_read_trigger(fn, pass == 0 ? d->refobjid : d->objid, &trigs, c->b[0]);
				}
				systable_endscan(scan);
			}
			table_close(drel, AccessShareLock);
		}
		c->p[1] = trigs;
	} else if (op == 6) {
		Oid relid = (Oid) c->u[0], fn = th_lookup_func(false);
		Relation index = c->p[0];
		int ev = (int) c->i[0];
		bool row = sift_col_track_ctid(index);
		const char *pfx = ev == HEAR_BOTH ? "sift_track_" : (ev & HEAR_EVENT(1)) ? "sift_track_update_" : "sift_track_delete_", *inm = RelationGetRelationName(index);
		CreateTrigStmt *st = makeNode(CreateTrigStmt);
		TriggerTransition *tt = makeNode(TriggerTransition);
		(void) ((tt->name = "old_rows"), (tt->isTable = true), (st->trigname = psprintf("%s%.*s", pfx, pg_mbcliplen(inm, strlen(inm), HEAR_NAME_MAX - (int) strlen(pfx)), inm)), (st->relation = makeRangeVar(get_namespace_name(get_rel_namespace(relid)), get_rel_name(relid), -1)), (st->funcname = list_make2(makeString("sift"), makeString(HEAR_FUNCTION))), (st->args = list_make1(makeString(psprintf("%u", RelationGetRelid(index))))), (st->row = row), (st->timing = TRIGGER_TYPE_AFTER), (st->events = ((ev & HEAR_EVENT(0)) ? TRIGGER_TYPE_DELETE : 0) | ((ev & HEAR_EVENT(1)) ? TRIGGER_TYPE_UPDATE : 0)), (st->transitionRels = row ? NIL : list_make1(tt)));
		ObjectAddress trig = sift_create_trigger(st, relid, fn), idx;
		ObjectAddressSet(idx, RelationRelationId, RelationGetRelid(index));
		sift_depend(&idx, &trig, DEPENDENCY_NORMAL);
	} else if (op == 12) {
		Oid origin = (Oid) c->u[0], copy_oid = (Oid) c->u[1];
		if ((c->b[0] = get_index_isvalid(copy_oid)) && !get_index_isvalid(origin)) {
			Relation copy = index_open(copy_oid, NoLock);
			List *sw = sift_col_hear_find(copy, false);
			foreach_ptr(HearTrig, t, sw)
				move_trigger_dep(copy_oid, origin, t->oid);
			for (int i = 0; i < (int) c->i[0]; i++)
				move_trigger_dep(origin, copy_oid, ((const Oid *) c->p[0])[i]);
			(void) (list_free_deep(sw), index_close(copy, NoLock));
		}
	} else if (op == 14) {
		Relation volatile rel = NULL;
		SysScanDesc volatile scan = NULL;
		ScanKeyData key;
		PG_TRY();
		{
			rel = table_open(SubscriptionRelRelationId, AccessShareLock);
			ScanKeyInit(&key, Anum_pg_subscription_rel_srrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) c->u[0]));
			scan = systable_beginscan(rel, InvalidOid, false, NULL, 1, &key);
			c->b[0] = HeapTupleIsValid(systable_getnext(scan));
		}
		PG_FINALLY();
		{
			(void) (scan ? (systable_endscan(scan), 0) : 0, rel ? (table_close(rel, AccessShareLock), 0) : 0);
		}
		PG_END_TRY();
	} else if (op == 16) {
		if (c->i[0] == 0 && ActivePortal && ActivePortal->commandTag == CMDTAG_REINDEX) {
			CommandCounterIncrement();
			if (get_rel_relam((Oid) c->u[0]) == (Oid) c->u[1] && get_rel_relkind((Oid) c->u[0]) == RELKIND_INDEX) {
				HeapTuple tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) c->u[0]));
				SIFT_INVARIANT(HeapTupleIsValid(tup), "created index has no pg_index row");
				(void) ((c->u[2] = ((Form_pg_index) GETSTRUCT(tup))->indisready ? InvalidOid : ((Form_pg_index) GETSTRUCT(tup))->indrelid), ReleaseSysCache(tup));
			}
		} else if (c->i[0] == 1)
			c->b[0] = CheckRelationOidLockedByMe((Oid) c->u[0], RowExclusiveLock, false);
		else if (c->i[0] == 2) {
			MemoryContextCallback *cb = MemoryContextAlloc(ActivePortal->portalContext, sizeof(*cb));
			(void) ((*cb = (MemoryContextCallback) {.func = r3_clear_ric_cb}), MemoryContextRegisterResetCallback(ActivePortal->portalContext, cb));
		}
	} else if (op == 17) {
		Relation heap = c->p[0], idx = c->p[1], o = OidIsValid((Oid) c->u[0]) && (Oid) c->u[0] != RelationGetRelid(idx) ? try_relation_open((Oid) c->u[0], AccessShareLock) : NULL;
		if (o) {
			Form_pg_index a = idx->rd_index, b = o->rd_index;
			if (o->rd_rel->relkind == RELKIND_INDEX && o->rd_rel->relam == idx->rd_rel->relam && b->indrelid == RelationGetRelid(heap) && b->indnatts == a->indnatts && b->indnkeyatts == a->indnkeyatts && b->indisunique == a->indisunique && memcmp(b->indkey.values, a->indkey.values, a->indnatts * sizeof(int16)) == 0 && memcmp(o->rd_opfamily, idx->rd_opfamily, a->indnkeyatts * sizeof(Oid)) == 0 && memcmp(o->rd_indcollation, idx->rd_indcollation, a->indnkeyatts * sizeof(Oid)) == 0 && equal(RelationGetIndexExpressions(o), RelationGetIndexExpressions(idx)) && equal(RelationGetIndexPredicate(o), RelationGetIndexPredicate(idx)))
				c->p[2] = o;
			else
				relation_close(o, AccessShareLock);
		}
	} else if (op == 10) {
		Relation heap = c->p[0], rel = (Oid) c->u[0] == RelationGetRelid(heap) ? heap : table_open((Oid) c->u[0], AccessShareLock);
		(void) (EnableDisableTrigger(rel, c->p[1], InvalidOid, TRIGGER_FIRES_ALWAYS, false, false, ShareRowExclusiveLock), rel != heap ? (table_close(rel, NoLock), 0) : 0);
	} else
		(void) (op == 4 ? (int) (uintptr_t) (c->p[2] = c->b[0] ? list_append_unique_ptr(c->p[0], c->p[1]) : lappend(c->p[0], c->p[1])) : op == 7 ? (sift_undepend(RelationRelationId, RelationGetRelid((Relation) c->p[0]), DEPENDENCY_NORMAL, TriggerRelationId, (Oid) c->u[0]), CommandCounterIncrement(), sift_col_track_delete_trigger((Oid) c->u[0]), 0) : op == 9 ? (!CheckRelationLockedByMe(c->p[0], ShareRowExclusiveLock, true) && !ConditionalLockRelationOid((Oid) c->u[0], ShareRowExclusiveLock) ? (sift_col_drain_writers((Oid) c->u[0], ShareRowExclusiveLock), LockRelationOid((Oid) c->u[0], ShareRowExclusiveLock), 0) : 0) : (int) (c->u[0] = th_lookup_func(c->b[0])));
}
SiftStatus sift_cm_th_op(int32 op, CpgCall *c, SiftErrBuf *eb) { CF_TRY(eb, th_op_body(op, c)); }

/* ---- Names / Suggest leaves ---- */
static bool collect_expr_refs(Node *node, void *context) {
	ExprRefs *refs = context;
	if (!node)
		return false;
	if (IsA(node, ColumnRef)) {
		Node *last = llast(((ColumnRef *) node)->fields);
		if (IsA(last, String) && strcmp(strVal(last), refs->from) == 0) {
			if (refs->n == refs->cap)
				refs->locs = refs->locs ? repalloc(refs->locs, (refs->cap *= 2) * sizeof(int)) : palloc((refs->cap = 16) * sizeof(int));
			refs->locs[refs->n++] = ((ColumnRef *) node)->location;
		}
		return false;
	}
	return raw_expression_tree_walker(node, collect_expr_refs, refs);
}
static bool suggest_doc(void *tree, SiftStatus (*walk)(void *, const void *, bool, bool *, SiftErrBuf *), SiftMemTracker *mt, TupleTableSlot *slot, AttrNumber attno, MemoryContext doc_cx) {
	bool isnull, cont = false;
	Datum d = slot_getattr(slot, attno, &isnull);
	CHECK_FOR_INTERRUPTS();
	if (isnull)
		return false;
	MemoryContext old = MemoryContextSwitchTo(doc_cx);
	SIFT_RS_CALL(NULL, walk(tree, DatumGetJsonbP(d), sift_mem_pressure(mt, false) >= SIFT_MEM_SOFT, &cont, &_sift_eb));
	(void) (MemoryContextSwitchTo(old), MemoryContextReset(doc_cx));
	return cont;
}
static void names_op_body(int32 op, CpgCall *c) {
	if (op == 1) {
		if (c->i[0] == 0)
			c->p[0] = sift_namespace_name(get_rel_namespace((Oid) c->u[0]));
		else if (c->i[0] == 1) {
			SiftListLookupDecl *d = sift_list_lookup_parse(c->p[0], "");
			*(CListLookupItem *) c->p[1] = (CListLookupItem) {d->list_path, d->fk, d->schema[0], d->relation[0], d->entity_pk, d->entity_attr, d->schema[1], d->relation[1], d->lk_attr, d->key[0], d->key[1], d->raw[0], d->raw[1], d->out[0], d->out[1], d->where, d->bypass};
		} else if (c->i[0] == 2) {
			HeapTuple amtp = SearchSysCache1(AMOID, ObjectIdGetDatum((Oid) c->u[0]));
			(void) ((c->p[0] = HeapTupleIsValid(amtp) ? pstrdup(NameStr(((Form_pg_am) GETSTRUCT(amtp))->amname)) : NULL), (HeapTupleIsValid(amtp) ? (ReleaseSysCache(amtp), 0) : 0));
		} else
			c->p[0] = lappend(c->p[0], makeDefElem(pstrdup(c->p[1]), (Node *) makeString(c->p[2]), -1));
	} else if (op == 5) {
		FunctionCallInfo fc = c->p[0];
		if (!CALLED_AS_EVENT_TRIGGER(fc))
			ereport(ERROR, (errcode(ERRCODE_E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED), errmsg("not fired by the event trigger manager")));
		Node *stmt = ((EventTriggerData *) fc->context)->parsetree;
		if (IsA(stmt, AlterTableStmt) && castNode(AlterTableStmt, stmt)->objtype == OBJECT_TABLE)
			sift_check_alter_table_deps(stmt, RangeVarGetRelid(castNode(AlterTableStmt, stmt)->relation, NoLock, true), AlterTableGetLockLevel(castNode(AlterTableStmt, stmt)->cmds));
		RangeVar *rv = IsA(stmt, AlterObjectSchemaStmt) && (((AlterObjectSchemaStmt *) stmt)->objectType == OBJECT_TABLE || ((AlterObjectSchemaStmt *) stmt)->objectType == OBJECT_MATVIEW) ? ((AlterObjectSchemaStmt *) stmt)->relation : NULL;
		Oid relid = rv ? RangeVarGetRelid(rv, NoLock, true) : InvalidOid;
		c->u[0] = relid;
		if (OidIsValid(relid))
			(void) ((c->p[1] = sift_namespace_name(get_rel_namespace(relid))), (c->p[2] = sift_rel_name(relid)));
	} else if (op == 6) {
		Node *stmt = c->p[0];
		Oid relid = (Oid) c->u[0];
		RenameStmt *rs = IsA(stmt, RenameStmt) ? (RenameStmt *) stmt : NULL;
		AlterObjectSchemaStmt *as = IsA(stmt, AlterObjectSchemaStmt) ? (AlterObjectSchemaStmt *) stmt : NULL;
		(void) ((c->i[0] = 0), (OidIsValid(relid) ? (c->p[1] = sift_namespace_name(get_rel_namespace(relid))) : NULL));
		if (rs && (rs->renameType == OBJECT_SCHEMA || rs->renameType == OBJECT_COLUMN))
			(void) ((c->i[0] = rs->renameType == OBJECT_SCHEMA ? 1 : 2), (c->p[2] = rs->subname), (c->p[3] = rs->newname));
		else if (rs && (rs->renameType == OBJECT_TABLE || rs->renameType == OBJECT_MATVIEW || rs->renameType == OBJECT_INDEX))
			(void) ((c->i[0] = rs->renameType == OBJECT_INDEX ? 4 : 3), (c->u[1] = rs->renameType == OBJECT_INDEX && OidIsValid(relid) ? IndexGetRelation(relid, false) : InvalidOid), (c->p[2] = rs->relation->relname), (c->p[3] = rs->newname));
		else if (as && (as->objectType == OBJECT_TABLE || as->objectType == OBJECT_MATVIEW))
			(void) ((c->i[0] = 5), (c->p[3] = as->newschema));
	} else if (op == 8 || op == 9) {
		SIFT_INVARIANT(SPI_execute(op == 8 ? c->p[0] : "SELECT rel::pg_catalog.oid, name, value FROM sift.table_option_values WHERE name IN ('connect', 'scope') ORDER BY 1, 2", true, 0) == SPI_OK_SELECT, "%s", op == 8 ? (const char *) c->p[1] : "sift: table options failed");
		Oid *rels = SPI_processed > 0 ? palloc((Size) SPI_processed * sizeof(Oid)) : NULL;
		char **names = op == 9 && SPI_processed > 0 ? palloc((Size) SPI_processed * sizeof(char *)) : NULL, **vals = op == 9 && SPI_processed > 0 ? palloc((Size) SPI_processed * sizeof(char *)) : NULL;
		for (uint64 i = 0; i < SPI_processed; i++) {
			bool nl;
			rels[i] = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &nl));
			if (op == 9)
				(void) ((names[i] = SPI_getvalue(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 2)), (vals[i] = SPI_getvalue(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 3)));
		}
		(void) (op == 8 ? ((c->p[2] = rels), (c->i[0] = (int64) SPI_processed)) : ((c->p[0] = rels), (c->p[1] = names), (c->p[2] = vals), (c->i[0] = (int64) SPI_processed)));
	} else if (op == 16) {
		Oid ioid = (Oid) c->u[0];
		HeapTuple tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(ioid));
		SIFT_INVARIANT(HeapTupleIsValid(tp), "sift: cache lookup failed for index %u", ioid);
		Form_pg_index ix = (Form_pg_index) GETSTRUCT(tp);
		int *pa = palloc(Max(ix->indnatts, 1) * sizeof(int)), np = 0;
		for (int pos = 0; pos < ix->indnatts; pos++)
			if (ix->indkey.values[pos] == (AttrNumber) c->i[0] && strcmp(get_attname(ioid, pos + 1, false), c->p[0]) != 0)
				pa[np++] = pos;
		(void) (ReleaseSysCache(tp), (c->p[1] = pa), (c->i[1] = np));
	} else if (op == 17) {
		Relation attrel = table_open(AttributeRelationId, RowExclusiveLock);
		HeapTuple tp = SearchSysCacheCopy2(ATTNUM, ObjectIdGetDatum((Oid) c->u[0]), Int16GetDatum((int) c->i[0] + 1));
		if (!HeapTupleIsValid(tp))
			ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("column %d of relation with OID %u does not exist", (int) c->i[0] + 1, (Oid) c->u[0])));
		namestrcpy(&((Form_pg_attribute) GETSTRUCT(tp))->attname, c->p[0]);
		(void) (sift_cat_update(attrel, tp), heap_freetuple(tp), table_close(attrel, RowExclusiveLock), CommandCounterIncrement());
	} else if (op == 20) {
		ExprRefs refs = {.from = c->p[1]};
		char *sql = psprintf("SELECT %s", (const char *) c->p[0]);
		List *stmts = raw_parser(sql, RAW_PARSE_DEFAULT);
		if (list_length(stmts) != 1 || !IsA(linitial_node(RawStmt, stmts)->stmt, SelectStmt))
			ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("sift._names_expr: the argument is not one expression")));
		(void) (raw_expression_tree_walker(linitial_node(RawStmt, stmts)->stmt, collect_expr_refs, &refs), (c->p[2] = sql), (c->p[3] = refs.locs), (c->i[0] = refs.n));
	} else if (op == 21) {
		Node *stmt = c->p[0];
		if (!IsA(stmt, RenameStmt) && !IsA(stmt, AlterObjectSchemaStmt))
			return;
		SIFT_INVARIANT(SPI_connect() == SPI_OK_CONNECT, "sift: SPI_connect failed");
		((void (*)(bool)) c->p[2])(true);
		PG_TRY();
		{
			CF_CALL(NULL, ((SiftStatus (*)(void *, SiftErrBuf *)) c->p[1])(stmt, &_sift_eb));
		}
		PG_FINALLY();
		{
			(void) (((void (*)(bool)) c->p[2])(false), ((void (*)(void)) c->p[3])(), 0);
		}
		PG_END_TRY();
		SPI_finish();
	} else if (op == 22) {
		Relation rel = c->p[0];
		const SiftColSample *sample = c->p[1];
		void *tree = c->p[2];
		SiftStatus (*walk)(void *, const void *, bool, bool *, SiftErrBuf *) = c->p[3];
		uint32 (*docs)(const void *) = c->p[4];
		AttrNumber attno = (AttrNumber) c->i[0];
		int count = (int) c->i[1];
		MemoryContext tree_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift suggest paths"), doc_cx = AllocSetContextCreate(CurrentMemoryContext, "sift suggest document", ALLOCSET_SMALL_SIZES);
		SiftMemTracker mt;
		sift_mem_init_sub(&mt, "col_suggest", tree_cx, false, sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1));
		PG_TRY();
		{
			if (sample) {
				TupleTableSlot *slot = MakeSingleTupleTableSlot(RelationGetDescr(rel), &TTSOpsHeapTuple);
				int quota = (count + Max(sample->nranges, 1) - 1) / Max(sample->nranges, 1), range = -1, got = 0;
				for (int i = 0; i < sample->nrows && (int) docs(tree) < count; i++)
					(void) (sample->rows[i].range != range ? ((range = sample->rows[i].range), (got = 0)) : 0, got < quota ? (ExecStoreHeapTuple(sample->rows[i].tuple, slot, false), (got += suggest_doc(tree, walk, &mt, slot, attno, doc_cx))) : 0);
				ExecDropSingleTupleTableSlot(slot);
			} else {
				BlockNumber nblocks = RelationGetNumberOfBlocks(rel);
				bool heap = rel->rd_tableam == GetHeapamTableAmRoutine();
				int nchunks = heap ? (int) Min(SAMPLE_CHUNKS, nblocks) : 1;
				TupleTableSlot *slot = table_slot_create(rel, NULL);
				for (int ch = 0; ch < nchunks && (int) docs(tree) < count; ch++) {
					int quota = (count + nchunks - 1) / nchunks, got = 0;
					TableScanDesc scan = table_beginscan_strat(rel, GetActiveSnapshot(), 0, NULL, true, false);
					if (heap)
						heap_setscanlimits(scan, (BlockNumber) ((uint64) ch * nblocks / nchunks), Min(CHUNK_BLOCKS, Max(1, nblocks / nchunks)));
					while (got < quota && table_scan_getnextslot(scan, ForwardScanDirection, slot))
						got += suggest_doc(tree, walk, &mt, slot, attno, doc_cx);
					table_endscan(scan);
				}
				ExecDropSingleTupleTableSlot(slot);
			}
		}
		PG_FINALLY();
		{
			(void) (MemoryContextDelete(doc_cx), MemoryContextDelete(tree_cx));
		}
		PG_END_TRY();
	} else if (op == 23) {
		FunctionCallInfo fcinfo = c->p[0];
		ArrayType *a = PG_GETARG_ARRAYTYPE_P(0);
		Datum *elems;
		bool *nulls;
		int n;
		deconstruct_array_builtin(a, TEXTOID, &elems, &nulls, &n);
		for (int i = 0; i < n; i++)
			if (!nulls[i])
				elems[i] = CStringGetTextDatum(sift_names_rewrite_expr(TextDatumGetCString(elems[i]), c->p[1], c->p[2]));
		c->u[0] = PointerGetDatum(construct_md_array(elems, nulls, ARR_NDIM(a), ARR_DIMS(a), ARR_LBOUND(a), TEXTOID, -1, false, TYPALIGN_INT));
	} else if (op == 24) {
		Relation rel = c->p[0];
		Oid relid = RelationGetRelid(rel);
		if (pg_class_aclcheck(relid, GetUserId(), ACL_SELECT) != ACLCHECK_OK)
			aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(rel->rd_rel->relkind), RelationGetRelationName(rel));
		if (check_enable_rls(relid, InvalidOid, false) == RLS_ENABLED)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("\"%s\" has row-level security", RelationGetRelationName(rel)), errhint("Declare the paths by hand: the documents are not read past a policy.")));
		AttrNumber attno = get_attnum(relid, c->p[1]);
		c->i[0] = attno;
		if (attno != InvalidAttrNumber) {
			Form_pg_attribute a = TupleDescAttr(RelationGetDescr(rel), attno - 1);
			(void) ((c->u[0] = a->atttypid), (c->b[0] = sift_attr_is_virtual(a)));
		}
	} else if (op == 11) {
		Oid at[3] = {c->i[0] == 1 ? OIDOID : TEXTOID, c->i[0] == 0 ? OIDOID : TEXTOID, TEXTOID};
		Datum vs[3] = {c->i[0] == 1 ? ObjectIdGetDatum((Oid) c->u[0]) : CStringGetTextDatum(c->p[1]), c->i[0] == 0 ? ObjectIdGetDatum((Oid) c->u[0]) : CStringGetTextDatum(c->p[c->i[0] == 1 ? 1 : 2]), c->i[0] == 2 ? (Datum) 0 : CStringGetTextDatum(c->p[2])};
		SIFT_INVARIANT(SPI_execute_with_args(c->p[0], c->i[0] == 2 ? 2 : 3, at, vs, NULL, false, 0) >= 0, "sift: the update of a name failed");
	} else {
		Oid schema = op == 10 ? get_namespace_oid("sift", true) : InvalidOid;
		int n = 0;
		uint32 bh = 0, sh = 0;
		(void) (op == 10 ? (c->b[0] = OidIsValid(schema) && OidIsValid(get_relname_relid(c->p[0], schema))) : op == 12 ? (c->i[0] == 0 ? ((c->p[0] = oids_from_list(find_all_inheritors((Oid) c->u[0], NoLock, NULL), &n)), (int) (c->i[1] = n)) : ((c->p[4] = quote_qualified_identifier(c->p[0], c->p[1])), (int) (uintptr_t) (c->p[5] = quote_qualified_identifier(c->p[2], c->p[3])))) : c->i[0] == 0 ? ((c->b[0] = sift_derived_capture_identity(c->p[0], c->p[1], &bh, &sh)), (c->u[0] = bh), (int) (c->u[1] = sh)) : c->i[0] == 1 ? (sift_derived_rekey(c->p[0], c->p[1], (uint32) c->u[0], (uint32) c->u[1]), 0) : (sift_col_set_options(c->p[0], c->p[1]), 0));
	}
}
SiftStatus sift_cm_names_op(int32 op, CpgCall *c, SiftErrBuf *eb) { CF_TRY(eb, names_op_body(op, c)); }

static Datum cm_sql(int32 id, FunctionCallInfo fcinfo) {
	Datum out = 0;
	bool isnull = false;
	SIFT_RS_CALL(NULL, sift_rs_col_am_sql_dispatch(id, fcinfo, &out, &isnull, &_sift_eb));
	return isnull ? ((fcinfo->isnull = true), (Datum) 0) : out;
}
#define CM_SQL(fn, id) \
	PG_FUNCTION_INFO_V1(fn); \
	Datum fn(PG_FUNCTION_ARGS) { return cm_sql((id), fcinfo); }
#define CM_SQL_E(fn, id) \
	extern PGDLLEXPORT Datum fn(PG_FUNCTION_ARGS); \
	Datum fn(PG_FUNCTION_ARGS) { return cm_sql((id), fcinfo); }
CM_SQL(sift_cache_stats, 1)
CM_SQL(sift_shared_memory, 2)
CM_SQL(sift_shared_memory_pools, 3)
CM_SQL(sift_shared_memory_pools_visible, 4)
CM_SQL(sift_col_projection_filter_served, 5)
CM_SQL(sift_col_projection_index_sql, 6)
CM_SQL(sift_col_build_lock, 7)
CM_SQL(sift_col_conn_state, 8)
CM_SQL(sift_col_conn_fill, 9)
CM_SQL(sift_col_connection_state, 8)
CM_SQL(sift_col_connection_fill, 9)
CM_SQL(sift_col_connection_list, 10)
CM_SQL(sift_col_tracking, 20)
CM_SQL(sift_col_refresh, 21)
CM_SQL(sift_col_clustering, 22)
CM_SQL(sift_index_choices, 23)
CM_SQL(sift_col_track_old_rows, 24)
CM_SQL_E(sift_col_sections, 25)
CM_SQL_E(sift_worker_state, 26)
CM_SQL_E(sift_col_space, 27)
CM_SQL_E(sift_col_extents, 28)
CM_SQL_E(sift_col_shrink_history, 29)
CM_SQL_E(sift_col_index_info, 30)
CM_SQL_E(sift_col_segments, 31)
CM_SQL_E(sift_col_leaves, 32)
CM_SQL_E(sift_col_verify, 33)
CM_SQL_E(sift_col_maintain, 34)
CM_SQL_E(sift_col_maintenance_due, 35)
CM_SQL_E(sift_col_maintenance_status, 36)
CM_SQL_E(sift_worker_history, 37)
CM_SQL(sift_col_names_before, 40)
CM_SQL(sift_names_following, 41)
CM_SQL(sift_col_names_follow, 42)
CM_SQL(sift_names_expr, 43)
CM_SQL(sift_names_exprs, 44)
CM_SQL(sift_names_option, 45)
CM_SQL_E(sift_col_suggest_paths, 46)

static void route_amrescan(IndexScanDesc s, ScanKey k, int nk, ScanKey o, int no) { SCAN_OPS(s)->amrescan(s, k, nk, o, no); }
static int64 route_amgetbitmap(IndexScanDesc s, TIDBitmap *t) { return SCAN_OPS(s)->amgetbitmap(s, t); }
static bool route_amgettuple(IndexScanDesc s, ScanDirection d) { return SCAN_OPS(s)->amgettuple(s, d); }
static void route_amendscan(IndexScanDesc s) { SCAN_OPS(s)->amendscan(s); }
static void route_ammarkpos(IndexScanDesc s) { SCAN_OPS(s)->ammarkpos(s); }
static void route_amrestrpos(IndexScanDesc s) { SCAN_OPS(s)->amrestrpos(s); }
#if PG_VERSION_NUM >= 180000
static CompareType col_translatestrategy(StrategyNumber s, Oid f pg_attribute_unused()) { return (CompareType) sift_rs_col_translatestrategy(s); }
static StrategyNumber col_translatecmptype(CompareType c, Oid f pg_attribute_unused()) { return sift_rs_col_translatecmptype((int) c); }
#endif
Datum sift_col_handler(PG_FUNCTION_ARGS) {
	IndexAmRoutine *am = sift_am_routine(COL_STRAT_ARRAY_OVERLAP, 1, true);
	void *fns[11];
	bool offers = false;
	sift_rs_col_am_fns(fns);
	(void) ((am->ambuild = fns[0]), (am->ambuildempty = fns[1]), (am->aminsert = fns[2]), (am->ambulkdelete = fns[3]), (am->amvacuumcleanup = fns[4]), (am->amcostestimate = fns[5]), (am->amoptions = fns[6]), (am->ambuildphasename = fns[7]), (am->amvalidate = fns[8]), (am->ambeginscan = fns[9]), (am->amcanreturn = fns[10]), (am->amrescan = route_amrescan), (am->amgetbitmap = route_amgetbitmap), (am->amgettuple = route_amgettuple), (am->ammarkpos = route_ammarkpos), (am->amrestrpos = route_amrestrpos), (am->amendscan = route_amendscan), (am->amsearcharray = am->amsearchnulls = am->amcaninclude = am->amcanunique = true));
	SIFT_RS_CALL(NULL, sift_rs_col_offers_order(creating_extension, &offers, &_sift_eb));
	am->amcanorder = offers;
#if PG_VERSION_NUM >= 180000
	(void) ((am->amconsistentordering = offers), (am->amtranslatestrategy = col_translatestrategy), (am->amtranslatecmptype = col_translatecmptype));
#endif
	PG_RETURN_POINTER(am);
}
void sift_col_init(void) {
	(void) (sift_col_stmt_loaded(), sift_syscache_register(CLAOID, default_class_inval, 0), sift_syscache_register(AMOID, default_class_inval, 0), (prev_col_executor_start = ExecutorStart_hook), (ExecutorStart_hook = col_executor_start), (prev_col_executor_finish = ExecutorFinish_hook), (ExecutorFinish_hook = col_executor_finish));
	DefineCustomBoolVariable("sift.enable_col_scan", "Lets the planner use a sift_col index with the sift.col_*_ops operator classes as a bitmap index scan.", "On by default: the planner chooses it by cost against the b-trees and the sequential scan; off keeps the aggregate scans of SiftAgg only, see docs/COL-SCAN.md.", &sift_enable_col_scan, true, PGC_USERSET, 0, NULL, NULL, NULL);
	(void) (sift_col_scan_init(), (sift_cgord_strcmp = gord_strcmp), sift_cseg_probe_init());
#ifdef SIFT_TESTING
	DefineCustomBoolVariable("sift.agg_scope", "A scan of an index with the option scope answers the rows of a scope key (a join to its scope relation, or IN, EXISTS over it, by that key) from the scope segments of the index.", "Off: the planner does not recognise the scope forms, and a scan that carries one reads the entity path (the join as written).", &sift_agg_scope, true, PGC_USERSET, 0, NULL, NULL, NULL);
#endif
	sift_col_build_define_gucs();
#ifdef SIFT_TESTING
	sift_col_test_gucs();
#endif
	(void) ((col_relopt_kind = add_reloption_kind()), sift_maint_register_options(col_relopt_kind));
	SIFT_RS_CALL(NULL, sift_rs_col_init_relopts(col_relopt_kind, &_sift_eb));
}
#ifdef SIFT_TESTING
const void *sift_col_test_reloptions(const relopt_parse_elt **tab, int *n) {
	(void) ((*tab = col_relopt_tab), (*n = lengthof(col_relopt_tab)));
	return am_col_amoptions(0, false);
}
#endif
const SiftColOptions *sift_col_options(Relation index) {
	static SiftColOptions defaults = {.compact_l0_threshold = -1, .dead_scale_factor = -1, .write_buffer_limit = SIFT_DEFAULT_WRITE_BUFFER_LIMIT, .dead_rewrite_pct = SIFT_COL_DEAD_AUTO, .rollup_on_demand = true, .vacuum_truncate = true, .cluster_advice = true, .dict_lookup = SIFT_COL_DICT_AUTO, .cube_minmax = true, .key_table = true, .superunit = SIFT_SUPER_DEFAULT_FAN};
	if (index->rd_options && index->rd_rel->relam == sift_catalog()->col_am)
		return (const SiftColOptions *) index->rd_options;
	defaults.write_buffer_limit = (int) sift_limit(write_buffer_kb, SIFT_DEFAULT_WRITE_BUFFER_LIMIT);
	return &defaults;
}
