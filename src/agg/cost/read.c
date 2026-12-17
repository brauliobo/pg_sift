/*
 * agg/cost/read.c - what reading a relation outside the index costs a plan of the scan: a row fetched from the heap or the table, a relation read whole, the probes of an
 * index a nested loop runs for each outer row, and a dimension read into the table of a lookup, as the cache holds their pages (agg/cost/card.h).
 */
#include "postgres.h"

#include "catalog/pg_am_d.h"
#include "catalog/pg_class.h"
#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/fmgroids.h"
#include "utils/spccache.h"
#include "utils/syscache.h"

#include "agg/cost/card.h"
#include "core/compat_plan.h"
#include "agg/cost/card_est.h"
#include "agg/cost/model.h"
#include "agg/engine.h"
#include "agg/par/pg.h"
#include "agg/plan/int.h"
#include "agg/source_rel.h"
#include "col/scope/scope.h"
#include "agg/plan_id.h"
#include "agg/settings.h"
#include "core/compat.h"

Cost
sift_agg_fetch_cost(bool is_table)
{
	return is_table ? SIFT_TABLE_FETCH_OPS * cpu_operator_cost : cpu_tuple_cost;
}

Cost
sift_agg_rel_read_cost(const RelOptInfo *rel)
{
	Cost		spc_seq;

	get_tablespace_page_costs(rel->reltablespace, NULL, &spc_seq);
	return sift_agg_cold_share(rel->pages) * rel->pages * spc_seq + rel->baserestrictcost.startup + rel->tuples * (cpu_tuple_cost + rel->baserestrictcost.per_tuple);
}

static const Path *
index_qual_path(const Path *scan)
{
	return IsA(scan, BitmapHeapPath) ? ((const BitmapHeapPath *) scan)->bitmapqual : scan;
}

static Cost
scale_discount(Cost total, Cost sum, Cost disc)
{
	if (total < sum && sum > 0)
		disc *= total / sum;
	return Max(total - disc, 0.0);
}

static Cost
seq_cold_discount(const RelOptInfo *rel)
{
	Cost		spc_seq;

	get_tablespace_page_costs(rel->reltablespace, NULL, &spc_seq);
	return (1.0 - sift_agg_cold_share(rel->pages)) * rel->pages * spc_seq;
}

/* the comparisons of the strings of a key of the index under its collation when it is not C: those of each level of a descent */
static double
collate_ops(const Path *scan)
{
	const Path *q = index_qual_path(scan);
	const Oid	coll = IsA(q, IndexPath) ? ((const IndexPath *) q)->indexinfo->indexcollations[0] : InvalidOid;

	return OidIsValid(coll) && !sift_collate_is_c(coll) ? ceil(log2(Max(scan->parent->tuples, 2.0))) * SIFT_COLLATE_CMP_OPS : 0;
}

static Cost
cached_probe_cost(double pages, double rows, double descents, Cost raw_cost, double extra_ops, Cost per_row_qual)
{
	const Cost	cpu = (descents * (SIFT_INDEX_DESCENT_OPS + extra_ops) + Min(rows, Max(pages, 1.0)) * SIFT_HEAP_VISIT_OPS) * cpu_operator_cost +
		rows * (cpu_index_tuple_cost + cpu_tuple_cost + per_row_qual);

	return Min(cpu + sift_agg_cold_share(pages) * raw_cost, raw_cost);
}

/* a scan of an index of a relation the cache holds that gives rows rows: its descents, the entries and rows it finds and the heap pages they are on, and its page reads for the share the cache does not hold */
static Cost
cached_index_cost(const Path *scan, double rows, double descents)
{
	const RelOptInfo *rel = scan->parent;

	return cached_probe_cost((double) rel->pages, rows, descents, scan->total_cost,
							 collate_ops(scan), rel->baserestrictcost.per_tuple);
}

