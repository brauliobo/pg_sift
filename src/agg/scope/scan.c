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
#include "catalog/pg_statistic.h"
#include "commands/explain.h"
#include "executor/executor.h"
#include "executor/nodeIndexscan.h"
#include "miscadmin.h"
#include "nodes/extensible.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/datum.h"
#include "utils/typcache.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "agg/agg.h"
#include "agg/cost/card_est.h"
#include "agg/cscan.h"
#include "agg/datum.h"
#include "agg/group/int.h"
#include "agg/group/nan.h"
#include "agg/qual/qual.h"
#include "agg/scan_src.h"
#include "agg/scope/ext.h"
#include "agg/scope/scope.h"
#include "agg/settings.h"
#include "agg/source_rel.h"
#include "agg/vexpr.h"
#include "core/hash.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "port/pg_bitutils.h"

typedef struct ScopeScanSource
{
	ScopeSpec  *spec;
	SiftAggSpec *scan_spec;
	const SiftStoreOps *ops;
	Relation	rel;
	Relation	heap;
	ScanKey		keys;
	int			nkeys;
	struct SiftStoreQuals *table_quals;
	IndexRuntimeKeyInfo *rtkeys;
	int			nrt;
	const struct SiftScopeRouter *router;
	SiftScopeMembers members;
	double		parts;
	int64		pairs;
	Cost		open;
	Cost		body;
	Cost		out;
	Cost		part_cost;
} ScopeScanSource;

typedef struct ScopeScanState
{
	CustomScanState css;
	ScopeScanSource *sources;
	int			nsources;
	ExprState  *key;
	Oid			key_type;
	bool		started;
	const char *serial_why;
	int			par_workers;
	int			workers;
	const char *serial_because;
	MemoryContext gcx;
	SiftAggGroup *group,
			  **groups;
	Datum	   *scope_keys;
	int			key_at;
	SiftAggScanStats stats;
	int64		members;
	int64		nscope_keys;
	Cost		join;
	double		pairs;
	const char *fallback;
} ScopeScanState;

/* What a partition is planned as, which a node whose steps keep no partition still reads its shape from */
static void
scan_source_unpack(ScopeScanSource *src, PlanState *ps, List *scope, List *scan, List *prices)
{
	src->spec = sift_agg_scope_spec_unpack(scope);
	src->scan_spec = sift_agg_spec_unpack(scan, ps->state->es_param_list_info);
	sift_agg_exec_begin(src->scan_spec, ps);
	src->open = strtod(strVal(linitial(prices)), NULL);
	src->body = strtod(strVal(lsecond(prices)), NULL);
	src->out = strtod(strVal(lthird(prices)), NULL);
	src->parts = strtod(strVal(list_nth(prices, 5)), NULL);
	src->part_cost = strtod(strVal(list_nth(prices, 6)), NULL);
	src->ops = sift_store_ops_require(src->spec->relid, src->spec->is_table);
}

static void
scan_source_begin(ScopeScanSource *src, PlanState *ps, List *scope, List *scan, List *prices)
{
	scan_source_unpack(src, ps, scope, scan, prices);
	src->rel = sift_agg_source_open(src->spec->relid, src->spec->is_table, AccessShareLock, NULL);
	if (src->spec->is_table)
	{
		src->heap = src->rel;
		src->table_quals = src->ops->zone->compile_quals(src->rel, src->scan_spec->indexqual, src->scan_spec->jsonqual, ps->state->es_query_cxt);
	}
	else
	{
		src->heap = table_open(src->rel->rd_index->indrelid, AccessShareLock);
		sift_agg_qual_scankeys(ps, src->scan_spec->jsonqual, src->rel, src->scan_spec->indexqual, 1, &src->keys, &src->nkeys, &src->rtkeys, &src->nrt);
	}
}

