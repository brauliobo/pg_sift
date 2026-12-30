#include "table/f1/ffi.h"
#include "core/pg.h"
#include "bm25/ffi.h"
#include "access/visibilitymap.h"
#include "catalog/pg_am.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_depend.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_subscription_rel.h"
#include "catalog/pg_trigger.h"
#include "col/ffi.h"
#include "col/f1/ffi.h"
#include "col/f2/ffi.h"
#include "commands/event_trigger.h"
#include "commands/extension.h"
#include "commands/tablecmds.h"
#include "core/ffi.h"
#include "core/scan_types.h"
#include "core/maint/ffi.h"
#include "executor/spi.h"
#include "parser/parse_clause.h"
#include "parser/parse_collate.h"
#include "parser/parse_relation.h"
#include "table/f2/ffi.h"
#include "tcop/pquery.h"
#include "utils/typcache.h"
#include "utils/rls.h"
#include "utils/varlena.h"
#include "postgres/callbacks/am.h"
extern const struct {
	void (*sift_rs_col_track_bump_gen)(void);
	void (*sift_rs_col_track_end_xact)(void);
	void (*sift_rs_ioss_add)(void *w);
	void (*sift_rs_ioss_remove)(void *w);
	void * (*sift_rs_ioss_swap_cur)(void *next);
	void * (*sift_rs_ioss_cur)(void);
} sift_fn_tbl_16_col_am_rest;
#define sift_rs_col_track_bump_gen (sift_fn_tbl_16_col_am_rest.sift_rs_col_track_bump_gen)
#define sift_rs_col_track_end_xact (sift_fn_tbl_16_col_am_rest.sift_rs_col_track_end_xact)
#define sift_rs_ioss_add (sift_fn_tbl_16_col_am_rest.sift_rs_ioss_add)
#define sift_rs_ioss_remove (sift_fn_tbl_16_col_am_rest.sift_rs_ioss_remove)
#define sift_rs_ioss_swap_cur (sift_fn_tbl_16_col_am_rest.sift_rs_ioss_swap_cur)
#define sift_rs_ioss_cur (sift_fn_tbl_16_col_am_rest.sift_rs_ioss_cur)
#define HEAR_NAME_MAX (NAMEDATALEN - 1 - (1 + 10))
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
#define sift_rs_col_am_sql_dispatch ((SiftStatus (*)(int32 id, FunctionCallInfo fcinfo, Datum *out, bool *isnull, SiftErrBuf *eb)) sift_vtbl_col_host_pg[75])
#define sift_rs_col_am_fns ((void (*)(void **fns)) sift_vtbl_col_host_pg[74])
#define sift_rs_col_opt_validator_fn ((validate_string_relopt (*)(int id)) sift_vtbl_col_host_pg[76])
static const Oid cache_types[8] = {TEXTOID, TEXTOID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID, INT8OID};
static relopt_enum_elt_def arrlen_names[] = {{"auto", SIFT_COL_ARRLEN_AUTO}, {"on", SIFT_COL_ARRLEN_ON}, {"true", SIFT_COL_ARRLEN_ON}, {"off", SIFT_COL_ARRLEN_OFF}, {"false", SIFT_COL_ARRLEN_OFF}, {NULL}};
static relopt_enum_elt_def dictlk_names[] = {{"auto", SIFT_COL_DICT_AUTO}, {"on", SIFT_COL_DICT_ON}, {"true", SIFT_COL_DICT_ON}, {"off", SIFT_COL_DICT_OFF}, {"false", SIFT_COL_DICT_OFF}, {NULL}};
static const relopt_parse_elt col_relopt_tab[] = {
	SIFT_MAINT_RELOPTS,
	{"compact_l0_threshold", RELOPT_TYPE_INT, offsetof(SiftColOptions, compact_l0_threshold)},
	{"dead_scale_factor", RELOPT_TYPE_REAL, offsetof(SiftColOptions, dead_scale_factor)},
	{"write_buffer_limit", RELOPT_TYPE_INT, offsetof(SiftColOptions, write_buffer_limit)},
	{"dead_rewrite_pct", RELOPT_TYPE_INT, offsetof(SiftColOptions, dead_rewrite_pct)},
	{"vacuum_truncate", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, vacuum_truncate)},
	{"paths", RELOPT_TYPE_STRING, offsetof(SiftColOptions, paths)},
	{"compression", RELOPT_TYPE_STRING, offsetof(SiftColOptions, compression)},
	{"preagg", RELOPT_TYPE_STRING, offsetof(SiftColOptions, preagg)},
	{"buckets", RELOPT_TYPE_STRING, offsetof(SiftColOptions, buckets)},
	{"rollup", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup)},
	{"rollup_dims", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup_dims)},
	{"rollup_leaves", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup_leaves)},
	{"rollup_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, rollup_columns)},
	{"calendar_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, calendar_columns)},
	{"rollup_on_demand", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, rollup_on_demand)},
	{"cluster_advice", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, cluster_advice)},
	{"cube_minmax", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, cube_minmax)},
	{"key_table", RELOPT_TYPE_BOOL, offsetof(SiftColOptions, key_table)},
	{"array_lengths", RELOPT_TYPE_ENUM, offsetof(SiftColOptions, array_lengths)},
	{"dict_lookup", RELOPT_TYPE_ENUM, offsetof(SiftColOptions, dict_lookup)},
	{"return_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, return_columns)},
	{"superunit", RELOPT_TYPE_INT, offsetof(SiftColOptions, superunit)},
	{"order_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_columns)},
	{"order_array_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_array_columns)},
	{"key_order", RELOPT_TYPE_STRING, offsetof(SiftColOptions, key_order)},
	{"order_layout", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_layout)},
	{"order_array_group", RELOPT_TYPE_STRING, offsetof(SiftColOptions, order_array_group)},
	{"hll_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, hll_columns)},
	{"sketches", RELOPT_TYPE_STRING, offsetof(SiftColOptions, sketches)},
	{"skip_index", RELOPT_TYPE_STRING, offsetof(SiftColOptions, skip_index)},
	{"time_slice", RELOPT_TYPE_STRING, offsetof(SiftColOptions, time_slice)},
	{"key_cut", RELOPT_TYPE_STRING, offsetof(SiftColOptions, key_cut)},
	{"key_cut_rows", RELOPT_TYPE_INT, offsetof(SiftColOptions, key_cut_rows)},
	{"key_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, key_columns)},
	{"point_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, point_columns)},
	{"count_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, count_columns)},
	{"point_tid_columns", RELOPT_TYPE_STRING, offsetof(SiftColOptions, point_tid_columns)},
	{"track_changes", RELOPT_TYPE_STRING, offsetof(SiftColOptions, track_changes)},
	{"connect", RELOPT_TYPE_STRING, offsetof(SiftColOptions, connect)},
	{"scope", RELOPT_TYPE_STRING, offsetof(SiftColOptions, scope)},
	{"list_lookup", RELOPT_TYPE_STRING, offsetof(SiftColOptions, list_lookup)},
	{"projection", RELOPT_TYPE_STRING, offsetof(SiftColOptions, projection)},
};
static const uint16 col_opt_offs[] = {
	offsetof(SiftColOptions, paths),
	offsetof(SiftColOptions, compression),
	offsetof(SiftColOptions, preagg),
	offsetof(SiftColOptions, buckets),
	offsetof(SiftColOptions, key_columns),
	offsetof(SiftColOptions, count_columns),
	offsetof(SiftColOptions, point_tid_columns),
	offsetof(SiftColOptions, key_order),
	offsetof(SiftColOptions, connect),
	offsetof(SiftColOptions, scope),
	offsetof(SiftColOptions, time_slice),
	offsetof(SiftColOptions, order_array_group),
	offsetof(SiftColOptions, order_array_columns),
	offsetof(SiftColOptions, order_layout),
	offsetof(SiftColOptions, hll_columns),
	offsetof(SiftColOptions, sketches),
	offsetof(SiftColOptions, skip_index),
	offsetof(SiftColOptions, return_columns),
	offsetof(SiftColOptions, rollup_leaves),
	offsetof(SiftColOptions, rollup_columns),
	offsetof(SiftColOptions, calendar_columns),
	offsetof(SiftColOptions, track_changes),
	offsetof(SiftColOptions, key_cut),
	offsetof(SiftColOptions, ko_lead),
	offsetof(SiftColOptions, ko_last),
	offsetof(SiftColOptions, ko_group),
	offsetof(SiftColOptions, ko_key),
	offsetof(SiftColOptions, array_lengths),
};
const char *sift_r3_module_version(void) { return SIFT_MODULE_VERSION; }
SiftStatus sift_r3_raise_err_try(int code_tag, const char *msg, const char *detail, const char *hint, SiftErrBuf *err) {
	CF_TRY(err, ereport(ERROR, (errcode(sift_rs_col_sqlstate_for_tag(code_tag)), errmsg("%s", msg),
								detail ? errdetail("%s", detail) : 0, hint ? errhint("%s", hint) : 0)));
}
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
	Oid *arr = n > 0 ? palloc_array(Oid, n) : NULL;
	foreach_oid(o, lst)
		arr[i++] = o;
	(void) (list_free(lst), (*n_out = n));
	return arr;
}
static int gord_strcmp(const char *a, uint32 la, const char *b, uint32 lb, uint32 collid) { return varstr_cmp(a, (int) la, b, (int) lb, (Oid) collid); }
static int8 col_offers_cache = -1;
static void default_class_inval(Datum a pg_attribute_unused(), int c pg_attribute_unused(), uint32 h pg_attribute_unused())
{
	col_offers_cache = -1;
	sift_rs_col_default_class_inval();
}
static void track_inval_cb(Datum a pg_attribute_unused(), int c pg_attribute_unused(), uint32 h pg_attribute_unused()) { sift_rs_col_track_bump_gen(); }
static void track_subxact_cb(SubXactEvent ev, SubTransactionId s pg_attribute_unused(), SubTransactionId p pg_attribute_unused(), void *a pg_attribute_unused()) {
	(void) (ev == SUBXACT_EVENT_ABORT_SUB ? (sift_rs_col_track_bump_gen(), 0) : 0);
}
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
	if (stmt && stmt->commandType == CMD_SELECT && stmt->rowMarks == NIL && ps->ps_ProjInfo && ps->subPlan == NIL &&
		ps->initPlan == NIL && (IsA(ps, IndexScanState) || IsA(ps, BitmapHeapScanState)) &&
		((ScanState *) ps)->ss_ScanTupleSlot && ((ScanState *) ps)->ss_ScanTupleSlot->tts_ops == sift_f2_slot_ops()) {
		Scan *scan = (Scan *) ps->plan;
		Bitmapset *attrs = NULL, *want = NULL;
		(void) (pull_varattnos((Node *) scan->plan.targetlist, scan->scanrelid, &attrs),
				pull_varattnos((Node *) scan->plan.qual, scan->scanrelid, &attrs),
				pull_varattnos((Node *) (IsA(ps, IndexScanState) ? ((IndexScan *) scan)->indexqualorig
																 : ((BitmapHeapScan *) scan)->bitmapqualorig),
							   scan->scanrelid, &attrs),
				IsA(ps, IndexScanState)
					? (pull_varattnos((Node *) ((IndexScan *) scan)->indexorderbyorig, scan->scanrelid, &attrs), 0)
					: 0,
				!bms_is_member(0 - FirstLowInvalidHeapAttributeNumber, attrs)
					? (bms_pos_attrs(attrs, &want),
					   sift_f2_slot_set_want(((ScanState *) ps)->ss_ScanTupleSlot, want), bms_free(want), 0)
					: (bms_free(attrs), 0));
	}
	if (IsA(ps, IndexOnlyScanState) && !((IndexOnlyScanState *) ps)->ioss_ScanDesc && ((IndexOnlyScanState *) ps)->ioss_RelationDesc->rd_rel->relam == sift_col_am_oid() && (!ioss_real || ioss_real == ps->ExecProcNodeReal)) {
		IndexOnlyScan *plan = (IndexOnlyScan *) ps->plan;
		Bitmapset *attrs = NULL;
		MemoryContext old = MemoryContextSwitchTo(ps->state->es_query_cxt);
		IossWant *iw = palloc0(sizeof(IossWant));
		const char *rn = plan->indextlist != NIL ? ((TargetEntry *) linitial(plan->indextlist))->resname : NULL;
		(void) ((iw->ps = ps), (iw->ordpair = rn && strcmp(rn, COL_ORDERED_PAIR_MARK) == 0),
				(iw->ordered = iw->ordpair || (rn && strcmp(rn, COL_ORDERED_MARK) == 0)),
				pull_varattnos((Node *) plan->scan.plan.targetlist, INDEX_VAR, &attrs),
				pull_varattnos((Node *) plan->scan.plan.qual, INDEX_VAR, &attrs),
				pull_varattnos((Node *) plan->recheckqual, INDEX_VAR, &attrs),
				(iw->project = bms_pos_attrs(attrs, &iw->want) || iw->ordered),
				iw->ordered
					? (bms_free(iw->want),
					   (iw->want = iw->ordpair ? bms_add_member(bms_make_singleton(1), 2) : bms_make_singleton(1)))
					: NULL,
				sift_rs_ioss_add(iw), (iw->gone = (MemoryContextCallback){ioss_query_done, iw, NULL}),
				MemoryContextRegisterResetCallback(ps->state->es_query_cxt, &iw->gone), MemoryContextSwitchTo(old),
				(ioss_real = ps->ExecProcNodeReal), (ps->ExecProcNodeReal = ioss_first));
	}
	return planstate_tree_walker(ps, ioss_walk, context);
}
void sift_col_ioss_want(QueryDesc *qd) {
	PlanState *ps = qd->planstate;
	if (!ps || (IsA(ps, IndexScanState) && ps->initPlan == NIL && ps->subPlan == NIL))
		return;
	(void) ioss_walk(ps, qd->plannedstmt);
}
bool sift_col_ioss_take(Relation index, bool *ordered, bool *ordpair, Bitmapset **want) {
	IossWant *cur = sift_rs_ioss_cur();
	return (*ordered = *ordpair = false), (*want = NULL),
		   cur && !cur->taken && ((IndexOnlyScanState *) cur->ps)->ioss_RelationDesc == index
			   ? ((cur->taken = true), (*ordered = cur->ordered), (*ordpair = cur->ordpair),
				  (*want = bms_copy(cur->want)), cur->project)
			   : false;
}
static void col_executor_start(QueryDesc *qd, int eflags) {
	bool writes = qd->operation != CMD_SELECT || qd->plannedstmt->hasModifyingCTE;
	(void) (prev_col_executor_start ? (prev_col_executor_start(qd, eflags), 0)
									: (standard_ExecutorStart(qd, eflags), 0),
			!(eflags & EXEC_FLAG_EXPLAIN_ONLY)
				? (sift_col_ioss_want(qd), (qd->plannedstmt->parallelModeNeeded ? (sift_col_flush_held(), 0) : 0),
				   (writes ? (sift_col_stmt_start(qd), 0) : 0))
				: 0);
}
static void col_executor_finish(QueryDesc *qd) {
	if (qd->operation != CMD_SELECT || qd->plannedstmt->hasModifyingCTE)
		sift_col_stmt_finish(qd);
	if (prev_col_executor_finish)
		prev_col_executor_finish(qd);
	else
		standard_ExecutorFinish(qd);
}
typedef struct ColCheckOps {
	Oid			indexoid;
	const SiftColFormatOps *ops;
} ColCheckOps;
static void sql_check_step_cb(void *arg) {
	ColCheckOps *check = arg;
	Relation	index = index_open(check->indexoid, AccessShareLock);
	check->ops = sift_col_ops(index);
	index_close(index, AccessShareLock);
}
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
	SIFT_INVARIANT(attno >= 1 && attno <= desc->natts, "attribute_info: attno %d out of range", attno);
	Form_pg_attribute a = TupleDescAttr(desc, attno - 1);
	return (AttributeInfo) {a, NameStr(a->attname), a->atttypid, a->attcollation,
		a->attlen, a->atttypmod, a->attbyval, a->attnotnull};
}
typedef struct CmCallInfo {
	void *result_info;
	uint64 argument;
} CmCallInfo;
CmCallInfo sift_cm_call_info(void *fcinfo, int64 i0) {
	CmCallInfo result = {0};
	FunctionCallInfo fc = fcinfo;
	((result.result_info = fc->resultinfo),
	 (i0 >= 0 && i0 < fc->nargs ? (result.argument = fc->args[i0].value) : 0));
	return result;
}
typedef struct CmFormatFlags {
	int64 phase;
	uint64 major;
	bool journal_ready;
	bool tracks_addresses;
	bool infer_paths;
	bool auto_key;
} CmFormatFlags;
CmFormatFlags sift_cm_format_flags(void *p0) {
	CmFormatFlags result = {0};
	const SiftColFormatOps *ops = p0;
	((result.phase = ops->first_build_phase), (result.major = ops->major),
	 (result.journal_ready = ops->journal && ops->journal->ready),
	 (result.tracks_addresses = ops->tracks_addresses), (result.infer_paths = ops->infer_paths),
	 (result.auto_key = ops->journal && ops->journal->accepts_auto_key));
	return result;
}
typedef struct CmIndexStatement {
	void *statement;
	void *name;
} CmIndexStatement;
CmIndexStatement sift_cm_index_statement(void *parse) {
	CmIndexStatement result = {0};
	Node *p = parse;
	(void) ((result.statement = p && IsA(p, IndexStmt) && !castNode(IndexStmt, p)->concurrent &&
										castNode(IndexStmt, p)->accessMethod &&
										strcmp(castNode(IndexStmt, p)->accessMethod, "sift_col") == 0
									? p
									: NULL),
			(result.name = result.statement ? (void *) castNode(IndexStmt, p)->idxname : NULL), 0);
	return result;
}
int sift_r3_shm_notes_copy(void *copy) { return sift_shm_notes_snapshot(copy); }
void sift_r3_opt_apply_aliases(void *p0) {
	SiftColOptions *o = p0;
	((o->rollup && *((const char *) o + o->rollup) && !(o->rollup_leaves && *((const char *) o + o->rollup_leaves))
		  ? (o->rollup_leaves = o->rollup)
		  : 0),
	 (o->rollup_dims && *((const char *) o + o->rollup_dims) &&
			  !(o->rollup_columns && *((const char *) o + o->rollup_columns))
		  ? (o->rollup_columns = o->rollup_dims)
		  : 0));
}
typedef struct CmOptionFields {
	int64 threshold;
	double scale;
	int64 superunit;
	void *order;
	void *changes;
} CmOptionFields;
CmOptionFields sift_cm_option_fields(void *p0) {
	CmOptionFields result = {0};
	SiftColOptions *o = p0;
	((result.threshold = o->compact_l0_threshold), (result.scale = o->dead_scale_factor),
	 (result.superunit = o->superunit), (result.order = o->key_order ? (char *) o + o->key_order : NULL),
	 (result.changes = o->track_changes ? (char *) o + o->track_changes : NULL));
	return result;
}
typedef struct CmOptionString {
	int64 offset;
	void *value;
} CmOptionString;
CmOptionString sift_cm_option_string(void *p0, int64 field_id) {
	CmOptionString result = {0};
	SiftColOptions *o = p0;
	((result.offset = *(const int *) ((const char *) o + col_opt_offs[field_id])),
	 (result.value = result.offset ? (char *) o + result.offset : NULL));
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
		.cache = sift_pg_relation_cache(r), .index_context = r->rd_indexcxt
	};
}
void sift_cm_set_cache(Relation rel, void *cache) { sift_pg_set_relation_cache(rel, cache); }
bool sift_cm_partial(Relation rel) { return !heap_attisnull(rel->rd_indextuple, Anum_pg_index_indpred, NULL); }
int sift_cm_backend_pid(int number) {
	PGPROC *proc = number >= 0 && number != INVALID_PROC_NUMBER ? ProcNumberGetProc(number) : NULL;
	return proc ? proc->pid : 0;
}
typedef struct CmScanKeys {
	void *keys;
	int64 count;
} CmScanKeys;
CmScanKeys sift_cm_scan_keys(void *scan) {
	CmScanKeys result = {0};
	(result.keys = ((IndexScanDesc) scan)->keyData), (result.count = ((IndexScanDesc) scan)->numberOfKeys);
	return result;
}
bool sift_r3_ix_rel_can_ios(Relation rel, Snapshot snap) { return rel && rel->rd_rel->relam == HEAP_TABLE_AM_OID && snap && snap->snapshot_type == SNAPSHOT_MVCC; }
bool sift_r3_pred_db_encoding_allows_like(void) { return GetDatabaseEncoding() == PG_UTF8 || pg_database_encoding_max_length() <= 1; }
int64 sift_r3_opt_super_fan_max(void) { return sift_limit(super_fan_max, SIFT_SUPER_MAX_FAN); }
bool sift_cm_lock_held(Oid oid, LOCKMODE mode) { return OidIsValid(oid) && CheckRelationOidLockedByMe(oid, mode, true); }
uint32 sift_r3_pred_hash_bytes(const uint8 *data, int len) { return data ? hash_bytes(data, len) : 0; }
typedef struct CmSnapshot {
	uint64 invalidation;
	uint64 command;
	uint64 xmin;
	uint64 xmax;
	uint64 count;
} CmSnapshot;
CmSnapshot sift_cm_snapshot(void *p0) {
	CmSnapshot result = {0};
	Snapshot snap = p0 ? (Snapshot) p0 : (ActiveSnapshotSet() ? GetActiveSnapshot() : NULL);
	(void) ((result.invalidation = SharedInvalidMessageCounter), (result.command = GetCurrentCommandId(false)),
			(result.xmin = snap ? snap->xmin : InvalidTransactionId),
			(result.xmax = snap ? snap->xmax : InvalidTransactionId), (result.count = snap ? snap->xcnt : 0), 0);
	return result;
}
typedef struct CmTriggerInfo {
	bool event_trigger;
	void *statement;
	bool trigger;
	uint64 trigger_oid;
	bool row;
	void *format_one;
} CmTriggerInfo;
CmTriggerInfo sift_cm_trigger_info(void *fcinfo) {
	CmTriggerInfo result = {0};
	FunctionCallInfo fc = fcinfo;
	(void) ((result.event_trigger = CALLED_AS_EVENT_TRIGGER(fc)),
			(result.statement = result.event_trigger ? ((EventTriggerData *) fc->context)->parsetree : NULL),
			(result.trigger = CALLED_AS_TRIGGER(fc)),
			(result.trigger_oid = result.trigger ? ((TriggerData *) fc->context)->tg_trigger->tgoid : 0),
			(result.row = result.trigger && TRIGGER_FIRED_FOR_ROW(((TriggerData *) fc->context)->tg_event) != 0),
			(result.format_one = (void *) &sift_col_f1_ops), 0);
	return result;
}
SiftStatus sift_cm_cache_stats_init(void *fcinfo, SiftErrBuf *eb) { CF_TRY(eb, sift_api_check_desc(((ReturnSetInfo *) ((FunctionCallInfo) fcinfo)->resultinfo)->setDesc, cache_types, 8, 8)); }
SiftStatus sift_cm_proj_filter_served_pg(void *p0, void *p1, void *filter, bool *result_out, SiftErrBuf *eb) {
	CF_TRY(eb, Relation heap = p0, idx = p1;
	Oid uid;
	int sec, nest, x = -1;
	if (!sift_may_inspect_as(GetOuterUserId(), RelationGetRelid(heap)))
	aclcheck_error(ACLCHECK_NO_PRIV, OBJECT_TABLE, RelationGetRelationName(heap));
	GetUserIdAndSecContext(&uid, &sec);
	SetUserIdAndSecContext(heap->rd_rel->relowner, sec | SECURITY_RESTRICTED_OPERATION);
	nest = NewGUCNestLevel();
	PG_TRY();
	{
		RestrictSearchPath();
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
		*result_out = pred == NIL ? holds : predicate_implied_by(pred, conj, false) && (predicate_implied_by(conj, pred, false) || holds);
	}
	PG_FINALLY();
	{
		AtEOXact_GUC(false, nest);
		SetUserIdAndSecContext(uid, sec);
	}
	PG_END_TRY());
}
SiftStatus sift_r3_proj_validate_stmt(const char *sql, int nleaves, bool with, bool filtered, SiftErrBuf *err) { CF_TRY(err, (void) proj_parse_stmt(sql, nleaves, with, filtered)); }
SiftStatus sift_r3_pred_deconstruct_array_try(size_t arr_datum, uint32 *out_elemtype, void **out_elems, void **out_nulls, int *out_n, SiftErrBuf *err) {
	CF_TRY(err, ArrayType *arr = DatumGetArrayTypeP((Datum) arr_datum);
	Oid at = ARR_ELEMTYPE(arr);
	int16 len;
		   bool byval, *nl;
		   char align;
		   Datum * el;
		   int n;
		   (*out_elemtype = key_base_type_c(at, NULL)->type_id), get_typlenbyvalalign(at, &len, &byval, &align),
		   deconstruct_array(arr, at, len, byval, align, &el, &nl, &n), (*out_elems = el), (*out_nulls = nl),
		   (*out_n = n));
}
SiftStatus sift_r3_opt_build_reloptions_try(size_t reloptions, bool validate, void **out, SiftErrBuf *err) {
	CF_TRY(err, (*out = build_reloptions((Datum) reloptions, validate, col_relopt_kind, sizeof(SiftColOptions),
										 col_relopt_tab, lengthof(col_relopt_tab))));
}
SiftStatus sift_cm_check_relation(uint64 indexoid, void *am, bool check, void *ck, bool heapallindexed, SiftErrBuf *eb) {
	CF_TRY(eb,
		   sift_inspect_expect((Oid) indexoid, am, NULL);
		   if (check) {
			   SiftErrCtx	ctx;
			   ColCheckOps	arg = {.indexoid = (Oid) indexoid};
			   bool			resolved;
			   sift_check_maintain(arg.indexoid);
			   sift_errctx_push_diagnostic(&ctx, arg.indexoid);
			   resolved = sift_check_step(ck, SIFT_CHECK_WHOLE, sql_check_step_cb, &arg);
			   sift_errctx_pop(&ctx);
			   if (resolved)
				   arg.ops->check(ck, arg.indexoid, heapallindexed);
		   });
}
SiftStatus sift_cm_children(void *heap, void *p1, void **out_p2, int64 *out_i1, uint64 *out_u0, SiftErrBuf *eb) {
	CF_TRY(eb, Oid origin = InvalidOid;
	int n = 0;
		   ((*out_p2 = oids_from_list(sift_conn_build_children(heap, p1, &origin), &n)), (*out_i1 = n),
			(*out_u0 = origin)));
}
typedef struct CmIndexFlags {
	bool live, unique, pair;
} CmIndexFlags;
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
				if (HeapTupleIsValid(rel))
					ReleaseSysCache(rel);
			}
		});
}
SiftStatus sift_cm_index_oids(void *rel, void **out_p1, int64 *out_i1, SiftErrBuf *eb) {
	CF_TRY(eb, int n = 0;
	((*out_p1 = oids_from_list(RelationGetIndexList(rel), &n)), (*out_i1 = n)));
}
SiftStatus sift_cm_memo_context(bool b0, void **result_out, SiftErrBuf *eb) {
	CF_TRY(eb, ((*result_out = b0 ? sift_cache_create_context("sift cache plan memo")
								  : sift_mem_allocset_create(TopTransactionContext, "sift planning memo")),
				(!b0 ? (MemoryContextRegisterResetCallback(*result_out, &plan_memo_cb), 0) : 0)));
}
SiftStatus sift_cm_option_pairs(uint64 rc, void **out_p0, int64 *out_i1, SiftErrBuf *eb)
{
	CF_TRY(eb, List *l = untransformRelOptions((Datum) rc);
	int n = list_length(l);
	int i = 0;
		   CDefPair *arr = n > 0 ? palloc_array(CDefPair, n) : NULL;
		   foreach_ptr(DefElem, def, l) arr[i++] = (CDefPair){def->defname, defGetString(def)};
		   (*out_p0 = arr), (*out_i1 = n));
}
SiftStatus sift_cm_register_option(bool b1, uint64 u0, int64 i1, void *p0, void *p1, int64 i2, int64 i3, int64 i4, double d0, double d1, double d2, bool b0, void *p2, SiftErrBuf *eb) {
	CF_TRY(eb, LOCKMODE lm = b1 ? AccessExclusiveLock : ShareUpdateExclusiveLock;
	uint32 k = (uint32) u0;
		   int kind = (int) i1;
		   (kind == 0	? (add_int_reloption(k, p0, p1, (int) i2, (int) i3, (int) i4, lm), 0)
			: kind == 1 ? (add_real_reloption(k, p0, p1, d0, d1, d2, lm), 0)
			: kind == 2 ? (add_bool_reloption(k, p0, p1, b0, lm), 0)
			: kind == 3 ? (add_string_reloption(
							   k, p0, p1, p2,
							   i2 == 26 ? sift_list_lookup_validate : sift_rs_col_opt_validator_fn((int) i2), lm),
						   0)
						: (add_enum_reloption(k, p0, p1, kind == 4 ? arrlen_names : dictlk_names,
											  kind == 4 ? SIFT_COL_ARRLEN_AUTO : SIFT_COL_DICT_AUTO,
											  "Valid values are \"auto\", \"on\" and \"off\".", lm),
						   0)));
}
SiftStatus sift_r3_pred_extract_scankey_try(void *keys, int idx, void *idesc, void *out, SiftErrBuf *err) {
	CF_TRY(err, const ScanKeyData *k = &((const ScanKeyData *) keys)[(int) idx];
	SIFT_INVARIANT(k->sk_attno >= 1 && k->sk_attno <= ((TupleDesc) idesc)->natts, "extract_scankey: attno %d out of range", k->sk_attno);
	Form_pg_attribute att = TupleDescAttr((TupleDesc) idesc, k->sk_attno - 1);
	int32 tm = att->atttypmod;
	const TypeCacheEntry *ty = key_base_type_c(att->atttypid, &tm);
	Oid ct = ty->type_id, at = OidIsValid(k->sk_subtype) && k->sk_subtype != ct ? key_base_type_c(k->sk_subtype, NULL)->type_id : ct;
	*(CScanKeyView *) out = (CScanKeyView) {k->sk_flags, k->sk_attno, k->sk_strategy, k->sk_subtype, k->sk_collation, k->sk_argument, ct, at, tm, att->atttypmod, ty->typtype == TYPTYPE_RANGE});
}
SiftStatus sift_cm_track_context(void **result_out, SiftErrBuf *eb) {
	CF_TRY(eb, if (!track_hooked && (track_hooked = true)) sift_syscache_register(RELOID, track_inval_cb, 0),
		   sift_xact_callback(track_xact_cb, NULL), sift_subxact_callback(track_subxact_cb, NULL);
		   (void) (sift_xact_touch(),
				   (*result_out = served_cx =
						served_cx ? served_cx
								  : AllocSetContextCreate(TopTransactionContext, "sift_col track cache",
														  ALLOCSET_SMALL_SIZES))));
}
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
		(void) ((*h = (HearTrig){.oid = toid,
								 .relid = tg->tgrelid,
								 .name = tg->tgname,
								 .events = ((tg->tgtype & TRIGGER_TYPE_DELETE) ? HEAR_EVENT(0) : 0) |
										   ((tg->tgtype & TRIGGER_TYPE_UPDATE) ? HEAR_EVENT(1) : 0),
								 .witness = HeapTupleHeaderGetRawXmin(tp->t_data),
								 .frozen = HeapTupleHeaderXminFrozen(tp->t_data),
								 .shape = shape,
								 .ok = shape && tg->tgenabled == TRIGGER_FIRES_ALWAYS,
								 .origin = shape && tg->tgenabled == TRIGGER_FIRES_ON_ORIGIN}),
				(*trigs = lappend(*trigs, h)));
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
void sift_cm_th_register_swap_xact(bool b0) { (void) (b0 ? RegisterXactCallback(r3_hear_swap_xact_cb, NULL) : UnregisterXactCallback(r3_hear_swap_xact_cb, NULL), 0); }
SiftStatus sift_cm_register_reset(SiftErrBuf *eb)
{
	CF_TRY(eb,
		   MemoryContext cx = (ActivePortal != NULL && ActivePortal->portalContext != NULL)
								  ? ActivePortal->portalContext
								  : TopTransactionContext;
		   MemoryContextCallback *cb = MemoryContextAlloc(cx, sizeof *cb);
		   (*cb = (MemoryContextCallback){.func = r3_clear_ric_cb}),
		   MemoryContextRegisterResetCallback(cx, cb));
}
SiftStatus sift_r3_th_create_trigger(uint32 u0, void *p0, int i0, SiftErrBuf *err) {
	CF_TRY(err, Oid relid = (Oid) u0, fn = th_lookup_func(false);
	Relation index = p0;
	int ev = (int) i0;
		   bool row = sift_col_track_ctid(index); const char *pfx = ev == HEAR_BOTH		   ? "sift_track_"
																	: (ev & HEAR_EVENT(1)) ? "sift_track_update_"
																						   : "sift_track_delete_",
												  *inm = RelationGetRelationName(index);
		   CreateTrigStmt *st = makeNode(CreateTrigStmt);
		   TriggerTransition *tt = makeNode(TriggerTransition);
		   (tt->name = "old_rows"), (tt->isTable = true),
		   (st->trigname = psprintf("%s%.*s", pfx, pg_mbcliplen(inm, strlen(inm), HEAR_NAME_MAX - (int) strlen(pfx)), inm)),
		   (st->relation = makeRangeVar(get_namespace_name(get_rel_namespace(relid)), get_rel_name(relid), -1)),
		   (st->funcname = list_make2(makeString("sift"), makeString(HEAR_FUNCTION))),
		   (st->args = list_make1(makeString(psprintf("%u", RelationGetRelid(index))))), (st->row = row),
		   (st->timing = TRIGGER_TYPE_AFTER),
		   (st->events = ((ev & HEAR_EVENT(0)) ? TRIGGER_TYPE_DELETE : 0) |
						 ((ev & HEAR_EVENT(1)) ? TRIGGER_TYPE_UPDATE : 0)),
		   (st->transitionRels = row ? NIL : list_make1(tt));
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
SiftStatus sift_r3_th_swap_pre_commit_one(uint32 u0, uint32 u1, void *triggers, int ntriggers, bool *done_out, SiftErrBuf *err)
{
	*done_out = false;
	CF_TRY(
		err, Oid origin = (Oid) u0, copy_oid = (Oid) u1;
		if ((*done_out = get_index_isvalid(copy_oid)) && !get_index_isvalid(origin)) {
			Relation copy = index_open(copy_oid, NoLock);
			List *sw = sift_col_hear_find(copy, false);
			foreach_ptr(HearTrig, t, sw) move_trigger_dep(copy_oid, origin, t->oid);
			for (int i = 0; i < (int) ntriggers; i++)
				move_trigger_dep(origin, copy_oid, ((const Oid *) triggers)[i]);
			list_free_deep(sw), index_close(copy, NoLock);
		});
}
SiftStatus sift_r3_th_track_function(bool missing_ok, uint32 *out, SiftErrBuf *err) {
	*out = 0;
	CF_TRY(err, (*out = th_lookup_func(missing_ok)));
}
static bool collect_expr_refs(Node *node, void *context) {
	ExprRefs *refs = context;
	if (!node)
		return false;
	if (IsA(node, ColumnRef)) {
		Node *last = llast(((ColumnRef *) node)->fields);
		if (IsA(last, String) && strcmp(strVal(last), refs->from) == 0) {
			if (refs->n == refs->cap)
				refs->locs = refs->locs ? repalloc_array(refs->locs, int, (refs->cap *= 2)) : palloc_array(int, (refs->cap = 16));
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
SiftStatus sift_cm_names_expression_refs(void *p1, void *text, void **out_p2, void **out_p3, int64 *out_i0, SiftErrBuf *eb) {
	CF_TRY(eb, ExprRefs refs = {.from = p1};
	char *sql = psprintf("SELECT %s", (const char *) text);
		   List *stmts = raw_parser(sql, RAW_PARSE_DEFAULT);
		   if (list_length(stmts) != 1 || !IsA(linitial_node(RawStmt, stmts)->stmt, SelectStmt))
			   ereport(ERROR, (errcode(ERRCODE_SYNTAX_ERROR),
							   errmsg("sift._names_expr: the argument is not one expression")));
		   raw_expression_tree_walker(linitial_node(RawStmt, stmts)->stmt, collect_expr_refs, &refs),
		   (*out_p2 = sql), (*out_p3 = refs.locs), (*out_i0 = refs.n));
}
SiftStatus sift_cm_names_inheritors(uint64 relid, void **out_p0, int64 *out_i1, SiftErrBuf *eb) {
	CF_TRY(eb, int n = 0;
		   (((*out_p0 = oids_from_list(find_all_inheritors((Oid) relid, NoLock, NULL), &n)), (*out_i1 = n))));
}
SiftStatus sift_cm_names_lookup_list(void *text, void *p1, SiftErrBuf *eb) {
	CF_TRY(eb, SiftListLookupDecl *d = sift_list_lookup_parse(text, "");
		   *(CListLookupItem *) p1 =
			   (CListLookupItem){d->list_path, d->fk, d->schema[0], d->relation[0], d->entity_pk, d->entity_attr,
								 d->schema[1], d->relation[1], d->lk_attr, d->key[0], d->key[1], d->raw[0],
								 d->raw[1], d->out[0], d->out[1], d->where, d->bypass});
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
	static bool fns_ready = false;
	static void *fns[11];
	IndexAmRoutine *am = sift_am_routine(COL_STRAT_ARRAY_OVERLAP, 1, true);
	bool offers = false;

	if (unlikely(!fns_ready))
	{
		sift_rs_col_am_fns(fns);
		fns_ready = true;
	}
	(void) ((am->ambuild = fns[0]), (am->ambuildempty = fns[1]), (am->aminsert = fns[2]),
			(am->ambulkdelete = fns[3]), (am->amvacuumcleanup = fns[4]), (am->amcostestimate = fns[5]),
			(am->amoptions = fns[6]), (am->ambuildphasename = fns[7]), (am->amvalidate = fns[8]),
			(am->ambeginscan = fns[9]), (am->amcanreturn = fns[10]), (am->amrescan = route_amrescan),
			(am->amgetbitmap = route_amgetbitmap), (am->amgettuple = route_amgettuple),
			(am->ammarkpos = route_ammarkpos), (am->amrestrpos = route_amrestrpos),
			(am->amendscan = route_amendscan),
			(am->amsearcharray = am->amsearchnulls = am->amcaninclude = am->amcanunique = true));
	if (creating_extension)
		offers = false;
	else if (likely(col_offers_cache >= 0))
		offers = col_offers_cache != 0;
	else
	{
		SIFT_RS_CALL(NULL, sift_rs_col_offers_order(creating_extension, &offers, &_sift_eb));
		col_offers_cache = offers ? 1 : 0;
	}
	am->amcanorder = offers;
#if PG_VERSION_NUM >= 180000
	(void) ((am->amconsistentordering = offers), (am->amtranslatestrategy = col_translatestrategy), (am->amtranslatecmptype = col_translatecmptype));
#endif
	PG_RETURN_POINTER(am);
}
void sift_col_init(void) {
	(void) (sift_col_stmt_loaded(), sift_syscache_register(CLAOID, default_class_inval, 0),
			sift_syscache_register(AMOID, default_class_inval, 0), (prev_col_executor_start = ExecutorStart_hook),
			(ExecutorStart_hook = col_executor_start), (prev_col_executor_finish = ExecutorFinish_hook),
			(ExecutorFinish_hook = col_executor_finish));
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
