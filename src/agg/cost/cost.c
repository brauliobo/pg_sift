/*
 * agg/cost/cost.c - the price of a Sift Aggregate scan (agg/cost/cost.h).
 */
#include "postgres.h"

#include <math.h>

#include "access/nbtree.h"
#include "access/stratnum.h"
#include "access/sysattr.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_index.h"
#include "catalog/pg_statistic.h"
#include "catalog/pg_type_d.h"
#include "nodes/bitmapset.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/plancat.h"
#include "utils/lsyscache.h"
#include "utils/syscache.h"

#include "agg/cost/model.h"
#include "agg/cost/cost.h"
#include "agg/ext.h"
#include "agg/safety.h"
#include "agg/scope/route.h"
#include "agg/stats.h"
#include "core/sift.h"
#include "core/store/ops.h"

static void
add_col(Bitmapset **cols, SiftAggCol c)
{
	if (c.attno > 0)
		*cols = bms_add_member(*cols, c.attno - FirstLowInvalidHeapAttributeNumber);
}

int
sift_agg_spec_ncols_read(const SiftAggSpec *spec)
{
	Bitmapset  *cols = NULL;
	int			n;

	for (int i = 0; i < spec->nkeys; i++)
		add_col(&cols, spec->key[i]);
	for (int j = 0; j < spec->naggs; j++)
		if (sift_agg_kind_reads_column(spec->agg[j].kind))
		{
			add_col(&cols, spec->agg[j].arg);
			add_col(&cols, spec->agg[j].arg2);
			for (int c = 0; c < spec->agg[j].nxcols; c++)
				add_col(&cols, spec->agg[j].xcol[c]);
		}
	pull_varattnos((Node *) spec->indexqual, INDEX_VAR, &cols);
	pull_varattnos((Node *) spec->filter, INDEX_VAR, &cols);
	n = bms_num_members(cols);
	bms_free(cols);
	return n;
}

Selectivity
sift_agg_quals_sel(PlannerInfo *root, List *quals, int var_relid)
{
	foreach_ptr(Node, q, quals)
		if (!IsA(q, RestrictInfo) || ((RestrictInfo *) q)->norm_selec < 0)
			sift_stat_add(SIFT_STAT_QUAL_ESTIMATED, 1);
	return clauselist_selectivity(root, quals, var_relid, JOIN_INNER, NULL);
}

static Cost
topk_heap_cost(double n, double k)
{
	const double entered = n > k ? k * (1.0 + log(n / k)) : n;

	return cpu_operator_cost * (entered + Min(n, k)) * log2(Max(k, 2.0));
}

Cost
sift_agg_topk_offset_cost(double n, double k, double page)
{
	return Max(topk_heap_cost(n, k) - topk_heap_cost(n, page), 0.0);
}

Cost
sift_agg_aggs_row_cost(PlannerInfo *root, const SiftAggSpec *spec)
{
	QualCost	trans = {0};
	double		ops = 0;

	foreach_node(Aggref, ref, spec->genref)
	{
		HeapTuple	tup = SearchSysCache1(AGGFNOID, ObjectIdGetDatum(ref->aggfnoid));
		Form_pg_aggregate ag;

		SIFT_INVARIANT(HeapTupleIsValid(tup), "cache lookup failed for aggregate %u", ref->aggfnoid);
		ag = (Form_pg_aggregate) GETSTRUCT(tup);
		add_function_cost(root, ag->aggtransfn, NULL, &trans);
		ops += ag->aggtranstype == INTERNALOID && ag->aggtransspace <= 0 ? SIFT_GEN_STATE_OPS : 0;
		ReleaseSysCache(tup);
	}
	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].kind == SAGG_COUNT_DISTINCT || spec->agg[j].kind == SAGG_SUM_DISTINCT)
			ops += SIFT_DISTINCT_ROW_OPS;
	if (spec->ext != NULL)
		foreach_ptr(Expr, je, spec->ext->jexpr)
		{
			List	   *vars = pull_var_clause((Node *) je, 0);
			QualCost	qc;
			bool		has_dim = false;

			foreach_node(Var, v, vars)
				if (v->varattno >= 1 && v->varattno <= spec->ext->nrcol && spec->ext->rcol[v->varattno - 1].src == SAGG_SRC_DIM)
				{
					has_dim = true;
					break;
				}
			if (has_dim)
				continue;
			cost_qual_eval_node(&qc, (Node *) je, root);
			trans.per_tuple += qc.per_tuple + list_length(vars) * cpu_operator_cost;
		}
	return trans.per_tuple + ops * cpu_operator_cost;
}

