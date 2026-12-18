/*
 * agg/par/path.c - the parallel path of Sift Aggregate: the planner's numbers for a query go to sift_agg_par_choose_strategy (agg/par/plan.c) and, when it picks a parallel strategy, a Gather over a
 * parallel-aware Sift Aggregate is added next to the serial path, for the optimizer to compare. The node under the Gather returns finished groups that no other participant returns, so no combine
 * step is planned above it. What keeps a query serial is the settings of the session and what a worker cannot run: sift.parallel_scan, max_parallel_workers_per_gather, a relation that is not
 * parallel safe, row security, a qual or target that is not parallel safe, an output the scan computes in another form (a CASE as a FILTER), and the exact float sum (sift.agg_exact_float), whose order of addition a parallel run changes.
 */
#include "postgres.h"

#include <math.h>

#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/restrictinfo.h"
#include "executor/executor.h"
#include "access/parallel.h"
#include "catalog/pg_index.h"
#include "catalog/pg_statistic.h"
#include "parser/parsetree.h"
#include "utils/syscache.h"

#include "agg/cost/cost.h"
#include "agg/cost/model.h"
#include "agg/datum.h"
#include "agg/safety.h"
#include "agg/cost/card.h"
#include "agg/expr/pg.h"
#include "agg/gen/gen.h"
#include "agg/group/int.h"
#include "agg/par/pinrun.h"
#include "agg/par/run.h"
#include "agg/par/pg.h"
#include "agg/par/wordsink.h"
#include "agg/pipe.h"
#include "agg/test_gucs.h"
#include "agg/plan/ast.h"
#include "agg/plan/rewrite.h"
#include "agg/settings.h"
#include "agg/source_rel.h"
#include "agg/star/run.h"
#include "agg/topn/rows.h"
#include "agg/vexpr.h"
#include "core/par/pool.h"
#include "core/limits.h"
#include "core/sift.h"
#include "core/store/ops.h"

#define GRANULE_ROWS	((double) sift_f2_granule_rows())
#define SIFT_DICT_MAX_VALUES	65536.0

extern PGDLLIMPORT bool sift_agg_exact_float;

/*
 * What a parallel plan saves, in milliseconds as the executor measures them on the 1M-row ClickBench table (the price of a serial path in the units of the planner does not say: it spans 4 to 860
 * microseconds a unit across its queries). The scan of the serial path is shared by the participants; a parallel run adds its launch (the shared block, the workers, the Gather), and the records
 * the participants hand to the partitions, which is the price of a group that a participant saw but does not own. Only the plan that takes this much less time than the serial one is added, and the
 * Gather is priced by the ratio of the two times applied to the serial price: the setup cost of PostgreSQL's Gather is a fixed 1000 units, more than the whole serial price of a query that takes 100 ms.
 */
#define PAR_TUPLE_NS		15.0	/* the rows the scan reads */
#define PAR_TEXT_QUAL_NS	30.0	/* a text column a qual reads, for every row of the table */
#define PAR_INT_KEY_NS		10.0
#define PAR_TEXT_KEY_NS		40.0	/* a text key of many values: its strings are interned per part and hashed */
#define PAR_DICT_QUAL_NS	5.0		/* a qual on a column the query groups by, which the parts hold by dictionary codes */
#define PAR_DICT_DISTINCT_NS	4.0		/* a COUNT(DISTINCT) of a text column held by dictionary codes: a bit of the code */
#define PAR_DICT_KEY_NS		30.0	/* a text key of at most SIFT_DICT_MAX values: the parts hold it by dictionary codes (b_dec is a code read) */
#define PAR_DERIVE_NS		40.0
#define PAR_AGG_NS			8.0
#define PAR_VECTOR_AGG_NS	2.0		/* an aggregate of a query with no keys is a vector kernel over the batch */
#define PAR_DISTINCT_NS		12.0	/* a COUNT(DISTINCT) of no keys: the flat set of the values */
#define PAR_GROUP_DISTINCT_NS	8.0		/* of a GROUP BY: the set of its (group, value) pairs, in cache-sized radix buckets */
#define PAR_TEXT_AGG_NS		80.0
#define PAR_COLD_GROUPS		400000.0	/* from this many groups the table of a serial run no longer fits the caches ... */
#define PAR_COLD_NS			25.0		/* ... and each row waits for memory: a cache line of the compact table (a participant of a parallel run keeps a table of SIFT_PAR_LOCAL_GROUPS) */
#define PAR_COLD_TEXT_NS	150.0		/* ... of a table with a text key, whose strings are compared as well */
#define PAR_RECORD_NS		250.0	/* a record: made, routed, merged */
#define PAR_COLD_RECORD_NS	400.0	/* ... of a run of PAR_COLD_GROUPS groups or more, whose records wait for memory (Q18 and Q33 spend 400 to 450 ns on each, with no temporary file) */
#define PAR_VALUE_NS		60.0	/* a distinct value: its record routed and added to the set of its group at the owner */
#define PAR_PAIR_NS			40.0	/* a (group, value) pair of a WITHIN GROUP aggregate: added to the count or the sort of its group at the owner (perf: 41 ns) */
#define PAR_LAUNCH_MS		17.0	/* the workers join 5 to 6 ms after the leader starts, and the Gather waits for them to leave: measured on the 1M-row table */
#define PAR_PER_WORKER_MS	1.0
#define PAR_MIN_GAIN		0.78	/* a parallel plan is added when it takes at most this share of the serial time: the model is not finer than that */
#define PAR_UNNEST_NS		80.0	/* unnest pair expansion and element column decode per pair */
#define PAR_REREAD_NS		2000.0	/* heap tuple fetch and JSONB extraction per reread fact row */
#define PAR_JEXPR_NS		60.0	/* post-join PG expression evaluation per pair per expression */
#define PAR_GENKEY_NS		80.0	/* generic key (e.g. numeric, jsonb) interning and hashing per pair */
#define PAR_DIM_PROBE_NS	25.0	/* single-key lookup table probe per pair */
#define PAR_DIM_COMP_KEY_NS	40.0	/* each extra key of a composite-key lookup probe per pair */

typedef struct CostPick
{
	Cost		serial_total;
	Cost		once_total;		/* of serial_total, the reads of the lookup tables, which the participants do not share */
	double		serial_ms;		/* of the serial plan */
	double		scan_ms;		/* of its scan without the waits for memory of a large table: what the participants share */
	double		rows;
	double		groups;
	uint32		topk;
	bool		values;			/* a count(DISTINCT): every row sends its value */
	double		pairs;			/* the (group, value) pairs of the WITHIN GROUP aggregates, which their owners take in one by one */
	int			nkeys;
} CostPick;

