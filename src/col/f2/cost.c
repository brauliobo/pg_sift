/*
 * col/f2/cost.c - the cost of a scan of an index of format major 2. The marks of the key order and the zones of the time column leave only the granules that can hold a row of the quals, so the scan
 * reads the share of the index they leave, decodes the columns of its filters first and the others only for the rows that survive them, and returns the addresses of the rows that pass them in the order
 * of the addresses, so that the heap is read in order. Its inputs are what PostgreSQL itself has for the quals (the statistics of the table, never the counts the parts folded of rows a role may not see),
 * and its price is in the cost parameters of PostgreSQL (col/f2/cost_model.h). An index-only scan also forms a tuple of the returned columns for each row it returns (col/f2/scan/ret.c), which costs as
 * much as the executor reading a heap tuple does. An equality or a short list on an integer, uuid or text column that is not the lead of the key is priced by its point directory (a key of several columns is asked by as many
 * lookups as the product of their values, never fewer than its fewest column, so the cheapest column prices it).
 */
#include "postgres.h"

#include "access/sysattr.h"
#include "nodes/bitmapset.h"
#include "nodes/nodeFuncs.h"
#include "nodes/pathnodes.h"
#include "optimizer/cost.h"
#include "optimizer/pathnode.h"
#include "catalog/pg_type_d.h"
#include "optimizer/optimizer.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"

#include "access/genam.h"
#include "col/am.h"
#include "col/am/preds.h"
#include "col/f2/cache.h"
#include "col/f2/f2.h"
#include "col/api/rel.h"
#include "col/f2/meta.h"
#include "col/f2/point_dir.h"
#include "col/f2/cost_model.h"
#include "col/f2/agg/bridge.h"
#include "core/bounds.h"
#include "core/limits.h"
#include "col/f2/scan/ord_stream.h"
#include "agg/cost/card.h"
#include "core/sift.h"
#include "catalog/pg_statistic.h"
#include "access/stratnum.h"
#include "nodes/makefuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/paths.h"
#include "optimizer/plancat.h"
#include "parser/parsetree.h"
#include "storage/bufmgr.h"
#include "utils/syscache.h"

#define F2_RETURN_ROW_FACTOR	3.0
#define F2_SCATTERED_IN_MIN		16.0

/* the clauses of the index scan on one column of the index */
static List *
clauses_on(const IndexPath *path, int col)
{
	List	   *l = NIL;

	foreach_node(IndexClause, ic, path->indexclauses)
		if (ic->indexcol == col)
			l = lappend(l, ic->rinfo);
	return l;
}

/* the selectivity of the clauses on the leading columns of leaves that all have one; 1 when the first has none */
static double
prefix_selectivity(PlannerInfo *root, const IndexPath *path, const SiftColSchema *schema, const uint16 *leaves, int n)
{
	List	   *prefix = NIL;

	for (int i = 0; i < n; i++)
	{
		List	   *c = clauses_on(path, schema->cols[leaves[i]].attno - 1);

		if (c == NIL)
			break;
		prefix = list_concat(prefix, c);
	}
	return prefix == NIL ? 1.0 : clauselist_selectivity(root, prefix, path->indexinfo->rel->relid, JOIN_INNER, NULL);
}

/* the share of the parts the window of the time columns leaves: the more selective of the two */
static double
time_selectivity(PlannerInfo *root, const IndexPath *path, const SiftColRel *r, const SiftF2Rel *f)
{
	double		sel = 1.0;

	for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
	{
		const uint16 leaf = (uint16) (f->spec.time_cols[s] - 1);

		if (f->spec.time_cols[s] > 0)
			sel = Min(sel, prefix_selectivity(root, path, r->schema, &leaf, 1));
	}
	return sel;
}

static bool
row_type(Oid type)
{
	return type == INT2OID || type == INT4OID || type == INT8OID || type == DATEOID || type == TIMESTAMPOID || type == TIMESTAMPTZOID;
}