static void
scan_begin(CustomScanState *node, EState *estate, int eflags)
{
	ScopeScanState *st = (ScopeScanState *) node;
	CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	List	   *scopes = linitial(cs->custom_private);
	List	   *scans = lsecond(cs->custom_private);
	List	   *prices = lthird(cs->custom_private);
	List	   *first_price = linitial(prices);
	const Bitmapset *kept = sift_agg_scope_parts_kept(cs, &node->ss.ps, eflags);
	ListCell   *scope,
			   *scan,
			   *price;

	st->sources = palloc0(Max(bms_num_members(kept), 1) * sizeof(*st->sources));
	st->pairs = strtod(strVal(lfourth(first_price)), NULL);
	st->join = strtod(strVal(list_nth(first_price, 4)), NULL);
	st->serial_why = list_length(scopes) > 1 ? "a scope scan of more than one partition runs in one process" :
		!intVal(list_nth(first_price, 7)) ? "PostgreSQL plans no workers for the statement or its table, or an expression it computes is not parallel safe" : NULL;
	st->par_workers = st->serial_why == NULL && list_length(first_price) > 8 ? intVal(list_nth(first_price, 8)) : 0;
	forthree(scope, scopes, scan, scans, price, prices)
		if (bms_is_member(foreach_current_index(scope), kept))
			scan_source_begin(&st->sources[st->nsources++], &node->ss.ps, lfirst(scope), lfirst(scan), lfirst(price));
	if (st->nsources == 0)
		scan_source_unpack(&st->sources[0], &node->ss.ps, linitial(scopes), linitial(scans), first_price);
	foreach_ptr(Plan, child, cs->custom_plans)
		node->custom_ps = lappend(node->custom_ps, ExecInitNode(child, estate, eflags));
	st->key = ExecInitExpr(linitial(cs->custom_exprs), &node->ss.ps);
	st->key_type = st->sources[0].spec->key_array ? get_element_type(exprType(linitial(cs->custom_exprs))) : exprType(linitial(cs->custom_exprs));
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
	if (!st->sources[0].spec->key_array)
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

static SiftScopeMemberWeight *
weight_entry(const SiftScopeWeights *w, Datum value)
{
	uint32		hash = w->hash == NULL ? (uint32) sift_fmix64(value) : DatumGetUInt32(FunctionCall1Coll(w->hash, C_COLLATION_OID, value));
	uint32		i = hash & w->mask;

	while (w->entries[i].count != 0 && (w->hash == NULL ? w->entries[i].member != value :
										scope_cmp(&w->entries[i].member, &value, w->cmp) != 0))
		i = (i + 1) & w->mask;
	return &w->entries[i];
}

static int
member_weight_cmp(const void *a, const void *b, void *arg)
{ return scope_cmp(&((const SiftScopeMemberWeight *) a)->member, &((const SiftScopeMemberWeight *) b)->member, arg); }

static int32
dedup_find(const int32 *slots, uint32 mask, const SiftScopeMemberWeight *acc, FmgrInfo *cmp, FmgrInfo *hash, Datum value, uint32 *slot_out)
{
	const uint32 h = hash == NULL ? (uint32) sift_fmix64(value) : DatumGetUInt32(FunctionCall1Coll(hash, C_COLLATION_OID, value));
	uint32		s = h & mask;

	while (slots[s] >= 0 && (hash == NULL ? acc[slots[s]].member != value : scope_cmp(&acc[slots[s]].member, &value, cmp) != 0))
		s = (s + 1) & mask;
	*slot_out = s;
	return slots[s];
}

static void
dedup_rehash(int32 *slots, uint64 slot_cap, const SiftScopeMemberWeight *acc, uint32 nacc, FmgrInfo *cmp, FmgrInfo *hash)
{
	uint32		s;

	memset(slots, 0xFF, (Size) slot_cap * sizeof(int32));
	for (uint32 i = 0; i < nacc; i++)
	{ dedup_find(slots, (uint32) (slot_cap - 1), acc, cmp, hash, acc[i].member, &s); slots[s] = (int32) i; }
}

/*
 * Multi-key raw pair probing caps total raw pairs at work_mem, which can trip even when overlapping
 * keys deduplicate well within work_mem. Probe one key at a time into a compact dense-array + int32
 * slot index hash table and reset the per-key scratch context each round so temporary pair memory stays O(1).
 */
static void
key_members_retry_dedup(ScopeScanState *st, ScopeScanSource *src, EState *estate, const Datum *keys, int nkeys)
{
	const Form_pg_attribute att = TupleDescAttr(RelationGetDescr(src->rel), src->spec->member_col - 1);
	const uint64 max_members = Max(((uint64) work_mem * 1024) / (sizeof(Datum) + sizeof(uint32)), 1);
	FmgrInfo   *cmp = scope_comparator(att->atttypid), *hash = NULL;
	SiftMemTracker mt;
	MemoryContext val_cx, key_cx, old;
	int32	   *slots = NULL;
	SiftScopeMemberWeight *acc = NULL;
	uint64		slot_cap = 0, acc_cap = 0;
	uint32		nacc = 0;
	bool		ok = true;

	if (!att->attbyval)
	{
		TypeCacheEntry *type = lookup_type_cache(att->atttypid, TYPECACHE_CMP_PROC_FINFO | TYPECACHE_HASH_PROC_FINFO);
		cmp = &type->cmp_proc_finfo;
		hash = &type->hash_proc_finfo;
	}
	sift_mem_init(&mt, "agg_scope_dedup", CurrentMemoryContext, true, SIFT_BUDGET_WORK_MEM, 1, 1);
	val_cx = !att->attbyval ? sift_mem_allocset_create(mt.root_cx, "sift scope key dedup vals") : NULL;
	key_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope key dedup one");
	old = MemoryContextSwitchTo(key_cx);
	for (int k = 0; k < nkeys && ok; k++)
	{
		SiftScopeMembers one = {0};
		const struct SiftScopeRouter *dummy = NULL;

		MemoryContextReset(key_cx);
		src->ops->scope->key_members(src->heap, src->rel, src->spec->ord, estate->es_snapshot, st->key_type, &keys[k], 1, att->atttypid, src->keys, src->nkeys, key_cx, &one, &dummy);
		if (one.n == 0) continue;
		if (one.member == NULL || one.n > max_members || sift_mem_pressure(&mt, true) == SIFT_MEM_HARD)
		{ ok = false; break; }
		if (slots == NULL)
		{
			slot_cap = pg_nextpower2_64(Max(((uint64) one.n * 10) / 7 + 1, UINT64CONST(64)));
			acc_cap = Min(Max((uint64) one.n, UINT64CONST(64)), max_members);
			if (slot_cap > (UINT64CONST(1) << 30) || sift_mem_would_exceed(&mt, (Size) slot_cap * sizeof(int32) + (Size) acc_cap * sizeof(*acc)))
			{ ok = false; break; }
			slots = MemoryContextAllocExtended(mt.root_cx, (Size) slot_cap * sizeof(int32), MCXT_ALLOC_HUGE);
			acc = MemoryContextAllocExtended(mt.root_cx, (Size) acc_cap * sizeof(*acc), MCXT_ALLOC_HUGE);
			memset(slots, 0xFF, (Size) slot_cap * sizeof(int32));
		}
		for (uint32 i = 0; i < one.n; i++)
		{
			uint32		s;
			int32		idx;

			if (one.nkeys[i] == 0) continue;
			idx = dedup_find(slots, (uint32) (slot_cap - 1), acc, cmp, hash, one.member[i], &s);
			if (idx >= 0) { acc[idx].count += one.nkeys[i]; continue; }
			if (nacc >= max_members) { ok = false; break; }
			if (nacc == acc_cap)
			{
				const uint64 new_cap = Min(Max(acc_cap + acc_cap / 2, (uint64) nacc + 1), max_members);
				const Size	new_sz = (Size) new_cap * sizeof(*acc), old_sz = (Size) acc_cap * sizeof(*acc);
				const Size	extra = new_sz - (old_sz > SIFT_MEM_INIT_BLOCK ? old_sz : 0);

				if (new_sz > MaxAllocSize || sift_mem_would_exceed(&mt, extra)) { ok = false; break; }
				acc = repalloc(acc, new_sz);
				acc_cap = new_cap;
			}
			if (((uint64) nacc + 1) * 10 > slot_cap * 7)
			{
				const uint64 new_scap = slot_cap * 2;

				if (new_scap > (UINT64CONST(1) << 30)) { ok = false; break; }
				pfree(slots);
				slots = NULL;
				if (sift_mem_would_exceed(&mt, (Size) new_scap * sizeof(int32))) { ok = false; break; }
				slots = MemoryContextAllocExtended(mt.root_cx, (Size) new_scap * sizeof(int32), MCXT_ALLOC_HUGE);
				slot_cap = new_scap;
				dedup_rehash(slots, slot_cap, acc, nacc, cmp, hash);
				(void) dedup_find(slots, (uint32) (slot_cap - 1), acc, cmp, hash, one.member[i], &s);
			}
			if (att->attbyval)
				acc[nacc].member = one.member[i];
			else
			{
				MemoryContext prev = MemoryContextSwitchTo(val_cx);
				acc[nacc].member = datumCopy(one.member[i], false, att->attlen);
				MemoryContextSwitchTo(prev);
				if (sift_mem_pressure(&mt, false) == SIFT_MEM_HARD) { ok = false; break; }
			}
			acc[nacc].count = one.nkeys[i];
			slots[s] = (int32) nacc++;
		}
		if (sift_mem_pressure(&mt, true) == SIFT_MEM_HARD) ok = false;
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(key_cx);
	if (ok)
	{
		src->members.n = nacc;
		if (nacc > 0)
		{
			if (nacc > 1) qsort_arg(acc, nacc, sizeof(*acc), member_weight_cmp, cmp);
			src->members.member = MemoryContextAlloc(st->gcx, nacc * sizeof(Datum));
			src->members.nkeys = MemoryContextAlloc(st->gcx, nacc * sizeof(uint32));
			if (!att->attbyval) MemoryContextSetParent(val_cx, st->gcx);
			for (uint32 i = 0; i < nacc; i++)
			{ src->members.member[i] = acc[i].member; src->members.nkeys[i] = acc[i].count; }
		}
	}
	sift_mem_end(&mt);
}

/* The members of the keys as the snapshot sees the pairs, and the granules of the keys when the format routes the scan: what each pass of the scan reads */
static void
key_members(ScopeScanState *st, ScopeScanSource *src, EState *estate, const Datum *keys, int nkeys)
{
	const Form_pg_attribute att = TupleDescAttr(RelationGetDescr(src->rel), src->spec->member_col - 1);
	SiftScopeMembers *m = &src->members;

	src->members = (SiftScopeMembers) {0};
	src->router = NULL;
	src->pairs = 0;
	if (nkeys == 0)
		return;
	src->ops->scope->key_members(src->heap, src->rel, src->spec->ord, estate->es_snapshot, st->key_type, keys, nkeys, att->atttypid, src->keys, src->nkeys, st->gcx, m, &src->router);
	if (m->n > 0 && m->member == NULL && nkeys > 1 && nkeys <= 64)
		key_members_retry_dedup(st, src, estate, keys, nkeys);
	if (m->n > 0 && m->member == NULL)
		src->pairs = m->n;
	else
		for (uint32 i = 0; i < m->n; i++)
			src->pairs += m->nkeys[i];
	st->members += src->pairs;
}

static uint32
row_weight(const SiftScopeWeights *w, const SiftVec *member, uint16 row)
{
	if (w->sorted != NULL)
		return sift_vec_valid_at(member, row) && sift_agg_sorted_member(w->sorted, w->nsorted, sift_vec_int(member, row));

	bool		isnull;
	const Datum value = sift_agg_vec_datum(member, row, w->col.typid, 0, &isnull);
	uint32		count;

	if (isnull)
		return 0;
	count = weight_entry(w, value)->count;
	if (!w->byval && member->type != SVEC_DATUM)
		pfree(DatumGetPointer(value));
	return count;
}

typedef enum WeightMode
{
	WEIGHT_IDEMPOTENT,
	WEIGHT_SCALABLE,
	WEIGHT_LOOP
} WeightMode;

static WeightMode
weight_mode(const SiftAggCall *a)
{
	switch (a->kind)
	{
		case SAGG_MIN:
		case SAGG_MAX:
		case SAGG_COUNT_DISTINCT:
		case SAGG_SUM_DISTINCT:
		case SAGG_AVG_DISTINCT:
		case SAGG_BOOL_OR:
		case SAGG_BOOL_AND:
		case SAGG_ARG_MAX:
		case SAGG_ARG_MIN:
		case SAGG_GROUPING:
			return WEIGHT_IDEMPOTENT;
		case SAGG_COUNT_STAR:
		case SAGG_COUNT:
			return WEIGHT_SCALABLE;
		case SAGG_SUM:
		case SAGG_AVG:
			return (sift_agg_class(a->arg.typid) == SAGG_C_F64 && sift_agg_exact_float) ? WEIGHT_LOOP : WEIGHT_SCALABLE;
		default:
			return WEIGHT_LOOP;
	}
}

static void
scale_wide_add(AggAcc *dst, const SiftVec *v, uint16 r, uint32 mult)
{
	AggAcc		step = {.n = 1};

	switch (v->type)
	{
		case SVEC_NUM256: acc_wide_add_i256(&step, &((const SiftI256 *) v->data)[r]); break;
		case SVEC_NUM128: acc_wide_add_i128(&step, ((const SiftI128 *) v->data)[r]); break;
		default: acc_wide_add_i64(&step, sift_vec_int(v, r)); break;
	}
	for (uint32 m = mult; m != 0; m >>= 1)
	{
		if (m & 1)
			acc_wide_combine(dst, &step);
		if (m > 1)
		{
			AggAcc		dbl = step;

			acc_wide_combine(&step, &dbl);
		}
	}
}

static void
scale_agg_cell(const SiftAggCall *a, AggAcc *acc, const SiftVec *v, uint16 r, uint32 extra)
{
	if (a->kind == SAGG_COUNT_STAR || (is_valid(v, r) && a->kind == SAGG_COUNT))
	{
		acc->n = extra;
		return;
	}
	if (!is_valid(v, r))
	{
		if (sift_agg_agg_takes_nan(a) && acc_nan_row(v, r))
		{
			if (group_sum_wide(a)) acc_wide_set_nan(acc);
			else acc->aux = extra;
		}
		return;
	}
	if (v->type == SVEC_F64)
	{
		fsum_add(acc, ((const double *) v->data)[r], sift_agg_nan_op(a));
		if (fsum_top(acc) >= 0)
		{
			int64 c[3];
			fsum_cols(acc, c);
			for (int k = 0; k < 3; k++) c[k] *= (int64) extra;
			fsum_set_cols(acc, c);
		}
		acc->n = (int64) (((uint64) acc->n & ~SIFT_AGG_FSUM_COUNT_MASK) | (uint64) extra);
	}
	else if (group_sum_wide(a))
		scale_wide_add(acc, v, r, extra);
	else
	{
		const __int128 u = (__int128) sift_vec_int(group_sum_narrow(v), r) * extra;
		acc_set_i128(acc, (SiftI128) {.lo = (uint64) u,.hi = (int64) (u >> 64)});
		acc->n = extra;
	}
}

static void
decrement_weights(SiftBatchSel *active, uint32 *weight, uint16 n_raw)
{
	for (uint16 block = 0; block < (n_raw + 63) / 64; block++)
		for (uint64 remaining = active->mask[block]; remaining != 0; remaining &= remaining - 1)
		{
			unsigned	bit = pg_rightmost_one_pos64(remaining);

			if (--weight[block * 64 + bit] == 0)
			{ active->mask[block] &= ~(UINT64CONST(1) << bit); active->n_active--; }
		}
}

/* The weight of each row of bs in weight[], the rows of a member in *active; the largest weight */
static uint32
weigh_rows(const SiftScopeWeights *w, const SiftVec *member, const SiftBatchSel *bs, uint32 *weight, SiftBatchSel *active)
{
	uint32		max_weight = 0;

	*active = (SiftBatchSel) {.n_raw = bs->n_raw};
	for (uint16 row = 0; row < bs->n_raw; row++)
		if (bs->mask[row >> 6] & (UINT64CONST(1) << (row & 63)))
		{
			weight[row] = row_weight(w, member, row);
			if (weight[row] != 0)
			{ active->mask[row >> 6] |= UINT64CONST(1) << (row & 63); active->n_active++; max_weight = Max(max_weight, weight[row]); }
		}
	return max_weight;
}

/* Hands each row of a member to emit as many times as its weight: the target is a participant of a parallel run, whose aggregates repeat (COUNT, SUM, AVG, MIN, MAX) */
void
sift_agg_scope_emit(const SiftScopeWeights *w, const SiftVec *member, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args, SiftAggBatchFn emit, void *arg)
{
	uint32		weight[SIFT_VEC_LEN] = {0};
	SiftBatchSel active;

	weigh_rows(w, member, bs, weight, &active);
	while (active.n_active != 0)
	{
		CHECK_FOR_INTERRUPTS();
		active.all_active = active.n_active == active.n_raw;
		emit(arg, &active, keys, args);
		decrement_weights(&active, weight, bs->n_raw);
	}
}

void
sift_agg_scope_fold(const SiftScopeWeights *w, const SiftVec *member, SiftAggGroup *group, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args)
{
	uint32		weight[SIFT_VEC_LEN] = {0};
	SiftBatchSel active;
	const uint32 max_weight = weigh_rows(w, member, bs, weight, &active);
	const int	naggs = group->spec->naggs;
	bool		need_extra = false;
	bool		can_scale;

	if (active.n_active == 0)
		return;
	/* Fold every active row once: creates groups, runs idempotent aggs (MIN/MAX/DISTINCT) and the 1st copy of linear aggs. */
	active.all_active = active.n_active == active.n_raw;
	sift_agg_group_update(group, &active, keys, args);
	if (max_weight <= 1)
		return;
	can_scale = sift_agg_group_takes_cells(group);
	for (int j = 0; j < naggs; j++)
	{
		const WeightMode m = weight_mode(&group->spec->agg[j]);

		if (m == WEIGHT_IDEMPOTENT)
			continue;
		need_extra = true;
		if (m != WEIGHT_SCALABLE)
			can_scale = false;
	}
	if (!need_extra)
		return;
	if (can_scale)
	{
		SiftBatchSel extra_bs = {.n_raw = bs->n_raw};
		uint16		last_row = 0;
		AggAcc	   *cells;

		for (uint16 block = 0; block < (bs->n_raw + 63) / 64; block++)
			for (uint64 rem = active.mask[block]; rem != 0; rem &= rem - 1)
			{
				const uint16 r = (uint16) (block * 64 + pg_rightmost_one_pos64(rem));
				if (weight[r] > 1)
				{ extra_bs.mask[r >> 6] |= UINT64CONST(1) << (r & 63); extra_bs.n_active++; last_row = r; }
			}
		extra_bs.all_active = extra_bs.n_active == extra_bs.n_raw;
		cells = palloc((Size) (last_row + 1) * (Size) naggs * sizeof(AggAcc));
		for (uint16 block = 0; block < (bs->n_raw + 63) / 64; block++)
			for (uint64 rem = extra_bs.mask[block]; rem != 0; rem &= rem - 1)
			{
				const uint16 r = (uint16) (block * 64 + pg_rightmost_one_pos64(rem));
				AggAcc	   *row_acc = &cells[(Size) r * naggs];
				memset(row_acc, 0, (Size) naggs * sizeof(AggAcc));
				for (int j = 0; j < naggs; j++)
					if (weight_mode(&group->spec->agg[j]) == WEIGHT_SCALABLE)
						scale_agg_cell(&group->spec->agg[j], &row_acc[j], args[j], r, weight[r] - 1);
			}
		sift_agg_group_update_cells(group, &extra_bs, keys, args, cells);
		pfree(cells);
		return;
	}
	decrement_weights(&active, weight, bs->n_raw);
	while (active.n_active != 0)
	{
		CHECK_FOR_INTERRUPTS();
		active.all_active = active.n_active == active.n_raw;
		sift_agg_group_update(group, &active, keys, args);
		decrement_weights(&active, weight, bs->n_raw);
	}
}

/* Distinct values of the leading member column for key-order share refinement when unweighted granule share overcounts tiny tail parts */
static double
member_ndv(const ScopeScanSource *source, AttrNumber hatt)
{
	const SiftCardStatsView *v = sift_agg_rel_card_view(source->spec->relid, false);
	const int	leaf = sift_agg_rel_card_leaf(source->spec->relid, source->spec->member_col - 1);
	const SiftColCardStats *cs = v != NULL && leaf >= 0 ? sift_card_col(v, (uint32) leaf) : NULL;
	HeapTuple	tp;

	if (cs != NULL && (cs->flags & SIFT_CSTAT_HAS_NDV) && cs->ndv_est > 0)
		return cs->ndv_est;
	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(source->heap)), Int16GetDatum(hatt), BoolGetDatum(false));
	if (HeapTupleIsValid(tp))
	{
		const float4 d = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;
		const double rows = v != NULL && v->total_live_rows > 0 ? (double) v->total_live_rows : (double) source->heap->rd_rel->reltuples;

		ReleaseSysCache(tp);
		return d < 0 ? -d * Max(rows, 1.0) : d;
	}
	return 0;
}