/* the plan under the LIMIT, sort, memoize, projections and scans of a sub-select of a plan */
static const Path *
under_wrappers(const Path *p)
{
	for (int hop = 0; hop < 32; hop++)
		if (IsA(p, LimitPath))
			p = ((const LimitPath *) p)->subpath;
		else if (IsA(p, ProjectionPath))
			p = ((const ProjectionPath *) p)->subpath;
		else if (IsA(p, SubqueryScanPath))
			p = ((const SubqueryScanPath *) p)->subpath;
		else if (IsA(p, SortPath))
			p = ((const SortPath *) p)->subpath;
		else if (IsA(p, IncrementalSortPath))
			p = ((const IncrementalSortPath *) p)->spath.subpath;
		else if (IsA(p, MemoizePath))
			p = ((const MemoizePath *) p)->subpath;
		else
			return p;
	return p;
}

static const IndexPath *
btree_scan_of(const Path *p)
{
	p = index_qual_path(p);
	return IsA(p, IndexPath) && ((const IndexPath *) p)->indexinfo->relam == BTREE_AM_OID ? (const IndexPath *) p : NULL;
}

/* an index scan keyed by a parameter: of a parameterized path, or of the plan of a sub-select run for each outer row with the outer columns as parameters */
static bool
param_keyed(const Path *scan)
{
	const Path *q = index_qual_path(scan);

	if (scan->param_info != NULL)
		return true;
	if (!IsA(q, IndexPath))
		return false;
	foreach_node(IndexClause, ic, ((const IndexPath *) q)->indexclauses)
		if (!bms_is_empty(pull_paramids(ic->rinfo->clause)))
			return true;
	return false;
}

/* the index scan the inner side of a nested loop probes for each row of its outer side (under the LIMIT of a sub-select run for each row); NULL for none */
static const Path *
probe_of(const Path *inner)
{
	const Path *scan = under_wrappers(inner);

	return inner->param_info != NULL && btree_scan_of(scan) != NULL && param_keyed(scan) ? scan : NULL;
}

Cost
sift_agg_probe_run_cost(const Path *inner)
{
	const Path *probe = probe_of(inner);

	if (probe == NULL)
		return -1;
	return cached_index_cost(probe, Min(inner->rows, probe->rows), 1) + (probe != inner ? SIFT_SUBSELECT_RUN_OPS * cpu_operator_cost : 0);
}

/* the path whose rows child passes on, projected, sorted, gathered, scanned from a subquery, or deduplicated; NULL for any other */
static const Path *
passed_on(const Path *child)
{
	if (IsA(child, ProjectionPath))
		return ((const ProjectionPath *) child)->subpath;
	if (IsA(child, SortPath))
		return ((const SortPath *) child)->subpath;
	if (IsA(child, GatherPath))
		return ((const GatherPath *) child)->subpath;
	if (IsA(child, GatherMergePath))
		return ((const GatherMergePath *) child)->subpath;
	if (IsA(child, SubqueryScanPath))
		return ((const SubqueryScanPath *) child)->subpath;
	if (IsA(child, AggPath))
		return ((const AggPath *) child)->subpath;
	if (IsA(child, UniquePath))
		return ((const UniquePath *) child)->subpath;
	return NULL;
}

/* an index-only scan that reads the whole index: no condition bounds its leading key, so that it reads every page of the index as a sequential scan reads the table */
static bool
whole_index_only(const IndexPath *ip)
{
	if (ip->path.pathtype != T_IndexOnlyScan)
		return false;
	foreach_node(IndexClause, ic, ip->indexclauses)
		if (ic->indexcol == 0)
			return false;
	return true;
}

/* the IN lists of the keys of an index scan */
static double
in_list_keys(const IndexPath *ip)
{
	double		keys = 1;

	foreach_node(IndexClause, ic, ip->indexclauses)
		if (IsA(ic->rinfo->clause, ScalarArrayOpExpr))
			keys *= Max(sift_agg_const_array_len(lsecond(((const ScalarArrayOpExpr *) ic->rinfo->clause)->args)), 1);
	return keys;
}