/* A null test reads the validity bits. Integer comparisons run in the codec; IN searches are priced separately. */
static double
filter_ops(PlannerInfo *root, const IndexOptInfo *index, int col, const List *clauses, List **lists)
{
	const Node *expr = (Node *) list_nth_node(TargetEntry, index->indextlist, col)->expr;
	const bool	integer = row_type(exprType(expr));
	const Oid	family = index->opfamily[col];
	List	   *in = NIL;
	bool		single = false;
	double		ops = 0.0;

	foreach_node(RestrictInfo, ri, clauses)
	{
		const Expr *clause = ri->clause;

		if (IsA(clause, NullTest))
			ops = Max(ops, 1.0 / 64.0);
		else if (integer && IsA(clause, OpExpr) && get_op_opfamily_strategy(((const OpExpr *) clause)->opno, family) == BTEqualStrategyNumber)
			single = true;
		else if (integer && IsA(clause, ScalarArrayOpExpr) && IsA(lsecond(((const ScalarArrayOpExpr *) clause)->args), Const) &&
					 ((const ScalarArrayOpExpr *) clause)->useOr && get_op_opfamily_strategy(((const ScalarArrayOpExpr *) clause)->opno, family) == BTEqualStrategyNumber)
		{
			if (estimate_array_length(root, (Node *) lsecond(((const ScalarArrayOpExpr *) clause)->args)) <= 1)
				single = true;
			else
				in = lappend(in, ri);
		}
		else
			ops = 2.0;
	}
	if (single)
		return Max(ops, 1.0);
	*lists = list_concat(*lists, in);
	return ops;
}

static int
filter_columns(PlannerInfo *root, const IndexPath *path, bool index_only, double *lead, double *ops, List **lists)
{
	const IndexOptInfo *index = path->indexinfo;
	int			n = 0;

	*lead = 1.0;
	*ops = 0.0;
	for (int c = 0; c < index->ncolumns; c++)
	{
		List	   *l = clauses_on(path, c);

		if (l == NIL)
			continue;
		n++;
		const double filter = filter_ops(root, index, c, l, lists);

		*ops += index_only ? 2.0 : filter;
		*lead = Min(*lead, clauselist_selectivity(root, l, index->rel->relid, JOIN_INNER, NULL));
	}
	return n;
}

/* Whether the point directory keys a column of this type: an integer, a date or a time, a uuid, a text whose collation compares bytes */
static bool
point_type(Oid typid, Oid collid)
{
	switch (typid)
	{
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case DATEOID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
		case UUIDOID:
			return true;
		case TEXTOID:
		case VARCHAROID:
			return !OidIsValid(collid) || get_collation_isdeterministic(collid);
		default:
			return false;
	}
}

/* the columns an index-only scan returns that no clause of the scan reads: the scan decodes them for the rows that pass the filters */
static int
returned_columns(const IndexPath *path)
{
	const IndexOptInfo *index = path->indexinfo;
	Bitmapset  *used = NULL;
	int			n = 0;

	if (path->path.pathtype != T_IndexOnlyScan)
		return 0;
	pull_varattnos((Node *) index->rel->reltarget->exprs, index->rel->relid, &used);
	foreach_node(RestrictInfo, ri, index->rel->baserestrictinfo)
		pull_varattnos((Node *) ri->clause, index->rel->relid, &used);
	for (int c = 0; c < index->ncolumns; c++)
		if (index->indexkeys[c] != 0 && clauses_on(path, c) == NIL &&
			bms_is_member(index->indexkeys[c] - FirstLowInvalidHeapAttributeNumber, used))
			n++;
	return n;
}

