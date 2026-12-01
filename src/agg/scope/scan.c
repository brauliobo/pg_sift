/*
 * agg/scope/scan.c - the executor of a scope aggregate that no cube answers (agg/scope/plan.c, ScopeSpec.scan): the facts of scope key K are the facts whose member is one of the members the
 * pairs give K under the snapshot, so the aggregate is the scan of the relation with that list among its keys, in the granules of K when the format routes the scan (SiftScopeOps.key_members).
 * The plan prices that scan over every granule; the node counts the granules the keys of its run route to and the pairs of their members, and runs the join as written, its child, when the join
 * costs less for them.
 */
/* check-memory: allow-allocs the members of one key and the keys of one scan */
#include "postgres.h"

#include "access/genam.h"
#include "access/table.h"
#include "catalog/pg_type_d.h"
#include "catalog/pg_collation_d.h"
#include "commands/explain.h"
#include "executor/executor.h"
#include "executor/nodeIndexscan.h"
#include "nodes/extensible.h"
#include "nodes/nodeFuncs.h"
#include "utils/array.h"
#include "utils/typcache.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "agg/agg.h"
#include "agg/datum.h"
#include "agg/qual/qual.h"
#include "agg/scan_src.h"
#include "agg/scope/scope.h"
#include "core/memtrack.h"

typedef struct ScopeScanState
{
	CustomScanState css;
	ScopeSpec  *spec;
	SiftAggSpec *scan_spec;
	const SiftStoreOps *ops;
	Relation	rel;			/* the index of the facts */
	Relation	heap;
	ExprState  *key;
	Oid			key_type;
	ScanKey		keys;
	int			nkeys;
	IndexRuntimeKeyInfo *rtkeys;	/* the keys of parameters of the quals: their values are those of each run */
	int			nrt;
	bool		started;
	bool		parallel_safe;
	int			workers;
	MemoryContext gcx;
	SiftAggGroup *group;
	const struct SiftScopeRouter *router;	/* the granules of the key, NULL when the format does not route */
	SiftAggScanStats stats;
	int64		members;
	int64		nscope_keys;	/* the keys of the run: 0 for a NULL key */
	Cost		open;			/* the price of the plan: opening the relation, reading every granule, leaving the groups */
	Cost		body;
	Cost		out;
	Cost		join;
	Cost		part_cost;
	double		parts;
	double		pairs;			/* the pairs the planner expected the join to read */
	const char *fallback;		/* why the run took the join (NULL: it scanned the members) */
} ScopeScanState;

static void
scan_begin(CustomScanState *node, EState *estate, int eflags)
{
	ScopeScanState *st = (ScopeScanState *) node;
	CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	List *prices = lthird(cs->custom_private);

	st->spec = sift_agg_scope_spec_unpack(linitial(cs->custom_private));
	st->scan_spec = sift_agg_spec_unpack(lsecond(cs->custom_private), estate->es_param_list_info);
	sift_agg_exec_begin(st->scan_spec, &node->ss.ps);
	st->open = floatVal(linitial(prices));
	st->body = floatVal(lsecond(prices));
	st->out = floatVal(lthird(prices));
	st->pairs = floatVal(lfourth(prices));
	st->join = floatVal(list_nth(prices, 4));
	st->parts = floatVal(list_nth(prices, 5));
	st->part_cost = floatVal(list_nth(prices, 6));
	st->parallel_safe = intVal(list_nth(prices, 7));
	foreach_ptr(Plan, child, cs->custom_plans)
		node->custom_ps = lappend(node->custom_ps, ExecInitNode(child, estate, eflags));
	st->ops = sift_store_ops_for_oid(st->spec->relid, false);
	st->rel = index_open(st->spec->relid, AccessShareLock);
	st->heap = table_open(st->rel->rd_index->indrelid, AccessShareLock);
	st->key = ExecInitExpr(linitial(cs->custom_exprs), &node->ss.ps);
	st->key_type = st->spec->key_array ? get_element_type(exprType(linitial(cs->custom_exprs))) : exprType(linitial(cs->custom_exprs));
	sift_agg_qual_scankeys(&node->ss.ps, st->scan_spec->jsonqual, st->rel, st->scan_spec->indexqual, 1, &st->keys, &st->nkeys, &st->rtkeys, &st->nrt);
}

