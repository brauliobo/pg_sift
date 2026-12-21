/*
 * agg/plan/plan.c - the path of Sift Aggregate: an aggregate of one table that has a sift_col index of format major 2 holding every column the query reads. Its WHERE clauses are the
 * quals of the index scan the scan of the index decides on the stored values; the groups are plain columns, the aggregates count, sum, avg, min, max and count(DISTINCT) of one column.
 */
/* check-memory: allow-allocs every array here follows the keys and aggregates of one statement, not the rows of the table */
#include "postgres.h"

#include <math.h>

#include "access/amapi.h"
#include "access/genam.h"
#include "access/table.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/appendinfo.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteHandler.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "utils/timestamp.h"

#include "utils/hsearch.h"

#include "agg/plan_id.h"
#include "agg/node_hash.h"
#include "agg/safety.h"
#include "agg/agg.h"
#include "agg/ht/ht.h"
#include "agg/distinct/distinct.h"
#include "agg/plan/ast.h"
#include "agg/unnest/cells_two.h"
#include "agg/plan/int.h"
#include "agg/jsonb_check.h"
#include "agg/plan/join.h"
#include "col/scope/scope.h"
#include "agg/plan/part.h"
#include "agg/plan/qual.h"
#include "agg/plan/rows.h"
#include "agg/plan/unnest.h"
#include "agg/par/pg.h"
#include "agg/join/batch_agg.h"
#include "agg/join/join.h"
#include "agg/join/push.h"
#include "agg/expr/num.h"
#include "agg/argext/argext.h"
#include "agg/argext/sql.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/star/cost.h"
#include "agg/star/run.h"
#include "agg/filter/pg.h"
#include "agg/fuse/keys.h"
#include "agg/gen/gen.h"
#include "agg/order/cut.h"
#include "agg/settings.h"
#include "agg/plan/date_shift.h"
#include "agg/plan/rewrite.h"
#include "agg/scope/route.h"
#include "agg/unnest/exists.h"
#include "agg/unnest/jsonb.h"
#include "agg/join/plan.h"
#include "agg/lateral_plan.h"
#include "agg/dim_keys.h"
#include "agg/datum.h"
#include "agg/open_scan.h"
#include "agg/expr/pg.h"
#include "agg/qual/qual.h"
#include "agg/source_rel.h"
#include "col/am.h"
#include "col/am/preds.h"
#include "agg/plan/preagg_am.h"
#include "col/col.h"
#include "table/dispatch.h"
#include "core/catname.h"
static Plan *sift_agg_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);
SiftAggRel
sift_agg_plan_rel(const AggPlan *p)
{
	return (SiftAggRel) {.relid = p->rel->relid,.reloid = p->relid,.index = p->index,.colrel = p->colrel,.table = p->is_table ? &p->sch : NULL,.ops = p->ops,.notnull = sift_agg_plan_rows_notnull(p),
	.int_casts = p->ops != NULL && p->ops->jsonb != NULL && p->ops->jsonb->int_casts && (p->members || p->ops->jsonb->exact_values)};
}

const CustomPathMethods sift_agg_group_path_methods = {"Sift Aggregate", sift_agg_plan_path, NULL};

typedef struct ScanExprs
{
	uint64		hash;
	List	   *exprs;
} ScanExprs;

static bool
scan_tlist_has(const AggPlan *p, const Expr *e)
{
	const uint64 hash = sift_node_hash((const Node *) e);
	const ScanExprs *entry = p->scan_lookup == NULL ? NULL : hash_search(p->scan_lookup, &hash, HASH_FIND, NULL);

	if (entry != NULL)
		foreach_ptr(Expr, candidate, entry->exprs)
			if (equal(candidate, e))
				return true;
	return false;
}

