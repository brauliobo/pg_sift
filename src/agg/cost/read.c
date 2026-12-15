/*
 * agg/cost/read.c - what reading a relation outside the index costs a plan of the scan: a row fetched from the heap or the table, a relation read whole, the probes of an
 * index a nested loop runs for each outer row, and a dimension read into the table of a lookup, as the cache holds their pages (agg/cost/card.h).
 */
#include "postgres.h"

#include "catalog/pg_am_d.h"
#include "nodes/pathnodes.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/spccache.h"

#include "agg/cost/card.h"
#include "agg/cost/model.h"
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

/* a scan of an index of a relation the cache holds that gives rows rows: its descents, the entries and rows it finds and the heap pages they are on, and its page reads for the share the cache does not hold */
static Cost
cached_index_cost(const Path *scan, double rows, double descents)
{
	const RelOptInfo *rel = scan->parent;
	const Cost	cpu = (descents * (SIFT_INDEX_DESCENT_OPS + collate_ops(scan)) + Min(rows, Max((double) rel->pages, 1.0)) * SIFT_HEAP_VISIT_OPS) * cpu_operator_cost +
		rows * (cpu_index_tuple_cost + cpu_tuple_cost + rel->baserestrictcost.per_tuple);

	return Min(cpu + sift_agg_cold_share(rel->pages) * scan->total_cost, scan->total_cost);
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
