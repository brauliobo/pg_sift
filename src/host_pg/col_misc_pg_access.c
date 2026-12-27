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

uint64 sift_cm_am_oid(void) { return sift_catalog()->col_am; }
typedef struct AttributeInfo {
	Form_pg_attribute raw;
	const char *name;
	Oid type_oid, collation;
	int16 len;
	int32 typmod;
	bool by_value, not_null;
} AttributeInfo;
AttributeInfo attribute_info(TupleDesc desc, AttrNumber attno) {
	Form_pg_attribute a = TupleDescAttr(desc, attno - 1);
	return (AttributeInfo) {a, NameStr(a->attname), a->atttypid, a->attcollation,
		a->attlen, a->atttypmod, a->attbyval, a->attnotnull};
}
typedef struct CmCallInfo { void *result_info; uint64 argument; } CmCallInfo;
CmCallInfo sift_cm_call_info(void *fcinfo, int64 i0) {
	CmCallInfo result = {0}; FunctionCallInfo fc = fcinfo; ((result.result_info = fc->resultinfo), (i0 >= 0 && i0 < fc->nargs ? (result.argument = fc->args[i0].value) : 0));
	return result;
}
typedef struct CmFormatFlags { int64 phase; uint64 major; bool journal_ready; bool tracks_addresses; bool infer_paths; bool auto_key; } CmFormatFlags;
CmFormatFlags sift_cm_format_flags(void *p0) {
	CmFormatFlags result = {0}; const SiftColFormatOps *ops = p0; ((result.phase = ops->first_build_phase), (result.major = ops->major), (result.journal_ready = ops->journal && ops->journal->ready), (result.tracks_addresses = ops->tracks_addresses), (result.infer_paths = ops->infer_paths), (result.auto_key = ops->journal && ops->journal->accepts_auto_key));
	return result;
}
typedef struct CmIndexStatement { void *statement; void *name; } CmIndexStatement;
CmIndexStatement sift_cm_index_statement(void *parse) {
	CmIndexStatement result = {0}; Node *p = parse; (void) ((result.statement = p && IsA(p, IndexStmt) && !castNode(IndexStmt, p)->concurrent && castNode(IndexStmt, p)->accessMethod && strcmp(castNode(IndexStmt, p)->accessMethod, "sift_col") == 0 ? p : NULL), (result.name = result.statement ? (void *) castNode(IndexStmt, p)->idxname : NULL), 0);
	return result;
}
int sift_r3_shm_notes_copy(void *copy) { return sift_shm_notes_snapshot(copy); }
void sift_r3_opt_apply_aliases(void *p0) { SiftColOptions *o = p0; ((o->rollup && *((const char *) o + o->rollup) && !(o->rollup_leaves && *((const char *) o + o->rollup_leaves)) ? (o->rollup_leaves = o->rollup) : 0), (o->rollup_dims && *((const char *) o + o->rollup_dims) && !(o->rollup_columns && *((const char *) o + o->rollup_columns)) ? (o->rollup_columns = o->rollup_dims) : 0)); }
typedef struct CmOptionFields { int64 threshold; double scale; int64 superunit; void *order; void *changes; } CmOptionFields;
CmOptionFields sift_cm_option_fields(void *p0) {
	CmOptionFields result = {0}; SiftColOptions *o = p0; ((result.threshold = o->compact_l0_threshold), (result.scale = o->dead_scale_factor), (result.superunit = o->superunit), (result.order = o->key_order ? (char *) o + o->key_order : NULL), (result.changes = o->track_changes ? (char *) o + o->track_changes : NULL));
	return result;
}
typedef struct CmOptionString { int64 offset; void *value; } CmOptionString;
CmOptionString sift_cm_option_string(void *p0, int64 field_id) {
	CmOptionString result = {0}; SiftColOptions *o = p0; ((result.offset = *(const int *) ((const char *) o + col_opt_offs[field_id])), (result.value = result.offset ? (char *) o + result.offset : NULL));
	return result;
}
typedef struct RelationInfo {
	Oid am, heap_oid;
	bool is_col;
	uint32 file_number;
	Oid sift_am;
	int16 natts, nkeys;
	bool created_in_xact, plain_heap, valid, ready_and_live, partitioned;
	TupleDesc desc;
	const int16 *keys;
	void *cache;
	MemoryContext index_context;
} RelationInfo;
RelationInfo cm_rel_info(Relation r) {
	Form_pg_index ix = r->rd_index;
	Oid am = r->rd_rel->relam;
	return (RelationInfo) {
		.am = am, .heap_oid = ix ? ix->indrelid : InvalidOid, .is_col = am == sift_catalog()->col_am,
		.file_number = r->rd_locator.relNumber, .sift_am = sift_catalog()->am,
		.natts = ix ? ix->indnatts : 0, .nkeys = ix ? ix->indnkeyatts : 0,
		.created_in_xact = r->rd_createSubid != InvalidSubTransactionId,
		.plain_heap = r->rd_rel->relkind == RELKIND_RELATION && am == HEAP_TABLE_AM_OID,
		.valid = ix && ix->indisvalid, .ready_and_live = ix && ix->indisready && ix->indislive,
		.partitioned = r->rd_rel->relkind == RELKIND_PARTITIONED_INDEX,
		.desc = RelationGetDescr(r), .keys = ix ? ix->indkey.values : NULL,
		.cache = r->rd_amcache, .index_context = r->rd_indexcxt
	};
}
void sift_cm_set_cache(Relation rel, void *cache) { rel->rd_amcache = cache; }
bool sift_cm_partial(Relation rel) { return !heap_attisnull(rel->rd_indextuple, Anum_pg_index_indpred, NULL); }
int sift_cm_backend_pid(int number) { PGPROC *proc = number >= 0 && number != INVALID_PROC_NUMBER ? ProcNumberGetProc(number) : NULL; return proc ? proc->pid : 0; }
typedef struct CmScanKeys { void *keys; int64 count; } CmScanKeys;
CmScanKeys sift_cm_scan_keys(void *scan) {
	CmScanKeys result = {0}; (result.keys = ((IndexScanDesc) scan)->keyData), (result.count = ((IndexScanDesc) scan)->numberOfKeys);
	return result;
}
bool sift_r3_ix_rel_can_ios(Relation rel, Snapshot snap) { return rel && rel->rd_rel->relam == HEAP_TABLE_AM_OID && snap && snap->snapshot_type == SNAPSHOT_MVCC; }
bool sift_r3_pred_db_encoding_allows_like(void) { return GetDatabaseEncoding() == PG_UTF8 || pg_database_encoding_max_length() <= 1; }
int64 sift_r3_opt_super_fan_max(void) { return sift_limit(super_fan_max, SIFT_SUPER_MAX_FAN); }
bool sift_cm_lock_held(Oid oid, LOCKMODE mode) { return OidIsValid(oid) && CheckRelationOidLockedByMe(oid, mode, true); }
uint32 sift_r3_pred_hash_bytes(const uint8 *data, int len) { return data ? hash_bytes(data, len) : 0; }
typedef struct CmSnapshot { uint64 invalidation; uint64 command; uint64 xmin; uint64 xmax; uint64 count; } CmSnapshot;
CmSnapshot sift_cm_snapshot(void *p0) {
	CmSnapshot result = {0}; Snapshot snap = p0 ? (Snapshot) p0 : (ActiveSnapshotSet() ? GetActiveSnapshot() : NULL); (void) ((result.invalidation = SharedInvalidMessageCounter), (result.command = GetCurrentCommandId(false)), (result.xmin = snap ? snap->xmin : InvalidTransactionId), (result.xmax = snap ? snap->xmax : InvalidTransactionId), (result.count = snap ? snap->xcnt : 0), 0);
	return result;
}
typedef struct CmTriggerInfo { bool event_trigger; void *statement; bool trigger; uint64 trigger_oid; bool row; void *format_one; } CmTriggerInfo;
CmTriggerInfo sift_cm_trigger_info(void *fcinfo) {
	CmTriggerInfo result = {0}; FunctionCallInfo fc = fcinfo; (void) ((result.event_trigger = CALLED_AS_EVENT_TRIGGER(fc)), (result.statement = result.event_trigger ? ((EventTriggerData *) fc->context)->parsetree : NULL), (result.trigger = CALLED_AS_TRIGGER(fc)), (result.trigger_oid = result.trigger ? ((TriggerData *) fc->context)->tg_trigger->tgoid : 0), (result.row = result.trigger && TRIGGER_FIRED_FOR_ROW(((TriggerData *) fc->context)->tg_event) != 0), (result.format_one = (void *) &sift_col_f1_ops), 0);
	return result;
}
void sift_cm_reset_workers(void) {
#ifdef SIFT_TESTING
	sift_test_col_workers = 0;
#endif
}