static void
add_scan_var(AggPlan *p, Expr *e)
{
	const uint64 hash = sift_node_hash((Node *) e);
	bool		found;
	ScanExprs  *entry;
	Expr	   *copy;

	if (scan_tlist_has(p, e))
		return;
	if (p->scan_lookup == NULL)
	{
		HASHCTL ctl = {.keysize = sizeof(uint64), .entrysize = sizeof(ScanExprs), .hcxt = CurrentMemoryContext};

		p->scan_lookup = hash_create("sift scan expressions", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	}
	entry = hash_search(p->scan_lookup, &hash, HASH_ENTER, &found);
	if (!found)
		entry->exprs = NIL;
	copy = copyObject(e);
	entry->exprs = lappend(entry->exprs, copy);
	sift_agg_tlist_add(&p->scan_tlist, copy, NULL, false);
}

/* Room for one more aggregate and function in the spec: the arrays double */
static void
spec_room(AggPlan *p, bool func)
{
	int		   *cap = func ? &p->cap_funcs : &p->cap_aggs;
	const int	n = func ? p->spec.nfuncs : p->spec.naggs;
	if (n < *cap)
		return;
	*cap = Max(*cap * 2, 8);
	if (func)
		SIFT_REGROW(p->spec.func, (Size) *cap * sizeof(SiftAggFunc));
	else
		SIFT_REGROW(p->spec.agg, (Size) *cap * sizeof(SiftAggCall));
}

/* COUNT(DISTINCT (a, b, ..)): the columns of the row, each one the exact set of agg/distinct/distinct.h can hold */
static bool
compile_distinct_row(AggPlan *p, const RowExpr *row, SiftAggCall *g)
{
	int			n = 0;

	if (row->args == NIL || list_length(row->args) > SIFT_AGG_MAX_DCOLS)
		return false;
	foreach_ptr(Expr, e, row->args)
	{
		SiftAggCol  *col = n == 0 ? &g->arg : &g->xcol[n - 1];

		if (!sift_agg_plan_column(p, e, true, col) || !sift_agg_kind_takes(SAGG_COUNT_DISTINCT, col->typid) ||
			!sift_agg_col_order_ok(col->typid, exprCollation((Node *) e), false))
			return false;
		n++;
	}
	g->nxcols = n - 1;
	return true;
}

static bool
in_all_group_sets(const List *sets, int ref)
{
	foreach_ptr(List, set, sets)
		if (!list_member_int(set, ref))
			return false;
	return true;
}

static bool
var_is_map_key(const AggPlan *p, const Var *kv)
{
	const SiftAggExt *x = p->xseed;

	if (kv->varlevelsup != 0 || !bms_is_empty(kv->varnullingrels))
		return false;
	if (kv->varno == p->elem_rel->relid && kv->varattno == 1)
		return true;
	for (int d = 0; d < x->ndims && d < list_length(p->dim_rels); d++)
	{
		const SiftAggXDim *xd = &x->dim[d];
		const RelOptInfo *drel = list_nth(p->dim_rels, d);

		if (xd->mode != SAGG_J_INNER_EQUI || !bms_is_member(kv->varno, drel->relids))
			continue;
		for (int k = 0; k < xd->nkeys; k++)
			if (xd->fsrc[k] == SAGG_SRC_ELEM && xd->fslot[k] == 0 && xd->kx[k] == 0 && xd->kres[k] == 0 &&
				!((xd->null_safe >> k) & 1) && xd->ftype[k] == xd->ktype[k] &&
				xd->kcol[k] == kv->varattno && (xd->kvarno[k] == 0 || xd->kvarno[k] == kv->varno))
				return true;
	}
	return false;
}

/*
 * True when COUNT(DISTINCT x) over a joined scan (or JSONB map unnest) is proven
 * equal to COUNT(*): x is a non-null unique key of the fact row, every joined
 * dimension (including disjoint period windows) is proven non-fan-out, and for a
 * map unnest every grouping set includes the map key with deterministic equality.
 */
static bool
distinct_counts_rows(const AggPlan *p, const Aggref *unfiltered)
{
	const SiftAggExt *x = p->xseed;
	const Expr *arg;
	const Var  *v;

	if (p->series_rel != NULL || p->ext_on_keeps_fact || x == NULL ||
		(x->ndims > 0 && !p->ext_no_fanout) ||
		!sift_agg_distinct_key_of_row(unfiltered, p->rel))
		return false;
	arg = ((const TargetEntry *) linitial(unfiltered->args))->expr;
	while (IsA(arg, RelabelType))
		arg = ((const RelabelType *) arg)->arg;
	v = (const Var *) arg;
	if (!bms_is_empty(v->varnullingrels))
		return false;
	if (!x->unnest && p->elem_rel == NULL)
		return true;
	if (p->elem_rel == NULL || !x->unnest ||
		(x->elem.fn != SAGG_E_EACH && x->elem.fn != SAGG_E_EACH_TEXT))
		return false;
	foreach_node(SortGroupClause, sgc, p->root->processed_groupClause)
	{
		const Expr *e = (const Expr *) get_sortgroupclause_expr(sgc, p->root->parse->targetList);
		const Expr *inner = e;

		while (inner != NULL && IsA(inner, RelabelType))
			inner = ((const RelabelType *) inner)->arg;
		if (inner == NULL || !IsA(inner, Var))
			continue;
		if (var_is_map_key(p, (const Var *) inner) &&
			in_all_group_sets(p->root->parse->groupingSets, (int) sgc->tleSortGroupRef) &&
			OidIsValid(sgc->eqop) && agg_coll_det(exprCollation((const Node *) e)))
			return true;
	}
	return false;
}

static bool
agg_kind_of(const AggPlan *p, const Aggref *unfiltered, SiftAggCall *g)
{
	if (sift_agg_agg_kind_with_constant(unfiltered, g))
		return true;
	if (!sift_agg_agg_kind(unfiltered, &g->kind))
		return false;
	if ((g->kind == SAGG_COUNT || g->kind == SAGG_COUNT_DISTINCT) &&
		(sift_agg_count_counts_rows(p->root, unfiltered) ||
		 (g->kind == SAGG_COUNT_DISTINCT && distinct_counts_rows(p, unfiltered))))
		g->kind = SAGG_COUNT_STAR;
	else if (g->kind == SAGG_COUNT_DISTINCT && p->elem_rel != NULL && !p->ext_on_keeps_fact && sift_agg_distinct_key_of_row(unfiltered, p->rel) &&
			 !sift_agg_mapped_distinct_cells(p) &&
			 sift_agg_kind_takes(SAGG_COUNT_ROWS, sift_base_type(exprType((const Node *) linitial_node(TargetEntry, unfiltered->args)->expr))))
		g->kind = SAGG_COUNT_ROWS;
	return true;
}

/* COUNT(DISTINCT CASE WHEN x IS NOT NULL THEN k END) is identical to COUNT(DISTINCT k) FILTER (WHERE x IS NOT NULL). */
static const Aggref *
distinct_case_as_filter(const Aggref *a)
{
	const CaseExpr *ce;
	const CaseWhen *cw;
	const NullTest *nt;
	Aggref	   *out;

	if (a->aggfilter != NULL || a->aggdistinct == NIL || list_length(a->args) != 1 || a->aggorder != NIL)
		return a;
	ce = (const CaseExpr *) linitial_node(TargetEntry, a->args)->expr;
	if (!IsA(ce, CaseExpr) || ce->arg != NULL || list_length(ce->args) != 1 ||
		(ce->defresult != NULL && (!IsA(ce->defresult, Const) || !((const Const *) ce->defresult)->constisnull)))
		return a;
	cw = linitial_node(CaseWhen, ce->args);
	nt = (const NullTest *) sift_strip_relabel((Node *) cw->expr);
	if (nt == NULL || !IsA(nt, NullTest) || nt->argisrow || nt->nulltesttype != IS_NOT_NULL)
		return a;
	out = copyObject(unconstify(Aggref *, a));
	out->aggfilter = copyObject(cw->expr);
	linitial_node(TargetEntry, out->args)->expr = copyObject(cw->result);
	return out;
}

/* An aggregate the native kernels of the scan fold, not entered in the scan tlist (the caller decides what the node gives it as) */
bool
sift_agg_compile_agg_native(AggPlan *p, Aggref *agg)
{
	const SiftAggCompileSnap snap = sift_agg_compile_snap(p);
	const Aggref *a = distinct_case_as_filter(sift_agg_unnest_filter_as_case(p, agg));
	SiftAggCall	g = {.restype = a->aggtype};
	Aggref		unfiltered = *a;
	Oid			coll;

	unfiltered.aggfilter = NULL;
	if (!sift_agg_placeholder_values(p, (Node *) a->args, (Node **) &unfiltered.args) || !agg_kind_of(p, &unfiltered, &g))
		return false;
	if (a->aggfilter != NULL && !sift_agg_compile_filter(p, a->aggfilter, &g.fclause))
	{
		Aggref	   *folded = sift_agg_filter_fold((Aggref *) a);
		sift_agg_compile_restore(p, &snap);
		return folded != NULL && sift_agg_compile_agg_native(p, folded);
	}
	if (g.kind == SAGG_COUNT_DISTINCT && list_length(unfiltered.args) == 1 && IsA(((TargetEntry *) linitial(unfiltered.args))->expr, RowExpr))
	{
		if (!compile_distinct_row(p, (const RowExpr *) ((TargetEntry *) linitial(unfiltered.args))->expr, &g))
			return sift_agg_compile_fail(p, &snap);
	}
	else if (g.kind != SAGG_COUNT_STAR)
	{
		const bool	two = g.kind == SAGG_ARG_MAX || g.kind == SAGG_ARG_MIN;
		const bool	string_agg = g.kind == SAGG_STRING_AGG;
		Expr	   *arg = list_length(unfiltered.args) > 0 ? sift_agg_plan_json_vars(p, ((TargetEntry *) linitial(unfiltered.args))->expr, true) : NULL;
		foreach_ptr(Var, y, g.kind == SAGG_COUNT ? sift_agg_count_present_vars(p->root, &unfiltered) : NIL)
		{
			arg = (Expr *) y;
			if (sift_agg_read_of(p, arg, true, &g.arg))
				break;
		}
		const bool	score = !two && !string_agg && !sift_agg_kind_distinct(g.kind) && sift_agg_score_col(p, arg, &g.arg);
		const bool	derived_ok = !two && !sift_agg_kind_valued(g.kind) && !(g.fclause != 0 && sift_agg_ext_piped(p->xseed) && (p->root != NULL ? agg_planned_expr_may_raise(p->root, (Node *) arg) : agg_node_may_raise((Node *) arg)));
		const bool	prev_filter_case = p->in_filter_case;
		bool		arg_ok;

		p->in_filter_case = (a != agg);
		arg_ok = list_length(unfiltered.args) == (two || string_agg ? 2 : 1) &&
			(score || ((sift_agg_read_of(p, arg, !two, &g.arg) || sift_agg_read_numeric_path(p, arg, &g.arg) ||
			  (derived_ok && (sift_agg_derived_col(p, arg, false, &g.arg) || sift_agg_pg_derived_col(p, arg, false, &g.arg)))) && sift_agg_kind_takes_col(&g, p->check_path_avg))) &&
			!(sift_agg_col_class(&g.arg) == SAGG_C_DATUM && !(g.kind == SAGG_COUNT_DISTINCT && sift_dkey_datum_type(g.arg.typid)));
		p->in_filter_case = prev_filter_case;
		if (!arg_ok)
			return sift_agg_compile_fail(p, &snap);
		if (sift_agg_class(g.arg.typid) == SAGG_C_NONE)
			g.arg.scale = SIFT_AGG_SCALE_DATUM;
		if (g.arg.derive > 0 && p->spec.derive[g.arg.derive - 1].kind == SVD_PG_EXPR && g.kind >= SAGG_STDDEV_POP && g.kind <= SAGG_VAR_SAMP)
			return sift_agg_compile_fail(p, &snap);
		if (g.arg.derive > 0 && p->spec.derive[g.arg.derive - 1].kind == SVD_NUM_EXPR && g.kind != SAGG_SUM && g.kind != SAGG_AVG && g.kind != SAGG_COUNT)
			return sift_agg_compile_fail(p, &snap);
		if (two && (!sift_agg_plan_column(p, ((TargetEntry *) lsecond(unfiltered.args))->expr, false, &g.arg2) || !sift_agg_arg_cmp_type(g.arg2.typid)))
			return sift_agg_compile_fail(p, &snap);
		coll = exprCollation((Node *) ((TargetEntry *) linitial(unfiltered.args))->expr);
		if (!string_agg && !sift_agg_col_order_ok(g.arg.typid, coll, g.kind == SAGG_MIN || g.kind == SAGG_MAX))
			return sift_agg_compile_fail(p, &snap);
	}
	spec_room(p, false);
	p->spec.agg[p->spec.naggs++] = g;
	return true;
}

/* any other aggregate, and the ones whose arguments or collation the kernels do not take: PostgreSQL's own functions over the values the scan decodes (agg/gen/gen.h); the arguments are
 * evaluated over the columns of the scan, where a placeholder is the expression it holds */
static bool
compile_agg_gen(AggPlan *p, Aggref *a)
{
	SiftAggCall	g;
	Aggref		unfiltered = *a;
	Aggref	   *ref;

	unfiltered.aggfilter = NULL;
	if ((sift_agg_ext_piped(p->xseed) && sift_agg_gen_raises(list_make1(a)) &&
		 (p->derive_raises || (p->xseed->jexpr != NIL && agg_planned_virtual_expr_may_raise(p->root, (Node *) p->xseed->jexpr)) ||
		  sift_agg_gen_raises(p->spec.gen_written))) ||
		!sift_agg_placeholder_values(p, (Node *) a->args, (Node **) &unfiltered.args) ||
		!sift_agg_placeholder_values(p, (Node *) a->aggdirectargs, (Node **) &unfiltered.aggdirectargs) || (ref = sift_agg_gen_compile(p, &unfiltered, &g)) == NULL || (a->aggfilter != NULL && !sift_agg_compile_filter(p, a->aggfilter, &g.fclause)))
		return false;
	p->spec.genref = lappend(p->spec.genref, ref);
	p->spec.gen_written = lappend(p->spec.gen_written, a);
	spec_room(p, false);
	p->spec.agg[p->spec.naggs++] = g;
	return true;
}

static bool
compile_agg(AggPlan *p, Aggref *a)
{
	Aggref	   *norm = sift_vn_bind_agg(a, p->root != NULL && p->root->parse->groupClause != NIL && p->root->parse->groupingSets == NIL), *cand[2] = {norm != NULL ? norm : a, norm != NULL ? a : sift_vn_filter_to_case(a)};

	for (int i = 0; i < 2 && cand[i] != NULL; i++)
		if (sift_agg_compile_agg_native(p, cand[i]))
			return true;
	return compile_agg_gen(p, a);
}

static int
key_index_of(const AggPlan *p, Index ref)
{
	int			i = 0;

	foreach_node(SortGroupClause, sgc, p->root->processed_groupClause)
	{
		if (sgc->tleSortGroupRef == ref)
			return p->key_bit[i];
		i++;
	}
	return -1;
}

static bool
compile_grouping(AggPlan *p, GroupingFunc *gf)
{
	SiftAggFunc	f = {.nargs = list_length(gf->refs)};
	int			i = 0;

	if (f.nargs > SIFT_AGG_MAX_KEYS || gf->agglevelsup != 0)
		return false;
	foreach_int(ref, gf->refs)
	{
		if ((f.key[i] = key_index_of(p, ref)) < 0)
			return false;
		i++;
	}
	spec_room(p, true);
	p->spec.func[p->spec.nfuncs] = f;
	spec_room(p, false);
	p->spec.agg[p->spec.naggs++] = (SiftAggCall) {.kind = SAGG_GROUPING,.arg = {.attno = p->spec.nfuncs++},.restype = INT4OID};
	return true;
}

static bool
compile_aggs(AggPlan *p, Node *e, int order)
{
	p->jexpr_order = order;
	foreach_ptr(Node, n, pull_var_clause(e, PVC_INCLUDE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS))
	{
		if (!IsA(n, Aggref) && !IsA(n, GroupingFunc))
			continue;
		if (IsA(n, Aggref))
			n = (Node *) sift_agg_cut_find(p->cuts, (Aggref *) n);
		if (scan_tlist_has(p, (Expr *) n))
		{
			if (IsA(n, GroupingFunc) && !sift_agg_const_grouping_ok(p, (const GroupingFunc *) n))
				return agg_refused_at(p, AGG_REFUSE_KEY, n);
			continue;
		}
		if (IsA(n, Aggref) ? !compile_agg(p, (Aggref *) n) : !compile_grouping(p, (GroupingFunc *) n))
			return agg_refused_at(p, IsA(n, Aggref) ? AGG_REFUSE_AGGREGATE : AGG_REFUSE_KEY, n);
		add_scan_var(p, (Expr *) n);
	}
	return true;
}

static bool
compile_sets(AggPlan *p)
{
	p->spec.set_mask = palloc(Max(list_length(p->root->parse->groupingSets), 1) * sizeof(uint32));
	foreach_ptr(List, set, p->root->parse->groupingSets)
	{
		uint32		mask = 0;

		foreach_int(ref, set)
		{
			const int	k = key_index_of(p, ref);

			if (k < 0)
				return agg_refused_at(p, AGG_REFUSE_KEY, NULL);
			mask |= ((uint32) 1) << k;
		}
		p->spec.set_mask[p->spec.nsets++] = mask;
	}
	return true;
}

/* a key of date_bin(stride, column, origin) over a timestamp or timestamptz column with a constant stride and origin: k is the column, p->spec.bin the binning, or the error PostgreSQL raises for a finite source */
static bool
compile_bin(AggPlan *p, Expr *e, SiftAggCol *k)
{
	const FuncExpr *f = (const FuncExpr *) e;
	SiftDateBinShape shape = {0};
	SiftDateBin bin;
	SiftShapeVerdict verdict;
	const Const *stride,
			   *origin;
	const SiftAggResolver rs = {sift_agg_resolve_column, p};
	const char *fn;
	int64		trunc_us;
	bool		date_source;

	if (sift_agg_date_trunc_bin(&rs, e, k, &trunc_us, &date_source))
	{
		p->spec.bin[p->spec.nbins++] = (SiftAggBin) {.key = p->spec.nkeys,.stride_us = trunc_us,.date_source = date_source,
			.out_date = exprType((const Node *) e) == DATEOID};
		return true;
	}
	if (!IsA(e, FuncExpr) || get_func_namespace(f->funcid) != PG_CATALOG_NAMESPACE)
		return false;
	fn = sift_func_name(f->funcid);
	if (list_length(f->args) != 3 || strcmp(fn, "date_bin") != 0)
		return false;
	stride = linitial(f->args);
	origin = lthird(f->args);
	shape.stride_const = IsA(stride, Const);
	shape.origin_const = IsA(origin, Const);
	if (shape.stride_const && shape.origin_const)
	{
		const Interval *iv = DatumGetIntervalP(stride->constvalue);

		shape.stride_null = stride->constisnull;
		shape.origin_null = origin->constisnull;
		if (!shape.stride_null)
			shape.stride = (SiftInterval16) {.time = iv->time,.day = iv->day,.month = iv->month};
		shape.origin = origin->constisnull ? 0 : DatumGetInt64(origin->constvalue);
		shape.source_ok = sift_agg_plan_column(p, lsecond(f->args), false, k) && (k->typid == TIMESTAMPOID || k->typid == TIMESTAMPTZOID) && origin->consttype == k->typid;
	}
	verdict = sift_shape_datebin(&shape, &bin);
	if (verdict != SSV_OK && verdict != SSV_DATEBIN_MONTHS && verdict != SSV_DATEBIN_STRIDE && verdict != SSV_DATEBIN_ORIGIN)
		return false;
	p->spec.bin[p->spec.nbins++] = (SiftAggBin) {.key = p->spec.nkeys,.stride_us = bin.stride_us,.origin = bin.origin,.status = bin.stride_status};
	return true;
}

/* a key that is the first key plus a constant: a function of it, made by the projection of the plan; the first key must then stay in range (SiftAggSpec.affine) */
static bool
affine_key(AggPlan *p, Expr *e)
{
	int64		delta;
	Oid			type;
	const Var  *v = sift_agg_affine_of(e, &delta, &type);
	SiftAggCol	base;

	if (v == NULL || p->spec.nkeys == 0 || p->root->parse->groupingSets != NIL || !sift_agg_plan_column(p, (Expr *) v, false, &base) || base.attno != p->spec.key[0].attno ||
		p->spec.key[0].derive != 0 || p->spec.key[0].typid != type)
		return false;
	if (!p->spec.affine)
	{
		p->spec.affine = true;
		p->spec.aff_type = type;
		p->spec.aff_lo = type == INT4OID ? PG_INT32_MIN : PG_INT64_MIN;
		p->spec.aff_hi = type == INT4OID ? PG_INT32_MAX : PG_INT64_MAX;
	}
	sift_agg_affine_range(type, delta, &p->spec.aff_lo, &p->spec.aff_hi);
	return true;
}

/* the value of e: a COLLATE (which the planner makes a relabel to the same type) changes how a text compares, not its bytes, and the key keeps the collation of e */
static Expr *
uncollated(Expr *e)
{
	while (IsA(e, RelabelType) && ((RelabelType *) e)->resulttype == exprType((Node *) ((RelabelType *) e)->arg) &&
		   ((RelabelType *) e)->resulttypmod == exprTypmod((Node *) ((RelabelType *) e)->arg))
		e = ((RelabelType *) e)->arg;
	return e;
}

/* a key: a column, a binned or derived column, or what the executor computes from columns; the table groups the types it has no bytes of by their values (agg/datum.h) */
static bool
key_of(AggPlan *p, Expr *source, SiftAggCol *k)
{
	Expr	   *value = uncollated(source);
	Expr	   *e = sift_agg_plan_json_vars(p, value, true);
	const Oid	typid = sift_base_type(exprType((Node *) e));
	const SiftAggRel rel = sift_agg_plan_rel(p);

	if (sift_agg_score_col(p, e, k))
		return true;
	if ((p->xseed == NULL && sift_agg_json_group(&rel, e, k)) || sift_agg_read_of(p, e, false, k) || compile_bin(p, e, k) || sift_agg_derived_col(p, e, true, k) || sift_agg_pg_derived_col(p, e, true, k) ||
		(typid == NUMERICOID && sift_agg_plan_column(p, e, true, k)))
	{
		k->collid = exprCollation((Node *) (value != source ? source : e));
		return true;
	}
	return false;
}

/* a key of the groups: a datum, or a text under a collation that holds some different bytes equal, groups by the equality of its type and collation (sift_agg_key_generic); any other text by its bytes */
static bool
compile_key(AggPlan *p, Expr *source, SiftAggCol *k)
{
	return key_of(p, source, k) && (sift_agg_col_class(k) != SAGG_C_DATUM || sift_genkey_supported(sift_base_type(k->typid)));
}

bool
sift_agg_compile_sort_key(AggPlan *p, Expr *e, SiftAggCol *k) { return key_of(p, e, k); }

static bool
compile_keys(AggPlan *p, List *group_exprs)
{
	const bool	sets = p->root->parse->groupingSets != NIL;
	int			nconst;

	p->spec.key = palloc(Max(list_length(group_exprs) * 2, 1) * sizeof(SiftAggCol));
	p->key_bit = palloc(Max(list_length(group_exprs), 1) * sizeof(int));
	foreach_ptr(Expr, out, group_exprs)
	{
		SiftAggCol  *k = &p->spec.key[p->spec.nkeys];
		int		   *bit = &p->key_bit[foreach_current_index(out)];
		Expr	   *e = out;
		bool		ok;

		*bit = -1;
		if ((IsA(e, Const) && !((Const *) e)->constisnull && !sets) || affine_key(p, e) ||
			(!sets && sift_agg_place_date_shift_key(p, out, group_exprs, scan_tlist_has, add_scan_var)))
			continue;
		p->jexpr_order = sift_agg_group_key_resno(p->root, foreach_current_index(out));
		ok = sift_agg_placeholder_key(p, (Node *) e, (Node **) &e, &p->unmatched_null) &&
			((IsA(e, Const) && sets) || (p->spec.nkeys < SIFT_AGG_MAX_KEYS && compile_key(p, e, k)));
		p->unmatched_null = false;
		if (!ok)
			return agg_refused_at(p, AGG_REFUSE_KEY, (Node *) e);
		*bit = IsA(e, Const) && sets ? -2 : p->spec.nkeys++;
		if (*bit >= 0)
			add_scan_var(p, out);
	}
	nconst = sift_agg_const_keys_number(p, list_length(group_exprs));
	p->spec.constant_groups = p->spec.nkeys == 0 && p->root->parse->groupClause != NIL && !sets;
	if (p->spec.nkeys + nconst <= SIFT_AGG_MAX_KEYS && (p->spec.nkeys > 0 || p->spec.constant_groups || group_exprs == NIL || nconst > 0))
		return true;
	return agg_refused_at(p, AGG_REFUSE_KEY, NULL);
}

bool
sift_agg_index_owned(const IndexOptInfo *ix)
{
	return !ix->hypothetical && sift_store_ops_may_own(ix->relam, false) && sift_agg_rel_owned(ix->indexoid, false) && !sift_scope_journal_managed(ix->indexoid);
}

bool
sift_agg_index_usable(const IndexOptInfo *ix)
{
	return agg_index_complete(ix) && sift_agg_index_owned(ix);
}

/* does e read what the scan does not give: a column, an aggregate or a GROUPING() that is not an entry of the scan tlist, taking a part of e that is an entry (a key that is an expression) whole */
static bool
reads_outside_scan_tlist(Node *e, void *context)
{
	const AggPlan *p = context;

	if (e == NULL)
		return false;
	if (scan_tlist_has(p, (const Expr *) e))
		return false;
	if (IsA(e, PlaceHolderVar))
		return reads_outside_scan_tlist((Node *) ((PlaceHolderVar *) e)->phexpr, context);
	if (IsA(e, Var) || IsA(e, Aggref) || IsA(e, GroupingFunc))
		return true;
	return expression_tree_walker(e, reads_outside_scan_tlist, context);
}

/* every output (an expression of exprs, then the HAVING) reads only what the scan gives */
static bool
reads_only_scan_tlist(AggPlan *p, List *exprs, Node *having)
{
	foreach_ptr(Node, e, exprs)
		if (reads_outside_scan_tlist(e, p))
			return agg_refused_at(p, AGG_REFUSE_KEY, e);
	if (having != NULL && reads_outside_scan_tlist(having, p))
		return agg_refused_at(p, AGG_REFUSE_KEY, having);
	return true;
}

/* the node returns the expressions of its target as written: a Gather above it finds each of its outputs by equal() */
bool
sift_agg_outputs_as_written(const AggPlan *p, const Node *having)
{
	const PathTarget *target = p->out->reltarget;
	return sift_agg_const_keys_as_written(p) && equal(sift_vn_rewrite_target_opts(target, !p->no_null_rewrite), target->exprs) &&
		(p->no_null_rewrite || having == NULL || equal(sift_vn_rewrite_aggs_opts((Node *) having, true), sift_vn_rewrite_aggs_opts((Node *) having, false)));
}

bool
sift_agg_compile_head(AggPlan *p, GroupPathExtraData *extra, List *group_exprs)
{
	const int	tlen = list_length(p->root->parse->targetList);
	List	   *exprs = sift_vn_rewrite_target_opts(p->out->reltarget, !p->no_null_rewrite), *consts = NIL;
	Node	   *having = sift_vn_rewrite_aggs_opts(extra != NULL ? extra->havingQual : NULL, !p->no_null_rewrite);

	p->spec = (SiftAggSpec) {.relid = p->relid,.is_table = p->is_table,.ext = sift_agg_spec_ext(p),.jmembers = p->spec.jmembers};
	p->freg = sift_freg_create(CurrentMemoryContext);
	p->cap_aggs = p->cap_funcs = 0;
	p->scan_tlist = p->gen_vars = p->text_quals = p->text_queries = NIL;
	p->scan_lookup = NULL;
	p->text = NULL;
	p->why = AGG_REFUSE_NONE; p->why_at = NULL;
	p->jexpr_order = p->jexpr_last_order = 0;
	p->jexpr_unordered = false;
	p->cuts = sift_agg_slice_cuts((Node *) exprs, having);
	return compile_keys(p, group_exprs) && compile_sets(p) && sift_agg_const_key_groupings(p, &consts) &&
		compile_aggs(p, (Node *) consts, 0) && compile_aggs(p, (Node *) exprs, tlen + 1) && (having == NULL || compile_aggs(p, having, tlen + 2)) &&
		reads_only_scan_tlist(p, exprs, having) && (!(p->spec.ext != NULL && p->spec.ext->jexpr_row && p->jexpr_unordered) || agg_refused_at(p, AGG_REFUSE_KEY, NULL));
}

static bool
compile_on(AggPlan *p, GroupPathExtraData *extra, List *group_exprs)
{
	p->why = AGG_REFUSE_NONE; p->why_at = NULL;
	if (!sift_agg_index_complete(p))
		return agg_refused_at(p, AGG_REFUSE_NO_SOURCE, NULL);
	if (!sift_agg_compile_head(p, extra, group_exprs))
		return agg_refused_at(p, AGG_REFUSE_OTHER, NULL);
	p->spec.exact_numeric_paths = sift_agg_fact_numeric_paths(p);
	p->numeric_fallback = p->spec.exact_numeric_paths != NIL ? sift_agg_postgres_join_path(p) : NULL;
	if (p->numeric_fallback == NULL)
		p->spec.exact_numeric_paths = NIL;
	if (!sift_agg_compile_quals(p))
		return agg_refused_at(p, AGG_REFUSE_WHERE, NULL);
	if (sift_agg_json_type_clash(&p->spec))
		return agg_refused_at(p, AGG_REFUSE_JSONB, NULL);
	if (!sift_agg_json_cast_order_ok(p))
		return agg_refused_at(p, AGG_REFUSE_JSON_ORDER, NULL);
	return true;
}

bool
sift_agg_compile_on(AggPlan *p, GroupPathExtraData *extra, List *group_exprs)
{
	const bool	ok = compile_on(p, extra, group_exprs);

	if (!ok)
		sift_agg_single_refused(p);
	return ok;
}

/* what the format of the relation does not serve of the spec (NULL: it serves all): with a zone-pruned scan, the capabilities the spec reads; without one, the batches of open() */
static const char *
format_lacks(const AggPlan *p)
{
	const SiftStoreOps *ops = p->ops;
	const SiftAggSpec *s = &p->spec;

	if (ops == NULL)
		return "the index holds nothing this library reads";
	if (ops->zone == NULL)
		return sift_agg_open_scan_ok(s) ? NULL : "the format reads whole batches: no condition, computed column, FILTER or generic aggregate";
	if (ops->zone->batch_cols != 0 && !sift_agg_spec_batch_fits(s, ops->zone->batch_cols))
		return "more columns than a batch of the format holds";
	if (p->is_table && OidIsValid(s->text_indexoid) && !ops->zone->table_text)
		return "a text search of a sift_table";
	if (p->is_table && sift_agg_ext_piped(s->ext) && !ops->zone->table_star)
		return "a dimension joined to a sift_table";
	if (s->rows && (ops->order == NULL || ops->order->scan_rows == NULL))
		return "the rows of an ORDER BY .. LIMIT";
	if (s->ext != NULL && s->ext->unnest && ops->jsonb == NULL)
		return "an unnest of a jsonb array";
	if (s->par_strategy != 0 && (s->ext != NULL && s->ext->unnest ? ops->jsonb->unnest_par : ops->par) == NULL)
		return "a parallel scan";
	return NULL;
}
void
sift_agg_add_join_path(AggPlan *p, List *group_exprs, List *having, List *child_paths, Cost extra_startup, Cost extra_total, double pg_rows)
{
	CustomPath *cp;
	Cost		serial_total, passes_extra, spill;
	double		passes = 1, need, agg_rows, held;
	p->spec.lock_k = child_paths == NIL && p->spec.ext == NULL && p->spec.nparts == 0 ? sift_agg_limit_of(p->root->parse) : 0;
	const double floor_groups = sift_agg_unnest_floor_groups(p, pg_rows),
				input_rows = p->xseed != NULL && p->xseed->elem.semi ? pg_rows : sift_agg_unnest_rows(p, pg_rows),
				groups = p->spec.nkeys == 0 ? Max(p->spec.nsets, 1) : floor_groups > 0 ? floor_groups * Max(p->spec.nsets, 1) :
		sift_agg_sets_groups(p, group_exprs, input_rows, true);
	const char *lack = format_lacks(p);
	const Bitmapset *num_paths = sift_agg_numeric_paths(&p->spec);
	const int	path_avgs = sift_agg_spec_path_avgs(&p->spec);
	const bool	postgres = path_avgs > 0 || num_paths != NULL;
	Path	   *pg_path;
	if (lack != NULL)
		return sift_agg_arm_refused_rows(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_FORMAT, lack, p->rel->tuples);
	if (postgres && (p->spec.nparts != 0 || p->text != NULL))
		return;
	held = Min(groups, sift_agg_sets_groups(p, group_exprs, input_rows, false));
	if (!sift_agg_gen_fits(&p->spec, held))
	{
		sift_agg_arm_refused_rows(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_AGGREGATE, "the states of a generic aggregate for the groups pass the hash memory limit", p->rel->tuples);
		return;
	}
	if (p->text != NULL && sift_agg_search_key_first(p->root, p->rel, p->rel->tuples * sift_agg_quals_sel(p->root, p->text_quals, p->rel->relid)))
	{
		sift_agg_refuse("search", AGG_REFUSE_COST, "a scan of a btree on the other conditions reads fewer rows than the scan walks postings", 0, -1);
		return;
	}
	pg_path = p->numeric_fallback != NULL ? p->numeric_fallback : postgres ?
		sift_agg_postgres_path(p->root, p->pg_input ? p->pg_input : p->rel, p->out, p->out->reltarget, having, groups) : NULL;
	if (postgres && pg_path == NULL)
		return;
	cp = (CustomPath *) sift_agg_make_path(p->out, &sift_agg_group_path_methods, 0, 0,
		sift_agg_reported_groups(p, group_exprs, groups) * (having == NIL ? 1.0 : sift_agg_quals_sel(p->root, having, 0)),
		NIL, NIL, pg_path != NULL ? (child_paths != NIL ? list_concat_copy(child_paths, list_make1(pg_path)) : list_make1(pg_path)) : child_paths);
	sift_agg_scope_route_attach(p);
	agg_rows = input_rows;
	sift_agg_plan_scan_cost(p, groups, &cp->path.startup_cost, &cp->path.total_cost);
	double		preagg_scale = 1.0;

	agg_rows = sift_agg_price_preagg(p->root, p->rel, p->relid, &p->spec, p->scan, groups, agg_rows, &cp->path, &preagg_scale);
	if (OidIsValid(p->spec.derived_preagg) && p->elem_rel != NULL)
		extra_total *= preagg_scale;
	if (p->elem_rel != NULL && !sift_agg_force && sift_agg_unnest_native_wins(p, cp->path.startup_cost))
		return;
	cp->path.total_cost += sift_agg_aggs_row_cost(p->root, &p->spec) * agg_rows;
	if (p->spec.derived_list_uncovered_share < 1.0 && p->spec.topk == 0 && p->dead_dim_idx >= 0 &&
		sift_agg_two_dim_deferred(&p->spec, p->is_table ? 1 : (p->rel->reloptkind == RELOPT_BASEREL ? 1 : 0)) == p->dead_dim_idx)
	{
		const double skip = 1.0 - p->spec.derived_list_uncovered_share;

		extra_startup = Max(0.0, extra_startup - p->dead_dim_startup * skip);
		extra_total = Max(0.0, extra_total - p->dead_dim_total * skip);
	}
	passes_extra = sift_agg_star_pass_cost(p->spec.ext, child_paths, cp->path.total_cost, &passes);
	if (passes_extra < 0)
		return;
	spill = sift_agg_group_spill_cost(&p->spec, held, agg_rows, &need);
	cp->path.startup_cost += extra_startup + passes_extra + spill;
	cp->path.total_cost += extra_total + passes_extra + spill;
	p->spec.groups_est = (uint32) Min(groups, (double) INT_MAX);
	serial_total = sift_agg_forced(cp->path.total_cost);
	sift_agg_threads_price(p->root, p->rel, &p->spec, p->scan, groups, sift_agg_open_cost(p->root, p->rel, &p->spec, p->relid, p->is_table) + extra_startup + passes_extra + spill, &cp->path);
	p->spec.serial_because = (num_paths != NULL || (p->spec.ext != NULL && path_avgs > 0)) ? NULL :
		sift_agg_par_add_path(p->root, p->rel, p->out, &p->spec, p->scan, &sift_agg_group_path_methods, p->scan_tlist, having, groups, serial_total, sift_agg_forced(extra_startup), child_paths, passes,
							  sift_agg_outputs_as_written(p, (const Node *) having));
	if (p->par_only) return;
	const bool	par_added = !postgres && max_parallel_workers_per_gather > 0 && p->spec.serial_because == NULL;

	/* The serial path can run under an enclosing parallel plan when it has no Gather alternative of its own. */
	cp->path.parallel_safe = !postgres && !par_added && p->root->parent_root != NULL &&
		sift_agg_join_parallel_safe(p->root, p->rel, p->out, &p->spec, having, child_paths);
	p->spec.date_range_raises = false;
	p->spec.fuse_paths_flags = 0;
	p->spec.may_raise = !sift_agg_fuse_plan_ok(p->root, &p->spec, &p->spec.date_range_raises);
	cp->custom_private = list_make3(sift_agg_spec_pack(&p->spec), p->scan_tlist, having);
	p->spec.serial_because = NULL; p->spec.lock_k = 0;
	p->spec.derived_preagg = InvalidOid;
	p->spec.derived_preagg_cube1 = 0;
	p->spec.derived_list_preagg = InvalidOid; p->spec.derived_list_uncovered_share = 0.0; p->spec.derived_list_veto = NIL;
	p->spec.derived_quals_implied = false;
	sift_agg_arm_priced_spill(SIFT_AGG_ARM_SINGLE, p->rel->tuples, cp->path.total_cost, sift_agg_normal_cost(p->out, -1), spill, spill > 0 && sift_agg_arms_noted() ? psprintf("%.0f groups need %.0f kB, a hash aggregate gets %zu kB", held, need / 1024, get_hash_memory_limit() / 1024) : NULL);
	sift_agg_arm_plan_note(SIFT_AGG_ARM_SINGLE, p, cp->path.total_cost, input_rows);
	sift_agg_force_price(&cp->path);
	add_path(p->out, &cp->path);
}

void
sift_agg_add_group_path(AggPlan *p, RelOptInfo *output_rel, List *group_exprs, List *having)
{ p->out = output_rel; sift_agg_add_join_path(p, group_exprs, having, NIL, 0, 0, p->rel->rows); }

const CustomPathMethods *
sift_agg_group_methods(void) { return &sift_agg_group_path_methods; }
/* The paths of the one relation of input_rel: its table, or each index of it that holds what the statement reads; extra is NULL below the grouping stage (SELECT DISTINCT) */
void
sift_agg_scan_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs)
{
	int			nsrc;
	SiftAggRelSource *src = sift_agg_rel_sources_alloc(root, input_rel, &nsrc);

	if (nsrc == 0)
		sift_agg_refuse(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_NO_SOURCE, NULL, 0, -1);
	else if (extra != NULL && root->numOrderedAggs > 0)
		sift_agg_price_distinct_sorts(root, output_rel);
	for (int i = 0; i < nsrc; i++)
		sift_agg_source_group_path(root, input_rel, output_rel, &src[i], extra, group_exprs);
}

