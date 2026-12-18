/*
 * agg/first/node.c - the path and the node of Sift Distinct On (agg/first/node.h).
 */
#include "postgres.h"

#include <math.h>

#include "commands/explain.h"
#include "executor/executor.h"
#include "nodes/extensible.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"

#include "agg/plan_id.h"
#include "agg/agg.h"
#include "agg/budget.h"
#include "agg/cscan.h"
#include "agg/plan/int.h"
#include "agg/plan/rows.h"
#include "agg/scan_src.h"
#include "agg/first/first.h"
#include "agg/first/node.h"
#include "agg/order/bsort.h"
#include "agg/settings.h"
#include "agg/topn/topn.h"
#include "core/limits.h"
#include "core/memtrack.h"

#define FIRST_ENTRY_OVERHEAD	48

/* ---- the path ---- */

/* the position (1-based) in the target of the column that carries a sort or group reference */
static AttrNumber
target_att(const PathTarget *t, Index ref)
{
	for (int i = 0; i < list_length(t->exprs); i++)
		if (get_pathtarget_sortgroupref((PathTarget *) t, i) == ref)
			return (AttrNumber) (i + 1);
	return 0;
}

static bool
first_col(const PathTarget *t, const SortGroupClause *sgc, AttrNumber *att, Oid *collid)
{
	*att = target_att(t, sgc->tleSortGroupRef);
	if (*att == 0)
		return false;
	*collid = exprCollation(list_nth(t->exprs, *att - 1));
	return true;
}

/* the DISTINCT ON columns and the ORDER BY after them as positions of the input's target; false when a column is not in it or has no hash function or sort operator */
static bool
first_keys(const Query *q, const PathTarget *t, SiftAggFirstKeys *k)
{
	const int	nd = list_length(q->distinctClause);
	const List *rest = list_copy_tail(q->sortClause, nd);
	Oid			lhs,
				rhs;

	const int	max_cols = (int) sift_limit(first_cols, SIFT_AGG_FIRST_MAX_COLS);

	if (nd > max_cols || list_length(q->sortClause) > max_cols)
		return false;
	foreach_node(SortGroupClause, sgc, q->distinctClause)
	{
		if (!first_col(t, sgc, &k->key_att[k->nkey], &k->key_coll[k->nkey]) || !get_op_hash_functions(sgc->eqop, &lhs, &rhs) || !OidIsValid(sgc->sortop))
			return false;
		k->key_sortop[k->nkey] = sgc->sortop;
		k->key_nulls_first[k->nkey] = sgc->nulls_first;
		k->key_eqop[k->nkey++] = sgc->eqop;
	}
	foreach_node(SortGroupClause, sgc, rest)
	{
		if (!first_col(t, sgc, &k->ord_att[k->nord], &k->ord_coll[k->nord]))
			return false;
		k->ord_sortop[k->nord] = sgc->sortop;
		k->ord_nulls_first[k->nord++] = sgc->nulls_first;
	}
	foreach_node(SortGroupClause, sgc, q->sortClause)
	{
		if (k->nsort >= max_cols || !first_col(t, sgc, &k->sort_att[k->nsort], &k->sort_coll[k->nsort]))
			return false;
		k->sort_op[k->nsort] = sgc->sortop;
		k->sort_nulls_first[k->nsort++] = sgc->nulls_first;
	}
	return true;
}

static List *
keys_pack(const SiftAggFirstKeys *k)
{
	List	   *l = list_make2_int(k->nkey, k->nord);

	for (int i = 0; i < k->nkey; i++)
		l = list_concat(l, list_make5_int(k->key_att[i], (int) k->key_eqop[i], (int) k->key_coll[i], (int) k->key_sortop[i], k->key_nulls_first[i]));
	for (int i = 0; i < k->nord; i++)
		l = list_concat(l, list_make4_int(k->ord_att[i], (int) k->ord_sortop[i], (int) k->ord_coll[i], k->ord_nulls_first[i]));
	l = lappend_int(l, k->nsort);
	for (int i = 0; i < k->nsort; i++)
		l = list_concat(l, list_make4_int(k->sort_att[i], (int) k->sort_op[i], (int) k->sort_coll[i], k->sort_nulls_first[i]));
	return l;
}