/* cost_agg omits the sorts of DISTINCT inputs that the subpath did not presort. */
Cost
sift_agg_distinct_sort_cost(PlannerInfo *root, double group_rows)
{
	Bitmapset  *seen = NULL;
	Cost		cost = 0;

	foreach_node(AggInfo, info, root->agginfos)
	{
		const Aggref *ref = linitial_node(Aggref, info->aggrefs);
		double		rows;

		if (ref->aggdistinct == NIL || ref->aggpresorted || bms_is_member(info->transno, seen))
			continue;
		seen = bms_add_member(seen, info->transno);
		rows = group_rows * clause_selectivity(root, (Node *) ref->aggfilter, 0, JOIN_INNER, NULL);
		cost += 2.0 * cpu_operator_cost * rows * log2(Max(rows, 1.0));
	}
	bms_free(seen);
	return cost;
}

double
sift_agg_range_prune(Oid indexoid, const List *quals)
{
	const SiftStoreOps *ops = quals != NIL ? sift_store_ops_for_oid(indexoid, false) : NULL;

	return ops != NULL && ops->range_prune != NULL ? ops->range_prune(indexoid, quals) : 1.0;
}

static bool
cheap_native_path(const RelOptInfo *rel, const Path *path, bool is_table)
{
	while (path != NULL && IsA(path, ProjectionPath))
		path = ((const ProjectionPath *) path)->subpath;
	if (path != NULL && IsA(path, BitmapHeapPath))
		return is_table || rel->allvisfrac >= 1.0;
	if (path == NULL || !IsA(path, IndexPath) || (!is_table && path->pathtype == T_IndexOnlyScan && rel->allvisfrac < 1.0))
		return false;
	const IndexPath *ip = (const IndexPath *) path;
	const Cost open = SIFT_OPEN_OPS * cpu_operator_cost;

	if (!sift_store_ops_may_own(ip->indexinfo->relam, false))
		return true;
	if (Max(path->startup_cost, path->total_cost - path->startup_cost) >= open)
		return false;
	foreach_node(IndexClause, ic, ip->indexclauses)
	{
		const Node *clause = (const Node *) ic->rinfo->clause;
		const Oid op = IsA(clause, OpExpr) ? ((const OpExpr *) clause)->opno : InvalidOid;

		if (OidIsValid(op) && get_op_opfamily_strategy(op, ip->indexinfo->opfamily[ic->indexcol]) == BTEqualStrategyNumber)
			return true;
	}
	return false;
}

/* a native index lookup the planner may take instead: the cheapest path, or under a LIMIT the one that starts first */
static bool
cheap_native_lookup(const PlannerInfo *root, const RelOptInfo *rel, bool is_table)
{
	return cheap_native_path(rel, rel->cheapest_total_path, is_table) ||
		(root->parse->limitCount != NULL && rel->cheapest_startup_path != rel->cheapest_total_path && cheap_native_path(rel, rel->cheapest_startup_path, is_table));
}

static bool
row_search(Node *n, void *context)
{
	const SiftCatalog *cat = context;

	if (n == NULL)
		return false;
	if (IsA(n, OpExpr) && ((OpExpr *) n)->opno == cat->match_op)
		return true;
	if (IsA(n, FuncExpr) && (((FuncExpr *) n)->funcid == cat->match_func || ((FuncExpr *) n)->funcid == cat->match_idx_func))
		return true;
	return expression_tree_walker(n, row_search, context);
}