/* A partitionwise aggregate plans each partition under the root of the parent: the expressions of the statement name the parent, and those of a partition its own columns */
static Node *
in_terms_of(PlannerInfo *root, RelOptInfo *rel, Node *e)
{
	if (rel->reloptkind != RELOPT_OTHER_MEMBER_REL)
		return e;
	return adjust_appendrel_attrs_multilevel(root, e, rel, find_base_rel(root, bms_singleton_member(rel->top_parent_relids)));
}
static void
group_agg_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	List	   *group_exprs = NIL;

	sift_agg_note_normal(output_rel);
	if (IS_DUMMY_REL(input_rel))
	{
		sift_agg_arm_refused_rows(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_COST, "PostgreSQL proved the input holds no row", input_rel->tuples);
		return;
	}
	if (input_rel->reloptkind == RELOPT_JOINREL)
	{
		if (!sift_agg_rels_have_index(root, input_rel->relids))
			return;
		group_exprs = sift_agg_group_exprs_of(root);
		for (int i = 0; i < sift_store_ops_count(); i++)
			if (sift_store_ops_at(i)->scope != NULL)
				sift_store_ops_at(i)->scope->upper_paths(root, input_rel, output_rel, extra);
		sift_agg_lookup_paths(root, input_rel, output_rel, (GroupPathExtraData *) extra, group_exprs);
		sift_agg_unnest_upper_paths(root, input_rel, output_rel, extra);
		sift_agg_join_push_paths(root, input_rel, output_rel, extra);
		return;
	}
	if (!sift_agg_plan_shape(root, input_rel, output_rel))
		return;
	foreach_ptr(Node, e, sift_agg_group_exprs_of(root))
		group_exprs = lappend(group_exprs, in_terms_of(root, input_rel, e));
	if (input_rel->part_scheme != NULL && planner_rt_fetch(input_rel->relid, root)->inh)
	{
		sift_agg_partition_paths(root, input_rel, output_rel, (GroupPathExtraData *) extra, group_exprs);
		return;
	}
	sift_agg_unnest_exists_paths(root, input_rel, output_rel, (GroupPathExtraData *) extra, group_exprs);
	sift_agg_lookup_paths(root, input_rel, output_rel, (GroupPathExtraData *) extra, group_exprs);
	sift_agg_scan_paths(root, input_rel, output_rel, (GroupPathExtraData *) extra, group_exprs);
}