static void
keys_unpack(const List *l, SiftAggFirstKeys *k)
{
	int			at = 2;

	k->nkey = list_nth_int(l, 0);
	k->nord = list_nth_int(l, 1);
	for (int i = 0; i < k->nkey; i++, at += 5)
	{
		k->key_att[i] = (AttrNumber) list_nth_int(l, at);
		k->key_eqop[i] = (Oid) list_nth_int(l, at + 1);
		k->key_coll[i] = (Oid) list_nth_int(l, at + 2);
		k->key_sortop[i] = (Oid) list_nth_int(l, at + 3);
		k->key_nulls_first[i] = list_nth_int(l, at + 4);
	}
	for (int i = 0; i < k->nord; i++, at += 4)
	{
		k->ord_att[i] = (AttrNumber) list_nth_int(l, at);
		k->ord_sortop[i] = (Oid) list_nth_int(l, at + 1);
		k->ord_coll[i] = (Oid) list_nth_int(l, at + 2);
		k->ord_nulls_first[i] = list_nth_int(l, at + 3);
	}
	k->nsort = list_nth_int(l, at++);
	for (int i = 0; i < k->nsort; i++, at += 4)
	{
		k->sort_att[i] = (AttrNumber) list_nth_int(l, at);
		k->sort_op[i] = (Oid) list_nth_int(l, at + 1);
		k->sort_coll[i] = (Oid) list_nth_int(l, at + 2);
		k->sort_nulls_first[i] = list_nth_int(l, at + 3);
	}
}

bool
sift_agg_distinct_on(const Plan *p, SiftAggDistinctOn *d)
{
	if (IsA(p, Unique))
	{
		const Unique *u = (const Unique *) p;

		*d = (SiftAggDistinctOn) {outerPlan(p), u->numCols, u->uniqColIdx, u->uniqOperators, u->uniqCollations};
		return true;
	}
	if (!IsA(p, CustomScan) || ((const CustomScan *) p)->methods != &sift_agg_first_plan_methods)
		return false;
	*d = (SiftAggDistinctOn) {0};
	keys_unpack(linitial(((const CustomScan *) p)->custom_private), &d->first);
	d->input = linitial(((const CustomScan *) p)->custom_plans);
	d->nkey = d->first.nkey;
	d->key_att = d->first.key_att;
	d->key_eqop = d->first.key_eqop;
	d->key_coll = d->first.key_coll;
	return true;
}

/* a table the bound format owns is read by the statement */
static bool
reads_owned_table(PlannerInfo *root)
{
	for (int i = 1; i < root->simple_rel_array_size; i++)
	{
		const RelOptInfo *rel = root->simple_rel_array[i];
		AggPlan		p = {0};

		if (rel == NULL || (rel->reloptkind != RELOPT_BASEREL && rel->reloptkind != RELOPT_OTHER_MEMBER_REL) || planner_rt_fetch(i, root)->rtekind != RTE_RELATION)
			continue;
		foreach_ptr(IndexOptInfo, ix, rel->indexlist)
			if (sift_agg_index_owned(ix))
				return true;
		if (sift_agg_plan_table(&p, planner_rt_fetch(i, root)->relid))
			return true;
	}
	return false;
}

/* the node holds the groups in half of hash memory (work_mem * hash_mem_multiplier), and sorts them in half of work_mem */
#define FIRST_HALF_KB		(work_mem / 2)
#define FIRST_HASH_BYTES	(sift_hash_budget() / 2)