/* what a row costs for the column c, which is read as text or as a number; a computed one (length, extract) is made from its source */
static double col_ns(const SiftAggSpec *spec, const SiftAggCol *c, double text_ns, double number_ns)
{
	const Oid	type = c->derive > 0 ? spec->derive[c->derive - 1].src.typid : c->typid;

	return (c->derive > 0 ? PAR_DERIVE_NS : 0.0) + (c->attno > 0 && sift_agg_class(type) == SAGG_C_TEXT ? text_ns : number_ns);
}

/* The attribute of the table that attribute attno of the index is: 0 for an expression, a virtual attribute of the scan (a leaf of a document), or an index dropped concurrently */
static AttrNumber index_heap_attno(Oid indexoid, int attno)
{
	HeapTuple	tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(indexoid));
	Form_pg_index ix;
	AttrNumber	att;

	if (!HeapTupleIsValid(tup))
		return 0;
	ix = (Form_pg_index) GETSTRUCT(tup);
	att = attno >= 1 && attno <= ix->indnatts ? ix->indkey.values[attno - 1] : 0;
	ReleaseSysCache(tup);
	return att;
}

/* The attribute of the table that column attno of the input of the spec is: of the index, or of the table itself */
static AttrNumber spec_heap_attno(const SiftAggSpec *spec, int attno)
{
	return attno <= 0 ? 0 : spec->is_table ? attno : index_heap_attno(spec->relid, attno);
}

/* The attribute of the table a Var of the quals reads: a scan key reads a column of the index (INDEX_VAR), a batch qual one of the table */
static AttrNumber qual_heap_attno(const SiftAggSpec *spec, const Var *v)
{
	return v->varno == INDEX_VAR ? spec_heap_attno(spec, v->varattno) : v->varattno;
}

static bool is_key_column(const SiftAggSpec *spec, AttrNumber heap_attno)
{
	for (int i = 0; i < spec->nkeys; i++)
		if (heap_attno > 0 && spec->key[i].derive == 0 && spec_heap_attno(spec, spec->key[i].attno) == heap_attno)
			return true;
	return false;
}

/* what a row is tested by before the aggregate sees it: the quals of the scan keys and the ones that run over the batch */
static List *quals_of(const SiftAggSpec *spec)
{
	return list_concat_copy(spec->indexqual, spec->vqual);
}

/* the ns of a row for the text columns the quals of the scan read: their strings are decoded for every row, whether or not it passes; a column the query groups by (of few groups) is read as codes */
static double text_qual_ns(const SiftAggSpec *spec, double groups)
{
	Bitmapset  *cols = NULL;
	double		ns = 0;

	foreach_ptr(Var, v, pull_var_clause((Node *) quals_of(spec), 0))
	{
		const AttrNumber att = qual_heap_attno(spec, v);

		if (sift_agg_class(v->vartype) == SAGG_C_TEXT && !bms_is_member(att, cols))
		{
			cols = att > 0 ? bms_add_member(cols, att) : cols;
			ns += groups <= SIFT_DICT_MAX_VALUES && is_key_column(spec, att) ? PAR_DICT_QUAL_NS : PAR_TEXT_QUAL_NS;
		}
	}
	return ns;
}

/* the index of the spec among those of the relation; NULL for a table, or the partitions of one */
static const IndexOptInfo *spec_index(const RelOptInfo *rel, const SiftAggSpec *spec)
{
	if (!spec->is_table && spec->nparts == 0)
		foreach_ptr(IndexOptInfo, ix, rel->indexlist)
			if (ix->indexoid == spec->relid)
				return ix;
	return NULL;
}

/* the rows of the granules the scan reads: those the zone maps of an index leave to the quals (agg/cost/card.h), the share the quals leave of a table or of partitions; a qual on a text column
 * that is not a key prunes no granule (no zone answers a LIKE) but leaves the pruning of the other quals, and its decode is priced by text_qual_ns; per_granule: the rows of one of them */
static double
read_rows(PlannerInfo *root, RelOptInfo *rel, const SiftAggSpec *spec, double groups, double *per_granule, bool for_budget, double *answered_out)
{
	const IndexOptInfo *ix = spec_index(rel, spec);
	const SiftAggAggPrice price = ix != NULL ? sift_agg_agg_price(root, rel, ix, spec, groups) : (SiftAggAggPrice) {.granule_rows = GRANULE_ROWS};
	double		answered = 0.0;

	*per_granule = price.granule_rows;
	if (answered_out != NULL)
		*answered_out = 0.0;
	if (spec->is_table)
	{
		const double prune = sift_agg_table_prune(root, rel->relid, rel->baserestrictinfo, sift_agg_table_lead(spec->relid));

		return spec->tid_range ? rel->tuples * prune : Max(rel->rows, rel->tuples * prune);
	}
	if (ix == NULL)
		return Max(rel->rows, rel->tuples * sift_agg_clause_prune(root, rel->baserestrictinfo, 0));
	answered = sift_agg_preagg_answered(root, rel, ix, spec);
	if (answered_out != NULL)
		*answered_out = answered;
	if (for_budget && answered > 0.0)
		return Max(rel->rows, price.budget_rows);
	if (!for_budget && answered > 0.0)
		return price.rows_in_units;
	return Max(rel->rows, price.rows_in_units);
}

double sift_agg_granule_rows(PlannerInfo *root, RelOptInfo *rel, const SiftAggSpec *spec, double groups)
{
	double		per_granule;

	return read_rows(root, rel, spec, groups, &per_granule, false, NULL);
}

/*
 * Free launches budget workers by model granules. When pruning removes units and one source granule exceeds a worker's model share,
 * the indivisible source granules left after pruning limit how many participants can help.
 */
static double granule_worker_budget(PlannerInfo *root, RelOptInfo *rel, const SiftAggSpec *spec, double groups)
{
	double		per_granule;
	const double rows = read_rows(root, rel, spec, groups, &per_granule, true, NULL);
	const bool coarse_pruning = per_granule > GRANULE_ROWS * SIFT_PAR_MIN_GRANULES_PER_W && rows + per_granule <= rel->tuples;

	if (rel->rel_parallel_workers >= 0)
		return rel->rel_parallel_workers;
	if (parallel_setup_cost == 0 && !coarse_pruning)
		return ceil(rows / Max(Min(per_granule, GRANULE_ROWS), 1.0)) / SIFT_PAR_MIN_GRANULES_PER_W;
	return ceil(rows / Max(per_granule, 1.0)) / SIFT_PAR_MIN_GRANULES_PER_W - parallel_leader_participation;
}

