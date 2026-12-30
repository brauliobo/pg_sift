#include "postgres/pg_exec_group.h"
#include "core/pg.h"
#include "core/store/ops.h"
#include "access/nbtree.h"
#include "access/xact.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_statistic.h"
#include "datatype/timestamp.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "optimizer/prep.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "storage/lock.h"
#include "tcop/utility.h"
#include "utils/fmgroids.h"
#include "utils/selfuncs.h"
#include "utils/timestamp.h"
#include "agg/ext.h"
#include "agg/planning.h"
#include "agg/expr/pg.h"
#include "agg/ffi.h"
#include "agg/star/ffi.h"
#include "bm25/ffi.h"
#include "bm25/segment/segment.h"
#include "bm25/runs.h"
#include "core/runtime.h"
#include "utils/syscache.h"
#include "core/cachebudget.h"
#include "core/ffi.h"
#include "core/f1/lane.h"
#include "core/maint/ffi.h"
#include "core/span.h"
#include "core/scan_types.h"
#include "postgres/callbacks/plan.h"
extern bytea *bm25_make_bytea(const void *p, Size n);
#define BM25_TRY(name, args) \
 extern SiftStatus name args; \
 SiftStatus name args { SiftStatus status; SIFT_HOST_TRY(err, status)
#define BM25_END SIFT_HOST_CATCH(); return status; }
#define BM25_LEAF(type, name, args) extern type name args; type name args
#ifdef SIFT_TESTING
static MemoryContextCallback mem_watch_cb;
#endif
typedef struct Bm25VerifyWrap {
	Relation index;
	SiftDirSnapshot *snap;
	const SiftSegEntry *seg;
	MemoryContext cxt;
	Snapshot snapshot;
	void *rs_vctx;
	SiftErrCtx errctx;
} Bm25VerifyWrap;
#define bm25_returning_lookup_rs ((Node *(*)(Node *node, List **seen, List *tlist)) sift_vtbl_bm25_host_pg[1])
extern void bm25_v_step_store_rs(void *arg);
#define bm25_heap_check_tramp_rs ((void (*)(Relation index, ItemPointer tid, Datum *values, bool *isnull, bool alive, void *state)) sift_vtbl_bm25_host_pg[0])
extern void bm25_v_step_seg(void *arg);
extern void bm25_v_step_totals(void *arg);
extern void bm25_v_step_heap(void *arg);
#ifdef SIFT_TESTING
#define bm25_mem_watch_gone_cb ((bool (*)(void *arg)) sift_vtbl_bm25_host_pg_testing[0])
#define bm25_test_merge_term_cb ((void (*)(uint32 nterms, uint64 df)) sift_vtbl_bm25_host_pg_testing[1])
#endif
static void v_after_store(void *arg) { (void) arg; }
static const SiftF1VerifyOps bm25_vops = {.tracker_name = "bm25_verify",
										  .cxt_name = "sift verify",
										  .step_store = bm25_v_step_store_rs,
										  .after_store = v_after_store,
										  .step_segment = bm25_v_step_seg,
										  .step_totals = bm25_v_step_totals,
										  .step_heap = bm25_v_step_heap};
#ifdef SIFT_TESTING
static void mem_watch_gone(void *arg) {
	if (bm25_mem_watch_gone_cb(arg))
		sift_test_merge_term = NULL;
}
#endif
static bool score_node_walker(Node *node, ScoreRefs *refs) {
	const SiftCatalog *cat;
	if (node == NULL)
		return false;
	if (IsA(node, FuncExpr) && (cat = sift_catalog(), ((FuncExpr *) node)->funcid == cat->score_func || ((FuncExpr *) node)->funcid == cat->max_score_func) && sift_is_score_expr(node, refs->relid, NULL)) {
		refs->found = list_append_unique(refs->found, node);
		return false;
	}
	return expression_tree_walker(node, score_node_walker, refs);
}
static bool score_func_walker(Node *node, List **found) {
	const SiftCatalog *cat = sift_catalog();
	if (node == NULL)
		return false;
	if (IsA(node, Query))
		return query_tree_walker((Query *) node, score_func_walker, found, 0);
	if (IsA(node, FuncExpr) && (((FuncExpr *) node)->funcid == cat->score_func || ((FuncExpr *) node)->funcid == cat->max_score_func)) {
		if (found == NULL)
			return true;
		*found = list_append_unique(*found, node);
		return false;
	}
	return expression_tree_walker(node, score_func_walker, found);
}
static Node *returning_mut_cb(Node *node, void **rs) {
	const SiftCatalog *cat = sift_catalog();
	Node *r;
	if (node == NULL)
		return NULL;
	if (IsA(node, FuncExpr) &&
		(((FuncExpr *) node)->funcid == cat->score_func || ((FuncExpr *) node)->funcid == cat->max_score_func) &&
		(r = bm25_returning_lookup_rs(node, (List **) &rs[1],
									  ((ModifyTable *) rs[0])->plan.lefttree->targetlist)) != NULL)
		return r;
	return expression_tree_mutator(node, returning_mut_cb, rs);
}
typedef struct {
	void *parent;
	int64 kind;
	int64 workers;
	uint64 pages;
	double tuples;
	double visible;
	double rows;
	bool parallel;
} RelStats;
BM25_LEAF(RelStats, bm25_pg_rel_stats, (RelOptInfo * rel)) {
	RelOptInfo *r = rel;
	return (RelStats){.parent = r->top_parent,
					  .kind = r->reloptkind,
					  .workers = r->rel_parallel_workers,
					  .pages = r->pages,
					  .tuples = r->tuples,
					  .visible = r->allvisfrac,
					  .rows = r->rows,
					  .parallel = r->consider_parallel};
}
typedef struct {
	void *paths;
	void *partial;
} RelPaths;
BM25_LEAF(RelPaths, bm25_pg_rel_paths, (RelOptInfo * rel)) {
	RelOptInfo *r = rel;
	return (RelPaths){.paths = r->pathlist, .partial = r->partial_pathlist};
}
typedef struct {
	void *baserels;
	void *joins;
	void *classes;
	void *targets;
	void *having;
	void *pathkeys;
	uint64 security;
	double limit;
	double fraction;
} RootInfo;
BM25_LEAF(RootInfo, bm25_pg_root_info, (PlannerInfo * root)) {
	return (RootInfo){.baserels = root->all_baserels,
					  .joins = root->join_info_list,
					  .classes = root->eq_classes,
					  .targets = root->processed_tlist,
					  .having = root->parse->havingQual,
					  .pathkeys = root->query_pathkeys,
					  .security = root->qual_security_level,
					  .limit = root->limit_tuples,
					  .fraction = root->tuple_fraction};
}
typedef struct {
	void *keys;
	void *expressions;
	void *rel;
	void *predicate;
	int64 nkeys;
	int64 columns;
	int64 height;
	uint64 oid;
	uint64 relid;
	uint64 am;
	uint64 pages;
	uint64 tablespace;
	double tuples;
	bool hypothetical;
	bool bitmap;
	bool pred_ok;
} IdxInfo;
BM25_LEAF(IdxInfo, bm25_pg_idx_info, (IndexOptInfo * index)) {
	IndexOptInfo *ii = index;
	return (IdxInfo){.keys = ii->indexkeys,
					 .expressions = ii->indexprs,
					 .rel = ii->rel,
					 .predicate = ii->indpred,
					 .nkeys = ii->nkeycolumns,
					 .columns = ii->ncolumns,
					 .height = ii->tree_height,
					 .oid = ii->indexoid,
					 .relid = ii->rel->relid,
					 .am = ii->relam,
					 .pages = ii->pages,
					 .tablespace = ii->reltablespace,
					 .tuples = ii->tuples,
					 .hypothetical = ii->hypothetical,
					 .bitmap = ii->amhasgetbitmap,
					 .pred_ok = ii->predOK};
}
typedef struct {
	void *rel;
	void *restricts;
	int64 kind;
	int64 rtekind;
	int64 relkind;
	int64 max_set;
	uint64 oid;
	uint64 pages;
	double tuples;
	double rows;
	bool inherit;
} RangeInfo;
BM25_LEAF(RangeInfo, bm25_pg_range_info, (PlannerInfo *root, uint64 rti)) {
	PlannerInfo *rt = root;
	Index x = (Index) rti;
	bool valid = rt != NULL && x >= 1 && (int) x < rt->simple_rel_array_size;
	RelOptInfo *d = (valid && rt->simple_rel_array != NULL) ? rt->simple_rel_array[x] : NULL;
	RangeTblEntry *rte = (valid && rt->simple_rte_array != NULL) ? rt->simple_rte_array[x] : NULL;
	return (RangeInfo){.rel = d,
					   .restricts = d ? d->baserestrictinfo : NIL,
					   .kind = d ? d->reloptkind : 0,
					   .rtekind = rte ? rte->rtekind : 0,
					   .relkind = rte ? rte->relkind : 0,
					   .max_set = sift_limit(semi_set, SIFT_SEMI_MAX_SET),
					   .oid = rte ? rte->relid : InvalidOid,
					   .pages = d ? d->pages : 0,
					   .tuples = d ? d->tuples : 0,
					   .rows = d ? d->rows : 0,
					   .inherit = rte ? rte->inh : false};
}
typedef struct {
	void *min_left;
	void *left;
	void *min_right;
	void *right;
	int64 kind;
} JoinInfo;
BM25_LEAF(JoinInfo, bm25_pg_join_info, (SpecialJoinInfo * join)) {
	return (JoinInfo){.min_left = ((SpecialJoinInfo *) join)->min_lefthand,
					  .left = ((SpecialJoinInfo *) join)->syn_lefthand,
					  .min_right = ((SpecialJoinInfo *) join)->min_righthand,
					  .right = ((SpecialJoinInfo *) join)->syn_righthand,
					  .kind = ((SpecialJoinInfo *) join)->jointype};
}
typedef struct {
	void *members;
	void *families;
	bool has_const;
	bool broken;
} ClassInfo;
BM25_LEAF(ClassInfo, bm25_pg_class_info, (EquivalenceClass *class)) { return (ClassInfo) {.members = class->ec_members, .families = class->ec_opfamilies, .has_const = class->ec_has_const, .broken = class->ec_broken}; }
typedef struct {
	void *expr;
	uint64 datatype;
	bool child;
} MemberInfo;
BM25_LEAF(MemberInfo, bm25_pg_member_info, (EquivalenceMember *member)) { return (MemberInfo) {.expr = member->em_expr, .datatype = member->em_datatype, .child = member->em_is_child}; }
typedef struct {
	void *quals;
	int64 column;
} IndexClauseInfo;
BM25_LEAF(IndexClauseInfo, bm25_pg_index_clause_info, (IndexClause *clause)) { return (IndexClauseInfo) {.quals = clause->indexquals, .column = clause->indexcol}; }
typedef struct {
	int64 key;
	uint64 relid;
	uint64 oid;
	uint64 family;
} IndexKey;
BM25_LEAF(IndexKey, bm25_pg_index_key, (PlannerInfo * root, RelOptInfo *rel, IndexOptInfo *index)) {
	return (IndexKey){.key = ((IndexOptInfo *) index)->indexkeys[0],
					  .relid = rel->relid,
					  .oid = planner_rt_fetch(rel->relid, (PlannerInfo *) root)->relid,
					  .family = ((IndexOptInfo *) index)->opfamily[0]};
}
typedef struct {
	void *array;
	uint64 operator;
	uint64 family;
	uint64 collation;
	uint64 datatype;
	uint64 value;
	bool valid;
	bool scalar_array;
} QualInfo;
BM25_TRY(bm25_pg_qual_info, (IndexOptInfo *index, Expr *qual, QualInfo *result, SiftErrBuf *err)) {
	IndexOptInfo *ii = index;
	Expr *q = qual;
	bool is_op = IsA(q, OpExpr) && list_length(((OpExpr *) q)->args) == 2, is_sa = !is_op && IsA(q, ScalarArrayOpExpr) && ((ScalarArrayOpExpr *) q)->useOr;
	Node *arg = (is_op || is_sa) ? sift_strip_relabel(lsecond(is_op ? ((OpExpr *) q)->args : ((ScalarArrayOpExpr *) q)->args)) : NULL;
	ArrayType *arr = (is_sa && arg && IsA(arg, Const) && !((Const *) arg)->constisnull) ? DatumGetArrayTypeP(((Const *) arg)->constvalue) : NULL;
	*result = (arg && IsA(arg, Const) && !((Const *) arg)->constisnull)
				  ? (QualInfo){.array = arr,
							   .operator = is_op ? ((OpExpr *) q)->opno : ((ScalarArrayOpExpr *) q)->opno,
							   .family = ii->opfamily[0],
							   .collation = ii->indexcollations[0],
							   .datatype = is_sa ? ARR_ELEMTYPE(arr) : ((Const *) arg)->consttype,
							   .value = (uint64) ((Const *) arg)->constvalue,
							   .valid = true,
							   .scalar_array = is_sa}
				  : (QualInfo){.valid = false};
} BM25_END
BM25_TRY(bm25_pg_compare_values, (FmgrInfo * func, uint64 collation, uint64 lhs, uint64 rhs, int64 *result, SiftErrBuf *err)) {
	*result = DatumGetInt32(FunctionCall2Coll((FmgrInfo *) func, (Oid) collation, (Datum) lhs, (Datum) rhs));
}
BM25_END
typedef struct {
	int64 cache;
	double value;
} Correlation;
BM25_TRY(bm25_pg_correlation, (HeapTuple tuple, Correlation *result, SiftErrBuf *err)) {
	*result = (Correlation) {0};
	if (tuple == NULL)
		result->cache = STATRELATTINH;
	else {
		AttStatsSlot s = {0};
		if (get_attstatsslot(&s, tuple, STATISTIC_KIND_CORRELATION, InvalidOid, ATTSTATSSLOT_NUMBERS)) {
			result->value = s.numbers[0];
			free_attstatsslot(&s);
		}
	}
} BM25_END
BM25_TRY(bm25_pg_index_paths, (PlannerInfo *root, RelOptInfo *relation, List *indexes, void **result, SiftErrBuf *err)) {
	RelOptInfo *rel = relation;
	List *paths = rel->pathlist, *partial = rel->partial_pathlist, *idxlist = rel->indexlist, *jinfo = rel->joininfo, *volatile out = NIL;
	bool ej = rel->has_eclass_joins;
	uint64 saved = sift_plain_index_scans_off(rel);
	rel->pathlist = rel->partial_pathlist = rel->joininfo = NIL;
	rel->indexlist = indexes;
	rel->has_eclass_joins = false;
	PG_TRY(); {
		create_index_paths(root, rel);
		out = rel->pathlist;
	} PG_FINALLY(); {
		sift_plain_index_scans_restore(rel, saved);
		rel->pathlist = paths;
		rel->partial_pathlist = partial;
		rel->indexlist = idxlist;
		rel->joininfo = jinfo;
		rel->has_eclass_joins = ej;
	} PG_END_TRY();
	*result = out;
} BM25_END
typedef struct {
	double total;
	double pages;
} IndexCost;
BM25_TRY(bm25_pg_index_cost, (PlannerInfo *root, IndexPath *path, IndexCost *result, SiftErrBuf *err)) {
	Cost st, tot;
	Selectivity sel;
	double cor, pg;
	((IndexPath *) path)->indexinfo->amcostestimate(root, path, 1.0, &st, &tot, &sel, &cor, &pg);
	*result = (IndexCost) {.total = tot, .pages = pg};
} BM25_END
BM25_TRY(bm25_pg_depend_on, (PlannerInfo *root, uint64 oid, SiftErrBuf *err)) { root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) oid); } BM25_END
BM25_LEAF(void *, bm25_pg_or_args, (Node *node)) { return is_orclause(node) ? ((BoolExpr *) node)->args : NIL; }
BM25_LEAF(uint64, bm25_pg_tbm_calculate_entries, (size_t maxbytes)) {
#if PG_VERSION_NUM >= 180000
	return (uint64) tbm_calculate_entries((Size) maxbytes);
#else
	return (uint64) tbm_calculate_entries((double) maxbytes);
#endif
}
BM25_TRY(bm25_pg_score_refs, (Node *node, void *found, uint64 relid, void **result, SiftErrBuf *err)) {
	ScoreRefs refs = {(Index) relid, found};
	score_node_walker(node, &refs);
	*result = refs.found;
} BM25_END
BM25_TRY(bm25_pg_path_members, (PathKey *key, RelOptInfo *rel, void **result, SiftErrBuf *err)) {
	EquivalenceMemberIterator it;
	EquivalenceMember *em;
	List *m = NIL;
	setup_eclass_member_iterator(&it, key->pk_eclass, rel->relids);
	while ((em = eclass_member_iterator_next(&it)) != NULL)
		m = lappend(m, em);
	*result = m;
} BM25_END
BM25_LEAF(bool, bm25_pg_descending, (PathKey *key)) { return sift_pathkey_descending(key); }
typedef struct {
	void *count;
	void *offset;
	bool simple;
} QueryLimit;
BM25_LEAF(QueryLimit, bm25_pg_query_limit, (PlannerInfo * root)) {
	Query *q = root->parse;
	return (QueryLimit){.count = q->limitCount,
						.offset = q->limitOffset,
						.simple = q->limitCount != NULL && q->limitOption == LIMIT_OPTION_COUNT &&
								  !q->groupClause && !q->groupingSets && !q->distinctClause && !q->hasAggs &&
								  !q->hasWindowFuncs && !q->havingQual && !q->hasTargetSRFs};
}
typedef struct {
	uint64 operator;
	uint64 family;
	uint64 collation;
	bool nulls_first;
} SortKey;
BM25_TRY(bm25_pg_sort_key, (PathKey * key, uint64 datatype, SortKey *result, SiftErrBuf *err)) {
	*result = (SortKey){.operator = sift_pathkey_sortop((PathKey *) key, (Oid) datatype),
						.family = key->pk_opfamily,
						.collation = key->pk_eclass->ec_collation,
						.nulls_first = key->pk_nulls_first};
}
BM25_END
BM25_TRY(bm25_pg_add_param, (PlannedStmt *stmt, uint64 datatype, int64 *result, SiftErrBuf *err)) {
	PlannedStmt *s = stmt;
	s->paramExecTypes = lappend_oid(s->paramExecTypes, (Oid) datatype);
	*result = list_length(s->paramExecTypes);
} BM25_END
BM25_LEAF(int64, bm25_pg_limit_hint, (void)) { return sift_limit_or(cscan_limit_hint, 1048576); }
BM25_TRY(bm25_pg_array_expr, (List *elements, uint64 collation, void **result, SiftErrBuf *err)) {
	ArrayExpr *ae = makeNode(ArrayExpr);
	*ae = (ArrayExpr) {.xpr = {.type = T_ArrayExpr}, .array_typeid = TEXTARRAYOID, .array_collid = (Oid) collation, .element_typeid = TEXTOID, .elements = elements, .location = -1};
	*result = ae;
} BM25_END
typedef struct {
	double per_tuple;
	double tuples;
	double rows;
	double selectivity;
} ClauseCost;
BM25_TRY(bm25_pg_clause_cost, (PlannerInfo *root, RelOptInfo *relation, List *clauses, ClauseCost *result, SiftErrBuf *err)) {
	QualCost q;
	RelOptInfo *rel = relation;
	cost_qual_eval(&q, clauses, root);
	*result = (ClauseCost) {.per_tuple = q.per_tuple, .tuples = rel->tuples, .rows = rel->rows, .selectivity = clauselist_selectivity(root, clauses, rel->relid, JOIN_INNER, NULL)};
} BM25_END
BM25_LEAF(int64, bm25_pg_any_rows, (void)) { return sift_limit_or(any_list_rows, 100000); }
BM25_TRY(bm25_pg_custom_path, (RelOptInfo *rel, List *private_data, uint64 flags, bool count, void **result, SiftErrBuf *err)) {
	CustomPath *cp = makeNode(CustomPath);
	*cp = (CustomPath){
		.path = {.type = T_CustomPath, .pathtype = T_CustomScan, .parent = rel, .pathtarget = rel->reltarget},
		.flags = (uint32) flags,
		.methods = count ? &sift_count_path_methods : &sift_scan_path_methods,
		.custom_private = private_data};
	*result = cp;
} BM25_END
BM25_LEAF(void, bm25_pg_set_path_cost, (CustomPath *path, List *keys, List *children, int64 workers, double rows, double startup, double total, bool safe, bool aware)) {
	CustomPath *cp = path;
			cp->path.pathkeys = keys;
			cp->custom_paths = children;
		cp->path.rows = rows;
		cp->path.startup_cost = startup;
		cp->path.total_cost = total;
		cp->path.parallel_safe = safe;
		cp->path.parallel_aware = aware;
		cp->path.parallel_workers = (int) workers;
}
BM25_LEAF(void, bm25_pg_set_private_cost, (CustomPath *path, List *private_data, int64 workers, double rows, double startup, double total, bool safe, bool aware)) {
	CustomPath *cp = path;
			cp->custom_private = private_data;
		cp->path.rows = rows;
		cp->path.startup_cost = startup;
		cp->path.total_cost = total;
		cp->path.parallel_safe = safe;
		cp->path.parallel_aware = aware;
		cp->path.parallel_workers = (int) workers;
}
BM25_LEAF(uint64, bm25_pg_relation_oid, (PlannerInfo *root, RelOptInfo *rel)) { return planner_rt_fetch(rel->relid, (PlannerInfo *) root)->relid; }
BM25_TRY(bm25_pg_attach_child, (CustomPath *path, void *child, void *first, void *second, double startup, double total, SiftErrBuf *err)) {
	((CustomPath *) path)->custom_paths = list_make1(child);
	((Const *) first)->constvalue = Float8GetDatum(startup);
	((Const *) second)->constvalue = Float8GetDatum(total);
} BM25_END
typedef struct {
	double startup;
	double total;
	double selectivity;
	double pages;
} GenericCost;
BM25_TRY(bm25_pg_generic_cost, (PlannerInfo *root, IndexPath *path, double loops, GenericCost *result, SiftErrBuf *err)) {
	GenericCosts gc = {0};
	genericcostestimate(root, path, loops, &gc);
	*result = (GenericCost) {.startup = gc.indexStartupCost, .total = gc.indexTotalCost, .selectivity = gc.indexSelectivity, .pages = gc.numIndexPages};
} BM25_END
typedef struct {
	uint64 pages;
	uint64 oid;
	uint64 tablespace;
	uint64 index_pages;
	double rows;
	double tuples;
	double total_pages;
} TableStats;
BM25_LEAF(TableStats, bm25_pg_table_stats, (PlannerInfo * root, RelOptInfo *rel, IndexOptInfo *index)) {
	return (TableStats){.pages = rel->pages,
						.oid = planner_rt_fetch(rel->relid, (PlannerInfo *) root)->relid,
						.tablespace = rel->reltablespace,
						.index_pages = ((IndexOptInfo *) index)->pages,
						.rows = rel->rows,
						.tuples = rel->tuples,
						.total_pages = root->total_table_pages};
}
BM25_TRY(bm25_pg_add_agg, (PlannerInfo *root, RelOptInfo *rel, CustomPath *path, PathTarget *target, double estimate, SiftErrBuf *err)) {
	AggClauseCosts fc = {0};
	double rows = estimate;
	((CustomPath *) path)->path.pathtarget = target;
	get_agg_clause_costs(root, AGGSPLIT_FINAL_DESERIAL, &fc);
	sift_add_path(rel, (Path *) create_agg_path(root, rel, (Path *) create_gather_path(root, rel, &path->path, target, NULL, &rows), rel->reltarget, AGG_PLAIN, AGGSPLIT_FINAL_DESERIAL, NIL, NIL, &fc, 1));
} BM25_END
BM25_TRY(bm25_pg_custom_scan, (PlannerInfo *root, List *targets, List *scan_targets, List *private_data, List *exprs, List *plans, uint64 rti, uint64 oid, uint64 flags, bool count, void **result, SiftErrBuf *err)) {
	CustomScan *cs = makeNode(CustomScan);
	*cs = (CustomScan){.scan = {.plan = {.type = T_CustomScan, .targetlist = targets}, .scanrelid = (Index) rti},
					   .flags = (uint32) flags,
					   .custom_scan_tlist = scan_targets,
					   .custom_private = private_data,
					   .custom_exprs = exprs,
					   .methods = count ? &sift_count_plan_methods : &sift_scan_plan_methods,
					   .custom_plans = (!count && plans != NIL) ? list_make1(outerPlan(linitial(plans))) : NIL};
	root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) oid);
	*result = cs;
} BM25_END
typedef struct {
	void *exprs;
	uint64 relid;
} RelTarget;
BM25_LEAF(RelTarget, bm25_pg_rel_target, (RelOptInfo *rel)) { return (RelTarget) {.exprs = rel->reltarget->exprs, .relid = rel->relid}; }
BM25_TRY(bm25_pg_replace_paths, (RelOptInfo *relation, void *best, void *keyed, void *partial, SiftErrBuf *err)) {
	RelOptInfo *rel = relation;
	rel->pathlist = keyed ? list_make2(best, keyed) : list_make1(best);
	rel->partial_pathlist = partial ? list_make1(partial) : NIL;
} BM25_END
BM25_LEAF(void, bm25_pg_set_paths, (RelOptInfo *rel, List *paths)) { rel->pathlist = paths; }
BM25_TRY(bm25_pg_move_bitmap_qual, (BitmapHeapScan *scan, Expr *qual, SiftErrBuf *err)) {
	BitmapHeapScan *s = scan;
	s->scan.plan.qual = list_delete_ptr(s->scan.plan.qual, qual);
	s->bitmapqualorig = lappend(s->bitmapqualorig, qual);
} BM25_END
BM25_LEAF(void *, bm25_pg_modify_targets, (ModifyTable *plan)) { return ((ModifyTable *) plan)->plan.lefttree->targetlist; }
BM25_TRY(bm25_pg_mutate_returning, (ModifyTable * plan, void *expr, void **result, SiftErrBuf *err)) {
	void *rs[2] = {plan, NIL};
	*result = expression_tree_mutator(expr, returning_mut_cb, rs);
}
BM25_END BM25_LEAF(void, bm25_pg_set_returning, (ModifyTable *plan, List *lists)) { ((ModifyTable *) plan)->returningLists = lists; }
typedef struct {
	void *tree;
	void *subplans;
	bool installed;
} Statement;
BM25_TRY(bm25_pg_statement, (PlannedStmt *stmt, Statement *result, SiftErrBuf *err)) { *result = (Statement) {.tree = stmt->planTree, .subplans = stmt->subplans, .installed = sift_db_has_extension()}; } BM25_END
typedef struct {
	void *left;
	void *right;
} Children;
BM25_LEAF(Children, bm25_pg_children, (Plan *plan)) { return (Children) {.left = ((Plan *) plan)->lefttree, .right = ((Plan *) plan)->righttree}; }
typedef struct {
	void *relids;
	void *outer_lateral;
	void *inner_lateral;
	void *outer_path;
	void *inner_path;
	int64 kind;
} JoinPaths;
BM25_LEAF(JoinPaths, bm25_pg_join_paths, (RelOptInfo * join, RelOptInfo *outer, RelOptInfo *inner)) {
	return (JoinPaths){.relids = ((RelOptInfo *) join)->relids,
					   .outer_lateral = outer->lateral_relids,
					   .inner_lateral = inner->lateral_relids,
					   .outer_path = outer->cheapest_total_path,
					   .inner_path = inner->cheapest_total_path,
					   .kind = inner->reloptkind};
}
typedef struct {
	void *returning;
	void *relids;
	int64 rtekind;
	int64 relkind;
	int64 kind;
	int64 command;
	uint64 sample;
	uint64 oid;
	uint64 lateral;
	bool inherit;
	bool dummy;
	bool has_returning;
	bool rowmarks;
} RelQuery;
BM25_LEAF(RelQuery, bm25_pg_rel_query, (PlannerInfo *root, RelOptInfo *relation, RangeTblEntry *entry)) {
	PlannerInfo *rt = root;
	RelOptInfo *rel = relation;
	RangeTblEntry *rte = entry;
	return (RelQuery){.returning = rt->parse->returningList,
					  .relids = rel->relids,
					  .rtekind = rte->rtekind,
					  .relkind = rte->relkind,
					  .kind = rel->reloptkind,
					  .command = rt->parse->commandType,
					  .sample = rte->tablesample != NULL ? 1 : 0,
					  .oid = rte->relid,
					  .lateral = rte->lateral ? 1 : 0,
					  .inherit = rte->inh,
					  .dummy = IS_DUMMY_REL(rel),
					  .has_returning = rt->parse->returningList != NIL,
					  .rowmarks = rt->rowMarks != NIL};
}
typedef struct {
	void *context;
	void *baserels;
	int64 size;
} RootRels;
BM25_LEAF(RootRels, bm25_pg_root_rels, (PlannerInfo *root)) { return (RootRels) {.context = root->planner_cxt, .baserels = root->all_baserels, .size = root->simple_rel_array_size}; }
typedef struct {
	void *rel;
	void *paths;
	void *cheapest;
	int64 kind;
} SimpleRel;
BM25_LEAF(SimpleRel, bm25_pg_simple_rel, (PlannerInfo * root, int64 pos)) {
	RelOptInfo *r = (root != NULL && root->simple_rel_array != NULL && pos >= 1 &&
					 pos < root->simple_rel_array_size)
						? root->simple_rel_array[pos]
						: NULL;
	return (SimpleRel){.rel = r,
					   .paths = r ? r->pathlist : NIL,
					   .cheapest = r ? r->cheapest_total_path : NULL,
					   .kind = r ? r->reloptkind : -1};
}
BM25_TRY(bm25_pg_semi_paths, (PlannerInfo * root, RelOptInfo *join, RelOptInfo *outer, RelOptInfo *inner, JoinPathExtraData *extra, int64 kind, SiftErrBuf *err)) {
	sift_agg_union_semi_probe_paths(root, join, outer, inner, (JoinType) kind, extra);
}
BM25_END
typedef struct {
	void *group;
	void *targets;
	void *exprs;
	void *relids;
	uint64 oid;
	bool eligible;
} AggQuery;
BM25_LEAF(AggQuery, bm25_pg_agg_query, (PlannerInfo *root, RelOptInfo *input, RelOptInfo *output)) {
	PlannerInfo *rt = root;
	Query *p = rt->parse;
	RelOptInfo *in = input, *out = output;
	RangeTblEntry *rte = in->reloptkind == RELOPT_BASEREL ? planner_rt_fetch(in->relid, rt) : NULL;
	bool ok =
		p->hasAggs && p->groupingSets == NIL && !p->hasWindowFuncs && !p->hasTargetSRFs && p->havingQual == NULL &&
		p->commandType == CMD_SELECT && rt->rowMarks == NIL && in->reloptkind == RELOPT_BASEREL &&
		!(p->groupClause != NIL && p->distinctClause != NIL) && rte != NULL && rte->rtekind == RTE_RELATION &&
		(rte->relkind == RELKIND_RELATION || rte->relkind == RELKIND_MATVIEW) && !rte->tablesample && !rte->inh;
	return (AggQuery) {.group = p->groupClause, .targets = p->targetList, .exprs = out->reltarget->exprs, .relids = in->relids, .oid = rte ? rte->relid : InvalidOid, .eligible = ok};
}
typedef struct {
	int64 kind;
	bool inherit;
} Inherited;
BM25_LEAF(Inherited, bm25_pg_inherited, (PlannerInfo *root, RelOptInfo *rel)) { return (Inherited) {.kind = rel->reloptkind, .inherit = rel->reloptkind == RELOPT_BASEREL && planner_rt_fetch(rel->relid, (PlannerInfo *) root)->inh}; }
typedef struct {
	void *rtable;
	void *ctes;
	void *actions;
	void *targets;
	void *returning;
	int64 command;
	bool rowmarks;
} QueryInfo;
BM25_LEAF(QueryInfo, bm25_pg_query_info, (Query * query)) {
	Query *q = query;
	return (QueryInfo){.rtable = q->rtable,
					   .ctes = q->cteList,
					   .actions = q->mergeActionList,
					   .targets = q->targetList,
					   .returning = q->returningList,
					   .command = q->commandType,
					   .rowmarks = q->rowMarks != NIL};
}
typedef struct {
	bool found;
	void *query;
} ScoreSubquery;
BM25_TRY(bm25_pg_score_subquery, (RangeTblEntry *entry, ScoreSubquery *result, SiftErrBuf *err)) {
	RangeTblEntry *rte = entry;
	result->found = rte->rtekind == RTE_SUBQUERY && rte->subquery->limitOffset == NULL && rte->subquery->limitCount == NULL && score_func_walker((Node *) rte->subquery, NULL);
	result->query = result->found ? rte->subquery : NULL;
} BM25_END
BM25_LEAF(void, bm25_pg_set_offset, (Query *query, void *offset)) { query->limitOffset = offset; }
BM25_TRY(bm25_pg_materialize_score, (CommonTableExpr *cte, SiftErrBuf *err)) {
	if (cte->ctematerialized == CTEMaterializeDefault && score_func_walker(cte->ctequery, NULL))
		cte->ctematerialized = CTEMaterializeAlways;
} BM25_END
BM25_TRY(bm25_pg_find_scores, (Node *node, void **result, SiftErrBuf *err)) {
	List *found = NIL;
	score_func_walker(node, &found);
	*result = found;
} BM25_END
BM25_LEAF(void, bm25_pg_set_targets, (Query *query, List *targets)) { query->targetList = targets; }
BM25_LEAF(void *, bm25_pg_cte_query, (CommonTableExpr *cte)) { return IsA(cte->ctequery, Query) ? cte->ctequery : NULL; }
typedef struct {
	void *target;
	void *exprs;
	bool shared;
} InspectTarget;
BM25_TRY(bm25_pg_inspect_target, (Path *path, bool copy, InspectTarget *result, SiftErrBuf *err)) {
	Path *p = path;
	if (copy)
		p->pathtarget = copy_pathtarget(p->pathtarget);
	*result = (InspectTarget) {.target = p->pathtarget, .exprs = p->pathtarget->exprs, .shared = p->pathtarget == p->parent->reltarget};
} BM25_END
typedef struct {
	uint64 result;
	uint64 oid;
	bool columnar;
	bool heap;
} VerifyArgs;
BM25_TRY(bm25_pg_verify_args, (FunctionCallInfo fcinfo, VerifyArgs *result, SiftErrBuf *err)) {
	Oid oid = PG_GETARG_OID(0);
	bool is_col = sift_col_is_index_oid(oid);
	*result = (VerifyArgs) {.result = is_col ? (uint64) sift_col_verify(fcinfo) : 0, .oid = oid, .columnar = is_col, .heap = PG_GETARG_BOOL(1)};
} BM25_END
typedef struct {
	uint64 docs;
	uint64 length;
} Corpus;
BM25_LEAF(Corpus, bm25_pg_corpus, (SiftDirSnapshot *snap)) { return (Corpus) {.docs = ((const SiftDirSnapshot *) snap)->meta.ndocs, .length = ((const SiftDirSnapshot *) snap)->meta.sum_dl}; }
BM25_LEAF(uint64, bm25_pg_first_arg, (FunctionCallInfo fcinfo)) { return fcinfo->args[0].value; }
typedef struct {
	uint64 minor;
	uint64 high_water;
	uint64 docs;
	uint64 length;
} Metadata;
BM25_LEAF(Metadata, bm25_pg_metadata, (SiftDirSnapshot * snap)) {
	return (Metadata){.minor = ((const SiftDirSnapshot *) snap)->meta.format_minor,
					  .high_water = ((const SiftDirSnapshot *) snap)->meta.high_water,
					  .docs = ((const SiftDirSnapshot *) snap)->meta.ndocs,
					  .length = ((const SiftDirSnapshot *) snap)->meta.sum_dl};
}
BM25_TRY(bm25_pg_verify, (void *check, Relation index, MemoryContext context, bool heap, SiftErrBuf *err)) {
	Bm25VerifyWrap *bv = palloc0(sizeof(*bv));
	*bv = (Bm25VerifyWrap) {.index = index, .rs_vctx = context};
	sift_f1_verify_run(check, index, heap, &bm25_vops, bv, &bv->snap, &bv->seg, &bv->cxt, &bv->snapshot, &bv->errctx);
} BM25_END
BM25_TRY(bm25_pg_heap_check, (Relation index, void *heap, IndexInfo *info, void *snapshot, void *row_context, void *state, MemoryContext context, SiftErrBuf *err)) {
	SiftDocKeys keys;
	void *st[3] = {&keys, row_context, state};
	IndexInfo *ii = info;
	sift_bm25_doc_keys(index, &keys, context);
	ii->ii_Concurrent = true;
	table_index_build_scan(heap, index, ii, true, false, bm25_heap_check_tramp_rs, st, table_beginscan_strat(heap, snapshot, 0, NULL, true, false));
} BM25_END
BM25_TRY(bm25_pg_check_options, (Relation index, void *snapshot, void *config, uint64 layout, SiftErrBuf *err)) {
	const SiftOptions *opts = sift_index_options(index);
	const SiftDirSnapshot *snap = snapshot;
	const char *ts = config;
	if (snap->meta.k1 != (float4) opts->k1 || snap->meta.b != (float4) opts->b || sift_dir_layout_differs(snap, (uint32) layout))
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						errmsg("sift index \"%s\" was built with other options", RelationGetRelationName(index)),
						snap->meta.analyzer_config[0] || ts[0]
							? errdetail("The index was built with text search configuration \"%s\", the stemmer "
										"option names \"%s\".",
										snap->meta.analyzer_config[0] ? snap->meta.analyzer_config : "(none)",
										ts[0] ? ts : "(none)")
							: 0,
						errhint("REINDEX the index after changing k1, b or analyzer options.")));
} BM25_END
typedef struct {
	int64 code;
	int64 timestamp;
	int64 retry;
	uint64 failures;
	void *message;
} WorkerHistory;
BM25_LEAF(WorkerHistory, bm25_pg_worker_history, (void *snapshot, bool success)) {
	const SiftDirSnapshot *s = snapshot;
	if (success)
		return (WorkerHistory) {.code = s->meta.maint_ok_at, .timestamp = s->meta.maint_ok_ms, .retry = s->meta.maint_ok_job, .failures = s->meta.failures_total};
	else {
		static char msg[SIFT_MAINT_ERRMSG_LEN];
		uint32 fails = s->meta.flags & SIFT_META_FAILURES_MASK;
		memcpy(msg, s->meta.maint_errmsg, sizeof(msg));
		msg[sizeof(msg) - 1] = '\0';
		return (WorkerHistory) {.message = msg, .code = s->meta.maint_errcode, .timestamp = s->meta.maint_failed_at, .retry = fails ? s->meta.maint_requested_at + backoff_ms(&s->meta) * INT64CONST(1000) : 0, .failures = fails};
	}
}
#ifdef SIFT_TESTING
BM25_TRY(bm25_pg_test_index, (FunctionCallInfo fcinfo, bool exclusive, void **result, SiftErrBuf *err)) { *result = sift_test_open_index_am(PG_GETARG_OID(0), exclusive ? RowExclusiveLock : AccessShareLock, "sift"); } BM25_END
typedef struct {
	void *data;
	uint64 len;
} BlobArg;
BM25_TRY(bm25_pg_blob_arg, (FunctionCallInfo fcinfo, BlobArg *result, SiftErrBuf *err)) {
	struct varlena *v = PG_GETARG_BYTEA_PP(0);
	*result = (BlobArg) {.data = VARDATA_ANY(v), .len = VARSIZE_ANY_EXHDR(v)};
} BM25_END
typedef struct {
	void *data;
	uint64 len;
} TextArg;
BM25_TRY(bm25_pg_text_arg, (FunctionCallInfo fcinfo, TextArg *result, SiftErrBuf *err)) {
	struct varlena *v = PG_GETARG_TEXT_PP(1);
	*result = (TextArg) {.data = VARDATA_ANY(v), .len = VARSIZE_ANY_EXHDR(v)};
} BM25_END
typedef struct {
	int64 count;
	uint64 value;
} PositionArgs;
BM25_LEAF(PositionArgs, bm25_pg_position_args, (FunctionCallInfo fcinfo)) { return (PositionArgs) {.count = PG_GETARG_INT32(1), .value = (uint64) PG_GETARG_INT64(0)}; }
BM25_TRY(bm25_pg_bytea, (void *data, uint64 len, uint64 *result, SiftErrBuf *err)) { *result = (uint64) PointerGetDatum(bm25_make_bytea(data, (Size) len)); } BM25_END
typedef struct {
	void *data;
	int64 a;
	int64 b;
	int64 c;
	int64 d;
	uint64 len;
} WalkArgs;
BM25_TRY(bm25_pg_walk_args, (FunctionCallInfo fcinfo, WalkArgs *result, SiftErrBuf *err)) {
	bytea *b = PG_GETARG_BYTEA_PP(0);
	*result = (WalkArgs) {.data = VARDATA_ANY(b), .a = PG_GETARG_INT32(1), .b = PG_GETARG_INT32(2), .c = PG_GETARG_INT32(3), .d = PG_GETARG_INT32(4), .len = VARSIZE_ANY_EXHDR(b)};
} BM25_END
typedef struct {
	void *query;
	void *array;
	int64 limit;
	uint64 oid;
	uint64 len;
	uint64 flags;
} BridgeArgs;
BM25_TRY(bm25_pg_bridge_args, (FunctionCallInfo fcinfo, BridgeArgs *result, SiftErrBuf *err)) {
	text *q = PG_GETARG_TEXT_PP(1);
	*result = (BridgeArgs) {.query = VARDATA_ANY(q), .array = PG_GETARG_ARRAYTYPE_P(2), .limit = PG_GETARG_INT64(3), .oid = PG_GETARG_OID(0), .len = VARSIZE_ANY_EXHDR(q), .flags = (uint64) PG_GETARG_INT32(4)};
} BM25_END
BM25_LEAF(void, bm25_pg_read_stats, (uint64 *output, bool reset)) {
	uint64 *o = output;
	const uint64 mid[] = {sift_facet_f2_hits, sift_facet_f2_fallbacks, 0, 0, sift_docdir_stats.loads, sift_docdir_stats.hits, sift_docdir_stats.bytes_read, sift_semi_cache_hits, 0, 0, sift_segcache_stats.evicted, sift_segcache_stats.refused};
	memcpy(o, &sift_facet_stats, sizeof(sift_facet_stats));
	memcpy(o + 23, mid, sizeof(mid));
	memcpy(o + 35, &sift_preagg_read_stats, sizeof(sift_preagg_read_stats));
	if (reset) {
		sift_semi_cache_hits = sift_facet_f2_hits = sift_facet_f2_fallbacks = 0;
		memset(&sift_facet_stats, 0, sizeof(sift_facet_stats));
		memset(&sift_docdir_stats, 0, sizeof(sift_docdir_stats));
		memset(&sift_segcache_stats, 0, sizeof(sift_segcache_stats));
		memset(&sift_preagg_read_stats, 0, sizeof(sift_preagg_read_stats));
	}
}
BM25_LEAF(void, bm25_pg_build_peak, (void *shared, uint64 bytes, uint64 peak, int64 part)) {
	SiftBuildShared *sh = shared;
	if (sh == NULL)
		sift_test_build_peak = Max(sift_test_build_peak, (int) peak);
	else {
		Size *parts = (Size *) ((char *) sh + sh->part_live_offset), local = (Size) bytes;
		SpinLockAcquire(&sh->mutex);
		sh->parts_live = sh->parts_live - parts[part] + local;
		parts[part] = local;
		local = sh->parts_live + sift_spool_arena_used(sift_build_spool_arena(sh)) + sh->spool_offset + sift_spool_arena_size(0) + (sh->nparticipants - 1) * (sizeof(SiftBuildPart) + RANGE_QUEUE_BYTES);
		sh->peak_kb = Max(sh->peak_kb, (int) Min((local + 1023) / 1024, INT_MAX));
		sift_test_build_peak = Max(sift_test_build_peak, sh->peak_kb);
		SpinLockRelease(&sh->mutex);
	}
}
typedef struct {
	int64 fail;
	bool participant;
} TestMerge;
BM25_LEAF(TestMerge, bm25_pg_test_merge, (void)) { return (TestMerge) {.fail = sift_test_fail_merge, .participant = sift_test_merge_participant()}; }
BM25_LEAF(void, bm25_pg_watch_merge, (MemoryContext context)) {
	sift_test_merge_term = bm25_test_merge_term_cb;
	mem_watch_cb = (MemoryContextCallback) {.func = mem_watch_gone, .arg = context};
	MemoryContextRegisterResetCallback(context, &mem_watch_cb);
}
BM25_TRY(bm25_pg_cancel_merge, (SiftErrBuf *err)) { ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("canceling statement due to sift.test_fail_merge"))); } BM25_END
#endif
BM25_LEAF(void *, bm25_pg_analyzer, (void *doc)) { return ((DocText *) doc)->an; }
typedef struct {
	uint64 space;
	double k1;
	double b;
	bool quick;
} SortStats;
BM25_LEAF(SortStats, bm25_pg_sort_stats, (Relation index, Tuplesortstate *sort)) {
	const SiftOptions *opts = sift_index_options(index);
	TuplesortInstrumentation tst;
	tuplesort_get_stats(sort, &tst);
	return (SortStats) {.space = (uint64) tst.spaceUsed, .k1 = (double) (float4) opts->k1, .b = (double) (float4) opts->b, .quick = tst.sortMethod == SORT_TYPE_QUICKSORT};
}
BM25_TRY(bm25_pg_row, (FunctionCallInfo fcinfo, const uint8 *kd, const uint64 *rw, const bool *nl, int count, uint64 *result, SiftErrBuf *err)) {
 Datum v[20];
 for (int i = 0; i < count; i++)
	 v[i] = nl[i]		 ? 0
			: kd[i] == 0 ? Int64GetDatum((int64) rw[i])
			: kd[i] == 1 ? Int32GetDatum((int32) rw[i])
			: kd[i] == 2 ? BoolGetDatum(rw[i] != 0)
			: kd[i] == 3 ? Float8GetDatum(*(const double *) &rw[i])
			: kd[i] == 4 ? CStringGetTextDatum((const char *) (uintptr_t) rw[i])
			: kd[i] == 5 ? TimestampTzGetDatum((TimestampTz) rw[i])
			: kd[i] == 6 ? (Datum) rw[i]
						 : sift_f4_datum(*(const float4 *) &rw[i]);
 if (result)
  *result = (uint64) sift_result_row(fcinfo, v, (bool *) nl);
 else {
  ReturnSetInfo *rs = (ReturnSetInfo *) fcinfo->resultinfo;
  tuplestore_putvalues(rs->setResult, rs->setDesc, v, (bool *) nl);
 }
} BM25_END
BM25_LEAF(uint64, bm25_pg_decoded, (Relation index, SiftDirSnapshot *snap, uint64 generation)) { return sift_cwbuf_decoded(index, &((const SiftDirSnapshot *) snap)->meta, generation); }
BM25_LEAF(void, bm25_pg_advance_version, (SiftDirSnapshot *snap)) { snap->version++; }