/* The keys of the run: the one key, or the distinct elements of the array that are not NULL (none for a NULL key) */
static int
scope_cmp(const void *a, const void *b, void *arg)
{
	return DatumGetInt32(FunctionCall2Coll(arg, C_COLLATION_OID, *(const Datum *) a, *(const Datum *) b));
}

static FmgrInfo *
scope_comparator(Oid type)
{
	return &lookup_type_cache(type, TYPECACHE_CMP_PROC_FINFO)->cmp_proc_finfo;
}

static Datum *
run_keys(ScopeScanState *st, int *n)
{
	bool		isnull;
	const Datum d = ExecEvalExprSwitchContext(st->key, st->css.ss.ps.ps_ExprContext, &isnull);
	Datum	   *vals;
	bool	   *nulls;
	int16		typlen;
	bool		typbyval;
	char		typalign;
	int			m = 0;

	*n = 0;
	if (isnull)
		return NULL;
	if (!st->spec->key_array)
	{
		vals = palloc(sizeof(Datum));
		vals[(*n)++] = d;
		return vals;
	}
	get_typlenbyvalalign(st->key_type, &typlen, &typbyval, &typalign);
	deconstruct_array(DatumGetArrayTypeP(d), st->key_type, typlen, typbyval, typalign, &vals, &nulls, &m);
	for (int i = 0; i < m; i++)
		if (!nulls[i])
			vals[(*n)++] = vals[i];
	FmgrInfo   *cmp = scope_comparator(st->key_type);
	int			u = 0;

	qsort_arg(vals, *n, sizeof(Datum), scope_cmp, cmp);
	for (int i = 0; i < *n; i++)
		if (u == 0 || scope_cmp(&vals[u - 1], &vals[i], cmp) != 0)
			vals[u++] = vals[i];
	*n = u;
	return vals;
}

/* The members of the keys as the snapshot sees the pairs, and the granules of the keys when the format routes the scan: what each pass of the scan reads */
static void
key_members(ScopeScanState *st, EState *estate, const Datum *keys, int nkeys, SiftScopeMembers *m, const struct SiftScopeRouter **router)
{
	const Form_pg_attribute att = TupleDescAttr(RelationGetDescr(st->rel), st->spec->member_col - 1);

	*m = (SiftScopeMembers) {0};
	*router = NULL;
	if (nkeys == 0)
		return;
	st->ops->scope->key_members(st->heap, st->rel, st->spec->ord, estate->es_snapshot, st->key_type, keys, nkeys, att->atttypid, st->keys, st->nkeys, st->gcx, m, router);
	sift_budget_check((Size) m->n * (sizeof(Datum) + sizeof(uint32) + sizeof(SiftScopeMemberWeight)), work_mem, "the members of the scope keys", "work_mem", NULL);
	for (uint32 i = 0; i < m->n; i++)
		st->members += m->nkeys[i];
}

static int
weight_cmp(const void *a, const void *b, void *arg)
{
	return scope_cmp(&((const SiftScopeMemberWeight *) a)->member, &((const SiftScopeMemberWeight *) b)->member, arg);
}