/* The distinct values of a key column in the statistics of the table: 0 when it has none */
static double key_distinct(const PlannerInfo *root, const RelOptInfo *rel, const SiftAggSpec *spec, const SiftAggCol *c)
{
	const AttrNumber attno = spec_heap_attno(spec, c->attno);
	HeapTuple	tup;
	double		nd;

	if (attno <= 0)
		return 0.0;
	tup = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(root->simple_rte_array[rel->relid]->relid), Int16GetDatum(attno), BoolGetDatum(false));
	if (!HeapTupleIsValid(tup))
		return 0.0;
	nd = ((Form_pg_statistic) GETSTRUCT(tup))->stadistinct;
	ReleaseSysCache(tup);
	return nd > 0 ? nd : -nd * rel->tuples;
}

/* the (group, value) pairs the WITHIN GROUP aggregates hand over: at most a pair a row, at most the distinct values of the argument in each group */
static double osa_pairs(const PlannerInfo *root, const RelOptInfo *rel, const SiftAggSpec *spec, double rows, double groups)
{
	double		pairs = 0.0;

	for (int j = 0; j < spec->naggs; j++)
		if (spec->agg[j].kind == SAGG_OSA)
		{
			const double nd = key_distinct(root, rel, spec, &spec->agg[j].arg);

			pairs += Min(rows, groups * (nd > 0.0 ? nd : rows));
		}
	return pairs;
}

/* a text key of more values than a dictionary holds is compared as a string in the table; one of fewer is a code */
static double cold_ns(const PlannerInfo *root, const RelOptInfo *rel, const SiftAggSpec *spec)
{
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];
		double		nd;

		if (col_ns(spec, k, 1.0, 0.0) - (k->derive > 0 ? PAR_DERIVE_NS : 0.0) > 0.0 && !(k->derive == 0 && (nd = key_distinct(root, rel, spec, k)) > 0.0 && nd <= SIFT_DICT_MAX_VALUES))
			return PAR_COLD_TEXT_NS;
	}
	return PAR_COLD_NS;
}

static double unnest_rows(const SiftAggSpec *spec, double fact_rows)
{
	const SiftAggExt *x = spec->ext;
	const SiftCardStatsView *v;
	const SiftColCardStats *cs;
	double		per_row = 2.0;

	if (x == NULL || !x->unnest || x->elem.semi)
		return fact_rows;
	v = sift_agg_rel_card_view(spec->relid, spec->is_table);
	cs = x->elem.group_leaf >= 0 && v != NULL ? sift_card_col(v, (uint32) x->elem.group_leaf) : NULL;
	if (cs != NULL && cs->total_rows > 0)
	{
		const double mean = sift_card_mean(cs) * (1.0 - (double) cs->null_rows / cs->total_rows);

		per_row = x->elem.left ? Max(mean, 1.0) : Max(mean, 0.0);
	}
	return fact_rows * per_row;
}

static double unnest_reread_rows(const SiftAggSpec *spec, double fact_rows)
{
	const SiftAggExt *x = spec->ext;
	const SiftCardStatsView *v;
	double		rows = 0.0;

	if (x == NULL || !x->unnest)
		return 0.0;
	if (x->elem.group_leaf < 0)
		return fact_rows;
	v = sift_agg_rel_card_view(spec->relid, spec->is_table);
	if (v == NULL)
		return 0.0;
	for (int c = -1; c < x->elem.ncols; c++)
	{
		const int	leaf = c < 0 ? x->elem.group_leaf : x->elem.col_leaf[c];

		if (leaf >= 0 && (uint32) leaf < v->ncols)
			rows = Max(rows, (double) v->cols[leaf].unheld_rows);
	}
	return Min(rows, fact_rows);
}

static double ext_ms(const SiftAggSpec *spec, double fact_rows, double pair_rows, double reread_scale)
{
	const SiftAggExt *x = spec->ext;
	double		ns = 0.0;
	double		reread_ms = 0.0;

	for (int i = 0; i < spec->nkeys; i++)
		if (sift_agg_key_generic(spec, &spec->key[i]))
			ns += PAR_GENKEY_NS;
	if (x != NULL)
	{
		if (x->unnest && !x->elem.semi)
			ns += PAR_UNNEST_NS;
		ns += (double) list_length(x->jexpr) * PAR_JEXPR_NS;
		for (int d = 0; d < x->ndims; d++)
			ns += PAR_DIM_PROBE_NS + (double) Max(x->dim[d].nkeys - 1, 0) * PAR_DIM_COMP_KEY_NS;
		reread_ms = unnest_reread_rows(spec, fact_rows) * PAR_REREAD_NS / 1e6 * reread_scale;
	}
	return pair_rows * ns / 1e6 + reread_ms;
}

static double scan_ms(const SiftAggSpec *spec, double tuples, double fact_rows, double groups, double reread_scale)
{
	const double text_key_ns = groups <= SIFT_DICT_MAX_VALUES ? PAR_DICT_KEY_NS : PAR_TEXT_KEY_NS;
	const double pair_rows = unnest_rows(spec, fact_rows);
	double		ns = 0;

	for (int i = 0; i < spec->nkeys; i++)
		ns += col_ns(spec, &spec->key[i], text_key_ns, PAR_INT_KEY_NS);
	for (int j = 0; j < spec->naggs; j++)
	{
		const bool	distinct = sift_agg_kind_distinct(spec->agg[j].kind);

		ns += col_ns(spec, &spec->agg[j].arg, distinct ? PAR_DICT_DISTINCT_NS : PAR_TEXT_AGG_NS, spec->nkeys == 0 ? PAR_VECTOR_AGG_NS : PAR_AGG_NS) +
			(distinct ? (spec->nkeys == 0 ? PAR_DISTINCT_NS : PAR_GROUP_DISTINCT_NS) : 0.0);
	}
	return (tuples * (PAR_TUPLE_NS + text_qual_ns(spec, groups)) + pair_rows * ns) / 1e6 + ext_ms(spec, fact_rows, pair_rows, reread_scale);
}

static double gather_rows(const CostPick *c, int nworkers)
{
	return c->topk > 0 ? Min(c->groups, (double) c->topk * (nworkers + 1)) : c->groups;
}