/* The values an equality or a short list asks of the column expr of an index a point directory answers from three pages each (at most the pages of the index); 0 for any other qual */
static int
point_values(const IndexClause *ic, const Node *expr)
{
	const Node *clause = (const Node *) ic->rinfo->clause;
	uint32		nvals = 0;

	if (!point_type(exprType(expr), exprCollation(expr)))
		return 0;
	if (IsA(clause, OpExpr) && get_oprrest(((const OpExpr *) clause)->opno) == F_EQSEL)
		nvals = 1;
	else if (IsA(clause, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) clause)->useOr && get_oprrest(((const ScalarArrayOpExpr *) clause)->opno) == F_EQSEL)
		nvals = sift_agg_const_array_len(lsecond(((const ScalarArrayOpExpr *) clause)->args));
	return nvals <= sift_limit(point_values, SIFT_POINT_MAX_VALUES) ? nvals : 0;
}

/* Whether a part keeps a directory of the key of the columns exprs: its build keeps one when a sample of the rows of the part holds a quarter of them distinct (col/f2/point_dir.c key_qualifies) */
static bool
point_keyed(PlannerInfo *root, const IndexOptInfo *index, List *exprs)
{
	const double rows = Max(index->rel->tuples, 1.0);

	return sift_card_ndv(estimate_num_groups(root, exprs, rows, NULL, NULL), rows, SIFT_POINT_SAMPLE) >= SIFT_POINT_SAMPLE / 4;
}

/*
 * The lookups of the directory the clauses ask, 0 when it keeps no key of theirs: the values of the clause that asks the fewest among the columns that are keys alone, else the product of the values of
 * the columns that are one key together; the column that leads the key of the index (lead, or -1) has its marks instead
 */
static int
point_lookups(PlannerInfo *root, const IndexPath *path, int lead)
{
	const IndexOptInfo *index = path->indexinfo;
	List	   *exprs = NIL;
	double		product = 1;
	int			fewest = 0;

	foreach_node(IndexClause, ic, path->indexclauses)
	{
		Node	   *expr = (Node *) list_nth_node(TargetEntry, index->indextlist, ic->indexcol)->expr;
		const int	nvals = ic->indexcol == lead ? 0 : point_values(ic, expr);

		if (nvals == 0)
			continue;
		if ((fewest == 0 || nvals < fewest) && point_keyed(root, index, list_make1(expr)))
			fewest = nvals;
		exprs = lappend(exprs, expr);
		product *= nvals;
	}
	if (fewest == 0 && list_length(exprs) > 1 && list_length(exprs) <= sift_limit(point_comp, SIFT_POINT_MAX_COMP) && product <= sift_limit(point_values, SIFT_POINT_MAX_VALUES) && point_keyed(root, index, exprs))
		return (int) product;
	return fewest;
}

/* the scan reads the directory of each value, then the granules its rows are in; the pages of a loop are those of the loops before it: what a later loop reads is what index_pages_fetched says the cache does not hold */
static void
point_cost(PlannerInfo *root, const IndexOptInfo *index, double loop_count, double tuples, double sel, int lookups, double share, Cost *startup, Cost *total, double *pages)
{
	const double granules = Max(tuples / SIFT_GRANULE_ROWS, 1),
				touched = Min(granules, Max(tuples * sel, 1)),
				directory = Min(lookups * 3.0, *pages),
				read = directory + touched * (*pages / granules) * share;
	double		io_reuse = 1.0;

	if (loop_count > 1.0)
		io_reuse = sift_cost_clamp(index_pages_fetched(read * loop_count, Max(index->pages, 1), Max((double) index->pages, 1.0), root) / (read * loop_count), 0.02, 1.0);
	*total = read * random_page_cost * io_reuse + cpu_operator_cost * touched * SIFT_GRANULE_ROWS;
	*startup = Min(directory * random_page_cost * io_reuse, *total);
	*pages = touched * *pages / granules;
}

