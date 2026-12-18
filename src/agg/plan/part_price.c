#include "postgres.h"

#include <math.h>

#include "optimizer/optimizer.h"

#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/model.h"
#include "agg/part_prune.h"
#include "agg/plan/int.h"
#include "agg/plan/part.h"
#include "agg/plan/rows.h"
#include "agg/scope/route.h"
#include "agg/source_rel.h"
#include "col/api/rel.h"

/* The price of the read of a partition: the open of its source, its open with the reads before its first row, its run, the groups it emits, the open a standalone scan of it pays and its rows */
typedef struct LeafPrice
{
	Cost		fixed;
	Cost		open;
	Cost		run;
	Cost		emit;
	Cost		alone;
	double		rows;
} LeafPrice;

typedef void (*LeafPriceFn) (const AggPlan *p, RelOptInfo *leaf, const SiftAggRelSource *s, const SiftAggSpec *spec, double groups, LeafPrice *out);

/* Past this many partitions alike, three of them are priced for all (sum_leaves) */
#define TEMPLATE_MIN_PARTS	8
#define TEMPLATE_SAMPLES	3

/* The source of the k-th partition, with the index of the leaf that is it */
static SiftAggRelSource
leaf_source(const AggPlan *p, const RelOptInfo *leaf, int k)
{
	SiftAggRelSource s = {.reloid = sift_agg_spec_part_oid(&p->spec, k),.is_table = sift_agg_spec_part_is_table(&p->spec, k)};

	foreach_ptr(IndexOptInfo, ix, leaf->indexlist)
		if (ix->indexoid == s.reloid)
			s.ix = ix;
	Assert(s.is_table == (s.ix == NULL));
	return s;
}

static void
price_leaf(const AggPlan *p, LeafPriceFn price, double groups, RelOptInfo *leaf, int k, LeafPrice *lp)
{
	SiftAggSpec spec = *sift_agg_spec_of_source(&p->spec, k);
	const SiftAggRelSource s = leaf_source(p, leaf, k);

	spec.relid = s.reloid;
	spec.is_table = s.is_table;
	price(p, leaf, &s, &spec, groups, lp);
}

typedef struct LeafSum
{
	Cost		open;
	Cost		total;
	Cost		alone;
	double		rows;
	Cost		emit;
} LeafSum;

/*
 * A partition priced for `fixed` partitions, its rows standing for `var` times its own: each is opened as a partition, the source once as a standalone scan of its dearest partition, and the
 * groups are emitted once
 */
static void
add_leaf(LeafSum *sum, const LeafPrice *lp, double fixed, double var)
{
	const Cost	open = (lp->fixed + (SIFT_OPEN_PART_OPS - SIFT_OPEN_OPS) * cpu_operator_cost) * fixed;

	sum->open += open + (lp->open - lp->fixed) * var;
	sum->total += open + (lp->run - lp->fixed - lp->emit) * var;
	sum->rows += lp->rows * var;
	sum->alone = Max(sum->alone, lp->alone);
	sum->emit = Max(sum->emit, lp->emit);
}

/* The partitions are priced alike: each reads the same kind of source of the same format, an index with the same plain keys and no predicate */
static bool
leaves_alike(const AggPlan *p)
{
	RelOptInfo *lead = linitial(p->part_leaves);
	const SiftAggRelSource first = leaf_source(p, lead, 0);
	const SiftStoreOps *ops = sift_store_ops_for_oid(first.reloid, first.is_table);

	foreach_ptr(RelOptInfo, leaf, p->part_leaves)
	{
		const SiftAggRelSource s = leaf_source(p, leaf, foreach_current_index(leaf));

		if (sift_store_ops_for_oid(s.reloid, s.is_table) != ops || s.is_table != first.is_table)
			return false;
		if (s.is_table)
			continue;
		if (s.ix->indexprs != NIL || s.ix->indpred != NIL || s.ix->ncolumns != first.ix->ncolumns || s.ix->nkeycolumns != first.ix->nkeycolumns)
			return false;
		for (int c = 0; c < s.ix->ncolumns; c++)
			if (sift_agg_top_attno_of(p->root, leaf, p->rel->relid, s.ix->indexkeys[c]) != sift_agg_top_attno_of(p->root, lead, p->rel->relid, first.ix->indexkeys[c]))
				return false;
	}
	return true;
}