/* the launch and the hand-over of the records follow parallel_setup_cost and parallel_tuple_cost, which are 1000 and 0.1 where the milliseconds above were measured */
static double parallel_ms(const CostPick *c, int nworkers)
{
	const double p = nworkers + 1;
	const double groups = Max(c->groups, 1.0);
	const double records = c->values ? c->rows * (c->nkeys == 0 ? 0.3 : 1.0) : p * groups * (1.0 - exp(-c->rows / p / groups));
	const double launch = (PAR_LAUNCH_MS + PAR_PER_WORKER_MS * nworkers) * parallel_setup_cost / DEFAULT_PARALLEL_SETUP_COST;
	const double record_ns = c->values ? PAR_VALUE_NS : (c->groups >= PAR_COLD_GROUPS ? PAR_COLD_RECORD_NS : PAR_RECORD_NS);
	const double hand_over = records * record_ns / 1e6 / p * parallel_tuple_cost / DEFAULT_PARALLEL_TUPLE_COST;

	return launch + c->scan_ms / (1.0 + SIFT_PAR_EFFICIENCY * nworkers) + hand_over + c->pairs * PAR_PAIR_NS / 1e6;
}

static int pick_workers(void *arg, int max_by_granules)
{
	CostPick   *c = arg;
	const int	cap = Min(max_by_granules, SIFT_RADIX_MAX_WORKERS - 1);
	double		best_ms = c->serial_ms * PAR_MIN_GAIN;
	int			best_w = 0;

	for (int w = 1; w <= cap; w++)
	{
		const double par = parallel_ms(c, w);

		if (par < best_ms)
		{
			best_ms = par;
			best_w = w;
		}
	}
	return best_w;
}

/* The cost of the parallel path: the serial cost of what the participants share scaled by the time of the workers, and the reads of the lookup tables; a forced one
 * (sift.test_agg_par_min_rows = 0) stays below the serial path, not below the other plans */
static Cost par_total(const CostPick *c, int nworkers, bool forced)
{
	const double share = parallel_ms(c, nworkers) / Max(c->serial_ms, 1e-6);

	return (c->serial_total - c->once_total) * (forced ? Min(share, PAR_MIN_GAIN) : share) + c->once_total;
}

static bool
unnest_threads_wanted(const SiftAggSpec *spec)
{
	const SiftAggExt *x = spec->ext;

	if (x == NULL || !x->unnest || spec->is_table || spec->nparts != 0 || x->elem.group_leaf < 0 ||
		sift_par_pool_threads() < 2)
		return false;
	if (x->elem.fn != SAGG_E_UNNEST && x->elem.fn != SAGG_E_RECORDSET &&
		x->elem.fn != SAGG_E_EACH && x->elem.fn != SAGG_E_EACH_TEXT &&
		x->elem.fn != SAGG_E_OBJECT_KEYS && x->elem.fn != SAGG_E_MEMBERS)
		return false;
	if (spec->rows || spec->nsets != 0 || spec->nfilters != 0 || spec->lock_k != 0 || spec->affine ||
		spec->jsonqual != NIL || spec->vqual != NIL || OidIsValid(spec->text_indexoid) ||
		spec->naggs < 0 || (spec->naggs == 0 && spec->nkeys == 0) || spec->naggs > SIFT_PAR_WORD_AGGS ||
		spec->topk != 0 || spec->nkeys > sift_limit(par_group_keys, SIFT_PAR_GROUP_MAX_KEYS) || spec->scope_weights != NULL ||
		sift_agg_elem_ord_slot(&x->elem) >= 0 || x->ntests > 0 || x->elem.semi ||
		x->elem_where != NIL || x->series.lo > 0 || x->resid != NIL || x->jexpr != NIL ||
		x->ndims > SIFT_STAR_MAX_DIMS)
		return false;
	for (int d = 0; d < x->ndims; d++)
		if ((x->dim[d].mode != SAGG_J_LEFT_EQUI && x->dim[d].mode != SAGG_J_INNER_EQUI) ||
			x->on[d] != NIL || x->dim[d].first_row || x->dim[d].probed || x->dim[d].kx[0] > 0)
			return false;
	for (int i = 0; i < spec->nkeys; i++)
	{
		const SiftAggClass cls = sift_agg_class(spec->key[i].typid);

		if (sift_agg_key_generic(spec, &spec->key[i]) || spec->key[i].derive > 0 ||
			(cls != SAGG_C_TEXT && cls != SAGG_C_I32 && cls != SAGG_C_I64 && cls != SAGG_C_BOOL))
			return false;
	}
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		if (a->fclause != 0 || a->nxcols != 0)
			return false;
		if (a->kind == SAGG_COUNT_STAR)
			continue;
		if (a->arg.derive > 0 || a->arg.typid == NUMERICOID)
			return false;
		if (a->kind != SAGG_COUNT && a->kind != SAGG_SUM && a->kind != SAGG_AVG)
			return false;
		if ((a->kind == SAGG_SUM || a->kind == SAGG_AVG) &&
			((a->arg.typid == FLOAT8OID && sift_agg_exact_float) ||
			 (a->arg.typid != FLOAT8OID && a->arg.typid != INT8OID && a->arg.typid != INT4OID && a->arg.typid != INT2OID)))
			return false;
	}
	return true;
}

/* The compute threads of the backend take the scan: a shape they run, a store with morsels, and the granules that are worth their start */
static bool threads_take(PlannerInfo *root, RelOptInfo *rel, const SiftAggSpec *spec, double groups)
{
	const SiftStoreOps *ops = spec->nparts == 0 ? sift_store_ops_for_oid(spec->relid, spec->is_table) : NULL;
	double		granules;

	if (OidIsValid(spec->derived_preagg) || ops == NULL || ops->order == NULL || !(ops->order->rows_serves & SIFT_ROWS_MORSELS))
		return false;
	granules = sift_agg_granule_rows(root, rel, spec, groups) / GRANULE_ROWS;
	return (sift_agg_pin_wanted(spec) && granules >= 2.0) ||
		((sift_agg_par_wanted(spec) || unnest_threads_wanted(spec)) && granules >= SIFT_PAR_ITEMS_MIN);
}

/* The threads split the scan as the participants of a Gather do, with no launch; the waits for memory of a large table and what the path pays once (once: the open of its sources,
 * its spill and its child plans) stay the backend's */