/* The correlation of the leading key column with the order of the rows of the heap, as the statistics of the table have it (what the rows of an ordered scan cost to fetch depends on it) */
static double
lead_correlation(PlannerInfo *root, const IndexOptInfo *index)
{
	const RangeTblEntry *rte = planner_rt_fetch(index->rel->relid, root);
	HeapTuple	stats = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(rte->relid), Int16GetDatum(index->indexkeys[0]), BoolGetDatum(rte->inh));
	AttStatsSlot slot;
	const Oid	less = get_opfamily_member(index->sortopfamily[0], index->opcintype[0], index->opcintype[0], BTLessStrategyNumber);
	double		corr = 0.0;

	if (!HeapTupleIsValid(stats))
		return corr;
	if (get_attstatsslot(&slot, stats, STATISTIC_KIND_CORRELATION, less, ATTSTATSSLOT_NUMBERS))
	{
		corr = slot.nnumbers == 1 ? slot.numbers[0] : 0.0;
		free_attstatsslot(&slot);
	}
	ReleaseSysCache(stats);
	return index->reverse_sort[0] ? -corr : corr;
}

/* Scattered IN list on the leading key column hits granules at rate 1 - (1 - sel)^granule_rows */
static double
scattered_in_mark(PlannerInfo *root, const IndexPath *path, const SiftColSchema *schema, uint16 lead_leaf,
				  double f_mark, double parts_surv, double total_granules)
{
	const int	lead_col = schema->cols[lead_leaf].attno - 1;
	const Oid	family = path->indexinfo->opfamily[lead_col];
	List	   *lead_clauses = clauses_on(path, lead_col);
	double		max_in = 0.0;
	bool		has_eq = false;
	bool		has_in = false;

	foreach_node(RestrictInfo, ri, lead_clauses)
	{
		const Expr *clause = ri->clause;

		if (IsA(clause, OpExpr) && get_op_opfamily_strategy(((const OpExpr *) clause)->opno, family) == BTEqualStrategyNumber)
			has_eq = true;
		else if (IsA(clause, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) clause)->useOr &&
				 get_op_opfamily_strategy(((const ScalarArrayOpExpr *) clause)->opno, family) == BTEqualStrategyNumber)
		{
			const Node *arr = (const Node *) lsecond(((const ScalarArrayOpExpr *) clause)->args);
			double		nvals = IsA(arr, Const) ? (double) sift_agg_const_array_len(arr) :
								(double) estimate_array_length(root, (Node *) arr);

			if (nvals > F2_SCATTERED_IN_MIN)
			{
				has_in = true;
				max_in = Max(max_in, nvals);
			}
		}
	}
	if (!has_in || has_eq)
		return f_mark;
	{
		const double hit = sift_scattered_in_hit(f_mark);
		const double sorted_cap = (max_in * Max(parts_surv, 1.0)) / Max(total_granules, 1.0) + f_mark;

		return Max(f_mark, Min(hit, sorted_cap));
	}
}

static bool
count_parts(Relation rel pg_attribute_unused(), const SiftPartitionEntry *entry, void *arg)
{
	*(uint64 *) arg += entry->nparts;
	return false;
}

#define COST_PART_CACHE_SIZE	32

typedef struct CostPartCacheEntry
{
	RelFileLocator locator;
	uint64		manifest;
	uint64		parts;
	bool		valid;
} CostPartCacheEntry;

static uint64
cost_part_count(Relation rel, uint64 version)
{
	static CostPartCacheEntry ring[COST_PART_CACHE_SIZE];
	static int	next_slot;
	uint64		count = 0;

	for (int i = 0; i < COST_PART_CACHE_SIZE; i++)
		if (ring[i].valid && ring[i].manifest == version && RelFileLocatorEquals(ring[i].locator, rel->rd_locator))
			return ring[i].parts;
	if (!sift_plan_cache_nparts(rel, version, &count))
		(void) sift_manifest_any_partition(rel, count_parts, &count);
	for (int i = 0; i < COST_PART_CACHE_SIZE; i++)
		if (ring[i].valid && RelFileLocatorEquals(ring[i].locator, rel->rd_locator))
		{
			ring[i].manifest = version;
			ring[i].parts = count;
			return count;
		}
	ring[next_slot] = (CostPartCacheEntry) {.locator = rel->rd_locator,.manifest = version,.parts = count,.valid = true};
	next_slot = (next_slot + 1) % COST_PART_CACHE_SIZE;
	return count;
}

