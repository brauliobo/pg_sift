/*
 * src/host_pg/f1_pg_amscan_ext.c - Thin PG planner AST/path leaf primitives for Format 1 AM scan
 * (zone/set/point/gorder/redundant-scan/cost estimation live in r3_f1_ws_ffi/amscan/cost_ranges.rs).
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include <math.h>
#include "access/sdir.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "catalog/pg_attribute.h"
#include "catalog/pg_statistic.h"
#include "col/f1/amscan/int.h"
#include "core/cmp.h"
#include "core/opclass.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "parser/parsetree.h"
#include "utils/selfuncs.h"
#include "core/bounds.h"
#include "access/relscan.h"
#include "access/visibilitymap.h"
#include "catalog/pg_operator_d.h"
#include "pgstat.h"
#include "storage/buffile.h"
#include "utils/datum.h"
#include "utils/tuplesort.h"
#include "utils/uuid.h"
#include "col/f1/amscan/ord_merge.h"
#include "col/f1/amscan/ord_merge_int.h"
#include "col/f1/scan/gmem.h"
#include "core/int_key.h"
#ifdef SIFT_TESTING
int64 sift_col_key_sorts;
#endif
bool sift_enable_col_scan = true;
typedef struct SetMemo {
	ArrayType *arr;
	int64 *keys;
	int nkeys;
} SetMemo;
typedef struct CostQualC {
	int col, leaf, strategy, nset;
	bool is_op, is_sao, is_nulltest, use_or, is_prefix, has_range, is_param_eq;
	uint8 _pad;
	int64 lo, hi;
	const int64 *set;
	double sel, arr_len;
	void *ri_ptr;
} CostQualC;
typedef struct CostPlanInC {
	bool skip_stale, is_ordered, ordered_whole, is_index_scan, is_index_only;
	uint8 _pad[3];
	int nkeycolumns, nleaves, ios_var_cols, nquals;
	double rel_pages, rel_tuples, index_pages, num_index_tuples, index_selectivity, num_sa_scans, ordered_groups, scale, seq_page_cost, cpu_tuple_cost, cpu_index_tuple_cost, rescan;
	const SiftColLeafStats *ls;
	const SiftColZones *z;
	const int *first;
	const CostQualC *quals;
} CostPlanInC;
static int64 *sorted_keys(ArrayType *arr, Oid et, int *nkeys) {
	static SetMemo memo[4];
	static int used;
	static uint64 memo_plan;
	uint64 plan;
	MemoryContext cx = sift_col_plan_memo(&plan);
	int16 len;
	bool byval;
	char align;
	Datum *el;
	bool *nl;
	int n, m = 0;
	int64 *vals;
	if (cx != NULL) {
		if (plan != memo_plan) {
			used = 0;
			memo_plan = plan;
		}
		for (int i = 0; i < used; i++)
			if (VARSIZE(memo[i].arr) == VARSIZE(arr) && memcmp(memo[i].arr, arr, VARSIZE(arr)) == 0) {
				*nkeys = memo[i].nkeys;
				return memo[i].keys;
			}
	}
	get_typlenbyvalalign(et, &len, &byval, &align);
	deconstruct_array(arr, et, len, byval, align, &el, &nl, &n);
	vals = MemoryContextAlloc(cx != NULL ? cx : CurrentMemoryContext, Max(n, 1) * sizeof(int64));
	for (int j = 0; j < n; j++)
		if (!nl[j])
			vals[m++] = et == INT2OID ? DatumGetInt16(el[j]) : et == INT4OID || et == DATEOID ? DatumGetInt32(el[j]) : DatumGetInt64(el[j]);
	sift_sort_i64(vals, m);
#ifdef SIFT_TESTING
	sift_col_key_sorts++;
#endif
	if (cx != NULL && used < 4) {
		memo[used].arr = MemoryContextAlloc(cx, VARSIZE(arr));
		memcpy(memo[used].arr, arr, VARSIZE(arr));
		memo[used].keys = vals;
		memo[used++].nkeys = m;
	}
	*nkeys = m;
	return vals;
}
static bool clause_range(PlannerInfo *root, Oid opfamily, Node *clause, int64 *lo, int64 *hi, int64 **set, int *nset) {
	Oid opno;
	Node *right;
	Const *c;
	int strat;
	*lo = PG_INT64_MIN;
	*hi = PG_INT64_MAX;
	*set = NULL;
	*nset = 0;
	if (IsA(clause, OpExpr)) {
		opno = ((OpExpr *)clause)->opno;
		right = (Node *)lsecond(((OpExpr *)clause)->args);
	} else if (IsA(clause, ScalarArrayOpExpr)) {
		opno = ((ScalarArrayOpExpr *)clause)->opno;
		right = (Node *)lsecond(((ScalarArrayOpExpr *)clause)->args);
	} else
		return false;
	strat = get_op_opfamily_strategy(opno, opfamily);
	right = estimate_expression_value(root, right);
	if (!IsA(right, Const) || ((Const *)right)->constisnull)
		return false;
	c = (Const *)right;
	if (xtime_pair(exprType((Node *)linitial(IsA(clause, OpExpr) ? ((OpExpr *)clause)->args : ((ScalarArrayOpExpr *)clause)->args)), IsA(clause, OpExpr) ? c->consttype : get_element_type(c->consttype))) {
		int64 v;
		if (!IsA(clause, OpExpr) || xtime_bound(exprType((Node *)linitial(((OpExpr *)clause)->args)), c->consttype, c->constvalue, &strat, &v) != 1)
			return false;
		if (strat == BTLessStrategyNumber || strat == BTLessEqualStrategyNumber || strat == BTEqualStrategyNumber)
			*hi = strat == BTLessStrategyNumber && v > PG_INT64_MIN ? v - 1 : v;
		if (strat == BTGreaterStrategyNumber || strat == BTGreaterEqualStrategyNumber || strat == BTEqualStrategyNumber)
			*lo = strat == BTGreaterStrategyNumber && v < PG_INT64_MAX ? v + 1 : v;
		return true;
	}
	if (IsA(clause, OpExpr)) {
		int64 v;
		if (c->consttype == INT2OID)
			v = DatumGetInt16(c->constvalue);
		else if (c->consttype == INT4OID || c->consttype == DATEOID)
			v = DatumGetInt32(c->constvalue);
		else if (c->consttype == INT8OID || c->consttype == TIMESTAMPOID || c->consttype == TIMESTAMPTZOID)
			v = DatumGetInt64(c->constvalue);
		else
			return false;
		if (strat == BTLessStrategyNumber || strat == BTLessEqualStrategyNumber || strat == BTEqualStrategyNumber)
			*hi = strat == BTLessStrategyNumber && v > PG_INT64_MIN ? v - 1 : v;
		if (strat == BTGreaterStrategyNumber || strat == BTGreaterEqualStrategyNumber || strat == BTEqualStrategyNumber)
			*lo = strat == BTGreaterStrategyNumber && v < PG_INT64_MAX ? v + 1 : v;
		return true;
	}
	{
		ArrayType *arr = DatumGetArrayTypeP(c->constvalue);
		Oid et = ARR_ELEMTYPE(arr);
		if (strat != BTEqualStrategyNumber || (et != INT2OID && et != INT4OID && et != INT8OID && et != DATEOID && et != TIMESTAMPOID && et != TIMESTAMPTZOID))
			return false;
		*set = sorted_keys(arr, et, nset);
		return true;
	}
}
static bool prefix_clause(const OpExpr *op, int strategy) {
	const Const *c = list_length(op->args) == 2 && IsA(lsecond(op->args), Const) ? (const Const *)lsecond(op->args) : NULL;
	const char *s;
	int len;
	if ((strategy != COL_STRAT_LIKE && strategy != COL_STRAT_STARTS_WITH) || c == NULL || c->constisnull || c->consttype != TEXTOID)
		return false;
	s = VARDATA_ANY(DatumGetTextPP(c->constvalue));
	len = VARSIZE_ANY_EXHDR(DatumGetTextPP(c->constvalue));
	return strategy == COL_STRAT_STARTS_WITH ? len > 0 : len > 0 && s[0] != '%' && s[0] != '_' && s[0] != '\\';
}
static bool exec_param_of_parent(Node *node, PlannerInfo *root) {
	if (node == NULL)
		return false;
	if (IsA(node, Param) && ((Param *)node)->paramkind == PARAM_EXEC) {
		for (PlannerInfo *up = root->parent_root; up != NULL; up = up->parent_root)
			foreach_node(PlannerParamItem, ppi, up->plan_params)
				if (ppi->paramId == ((Param *)node)->paramid)
					return true;
		return false;
	}
	return expression_tree_walker(node, exec_param_of_parent, root);
}
static int ios_var_columns(IndexOptInfo *index) {
	Bitmapset *used = NULL;
	int n = 0;
	pull_varattnos((Node *)index->rel->reltarget->exprs, index->rel->relid, &used);
	foreach_node(RestrictInfo, ri, index->rel->baserestrictinfo)
		pull_varattnos((Node *)ri->clause, index->rel->relid, &used);
	for (int col = 0; col < index->nkeycolumns; col++)
		n += OidIsValid(index->indexcollations[col]) && bms_is_member(index->indexkeys[col] - FirstLowInvalidHeapAttributeNumber, used);
	return n;
}
SiftStatus sift_cpg_amcost_range_sel(void *root_p, void *path_p, void *const *ris, int nris, double *out_sel, SiftErrBuf *err) {
	CF_TRY(err,
		PlannerInfo *root = (PlannerInfo *)root_p;
		IndexPath *path = (IndexPath *)path_p;
		List *lst = NIL;
		for (int i = 0; i < nris; i++)
			lst = lappend(lst, ris[i]);
		*out_sel = clauselist_selectivity(root, lst, path->indexinfo->rel->relid, JOIN_INNER, NULL);
		list_free(lst);
	);
}
SiftStatus sift_cpg_amcost_extract(void *root_p, void *path_p, double loop_count, CostPlanInC *out, SiftErrBuf *err) {
	CF_TRY(err,
		PlannerInfo *root = (PlannerInfo *)root_p;
		IndexPath *path = (IndexPath *)path_p;
		IndexOptInfo *index = path->indexinfo;
		Relation irel;
		irel = index_open(index->indexoid, AccessShareLock);
		if (sift_col_is_scope_journal(irel) || sift_scope_journal_managed(index->indexoid) || sift_col_rel(irel)->stale) {
			index_close(irel, AccessShareLock);
			out->skip_stale = true;
		} else {
			GenericCosts costs = {0};
			double handed, scale = cpu_operator_cost / 0.0025 / SIFT_COST_COL_US_PER_UNIT;
			genericcostestimate(root, path, loop_count, &costs);
			handed = sift_col_handed_sel(root, path, false);
			costs.numIndexTuples *= costs.indexSelectivity > 0 ? handed / costs.indexSelectivity : 1.0;
			costs.indexSelectivity = handed;
			out->scale = scale;
			out->num_index_tuples = costs.numIndexTuples;
			out->index_selectivity = costs.indexSelectivity;
			out->num_sa_scans = costs.num_sa_scans;
			out->rel_pages = (double)index->rel->pages;
			out->rel_tuples = index->rel->tuples;
			out->index_pages = (double)index->pages;
			out->seq_page_cost = seq_page_cost;
			out->cpu_tuple_cost = cpu_tuple_cost;
			out->cpu_index_tuple_cost = cpu_index_tuple_cost;
			out->nkeycolumns = index->nkeycolumns;
			out->is_index_scan = path->path.pathtype == T_IndexScan;
			out->is_index_only = path->path.pathtype == T_IndexOnlyScan;
			if (path->indexscandir != NoMovementScanDirection && path->path.pathkeys != NIL) {
				bool pair = index->indextlist != NIL && ((TargetEntry *)linitial(index->indextlist))->resname != NULL && strcmp(((TargetEntry *)linitial(index->indextlist))->resname, COL_ORDERED_PAIR_MARK) == 0;
				int leaf = sift_col_rel(irel)->first[1];
				out->is_ordered = true;
				out->ordered_whole = pair || (leaf >= 0 && sift_col_rel(irel)->f1->pagg.glayout[leaf] == SIFT_CGORD_OL_WHOLE);
				out->ordered_groups = pair && path->indexclauses != NIL ? 1.0 : pair ? Min(estimate_num_groups(root, list_make1(((TargetEntry *)linitial(index->indextlist))->expr), Max(index->rel->tuples, 1.0), NULL, NULL), costs.numIndexTuples) : 0.0;
				index_close(irel, AccessShareLock);
			} else {
				int *first = palloc((index->nkeycolumns + 1) * sizeof(int));
				int nq = 0, qi = 0;
				CostQualC *qs;
				memcpy(first, sift_col_rel(irel)->first, (index->nkeycolumns + 1) * sizeof(int));
				out->first = first;
				out->nleaves = sift_col_rel(irel)->schema->ncols;
				sift_col_leaf_stats_zones(irel, false, &out->ls, &out->z);
				index_close(irel, AccessShareLock);
				out->ios_var_cols = out->is_index_only ? ios_var_columns(index) : 0;
				if (root->parent_root != NULL && root->parent_root->simple_rel_array == NULL)
					foreach_node(IndexClause, ic, path->indexclauses)
						foreach_node(RestrictInfo, ri, ic->indexquals)
							if (exec_param_of_parent((Node *)ri->clause, root))
								out->rescan = 0.9 * (index->rel->pages * seq_page_cost + index->rel->tuples * cpu_tuple_cost);
				foreach_node(IndexClause, ic, path->indexclauses)
					nq += list_length(ic->indexquals);
				qs = nq > 0 ? palloc0(nq * sizeof(CostQualC)) : NULL;
				foreach_node(IndexClause, ic, path->indexclauses) {
					int col = ic->indexcol, leaf = first[col + 1];
					Oid opf = index->opfamily[col];
					foreach_node(RestrictInfo, ri, ic->indexquals) {
						Node *cl = (Node *)ri->clause;
						CostQualC *q = &qs[qi++];
						Oid opno = IsA(cl, OpExpr) ? ((OpExpr *)cl)->opno : IsA(cl, ScalarArrayOpExpr) ? ((ScalarArrayOpExpr *)cl)->opno : InvalidOid;
						int64 *set = NULL;
						q->col = col;
						q->leaf = leaf;
						q->ri_ptr = ri;
						q->is_op = IsA(cl, OpExpr);
						q->is_sao = IsA(cl, ScalarArrayOpExpr);
						q->is_nulltest = IsA(cl, NullTest);
						q->use_or = q->is_sao && ((ScalarArrayOpExpr *)cl)->useOr;
						q->strategy = OidIsValid(opno) ? get_op_opfamily_strategy(opno, opf) : 0;
						q->is_prefix = q->is_op && prefix_clause((const OpExpr *)cl, q->strategy);
						q->sel = clause_selectivity(root, (Node *)ri, index->rel->relid, JOIN_INNER, NULL);
						q->arr_len = q->is_sao ? estimate_array_length(root, lsecond(((ScalarArrayOpExpr *)cl)->args)) : 1.0;
						if (out->z != NULL && leaf < out->z->ncols && out->z->lo[leaf] != NULL) {
							q->has_range = clause_range(root, opf, cl, &q->lo, &q->hi, &set, &q->nset);
							q->set = set;
							if (!q->has_range && q->is_op && list_length(((OpExpr *)cl)->args) == 2 && q->strategy == BTEqualStrategyNumber && !IsA(linitial(((OpExpr *)cl)->args), Const) && !IsA(lsecond(((OpExpr *)cl)->args), Const))
								q->is_param_eq = true;
						}
					}
				}
				out->quals = qs;
				out->nquals = qi;
			}
		}
	);
}
static IndexOptInfo *clone_ordered_index_opt(const IndexOptInfo *ii, const char *mark) {
	IndexOptInfo *oi = makeNode(IndexOptInfo);
	memcpy(oi, ii, sizeof(IndexOptInfo));
	oi->amhasgettuple = true;
	oi->indextlist = NIL;
	foreach_node(TargetEntry, te, ii->indextlist) {
		te = flatCopyTargetEntry(te);
		if (oi->indextlist == NIL)
			te->resname = pstrdup(mark);
		oi->indextlist = lappend(oi->indextlist, te);
	}
	return oi;
}
static bool column_not_null(Oid relid, AttrNumber attno) {
	HeapTuple tp = SearchSysCache2(ATTNUM, ObjectIdGetDatum(relid), Int16GetDatum(attno));
	bool nn;
	if (!HeapTupleIsValid(tp))
		return false;
	nn = ((Form_pg_attribute)GETSTRUCT(tp))->attnotnull;
	ReleaseSysCache(tp);
	return nn;
}
static int ordered_pair_mode(Oid indexoid, double tuples) {
	Relation irel = index_open(indexoid, AccessShareLock);
	const SiftColLeafStats *ls = sift_col_leaf_stats(irel, false);
	const int *first = sift_col_rel(irel)->first;
	int mode = (ls != NULL && first[1] >= 0 && first[2] >= 0 && ls[first[2]].gord_gcol == first[1] && ls[first[2]].gord_grp_rows >= Max(tuples, 1.0) * 0.95 && ls[first[2]].gord_compact_blocks <= 0) ? 1 : 0;
	index_close(irel, NoLock);
	return mode;
}
static RestrictInfo *group_equality(RelOptInfo *rel, Var *gvar, Oid gfam) {
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo) {
		OpExpr *op;
		Node *other;
		if (!IsA(ri->clause, OpExpr) || ri->pseudoconstant || !bms_equal(ri->required_relids, rel->relids))
			continue;
		op = (OpExpr *)ri->clause;
		if (list_length(op->args) != 2 || !equal(linitial(op->args), gvar) || op->opno != get_opfamily_member(gfam, gvar->vartype, gvar->vartype, BTEqualStrategyNumber))
			continue;
		other = lsecond(op->args);
		if (exprType(other) == gvar->vartype && !contain_vars_of_level(other, 0) && !contain_volatile_functions(other))
			return ri;
	}
	return NULL;
}
static void add_pair_paths(PlannerInfo *root, RelOptInfo *rel, IndexOptInfo *ii, Var *gvar, Bitmapset *used, List **added) {
	Var *kvar;
	Oid gfam, kfam, gcls, kcls;
	IndexOptInfo *oi = NULL;
	RestrictInfo *eq;
	List *clauses = NIL;
	if (ii->nkeycolumns < 2 || ii->indexkeys[1] <= 0 || !ii->canreturn[1] || ii->indexkeys[1] == ii->indexkeys[0])
		return;
	kvar = (Var *)((TargetEntry *)lsecond(ii->indextlist))->expr;
	if (!IsA(kvar, Var) || !sift_col_ordered_type(kvar->vartype))
		return;
	used = bms_del_member(bms_del_member(bms_copy(used), ii->indexkeys[0] - FirstLowInvalidHeapAttributeNumber), ii->indexkeys[1] - FirstLowInvalidHeapAttributeNumber);
	if (!bms_is_empty(used))
		return;
	gcls = sift_default_btree_opclass(gvar->vartype);
	kcls = sift_default_btree_opclass(kvar->vartype);
	if (!OidIsValid(gcls) || !OidIsValid(kcls))
		return;
	gfam = get_opclass_family(gcls);
	kfam = get_opclass_family(kcls);
	eq = group_equality(rel, gvar, gfam);
	if (eq != NULL) {
		IndexClause *ic = makeNode(IndexClause);
		ic->rinfo = eq;
		ic->indexquals = list_make1(eq);
		ic->lossy = false;
		ic->indexcol = 0;
		ic->indexcols = NIL;
		clauses = list_make1(ic);
	}
	for (int d = 0; d < 2; d++) {
		ScanDirection dir = d == 0 ? ForwardScanDirection : BackwardScanDirection;
		int strat = d == 0 ? BTLessStrategyNumber : BTGreaterStrategyNumber;
		Oid gop = get_opfamily_member(gfam, gvar->vartype, gvar->vartype, strat);
		Oid kop = get_opfamily_member(kfam, kvar->vartype, kvar->vartype, strat);
		List *pk;
		if (!OidIsValid(gop) || !OidIsValid(kop))
			continue;
		if (eq != NULL)
			pk = build_expression_pathkey(root, (Expr *)kvar, kop, rel->relids, false);
		else {
			pk = build_expression_pathkey(root, (Expr *)gvar, gop, rel->relids, false);
			if (pk != NIL)
				pk = list_concat(pk, build_expression_pathkey(root, (Expr *)kvar, kop, rel->relids, false));
		}
		pk = truncate_useless_pathkeys(root, rel, pk);
		if (pk == NIL)
			continue;
		if (oi == NULL) {
			if (!column_not_null(planner_rt_fetch(rel->relid, root)->relid, ii->indexkeys[0]) || ordered_pair_mode(ii->indexoid, rel->tuples) == 0)
				return;
			oi = clone_ordered_index_opt(ii, COL_ORDERED_PAIR_MARK);
		}
		*added = lappend(*added, create_index_path(root, oi, clauses, NIL, NIL, pk, dir, true, NULL, 1.0, false));
	}
}
SiftStatus r3_d_add_ordered_paths_pg_try(void *root_p, void *rel_p, SiftErrBuf *err) {
	CF_TRY(err,
		PlannerInfo *root = (PlannerInfo *)root_p;
		RelOptInfo *rel = (RelOptInfo *)rel_p;
		List *added = NIL;
		if (!planner_rt_fetch(rel->relid, root)->inh && has_useful_pathkeys(root, rel)) {
			foreach_node(IndexOptInfo, ii, rel->indexlist) {
				Var *var;
				Oid type, opclass, opfamily;
				Bitmapset *used = NULL;
				IndexOptInfo *oi;
				if (ii->relam != sift_col_am_oid() || ii->hypothetical || ii->indpred != NIL || ii->indexkeys[0] <= 0 || !ii->canreturn[0] || sift_col_index_oid_engine(ii->indexoid) != SIFT_FORMAT_MAJOR || sift_scope_journal_managed(ii->indexoid))
					continue;
				var = (Var *)((TargetEntry *)linitial(ii->indextlist))->expr;
				if (!IsA(var, Var) || !sift_col_ordered_type(var->vartype))
					continue;
				type = var->vartype;
				pull_varattnos((Node *)rel->reltarget->exprs, rel->relid, &used);
				foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
					pull_varattnos((Node *)ri->clause, rel->relid, &used);
				if (!bms_is_empty(bms_del_member(bms_copy(used), ii->indexkeys[0] - FirstLowInvalidHeapAttributeNumber))) {
					add_pair_paths(root, rel, ii, var, used, &added);
					continue;
				}
				opclass = sift_default_btree_opclass(type);
				if (!OidIsValid(opclass))
					continue;
				opfamily = get_opclass_family(opclass);
				oi = clone_ordered_index_opt(ii, COL_ORDERED_MARK);
				for (int d = 0; d < 2; d++) {
					ScanDirection dir = d == 0 ? ForwardScanDirection : BackwardScanDirection;
					Oid opno = get_opfamily_member(opfamily, type, type, d == 0 ? BTLessStrategyNumber : BTGreaterStrategyNumber);
					List *pk;
					if (!OidIsValid(opno))
						continue;
					pk = truncate_useless_pathkeys(root, rel, build_expression_pathkey(root, (Expr *)var, opno, rel->relids, false));
					if (pk != NIL)
						added = lappend(added, create_index_path(root, oi, NIL, NIL, NIL, pk, dir, true, NULL, 1.0, false));
				}
			}
			foreach_ptr(Path, p, added)
				add_path(rel, p);
		}
	);
}
void sift_col_amcostestimate(PlannerInfo *r, IndexPath *p, double lc, Cost *s, Cost *t, Selectivity *sel, double *c, double *pg) {
	SiftErrCtx ctx;
	sift_errctx_push(&ctx, p->indexinfo->indexoid);
	SIFT_RS_CALL(NULL, sift_rs_col_amcostestimate(r, p, lc, s, t, sel, c, pg, &_sift_eb));
	sift_errctx_pop(&ctx);
}
void sift_col_add_ordered_paths(PlannerInfo *r, RelOptInfo *rel) {
	SIFT_RS_CALL(NULL, sift_rs_col_add_ordered_paths(r, rel, &_sift_eb));
}
extern bool sift_col_amcanreturn(Relation i, int a);
static Datum am_str_datum(const SiftColDef *d, const SiftColVec *v, uint32 k) {
	const char *s = v->vbytes + v->voff[k];
	uint32		len = (uint32) (v->voff[k + 1] - v->voff[k]);
	if (d->type == SIFT_COLT_UUID) {
		pg_uuid_t  *u = palloc(UUID_LEN);
		SIFT_INVARIANT(len == UUID_LEN, "sift_col: the uuid of a dictionary holds %u bytes", len);
		memcpy(u, s, UUID_LEN);
		return UUIDPGetDatum(u);
	}
	return PointerGetDatum(cstring_to_text_with_len(s, len));
}
static Datum am_vec_datum(const SiftColDef *d, const SiftColVec *v, uint32 k) {
	switch (d->type) {
		case SIFT_COLT_INT2: return Int16GetDatum((int16) v->i[k]);
		case SIFT_COLT_INT4: case SIFT_COLT_DATE: return Int32GetDatum((int32) v->i[k]);
		case SIFT_COLT_INT8: case SIFT_COLT_TIMESTAMP: case SIFT_COLT_TIMESTAMPTZ: return Int64GetDatum(v->i[k]);
		case SIFT_COLT_BOOL: return BoolGetDatum(v->i[k] != 0);
		case SIFT_COLT_FLOAT4: return sift_f4_datum(v->f[k]);
		case SIFT_COLT_FLOAT8: return Float8GetDatum(v->f[k]);
		case SIFT_COLT_NUMERIC: return sift_col_key_numeric(d->scale, v->i[k]);
		default:
			SIFT_INVARIANT(false, "sift_col: no value of type %d to return", d->type);
			return (Datum) 0;
		}
}
extern void sift_f1_amscan_ensure_fetch(ColScanOpaque *so);
static Datum am_heap_str(IndexScanDesc scan, ColScanOpaque *so, int attno, ItemPointer tid, bool *isnull) {
	bool		call_again = false, all_dead = false;
	Form_pg_attribute att = TupleDescAttr(scan->xs_itupdesc, attno - 1);
	AttrNumber	hattr = scan->indexRelation->rd_index->indkey.values[attno - 1];
	Datum		v;
	sift_f1_amscan_ensure_fetch(so);
	if (!table_index_fetch_tuple(so->fetch, tid, scan->xs_snapshot, so->slot, &call_again, &all_dead)) {
		*isnull = true;
		return (Datum) 0;
	}
	v = slot_getattr(so->slot, hattr, isnull);
	if (!*isnull)
		v = datumCopy(v, att->attbyval, att->attlen);
	ExecClearTuple(so->slot);
	return v;
}
static void am_fast_put(char *dst, const SiftColDef *d, const SiftColVec *v, uint32 k) {
	switch (d->type) {
	case SIFT_COLT_INT2: {
		int16 x = (int16) v->i[k];
		memcpy(dst, &x, sizeof(x));
		break;
	}
	case SIFT_COLT_INT4:
	case SIFT_COLT_DATE: {
		int32 x = (int32) v->i[k];
		memcpy(dst, &x, sizeof(x));
		break;
	}
	case SIFT_COLT_BOOL:
		*dst = v->i[k] != 0;
		break;
	case SIFT_COLT_FLOAT4: {
		float4 x = (float4) v->f[k];
		memcpy(dst, &x, sizeof(x));
		break;
	}
	case SIFT_COLT_FLOAT8:
		memcpy(dst, &v->f[k], sizeof(double));
		break;
	default:
		memcpy(dst, &v->i[k], sizeof(int64));
	}
}
static void am_fast_init(IndexScanDesc scan) {
	ColScanOpaque *so = scan->opaque;
	TupleDesc	desc = scan->xs_itupdesc;
	Datum		vals[INDEX_MAX_KEYS] = {0}, chk[INDEX_MAX_KEYS] = {0};
	bool		nulls[INDEX_MAX_KEYS];
	Size		off;
	MemoryContext old = MemoryContextSwitchTo(so->cxt);
	IndexTuple	probe, tmp;
	memset(nulls, true, sizeof(nulls));
	so->nfast = 0;
	so->fast = -1;
	for (int a = 1; a <= so->natts; a++) {
		const SiftColDef *d = &so->defs[so->first[a]];
		if (!sift_col_amcanreturn(scan->indexRelation, a) || (so->project && !bms_is_member(a, so->want)))
			continue;
		switch (d->type) {
			case SIFT_COLT_INT2: case SIFT_COLT_INT4: case SIFT_COLT_INT8: case SIFT_COLT_BOOL:
			case SIFT_COLT_DATE: case SIFT_COLT_TIMESTAMP: case SIFT_COLT_TIMESTAMPTZ:
			case SIFT_COLT_FLOAT4: case SIFT_COLT_FLOAT8: break;
			default:
				MemoryContextSwitchTo(old);
				return;
			}
			if (!TupleDescAttr(desc, a - 1)->attbyval) {
				MemoryContextSwitchTo(old);
				return;
			}
		so->fatt[so->nfast++] = a;
		nulls[a - 1] = false;
	}
	so->ftup = index_form_tuple(desc, vals, nulls);
	off = IndexInfoFindDataOffset(so->ftup->t_info);
	tmp = palloc(IndexTupleSize(so->ftup));
	memcpy(tmp, so->ftup, IndexTupleSize(so->ftup));
	for (int j = 0; j < so->nfast; j++) {
		Form_pg_attribute att = TupleDescAttr(desc, so->fatt[j] - 1);
		off = att_align_nominal(off, att->attalign);
		so->foff[j] = off;
		memset((char *) tmp + off, j + 1, att->attlen);
		memset(&chk[so->fatt[j] - 1], j + 1, sizeof(Datum));
		off += att->attlen;
	}
	probe = index_form_tuple(desc, chk, nulls);
	if (IndexTupleSize(probe) == IndexTupleSize(so->ftup) && memcmp(tmp, probe, IndexTupleSize(probe)) == 0)
		so->fast = 1;
	pfree(probe);
	pfree(tmp);
	MemoryContextSwitchTo(old);
}
SiftStatus r3_d_fill_batch_itup_pg_try(void *scan_p, ColScanOpaque *so, const SiftColUnit *unit, const SiftColSel *sel, SiftErrBuf *err) {
	CF_TRY(err,
		IndexScanDesc scan = (IndexScanDesc) scan_p;
		if (so->fast == 0)
			am_fast_init(scan);
		if (so->fast > 0) {
			bool		ovf = false;
			for (int j = 0; j < so->nfast; j++) {
				sift_col_read(unit, so->first[so->fatt[j]], sel, &so->fvec[j]);
				ovf |= so->fvec[j].ovf != NULL;
			}
			so->funit = !ovf;
		}
		if (!so->funit) {
			so->vals = palloc0(so->n * so->natts * sizeof(Datum));
			so->nulls = palloc(so->n * so->natts * sizeof(bool));
			memset(so->nulls, true, so->n * so->natts * sizeof(bool));
			for (int a = 1; a <= so->natts; a++) {
				SiftColVec	vec;
				bool		isstr;
				if (!sift_col_amcanreturn(scan->indexRelation, a) || (so->project && !bms_is_member(a, so->want)))
					continue;
				isstr = so->defs[so->first[a]].store == SIFT_COLS_STR;
				if (isstr)
					sift_col_read_text(unit, so->first[a], sel, &vec);
				else
					sift_col_read(unit, so->first[a], sel, &vec);
				for (uint32 k = 0; k < so->n; k++) {
					bool		isnull = vec.nulls && (vec.nulls[k >> 6] >> (k & 63) & 1);
					bool		ovf = vec.ovf && (vec.ovf[k >> 6] >> (k & 63) & 1);
					so->nulls[k * so->natts + a - 1] = isnull && !ovf;
					if (ovf && isstr) {
						bool		hnull;
						so->vals[k * so->natts + a - 1] = am_heap_str(scan, so, a, &so->tids[k], &hnull);
						so->nulls[k * so->natts + a - 1] = hnull;
					}
					else if (ovf) {
						SIFT_INVARIANT(so->defs[so->first[a]].type == SIFT_COLT_NUMERIC, "sift_col: a value of column %d overflowed the index", a);
						so->vals[k * so->natts + a - 1] = sift_col_nan_numeric();
					}
					else if (!isnull)
						so->vals[k * so->natts + a - 1] = isstr ? am_str_datum(&so->defs[so->first[a]], &vec, k) : am_vec_datum(&so->defs[so->first[a]], &vec, k);
				}
			}
		}
	);
}
SiftStatus r3_d_emit_tuple_pg_try(void *scan_p, ColScanOpaque *so, SiftErrBuf *err) {
	CF_TRY(err,
		IndexScanDesc scan = (IndexScanDesc) scan_p;
		scan->xs_heaptid = so->tids[so->pos];
		scan->xs_recheck = so->recheck;
		if (scan->xs_want_itup) {
			if (so->funit) {
				uint32		k = so->pos;
				bool		anynull = false;
				for (int j = 0; j < so->nfast; j++)
					anynull |= so->fvec[j].nulls && (so->fvec[j].nulls[k >> 6] >> (k & 63) & 1);
				if (anynull) {
					Datum		vals[INDEX_MAX_KEYS] = {0};
					bool		nulls[INDEX_MAX_KEYS];
					memset(nulls, true, sizeof(nulls));
					for (int j = 0; j < so->nfast; j++) {
						const SiftColVec *v = &so->fvec[j];
						nulls[so->fatt[j] - 1] = v->nulls && (v->nulls[k >> 6] >> (k & 63) & 1);
						if (!nulls[so->fatt[j] - 1])
							vals[so->fatt[j] - 1] = am_vec_datum(&so->defs[so->first[so->fatt[j]]], v, k);
					}
					if (so->itup)
						pfree(so->itup);
					so->itup = index_form_tuple(scan->xs_itupdesc, vals, nulls);
					so->itup->t_tid = scan->xs_heaptid;
					scan->xs_itup = so->itup;
				}
				else {
					for (int j = 0; j < so->nfast; j++)
						am_fast_put((char *) so->ftup + so->foff[j], &so->defs[so->first[so->fatt[j]]], &so->fvec[j], k);
					so->ftup->t_tid = scan->xs_heaptid;
					scan->xs_itup = so->ftup;
				}
			}
			else {
				if (so->itup)
					pfree(so->itup);
				so->itup = index_form_tuple(scan->xs_itupdesc, so->vals + so->pos * so->natts, so->nulls + so->pos * so->natts);
				so->itup->t_tid = scan->xs_heaptid;
				scan->xs_itup = so->itup;
			}
		}
	);
}
extern bool		sift_enable_col_scan;
extern void sift_col_add_ordered_paths(PlannerInfo *r, RelOptInfo *rel);
static set_rel_pathlist_hook_type prev_pathlist_hook;
static double probe_loops(PlannerInfo *root, Relids outer) {
	double		loops = 0.0;
	int			x = -1;
	while ((x = bms_next_member(outer, x)) >= 0) {
		RelOptInfo *o = root->simple_rel_array[x];
		if (o != NULL && o->reloptkind == RELOPT_BASEREL)
			loops = loops == 0.0 ? o->rows : Min(loops, o->rows);
	}
	return Max(loops, 1.0);
}
static void add_address_paths(PlannerInfo *root, RelOptInfo *rel) {
	List	   *added = NIL;
	foreach_ptr(Path, p, rel->pathlist) {
		IndexPath  *ip = (IndexPath *) p, *bp;
		if (!IsA(p, IndexPath) || p->pathtype != T_IndexOnlyScan || ip->indexinfo->relam != sift_col_am_oid() ||
			ip->indexclauses == NIL || ip->indexorderbys != NIL)
			continue;
		bp = create_index_path(root, ip->indexinfo, ip->indexclauses, ip->indexorderbys, ip->indexorderbycols, ip->path.pathkeys,
							   ip->indexscandir, false, PATH_REQ_OUTER(&ip->path), probe_loops(root, PATH_REQ_OUTER(&ip->path)), false);
		if (bp->path.total_cost >= ip->path.total_cost)
			continue;
		added = lappend(added, bp);
		added = lappend(added, create_bitmap_heap_path(root, rel, (Path *) bp, bms_union(rel->lateral_relids, PATH_REQ_OUTER(&bp->path)), 1.0, 0));
	}
	foreach_ptr(Path, p, added)
		add_path(rel, p);
}
static bool index_holds_columns_read(PlannerInfo *root, IndexOptInfo *ii) {
	Query	   *q = root->parse;
	Bitmapset  *used = NULL;
	int			x = -1;
	pull_varattnos((Node *) q->targetList, ii->rel->relid, &used);
	pull_varattnos((Node *) q->jointree, ii->rel->relid, &used);
	pull_varattnos(q->havingQual, ii->rel->relid, &used);
	while ((x = bms_next_member(used, x)) >= 0) {
		AttrNumber	attno = x + FirstLowInvalidHeapAttributeNumber;
		bool		held = false;
		for (int i = 0; i < ii->ncolumns && !held; i++)
			held = ii->indexkeys[i] == attno;
		if (!held)
			return false;
	}
	return true;
}
static bool point_lookup_qual(PlannerInfo *root, Node *qual, IndexOptInfo *ii, Oid heapid, const char *tid_cols, const char *ord_cols) {
	Node	   *l, *r;
	Var		   *var;
	Const	   *c;
	char	   *colname;
	double		keys = 1.0;
	if (IsA(qual, OpExpr) && list_length(((OpExpr *) qual)->args) == 2) {
		OpExpr	   *op = (OpExpr *) qual;
		char	   *name = get_opname(op->opno);
		if (name == NULL || strcmp(name, "=") != 0)
			return false;
		l = linitial(op->args);
		r = lsecond(op->args);
	}
	else if (IsA(qual, ScalarArrayOpExpr) && ((ScalarArrayOpExpr *) qual)->useOr) {
		ScalarArrayOpExpr *sa = (ScalarArrayOpExpr *) qual;
		char	   *name = get_opname(sa->opno);
		if (name == NULL || strcmp(name, "=") != 0)
			return false;
		l = linitial(sa->args);
		r = lsecond(sa->args);
	} else
		return false;
	if (IsA(qual, OpExpr) && IsA(r, Var) && IsA(l, Const)) {
		Node *t = l;
		l = r;
		r = t;
	}
	while (IsA(l, RelabelType))
		l = (Node *) ((RelabelType *) l)->arg;
	if (!IsA(l, Var) || !IsA(r, Const))
		return false;
	var = (Var *) l;
	c = (Const *) r;
	if (var->varno != ii->rel->relid || var->varlevelsup != 0 || c->constisnull)
		return false;
	if (IsA(qual, ScalarArrayOpExpr)) {
		ArrayType  *arr = DatumGetArrayTypeP(c->constvalue);
		keys = ArrayGetNItems(ARR_NDIM(arr), ARR_DIMS(arr));
		if (keys > 512)
			return false;
	}
	colname = get_attname(heapid, var->varattno, true);
	if (colname == NULL)
		return false;
	for (int i = 0; i < ii->nkeycolumns; i++)
		if (ii->indexkeys[i] == var->varattno) {
			HeapTuple	stats;
			double		distinct, per_key;
			if (!sift_col_list_has(tid_cols, colname) && !sift_col_list_has(ord_cols, colname))
				return false;
			stats = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(heapid), Int16GetDatum(var->varattno), BoolGetDatum(false));
			if (!HeapTupleIsValid(stats))
				return false;
			distinct = ((Form_pg_statistic) GETSTRUCT(stats))->stadistinct;
			ReleaseSysCache(stats);
			per_key = distinct < 0 ? 1.0 / -distinct : ii->rel->tuples / Max(distinct, 1.0);
			return per_key <= 16 && keys * per_key <= 1024;
		}
	return false;
}
static bool point_lookup_only(PlannerInfo *root, IndexOptInfo *ii) {
	Query	   *q = root->parse;
	Relation	idx;
	const char *tid_cols, *ord_cols;
	List	   *quals;
	bool		ok = q->jointree != NULL && q->jointree->quals != NULL && list_length(q->jointree->fromlist) == 1 &&
		q->groupClause == NIL && q->groupingSets == NIL && q->distinctClause == NIL && !q->hasWindowFuncs && q->sortClause == NIL;
	if (!ok)
		return false;
	idx = index_open(ii->indexoid, AccessShareLock);
	tid_cols = pstrdup(sift_col_options_point_tid_columns(idx));
	ord_cols = sift_col_options_order_array_columns(idx);
	ord_cols = pstrdup(ord_cols ? ord_cols : "");
#ifdef SIFT_TESTING
	sift_col_test_inval(idx);
#endif
	quals = IsA(q->jointree->quals, List) ? (List *) q->jointree->quals : list_make1(q->jointree->quals);
	if (IsA(q->jointree->quals, BoolExpr) && ((BoolExpr *) q->jointree->quals)->boolop == AND_EXPR)
		quals = ((BoolExpr *) q->jointree->quals)->args;
	foreach_ptr(Node, qual, quals)
		if (!point_lookup_qual(root, qual, ii, planner_rt_fetch(ii->rel->relid, root)->relid, tid_cols, ord_cols)) {
			ok = false;
			break;
		}
	index_close(idx, NoLock);
	return ok;
}
static void plain_index_for_rows_only(PlannerInfo *root, IndexOptInfo *ii) {
	Query	   *q = root->parse;
	uint16		engine;
	bool		agg_query;
	if (ii->relam != sift_col_am_oid())
		return;
	engine = sift_col_index_oid_engine(ii->indexoid);
	agg_query = q->hasAggs || q->groupClause != NIL || q->groupingSets != NIL || q->distinctClause != NIL || q->hasWindowFuncs;
	if (engine == SIFT_FORMAT_MAJOR) {
		if (!agg_query && (q->sortClause == NIL || (q->limitCount == NULL && q->limitOffset == NULL)))
			return;
		for (int i = 0; i < ii->nkeycolumns; i++)
			if (ii->opcintype[i] != ANYELEMENTOID)
				return;
		if (!index_holds_columns_read(root, ii) || point_lookup_only(root, ii))
			return;
		ii->amhasgetbitmap = ii->amhasgettuple = false;
	}
	else if (engine == SIFT_FORMAT2_MAJOR && sift_enable_agg && agg_query && !q->hasSubLinks &&
			 !q->hasRowSecurity && agg_rel_security_ok(root, ii->rel) &&
			 !contain_volatile_functions((Node *) q->jointree->quals) &&
			 !agg_unplanned_node_may_raise((Node *) q->jointree) &&
			 !agg_unplanned_node_may_raise((Node *) q->targetList) &&
			 index_holds_columns_read(root, ii))
		ii->amhasgetbitmap = false;
}
static void adjust_indexes(PlannerInfo *root, Oid relid pg_attribute_unused(), RelOptInfo *rel) {
	ListCell   *lc;
	foreach(lc, rel->indexlist) {
		IndexOptInfo *ii = lfirst_node(IndexOptInfo, lc);
		if (ii->relam == sift_col_am_oid()) {
			if (!ii->hypothetical) {
				Relation	index = index_open(ii->indexoid, NoLock);
				bool		journal = sift_col_is_scope_journal(index);
				index_close(index, NoLock);
				if (journal) {
					rel->indexlist = foreach_delete_current(rel->indexlist, lc);
					continue;
				}
			}
			plain_index_for_rows_only(root, ii);
			if (!sift_enable_col_scan)
				ii->amhasgetbitmap = ii->amhasgettuple = false;
		}
	}
}
static void col_set_rel_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte) {
	if (prev_pathlist_hook)
		prev_pathlist_hook(root, rel, rti, rte);
	if (sift_enable_col_scan) {
		add_address_paths(root, rel);
		sift_col_add_ordered_paths(root, rel);
	}
}
SIFT_REL_INFO_HOOK(col_scan, adjust_indexes)
void r3_d_scan_init_pg(void) {
	col_scan_install();
	prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = col_set_rel_pathlist;
}