void
sift_agg_threads_price(PlannerInfo *root, RelOptInfo *rel, const SiftAggSpec *spec, double groups, Cost once, Path *path)
{
	double		per_granule,
				answered = 0.0;
	const double granule_rows = read_rows(root, rel, spec, groups, &per_granule, false, &answered);
	const double eff_rows = answered > 0.0 ? Min(rel->rows, granule_rows) : rel->rows;
	const double scan = scan_ms(spec, granule_rows, eff_rows, groups, 1.0 - answered);
	const double pair_rows = unnest_rows(spec, eff_rows);
	const double serial = scan + (groups >= PAR_COLD_GROUPS ? pair_rows * cold_ns(root, rel, spec) / 1e6 : 0.0);
	double		share;

	if ((parallel_setup_cost == 0 && max_parallel_workers_per_gather > 0) ||
		debug_parallel_query != DEBUG_PARALLEL_OFF || !threads_take(root, rel, spec, groups))
		return;
	share = (scan / (1.0 + SIFT_PAR_EFFICIENCY * (sift_par_pool_threads() - 1)) + serial - scan) / Max(serial, 1e-6);
	once = Min(once, path->startup_cost);
	path->startup_cost = once + (path->startup_cost - once) * share;
	path->total_cost = once + (path->total_cost - once) * share;
}

static bool
unsafe_for_workers(PlannerInfo *root, const SiftAggSpec *spec, const RelOptInfo *output_rel, List *having)
{
	return !is_parallel_safe(root, (Node *) spec->indexqual) || !is_parallel_safe(root, (Node *) spec->filter) ||
		!is_parallel_safe(root, (Node *) output_rel->reltarget->exprs) || !is_parallel_safe(root, (Node *) having);
}

const char *
sift_agg_par_distinct_why(const SiftAggSpec *spec)
{
	uint32		ndist = 0;
	bool		has_tail = false,
				plain_set = spec->nkeys == 0 && spec->nsets == 0;

	for (int j = 0; j < spec->naggs; j++)
	{
		ndist += sift_agg_kind_distinct(spec->agg[j].kind);
		has_tail |= sift_agg_has_record_tail(&spec->agg[j]);
	}
	for (int i = 0; i < spec->nsets; i++)
		plain_set |= spec->set_mask[i] == 0;
	if (has_tail && ndist > 0 && spec->nkeys == 0)
		return "an aggregate that keeps its values beside a count(DISTINCT) of no keys runs in one process";
	if (ndist > sift_limit(par_dist, SIFT_PAR_MAX_DIST) || (ndist > 0 && plain_set && (spec->nkeys > 0 || spec->nsets > 0)))
		return "its counts of DISTINCT values cannot be split by group among the workers";
	return NULL;
}

static SiftAggParInput
par_input(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *output_rel, const SiftAggSpec *spec, List *having, double groups, CostPick *pick)
{
	SiftAggParInput in = {.parallel_scan = sift_parallel_scan,.max_workers = max_parallel_workers_per_gather,
		.exact_float = sift_agg_exact_float,.force = sift_agg_par_min_rows == 0,.nkeys = spec->nkeys,.nsets = spec->nsets,.naggs = spec->naggs,.est_rows = rel->rows,
		.granule_workers = granule_worker_budget(root, rel, spec, groups),
		.est_groups = groups,.hash_limit = (double) get_hash_memory_limit(),.cost_workers = pick_workers,.cost_arg = pick};
	for (int j = 0; j < spec->naggs; j++)
		in.has_distinct |= sift_agg_kind_distinct(spec->agg[j].kind);
	in.has_rls = agg_query_has_rls(root);
	in.float_sum_avg = sift_agg_has_float_sum_avg(spec);
	if ((in.hazard = sift_agg_par_distinct_why(spec)) == NULL && OidIsValid(spec->text_indexoid))
		in.hazard = "the text search of its index runs in one process";
	else if (in.hazard == NULL && unsafe_for_workers(root, spec, output_rel, having))
		in.hazard = "a condition, an output or the HAVING of it is not parallel safe";
	in.state_bytes = sizeof(SiftAggSlot64) + (double) spec->naggs * sizeof(AggAcc) + 16.0;
	return in;
}

/* ORDER BY .. LIMIT K of the groups, when each participant can keep its best K: HAVING would drop groups after the heap (the node does not run it), and grouping sets have no one order */
static void
set_topk(PlannerInfo *root, SiftAggSpec *spec, const List *scan_tlist, const List *having)
{
	const uint32 k = sift_agg_topk_of(root->parse);

	if (k == 0 || having != NIL || spec->nsets > 0 || spec->ntopk > 0)
		return;
	spec->topk = k;
	if (!sift_agg_topk_items(root->parse, scan_tlist, spec))
		spec->topk = spec->ntopk = 0;
	else
		spec->topk_count = sift_agg_rows_count_of(root->parse);
}

/* The rules of the statement that keep any scan of rel in one process: PostgreSQL plans no workers for it */
static const char *
statement_serial_why(PlannerInfo *root, const RelOptInfo *rel)
{
	if (!rel->consider_parallel || !root->glob->parallelModeOK)
		return "PostgreSQL plans no workers for the statement or its table: a function that is not parallel safe, a write, a cursor";
	return NULL;
}

#define LOOKUP_LOADED	"the lookup tables of its joins are loaded by the process that runs the scan"

const char *
sift_agg_par_rows_serial_why(PlannerInfo *root, const RelOptInfo *rel, bool joins)
{
	const char *why;

	if (max_parallel_workers_per_gather <= 0)
		return NULL;
	if ((why = statement_serial_why(root, rel)) != NULL)
		return why;
	return joins ? LOOKUP_LOADED : "a Top-N of rows reads its units in one process";
}

static bool quals_hold_subplans(const List *rinfos)
{
	bool		holds = false;

	foreach_node(RestrictInfo, ri, rinfos)
		holds |= contain_subplans((Node *) ri->clause);
	return holds;
}

/*
 * A plan only the leader runs: the leader reads each lookup table once and publishes it before the workers start, and a worker starts no plan of a lookup table (agg/exec.c begin_star). A CTE or
 * a sub-select that PostgreSQL keeps out of workers (a CTE scan, a LIMIT or OFFSET) is such a plan: what a worker may not run in it, a function that is not parallel safe, keeps the statement
 * serial (statement_serial_why). The plan of a sub-select runs below the node, so it is one the leader runs alone: a Gather in it would start workers under the Gather of the node, as would
 * one in a SubPlan of the quals or the columns of the scan of the CTE or the sub-select
 */