/* The bytes of the data of the array of the members */
static Size
array_bytes(const ScopeScanSource *source)
{
	const SiftScopeMembers *m = &source->members;
	const Form_pg_attribute att = TupleDescAttr(RelationGetDescr(source->rel), source->spec->member_col - 1);
	Size		elem = 0;

	if (att->attbyval)
		return (Size) m->n * att_align_nominal(att->attlen, att->attalign);
	for (uint32 i = 0; i < m->n; i++)
		elem = att_align_nominal(att_addlength_datum(elem, att->attlen, m->member[i]), att->attalign);
	return elem;
}

/* Members whose array would pass the allocation limit pick the rows through the hash of their weights: the scan then reads every granule, in one process or in workers */
static bool
use_hash_filter(const ScopeScanSource *source)
{
	const bool	unnest = source->scan_spec->ext != NULL && source->scan_spec->ext->unnest;

	StaticAssertDecl(ARR_OVERHEAD_NONULLS(1) == 24, "scope_member_array_max matches ARR_OVERHEAD_NONULLS(1)");
	return !source->spec->is_table && !unnest && source->members.member != NULL &&
		array_bytes(source) > (Size) sift_limit(scope_member_array_max, MaxAllocSize - ARR_OVERHEAD_NONULLS(1));
}