static bool
rel_scannable(const PlannerInfo *root, const RelOptInfo *rel)
{
	if (root != NULL && rel->relid > 0 && rel->relid < (Index) root->simple_rel_array_size)
	{
		const RangeTblEntry *rte = planner_rt_fetch(rel->relid, root);

		if (rte->rtekind == RTE_RELATION)
			return sift_agg_rel_scannable(rte->relid);
	}
	foreach_ptr(IndexOptInfo, ix, rel->indexlist)
		if (sift_agg_index_owned(ix) && !sift_scope_journal_managed(ix->indexoid))
			return true;
	return false;
}

/* the price of a dimension read with child (sift_agg_dim_cost); keyed: a btree read for the keys of IN lists as the cache holds its pages too (sift_agg_read_cost); fact_relid > 0: fallback join of a scope scan, where fact_relid and hash/merge joins of the fact table are not discounted as cached dimensions; fact != NULL: never discount a dimension larger than fact (or a scannable table larger in tuples than fact) as a cached dimension */
static Cost
dim_price(const PlannerInfo *root, const Path *child, bool keyed, Index fact_relid, const RelOptInfo *fact)
{
	const RelOptInfo *rel = child->parent;
	const Path *sub = passed_on(child);
	const IndexPath *ip = child->param_info == NULL ? btree_scan_of(child) : NULL;

	if (sub != NULL)
	{
		const Cost	sc = dim_price(root, sub, keyed, fact_relid, fact);

		return scale_discount(child->total_cost, sub->total_cost, Max(sub->total_cost - sc, 0.0));
	}
	if (IsA(child, NestPath) || (fact_relid == 0 && (IsA(child, MergePath) || IsA(child, HashPath))))
	{
		const JoinPath *jp = (const JoinPath *) child;
		const Path *outer = jp->outerjoinpath,
				   *inner = jp->innerjoinpath;
		const Cost	run = IsA(child, NestPath) ? sift_agg_probe_run_cost(inner) : -1;

		if (run >= 0)
			return dim_price(root, outer, keyed, fact_relid, fact) + outer->rows * run + child->rows * cpu_tuple_cost;
		if (fact_relid != 0)
			return child->total_cost;
		{
			const Cost	oc = dim_price(root, outer, keyed, fact_relid, fact),
						ic = dim_price(root, inner, keyed, fact_relid, fact);

			return scale_discount(child->total_cost, outer->total_cost + inner->total_cost,
								  Max(outer->total_cost - oc, 0.0) + Max(inner->total_cost - ic, 0.0));
		}
	}
	if ((fact_relid != 0 && rel->relid == fact_relid) || (fact != NULL && rel->relid == fact->relid))
		return child->total_cost;
	if (IsA(child, CustomPath))
	{
		const CustomPath *cp = (const CustomPath *) child;
		const Cost	own = sift_is_agg_path(cp) ? sift_agg_unforced(child->total_cost) : child->total_cost;

		if (cp->custom_paths != NIL)
		{
			Cost		sum = 0,
						raw = 0;

			foreach_ptr(Path, p, cp->custom_paths)
			{
				sum += dim_price(root, p, keyed, fact_relid, fact);
				raw += p->total_cost;
			}
			return sum + Max(own - raw, 0.0);
		}
		return own;
	}
	if (ip != NULL && in_list_keys(ip) > 1)
		return keyed ? cached_index_cost(child, child->rows, Min(in_list_keys(ip), Max((double) ip->indexinfo->pages, 1.0))) : child->total_cost;
	if (ip != NULL && whole_index_only(ip))
		return cached_index_cost(child, child->rows, 1);
	if (child->pathtype != T_SeqScan &&
		!(child->pathtype == T_IndexOnlyScan && child->param_info == NULL && IsA(child, IndexPath) &&
		  sift_agg_index_owned(((const IndexPath *) child)->indexinfo)))
		return child->total_cost;
	if (fact != NULL &&
		((fact->pages > 0 && (double) rel->pages > (double) fact->pages * 2.0 &&
		  (rel_scannable(root, rel) || (fact->tuples > 0 && rel->tuples > fact->tuples))) ||
		 (fact->tuples > 0 && (rel->tuples > fact->tuples * 2.0 ||
							   (rel->tuples > fact->tuples && rel_scannable(root, rel))))))
		return child->total_cost;
	if (child->pathtype != T_SeqScan)
		return Min(child->total_cost, sift_agg_rel_read_cost(rel));
	{
		const double div = child->parallel_workers > 0 ? sift_agg_par_participants(child->parallel_workers) : 1.0;
		const Cost	cpu = (cpu_tuple_cost + rel->baserestrictcost.per_tuple) * rel->tuples / div;
		const Cost	io = Max(child->total_cost - child->startup_cost - cpu, 0.0);
		const Cost	disc = Min(seq_cold_discount(rel) / div, io);

		return Max(child->total_cost - disc, 0.0);
	}
}