/* what PostgreSQL's sort of that many rows of that width costs above its input: the comparisons, and the pages written and read when they do not fit its half of work_mem */
static Cost
sort_cost(double rows, double width, int bound)
{
	const double bytes = Max(rows, 1.0) * width;
	const double pages = ceil(bytes / BLCKSZ);
	Cost		c = 2.0 * cpu_operator_cost * Max(rows, 1.0) * log2(bound > 0 ? Max(2.0, Min(rows, 2.0 * bound)) : Max(rows, 2.0));

	if ((bound == 0 ? bytes : Min(bytes, 2.0 * bound * width)) > (double) (sift_work_budget() / 2))
		c += 2.0 * pages * (0.75 * seq_page_cost + 0.25 * random_page_cost);
	return c;
}

/* the rows of the input once, a hash probe for each, the groups' first rows written and read back when they outgrow the hash memory, and the sort of the groups into the order of the statement */
static void
first_cost(PlannerInfo *root, const Path *child, const SiftAggFirstKeys *k, const List *key_exprs, int bound, Cost *total, double *groups)
{
	const double width = child->pathtarget->width + FIRST_ENTRY_OVERHEAD;
	const double limit = (double) FIRST_HASH_BYTES;
	const double ndv = Max(estimate_num_groups(root, (List *) key_exprs, child->rows, NULL, NULL), 1.0);
	const double outside = ndv * width > limit ? 1.0 - limit / (ndv * width) : 0.0;

	*groups = Min(ndv, Max(child->rows, 1.0));
	*total = child->total_cost + child->rows * cpu_operator_cost * (k->nkey + k->nord + 1) + *groups * cpu_tuple_cost + sort_cost(*groups, width, bound) +
		outside * (2.0 * seq_page_cost * ceil(child->rows * width / BLCKSZ) + 2.0 * cpu_tuple_cost * child->rows);
}

static Plan *first_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

const CustomPathMethods sift_agg_first_path_methods = {"Sift Distinct On", first_plan_path, NULL};

static int
worker_bound(const Query *q)
{
	const int64 bound = sift_agg_topn_bound(q->limitCount, q->limitOffset);

	return q->commandType == CMD_SELECT && q->sortClause != NIL && !q->hasTargetSRFs &&
		q->rowMarks == NIL && q->setOperations == NULL &&
		q->limitOption == LIMIT_OPTION_COUNT && bound > 0 && bound <= INT_MAX / 2 ? (int) bound : 0;
}

static CustomPath *
first_path(PlannerInfo *root, RelOptInfo *rel, Path *child, int bound, bool partial)
{
	SiftAggFirstKeys keys = {0};
	List	   *key_exprs = NIL;
	CustomPath *cp;
	Cost		total;
	double		groups;

	if (child->param_info != NULL || contain_volatile_functions((Node *) child->pathtarget->exprs) || !first_keys(root->parse, child->pathtarget, &keys))
		return NULL;
	for (int i = 0; i < keys.nkey; i++)
		key_exprs = lappend(key_exprs, list_nth(child->pathtarget->exprs, keys.key_att[i] - 1));
	first_cost(root, child, &keys, key_exprs, bound, &total, &groups);
	cp = (CustomPath *) sift_agg_make_path(rel, &sift_agg_first_path_methods, total, total,
		bound > 0 ? Min(groups, bound) : groups, root->sort_pathkeys,
		list_make2(keys_pack(&keys), makeInteger(bound)), list_make1(child));
	cp->path.pathtarget = child->pathtarget;
	cp->path.parallel_safe = child->parallel_safe;
	cp->path.parallel_workers = partial ? child->parallel_workers : 0;
	sift_path_copy_disabled(&cp->path, child);
	return cp;
}

static void
first_add_path(PlannerInfo *root, RelOptInfo *output_rel, Path *child)
{
	CustomPath *cp = first_path(root, output_rel, child, worker_bound(root->parse), false);

	if (cp != NULL)
	{
		sift_agg_force_price(&cp->path);
		add_path(output_rel, &cp->path);
	}
}