Cost
sift_agg_open_cost(PlannerInfo *root, const RelOptInfo *rel, const SiftAggSpec *spec, Oid relid, bool is_table)
{
	const bool	targeted_open = (spec->route != NULL && OidIsValid(spec->route->summary_oid)) ||
		(root->query_level > 1 && spec->ext != NULL && spec->ext->unnest);
	const bool	cached_ok = spec->nparts == 0 && spec->marker == NULL &&
		!OidIsValid(spec->text_indexoid) && !row_search((Node *) spec->vqual, unconstify(SiftCatalog *, sift_catalog())) &&
		!agg_node_has_exec_param((const Node *) spec->indexqual) && !agg_node_has_exec_param((const Node *) spec->vqual) &&
		(targeted_open || (root->query_level == 1 && root->glob->boundParams == NULL &&
		 bms_membership(root->all_baserels) == BMS_SINGLETON && !root->parse->hasSubLinks &&
		 root->init_plans == NIL && spec->ext == NULL && !cheap_native_lookup(root, rel, is_table)));
	const SiftStoreOps *ops = cached_ok ? sift_store_ops_for_oid(relid, is_table) : NULL;

	if (ops != NULL && ops->cached_open != NULL && ops->cached_open(relid))
		return SIFT_CACHED_OPEN_OPS * cpu_operator_cost;
	if (spec->ext != NULL && spec->ext->unnest && spec->ext->elem.fn == SAGG_E_EACH && spec->ext->elem.group_leaf >= 0)
		return SIFT_OPEN_MAP_OPS * cpu_operator_cost;
	return SIFT_OPEN_OPS * cpu_operator_cost;
}

/* Single-key NDV from pg_statistic when F2 column stats lack NDV (small parts or Format 1). */
double
sift_agg_key_pg_ndv(Oid relid, bool is_table, int attno, double rows)
{
	Oid			tbl = is_table ? relid : InvalidOid;
	AttrNumber	att = is_table ? (AttrNumber) attno : InvalidAttrNumber;
	HeapTuple	tp;
	double		ndv = 0;

	if (!is_table)
	{
		tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(relid));
		if (HeapTupleIsValid(tp))
		{
			const Form_pg_index ix = (Form_pg_index) GETSTRUCT(tp);

			tbl = ix->indrelid;
			att = attno >= 1 && attno <= ix->indnatts ? ix->indkey.values[attno - 1] : InvalidAttrNumber;
			ReleaseSysCache(tp);
		}
	}
	if (OidIsValid(tbl) && att > 0)
	{
		tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(tbl), Int16GetDatum(att), BoolGetDatum(false));
		if (HeapTupleIsValid(tp))
		{
			const float4 d = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;

			ndv = d < 0 ? -d * rows : Min((double) d, rows);
			ReleaseSysCache(tp);
		}
	}
	return ndv;
}

void
sift_agg_scan_cost(const SiftAggCostIn *in, Cost *startup, Cost *total)
{
	const double rows_kept = in->tuples * in->row_frac,
				stored = in->tuples - rows_kept,
				granules = Max(1.0, ceil(stored / sift_f2_granule_rows())),
				decoded = Min(Max(stored, 1.0), Max(in->f_prune * granules, 1.0) * sift_f2_granule_rows()) + rows_kept;
	const SiftCostInputs costs = {
		.g_eff = decoded / sift_f2_granule_rows(),
		.b_dec = decoded * Max(in->ncols_read, 1) * sizeof(int64),
		.b_io = decoded * in->pages * BLCKSZ / Max(in->tuples, 1.0) * Min((double) Max(in->ncols_read, 1) / Max(in->natts, 1), 1.0),
		.n_groups = Max(in->groups, 1.0),
		.f_join = in->f_join > 1.0 ? in->f_join : 1.0,
		.r_bw_cpu = SIFT_COST_R_BW_CPU,
		.f_cold = sift_agg_cold_share(in->pages),
		.qual_row = in->qual_row,
	};

	sift_agg_estimate_cost(&costs, Min(Max(in->rows, 1.0) / decoded, 1.0), false, false, in->open + rows_kept * SIFT_TABLE_VET_OPS * cpu_operator_cost, 0,
						   startup, total);
}

/* Columnar scan savings when multiple arms in a Two-Level Aggregate fuse over one index scan. */
Cost
sift_agg_two_shared_savings(const List *arm_paths)
{
	Cost		sum_own = 0;
	Cost		min_own = 0;
	int			nsift = 0;

	if (list_length(arm_paths) <= 1)
		return 0;
	foreach_ptr(Path, p, arm_paths)
	{
		const CustomPath *cp;
		Cost		children = 0;
		Cost		own;

		while (p != NULL && (IsA(p, SubqueryScanPath) || IsA(p, ProjectionPath)))
			p = IsA(p, SubqueryScanPath) ? ((const SubqueryScanPath *) p)->subpath : ((const ProjectionPath *) p)->subpath;
		if (p == NULL || !IsA(p, CustomPath))
			continue;
		cp = (const CustomPath *) p;
		if (cp->methods != sift_agg_group_methods() || cp->path.parallel_aware)
			continue;
		foreach_ptr(Path, ch, cp->custom_paths)
			children += ch->total_cost;
		own = Max(cp->path.total_cost - children, 0.0);
		if (nsift == 0 || own < min_own)
			min_own = own;
		sum_own += own;
		nsift++;
	}
	if (nsift <= 1)
		return 0;
	return (sum_own - min_own) * 0.45;
}