Cost
sift_agg_dim_cost(const PlannerInfo *root, const Path *child, const RelOptInfo *fact)
{
	return dim_price(root, child, false, 0, fact);
}

Cost
sift_agg_read_cost(const PlannerInfo *root, const Path *child, const RelOptInfo *fact)
{
	return dim_price(root, child, true, 0, fact);
}

Cost
sift_agg_scope_join_cost(const Path *child, Index fact_relid)
{
	return dim_price(NULL, child, true, fact_relid, NULL);
}

static bool
rel_class_info(Oid relid, Oid *relam_out, double *pages_out)
{
	HeapTuple	tup;
	Form_pg_class rd;

	if (!OidIsValid(relid))
		return false;
	tup = SearchSysCache1(RELOID, ObjectIdGetDatum(relid));
	if (!HeapTupleIsValid(tup))
		return false;
	rd = (Form_pg_class) GETSTRUCT(tup);
	if (relam_out != NULL)
		*relam_out = rd->relam;
	if (pages_out != NULL)
		*pages_out = Max((double) rd->relpages, 1.0);
	ReleaseSysCache(tup);
	return true;
}

static const Plan *
plan_under_wrappers(const Plan *p, int depth)
{
	if (p == NULL || depth >= 32)
		return p;
	if (IsA(p, Limit) || IsA(p, Material) || IsA(p, Memoize) || IsA(p, Result))
		return plan_under_wrappers(p->lefttree, depth + 1);
	if (IsA(p, SubqueryScan))
		return plan_under_wrappers(((const SubqueryScan *) p)->subplan, depth + 1);
	return p;
}

static Cost
plan_cached_probe_run_cost(const PlannedStmt *stmt, const Plan *inner)
{
	const Plan *scan = plan_under_wrappers(inner, 0);
	Oid			indexid = InvalidOid;
	Index		scanrelid = 0;
	Oid			idx_am = InvalidOid;
	double		pages = 1.0;

	if (scan == NULL)
		return -1;
	indexid = IsA(scan, BitmapHeapScan) && scan->lefttree != NULL && IsA(scan->lefttree, BitmapIndexScan)
		? ((const BitmapIndexScan *) scan->lefttree)->indexid
		: IsA(scan, IndexScan) ? ((const IndexScan *) scan)->indexid
		: IsA(scan, IndexOnlyScan) ? ((const IndexOnlyScan *) scan)->indexid
		: InvalidOid;
	if (!OidIsValid(indexid))
		return -1;
	scanrelid = ((const Scan *) scan)->scanrelid;
	if (!rel_class_info(indexid, &idx_am, NULL) || idx_am != BTREE_AM_OID)
		return -1;
	if (scanrelid == 0 || scanrelid > (Index) list_length(stmt->rtable))
		return -1;
	if (!rel_class_info(rt_fetch(scanrelid, stmt->rtable)->relid, NULL, &pages))
		return -1;
	return cached_probe_cost(pages, Min(inner->plan_rows, scan->plan_rows), 1.0, scan->total_cost, 0.0, 0.0) +
		(scan != inner ? SIFT_SUBSELECT_RUN_OPS * cpu_operator_cost : 0.0);
}

