/*
 * agg/cost/read.c - what reading a relation outside the index costs a plan of the scan: a row fetched from the heap or the table, a relation read whole, the probes of an
 * index a nested loop runs for each outer row, and a dimension read into the table of a lookup, as the cache holds their pages (agg/cost/card.h).
 */
#include "postgres.h"

#include "catalog/index.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_class.h"
#include "catalog/pg_index.h"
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
#include "core/steps.h"
#include "core/memtrack.h"
#include "table/dispatch.h"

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

	return cpu + sift_agg_cold_share(pages) * raw_cost;
}

/* the probe decodes the rows it fetches each time, which no cache holds (a sift_table of Format 1, table/f1/cost.c): it keeps the price its path has */
static bool
probe_decodes(Oid indexid)
{
	return sift_tbl_is_f1_oid(IndexGetRelation(indexid, false));
}

/* a scan of an index of a relation the cache holds that gives rows rows: its descents, the entries and rows it finds and the heap pages they are on, and its page reads for the share the cache does not hold */
static Cost
cached_index_cost(const Path *scan, double rows, double descents)
{
	const RelOptInfo *rel = scan->parent;
	const Path *q = index_qual_path(scan);

	if (IsA(q, IndexPath) && probe_decodes(((const IndexPath *) q)->indexinfo->indexoid))
		return scan->total_cost;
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

/* what reading the relation's own rows costs natively: the cheapest path of PostgreSQL, or a btree lookup of them as the cache holds its pages */
Cost
sift_agg_native_read_cost(PlannerInfo *root, const RelOptInfo *rel)
{
	const Path *p = rel->cheapest_total_path;
	const IndexPath *ip = p->param_info == NULL ? btree_scan_of(p) : NULL;
	Cost		best = p->total_cost;

	if (ip != NULL)
	{
		List	   *clauses = NIL;
		Cost		spc_random;
		double		sel;
		double		rows;
		double		pages;
		Cost		cpu;

		SIFT_LINEAR_WALK(ic_w, list_length(ip->indexclauses));
		foreach_node(IndexClause, ic, ip->indexclauses)
		{
			SIFT_WALK_STEP(ic_w);
			clauses = lappend(clauses, ic->rinfo);
		}
		sel = clauselist_selectivity(root, clauses, rel->relid, JOIN_INNER, NULL);
		list_free(clauses);
		rows = clamp_row_est(sel * rel->tuples);
		pages = index_pages_fetched(rows, rel->pages, (double) ip->indexinfo->pages, root);
		get_tablespace_page_costs(rel->reltablespace, &spc_random, NULL);
		cpu = ((SIFT_INDEX_DESCENT_OPS + collate_ops(p)) + Min(rows, Max((double) rel->pages, 1.0)) * SIFT_HEAP_VISIT_OPS) * cpu_operator_cost +
			rows * (cpu_index_tuple_cost + cpu_tuple_cost + rel->baserestrictcost.per_tuple);
		best = Min(best, cpu + pages * spc_random);
	}
	return best;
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

Cost
sift_agg_probe_run_cost(const Path *inner)
{
	const Path *probe = probe_of(inner);
	const IndexPath *ip;
	double		descents;

	if (probe == NULL)
		return -1;
	ip = btree_scan_of(probe);
	descents = ip != NULL ? in_list_keys(ip) : 1.0;
	return cached_index_cost(probe, Min(inner->rows, probe->rows), descents) +
		(descents > 1 ? descents * (cpu_index_tuple_cost + cpu_tuple_cost) : 0) +
		(probe != inner ? SIFT_SUBSELECT_RUN_OPS * cpu_operator_cost : 0);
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
rel_class_info(Oid relid, Oid *relam_out, double *pages_out, double *tuples_out, Oid *tblspc_out)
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
	if (tuples_out != NULL)
		*tuples_out = (double) rd->reltuples;
	if (tblspc_out != NULL)
		*tblspc_out = rd->reltablespace;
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

/*
 * Compute selectivity of quals on a single finished Plan scan relation using
 * PostgreSQL's own clauselist_selectivity() over a minimal PlannerInfo.
 */
static Selectivity
plan_qual_selectivity(const PlannedStmt *stmt, Index scanrelid, Oid relid,
					  List *quals, double *reltuples_out)
{
	HeapTuple		reltup = SearchSysCache1(RELOID, ObjectIdGetDatum(relid));
	Form_pg_class	rd;
	PlannerGlobal	glob = {0};
	PlannerInfo		root = {0};
	Query			parse = {0};
	RelOptInfo		rel = {0};
	Selectivity		sel;

	if (!HeapTupleIsValid(reltup))
	{
		*reltuples_out = 0.0;
		return 1.0;
	}
	rd = (Form_pg_class) GETSTRUCT(reltup);
	*reltuples_out = Max((double) rd->reltuples, 0.0);
	rel.type = T_RelOptInfo;
	rel.reloptkind = RELOPT_BASEREL;
	rel.relid = scanrelid;
	rel.relids = bms_make_singleton(scanrelid);
	rel.rtekind = RTE_RELATION;
	rel.tuples = *reltuples_out;
	rel.pages = (BlockNumber) Max(rd->relpages, 1);
	ReleaseSysCache(reltup);

	glob.type = T_PlannerGlobal;
	parse.type = T_Query;
	parse.rtable = stmt->rtable;
	root.type = T_PlannerInfo;
	root.glob = &glob;
	root.parse = &parse;
	root.simple_rel_array_size = scanrelid + 1;
	root.simple_rel_array = palloc0_array(RelOptInfo *, root.simple_rel_array_size);
	root.simple_rte_array = palloc0_array(RangeTblEntry *, root.simple_rel_array_size);
	root.simple_rel_array[scanrelid] = &rel;
	root.simple_rte_array[scanrelid] = rt_fetch(scanrelid, stmt->rtable);

	sel = clauselist_selectivity(&root, quals, scanrelid, JOIN_INNER, NULL);
	bms_free(rel.relids);
	pfree(root.simple_rel_array);
	pfree(root.simple_rte_array);
	return sel;
}

/*
 * Return true if indexid is a non-partial unique index and indexqual has at
 * least one equality/qual per key column, bounding fetched tuples to <= 1.
 */
static bool
index_is_unique_full_eq(Oid indexid, const List *indexqual)
{
	HeapTuple		htup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(indexid));
	Form_pg_index	idx;
	bool			ok;

	if (!HeapTupleIsValid(htup))
		return false;
	idx = (Form_pg_index) GETSTRUCT(htup);
	ok = idx->indisunique && idx->indimmediate &&
		idx->indnkeyatts > 0 && list_length(indexqual) == idx->indnkeyatts &&
		heap_attisnull(htup, Anum_pg_index_indpred, NULL);
	ReleaseSysCache(htup);
	return ok;
}

/*
 * Estimate the per-row qual cost and pre-filter rows fetched by a btree probe
 * plan node (BitmapHeapScan, IndexScan, or IndexOnlyScan). Post-filter
 * scan->plan_rows can be 100x smaller than the tuples actually fetched from
 * the index and checked against scan->qual.
 */
static double
plan_probe_fetch_rows(const PlannedStmt *stmt, const Plan *scan, Oid relid, Oid indexid,
					  Cost *per_row_qual_out)
{
	double		fetch_rows = scan->plan_rows;
	Cost		per_row_qual = 0.0;

	if (scan->qual != NIL)
	{
		QualCost	qcost = {0, 0};

		cost_qual_eval_node(&qcost, (Node *) scan->qual, NULL);
		per_row_qual = qcost.per_tuple;
	}
	if (IsA(scan, BitmapHeapScan) && scan->lefttree != NULL && IsA(scan->lefttree, BitmapIndexScan))
		fetch_rows = Max(fetch_rows, scan->lefttree->plan_rows);
	else if ((IsA(scan, IndexScan) || IsA(scan, IndexOnlyScan)) && scan->qual != NIL)
	{
		const List *indexqual = IsA(scan, IndexScan)
			? ((const IndexScan *) scan)->indexqual
			: ((const IndexOnlyScan *) scan)->indexqual;

		if (!index_is_unique_full_eq(indexid, indexqual))
		{
			double		reltuples = 0.0;
			Selectivity	sel = plan_qual_selectivity(stmt, ((const Scan *) scan)->scanrelid,
													relid, scan->qual, &reltuples);
			double		est = sel > 0.0 ? scan->plan_rows / sel : reltuples;

			if (reltuples > 0.0)
				est = Min(est, reltuples);
			fetch_rows = Max(fetch_rows, clamp_row_est(est));
		}
	}
	if (per_row_qual_out != NULL)
		*per_row_qual_out = per_row_qual;
	return fetch_rows;
}

static Cost
plan_cached_probe_run_cost(const PlannedStmt *stmt, const Plan *inner)
{
	const Plan *scan = plan_under_wrappers(inner, 0);
	Oid			indexid = InvalidOid;
	Oid			relid = InvalidOid;
	Index		scanrelid = 0;
	Oid			idx_am = InvalidOid;
	double		pages = 1.0;
	double		reltuples = 0.0;
	Oid			tblspc = InvalidOid;
	double		fetch_rows;
	Cost		per_row_qual = 0.0;
	Cost		probe;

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
	if (!rel_class_info(indexid, &idx_am, NULL, NULL, NULL) || idx_am != BTREE_AM_OID)
		return -1;
	if (probe_decodes(indexid))
		return scan->total_cost + (scan != inner ? SIFT_SUBSELECT_RUN_OPS * cpu_operator_cost : 0.0);
	if (scanrelid == 0 || scanrelid > (Index) list_length(stmt->rtable))
		return -1;
	relid = rt_fetch(scanrelid, stmt->rtable)->relid;
	if (!rel_class_info(relid, NULL, &pages, &reltuples, &tblspc))
		return -1;
	fetch_rows = plan_probe_fetch_rows(stmt, scan, relid, indexid, &per_row_qual);
	probe = cached_probe_cost(pages, fetch_rows, 1.0, scan->total_cost, 0.0, per_row_qual);
	if (reltuples > 0.0 && fetch_rows > 0.0)
	{
		Cost		spc_random = random_page_cost;

		get_tablespace_page_costs(tblspc, &spc_random, NULL);
		probe = Min(probe + Min(pages, pages * (fetch_rows / reltuples)) * spc_random, scan->total_cost);
	}
	return probe + (scan != inner ? SIFT_SUBSELECT_RUN_OPS * cpu_operator_cost : 0.0);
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
	if (IsA(plan, CustomScan))
	{
		const CustomScan *cs = (const CustomScan *) plan;

		if (sift_has_agg_spec(cs))
		{
			SiftAggSpec *spec = cs->custom_private != NIL ? sift_agg_spec_unpack(cs->custom_private, NULL) : NULL;

			if (spec != NULL && spec->ext != NULL && spec->ext->unnest && spec->ext->elem.group_leaf >= 0 && !spec->ext->elem.image)
			{
				const SiftCardStatsView *v = sift_agg_rel_card_view(spec->relid, spec->is_table);
				const SiftColCardStats *col = v != NULL ? sift_card_col(v, (uint32) spec->ext->elem.group_leaf) : NULL;

				if (col != NULL && col->total_rows > 0)
					return sift_card_mean(col) * (1.0 - (double) col->null_rows / col->total_rows);
			}
		}
		foreach_ptr(Plan, child, cs->custom_plans)
		{
			const double f = rewritten_unnest_fanout(child);

			if (f > 0.0)
				return f;
		}
	}
	if (IsA(plan, SubqueryScan))
	{
		const double f = rewritten_unnest_fanout(((const SubqueryScan *) plan)->subplan);

		if (f > 0.0)
			return f;
	}
	if (IsA(plan, Append) || IsA(plan, MergeAppend))
	{
		const List *plans = IsA(plan, Append) ? ((const Append *) plan)->appendplans : ((const MergeAppend *) plan)->mergeplans;

		foreach_ptr(Plan, child, plans)
		{
			const double f = rewritten_unnest_fanout(child);

			if (f > 0.0)
				return f;
		}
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

static bool
cte_scan_source_att(const Plan *node, AttrNumber attno, int depth, int *cte_id_out, AttrNumber *cte_att_out)
{
	const TargetEntry *te;

	if (node == NULL || depth >= 16 || node->qual != NIL || attno <= 0 || attno > list_length(node->targetlist))
		return false;
	te = list_nth_node(TargetEntry, node->targetlist, attno - 1);
	if (te->expr == NULL || !IsA(te->expr, Var))
		return false;
	if (IsA(node, CteScan))
	{
		*cte_id_out = ((const CteScan *) node)->ctePlanId;
		*cte_att_out = ((const Var *) te->expr)->varattno;
		return true;
	}
	if (IsA(node, Hash) || IsA(node, Sort) || IsA(node, Unique) ||
		IsA(node, Material) || IsA(node, Memoize) || IsA(node, Agg))
		return cte_scan_source_att(node->lefttree, ((const Var *) te->expr)->varattno, depth + 1, cte_id_out, cte_att_out);
	return false;
}

/*
 * PostgreSQL treats two scans of the same materialized CTE (e.g. a scope CTE joined and also referenced in IN (SELECT id FROM s)) as independent inputs, severely underestimating
 * the self-join cardinality and causing cached-probe equivalence pricing to underprice an outer NestLoop over it.
 */
static bool
same_cte_self_join(const Plan *node)
{
	const Join *j;
	const List *clauses;
	int			cte_id = -1;

	if (!IsA(node, HashJoin) && !IsA(node, MergeJoin))
		return false;
	j = (const Join *) node;
	if ((j->jointype != JOIN_INNER && j->jointype != JOIN_SEMI) || j->joinqual != NIL || node->qual != NIL)
		return false;
	clauses = IsA(node, HashJoin) ? ((const HashJoin *) node)->hashclauses : ((const MergeJoin *) node)->mergeclauses;
	if (clauses == NIL)
		return false;
	foreach_ptr(Node, c, clauses)
	{
		const OpExpr *op;
		const Var  *lv,
				   *rv;
		AttrNumber	out_att,
					in_att,
					l_att = InvalidAttrNumber,
					r_att = InvalidAttrNumber;
		int			l_cte = -1,
					r_cte = -1;

		if (!IsA(c, OpExpr))
			return false;
		op = (const OpExpr *) c;
		if (list_length(op->args) != 2 || !IsA(linitial(op->args), Var) || !IsA(lsecond(op->args), Var))
			return false;
		lv = (const Var *) linitial(op->args);
		rv = (const Var *) lsecond(op->args);
		if (lv->varno == OUTER_VAR && rv->varno == INNER_VAR)
		{
			out_att = lv->varattno;
			in_att = rv->varattno;
		}
		else if (lv->varno == INNER_VAR && rv->varno == OUTER_VAR)
		{
			out_att = rv->varattno;
			in_att = lv->varattno;
		}
		else
			return false;
		if (!cte_scan_source_att(node->lefttree, out_att, 0, &l_cte, &l_att) ||
			!cte_scan_source_att(node->righttree, in_att, 0, &r_cte, &r_att) ||
			l_cte != r_cte || l_att != r_att || (cte_id >= 0 && l_cte != cte_id))
			return false;
		cte_id = l_cte;
	}
	return cte_id >= 0;
}

static double
plan_cte_scan_est_rows(const PlannedStmt *stmt, const Plan *node)
{
	const CteScan *cs;
	const Plan *sub;
	const Plan *inner;
	double		est;

	if (stmt == NULL || node == NULL || !IsA(node, CteScan))
		return 0.0;
	cs = (const CteScan *) node;
	if (cs->ctePlanId <= 0 || cs->ctePlanId > list_length(stmt->subplans))
		return node->plan_rows;
	sub = (const Plan *) list_nth(stmt->subplans, cs->ctePlanId - 1);
	if (sub == NULL)
		return node->plan_rows;
	est = node->plan_rows;
	/*
	 * When a materialized scope CTE joins an entity table against an IN-subquery union
	 * (SemiJoin/HashSemiJoin/NestLoop over an Append/Unique/HashAggregate of membership
	 * scans), PostgreSQL can collapse the outer CteScan estimate to 1 row even though the
	 * membership subplan itself estimates the eligible entity set. Derive the row floor
	 * from the membership subplan's estimated rows bounded by the outer table rows.
	 */
	inner = sub->righttree;
	if (inner != NULL && sub->lefttree != NULL)
	{
		const bool	is_semi = (IsA(sub, MergeJoin) || IsA(sub, HashJoin) || IsA(sub, NestLoop)) &&
							  ((const Join *) sub)->jointype == JOIN_SEMI;

		while (inner != NULL && inner->lefttree != NULL &&
			   (IsA(inner, Hash) || IsA(inner, Sort) || IsA(inner, Material)))
			inner = inner->lefttree;
		if (inner != NULL && inner->plan_rows > est &&
			(IsA(inner, Unique) || IsA(inner, Agg) ||
			 (is_semi && (IsA(inner, IndexOnlyScan) || IsA(inner, IndexScan) || IsA(inner, BitmapHeapScan)))))
		{
			const double mem_rows = inner->plan_rows;
			const double tbl_rows = sub->lefttree->plan_rows;

			if (tbl_rows > 0.0)
				est = Max(est, Min(mem_rows, tbl_rows));
		}
	}
	return est;
}

static Cost
plan_equiv_cost(const PlannedStmt *stmt, const Plan *node, double unnest_fanout, double *row_scale, double *eff_rows, bool *has_probe)
{
	*row_scale = 1.0;
	*eff_rows = node != NULL ? node->plan_rows : 0.0;
	*has_probe = false;
	if (node == NULL)
		return 0.0;
	if (IsA(node, CteScan))
	{
		*eff_rows = plan_cte_scan_est_rows(stmt, node);
		if (node->plan_rows > 0.0)
			*row_scale = *eff_rows / node->plan_rows;
		return node->total_cost;
	}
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
				bool		op = false;
				const Cost	oc = plan_equiv_cost(stmt, outer, unnest_fanout, &os, &orows, &op);
				const double probe_rows = Max(node->plan_rows * os, orows * inner->plan_rows);
				const Cost	equiv = oc + orows * run + probe_rows * cpu_tuple_cost;

				*row_scale = os;
				*eff_rows = probe_rows;
				*has_probe = true;
				return Min(equiv, node->total_cost);
			}
		}
		if (outer != NULL && inner != NULL && unnest_fanout > 0.0 && IsA(inner, FunctionScan) &&
			inner->plan_rows > unnest_fanout && is_lateral_jsonb_unnest(stmt, (const FunctionScan *) inner))
		{
			double		os = 1.0,
						orows = 0.0;
			bool		op = false;
			const Cost	oc = plan_equiv_cost(stmt, outer, unnest_fanout, &os, &orows, &op);

			if (op)
			{
				const double eff_pairs = orows * unnest_fanout;
				const Cost	call_cost = orows * inner->total_cost + eff_pairs * cpu_tuple_cost;

				*eff_rows = eff_pairs;
				*row_scale = Min(eff_pairs / Max(node->plan_rows, 1.0), 1.0);
				*has_probe = true;
				return Min(oc + call_cost, node->total_cost);
			}
		}
	}
	if (IsA(node, SubqueryScan))
	{
		const Plan *sub = ((const SubqueryScan *) node)->subplan;
		double		ss = 1.0,
					srows = 0.0;
		bool		sp = false;
		const Cost	sc = plan_equiv_cost(stmt, sub, unnest_fanout, &ss, &srows, &sp);
		const Cost	own = Max(node->total_cost - (sub != NULL ? sub->total_cost : 0.0), 0.0);

		*row_scale = ss;
		*eff_rows = srows;
		*has_probe = sp;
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
		bool		any_probe = false;

		foreach_ptr(Plan, child, plans)
		{
			double		cs = 1.0,
						crows = 0.0;
			bool		cp = false;

			sum += plan_equiv_cost(stmt, child, unnest_fanout, &cs, &crows, &cp);
			raw += child->total_cost;
			w_rows += child->plan_rows;
			s_rows += child->plan_rows * cs;
			e_rows += crows;
			any_probe = any_probe || cp;
		}
		*row_scale = w_rows > 0.0 ? s_rows / w_rows : 1.0;
		*eff_rows = e_rows;
		*has_probe = any_probe;
		return Min(sum + Max(node->total_cost - raw, 0.0) * (*row_scale), node->total_cost);
	}
	{
		double		ls = 1.0,
					rs = 1.0,
					lrows = 0.0,
					rrows = 0.0;
		bool		lp = false,
					rp = false;
		const Cost	lc = plan_equiv_cost(stmt, node->lefttree, unnest_fanout, &ls, &lrows, &lp);
		const Cost	rc = plan_equiv_cost(stmt, node->righttree, unnest_fanout, &rs, &rrows, &rp);
		const Cost	raw = (node->lefttree != NULL ? node->lefttree->total_cost : 0.0) +
			(node->righttree != NULL ? node->righttree->total_cost : 0.0);
		const Cost	own = Max(node->total_cost - raw, 0.0);

		*row_scale = ls * rs;
		*eff_rows = node->plan_rows * (*row_scale);
		if (same_cte_self_join(node))
			*eff_rows = Max(*eff_rows, Min(lrows, rrows));
		*has_probe = lp || rp;
		return Min(lc + rc + own * (*row_scale), node->total_cost);
	}
}

Cost
sift_agg_plan_equiv_cost(const PlannedStmt *plain, const PlannedStmt *rewritten)
{
	double		scale = 1.0,
				eff_rows = 0.0;
	bool		has_probe = false;
	const double fanout = rewritten != NULL ? rewritten_unnest_fanout(rewritten->planTree) : -1.0;

	if (plain == NULL || plain->planTree == NULL)
		return 0.0;
	return plan_equiv_cost(plain, plain->planTree, fanout, &scale, &eff_rows, &has_probe);
}

/* a ranks with or before b as PostgreSQL ranks paths: fewer nodes an enable_ setting disabled, then a cost no higher within the given fuzz */
bool
sift_agg_plan_no_costlier(const Plan *a, const Plan *b, double fuzz)
{
	double		ca,
				cb;
	const int	da = sift_plan_disabled(a, &ca),
				db = sift_plan_disabled(b, &cb);

	return da != db ? da < db : ca <= cb * fuzz;
}

bool
sift_agg_plan_no_costlier_plain(const PlannedStmt *rewritten, const PlannedStmt *plain, double fuzz, double *plain_cost)
{
	double		ca,
				cb;
	const int	da = sift_plan_disabled(rewritten->planTree, &ca),
				db = sift_plan_disabled(plain->planTree, &cb);
	MemoryContext scratch, old;

	if (da != db)
	{
		if (plain_cost != NULL)
			*plain_cost = cb;
		return da < db;
	}
	if (db == 0)
	{
		/* the equivalent-cost walk builds per-node scratch the planner would otherwise keep until the statement ends */
		scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift cost compare");
		old = MemoryContextSwitchTo(scratch);
		cb = Min(cb, sift_agg_plan_equiv_cost(plain, rewritten));
		MemoryContextSwitchTo(old);
		MemoryContextDelete(scratch);
	}
	if (plain_cost != NULL)
		*plain_cost = cb;
	return ca <= cb * fuzz;
}