/* A probed lateral dim (SubqueryScan -> NestPath -> SubqueryScan -> LimitPath) executes only on the leader before workers attach; verify no nested Gather or parallel hazard outside LimitPath. */
static bool
probed_subpath_safe(const Path *p)
{
	while (IsA(p, ProjectionPath))
		p = ((const ProjectionPath *) p)->subpath;
	if (!IsA(p, NestPath))
		return false;
	{
		const NestPath *np = (const NestPath *) p;
		const Path *outer = np->jpath.outerjoinpath;
		const Path *inner = np->jpath.innerjoinpath;

		while (IsA(outer, ProjectionPath))
			outer = ((const ProjectionPath *) outer)->subpath;
		if (IsA(outer, SubqueryScanPath))
		{
			const SubqueryScanPath *sp = (const SubqueryScanPath *) outer;

			if (quals_hold_subplans(sp->path.parent->baserestrictinfo) ||
				contain_subplans((Node *) sp->path.pathtarget->exprs))
				return false;
			outer = sp->subpath;
			while (IsA(outer, ProjectionPath))
				outer = ((const ProjectionPath *) outer)->subpath;
		}
		if (IsA(outer, GatherPath) || IsA(outer, GatherMergePath))
			return false;
		if (!outer->parallel_safe && !IsA(outer, CustomPath))
			return false;
		while (IsA(inner, ProjectionPath) || IsA(inner, MemoizePath))
			inner = IsA(inner, ProjectionPath) ? ((const ProjectionPath *) inner)->subpath :
				((const MemoizePath *) inner)->subpath;
		if (IsA(inner, SubqueryScanPath))
		{
			const SubqueryScanPath *sp = (const SubqueryScanPath *) inner;

			if (quals_hold_subplans(sp->path.parent->baserestrictinfo) ||
				contain_subplans((Node *) sp->path.pathtarget->exprs))
				return false;
			inner = sp->subpath;
			while (IsA(inner, ProjectionPath))
				inner = ((const ProjectionPath *) inner)->subpath;
		}
		if (IsA(inner, LimitPath))
			inner = ((const LimitPath *) inner)->subpath;
		while (inner != NULL && (IsA(inner, ProjectionPath) || IsA(inner, SortPath) || IsA(inner, IncrementalSortPath)))
			inner = IsA(inner, ProjectionPath) ? ((const ProjectionPath *) inner)->subpath :
				IsA(inner, SortPath) ? ((const SortPath *) inner)->subpath :
				((const IncrementalSortPath *) inner)->spath.subpath;
		if (inner == NULL || IsA(inner, GatherPath) || IsA(inner, GatherMergePath))
			return false;
		if (quals_hold_subplans(inner->parent->baserestrictinfo) ||
			contain_subplans((Node *) inner->pathtarget->exprs))
			return false;
		return inner->parallel_safe || IsA(inner, IndexPath);
	}
}

static bool leader_plan(const Path *p, bool probed)
{
	if (p->parallel_safe)
		return true;
	if (p->parent->reloptkind != RELOPT_BASEREL || quals_hold_subplans(p->parent->baserestrictinfo) ||
		contain_subplans((Node *) p->pathtarget->exprs))
		return false;
	if (p->parent->rtekind == RTE_CTE)
		return true;
	if (!IsA(p, SubqueryScanPath))
		return false;
	if (((const SubqueryScanPath *) p)->subpath->parallel_safe)
		return true;
	return probed && probed_subpath_safe(((const SubqueryScanPath *) p)->subpath);
}

/*
 * The plans the leader reads the lookup tables with: of each dimension, its plan when the leader may run it in a parallel statement, else the cheapest one of its relation that is, projected to
 * the columns of the plan it replaces (the pipe reads the lookup rows by their position); NIL when a dimension has none
 */
static List *
parallel_safe_children(PlannerInfo *root, List *child_paths, const SiftAggExt *ext)
{
	List	   *safe = NIL;
	int			d = 0;

	foreach_ptr(Path, child, child_paths)
	{
		const bool	probed = ext != NULL && d < ext->ndims && ext->dim[d].probed;
		Path	   *best = leader_plan(child, probed) && child->param_info == NULL ? child : NULL;

		if (child->parent->lateral_relids != NULL)
			return NIL;
		foreach_ptr(Path, p, best == NULL ? child->parent->pathlist : NIL)
			if (p->parallel_safe && p->param_info == NULL && (best == NULL || p->total_cost < best->total_cost))
				best = p;
		if (best != NULL && best->pathtarget != child->pathtarget)
			best = (Path *) create_projection_path(root, best->parent, best, child->pathtarget);
		if (best == NULL || !leader_plan(best, probed))
			return NIL;
		safe = lappend(safe, best);
		d++;
	}
	return safe;
}

/*
 * The rules of the lookup joins that keep the scan in one process. The leader reads each lookup table once and the participants probe it in the shared block (agg/par/lookup.h), so its plan and the
 * expressions the pipe evaluates must be parallel safe and the lookup tables must be read in one pass.
 */
static const char *
lookup_serial_why(PlannerInfo *root, const SiftAggSpec *spec, List *child_paths, double passes)
{
	const SiftAggExt *x = spec->ext;

	if (x->ndims > 0 && child_paths == NIL)
		return "the plan of a lookup table is not parallel safe";
	if (!is_parallel_safe(root, (Node *) x->kexpr) || !is_parallel_safe(root, (Node *) x->jexpr) || !is_parallel_safe(root, (Node *) x->resid))
		return "an expression of its joins is not parallel safe";
	if (x->jexpr_row)
		return "expressions of its joins may raise";
	for (int d = 0; d < x->ndims; d++)
	{
		if (!is_parallel_safe(root, (Node *) x->on[d]))
			return "an expression of its joins is not parallel safe";
		if (spec->rows && sift_star_preserves_dim(x->dim[d].mode))
			return "the join emits unmatched lookup rows";
	}
	if (passes > 1)
		return "a lookup table past its share of work_mem is joined in passes of the scan";
	return NULL;
}

/* every relation the scan reads (each partition its own format) runs in the participants of a parallel run */
static bool
sources_par(const SiftAggSpec *spec)
{
	const int	n = Max(spec->nparts, 1);
	bool		streamed = false;
	const Size	budget = sift_mem_raw_bytes(spec->rows ? SIFT_BUDGET_WORK_MEM : SIFT_BUDGET_HASH_MEM);

	for (int k = 0; k < n; k++)
	{
		const SiftStoreOps *ops = sift_store_ops_for_oid(sift_agg_spec_part_oid(spec, k), sift_agg_spec_part_is_table(spec, k));
		const SiftStoreParOps *par = ops ? sift_agg_par_ops(spec, ops) : NULL;

		if (!par || (k && streamed != (par->plan_stream != NULL)))
			return false;
		streamed = par->plan_stream != NULL;
		if (streamed)
		{
			const Size	leader = sizeof(SiftAggParNode) + n * sizeof(SiftAggScanSrc) +
				(n + 1) * sizeof(uint64) + sift_agg_par_stream_size();

			if (!sift_mem_fits(budget, leader, par->plan_window()))
				return false;
		}
	}
	return true;
}