static bool
is_lateral_jsonb_unnest(const PlannedStmt *stmt, const FunctionScan *fs)
{
	const List *funcs = fs->functions;

	if (funcs == NIL && fs->scan.scanrelid > 0 && fs->scan.scanrelid <= (Index) list_length(stmt->rtable))
	{
		const RangeTblEntry *rte = rt_fetch(fs->scan.scanrelid, stmt->rtable);

		if (rte->rtekind == RTE_FUNCTION)
			funcs = rte->functions;
	}
	if (list_length(funcs) != 1)
		return false;
	{
		const RangeTblFunction *rtf = linitial_node(RangeTblFunction, funcs);
		const FuncExpr *fe = rtf->funcexpr != NULL && IsA(rtf->funcexpr, FuncExpr) ? (const FuncExpr *) rtf->funcexpr : NULL;

		if (fe == NULL)
			return false;
		return fe->funcid == F_JSONB_EACH || fe->funcid == F_JSONB_EACH_TEXT ||
			fe->funcid == F_JSONB_ARRAY_ELEMENTS || fe->funcid == F_JSONB_ARRAY_ELEMENTS_TEXT ||
			fe->funcid == F_JSONB_TO_RECORDSET;
	}
}

static double
rewritten_unnest_fanout(const Plan *plan)
{
	if (plan == NULL)
		return -1.0;
	if (IsA(plan, CustomScan) && sift_has_agg_spec((const CustomScan *) plan))
	{
		const CustomScan *cs = (const CustomScan *) plan;
		SiftAggSpec *spec = cs->custom_private != NIL ? sift_agg_spec_unpack(cs->custom_private, NULL) : NULL;

		if (spec != NULL && spec->ext != NULL && spec->ext->unnest && spec->ext->elem.group_leaf >= 0 && !spec->ext->elem.image)
		{
			const SiftCardStatsView *v = sift_agg_rel_card_view(spec->relid, spec->is_table);
			const SiftColCardStats *col = v != NULL ? sift_card_col(v, (uint32) spec->ext->elem.group_leaf) : NULL;

			if (col != NULL && col->total_rows > 0)
				return sift_card_mean(col) * (1.0 - (double) col->null_rows / col->total_rows);
		}
	}
	if (IsA(plan, SubqueryScan))
	{
		const double f = rewritten_unnest_fanout(((const SubqueryScan *) plan)->subplan);

		if (f > 0.0)
			return f;
	}
	if (IsA(plan, Append))
		foreach_ptr(Plan, child, ((const Append *) plan)->appendplans)
		{
			const double f = rewritten_unnest_fanout(child);

			if (f > 0.0)
				return f;
		}
	if (plan->lefttree != NULL)
	{
		const double f = rewritten_unnest_fanout(plan->lefttree);

		if (f > 0.0)
			return f;
	}
	if (plan->righttree != NULL)
		return rewritten_unnest_fanout(plan->righttree);
	return -1.0;
}