static int
by_tuples(const void *a, const void *b, void *leaves)
{
	const double ta = list_nth_node(RelOptInfo, leaves, *(const int *) a)->tuples;
	const double tb = list_nth_node(RelOptInfo, leaves, *(const int *) b)->tuples;

	return ta < tb ? -1 : ta > tb;
}

/* Many partitions alike: the smallest, the median and the largest are priced, their opens for all the partitions and their reads for all the rows */
static void
sum_template(const AggPlan *p, LeafPriceFn price, double groups, LeafSum *sum)
{
	const int	n = list_length(p->part_leaves);
	int		   *at = palloc(n * sizeof(int));
	const int	pick[TEMPLATE_SAMPLES] = {0, n / 2, n - 1};
	double		tuples = 0,
				sampled = 0;

	for (int k = 0; k < n; k++)
		tuples += Max(list_nth_node(RelOptInfo, p->part_leaves, at[k] = k)->tuples, 0);
	qsort_arg(at, n, sizeof(int), by_tuples, p->part_leaves);
	for (int i = 0; i < TEMPLATE_SAMPLES; i++)
		sampled += Max(list_nth_node(RelOptInfo, p->part_leaves, at[pick[i]])->tuples, 0);
	for (int i = 0; i < TEMPLATE_SAMPLES; i++)
	{
		LeafPrice	lp;

		price_leaf(p, price, groups, list_nth(p->part_leaves, at[pick[i]]), at[pick[i]], &lp);
		add_leaf(sum, &lp, (double) n / TEMPLATE_SAMPLES, sampled > 0 ? tuples / sampled : (double) n / TEMPLATE_SAMPLES);
	}
	pfree(at);
}

/* Every partition the scan reads, and the groups the node returns once (a scan pruned to one partition is priced as the same scan of that table); one partition of the average size when the
 * parameters prune them as it starts */
static double
sum_leaves(const AggPlan *p, LeafPriceFn price, double groups, Cost *startup, Cost *total)
{
	const Cost	part_open = SIFT_OPEN_PART_OPS * cpu_operator_cost;
	const int	n = list_length(p->part_leaves);
	LeafSum		sum = {0};

	if (n > TEMPLATE_MIN_PARTS && leaves_alike(p))
		sum_template(p, price, groups, &sum);
	else
		foreach_ptr(RelOptInfo, leaf, p->part_leaves)
		{
			LeafPrice	lp;

			price_leaf(p, price, groups, leaf, foreach_current_index(leaf), &lp);
			add_leaf(&sum, &lp, 1, 1);
		}
	*startup = sum.open;
	*total = sum.total;
	if (sift_agg_part_prune_at_start(&p->spec))
	{
		const double share = sift_agg_part_prune_start_share(p->root, &p->spec, n);

		*startup *= share;
		*total *= share;
		sum.rows *= share;
	}
	*startup += sum.alone - part_open;
	*total += sum.alone - part_open + sum.emit;
	return sum.rows;
}

static void
leaf_agg_price(const AggPlan *p, RelOptInfo *leaf, const SiftAggRelSource *s, const SiftAggSpec *spec, double groups, LeafPrice *out)
{
	SiftAggSpec alone = *spec;

	alone.nparts = 0;
	if (s->is_table)
	{
		sift_agg_table_spec_cost(p->root, leaf, s->reloid, spec, groups, &out->open, &out->run);
		out->fixed = sift_agg_open_cost(p->root, leaf, spec, s->reloid, true);
	}
	else
	{
		const SiftAggAggPrice price = sift_agg_agg_price(p->root, leaf, s->ix, spec);

		sift_agg_price_cost(&price, groups, &out->open, &out->run);
		out->fixed = price.open;
	}
	out->emit = Max(groups, 1.0) * cpu_tuple_cost;
	out->alone = sift_agg_open_cost(p->root, leaf, &alone, s->reloid, s->is_table);
	out->rows = leaf->rows;
}