/* A group in the global first K must be in the local first K of every participant that saw it. */
static void
first_add_parallel(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, Path *partial)
{
	const int	bound = worker_bound(root->parse);
	CustomPath *local = bound > 0 ? first_path(root, input_rel, partial, bound, true) : NULL;

	if (local != NULL)
	{
		double		rows = local->path.rows * (partial->parallel_workers + (int) parallel_leader_participation);

		first_add_path(root, output_rel, (Path *) create_gather_path(root, input_rel, &local->path, local->path.pathtarget, NULL, &rows));
	}
	first_add_path(root, output_rel, (Path *) create_gather_path(root, input_rel, partial, partial->pathtarget, NULL, NULL));
}

void
sift_agg_first_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	const Query *q = root->parse;
	Path	   *store;

	if (stage != UPPERREL_DISTINCT || !sift_enable_agg || !q->hasDistinctOn || !reads_owned_table(root))
		return;
	if (input_rel->cheapest_total_path != NULL)
		first_add_path(root, output_rel, input_rel->cheapest_total_path);
	if (input_rel->consider_parallel && input_rel->partial_pathlist != NIL)
	{
		Path	   *partial = linitial(input_rel->partial_pathlist);

		if (partial->param_info == NULL)
			first_add_parallel(root, input_rel, output_rel, partial);
	}
	store = sift_agg_rows_store_path(root, input_rel);
	if (store != NULL)
		first_add_path(root, output_rel, store);
}

static Plan *
first_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);

	cs->scan.plan.targetlist = tlist;
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->custom_plans = custom_plans;
	cs->custom_scan_tlist = copyObject(((Plan *) linitial(custom_plans))->targetlist);
	cs->custom_private = best->custom_private;
	cs->methods = &sift_agg_first_plan_methods;
	return &cs->scan.plan;
}

/* ---- the node ---- */

typedef struct FirstState
{
	CustomScanState css;
	PlanState  *child;
	SiftAggFirstKeys keys;
	MemoryContext cx;
	SiftAggFirst *first;
	SiftBlockSort *sorted;
	SiftAggFirstStats done;
	int			bound;
	int			emitted;
	bool		ran;			/* the input is read: the groups are in first, or sorted when the statement has an order */
} FirstState;

static void
first_begin(CustomScanState *node, EState *estate, int eflags)
{
	FirstState *st = (FirstState *) node;
	CustomScan *cs = (CustomScan *) node->ss.ps.plan;

	keys_unpack(linitial(cs->custom_private), &st->keys);
	st->bound = intVal(lsecond(cs->custom_private));
	st->child = ExecInitNode(linitial(cs->custom_plans), estate, eflags);
	node->custom_ps = list_make1(st->child);
}

static void
first_release(FirstState *st)
{
	if (st->first != NULL)
		sift_agg_first_free(st->first);
	if (st->sorted != NULL)
		sift_bsort_end(st->sorted);
	if (st->cx != NULL)
		MemoryContextDelete(st->cx);
	st->first = NULL;
	st->sorted = NULL;
	st->cx = NULL;
	st->ran = false;
	st->emitted = 0;
}

/* the groups' first rows into a sort in the order of the statement, so that no sort of the rows of the input and none of the groups' is left above the node; the groups are gone before the sort merges */
static void
first_sort(FirstState *st)
{
	const SiftAggFirstKeys *k = &st->keys;
	TupleDesc	desc = st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor;
	TupleTableSlot *group = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);

	st->sorted = sift_bsort_begin_tuple(st->cx, desc, k->nsort, (AttrNumber *) k->sort_att, (Oid *) k->sort_op,
										(Oid *) k->sort_coll, (bool *) k->sort_nulls_first,
										(uint64) FIRST_HALF_KB * 1024, st->bound > 0 ? st->bound : -1, false);
	while (sift_agg_first_next(st->first, group))
		sift_bsort_put_slot(st->sorted, group);
	ExecDropSingleTupleTableSlot(group);
	st->done = *sift_agg_first_stats(st->first);
	sift_agg_first_free(st->first);
	st->first = NULL;
	sift_bsort_finish(st->sorted);
}