static uint64
weight_capacity(const ScopeScanSource *source)
{
	const uint64 n = source->members.n;
	const bool	unnest = source->scan_spec->ext != NULL && source->scan_spec->ext->unnest;

	return n > 0 && (source->spec->is_table || (unnest && !source->spec->once) || use_hash_filter(source) || (!source->spec->once && source->pairs > n)) ?
		Min(pg_nextpower2_64(2 * n), UINT64CONST(1) << 32) : 0;
}

static Cost
source_parallel_body(const ScopeScanState *st, const ScopeScanSource *source, Cost body)
{
	double		div;

	if (st->par_workers <= 0 || source->spec->is_table || !sift_parallel_scan)
		return body;
	div = (double) st->par_workers;
	if (parallel_leader_participation)
	{
		const double leader = 1.0 - 0.3 * st->par_workers;

		if (leader > 0.0)
			div += leader;
	}
	return Min(body, parallel_setup_cost + body / Max(div, 1.0));
}

/* The share of the granules a scan of the members of keys reads: those of the keys when the format routes it, else all of them */
static Cost
source_scan_price(const ScopeScanState *st, const ScopeScanSource *source, bool with_out)
{
	double		share = 1.0,
				parts = source->parts;

	if (source->members.n == 0)
		return 0;
	if (source->router != NULL)
	{
		int64 kept, total;
		source->ops->scope->router_counts(source->router, &kept, &total);
		share = total > 0 ? (double) kept / total : 0;
		parts = source->ops->scope->router_nparts(source->router);
		if (total > 0 && !source->spec->is_table && source->ops->order != NULL &&
			source->ops->order->lead_att(source->spec->relid, false) == source->spec->member_col)
		{
			const double ndv = member_ndv(source, source->rel->rd_index->indkey.values[source->spec->member_col - 1]);
			if (ndv > 0)
				share = Min(share, Max(Min((double) source->members.n / ndv, 1.0), 1.0 / (double) total));
		}
	}
	return source->open + source_parallel_body(st, source, share * source->body) + parts * source->part_cost + (with_out ? source->out : 0);
}