void
sift_f2_amcostestimate(PlannerInfo *root, IndexPath *path, double loop_count, Cost *indexStartupCost, Cost *indexTotalCost, Selectivity *indexSelectivity, double *indexCorrelation,
					   double *indexPages)
{
	IndexOptInfo *index = path->indexinfo;
	List	   *lists = NIL;
	const Selectivity sel = sift_col_handed_sel(root, path, true);
	Relation	rel = index_open(index->indexoid, AccessShareLock);
	const SiftShmIndexMeta meta = sift_f2_manifest_meta_plan(rel);
	const SiftColRel *r = sift_col_plan_rel(rel);
	const SiftF2Rel *f = sift_f2_rel(rel);
	const RangeTblEntry *rte = planner_rt_fetch(index->rel->relid, root);
	const bool	secured = rte->securityQuals != NIL || rte->security_barrier;
	const SiftCardStatsView *view = secured ? NULL : sift_f2_agg_card_view(index->indexoid, false);
	double		rows = view != NULL && view->total_live_rows > 0 ? (double) view->total_live_rows : Max((double) meta.total_rows - (double) meta.total_dead, 1.0);
	const double f_time = time_selectivity(root, path, r, f);
	double		f_mark = f->nkey > 0 ? prefix_selectivity(root, path, r->schema, f->key_cols, f->nkey) : 1.0;
	const bool	index_only = path->path.pathtype == T_IndexOnlyScan;
	const int	lookups = rows >= SIFT_POINT_MIN_ROWS ? point_lookups(root, path, f->nkey > 0 ? r->schema->cols[f->key_cols[0]].attno - 1 : -1) : 0;
	double		lead;
	Selectivity eff_sel = sel;
	SiftScanCostIn in = {.seq_page_cost = seq_page_cost,.random_page_cost = random_page_cost,.shared_buffers = (double) NBuffers,
		.cpu_operator_cost = cpu_operator_cost,.cpu_index_tuple_cost = cpu_index_tuple_cost,.block_size = BLCKSZ,.total_rows = rows,
		.total_bytes = view != NULL && view->total_bytes > 0 ? (double) view->total_bytes : Max((double) meta.total_bytes, 1.0),
		.total_granules = view != NULL && view->total_granules > 0 ? (double) view->total_granules : Max(ceil(rows / SIFT_COST_GRANULE_ROWS), 1.0),
		.sel = sel,.io_reuse = 1.0,.index_only = index_only};
	SiftScanCost c;
	const double nparts = view != NULL && view->nfiles > 0 ? (double) view->nfiles : (double) cost_part_count(rel, meta.manifest_version);

	sift_phase_visit(sift_resource_id(core_cache_point, amcostestimate_visits, count));
	in.parts_surv = Max(1.0, ceil(nparts * f_time));
	if (f->nkey > 0)
		f_mark = scattered_in_mark(root, path, r->schema, f->key_cols[0], f_mark, in.parts_surv, in.total_granules);
	if (view != NULL && view->total_live_rows > 0 && path->indexclauses != NIL)
	{
		List	   *iclauses = NIL;
		SiftAggCardQuery cq;
		SiftCardEst est;

		foreach_node(IndexClause, ic, path->indexclauses)
			iclauses = lappend(iclauses, ic->rinfo);
		sift_agg_card_query(iclauses, index->rel->relid, index, &cq);
		if (cq.q.npreds > 0)
		{
			double		f_zone;
			double		part_rows_surv = 0.0;

			sift_card_estimate(view, &cq.q, &est);
			f_zone = est.g_total > 0.0 ? Min(Max(est.g_eff / est.g_total, 1.0 / in.total_granules), 1.0) : 1.0;
			if (est.confidence >= SIFT_AGG_CARD_TRUST)
			{
				double		rest_sel = cq.rest != NIL ? clauselist_selectivity(root, cq.rest, index->rel->relid, JOIN_INNER, NULL) : 1.0;

				eff_sel = Min(Max(est.selectivity * rest_sel, 1.0 / rows), 1.0);
				in.sel = eff_sel;
			}
			if (view->nparts > 0)
			{
				double		surv_parts = 0.0;

				for (uint32 p = 0; p < view->nparts; p++)
					if (view->parts[p].rows > 0)
					{
						part_rows_surv += (double) view->parts[p].rows;
						surv_parts += 1.0;
					}
				if (surv_parts > 0.0)
					in.parts_surv = Max(1.0, ceil(Min(nparts, surv_parts) * Min(f_time, f_zone)));
			}
			else
				part_rows_surv = rows * Min(f_time, f_zone);
			in.f_prune = Min(sift_f_prune(Min(part_rows_surv, rows), rows, f_mark, in.total_granules), f_zone);
		}
		else
			in.f_prune = sift_f_prune(rows * in.parts_surv / Max(nparts, 1), rows, f_mark, in.total_granules);
		list_free(iclauses);
	}
	else
		in.f_prune = sift_f_prune(rows * in.parts_surv / Max(nparts, 1), rows, f_mark, in.total_granules);
	const int	n_filt = filter_columns(root, path, index_only, &lead, &in.filt_ops, &lists);
	in.n_rest = returned_columns(path);
	if (view != NULL && view->ncols > 0)
	{
		double		tot_b = 0.0,
					filt_b = 0.0,
					rest_b = 0.0;

		for (uint32 i = 0; i < view->ncols; i++)
			tot_b += Max(view->cols[i].avg_comp_bytes_row, 1.0);
		for (int col = 0; col < index->ncolumns; col++)
		{
			int			leaf = sift_agg_card_leaf(index, col);
			double		cb = (leaf >= 0 && (uint32) leaf < view->ncols) ? Max(view->cols[leaf].avg_comp_bytes_row, 1.0) : 1.0;

			if (clauses_on(path, col) != NIL)
				filt_b += cb;
		}
		if (in.n_rest > 0 && index->ncolumns > 0)
			rest_b = (tot_b - filt_b) * Min(1.0, (double) in.n_rest / (double) Max(index->ncolumns - n_filt, 1));
		in.filt_share = tot_b > 0.0 ? Min(1.0, Max(filt_b, in.n_rest > 0 ? 0.0 : tot_b / Max(index->ncolumns, 1)) / tot_b) :
			Min(1.0, Max(n_filt, in.n_rest > 0 ? 0 : 1) / (double) Max(index->ncolumns, 1));
		in.rest_share = tot_b > 0.0 ? Min(1.0, rest_b / tot_b) :
			Min(1.0, in.n_rest / (double) Max(index->ncolumns, 1));
	}
	else
	{
		in.filt_share = Min(1.0, Max(n_filt, in.n_rest > 0 ? 0 : 1) / (double) Max(index->ncolumns, 1));
		in.rest_share = Min(1.0, in.n_rest / (double) Max(index->ncolumns, 1));
	}
	in.sel_lead = Max(lead, eff_sel);
	in.rescan = loop_count > 1.0;
	c = sift_scan_cost(&in);
	if (loop_count > 1.0)
	{
		const double pages = Max(c.bytes_read / BLCKSZ, 1.0),
					fetched = index_pages_fetched(pages * loop_count, Max(index->pages, 1), Max((double) index->pages, 1.0), root);

		in.io_reuse = sift_cost_clamp(fetched / (pages * loop_count), 0.02, 1.0);
		c = sift_scan_cost(&in);
	}
	*indexStartupCost = c.startup;
	*indexTotalCost = c.total + (lists == NIL ? 0.0 : sift_agg_in_lists_cost(index, lists) * rows * in.f_prune);
	if (index_only)
		*indexTotalCost += cpu_index_tuple_cost * F2_RETURN_ROW_FACTOR * Max(eff_sel * rows, 1.0);
	*indexSelectivity = eff_sel;
	*indexCorrelation = path->path.pathkeys != NIL && index->sortopfamily != NULL ? lead_correlation(root, index) : 0.0;
	if (path->path.pathkeys != NIL)
		*indexTotalCost += cpu_operator_cost * Max(eff_sel * rows, 1.0) * log2(Max(nparts, 2));
	*indexPages = Max(index->pages, 1);
	if (lookups > 0)
		point_cost(root, index, loop_count, rows, eff_sel, lookups, Min(1.0, Max(list_length(path->indexclauses), 1) / (double) Max(index->ncolumns, 1)), indexStartupCost, indexTotalCost, indexPages);
	index_close(rel, NoLock);
}