const char *
sift_agg_par_add_rows(PlannerInfo *root, RelOptInfo *rel, const SiftAggSpec *serial, const CustomPath *path, List *scan_tlist, Cost scan, Cost once)
{
	RelOptInfo *out = path->path.parent;
	SiftAggSpec spec = *serial;
	List	   *children = path->custom_paths;
	const char *why;
	int			workers;
	double		rows;
	CustomPath *local;
	GatherMergePath *gather;

	if (max_parallel_workers_per_gather <= 0)
		return NULL;
	if ((why = statement_serial_why(root, rel)) != NULL)
		return why;
	if (!sift_parallel_scan || agg_query_has_rls(root) || unsafe_for_workers(root, &spec, out, NIL))
		return "a condition, an output or the scan is not parallel safe";
	if (spec.naggs > 0 || spec.topk == SIFT_AGG_ROWS_ALL || spec.topk_count != NIL || OidIsValid(spec.text_indexoid) || path->path.pathkeys == NIL)
		return "the row scan has no fixed sorted bound or computes totals or a text search";
	why = sift_agg_spec_expr_serial_why(root, &spec);
	if (why != NULL)
		return why;
	if (spec.ext != NULL)
	{
		double		passes = 1;

		if (spec.ext->unnest || spec.ext->series.lo > 0)
			return "the join expands rows outside the scan";
		children = parallel_safe_children(root, children, spec.ext);
		for (int d = 0; d < list_length(children); d++)
		{
			const Path *child = list_nth(children, d);
			double parts;

			(void) sift_agg_star_reads(spec.ext, d, child->rows, child->pathtarget->width, &parts);
			passes *= parts;
		}
		if ((why = lookup_serial_why(root, &spec, children, passes)) != NULL)
			return why;
	}
	if (!sources_par(&spec))
		return "the parallel scan is unavailable within work_mem";
	workers = (int) Min(max_parallel_workers_per_gather, granule_worker_budget(root, rel, &spec, 0));
	workers = sift_agg_par_fit_workers(workers, true, false);
	if (workers < 1)
		return "the granules or work_mem cannot support parallel workers";
	local = sift_agg_copy_custom_path(path);
	spec.par_strategy = SAGG_P_ROWS;
	spec.par_workers = workers;
	local->path.parallel_aware = true;
	local->path.parallel_safe = true;
	local->path.parallel_workers = workers;
	local->path.startup_cost = once + scan / sift_agg_par_participants(workers);
	local->path.total_cost = local->path.startup_cost + path->path.total_cost - path->path.startup_cost;
	local->custom_paths = children;
	local->custom_private = list_make3(sift_agg_spec_pack(&spec), scan_tlist, NIL);
	rows = local->path.rows * sift_agg_par_participants(workers);
	gather = create_gather_merge_path(root, out, &local->path, out->reltarget, local->path.pathkeys, NULL, &rows);
	sift_agg_force_price(&gather->path);
	add_path(out, &gather->path);
	return NULL;
}

/* each lookup join of an unnest is an equality join of one row of a table (or first row of each key) to the row, inner or left, that every participant builds from its own plan of the table */
static bool
unnest_dims_par(const SiftAggExt *x)
{
	for (int d = 0; d < x->ndims; d++)
		if ((x->dim[d].mode != SAGG_J_INNER_EQUI && x->dim[d].mode != SAGG_J_LEFT_EQUI) || x->on[d] != NIL)
			return false;
	return true;
}

/* The rules of the plan that keep the scan in one process, before the numbers of the query are looked at: its joins, a LIMIT that stops it, an output a Gather cannot find, what a worker cannot compute */
static const char *
plan_serial_why(PlannerInfo *root, const RelOptInfo *rel, const SiftAggSpec *spec, List **child_paths, double passes, bool as_written)
{
	const char *why;

	if ((why = statement_serial_why(root, rel)) != NULL)
		return why;
	*child_paths = parallel_safe_children(root, *child_paths, spec->ext);
	if (spec->ext != NULL && (spec->ext->unnest ? spec->is_table || spec->nparts > 0 : !sift_agg_ext_piped(spec->ext)))
		return "the rows it unnests are made by the process that runs the scan";
	if (spec->ext != NULL && spec->ext->unnest && !unnest_dims_par(spec->ext))
		return "a lookup join of the rows it unnests keeps its unmatched rows, reads its first row or has a condition on its pairs";
	if (sift_agg_ext_piped(spec->ext) && (why = lookup_serial_why(root, spec, *child_paths, passes)) != NULL)
		return why;
	if (!sources_par(spec))
		return "a format it reads has no parallel scan within the hash memory budget";
	if (spec->lock_k > 0)
		return "a LIMIT with no ORDER BY stops it at the first groups it holds";
	if (!as_written)
		return "it computes an output in another form than the statement writes it, which a Gather does not find";
	if ((why = sift_agg_spec_serial_why(root, spec)) != NULL)
		return why;
	foreach_node(Aggref, a, spec->gen_written)
		if ((why = sift_agg_gen_serial_why(root, a)) != NULL)
			return why;
	return NULL;
}

static bool
two_level_preagg_arm(PlannerInfo *root, const RelOptInfo *rel, const SiftAggSpec *spec, double groups)
{
	const FromExpr *fj;
	const Node *fnode;

	if (root->parent_root == NULL || !root->parent_root->parse->hasAggs ||
		root->parent_root->append_rel_list != NIL || (fj = root->parent_root->parse->jointree) == NULL ||
		list_length(fj->fromlist) != 1)
		return false;
	fnode = (const Node *) linitial(fj->fromlist);
	if (!IsA(fnode, RangeTblRef))
		return false;
	{
		const RangeTblEntry *rte = rt_fetch(((const RangeTblRef *) fnode)->rtindex, root->parent_root->parse->rtable);

		if (rte->rtekind != RTE_SUBQUERY || rte->subquery->setOperations != NULL)
			return false;
	}
	if (spec->ext == NULL || !spec->ext->unnest || root->parse->groupClause == NIL ||
		root->parse->groupingSets != NIL || root->parse->distinctClause != NIL ||
		root->parse->hasWindowFuncs || root->parse->hasTargetSRFs ||
		root->parse->limitCount != NULL || root->parse->limitOffset != NULL || groups < rel->rows * 0.5)
		return false;
	for (int k = 0; k < Max(spec->nparts, 1); k++)
	{
		const Oid	relid = sift_agg_spec_part_oid(spec, k);
		const bool	is_table = sift_agg_spec_part_is_table(spec, k);
		const SiftStoreOps *ops = sift_store_ops_for_oid(relid, is_table);

		if (ops == NULL || ops->preagg == NULL || ops->preagg->answered == NULL ||
			ops->preagg->answered(relid, is_table, spec, NIL) <= 0.0)
			return false;
	}
	return true;
}