void
sift_agg_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	if (stage == UPPERREL_DISTINCT)
	{
		sift_agg_distinct_paths(root, input_rel, output_rel);
		return;
	}
	if (stage == UPPERREL_ORDERED)
	{
		if (sift_enable_agg)
		{
			sift_agg_topk_paths(root, input_rel, output_rel);
			sift_agg_add_rows_paths(root, input_rel, output_rel);
		}
		for (int i = 0; i < sift_store_ops_count(); i++)
			if (sift_store_ops_at(i)->scope != NULL && sift_store_ops_at(i)->scope->topk_paths != NULL)
				sift_store_ops_at(i)->scope->topk_paths(root, input_rel, output_rel);
		return;
	}
	if (stage != UPPERREL_GROUP_AGG)
		return;
	group_agg_paths(root, input_rel, output_rel, extra);
	sift_agg_order_paths(root, output_rel);
}

bool
sift_agg_compile_fact_source(AggPlan *p, GroupPathExtraData *extra, Relation rel)
{
	List	   *groups = sift_agg_group_exprs_of(p->root);

	if (p->index != NULL)
		sift_agg_plan_index(p, rel);
	else if (!sift_agg_plan_table(p, p->relid))
		return false;
	if (sift_agg_compile_on(p, extra, groups))
		return true;
	if (p->why != AGG_REFUSE_WHERE)
		return false;
	p->batch_ok = true;
	return sift_agg_compile_on(p, extra, groups);
}