static void
first_run(FirstState *st)
{
	ExprContext *econtext = st->css.ss.ps.ps_ExprContext;
	MemoryContext old = MemoryContextSwitchTo(st->css.ss.ps.state->es_query_cxt);

	st->cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg first");
	MemoryContextSwitchTo(st->cx);
	st->first = sift_agg_first_new(st->cx, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, &st->keys, FIRST_HASH_BYTES);
	MemoryContextSwitchTo(old);
	for (;;)
	{
		TupleTableSlot *row = ExecProcNode(st->child);

		if (TupIsNull(row))
			break;
		CHECK_FOR_INTERRUPTS();
		MemoryContextSwitchTo(econtext->ecxt_per_tuple_memory);
		sift_agg_first_offer(st->first, row);
		MemoryContextSwitchTo(old);
		ResetExprContext(econtext);
	}
	MemoryContextSwitchTo(st->cx);
	if (st->keys.nsort > 0)
		first_sort(st);
	MemoryContextSwitchTo(old);
	st->ran = true;
}

/* the next group of a statement with no order, as the groups leave the passes */
static bool
first_group(FirstState *st, TupleTableSlot *slot)
{
	MemoryContext old = MemoryContextSwitchTo(st->cx);
	const bool	got = sift_agg_first_next(st->first, slot);

	MemoryContextSwitchTo(old);
	return got;
}

static TupleTableSlot *
first_next(ScanState *ss)
{
	FirstState *st = (FirstState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;

	if (!st->ran)
		first_run(st);
	ExecClearTuple(slot);
	if (st->sorted == NULL)
		return first_group(st, slot) ? slot : NULL;
	if ((st->bound > 0 && st->emitted == st->bound) || !sift_bsort_get_slot(st->sorted, true, slot))
		return NULL;
	if (st->bound > 0)
		st->emitted++;
	return slot;
}

static bool
first_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static TupleTableSlot *
first_exec(CustomScanState *node)
{
	return ExecScan(&node->ss, first_next, first_recheck);
}

static void
first_end(CustomScanState *node)
{
	first_release((FirstState *) node);
	ExecEndNode(((FirstState *) node)->child);
}

static void
first_rescan(CustomScanState *node)
{
	FirstState *st = (FirstState *) node;

	first_release(st);
	st->done = (SiftAggFirstStats) {0};
	sift_cscan_rescan(node);
}

static void
first_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	FirstState *st = (FirstState *) node;
	const SiftAggFirstStats *s = st->first != NULL ? sift_agg_first_stats(st->first) : &st->done;

	ExplainPropertyInteger("Distinct On Key Count", NULL, st->keys.nkey, es);
	ExplainPropertyInteger("Order Key Count", NULL, st->keys.nord, es);
	if (st->bound > 0)
		ExplainPropertyInteger("Worker Row Bound", NULL, st->bound, es);
	if (es->analyze)
	{
		ExplainPropertyInteger("Rows Read", NULL, (int64) s->rows, es);
		ExplainPropertyInteger("Groups", NULL, (int64) s->groups, es);
		ExplainPropertyInteger("Rows Spilled", NULL, (int64) s->spilled_rows, es);
		ExplainPropertyInteger("Spill Passes", NULL, s->passes, es);
	}
}

static const CustomExecMethods first_exec_methods = {
	.CustomName = "Sift Distinct On",
	.BeginCustomScan = first_begin,
	.ExecCustomScan = first_exec,
	.EndCustomScan = first_end,
	.ReScanCustomScan = first_rescan,
	.ExplainCustomScan = first_explain,
};

SIFT_CSCAN_CREATE_STATE(first_create_state, FirstState, first_exec_methods, &TTSOpsMinimalTuple)

const CustomScanMethods sift_agg_first_plan_methods = {"Sift Distinct On", first_create_state};