static void
leaf_scan_price(const AggPlan *p, RelOptInfo *leaf, const SiftAggRelSource *s, const SiftAggSpec *spec, double groups, LeafPrice *out)
{
	sift_agg_rows_source_scan_price(p->root, leaf, s, spec, &out->open, &out->run);
	out->fixed = out->open;
	out->emit = 0;
	out->alone = SIFT_OPEN_OPS * cpu_operator_cost;
	out->rows = leaf->rows;
}

/* The read of a partition for the best rows: the walk of its index in the order of the statement where its format walks one, which emits no groups */
static void
leaf_rows_price(const AggPlan *p, RelOptInfo *leaf, const SiftAggRelSource *s, const SiftAggSpec *spec, double groups, LeafPrice *out)
{
	bool		walks;

	if (s->is_table)
	{
		leaf_scan_price(p, leaf, s, spec, groups, out);
		return;
	}
	out->rows = sift_agg_rows_index_price(p->root, leaf, s->ix, spec, &out->open, &out->run, &walks);
	out->fixed = out->open;
	out->emit = 0;
	out->alone = SIFT_OPEN_OPS * cpu_operator_cost;
}

void
sift_agg_partition_cost(const AggPlan *p, double groups, Cost *startup, Cost *total)
{
	sum_leaves(p, leaf_agg_price, groups, startup, total);
}

double
sift_agg_partition_rows_cost(const AggPlan *p, Cost *total)
{
	Cost startup;

	return sum_leaves(p, leaf_rows_price, 0, &startup, total);
}

static void
sift_agg_plan_scan_price(const AggPlan *p, Cost *open, Cost *total)
{
	const SiftAggRelSource s = {.reloid = p->relid,.is_table = p->is_table,.ix = p->index};

	if (p->part_leaves != NIL)
		sum_leaves(p, leaf_scan_price, 0, open, total);
	else
		sift_agg_rows_source_scan_price(p->root, p->rel, &s, &p->spec, open, total);
}

const SiftAggAggPrice *
sift_agg_plan_bound_scan(AggPlan *p)
{
	if (p->is_table || p->index == NULL || p->part_leaves != NIL)
		return NULL;
	if (p->scan == NULL)
	{
		SiftAggAggPrice *scan = palloc(sizeof(*scan));

		*scan = sift_agg_agg_price(p->root, p->rel, p->index, &p->spec);
		p->scan = scan;
	}
	return p->scan;
}

double
sift_agg_plan_read_share(const AggPlan *p, double join_rows)
{
	double		read = 1.0;

	if (p->spec.key_runs > 0)
	{
		const SiftCardStatsView *v = p->index != NULL ? sift_agg_rel_card_view(p->relid, p->is_table) : NULL;
		const double granules = v != NULL ? (double) Max(v->total_granules, 1) : Max(1.0, ceil(Max(p->rel->tuples, 1.0) / sift_f2_granule_rows()));

		read = Min(p->spec.key_share + p->spec.key_runs / granules, 1.0);
	}
	if (p->spec.route != NULL && (p->spec.key_runs == 0 || p->spec.route->share >= 0.0))
	{
		const double denom = Max(p->rel->rows * (p->elem_rel != NULL ? Max(p->elem_rel->tuples, 1.0) : 1.0), 1.0);

		read = Min(read, sift_agg_scope_plan_route_share(p, Min(join_rows / denom, 1.0)));
	}
	return read;
}

Cost
sift_agg_plan_rows_scan_price(const AggPlan *p, double join_rows)
{
	Cost		open,
				scan;

	sift_agg_plan_scan_price(p, &open, &scan);
	return open + (scan - open) * sift_agg_plan_read_share(p, join_rows);
}