SiftStatus sift_r3_ixscan_vm_all_visible(void *p0, uint32 blk, bool *vis_out, SiftErrBuf *err) { *vis_out = false; CF_TRY(err, SiftIxScan *s = p0; (*vis_out = VM_ALL_VISIBLE(s->rel, (BlockNumber) blk, &s->vmbuf))); }
SiftStatus sift_cm_alter_check(void *p0, void *p1, uint64 before, SiftErrBuf *eb) { CF_TRY(eb, const SiftColFormatOps *ops = p0; ops->alter_check(p1, (Datum) before)); }
SiftStatus sift_r3_col_ambeginscan_run_try(void *index, int nkeys, int norderbys, uint32 quar_flag, void **out, SiftErrBuf *err) { CF_TRY(err, ((sift_index_quarantined(index) ? (sift_quarantine_net(index, (uint32) quar_flag), 0) : 0), (*out = sift_col_ops(index)->ambeginscan(index, (int) nkeys, (int) norderbys)))); }
SiftStatus sift_r3_col_ambuild_run_try(void *p0, void *heap, void *p2, void *p3, void **out_res, SiftErrBuf *err) { CF_TRY(err, const SiftColFormatOps *ops = p0; IndexInfo *info = p3; if (info->ii_Concurrent && ops->major == SIFT_FORMAT_MAJOR && OidIsValid(sift_col_ric_origin(p2))) ereport(NOTICE, (errmsg("sift_col index \"%s\" will stay in Format 1", sift_col_final_name(p2)))); (*out_res = ops->ambuild(heap, p2, info)), sift_tbl_track_reindex_build(RelationGetRelid((Relation) p2), info->ii_Concurrent)); }
SiftStatus sift_r3_col_ambuildempty_run_try(void *p0, void *index, SiftErrBuf *err) { CF_TRY(err, const SiftColFormatOps *ops = p0; ops->ambuildempty(index)); }
SiftStatus sift_r3_col_ambulkdelete_run_try(void *info, void *stats, void *cb, void *cb_state, void **out, SiftErrBuf *err) { CF_TRY(err, (*out = sift_col_ops(((IndexVacuumInfo *) info)->index)->ambulkdelete(info, stats, cb, cb_state))); }
SiftStatus sift_cm_cache_stats_init(void *fcinfo, SiftErrBuf *eb) { CF_TRY(eb, sift_api_check_desc(((ReturnSetInfo *) ((FunctionCallInfo) fcinfo)->resultinfo)->setDesc, cache_types, 8, 8)); }
SiftStatus sift_r3_col_amcanreturn_run_try(void *index, int attno, bool *out, SiftErrBuf *err) { CF_TRY(err, (*out = !sift_index_quarantined(index) && sift_col_ops(index)->amcanreturn(index, (int) attno))); }
SiftStatus sift_r3_col_ops_check_build_try(void *p0, void *heap, void *index, SiftErrBuf *err) { CF_TRY(err, const SiftColFormatOps *ops = p0; (ops->check_build_features ? (ops->check_build_features(heap, index), 0) : 0)); }
SiftStatus sift_r3_col_default_opclass_present_try(bool *out, SiftErrBuf *err) { CF_TRY(err, (*out = OidIsValid(GetDefaultOpClass(ANYELEMENTOID, get_index_am_oid("sift_col", true))))); }
SiftStatus sift_cm_derived_leaves(void *p0, void *p1, void *r_ptr, void *defs, int64 i1, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, const SiftColFormatOps *ops = p0; (*result_out = ops->derived_leaves ? ops->derived_leaves(p1, r_ptr, defs, (int) i1, (int) *result_out) : (int) i1)); }
SiftStatus sift_cm_estimate_cost(void *p1, void *startup, void *total, void *selectivity, void *correlation, uint64 u0, void *root, double loop_count, SiftErrBuf *eb) {
	CF_TRY(eb, IndexPath *path = p1;
	Relation idx = index_open(path->indexinfo->indexoid, AccessShareLock);
	bool q = sift_quarantine_cost(idx, path->indexinfo->pages, startup, total, selectivity, correlation, (double *) (uintptr_t) u0);
	const SiftColFormatOps *iops = q ? NULL : sift_col_ops(idx);
	index_close(idx, NoLock);
	if (!q)
	(void) (iops->amcostestimate(root, path, loop_count, startup, total, selectivity, correlation, (double *) (uintptr_t) u0), (path->path.pathkeys == NIL ? (*(double *) correlation = 0.0) : 0.0)));
}
SiftStatus sift_r3_ixscan_fetch_heap(void *p0, bool *found_out, SiftErrBuf *err) { *found_out = false; CF_TRY(err, SiftIxScan *s = p0; *found_out = false; while (!*found_out && ((*found_out = index_fetch_heap(s->scan, s->slot)) || s->scan->xs_heap_continue)) ); }
SiftStatus sift_r3_col_ops_flush_held_try(void *p0, SiftErrBuf *err) { CF_TRY(err, const SiftColFormatOps *ops = p0; ops->flush_held()); }
SiftStatus sift_r3_ixscan_open_and_rescan(void *p0, void *keys, SiftErrBuf *err) { CF_TRY(err, SiftIxScan *s = p0; if (!s->scan) (s->scan = sift_index_beginscan(s->rel, s->ix, s->snap, s->nkeys)), (s->scan->xs_want_itup = s->ios), (s->slot = table_slot_create(s->rel, NULL)), (s->islot = s->ios ? MakeSingleTupleTableSlot(RelationGetDescr(s->rel), &TTSOpsVirtual) : NULL); index_rescan(s->scan, keys, s->nkeys, NULL, 0)); }
SiftStatus sift_r3_ixscan_index_row(void *p0, uint32 blk, void **slot_out, SiftErrBuf *err) { *slot_out = NULL; CF_TRY(err, SiftIxScan *s = p0; TupleTableSlot *slot = s->islot; PredicateLockPage(s->rel, (BlockNumber) blk, s->snap), ExecClearTuple(slot), memset(slot->tts_isnull, true, slot->tts_tupleDescriptor->natts * sizeof(bool)); for (int i = 0; i < s->natts; i++) slot->tts_values[s->att[i] - 1] = index_getattr(s->scan->xs_itup, s->pos[i], s->scan->xs_itupdesc, &slot->tts_isnull[s->att[i] - 1]); *slot_out = ExecStoreVirtualTuple(slot)); }
SiftStatus sift_cm_init_relation(void *p0, void *p1, void *r_ptr, void *defs, void *names, SiftErrBuf *eb) { CF_TRY(eb, const SiftColFormatOps *ops = p0; ops->init_rel(p1, r_ptr, defs, names)); }
SiftStatus sift_r3_col_aminsert_run_try(void *index, void *values, bool *isnull, void *heap_tid, void *heap, int check_unique, bool index_unchanged, void *index_info, bool *out_inserted, SiftErrBuf *err) { CF_TRY(err, (*out_inserted = sift_col_ops(index)->aminsert(index, values, isnull, heap_tid, heap, (IndexUniqueCheck) check_unique, index_unchanged, index_info))); }
SiftStatus sift_cm_ix_att_pos_pg(void *ix, int64 i0, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = index_can_return(ix, i0))); }
SiftStatus sift_cm_journal_ready(void *p0, void *parent, void *idx, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, const SiftColFormatOps *ops = p0; (*result_out = ops->journal->ready(parent, idx))); }
SiftStatus sift_cm_max_leaves(void *p0, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, const SiftColFormatOps *ops = p0; (*result_out = ops->max_leaves())); }
SiftStatus sift_r3_ixscan_next_non_ios(void *p0, void **slot_out, SiftErrBuf *err) { *slot_out = NULL; CF_TRY(err, SiftIxScan *s = p0; (*slot_out = index_getnext_slot(s->scan, ForwardScanDirection, s->slot) ? s->slot : NULL)); }
SiftStatus sift_r3_ixscan_next_tid(void *p0, bool *has_tid_out, uint32 *blk_out, SiftErrBuf *err) { *has_tid_out = false; *blk_out = UINT32_MAX; CF_TRY(err, SiftIxScan *s = p0; ItemPointer tid = index_getnext_tid(s->scan, ForwardScanDirection); ((*has_tid_out = tid != NULL), (*blk_out = tid ? ItemPointerGetBlockNumber(tid) : InvalidBlockNumber))); }
SiftStatus sift_r3_col_ops_buildphasename_try(void *p0, int64 phase, void **out, SiftErrBuf *err) { CF_TRY(err, const SiftColFormatOps *ops = p0; (*out = ops->ambuildphasename(phase))); }
SiftStatus sift_cm_proj_filter_served_pg(void *p0, void *p1, void *filter, bool *result_out, SiftErrBuf *eb) {
	CF_TRY(eb, Relation heap = p0, idx = p1;
	Oid uid;
	int sec, nest, x = -1;
	if (!sift_may_inspect_as(GetOuterUserId(), RelationGetRelid(heap)))
	aclcheck_error(ACLCHECK_NO_PRIV, OBJECT_TABLE, RelationGetRelationName(heap));
	GetUserIdAndSecContext(&uid, &sec), SetUserIdAndSecContext(heap->rd_rel->relowner, sec | SECURITY_RESTRICTED_OPERATION), (nest = NewGUCNestLevel()), RestrictSearchPath();
	List *pred = RelationGetIndexPredicate(idx);
	char *sql = psprintf("CREATE INDEX ON t USING sift_col (x) WHERE %s", (const char *) filter);
	ParseState *ps = make_parsestate(NULL);
	(ps->p_sourcetext = sql), addNSItemToQuery(ps, addRangeTableEntryForRelation(ps, heap, AccessShareLock, NULL, false, true), true, true, true);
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
	(*result_out = pred == NIL ? holds : predicate_implied_by(pred, conj, false) && (predicate_implied_by(conj, pred, false) || holds)), AtEOXact_GUC(false, nest), SetUserIdAndSecContext(uid, sec));
}
SiftStatus sift_cm_proj_quote_ident(bool b0, uint64 source, void *p0, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = (void *) (b0 ? quote_qualified_identifier(sift_namespace_name(get_rel_namespace(sift_rel_must_exist((Oid) source))), sift_rel_name((Oid) source)) : quote_identifier(p0)))); }
SiftStatus sift_r3_proj_validate_stmt(const char *sql, int nleaves, bool with, bool filtered, SiftErrBuf *err) { CF_TRY(err, (void) proj_parse_stmt(sql, nleaves, with, filtered)); }
SiftStatus sift_cm_reconcile(void *p0, void *p1, SiftErrBuf *eb) { CF_TRY(eb, const SiftColFormatOps *ops = p0; ops->track_reconcile(p1)); }
SiftStatus sift_cm_rekey_layout(void *p0, void *p1, void *s_ptr, uint64 hash, int64 attno, void *from, void *to, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, const SiftColFormatOps *ops = p0; (*result_out = ops->rekey_layout(p1, s_ptr, (uint32) hash, (int) attno, from, to))); }
SiftStatus sift_r3_require_stats_reader(const char *what, SiftErrBuf *err) { CF_TRY(err, sift_require_stats_reader(what)); }
SiftStatus sift_r3_ixscan_end_pg(void *p0, SiftErrBuf *err) { CF_TRY(err, SiftIxScan *s = p0; (void) (BufferIsValid(s->vmbuf) ? (ReleaseBuffer(s->vmbuf), 0) : 0, s->islot ? (ExecDropSingleTupleTableSlot(s->islot), 0) : 0, s->slot ? (ExecDropSingleTupleTableSlot(s->slot), 0) : 0, s->scan ? (index_endscan(s->scan), 0) : 0)); }
SiftStatus sift_r3_ixscan_slot_pair(void *slot, int16 att0, int16 att1, size_t *a, bool *na, size_t *b, bool *nb, SiftErrBuf *err) { CF_TRY(err, ((*a = slot_getattr(slot, (AttrNumber) att0, na)), (*b = slot_getattr(slot, (AttrNumber) att1, nb)))); }
SiftStatus sift_cm_stored_layout(void *p0, void *p1, bool *out_b0, uint32 *out_u0, uint32 *out_u1, SiftErrBuf *eb) { CF_TRY(eb, const SiftColFormatOps *ops = p0; (*out_b0 = ops->stored_layout(p1, out_u0, out_u1))); }
SiftStatus sift_cm_take_leaves(void *p0, void *p1, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, const SiftColFormatOps *ops = p0; (*result_out = ops->take_leaves && ops->take_leaves(p1))); }
SiftStatus sift_cm_track_trigger(void *p0, void *fcinfo, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, const SiftColFormatOps *ops = p0; (*result_out = ops->track_trigger(fcinfo))); }
SiftStatus sift_r3_col_amvacuumcleanup_run_try(void *info, void *stats, void **out, SiftErrBuf *err) { CF_TRY(err, (*out = sift_col_ops(((IndexVacuumInfo *) info)->index)->amvacuumcleanup(info, stats))); }