static Cost
plan_equiv_cost(const PlannedStmt *stmt, const Plan *node, double unnest_fanout, double *row_scale, double *eff_rows)
{
	*row_scale = 1.0;
	*eff_rows = node != NULL ? node->plan_rows : 0.0;
	if (node == NULL)
		return 0.0;
	if (IsA(node, NestLoop))
	{
		const NestLoop *nl = (const NestLoop *) node;
		const Plan *outer = node->lefttree;
		const Plan *inner = node->righttree;

		if (outer != NULL && inner != NULL && (nl->nestParams != NIL || !bms_is_empty(inner->extParam)))
		{
			const Cost	run = plan_cached_probe_run_cost(stmt, inner);

			if (run >= 0.0)
			{
				double		os = 1.0,
							orows = 0.0;
				const Cost	oc = plan_equiv_cost(stmt, outer, unnest_fanout, &os, &orows);
				const double probe_rows = Max(node->plan_rows * os, orows * inner->plan_rows);
				const Cost	equiv = oc + orows * run + probe_rows * cpu_tuple_cost;

				*row_scale = os;
				*eff_rows = probe_rows;
				return Min(equiv, node->total_cost);
			}
		}
		if (outer != NULL && inner != NULL && unnest_fanout > 0.0 && IsA(inner, FunctionScan) &&
			inner->plan_rows > unnest_fanout && is_lateral_jsonb_unnest(stmt, (const FunctionScan *) inner))
		{
			double		os = 1.0,
						orows = 0.0;
			const Cost	oc = plan_equiv_cost(stmt, outer, unnest_fanout, &os, &orows);
			const double eff_pairs = orows * unnest_fanout;
			const Cost	call_cost = orows * inner->total_cost + eff_pairs * cpu_tuple_cost;

			*eff_rows = eff_pairs;
			*row_scale = Min(eff_pairs / Max(node->plan_rows, 1.0), 1.0);
			return Min(oc + call_cost, node->total_cost);
		}
	}
	if (IsA(node, SubqueryScan))
	{
		const Plan *sub = ((const SubqueryScan *) node)->subplan;
		double		ss = 1.0,
					srows = 0.0;
		const Cost	sc = plan_equiv_cost(stmt, sub, unnest_fanout, &ss, &srows);
		const Cost	own = Max(node->total_cost - (sub != NULL ? sub->total_cost : 0.0), 0.0);

		*row_scale = ss;
		*eff_rows = srows;
		return Min(sc + own * ss, node->total_cost);
	}
	if (IsA(node, Append) || IsA(node, MergeAppend))
	{
		const List *plans = IsA(node, Append) ? ((const Append *) node)->appendplans : ((const MergeAppend *) node)->mergeplans;
		Cost		sum = 0.0,
					raw = 0.0;
		double		w_rows = 0.0,
					s_rows = 0.0,
					e_rows = 0.0;

		foreach_ptr(Plan, child, plans)
		{
			double		cs = 1.0,
						crows = 0.0;

			sum += plan_equiv_cost(stmt, child, unnest_fanout, &cs, &crows);
			raw += child->total_cost;
			w_rows += child->plan_rows;
			s_rows += child->plan_rows * cs;
			e_rows += crows;
		}
		*row_scale = w_rows > 0.0 ? s_rows / w_rows : 1.0;
		*eff_rows = e_rows;
		return Min(sum + Max(node->total_cost - raw, 0.0) * (*row_scale), node->total_cost);
	}
	{
		double		ls = 1.0,
					rs = 1.0,
					lrows = 0.0,
					rrows = 0.0;
		const Cost	lc = plan_equiv_cost(stmt, node->lefttree, unnest_fanout, &ls, &lrows);
		const Cost	rc = plan_equiv_cost(stmt, node->righttree, unnest_fanout, &rs, &rrows);
		const Cost	raw = (node->lefttree != NULL ? node->lefttree->total_cost : 0.0) +
			(node->righttree != NULL ? node->righttree->total_cost : 0.0);
		const Cost	own = Max(node->total_cost - raw, 0.0);

		*row_scale = ls * rs;
		*eff_rows = node->plan_rows * (*row_scale);
		return Min(lc + rc + own * (*row_scale), node->total_cost);
	}
}

Cost
sift_agg_plan_equiv_cost(const PlannedStmt *plain, const PlannedStmt *rewritten)
{
	double		scale = 1.0,
				eff_rows = 0.0;
	const double fanout = rewritten != NULL ? rewritten_unnest_fanout(rewritten->planTree) : -1.0;

	if (plain == NULL || plain->planTree == NULL)
		return 0.0;
	return plan_equiv_cost(plain, plain->planTree, fanout, &scale, &eff_rows);
}

bool
sift_agg_plan_no_costlier_plain(const PlannedStmt *rewritten, const PlannedStmt *plain, double fuzz)
{
	double		ca,
				cb;
	const int	da = sift_plan_disabled(rewritten->planTree, &ca),
				db = sift_plan_disabled(plain->planTree, &cb);

	if (da != db)
		return da < db;
	if (db == 0)
		cb = Min(cb, sift_agg_plan_equiv_cost(plain, rewritten));
	return ca <= cb * fuzz;
}