static const Path *
unwrap_dim_scan(const Path *p)
{
	while (p != NULL)
	{
		if (IsA(p, SubqueryScanPath))
			p = ((const SubqueryScanPath *) p)->subpath;
		else if (IsA(p, ProjectionPath))
			p = ((const ProjectionPath *) p)->subpath;
		else if (IsA(p, UniquePath))
			p = ((const UniquePath *) p)->subpath;
		else if (IsA(p, SortPath))
			p = ((const SortPath *) p)->subpath;
		else if (IsA(p, LimitPath))
			p = ((const LimitPath *) p)->subpath;
		else if (IsA(p, MaterialPath))
			p = ((const MaterialPath *) p)->subpath;
		else
			break;
	}
	return p;
}

static bool
dim_has_lazy_btree(const RelOptInfo *rel, const SiftAggXDim *xd)
{
	if (rel == NULL || xd->nkeys <= 0)
		return false;
	for (int k = 0; k < xd->nkeys; k++)
		if (xd->kvarno[k] != 0 || xd->kres[k] != 0 || xd->kcol[k] <= 0)
			return false;
	for (int i = 0; i < list_length(rel->indexlist); i++)
	{
		const IndexOptInfo *ix = (const IndexOptInfo *) list_nth(rel->indexlist, i);
		uint32		used = 0;
		bool		matched = true;

		if (ix->relam != BTREE_AM_OID || (ix->indpred != NIL && !ix->predOK) || ix->nkeycolumns < xd->nkeys)
			continue;
		for (int k = 0; k < xd->nkeys && matched; k++)
		{
			bool		found = false;

			for (int c = 0; c < xd->nkeys; c++)
				if (!(used & (UINT32_C(1) << c)) && ix->indexkeys[c] == xd->kcol[k])
				{
					used |= UINT32_C(1) << c;
					found = true;
					break;
				}
			if (!found)
				matched = false;
		}
		if (matched)
			return true;
	}
	return false;
}

Cost
sift_agg_two_dim_cost(const List *arm_paths)
{
	Cost		extra = 0;

	foreach_ptr(Path, p, arm_paths)
	{
		const CustomPath *cp;
		SiftAggSpec *spec;
		Cost		arm_extra = 0;

		while (p != NULL && (IsA(p, SubqueryScanPath) || IsA(p, ProjectionPath)))
			p = IsA(p, SubqueryScanPath) ? ((const SubqueryScanPath *) p)->subpath : ((const ProjectionPath *) p)->subpath;
		if (p == NULL || !IsA(p, CustomPath))
			continue;
		cp = (const CustomPath *) p;
		if (cp->methods != sift_agg_group_methods() || cp->custom_paths == NIL || cp->custom_private == NIL)
			continue;
		spec = sift_agg_spec_unpack(linitial(cp->custom_private), NULL);
		if (spec == NULL || spec->ext == NULL || OidIsValid(spec->derived_list_preagg))
		{
			sift_agg_spec_free(spec);
			continue;
		}
		for (int d = 0; d < spec->ext->ndims && d < list_length(cp->custom_paths); d++)
		{
			const SiftAggXDim *xd = &spec->ext->dim[d];
			const Path *child = (const Path *) list_nth(cp->custom_paths, d);
			const Path *scan;
			Cost		floor_cost;

			if (xd->probed || xd->nkeys <= 0)
				continue;
			scan = unwrap_dim_scan(child);
			if (scan == NULL || scan->pathtype == T_Result || scan->parent == NULL ||
				IS_DUMMY_REL(scan->parent) || scan->parent->tuples <= 1000.0)
				continue;
			if (dim_has_lazy_btree(scan->parent, xd))
				continue;
			floor_cost = Max((double) scan->parent->pages, 1.0) * seq_page_cost +
				scan->parent->tuples * (cpu_tuple_cost + cpu_operator_cost * 2.0);
			if (floor_cost > child->total_cost)
				arm_extra += floor_cost - child->total_cost;
		}
		sift_agg_spec_free(spec);
		if (arm_extra > extra)
			extra = arm_extra;
	}
	return extra;
}