const char *
sift_agg_par_add_path(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *output_rel, const SiftAggSpec *serial_spec, const CustomPathMethods *methods, List *scan_tlist, List *having, double groups,
					 Cost serial_total, Cost once_total, List *child_paths, double passes, bool as_written)
{
	SiftAggSpec	spec = *serial_spec;
	CostPick	pick = {.serial_total = serial_total,.once_total = once_total,.groups = clamp_row_est(groups)};
	SiftAggParInput in;
	int			nworkers = 0;
	SiftAggParStrategy strategy;
	CustomPath *cp;
	GatherPath *gather;
	double		total_groups, per_granule, answered = 0.0, granule_rows, eff_rows;
	const char *why;

	if (max_parallel_workers_per_gather <= 0)
		return NULL;
	if (OidIsValid(spec.derived_preagg))
		return "the derived preaggregate is folded by the leader";
	if ((why = plan_serial_why(root, rel, &spec, &child_paths, passes, as_written)) != NULL)
		return why;
	if (two_level_preagg_arm(root, rel, &spec, groups))
		return "a two-level aggregate answers its subquery in one process from stored aggregates";
	set_topk(root, &spec, scan_tlist, having);
	if (parallel_setup_cost > 0 && debug_parallel_query == DEBUG_PARALLEL_OFF && threads_take(root, rel, &spec, groups))
		return "the threads of the backend share its scan";
	granule_rows = read_rows(root, rel, &spec, groups, &per_granule, false, &answered);
	eff_rows = answered > 0.0 ? Min(rel->rows, granule_rows) : rel->rows;
	pick.topk = spec.topk;
	pick.rows = unnest_rows(&spec, eff_rows);
	pick.scan_ms = scan_ms(&spec, granule_rows, eff_rows, groups, 1.0 - answered);
	pick.serial_ms = pick.scan_ms + (groups >= PAR_COLD_GROUPS ? pick.rows * cold_ns(root, rel, &spec) / 1e6 : 0.0);
	pick.values = false;
	pick.nkeys = spec.nkeys;
	for (int j = 0; j < spec.naggs; j++)
		pick.values |= sift_agg_kind_distinct(spec.agg[j].kind);
	pick.pairs = osa_pairs(root, rel, &spec, pick.rows, pick.groups);
	in = par_input(root, rel, output_rel, &spec, having, groups, &pick);
	in.max_workers = sift_agg_par_fit_workers(in.max_workers, false, in.has_distinct);
	if (in.max_workers == 0)
		return "the hash memory budget cannot support parallel workers";
	strategy = sift_agg_par_choose_strategy(&in, &nworkers, &why);
	if (strategy == SAGG_P_SERIAL)
		return why;
	total_groups = gather_rows(&pick, nworkers) * (having == NIL ? 1.0 : sift_agg_quals_sel(root, having, 0));
	spec.par_strategy = strategy;
	spec.par_workers = nworkers;
	spec.part_finish = false;
	spec.serial_because = NULL;
	{
		const Cost	ptotal = par_total(&pick, nworkers, in.force);
		List	   *cpaths = child_paths;

		if (sift_agg_spec_path_avgs(&spec) > 0)
		{
			Path	   *pg_path = sift_agg_postgres_serial_path(root, rel, output_rel, output_rel->reltarget, having, groups);

			if (pg_path == NULL)
				return "no serial PostgreSQL fallback path is available for path averages";
			cpaths = list_make1(pg_path);
		}
		cp = (CustomPath *) sift_agg_make_parallel_path(output_rel, methods, ptotal, ptotal,
			total_groups / sift_agg_par_participants(nworkers), nworkers, NIL,
			list_make3(sift_agg_spec_pack(&spec), scan_tlist, having), cpaths);
	}
	gather = create_gather_path(root, output_rel, &cp->path, output_rel->reltarget, NULL, &total_groups);
	gather->path.startup_cost = gather->path.total_cost = cp->path.total_cost;
	add_path(output_rel, (Path *) gather);
	if (spec.topk > 0 && spec.topk_count == NIL && root->sort_pathkeys != NIL && sift_agg_spec_path_avgs(&spec) == 0)
	{
		CustomPath *ordered = sift_agg_copy_custom_path(cp);
		GatherMergePath *merge;

		ordered->path.pathkeys = root->sort_pathkeys;
		merge = create_gather_merge_path(root, output_rel, &ordered->path, output_rel->reltarget, root->sort_pathkeys, NULL, &total_groups);
		merge->path.startup_cost = cp->path.total_cost;
		merge->path.total_cost = cp->path.total_cost + 2.0 * cpu_operator_cost * total_groups * log2(nworkers + 1.0);
		add_path(output_rel, (Path *) merge);
	}
	return NULL;
}

bool
sift_agg_join_parallel_safe(PlannerInfo *root, const RelOptInfo *rel, const RelOptInfo *output_rel,
							const SiftAggSpec *spec, List *having, List *child_paths)
{
	if (!root->glob->parallelModeOK || !rel->consider_parallel || agg_query_has_rls(root) ||
		OidIsValid(spec->text_indexoid) || spec->nparts > 0 ||
		(sift_agg_exact_float && sift_agg_has_float_sum_avg(spec)) || sift_agg_spec_serial_why(root, spec) != NULL ||
		unsafe_for_workers(root, spec, output_rel, having) ||
		agg_node_has_exec_param((Node *) list_make3(spec->indexqual, output_rel->reltarget->exprs, having)))
		return false;
	foreach_node(Aggref, a, spec->gen_written)
		if (sift_agg_gen_serial_why(root, a) != NULL)
			return false;
	if (spec->ext != NULL && spec->ext->unnest && spec->is_table)
		return false;
	foreach_ptr(Path, child, child_paths)
		if (!child->parallel_safe || child->param_info != NULL)
			return false;
	return true;
}