/* ---- the order of an index ---- */

/* The planner offers the order of the key columns of an index only when its scan gives it (sift_f2_native_order_matches): the opclasses tell the planner every index of sift_col has one */
static void
ord_withhold_unmatched(PlannerInfo *root pg_attribute_unused(), Oid relid pg_attribute_unused(), RelOptInfo *rel)
{
	const SiftCatalog *cat = sift_catalog();

	foreach_node(IndexOptInfo, ii, rel->indexlist)
	{
		Relation	index;

		if (ii->relam != cat->col_am || ii->sortopfamily == NULL)
			continue;
		index = ii->hypothetical ? NULL : index_open(ii->indexoid, NoLock);
		if (index == NULL || !sift_f2_native_order_matches(index))
			ii->sortopfamily = NULL;
		if (index != NULL)
			index_close(index, NoLock);
	}
}

/* ---- keyset pagination ---- */

static const Node *
strip_relabel(const Node *n)
{
	while (IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

/* The executor compares the members of a row by the comparison function of the family of the column: the operator and that function are both in it */
static bool
comparable_in(Oid opno, Oid opfamily)
{
	int			strategy;
	Oid			left,
				right;

	if (get_op_opfamily_strategy(opno, opfamily) == 0)
		return false;
	get_op_opfamily_properties(opno, opfamily, false, &strategy, &left, &right);
	return OidIsValid(get_opfamily_proc(opfamily, left, right, 1));
}

/*
 * PostgreSQL offers a row comparison (a, b) > ($1, $2) to btree only: for the other access methods it is a filter that is tested on every row an ordered scan reads from the start. The clause is
 * offered to the scan as a lossy index clause on the leading columns (the node still tests it: the clause the scan gets is one of the families of the index, so that the planner does not find it the same as the filter), as its integer or date or timestamp members, of the type of their column, give the scan a range of the key.
 */
static IndexClause *
rowcompare_clause(PlannerInfo *root, const RelOptInfo *rel, const IndexOptInfo *ix, RestrictInfo *rinfo)
{
	const RowCompareExpr *rc = (const RowCompareExpr *) rinfo->clause;
	IndexClause *ic;
	List	   *cols = NIL;
	ListCell   *l,
			   *r,
			   *o;
	RowCompareExpr *index_rc;
	int			i = 0;

	if (rinfo->security_level != 0 || !IsA(rc, RowCompareExpr) || ROWCMP_KIND(rc) == ROWCMP_EQ || list_length(rc->largs) > Min(ix->nkeycolumns, SIFT_BOUND_COMPS))
		return NULL;
	forthree(l, rc->largs, r, rc->rargs, o, rc->opnos)
	{
		const Node *left = strip_relabel(lfirst(l));
		const Node *right = lfirst(r);

		if (!IsA(left, Var) || ((const Var *) left)->varno != rel->relid || ((const Var *) left)->varlevelsup != 0 || ((const Var *) left)->varattno != ix->indexkeys[i] ||
			!row_type(exprType(left)) || !row_type(exprType(right)) || (exprType(left) != exprType(right) && (exprType(left) == DATEOID || exprType(left) == TIMESTAMPOID || exprType(left) == TIMESTAMPTZOID)) ||
			contain_volatile_functions((Node *) right) || bms_is_member(rel->relid, pull_varnos(root, (Node *) right)) || !comparable_in(lfirst_oid(o), ix->opfamily[i]))
			return NULL;
		cols = lappend_int(cols, i++);
	}
	index_rc = copyObject((RowCompareExpr *) rc);
	index_rc->opfamilies = NIL;
	for (int c = 0; c < i; c++)
		index_rc->opfamilies = lappend_oid(index_rc->opfamilies, ix->opfamily[c]);
	ic = makeNode(IndexClause);
	ic->rinfo = rinfo;
	ic->indexquals = list_make1(make_simple_restrictinfo(root, (Expr *) index_rc));
	ic->lossy = true;
	ic->indexcol = 0;
	ic->indexcols = cols;
	return ic;
}

static set_rel_pathlist_hook_type prev_pathlist_hook;

/* The ordered index paths of the relation again with the row comparison among their index clauses */
static void
ord_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	const SiftCatalog *cat = sift_catalog();
	List	   *added = NIL;

	if (prev_pathlist_hook)
		prev_pathlist_hook(root, rel, rti, rte);
	if (!SIFT_ROWCOMPARE_INDEX_QUALS)
		return;
	foreach_ptr(Path, p, rel->pathlist)
	{
		const IndexPath *ip = (const IndexPath *) p;
		IndexClause *ic = NULL;

		if (!IsA(p, IndexPath) || p->pathkeys == NIL || p->param_info != NULL || ip->indexinfo->relam != cat->col_am)
			continue;
		foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
			if (ic == NULL)
				ic = rowcompare_clause(root, rel, ip->indexinfo, ri);
		foreach_node(IndexClause, have, ip->indexclauses)
			if (ic != NULL && have->rinfo == ic->rinfo)
				ic = NULL;
		if (ic != NULL)
			added = lappend(added, create_index_path(root, ip->indexinfo, lappend(list_copy(ip->indexclauses), ic), ip->indexorderbys, ip->indexorderbycols, p->pathkeys, ip->indexscandir,
													 p->pathtype == T_IndexOnlyScan, NULL, 1.0, false));
	}
	foreach_ptr(Path, np, added)
		add_path(rel, np);
}

bool
sift_f2_integer_leaf(const SiftColDef *d)
{
	switch (d->type)
	{
		case SIFT_COLT_BOOL: case SIFT_COLT_INT2: case SIFT_COLT_INT4: case SIFT_COLT_INT8:
		case SIFT_COLT_DATE: case SIFT_COLT_TIMESTAMP: case SIFT_COLT_TIMESTAMPTZ:
			return d->path[0] == '\0' && d->lane == 0 && d->kind == SIFT_COLK_SCALAR && !(d->flags & (SIFT_COLD_LOSSY | SIFT_COLD_DERIVED));
		default:
			return false;
	}
}

bool
sift_f2_native_order_matches(Relation index)
{
	const SiftColRel *r;
	const SiftF2Rel *f;
	const int	nk = IndexRelationGetNumberOfKeyAttributes(index);

	if (sift_col_ops(index)->major != SIFT_FORMAT2_MAJOR || nk > SIFT_BOUND_COMPS)
		return false;
	f = sift_f2_rel(index);
	r = sift_col_rel(index);
	if (r->stale || r->nscope > 0 || f->nkey != nk)
		return false;
	for (int k = 0; k < nk; k++)
	{
		const SiftColDef *d = &r->schema->cols[f->key_cols[k]];
		const int16 opt = index->rd_indoption[k];

		if (d->attno != k + 1 || index->rd_index->indkey.values[k] == 0 || f->kinds[f->key_cols[k]] != SIFT_CELL_INT || !sift_f2_integer_leaf(d) ||
			((f->spec.sort_flags[k] & SIFT_KEY_DESC) != 0) != ((opt & INDOPTION_DESC) != 0) || ((f->spec.sort_flags[k] & SIFT_KEY_NULLS_FIRST) != 0) != ((opt & INDOPTION_NULLS_FIRST) != 0))
			return false;
	}
	return true;
}

SIFT_REL_INFO_HOOK(ord_plan, ord_withhold_unmatched)

void
sift_f2_ord_plan_init(void)
{
	ord_plan_install();
	prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = ord_pathlist;
}