static Size
member_bytes(const ScopeScanSource *source)
{
	const SiftScopeMembers *m = &source->members;
	const Size	pairs = (Size) m->n * (sizeof(Datum) + sizeof(uint32));

	if (m->n > 0 && m->member == NULL)
		return pairs;
	return pairs + (TupleDescAttr(RelationGetDescr(source->rel), source->spec->member_col - 1)->attbyval ? 0 : array_bytes(source)) +
		(Size) weight_capacity(source) * sizeof(SiftScopeMemberWeight);
}

static void
scan_members(ScopeScanState *st, ScopeScanSource *source, EState *estate)
{
	const SiftScopeMembers *m = &source->members;
	const Form_pg_attribute att = TupleDescAttr(RelationGetDescr(source->rel), source->spec->member_col - 1);

	const int	scale = !sift_agg_type_native(att->atttypid) ? SIFT_AGG_SCALE_DATUM : 0;
	SiftScopeWeights weights = {.col = {.attno = source->spec->member_col,.typid = att->atttypid,.scale = scale},.typlen = att->attlen,.byval = att->attbyval};
	SiftAggSpec *spec = source->scan_spec;
	const uint64 cap = weight_capacity(source);

	if (cap > 0)
	{
		if (!att->attbyval)
		{
			TypeCacheEntry *type = lookup_type_cache(att->atttypid, TYPECACHE_CMP_PROC_FINFO | TYPECACHE_HASH_PROC_FINFO);
			weights.cmp = &type->cmp_proc_finfo;
			weights.hash = &type->hash_proc_finfo;
		}
		weights.entries = MemoryContextAllocExtended(CurrentMemoryContext, (Size) cap * sizeof(*weights.entries), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
		weights.mask = (uint32) (cap - 1);
		for (uint32 i = 0; i < m->n; i++)
			*weight_entry(&weights, m->member[i]) = (SiftScopeMemberWeight) {m->member[i], source->spec->once ? 1 : m->nkeys[i]};
		spec = palloc(sizeof(*spec));
		*spec = *source->scan_spec;
		spec->scope_weights = &weights;
	}
	const bool	unnest = source->scan_spec->ext != NULL && source->scan_spec->ext->unnest;

	if (source->spec->is_table)
	{
		if (unnest)
			source->ops->jsonb->unnest_run(spec, st->group, source->rel, NULL, NULL, 0, estate->es_snapshot, source->router, &st->stats, NULL);
		else
			source->ops->zone->scan_table(spec, st->group, source->rel, source->table_quals, estate->es_snapshot, NULL, 0, &st->stats, NULL, NULL, NULL);
		return;
	}
	ArrayType  *members = use_hash_filter(source) ? NULL : construct_array(m->member, m->n, att->atttypid, att->attlen, att->attbyval, att->attalign);
	SiftAggScanSrc src = {.spec = spec,.heap = source->heap,.index = source->rel,.router = source->router,.keys = source->keys,.nkeys = source->nkeys + (members != NULL),.rtkeys = source->rtkeys,
	.nrt = source->nrt,.ops = source->ops};

	if (members != NULL)
		sift_agg_scope_member_key(&src.keys[source->nkeys], source->spec->member_col, members);
	if (unnest)
	{
		source->ops->jsonb->unnest_run(spec, st->group, source->heap, source->rel, src.keys, src.nkeys, estate->es_snapshot, source->router, &st->stats, NULL);
		return;
	}
	st->serial_because = max_parallel_workers_per_gather > 0 ? st->serial_why : NULL;
	if (st->serial_why == NULL)
		st->workers = sift_agg_par_run(&src, st->group, members, source->spec->member_col, estate->es_snapshot, &st->stats, &st->serial_because);
	if (st->workers == 0)
		source->ops->zone->scan_run(spec, st->group, source->heap, source->rel, src.keys, src.nkeys, estate->es_snapshot, NULL, 0, source->router, &st->stats, NULL, NULL, NULL);
}

static void
scan_run_groups(ScopeScanState *st, EState *estate, const Datum *keys, int n, bool by_key, TupleDesc desc)
{
	const int	ng = by_key ? n : 1,
				nper = by_key ? 1 : n,
				ns = st->nsources;
	SiftScopeMembers *km = palloc((Size) ng * ns * sizeof(*km));
	const struct SiftScopeRouter **kr = palloc((Size) ng * ns * sizeof(*kr));
	int64	   *kp = palloc((Size) ng * ns * sizeof(*kp));
	Cost		cost = 0;
	int64		pairs = 0;
	Size		bytes = 0;
	bool		over_mem = false;

	if (by_key)
	{
		st->scope_keys = memcpy(MemoryContextAlloc(st->gcx, (Size) n * sizeof(Datum)), keys, (Size) n * sizeof(Datum));
		st->groups = MemoryContextAllocZero(st->gcx, (Size) n * sizeof(SiftAggGroup *));
		keys = st->scope_keys;
	}
	for (int g = 0; g < ng; g++)
		for (int i = 0; i < ns; i++)
		{
			ScopeScanSource *src = &st->sources[i];
			const int	idx = g * ns + i;

			key_members(st, src, estate, &keys[g], nper);
			km[idx] = src->members;
			kr[idx] = src->router;
			kp[idx] = src->pairs;
			over_mem |= src->members.n > 0 && src->members.member == NULL;
			bytes += member_bytes(src);
			cost += source_scan_price(st, src, !by_key);
			pairs = by_key ? pairs + src->pairs : Max(pairs, src->pairs);
		}
	if (by_key && pairs > 0)
		cost += st->sources[0].out;
	if (over_mem || bytes > (Size) work_mem * 1024)
		st->fallback = "the members of the scope keys exceed work_mem";
	else if (cost > st->join * Max((double) pairs / Max(st->pairs, 1.0), 1.0))
		st->fallback = psprintf("join is cheaper for %d key%s", n, n == 1 ? "" : "s");
	else
		for (int g = 0; g < ng; g++)
		{
			st->group = sift_agg_group_new(st->sources[0].scan_spec, st->gcx, desc);
			if (by_key)
				st->groups[g] = st->group;
			for (int i = 0; i < ns; i++)
			{
				const int	idx = g * ns + i;

				st->sources[i].members = km[idx];
				st->sources[i].router = kr[idx];
				st->sources[i].pairs = kp[idx];
				if (st->sources[i].members.n > 0)
					scan_members(st, &st->sources[i], estate);
			}
			MemoryContextSwitchTo(estate->es_query_cxt);
			sift_agg_group_finish(st->group);
			MemoryContextSwitchTo(st->gcx);
		}
}

static void
scan_run(ScopeScanState *st, EState *estate)
{
	MemoryContext old = MemoryContextSwitchTo(estate->es_query_cxt);
	TupleDesc	desc = st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor;
	const bool	by_key = st->sources[0].spec->by_key;
	Datum	   *scope_keys;
	int			n;

	st->started = true;
	st->gcx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg scope groups");
	scope_keys = run_keys(st, &n);
	st->nscope_keys = n;
	MemoryContextSwitchTo(st->gcx);
	for (int i = 0; i < st->nsources; i++)
	{
		ScopeScanSource *src = &st->sources[i];

		sift_agg_source_enter(src->rel, src->spec->is_table, estate->es_snapshot);
		if (src->spec->is_table)
			src->ops->zone->bind_quals(src->rel, src->table_quals, st->css.ss.ps.ps_ExprContext);
		else if (src->nrt > 0)
			ExecIndexEvalRuntimeKeys(st->css.ss.ps.ps_ExprContext, src->rtkeys, src->nrt);
	}
	if (by_key && n > SCOPE_TOPK_MAX_KEYS)
		st->fallback = "the statement names too many scope keys";
	else if (!by_key || n > 0)
		scan_run_groups(st, estate, scope_keys, n, by_key, desc);
	MemoryContextSwitchTo(old);
}

static TupleTableSlot *
scan_next(ScanState *ss)
{
	ScopeScanState *st = (ScopeScanState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;

	ExecClearTuple(slot);
	MemoryContextSwitchTo(ss->ps.ps_ExprContext->ecxt_per_tuple_memory);
	if (!st->sources[0].spec->by_key)
		return sift_agg_group_next(st->group, slot->tts_values, slot->tts_isnull) ? ExecStoreVirtualTuple(slot) : NULL;
	while (st->key_at < st->nscope_keys && st->groups[st->key_at] != NULL)
	{
		if (sift_agg_group_next(st->groups[st->key_at], slot->tts_values, slot->tts_isnull))
		{
			slot->tts_values[slot->tts_tupleDescriptor->natts - 1] = st->scope_keys[st->key_at];
			slot->tts_isnull[slot->tts_tupleDescriptor->natts - 1] = false;
			return ExecStoreVirtualTuple(slot);
		}
		st->key_at++;
	}
	return NULL;
}

static bool
scan_recheck(ScanState *ss, TupleTableSlot *slot) { return true; }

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

	if (!st->started) scan_run(st, node->ss.ps.state);
	slot = ExecScan(&node->ss, st->fallback != NULL ? join_next : scan_next, scan_recheck);
	MemoryContextSwitchTo(old);
	return slot;
}

static void
scan_reset(ScopeScanState *st)
{
	for (int k = 0; st->groups != NULL && k < st->nscope_keys; k++)
		if (st->groups[k] != NULL) sift_agg_group_free(st->groups[k]);
	if (st->groups == NULL && st->group != NULL) sift_agg_group_free(st->group);
	if (st->gcx != NULL) MemoryContextDelete(st->gcx);
	st->gcx = NULL;
	st->group = NULL; st->groups = NULL; st->scope_keys = NULL; st->key_at = 0;
	st->stats = (SiftAggScanStats) {0};
	st->members = st->nscope_keys = 0;
	st->workers = 0;
	st->serial_because = NULL;
	st->started = false;
	st->fallback = NULL;
	for (int i = 0; i < st->nsources; i++)
		sift_agg_exec_reset(st->sources[i].scan_spec);
}

static void
scan_end(CustomScanState *node)
{
	ScopeScanState *st = (ScopeScanState *) node;

	scan_reset(st);
	foreach_ptr(PlanState, child, node->custom_ps) ExecEndNode(child);
	for (int i = 0; i < st->nsources; i++)
	{
		ScopeScanSource *src = &st->sources[i];
		if (!src->spec->is_table) table_close(src->heap, NoLock);
		sift_agg_source_close(src->rel, src->spec->is_table, NoLock);
	}
}

static void
scan_rescan(CustomScanState *node) { scan_reset((ScopeScanState *) node); sift_cscan_rescan(node); }

static void
scan_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	ScopeScanState *st = (ScopeScanState *) node;
	const ScopeScanSource *src = &st->sources[0];

	const ScopeShow show = {src->rel, src->spec, linitial(((CustomScan *) node->ss.ps.plan)->custom_exprs), st->started ? st->nscope_keys : -1, st->fallback};

	ExplainPropertyText(src->spec->is_table ? "Table" : "Index", get_rel_name(src->spec->relid), es);
	if (st->nsources != 1)
		ExplainPropertyInteger("Partitions Considered", NULL, st->nsources, es);
	if (src->rel != NULL)
		sift_agg_scope_show(&show, &node->ss.ps, ancestors, es);
	ExplainPropertyText("Scope Source", st->fallback != NULL ? "Join" : "Member scan", es);
	if (!st->started || st->fallback != NULL)
		return;
	ExplainPropertyInteger("Scope Members", NULL, st->members, es);
	if (st->nsources == 1 && src->router != NULL)
	{
		int64 kept, total;
		src->ops->scope->router_counts(src->router, &kept, &total);
		ExplainPropertyInteger("Scope Granules Kept", NULL, kept, es);
		ExplainPropertyInteger("Scope Granules Total", NULL, total, es);
	}
	sift_agg_scope_show_scan(&st->stats, st->workers, st->serial_because, src->scan_spec->ext != NULL && src->scan_spec->ext->unnest, es);
}

static const CustomExecMethods scan_exec_methods = {
	.CustomName = "Sift Scope Scan",
	.BeginCustomScan = scan_begin,
	.ExecCustomScan = scan_exec,
	.EndCustomScan = scan_end,
	.ReScanCustomScan = scan_rescan,
	.ExplainCustomScan = scan_explain,
};

SIFT_CSCAN_CREATE_STATE(scan_create_state, ScopeScanState, scan_exec_methods, NULL)

const CustomScanMethods sift_agg_scope_scan_methods = {"Sift Scope Scan", scan_create_state};