static uint32
row_weight(const SiftScopeWeights *w, const SiftVec *member, uint16 row)
{
	bool		isnull;
	const Datum value = sift_agg_vec_datum(member, row, w->col.typid, 0, &isnull);
	uint32		lo = 0, hi = w->n;

	while (!isnull && lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (scope_cmp(&w->entries[mid].member, &value, w->cmp) < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	uint32		count = !isnull && lo < w->n && scope_cmp(&w->entries[lo].member, &value, w->cmp) == 0 ? w->entries[lo].count : 0;

	if (!isnull && !w->byval && member->type != SVEC_DATUM)
		pfree(DatumGetPointer(value));
	return count;
}

void
sift_agg_scope_fold(const SiftScopeWeights *w, const SiftVec *member, SiftAggGroup *group, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args)
{
	uint32		count[SIFT_VEC_LEN];
	SiftBatchSel active = {.n_raw = bs->n_raw};
	uint32		max_count = 0;

	for (uint16 i = 0; i < bs->n_raw; i++)
	{
		count[i] = (bs->mask[i >> 6] >> (i & 63) & 1) ? row_weight(w, member, i) : 0;
		max_count = Max(max_count, count[i]);
	}
	for (uint32 pass = 0; pass < max_count; pass++)
	{
		memset(active.mask, 0, sizeof(active.mask));
		active.n_active = 0;
		for (uint16 i = 0; i < bs->n_raw; i++)
			if (count[i] > pass)
			{
				active.mask[i >> 6] |= UINT64CONST(1) << (i & 63);
				active.n_active++;
			}
		active.all_active = active.n_active == active.n_raw;
		sift_agg_group_update(group, &active, keys, args);
	}
}

/* The share of the granules a scan of the members of keys reads: those of the keys when the format routes it, else all of them */
static double
routed_share(ScopeScanState *st, const struct SiftScopeRouter *router)
{
	int64		kept,
				total;

	if (router == NULL)
		return 1.0;
	st->ops->scope->router_counts(router, &kept, &total);
	return total > 0 ? (double) kept / total : 0.0;
}

static void
scan_members(ScopeScanState *st, EState *estate, const SiftScopeMembers *m)
{
	const Form_pg_attribute att = TupleDescAttr(RelationGetDescr(st->rel), st->spec->member_col - 1);
	ArrayType  *members = construct_array(m->member, m->n, att->atttypid, att->attlen, att->attbyval, att->attalign);
	SiftScopeWeights weights = {.col = {.attno = st->spec->member_col,.typid = att->atttypid},.n = m->n,.byval = att->attbyval};
	SiftAggSpec *spec = st->scan_spec;

	if (!st->spec->once && st->members > m->n)
	{
		weights.cmp = scope_comparator(att->atttypid);
		weights.entries = palloc((Size) m->n * sizeof(*weights.entries));
		for (uint32 i = 0; i < m->n; i++)
			weights.entries[i] = (SiftScopeMemberWeight) {m->member[i], m->nkeys[i]};
		qsort_arg(weights.entries, m->n, sizeof(*weights.entries), weight_cmp, weights.cmp);
		spec = palloc(sizeof(*spec));
		*spec = *st->scan_spec;
		spec->scope_weights = &weights;
	}
	SiftAggScanSrc src = {.spec = spec,.heap = st->heap,.index = st->rel,.router = st->router,.keys = st->keys,.nkeys = st->nkeys + 1,.nrt = st->nrt,.ops = st->ops};

	sift_agg_scope_member_key(&src.keys[st->nkeys], st->spec->member_col, members);
	if (st->parallel_safe && spec->scope_weights == NULL)
		st->workers = sift_agg_par_run(&src, st->group, members, st->spec->member_col, estate->es_snapshot, &st->stats);
	if (st->workers == 0)
		st->ops->zone->scan_run(spec, st->group, st->heap, st->rel, src.keys, src.nkeys, estate->es_snapshot, NULL, 0, st->router, &st->stats, NULL, NULL, NULL);
}

/* The price of the join, the child: the planner's for the pairs it expected, which grows with the pairs the members of the keys have */
static Cost
join_price(const ScopeScanState *st)
{
	return st->join * Max(st->members / st->pairs, 1.0);
}

static void
scan_run(ScopeScanState *st, EState *estate)
{
	MemoryContext old = MemoryContextSwitchTo(estate->es_query_cxt);
	Datum	   *scope_keys;
	int			n;
	SiftScopeMembers m;
	double		parts;

	st->started = true;
	sift_agg_source_enter(st->rel, false, estate->es_snapshot);
	if (st->nrt > 0)
		ExecIndexEvalRuntimeKeys(st->css.ss.ps.ps_ExprContext, st->rtkeys, st->nrt);
	st->gcx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg scope groups");
	st->group = sift_agg_group_new(st->scan_spec, st->gcx, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
	scope_keys = run_keys(st, &n);
	st->nscope_keys = n;
	MemoryContextSwitchTo(st->gcx);
	key_members(st, estate, scope_keys, n, &m, &st->router);
	parts = st->router != NULL ? st->ops->scope->router_nparts(st->router) : st->parts;
	if (m.n > 0 && st->open + routed_share(st, st->router) * st->body + parts * st->part_cost + st->out > join_price(st))
		st->fallback = psprintf("join is cheaper for %d key%s", n, n == 1 ? "" : "s");
	else if (m.n > 0)
		scan_members(st, estate, &m);
	MemoryContextSwitchTo(estate->es_query_cxt);
	sift_agg_group_finish(st->group);
	MemoryContextSwitchTo(old);
}

static TupleTableSlot *
scan_next(ScanState *ss)
{
	ScopeScanState *st = (ScopeScanState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;

	ExecClearTuple(slot);
	MemoryContextSwitchTo(ss->ps.ps_ExprContext->ecxt_per_tuple_memory);
	if (!sift_agg_group_next(st->group, slot->tts_values, slot->tts_isnull))
		return NULL;
	return ExecStoreVirtualTuple(slot);
}

static bool
scan_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

/* The rows of the join are the node's own: the slot the child leaves its rows in is not the kind of slot the parents of this node were compiled against */
static TupleTableSlot *
join_next(ScanState *ss)
{
	TupleTableSlot *row = ExecProcNode((PlanState *) linitial(((CustomScanState *) ss)->custom_ps));

	return TupIsNull(row) ? NULL : ExecCopySlot(ss->ss_ScanTupleSlot, row);
}

static TupleTableSlot *
scan_exec(CustomScanState *node)
{
	ScopeScanState *st = (ScopeScanState *) node;
	MemoryContext old = CurrentMemoryContext;
	TupleTableSlot *slot;

	if (!st->started)
		scan_run(st, node->ss.ps.state);
	slot = ExecScan(&node->ss, st->fallback != NULL ? join_next : scan_next, scan_recheck);

	MemoryContextSwitchTo(old);
	return slot;
}

static void
scan_reset(ScopeScanState *st)
{
	if (st->group != NULL)
		sift_agg_group_free(st->group);
	if (st->gcx != NULL)
		MemoryContextDelete(st->gcx);
	st->gcx = NULL;
	st->group = NULL;
	st->router = NULL;
	st->stats = (SiftAggScanStats) {0};
	st->members = st->nscope_keys = 0;
	st->workers = 0;
	st->started = false;
	st->fallback = NULL;
}

static void
scan_end(CustomScanState *node)
{
	ScopeScanState *st = (ScopeScanState *) node;

	scan_reset(st);
	foreach_ptr(PlanState, child, node->custom_ps)
		ExecEndNode(child);
	table_close(st->heap, AccessShareLock);
	index_close(st->rel, AccessShareLock);
}

static void
scan_rescan(CustomScanState *node)
{
	scan_reset((ScopeScanState *) node);
	foreach_ptr(PlanState, child, node->custom_ps)
	{
		if (node->ss.ps.chgParam != NULL)
			UpdateChangedParamSet(child, node->ss.ps.chgParam);
		if (child->chgParam == NULL)
			ExecReScan(child);
	}
}

static void
scan_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	ScopeScanState *st = (ScopeScanState *) node;
	int64		kept,
				total;

	const ScopeShow show = {st->rel, st->spec, linitial(((CustomScan *) node->ss.ps.plan)->custom_exprs), st->started ? st->nscope_keys : -1, st->fallback};

	ExplainPropertyText("Index", RelationGetRelationName(st->rel), es);
	sift_agg_scope_show(&show, &node->ss.ps, ancestors, es);
	ExplainPropertyText("Scope Source", st->fallback != NULL ? "Join" : "Member scan", es);
	if (!st->started || st->fallback != NULL)
		return;
	ExplainPropertyInteger("Scope Members", NULL, st->members, es);
	if (st->router != NULL)
	{
		st->ops->scope->router_counts(st->router, &kept, &total);
		ExplainPropertyInteger("Scope Granules Kept", NULL, kept, es);
		ExplainPropertyInteger("Scope Granules Total", NULL, total, es);
	}
	if (st->workers > 0)
		ExplainPropertyInteger("Workers Launched", NULL, st->workers, es);
	ExplainPropertyUInteger("Rows Checked Against Heap", NULL, st->stats.heap_vet_rows, es);
}

static const CustomExecMethods scan_exec_methods = {
	.CustomName = "Sift Scope Scan",
	.BeginCustomScan = scan_begin,
	.ExecCustomScan = scan_exec,
	.EndCustomScan = scan_end,
	.ReScanCustomScan = scan_rescan,
	.ExplainCustomScan = scan_explain,
};

static Node *
scan_create_state(CustomScan *cscan)
{
	ScopeScanState *st = (ScopeScanState *) newNode(sizeof(ScopeScanState), T_CustomScanState);

	st->css.methods = &scan_exec_methods;
	return (Node *) st;
}

const CustomScanMethods sift_agg_scope_scan_methods = {"Sift Scope Scan", scan_create_state};