SiftStatus sift_cm_alter_base(void *p0, void *heap, SiftErrBuf *eb) { CF_TRY(eb, SiftListLookupSource lk = sift_list_lookup_source(p0); sift_derived_check_base_alter(heap, p0), sift_list_lookup_ddl(&lk)); }
SiftStatus sift_r3_opt_check_alter_gate_try(bool validate, SiftErrBuf *err) { CF_TRY(err, SIFT_TEST_GATE(validate && sift_test_alter_gate, 14)); }
SiftStatus sift_r3_pred_deconstruct_array_try(size_t arr_datum, uint32 *out_elemtype, void **out_elems, void **out_nulls, int *out_n, SiftErrBuf *err) { CF_TRY(err, ArrayType *arr = DatumGetArrayTypeP((Datum) arr_datum); Oid at = ARR_ELEMTYPE(arr); int16 len; bool byval, *nl; char align; Datum *el; int n; (*out_elemtype = key_base_type_c(at, NULL)->type_id), get_typlenbyvalalign(at, &len, &byval, &align), deconstruct_array(arr, at, len, byval, align, &el, &nl, &n), (*out_elems = el), (*out_nulls = nl), (*out_n = n)); }
SiftStatus sift_cm_attribute_expr(bool b0, int64 i1, uint64 aq, int64 i2, uint64 u1, void *idx, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = b0 ? (void *) makeVar(1, (AttrNumber) i1, (Oid) aq, (int32) i2, (Oid) u1, 0) : copyObject(list_nth(RelationGetIndexExpressions(idx), (int) i1)))); }
SiftStatus sift_cm_auto_parents(uint64 u0, void *stmt, void **out_p1, int64 *out_i1, SiftErrBuf *eb) {
	CF_TRY(eb, Oid child = (Oid) u0;
	int cap = 16, n = 0;
	uint64 *arr = NULL;
	Bitmapset *cols = NULL;
	foreach_node(IndexElem, elem, ((IndexStmt *) stmt)->indexParams) {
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
	(arr = !arr ? palloc(cap * sizeof(uint64)) : n >= cap ? repalloc(arr, (cap *= 2) * sizeof(uint64)) : arr), (arr[n++] = ((uint64) fk->confrelid << 16) | (uint16) to[0]);
	}
	}
	systable_endscan(scan), table_close(cat, AccessShareLock), bms_free(cols);
	}
	(*out_p1 = arr), (*out_i1 = n));
}
SiftStatus sift_cm_base_type(uint64 aq, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = getBaseType((Oid) aq))); }
SiftStatus sift_r3_lock_build_option_try(void *stmt, const char *name, void **out, SiftErrBuf *err) { CF_TRY(err, const char *val = ""; foreach_node(DefElem, opt, ((const IndexStmt *) stmt)->options) if (!opt->defnamespace && strcmp(opt->defname, name) == 0 && opt->arg) val = defGetString(opt); *out = (void *) val); }
SiftStatus sift_r3_opt_build_reloptions_try(size_t reloptions, bool validate, void **out, SiftErrBuf *err) { CF_TRY(err, (*out = build_reloptions((Datum) reloptions, validate, col_relopt_kind, sizeof(SiftColOptions), col_relopt_tab, lengthof(col_relopt_tab)))); }
SiftStatus sift_cm_check_acl(uint64 u0, bool sift_rs_col_sql_requires_maintain, SiftErrBuf *eb) { CF_TRY(eb, SiftApiAm am; Oid relid = (Oid) u0; if (get_rel_relkind(relid) != '\0' && sift_api_am_by_oid(get_rel_relam(relid), &am)) (void) (sift_rs_col_sql_requires_maintain ? (sift_check_maintain(relid), 0) : (sift_check_inspect(relid), 0))); }
SiftStatus sift_cm_check_relation(uint64 maj, uint64 indexoid, void *p1, bool b1, void *p0, bool heapallindexed, SiftErrBuf *eb) { CF_TRY(eb, SiftErrCtx ctx; void *arg[2] = {(void *) (uintptr_t) maj, NULL}; sift_inspect_expect((Oid) indexoid, p1, NULL); if (b1) { sift_check_maintain((Oid) indexoid), sift_errctx_push_diagnostic(&ctx, (Oid) indexoid); bool ok = sift_check_step(p0, SIFT_CHECK_WHOLE, sql_check_step_cb, arg); sift_errctx_pop(&ctx); if (ok) ((const SiftColFormatOps *) arg[1])->check(p0, (Oid) indexoid, heapallindexed); }); }
SiftStatus sift_r3_lock_child_relid_try(void *stmt, int mode, uint32 *out_oid, SiftErrBuf *err) { CF_TRY(err, (*out_oid = RangeVarGetRelidExtended(((IndexStmt *) stmt)->relation, (LOCKMODE) mode, RVR_MISSING_OK, RangeVarCallbackOwnsRelation, NULL))); }
SiftStatus sift_cm_children(void *heap, void *p1, void **out_p2, int64 *out_i1, uint64 *out_u0, SiftErrBuf *eb) { CF_TRY(eb, Oid origin = InvalidOid; int n = 0; ((*out_p2 = oids_from_list(sift_conn_build_children(heap, p1, &origin), &n)), (*out_i1 = n), (*out_u0 = origin))); }
SiftStatus sift_cm_close_relation(void *oc, SiftErrBuf *eb) { CF_TRY(eb, RelationClose(oc)); }
SiftStatus sift_cm_compare_key(void *func, void *arg, int64 attno, void *key, int64 len, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = ((int (*)(const void *, int, const char *, int)) func)(arg, (int) attno, key, (int) len))); }
SiftStatus sift_r3_conn_specs_try(void *index, void **out_specs, SiftErrBuf *err) { CF_TRY(err, (*out_specs = sift_conn_specs(index))); }
SiftStatus sift_cm_connection_text(void *p0, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = (void *) sift_conn_text(p0))); }
SiftStatus sift_r3_pred_date_midnight_try(Oid type, DateADT day, int64 *ts, SiftErrBuf *eb) {
	CF_TRY(eb, int overflow = 0;
		*ts = type == TIMESTAMPOID ? sift_date_to_ts(day, &overflow) : sift_date_to_tz(day, &overflow));
}
SiftStatus sift_r3_pred_ts_to_tz_try(Datum value, int64 *tz, int *overflow, SiftErrBuf *eb) {
	CF_TRY(eb, *overflow = 0; *tz = sift_ts_to_tz((Timestamp) value, overflow));
}
SiftStatus sift_cm_derived_am(uint64 indexoid, uint64 *out_u1, bool *out_b0, SiftErrBuf *eb) { CF_TRY(eb, Oid am = sift_relid_relam((Oid) indexoid); ((*out_u1 = am), (*out_b0 = sift_am_oid_is_derived(am)))); }
SiftStatus sift_r3_pred_coll_deterministic_try(uint32 collid, bool *out_det, SiftErrBuf *err) { CF_TRY(err, (*out_det = get_collation_isdeterministic((Oid) collid))); }
SiftStatus sift_r3_pred_eq_info_try(void *eq, uint32 *out_collid, uint32 *out_basetype, int32 *out_typmod, size_t *out_val, SiftErrBuf *err) { CF_TRY(err, const Const *k = lsecond(((const OpExpr *) eq)->args); ((*out_collid = ((const OpExpr *) eq)->inputcollid), (*out_basetype = getBaseType(k->consttype)), (*out_typmod = k->consttypmod), (*out_val = k->constvalue))); }
SiftStatus sift_r3_opt_expand_key_order_try(void **op, void *p1, int i1, bool autochosen, SiftErrBuf *err) { CF_TRY(err, SiftColOptions *o = *op;
	const SiftKeyOrderItem *items = p1;
	int n = (int) i1;
	size_t base = VARSIZE(o), need = 0;
	for (int i = 0; i < n; i++)
	need += strlen(items[i].name) + 1;
	o = repalloc(o, base + need + 1);
	char *dst = (char *) o + base;
	o->ko_n = n;
	for (int i = 0; i < n; i++)
	(o->ko_name[i] = dst - (char *) o), (o->ko_flags[i] = items[i].flags), (dst += sprintf(dst, "%s", items[i].name) + 1), pfree(items[i].name);
	sift_rs_col_expand_ko_offsets(o->ko_name, n, autochosen, &o->ko_lead, &o->ko_last, &o->ko_group, &o->ko_key), (o->ko_auto = autochosen), SET_VARSIZE(o, dst - (char *) o), (*op = o));
}
SiftStatus sift_cm_file_view(void *idx, void *p1, void **result_out, SiftErrBuf *eb) {
	CF_TRY(eb, Relation v = idx;
	Size osz = v->rd_options ? VARSIZE(v->rd_options) : 0;
	Relation nv = memcpy(palloc(MAXALIGN(sizeof(RelationData)) + osz), v, sizeof(RelationData));
	(nv->rd_options = osz > 0 ? memcpy((char *) nv + MAXALIGN(sizeof(RelationData)), v->rd_options, osz) : NULL), (nv->rd_locator = *(const RelFileLocator *) p1), (nv->rd_refcnt = 0), (nv->rd_smgr = NULL), (nv->rd_amcache = NULL), (nv->pgstat_enabled = false), (nv->pgstat_info = NULL), (nv->rd_indexcxt = AllocSetContextCreate(CurrentMemoryContext, "sift_col replaced file", ALLOCSET_SMALL_SIZES)), (*result_out = nv));
}
SiftStatus sift_cm_foreign_key(void *heap, int64 attno, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, *result_out = false; foreach_ptr(ForeignKeyCacheInfo, fk, RelationGetFKeyList(heap)) for (int i = 0; i < fk->nkeys; i++) *result_out |= fk->conkey[i] == (AttrNumber) attno); }
SiftStatus sift_cm_foreign_probe(SiftErrBuf *eb) { CF_TRY(eb, SIFT_NOTE_FOREIGN_PROBE()); }
SiftStatus sift_cm_free_view(void *p0, SiftErrBuf *eb) { CF_TRY(eb, Relation v = p0; RelationCloseSmgr(v), MemoryContextDelete(v->rd_indexcxt), pfree(v)); }
SiftStatus sift_cm_get_relation(uint64 child, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = RelationIdGetRelation((Oid) child))); }
SiftStatus sift_r3_lock_db_has_extension_try(bool *out, SiftErrBuf *err) { CF_TRY(err, (*out = sift_db_has_extension())); }
SiftStatus sift_cm_has_predicate(void *p0, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = RelationGetIndexPredicate(p0) != NIL)); }
SiftStatus sift_cm_index_column(void *idx, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_conn_index_column(idx, (AttrNumber) *result_out))); }
typedef struct CmIndexFlags { bool live, unique, pair; } CmIndexFlags;
SiftStatus sift_cm_index_flags(Oid oid, AttrNumber attno, CmIndexFlags *flags, SiftErrBuf *eb) {
	CF_TRY(eb, HeapTuple tuple = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(oid));
		*flags = (CmIndexFlags) {0};
		if (HeapTupleIsValid(tuple)) {
			Form_pg_index ix = (Form_pg_index) GETSTRUCT(tuple);
			bool plain = heap_attisnull(tuple, Anum_pg_index_indpred, NULL);
			flags->live = ix->indislive;
			flags->unique = plain && ix->indisunique && ix->indnatts == 1 && ix->indkey.values[0] == attno;
			flags->pair = plain && !ix->indisunique && ix->indnatts == 2 && ix->indnkeyatts == 2;
			ReleaseSysCache(tuple);
			if (flags->pair) {
				HeapTuple rel = SearchSysCache1(RELOID, ObjectIdGetDatum(oid));
				flags->pair = HeapTupleIsValid(rel) && !heap_attisnull(rel, Anum_pg_class_reloptions, NULL);
				if (HeapTupleIsValid(rel)) ReleaseSysCache(rel);
			}
		});
}
SiftStatus sift_cm_index_oids(void *rel, void **out_p1, int64 *out_i1, SiftErrBuf *eb) { CF_TRY(eb, int n = 0; ((*out_p1 = oids_from_list(RelationGetIndexList(rel), &n)), (*out_i1 = n))); }
SiftStatus sift_r3_conn_jrnl_inserted_rows_try(void *heap, void *index, void *from, uint64 *out_rows, SiftErrBuf *err) { CF_TRY(err, (*out_rows = J_OF(index)->inserted_rows(heap, index, from))); }
SiftStatus sift_cm_invalidate(void *p0, SiftErrBuf *eb) { CF_TRY(eb, CacheInvalidateRelcache(p0)); }
SiftStatus sift_cm_is_table(void *rel, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_tbl_is_table(rel))); }
SiftStatus sift_r3_conn_journal_alter_try(void *heap, void *index, SiftErrBuf *err) { CF_TRY(err, J_OF(index)->alter(heap, index)); }
SiftStatus sift_cm_journal_changed(void *p1, void *heap, void *stamp, void *snap, uint64 cap, bool heap_rows, void *out_keys, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = (int) J_OF(p1)->changed(heap, p1, stamp, snap, (uint32) cap, heap_rows, out_keys))); }
SiftStatus sift_r3_conn_jrnl_on_try(void *index, bool *out, SiftErrBuf *err) { CF_TRY(err, (*out = !sift_index_quarantined(index) && J_OF(index)->on(index))); }
SiftStatus sift_cm_journal_state(uint64 u0, void *idx, bool b0, void *heap, uint64 *out_u1, bool *out_b1, int64 *out_i1, uint64 *out_u2, SiftErrBuf *eb) { CF_TRY(eb, SiftErrCtx ctx; const SiftColJournalOps *j = sift_col_ops_of_major((uint16) u0)->journal; uint64 lin = 0, recs = 0; SiftConnStamp st; sift_errctx_push_diagnostic(&ctx, RelationGetRelid((Relation) idx)); (void) (b0 ? (*out_u1 = j->fill(idx, heap)) : ((*out_b1 = j->state(idx, &lin, &recs)), (*out_i1 = (int) j->take(heap, idx, GetTransactionSnapshot(), &st)), (*out_u1 = lin), (*out_u2 = recs))); sift_errctx_pop(&ctx)); }
SiftStatus sift_r3_conn_jrnl_take_try(void *heap, void *index, void *snap, void *stamp, int *out_why, SiftErrBuf *err) { CF_TRY(err, (*out_why = (int) J_OF(index)->take(heap, index, snap, stamp))); }
SiftStatus sift_r3_conn_jrnl_vouches_try(void *heap, void *index, void *stamp, void *snap, int *out_why, SiftErrBuf *err) { CF_TRY(err, (*out_why = (int) J_OF(index)->vouches(heap, index, stamp, snap))); }
SiftStatus sift_cm_lock(void *parent, int64 SHARE_LOCK, SiftErrBuf *eb) { CF_TRY(eb, LockRelation(parent, (LOCKMODE) SHARE_LOCK)); }
SiftStatus sift_cm_lock_conflicts(uint64 relid, int64 ROW_EXCLUSIVE_LOCK, void **out_p0, int64 *out_i2, SiftErrBuf *eb) { CF_TRY(eb, LOCKTAG tag; int count = 0; SET_LOCKTAG_RELATION(tag, MyDatabaseId, (Oid) relid); (*out_p0 = GetLockConflicts(&tag, (LOCKMODE) ROW_EXCLUSIVE_LOCK, &count)), (*out_i2 = count)); }
SiftStatus sift_cm_lock_oid(uint64 relid, int64 SHARE_ROW_EXCLUSIVE_LOCK, SiftErrBuf *eb) { CF_TRY(eb, LockRelationOid((Oid) relid, (LOCKMODE) SHARE_ROW_EXCLUSIVE_LOCK)); }
SiftStatus sift_r3_lock_log_waiting_try(uint32 relid, int count, const char *detail, SiftErrBuf *err) { CF_TRY(err, ereport(LOG, (errmsg("waiting for %d active writer(s) on %s: %s", (int) count, sift_rel_label((Oid) relid), (const char *) detail)))); }
SiftStatus sift_cm_major(void *p0, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_meta_resolve_major(p0))); }
SiftStatus sift_cm_memo_context(bool b0, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, ((*result_out = b0 ? sift_cache_create_context("sift cache plan memo") : sift_mem_allocset_create(TopTransactionContext, "sift planning memo")), (!b0 ? (MemoryContextRegisterResetCallback(*result_out, &plan_memo_cb), 0) : 0))); }
SiftStatus sift_cm_not_null(uint64 u0, int64 key, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_att_notnull_validated((Oid) u0, (AttrNumber) key))); }
SiftStatus sift_cm_open_inspect(uint64 oid, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_col_open_inspect((Oid) oid, NULL))); }
SiftStatus sift_cm_option_notice(void *new_name, void *old_name, SiftErrBuf *eb) { CF_TRY(eb, (void) (new_name ? sift_relopt_alias_notice(old_name, new_name) : sift_relopt_removed_notice(old_name), 0)); }
SiftStatus sift_cm_option_pairs(uint64 rc, void **out_p0, int64 *out_i1, SiftErrBuf *eb) { CF_TRY(eb, List *l = untransformRelOptions((Datum) rc); int n = list_length(l); int i = 0; CDefPair *arr = n > 0 ? palloc(n * sizeof(CDefPair)) : NULL; foreach_ptr(DefElem, def, l) arr[i++] = (CDefPair) {def->defname, defGetString(def)}; (*out_p0 = arr), (*out_i1 = n)); }
SiftStatus sift_cm_or_constant(void *p0, void **out_p2, bool *out_b0, uint64 *out_u0, uint64 *out_u1, SiftErrBuf *eb) {
	CF_TRY(eb, const Node *q = p0;
	const List *args = IsA(q, OpExpr) ? ((const OpExpr *) q)->args : IsA(q, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) q)->useOr ? ((const ScalarArrayOpExpr *) q)->args : NIL;
	bool flip = IsA(q, OpExpr) && list_length(args) == 2 && IsA(linitial(args), Const);
	const Var *v = list_length(args) == 2 ? list_nth(args, flip) : NULL;
	const Const *cn = v ? list_nth(args, !flip) : NULL;
	if ((*out_p2 = v && IsA(v, Var) && IsA(cn, Const) && !cn->constisnull ? (void *) v : NULL))
	(*out_b0 = IsA(q, OpExpr)), (*out_u0 = *out_b0 ? (flip ? get_commutator(((const OpExpr *) q)->opno) : ((const OpExpr *) q)->opno) : ((const ScalarArrayOpExpr *) q)->opno), (*out_u1 = cn->constvalue));
}
SiftStatus sift_cm_payload(uint64 u0, void **out_p0, int64 *out_i1, SiftErrBuf *eb) { CF_TRY(eb, struct varlena *t = pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) u0)); ((*out_p0 = VARDATA_ANY(t)), (*out_i1 = VARSIZE_ANY_EXHDR(t)))); }
SiftStatus sift_cm_peek_format(void *idx, uint64 *out_u0, uint64 *out_u1, uint64 *out_u2, SiftErrBuf *eb) { CF_TRY(eb, SiftMetaPeek p = sift_meta_peek_format(idx); ((*out_u0 = p.status), (*out_u1 = p.major), (*out_u2 = p.flags))); }
SiftStatus sift_r3_lock_is_plain_heap_try(uint32 oid, bool *out_plain, SiftErrBuf *err) { CF_TRY(err, HeapTuple t = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) oid)); *out_plain = HeapTupleIsValid(t) && ((Form_pg_class) GETSTRUCT(t))->relkind == RELKIND_RELATION && ((Form_pg_class) GETSTRUCT(t))->relam == HEAP_TABLE_AM_OID && !((Form_pg_class) GETSTRUCT(t))->relispartition; if (HeapTupleIsValid(t)) ReleaseSysCache(t)); }
SiftStatus sift_cm_refuse_alter(void *p0, void *p1, SiftErrBuf *eb) { CF_TRY(eb, sift_lane_alter_refuse(p0, p1)); }
SiftStatus sift_cm_register_option(bool b1, uint64 u0, int64 i1, void *p0, void *p1, int64 i2, int64 i3, int64 i4, double d0, double d1, double d2, bool b0, void *p2, SiftErrBuf *eb) {
	CF_TRY(eb, LOCKMODE lm = b1 ? AccessExclusiveLock : ShareUpdateExclusiveLock;
	uint32 k = (uint32) u0;
	int kind = (int) i1;
	(kind == 0 ? (add_int_reloption(k, p0, p1, (int) i2, (int) i3, (int) i4, lm), 0) : kind == 1 ? (add_real_reloption(k, p0, p1, d0, d1, d2, lm), 0) : kind == 2 ? (add_bool_reloption(k, p0, p1, b0, lm), 0) : kind == 3 ? (add_string_reloption(k, p0, p1, p2, i2 == 26 ? sift_list_lookup_validate : sift_rs_col_opt_validator_fn((int) i2), lm), 0) : (add_enum_reloption(k, p0, p1, kind == 4 ? arrlen_names : dictlk_names, kind == 4 ? SIFT_COL_ARRLEN_AUTO : SIFT_COL_DICT_AUTO, "Valid values are \"auto\", \"on\" and \"off\".", lm), 0)));
}
bool sift_cm_reindexing(void *p0) { return ReindexIsProcessingIndex(RelationGetRelid((Relation) p0)); }
SiftStatus sift_cm_relation_am(uint64 oid, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = get_rel_relam((Oid) oid))); }
SiftStatus sift_r3_lock_rel_name_try(uint32 oid, void **out, SiftErrBuf *err) { CF_TRY(err, (*out = get_rel_name((Oid) oid))); }
SiftStatus sift_cm_relation_oid(uint64 hoid, void *schema, void *name, int64 lockmode, bool missing_ok, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = sift_conn_relation_oid((Oid) hoid, schema, name, (LOCKMODE) lockmode, missing_ok))); }
SiftStatus sift_cm_relation_options(void *p0, bool *out_b0, uint64 *out_u0, SiftErrBuf *eb) { CF_TRY(eb, Oid rid = RelationGetRelid((Relation) p0); HeapTuple t = SearchSysCache1(RELOID, ObjectIdGetDatum(rid)); SIFT_INVARIANT(HeapTupleIsValid(t), "sift_col: the pg_class row of index %u exists", rid); Datum d = SysCacheGetAttr(RELOID, t, Anum_pg_class_reloptions, out_b0); (*out_u0 = *out_b0 ? 0 : PointerGetDatum(PG_DETOAST_DATUM_COPY(d))), ReleaseSysCache(t)); }
SiftStatus sift_cm_root_tuples(void *p0, uint64 blk, void *p1, SiftErrBuf *eb) { CF_TRY(eb, Buffer buf = ReadBuffer(p0, (BlockNumber) blk); LockBuffer(buf, BUFFER_LOCK_SHARE), heap_get_root_tuples(BufferGetPage(buf), p1), UnlockReleaseBuffer(buf)); }
SiftStatus sift_r3_pred_extract_scankey_try(void *keys, int idx, void *idesc, void *out, SiftErrBuf *err) {
	CF_TRY(err, const ScanKeyData *k = &((const ScanKeyData *) keys)[(int) idx];
	Form_pg_attribute att = TupleDescAttr((TupleDesc) idesc, k->sk_attno - 1);
	int32 tm = att->atttypmod;
	const TypeCacheEntry *ty = key_base_type_c(att->atttypid, &tm);
	Oid ct = ty->type_id, at = OidIsValid(k->sk_subtype) && k->sk_subtype != ct ? key_base_type_c(k->sk_subtype, NULL)->type_id : ct;
	*(CScanKeyView *) out = (CScanKeyView) {k->sk_flags, k->sk_attno, k->sk_strategy, k->sk_subtype, k->sk_collation, k->sk_argument, ct, at, tm, att->atttypmod, ty->typtype == TYPTYPE_RANGE});
}
SiftStatus sift_r3_pred_handed_sel_try(void *root, void *p1, bool infix, double *out_sel, SiftErrBuf *err) { CF_TRY(err, const IndexPath *path = p1;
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
	SIFT_RS_CALL(NULL, sift_rs_col_like_handed_pattern(pat, (int) strlen(pat), infix, &hpat, &kind, &_sift_eb));
	if (kind == 1)
	handed = make_opclause(oe->opno, oe->opresulttype, false, linitial(oe->args), (Expr *) makeConst(cn->consttype, cn->consttypmod, cn->constcollid, -1, CStringGetTextDatum(hpat), false, false), oe->opcollid, oe->inputcollid);
	else if (kind == 2) {
	NullTest *nt = makeNode(NullTest);
	(nt->arg = linitial(oe->args)), (nt->nulltesttype = IS_NOT_NULL), (nt->location = -1), (handed = (Expr *) nt);
	}
	}
	quals = lappend(quals, handed ? (Node *) handed : (Node *) ri);
	}
	*out_sel = quals == NIL ? 1.0 : clauselist_selectivity(root, quals, path->indexinfo->rel->relid, JOIN_INNER, NULL));
}
SiftStatus sift_cm_sql_callback(bool b2, uint64 relid, uint64 u1, int64 sql_fn, void *fcinfo, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, SiftErrCtx ctx; (void) (b2 ? (sift_errctx_push_diagnostic(&ctx, (Oid) relid), 0) : 0, (*result_out = sift_col_ops_of_major((uint16) u1)->sql((SiftColSqlFn) sql_fn, fcinfo)), b2 ? (sift_errctx_pop(&ctx), 0) : 0)); }
SiftStatus sift_cm_storage_info(void *p0, bool *out_b0, bool *out_b1, bool *out_b2, void **out_p1, SiftErrBuf *eb) { CF_TRY(eb, SiftApiAm am; Relation rel = p0; (*out_b0 = sift_api_am_of(rel, &am) && am != SIFT_API_BM25), (*out_b1 = *out_b0 && sift_api_am_is_derived(am)), (*out_b2 = RELKIND_HAS_STORAGE(rel->rd_rel->relkind)), (*out_p1 = *out_b1 ? (void *) sift_api_am_name(am) : NULL)); }
SiftStatus sift_cm_text_length(void *p0, int64 i1, int64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = pg_mbstrlen_with_len(p0, (int) i1))); }
SiftStatus sift_cm_track_context(void **result_out, SiftErrBuf *eb) { CF_TRY(eb, if (!track_hooked && (track_hooked = true)) sift_syscache_register(RELOID, track_inval_cb, 0), sift_xact_callback(track_xact_cb, NULL), sift_subxact_callback(track_subxact_cb, NULL); (void) (sift_xact_touch(), (*result_out = served_cx = served_cx ? served_cx : AllocSetContextCreate(TopTransactionContext, "sift_col track cache", ALLOCSET_SMALL_SIZES)))); }
SiftStatus sift_cm_try_lock(void *parent, int64 SHARE_LOCK, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = ConditionalLockRelation(parent, (LOCKMODE) SHARE_LOCK))); }
SiftStatus sift_r3_lock_conditional_oid_try(uint32 oid, int mode, bool *out_ok, SiftErrBuf *err) { CF_TRY(err, (*out_ok = ConditionalLockRelationOid((Oid) oid, (LOCKMODE) mode))); }
SiftStatus sift_cm_try_open(uint64 relid, int64 lockmode, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, (*result_out = try_relation_open((Oid) relid, (LOCKMODE) lockmode))); }
SiftStatus sift_r3_pred_tz_to_date_try(size_t d, int32 *out_day, bool *out_valid_neighbors, SiftErrBuf *err) { CF_TRY(err, DateADT day = DatumGetDateADT(DirectFunctionCall1(timestamptz_date, (Datum) d)); ((*out_day = day), (*out_valid_neighbors = IS_VALID_DATE(day - 1) && IS_VALID_DATE(day + 1)))); }
SiftStatus sift_cm_unchanged(void *p1, void *heap, void *stamp, void *snap, bool *out_b1, bool *out_b0, SiftErrBuf *eb) { CF_TRY(eb, ((*out_b1 = J_OF(p1)->unchanged != NULL), (*out_b0 = *out_b1 && J_OF(p1)->unchanged(heap, p1, stamp, snap)))); }
SiftStatus sift_r3_lock_unlock_oid_try(uint32 oid, int mode, SiftErrBuf *err) { CF_TRY(err, UnlockRelationOid((Oid) oid, (LOCKMODE) mode)); }
SiftStatus sift_r3_lock_wait_for_lockers_try(uint32 relid, int mode, SiftErrBuf *err) { CF_TRY(err, LOCKTAG tag; SET_LOCKTAG_RELATION(tag, MyDatabaseId, (Oid) relid); WaitForLockers(tag, (LOCKMODE) mode, false)); }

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
bool sift_r3_th_is_binary_upgrade(void) { return IsBinaryUpgrade; }
void sift_r3_th_list_free_deep(void *list) { list_free_deep(list); }
void sift_cm_th_register_swap_xact(bool b0) { (void) (b0 ? RegisterXactCallback(r3_hear_swap_xact_cb, NULL) : UnregisterXactCallback(r3_hear_swap_xact_cb, NULL), 0); }
void sift_r3_th_usleep(int64 usec) { pg_usleep(usec); }
SiftStatus sift_cm_register_reset(SiftErrBuf *eb) { CF_TRY(eb, MemoryContextCallback *cb = MemoryContextAlloc(ActivePortal->portalContext, sizeof*cb); (*cb = (MemoryContextCallback) {.func = r3_clear_ric_cb}), MemoryContextRegisterResetCallback(ActivePortal->portalContext, cb)); }
SiftStatus sift_cm_reindex_heap(uint64 copy, uint64 u1, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, if (ActivePortal && ActivePortal->commandTag == CMDTAG_REINDEX) { CommandCounterIncrement(); if (get_rel_relam((Oid) copy) == (Oid) u1 && get_rel_relkind((Oid) copy) == RELKIND_INDEX) { HeapTuple tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum((Oid) copy)); SIFT_INVARIANT(HeapTupleIsValid(tup), "created index has no pg_index row"); (*result_out = ((Form_pg_index) GETSTRUCT(tup))->indisready ? InvalidOid : ((Form_pg_index) GETSTRUCT(tup))->indrelid), ReleaseSysCache(tup); } }); }
SiftStatus sift_r3_th_create_trigger(uint32 u0, void *p0, int i0, SiftErrBuf *err) { CF_TRY(err, Oid relid = (Oid) u0, fn = th_lookup_func(false);
	Relation index = p0;
	int ev = (int) i0;
	bool row = sift_col_track_ctid(index);
	const char *pfx = ev == HEAR_BOTH ? "sift_track_" : (ev & HEAR_EVENT(1)) ? "sift_track_update_" : "sift_track_delete_", *inm = RelationGetRelationName(index);
	CreateTrigStmt *st = makeNode(CreateTrigStmt);
	TriggerTransition *tt = makeNode(TriggerTransition);
	(tt->name = "old_rows"), (tt->isTable = true), (st->trigname = psprintf("%s%.*s", pfx, pg_mbcliplen(inm, strlen(inm), HEAR_NAME_MAX - (int) strlen(pfx)), inm)), (st->relation = makeRangeVar(get_namespace_name(get_rel_namespace(relid)), get_rel_name(relid), -1)), (st->funcname = list_make2(makeString("sift"), makeString(HEAR_FUNCTION))), (st->args = list_make1(makeString(psprintf("%u", RelationGetRelid(index))))), (st->row = row), (st->timing = TRIGGER_TYPE_AFTER), (st->events = ((ev & HEAR_EVENT(0)) ? TRIGGER_TYPE_DELETE : 0) | ((ev & HEAR_EVENT(1)) ? TRIGGER_TYPE_UPDATE : 0)), (st->transitionRels = row ? NIL : list_make1(tt));
	ObjectAddress trig = sift_create_trigger(st, relid, fn), idx;
	ObjectAddressSet(idx, RelationRelationId, RelationGetRelid(index));
	sift_depend(&idx, &trig, DEPENDENCY_NORMAL));
}
SiftStatus sift_cm_th_direct_parents(uint64 u0, void **out_p0, int64 *out_i0, SiftErrBuf *eb) {
	CF_TRY(eb, Relation rel = table_open(InheritsRelationId, AccessShareLock);
	ScanKeyData key;
	List *dir = NIL;
	ScanKeyInit(&key, Anum_pg_inherits_inhrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) u0));
	SysScanDesc scan = systable_beginscan(rel, InheritsRelidSeqnoIndexId, true, NULL, 1, &key);
	HeapTuple tup;
	while (HeapTupleIsValid(tup = systable_getnext(scan)))
	dir = lappend_oid(dir, ((Form_pg_inherits) GETSTRUCT(tup))->inhparent);
	int n = 0;
	systable_endscan(scan), table_close(rel, AccessShareLock), (*out_p0 = oids_from_list(dir, &n)), (*out_i0 = n));
}
SiftStatus sift_r3_th_drop_trigger(void *index, uint32 trig_oid, SiftErrBuf *err) { CF_TRY(err, sift_undepend(RelationRelationId, RelationGetRelid((Relation) index), DEPENDENCY_NORMAL, TriggerRelationId, (Oid) trig_oid), CommandCounterIncrement(), sift_col_track_delete_trigger((Oid) trig_oid)); }
SiftStatus sift_r3_th_enable_trigger(void *p0, uint32 relid, void *name, SiftErrBuf *err) { CF_TRY(err, Relation heap = p0, rel = (Oid) relid == RelationGetRelid(heap) ? heap : table_open((Oid) relid, AccessShareLock); (void) (EnableDisableTrigger(rel, name, InvalidOid, TRIGGER_FIRES_ALWAYS, false, false, ShareRowExclusiveLock), rel != heap ? (table_close(rel, NoLock), 0) : 0)); }
SiftStatus sift_r3_th_find_trigs(void *index, bool row, void **out_list, SiftErrBuf *err) { *out_list = NULL;
	CF_TRY(err, Oid fn = th_lookup_func(true);
	List *trigs = NIL;
	if (OidIsValid(fn)) {
	Relation drel = table_open(DependRelationId, AccessShareLock);
	for (int pass = 0; pass < 2 && trigs == NIL; pass++) {
	ScanKeyData key[2];
	ScanKeyInit(&key[0], pass == 0 ? Anum_pg_depend_classid : Anum_pg_depend_refclassid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationRelationId));
	ScanKeyInit(&key[1], pass == 0 ? Anum_pg_depend_objid : Anum_pg_depend_refobjid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum(RelationGetRelid((Relation) index)));
	SysScanDesc scan = systable_beginscan(drel, pass == 0 ? DependDependerIndexId : DependReferenceIndexId, true, NULL, 2, key);
	HeapTuple tup;
	while (HeapTupleIsValid(tup = systable_getnext(scan))) {
	Form_pg_depend d = (Form_pg_depend) GETSTRUCT(tup);
	if (d->refobjsubid == 0 && ((pass == 0 && d->refclassid == TriggerRelationId && d->deptype == DEPENDENCY_NORMAL) || (pass == 1 && d->classid == TriggerRelationId && d->deptype == DEPENDENCY_AUTO)))
	th_read_trigger(fn, pass == 0 ? d->refobjid : d->objid, &trigs, row);
	}
	systable_endscan(scan);
	}
	table_close(drel, AccessShareLock);
	}
	*out_list = trigs);
}
SiftStatus sift_r3_th_list_append_ptr(void *list, void *p, bool unique, void **out_list, SiftErrBuf *err) { *out_list = list; CF_TRY(err, (*out_list = unique ? list_append_unique_ptr(list, p) : lappend(list, p))); }
SiftStatus sift_cm_th_list_to_ptr_array(void *p0, void **out_p1, int64 *out_i0, SiftErrBuf *eb) { CF_TRY(eb, int n = list_length(p0); int i = 0; void **arr = n > 0 ? palloc(n * sizeof(void *)) : NULL; foreach_ptr(void, p, (const List *) p0) arr[i++] = p; (*out_p1 = (void *) arr), (*out_i0 = n)); }
SiftStatus sift_r3_th_lock_to_arm_heap(void *heap, uint32 relid, SiftErrBuf *err) { CF_TRY(err, (!CheckRelationLockedByMe(heap, ShareRowExclusiveLock, true) && !ConditionalLockRelationOid((Oid) relid, ShareRowExclusiveLock) ? (sift_col_drain_writers((Oid) relid, ShareRowExclusiveLock), LockRelationOid((Oid) relid, ShareRowExclusiveLock), 0) : 0)); }
SiftStatus sift_r3_th_oid_list_make(void *oids, int i0, void **out_list, SiftErrBuf *err) { *out_list = NULL; CF_TRY(err, int n = (int) i0; List *l = NIL; for (int k = 0; k < n; k++) l = lappend_oid(l, ((const Oid *) oids)[k]); (*out_list = (void *) l)); }
SiftStatus sift_r3_th_open_copy_origin(void *p0, void *index, uint32 origin, void **orig_out, SiftErrBuf *err) { *orig_out = NULL;
	CF_TRY(err, Relation heap = p0, idx = index, o = OidIsValid((Oid) origin) && (Oid) origin != RelationGetRelid(idx) ? try_relation_open((Oid) origin, AccessShareLock) : NULL;
	if (o) {
	Form_pg_index a = idx->rd_index, b = o->rd_index;
	if (o->rd_rel->relkind == RELKIND_INDEX && o->rd_rel->relam == idx->rd_rel->relam && b->indrelid == RelationGetRelid(heap) && b->indnatts == a->indnatts && b->indnkeyatts == a->indnkeyatts && b->indisunique == a->indisunique && memcmp(b->indkey.values, a->indkey.values, a->indnatts * sizeof(int16)) == 0 && memcmp(o->rd_opfamily, idx->rd_opfamily, a->indnkeyatts * sizeof(Oid)) == 0 && memcmp(o->rd_indcollation, idx->rd_indcollation, a->indnkeyatts * sizeof(Oid)) == 0 && equal(RelationGetIndexExpressions(o), RelationGetIndexExpressions(idx)) && equal(RelationGetIndexPredicate(o), RelationGetIndexPredicate(idx)))
	*orig_out = o;
	else
	relation_close(o, AccessShareLock);
	});
}
SiftStatus sift_r3_th_subscribed(uint32 relid, bool *out, SiftErrBuf *err) { *out = false;
	CF_TRY(err, Relation volatile rel = NULL;
	SysScanDesc volatile scan = NULL;
	ScanKeyData key;
	PG_TRY();
	{
	rel = table_open(SubscriptionRelRelationId, AccessShareLock);
	ScanKeyInit(&key, Anum_pg_subscription_rel_srrelid, BTEqualStrategyNumber, F_OIDEQ, ObjectIdGetDatum((Oid) relid));
	scan = systable_beginscan(rel, InvalidOid, false, NULL, 1, &key);
	*out = HeapTupleIsValid(systable_getnext(scan));
	}
	PG_FINALLY();
	{
	(void) (scan ? (systable_endscan(scan), 0) : 0, rel ? (table_close(rel, AccessShareLock), 0) : 0);
	}
	PG_END_TRY());
}
SiftStatus sift_r3_th_swap_pre_commit_one(uint32 u0, uint32 u1, void *triggers, int ntriggers, bool *done_out, SiftErrBuf *err) { *done_out = false; CF_TRY(err, Oid origin = (Oid) u0, copy_oid = (Oid) u1; if ((*done_out = get_index_isvalid(copy_oid)) && !get_index_isvalid(origin)) { Relation copy = index_open(copy_oid, NoLock); List *sw = sift_col_hear_find(copy, false); foreach_ptr(HearTrig, t, sw) move_trigger_dep(copy_oid, origin, t->oid); for (int i = 0; i < (int) ntriggers; i++) move_trigger_dep(origin, copy_oid, ((const Oid *) triggers)[i]); list_free_deep(sw), index_close(copy, NoLock); }); }
SiftStatus sift_r3_th_track_function(bool missing_ok, uint32 *out, SiftErrBuf *err) { *out = 0; CF_TRY(err, (*out = th_lookup_func(missing_ok))); }
bool sift_cm_writer_lock(uint64 oid) { return CheckRelationOidLockedByMe((Oid) oid, RowExclusiveLock, false); }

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
SiftStatus sift_cm_names_am_name(uint64 info, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, HeapTuple amtp = SearchSysCache1(AMOID, ObjectIdGetDatum((Oid) info)); (*result_out = HeapTupleIsValid(amtp) ? pstrdup(NameStr(((Form_pg_am) GETSTRUCT(amtp))->amname)) : NULL), (HeapTupleIsValid(amtp) ? (ReleaseSysCache(amtp), 0) : 0)); }
SiftStatus sift_cm_names_append_option(void *p1, void *text, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, *result_out = lappend(*result_out, makeDefElem(pstrdup(p1), (Node *) makeString(text), -1))); }
SiftStatus sift_cm_names_before_ddl(void *fcinfo, uint64 *out_u0, void **out_p1, void **out_p2, SiftErrBuf *eb) {
	CF_TRY(eb, FunctionCallInfo fc = fcinfo;
	if (!CALLED_AS_EVENT_TRIGGER(fc))
	ereport(ERROR, (errcode(ERRCODE_E_R_I_E_EVENT_TRIGGER_PROTOCOL_VIOLATED), errmsg("not fired by the event trigger manager")));
	Node *stmt = ((EventTriggerData *) fc->context)->parsetree;
	if (IsA(stmt, AlterTableStmt) && castNode(AlterTableStmt, stmt)->objtype == OBJECT_TABLE)
	sift_check_alter_table_deps(stmt, RangeVarGetRelid(castNode(AlterTableStmt, stmt)->relation, NoLock, true), AlterTableGetLockLevel(castNode(AlterTableStmt, stmt)->cmds));
	RangeVar *rv = IsA(stmt, AlterObjectSchemaStmt) && (((AlterObjectSchemaStmt *) stmt)->objectType == OBJECT_TABLE || ((AlterObjectSchemaStmt *) stmt)->objectType == OBJECT_MATVIEW) ? ((AlterObjectSchemaStmt *) stmt)->relation : NULL;
	Oid relid = rv ? RangeVarGetRelid(rv, NoLock, true) : InvalidOid;
	*out_u0 = relid;
	if (OidIsValid(relid))
	(*out_p1 = sift_namespace_name(get_rel_namespace(relid))), (*out_p2 = sift_rel_name(relid)));
}
SiftStatus sift_cm_names_capture_identity(void *heap, void *p1, bool *out_b0, uint64 *out_u0, uint64 *out_u1, SiftErrBuf *eb) { CF_TRY(eb, uint32 bh = 0; uint32 sh = 0; ((*out_b0 = sift_derived_capture_identity(heap, p1, &bh, &sh)), (*out_u0 = bh), (*out_u1 = sh))); }
SiftStatus sift_cm_names_catalog_exists(void *p0, bool *result_out, SiftErrBuf *eb) { CF_TRY(eb, Oid schema = get_namespace_oid("sift", true); (*result_out = OidIsValid(schema) && OidIsValid(get_relname_relid(p0, schema)))); }
SiftStatus sift_cm_names_change_info(void *p0, uint64 u0, int64 *out_i0, void **out_p1, void **out_p2, void **out_p3, uint64 *out_u1, SiftErrBuf *eb) {
	CF_TRY(eb, Node *stmt = p0;
	Oid relid = (Oid) u0;
	RenameStmt *rs = IsA(stmt, RenameStmt) ? (RenameStmt *) stmt : NULL;
	AlterObjectSchemaStmt *as = IsA(stmt, AlterObjectSchemaStmt) ? (AlterObjectSchemaStmt *) stmt : NULL;
	(*out_i0 = 0), (OidIsValid(relid) ? (*out_p1 = sift_namespace_name(get_rel_namespace(relid))) : NULL);
	if (rs && (rs->renameType == OBJECT_SCHEMA || rs->renameType == OBJECT_COLUMN))
	(*out_i0 = rs->renameType == OBJECT_SCHEMA ? 1 : 2), (*out_p2 = rs->subname), (*out_p3 = rs->newname);
	else if (rs && (rs->renameType == OBJECT_TABLE || rs->renameType == OBJECT_MATVIEW || rs->renameType == OBJECT_INDEX))
	(*out_i0 = rs->renameType == OBJECT_INDEX ? 4 : 3), (*out_u1 = rs->renameType == OBJECT_INDEX && OidIsValid(relid) ? IndexGetRelation(relid, false) : InvalidOid), (*out_p2 = rs->relation->relname), (*out_p3 = rs->newname);
	else if (as && (as->objectType == OBJECT_TABLE || as->objectType == OBJECT_MATVIEW))
	(*out_i0 = 5), (*out_p3 = as->newschema));
}
SiftStatus sift_cm_names_check_rename(void *p0, void *sift_rs_names_set_following, void *sift_rs_col_names_follow_ddl, void *sift_rs_names_before_clear, SiftErrBuf *eb) {
	CF_TRY(eb, Node *stmt = p0;
	if (IsA(stmt, RenameStmt) || IsA(stmt, AlterObjectSchemaStmt)) {
	SIFT_INVARIANT(SPI_connect() == SPI_OK_CONNECT, "sift: SPI_connect failed");
	((void (*)(bool)) sift_rs_names_set_following)(true);
	PG_TRY();
	{
	CF_CALL(NULL, ((SiftStatus (*)(void *, SiftErrBuf *)) sift_rs_col_names_follow_ddl)(stmt, &_sift_eb));
	}
	PG_FINALLY();
	{
	((void (*)(bool)) sift_rs_names_set_following)(false), ((void (*)(void)) sift_rs_names_before_clear)();
	}
	PG_END_TRY();
	SPI_finish(); });
}
SiftStatus sift_cm_names_expression_refs(void *p1, void *text, void **out_p2, void **out_p3, int64 *out_i0, SiftErrBuf *eb) { CF_TRY(eb, ExprRefs refs = {.from = p1}; char *sql = psprintf("SELECT %s", (const char *) text); List *stmts = raw_parser(sql, RAW_PARSE_DEFAULT); if (list_length(stmts) != 1 || !IsA(linitial_node(RawStmt, stmts)->stmt, SelectStmt)) ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR), errmsg("sift._names_expr: the argument is not one expression"))); raw_expression_tree_walker(linitial_node(RawStmt, stmts)->stmt, collect_expr_refs, &refs), (*out_p2 = sql), (*out_p3 = refs.locs), (*out_i0 = refs.n)); }
SiftStatus sift_cm_names_inheritors(uint64 relid, void **out_p0, int64 *out_i1, SiftErrBuf *eb) { CF_TRY(eb, int n = 0; (((*out_p0 = oids_from_list(find_all_inheritors((Oid) relid, NoLock, NULL), &n)), (*out_i1 = n)))); }
SiftStatus sift_cm_names_lookup_list(void *text, void *p1, SiftErrBuf *eb) { CF_TRY(eb, SiftListLookupDecl *d = sift_list_lookup_parse(text, ""); *(CListLookupItem *) p1 = (CListLookupItem) {d->list_path, d->fk, d->schema[0], d->relation[0], d->entity_pk, d->entity_attr, d->schema[1], d->relation[1], d->lk_attr, d->key[0], d->key[1], d->raw[0], d->raw[1], d->out[0], d->out[1], d->where, d->bypass}); }
SiftStatus sift_cm_names_namespace(uint64 host, void **result_out, SiftErrBuf *eb) { CF_TRY(eb, *result_out = sift_namespace_name(get_rel_namespace((Oid) host))); }
SiftStatus sift_cm_names_parse_options(void *p0, void *from, void *to, uint64 *result_out, SiftErrBuf *eb) { CF_TRY(eb, FunctionCallInfo fcinfo = p0; ArrayType *a = PG_GETARG_ARRAYTYPE_P(0); Datum *elems; bool *nulls; int n; deconstruct_array_builtin(a, TEXTOID, &elems, &nulls, &n); for (int i = 0; i < n; i++) if (!nulls[i]) elems[i] = CStringGetTextDatum(sift_names_rewrite_expr(TextDatumGetCString(elems[i]), from, to)); *result_out = PointerGetDatum(construct_md_array(elems, nulls, ARR_NDIM(a), ARR_DIMS(a), ARR_LBOUND(a), TEXTOID, -1, false, TYPALIGN_INT))); }
SiftStatus sift_cm_names_positions(uint64 indexoid, int64 attno, void *p0, void **out_p1, int64 *out_i1, SiftErrBuf *eb) {
	CF_TRY(eb, Oid ioid = (Oid) indexoid;
	HeapTuple tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(ioid));
	SIFT_INVARIANT(HeapTupleIsValid(tp), "sift: cache lookup failed for index %u", ioid);
	Form_pg_index ix = (Form_pg_index) GETSTRUCT(tp);
	int *pa = palloc(Max(ix->indnatts, 1) * sizeof(int)), np = 0;
	for (int pos = 0; pos < ix->indnatts; pos++)
	if (ix->indkey.values[pos] == (AttrNumber) attno && strcmp(get_attname(ioid, pos + 1, false), p0) != 0)
	pa[np++] = pos;
	ReleaseSysCache(tp), (*out_p1 = pa), (*out_i1 = np));
}
SiftStatus sift_cm_names_qualified_names(void *ch, void *p1, void *p2, void *p3, void **out_p4, void **out_p5, SiftErrBuf *eb) { CF_TRY(eb, (((*out_p4 = quote_qualified_identifier(ch, p1)), (*out_p5 = quote_qualified_identifier(p2, p3))))); }
SiftStatus sift_cm_names_rekey(void *heap, void *p1, uint64 bhash, uint64 shash, SiftErrBuf *eb) { CF_TRY(eb, sift_derived_rekey(heap, p1, (uint32) bhash, (uint32) shash)); }
SiftStatus sift_cm_names_rename_attribute(uint64 indexoid, int64 pos, void *p0, SiftErrBuf *eb) {
	CF_TRY(eb, Relation attrel = table_open(AttributeRelationId, RowExclusiveLock);
	HeapTuple tp = SearchSysCacheCopy2(ATTNUM, ObjectIdGetDatum((Oid) indexoid), Int16GetDatum((int) pos + 1));
	if (!HeapTupleIsValid(tp))
	ereport(ERROR, (errcode(ERRCODE_UNDEFINED_COLUMN), errmsg("column %d of relation with OID %u does not exist", (int) pos + 1, (Oid) indexoid)));
	namestrcpy(&((Form_pg_attribute) GETSTRUCT(tp))->attname, p0);
	sift_cat_update(attrel, tp), heap_freetuple(tp), table_close(attrel, RowExclusiveLock), CommandCounterIncrement());
}
SiftStatus sift_cm_names_sample(void *p0, void *p1, void *p2, void *sift_rs_suggest_walk_doc, void *sift_rs_suggest_docs, int64 i0, int64 i1, SiftErrBuf *eb) {
	CF_TRY(eb, Relation rel = p0;
	const SiftColSample *sample = p1;
	void *tree = p2;
	SiftStatus (*walk)(void *, const void *, bool, bool *, SiftErrBuf *) = sift_rs_suggest_walk_doc;
	uint32 (*docs)(const void *) = sift_rs_suggest_docs;
	AttrNumber attno = (AttrNumber) i0;
	int count = (int) i1;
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
	MemoryContextDelete(doc_cx), MemoryContextDelete(tree_cx);
	}
	PG_END_TRY());
}
SiftStatus sift_cm_names_set_options(void *p0, void *renamed, SiftErrBuf *eb) { CF_TRY(eb, sift_col_set_options(p0, renamed)); }
SiftStatus sift_cm_names_spi_oids(void *sql, void *err_msg, void **out_p2, int64 *out_i0, SiftErrBuf *eb) { CF_TRY(eb, SIFT_INVARIANT(SPI_execute(sql, true, 0) == SPI_OK_SELECT, "%s", (const char *) err_msg); Oid *rels = SPI_processed > 0 ? palloc((Size) SPI_processed * sizeof(Oid)) : NULL; for (uint64 i = 0; i < SPI_processed; i++) { bool nl; rels[i] = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &nl)); } ((*out_p2 = rels), (*out_i0 = (int64) SPI_processed))); }
SiftStatus sift_cm_names_suggest_info(void *p0, void *col, int64 *out_i0, uint64 *out_u0, bool *out_b0, SiftErrBuf *eb) {
	CF_TRY(eb, Relation rel = p0;
	Oid relid = RelationGetRelid(rel);
	if (pg_class_aclcheck(relid, GetUserId(), ACL_SELECT) != ACLCHECK_OK)
	aclcheck_error(ACLCHECK_NO_PRIV, get_relkind_objtype(rel->rd_rel->relkind), RelationGetRelationName(rel));
	if (check_enable_rls(relid, InvalidOid, false) == RLS_ENABLED)
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("\"%s\" has row-level security", RelationGetRelationName(rel)), errhint("Declare the paths by hand: the documents are not read past a policy.")));
	AttrNumber attno = get_attnum(relid, col);
	*out_i0 = attno;
	if (attno != InvalidAttrNumber) {
	Form_pg_attribute a = TupleDescAttr(RelationGetDescr(rel), attno - 1);
	(*out_u0 = a->atttypid), (*out_b0 = sift_attr_is_virtual(a));
	});
}
SiftStatus sift_cm_names_table_options(void **out_p0, void **out_p1, void **out_p2, int64 *out_i0, SiftErrBuf *eb) {
	CF_TRY(eb, SIFT_INVARIANT(SPI_execute("SELECT rel::pg_catalog.oid, name, value FROM sift.table_option_values WHERE name IN ('connect', 'scope') ORDER BY 1, 2", true, 0) == SPI_OK_SELECT, "%s", "sift: table options failed");
	Oid *rels = SPI_processed > 0 ? palloc((Size) SPI_processed * sizeof(Oid)) : NULL;
	char **names = SPI_processed > 0 ? palloc((Size) SPI_processed * sizeof(char *)) : NULL, **vals = SPI_processed > 0 ? palloc((Size) SPI_processed * sizeof(char *)) : NULL;
	for (uint64 i = 0; i < SPI_processed; i++) {
	bool nl;
	rels[i] = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 1, &nl));
	(names[i] = SPI_getvalue(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 2)), (vals[i] = SPI_getvalue(SPI_tuptable->vals[i], SPI_tuptable->tupdesc, 3));
	}
	((*out_p0 = rels), (*out_p1 = names), (*out_p2 = vals), (*out_i0 = (int64) SPI_processed)));
}
SiftStatus sift_cm_names_update_oid_text_text(uint64 relid, void *p1, void *p2, void *sql, SiftErrBuf *eb) { CF_TRY(eb, Oid at[3] = {OIDOID, TEXTOID, TEXTOID}; Datum vs[3] = {ObjectIdGetDatum((Oid) relid), CStringGetTextDatum(p1), CStringGetTextDatum(p2)}; SIFT_INVARIANT(SPI_execute_with_args(sql, 3, at, vs, NULL, false, 0) >= 0, "sift: the update of a name failed")); }
SiftStatus sift_cm_names_update_text_oid_text(void *p1, uint64 relid, void *p2, void *sql, SiftErrBuf *eb) { CF_TRY(eb, Oid at[3] = {TEXTOID, OIDOID, TEXTOID}; Datum vs[3] = {CStringGetTextDatum(p1), ObjectIdGetDatum((Oid) relid), CStringGetTextDatum(p2)}; SIFT_INVARIANT(SPI_execute_with_args(sql, 3, at, vs, NULL, false, 0) >= 0, "sift: the update of a name failed")); }
SiftStatus sift_cm_names_update_text_text(void *p1, void *p2, void *sql, SiftErrBuf *eb) { CF_TRY(eb, Oid at[3] = {TEXTOID, TEXTOID, TEXTOID}; Datum vs[3] = {CStringGetTextDatum(p1), CStringGetTextDatum(p2), (Datum) 0}; SIFT_INVARIANT(SPI_execute_with_args(sql, 2, at, vs, NULL, false, 0) >= 0, "sift: the update of a name failed")); }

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