bool
sift_agg_compile_fact(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *out, IndexOptInfo *ix, GroupPathExtraData *extra, SiftAggSpec *spec, List **scan_tlist)
{
	const Oid	relid = ix != NULL ? ix->indexoid : planner_rt_fetch(fact->relid, root)->relid;
	AggPlan		p = {.root = root,.rel = fact,.out = out,.relid = relid,.index = ix};
	Relation	rel = sift_agg_source_open(relid, ix == NULL, AccessShareLock, NULL);
	const bool	ok = sift_agg_compile_fact_source(&p, extra, rel);

	sift_agg_source_close(rel, ix == NULL, NoLock);
	*spec = p.spec;
	*scan_tlist = p.scan_tlist;
	return ok;
}

static Plan *
sift_agg_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	SiftAggSpec *spec = sift_agg_spec_unpack(linitial(best->custom_private), NULL);

	sift_agg_arm_used(root->query_level, spec->rows ? SIFT_AGG_ARM_TOPN : SIFT_AGG_ARM_SINGLE);
	cs->scan.plan.targetlist = sift_vn_rewrite_tlist_opts(tlist, !best->path.parallel_aware);
	if (spec->rows)
		cs->scan.plan.targetlist = (List *) sift_agg_rows_window_aggs((Node *) cs->scan.plan.targetlist);
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->scan.plan.parallel_safe = best->path.parallel_safe;
	sift_agg_spec_collect_params(spec, &cs->custom_exprs);
	cs->custom_scan_tlist = lsecond(best->custom_private);
	cs->custom_private = linitial(best->custom_private);
	cs->custom_plans = custom_plans;
	if (!spec->may_raise && (spec->fuse_paths_flags & SIFT_FUSE_PATHS_DONE) == 0)
	{
		sift_agg_fuse_plan_paths(spec);
		cs->custom_private = sift_agg_spec_pack(spec);
	}
	if (spec->ext != NULL)
	{
		List	   *dims = list_copy_head(best->custom_paths, spec->ext->ndims);

		sift_agg_exists_adopt_inits(root, spec->ext);
		sift_agg_dim_keys_plan(root, dims);
		sift_agg_ext_resolve(spec->ext, custom_plans);
		sift_agg_lateral_adopt(root, dims, custom_plans);
		sift_agg_dim_keys_filter(root, spec->relid, spec->ext, custom_plans);
		cs->custom_private = sift_agg_spec_pack(spec);
	}
	cs->methods = spec->rows ? &sift_agg_ordered_plan_methods : &sift_agg_plan_methods;
	cs->scan.plan.qual = (List *) sift_vn_rewrite_aggs_opts((Node *) lthird(best->custom_private), !best->path.parallel_aware);
	cs->scan.plan.targetlist = sift_agg_const_keys_output(root, cs->scan.plan.targetlist, cs->custom_scan_tlist, &cs->scan.plan.qual);
	root->glob->relationOids = lappend_oid(root->glob->relationOids, spec->relid);
	if (OidIsValid(spec->text_indexoid))
		root->glob->relationOids = lappend_oid(root->glob->relationOids, spec->text_indexoid);
	if (spec->route != NULL && OidIsValid(spec->route->summary_oid))
		root->glob->relationOids = lappend_oid(root->glob->relationOids, spec->route->summary_oid);
	for (int k = 0; k < spec->nparts; k++)
		root->glob->relationOids = lappend_oid(root->glob->relationOids, spec->part_index[k]);
	sift_agg_spec_free(spec);
	return &cs->scan.plan;
}
