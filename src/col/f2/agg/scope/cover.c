/*
 * col/f2/agg/scope/cover.c - F2 helpers for:
 *   1. Top-N window reach check against stored ring and month cubes (plan-time and runtime).
 *   2. Live scope membership proof for literal member arrays (M(K) subset A) and materialized
 *      unique-dimension CTEs (D == M(K)) under the active snapshot.
 */
/* check-memory: allow-allocs bounded member lists and month bucket arrays of one query */
#include "postgres.h"

#include "access/relation.h"
#include "access/table.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "utils/rel.h"

#include "agg/scope/route.h"
#include "col/f2/agg/scope/int.h"
#include "col/f2/cube/meta.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/members.h"
#include "col/f2/scope/scope.h"
#include "core/cmp.h"
#include "core/int_key.h"
#include "core/memtrack.h"

#define SCOPE_TOPN_WINDOW_MAX	4096U

/*
 * Check whether the stored ring and bounded window scan can reach upper bound hi for all keys.
 * Returns false only when the ring misses hi and stored month counts exceed the window read limit.
 */
bool
sift_f2_scope_meta_topk_in_reach(const SiftScopeMeta *meta, const int64 *keys, int nkeys, int64 hi, int want)
{
	const int32 hi_month = sift_scope_month_of(hi);
	uint32		max_req = (uint32) Max(want, 1);

	while (max_req * 4 <= SCOPE_TOPN_WINDOW_MAX)
		max_req *= 4;
	for (int i = 0; i < nkeys; i++)
	{
		SiftScopeL2Root scratch;
		const SiftScopeL2Root *r = sift_scope_l2_find(meta, keys[i], &scratch);
		SiftScopeNewest ring[SIFT_SCOPE_TOPK_CAP];
		uint32		rk,
					nb;
		SiftScopeMonthBucket *bk;
		uint64		rows_above = 0;

		if (r == NULL)
			continue;
		if (!(r->flags & SIFT_L2_HAS_TOPK))
			return false;
		rk = sift_scope_topk_get(meta, r, ring);
		if (rk == 0 || ring[rk - 1].time <= hi || (rk < SIFT_SCOPE_TOPK_CAP && !(r->flags & SIFT_L2_TOPK_PARTIAL)))
			continue;
		nb = sift_scope_monthmap_nmonths(meta, r);
		if (nb == 0)
			continue;
		bk = palloc(sizeof(*bk) * nb);
		nb = sift_scope_monthmap_buckets(meta, r, bk, nb);
		for (uint32 j = 0; j < nb; j++)
		{
			SiftScopeCubeAcc mc;

			if (bk[j].month_id < hi_month)
				break;
			if (!sift_scope_key_cube_mask(meta, r, bk[j].month_id, (SiftScopeNeedMask) {0}, &mc))
				continue;
			if (bk[j].month_id > hi_month)
				rows_above += mc.row_count;
			else if (mc.has_time && mc.time_max > hi)
			{
				if (mc.time_min > hi)
					rows_above += mc.row_count;
				else
					rows_above += (uint64) ((double) mc.row_count *
											(double) (mc.time_max - hi) /
											(double) Max(mc.time_max - mc.time_min, (int64) 1));
			}
			sift_scube_free(&mc);
		}
		pfree(bk);
		if (rows_above + (uint64) Max(want, 1) > (uint64) max_req)
			return false;
	}
	return true;
}

/* Read the exact live sorted deduplicated integer members of one key under snap. */
static bool
live_key_members(Relation base, Relation owner, bool is_table, int ord, Snapshot snap, SiftKeyMap *km,
				 int64 key, int64 **out, int *nout)
{
	Relation	heap = is_table ? base : table_open(base->rd_index->indrelid, AccessShareLock);
	const SiftScopeSpecs *specs = sift_scope_specs(owner);
	const SiftScopeSpec *sspec = specs != NULL && ord < specs->n ? specs->s[ord] : NULL;
	SiftScopeMembers sm = {0};
	SiftF2MemberRead r = {.out = &sm,.keys = &key,.nkeys = 1,.by_key = false};
	MemoryContext cx = sift_mem_allocset_exact_create(CurrentMemoryContext, "sift scope cover members");
	MemoryContext old = MemoryContextSwitchTo(cx);
	const Size	budget = sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 1);
	const Size	share = Max(budget / 4, (Size) SIFT_MEM_GEN_BLOCK);
	bool		ok = false;

	*out = NULL;
	*nout = 0;
	if (sspec != NULL)
	{
		sift_mem_init_sub(&r.mem, "agg_scope_dedup", cx, false, share);
		r.limit = Min(share / (sizeof(int64) + sizeof(uint32)), (Size) (INT_MAX - 1));
		r.rows = sift_spool_budget(share / 16);
		{
			MemoryContext scratch = sift_mem_allocset_exact_create(cx, "sift cover cursor");

			MemoryContextSwitchTo(scratch);
			sift_f2s_read_members(&r, heap, owner, sspec, snap, km);
			MemoryContextSwitchTo(cx);
			MemoryContextDelete(scratch);
		}
		if (r.total <= r.limit)
		{
			if (r.last.weight > 0)
				sift_spool_write(r.rows, &r.last, sizeof(r.last));
			MemoryContextSwitchTo(old);
			*nout = (int) r.total;
			if (r.total > 0)
			{
				*out = palloc((Size) r.total * sizeof(int64));
				sift_spool_rewind(r.rows);
				for (uint32 i = 0; i < r.total; i++)
				{
					SiftF2MemberRow row;

					sift_spool_read(r.rows, &row, sizeof(row));
					(*out)[i] = row.id;
				}
			}
			MemoryContextSwitchTo(cx);
			ok = true;
		}
		(void) sift_mem_used(&r.mem);
		sift_spool_close(r.rows);
		sift_mem_end(&r.mem);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	if (!is_table)
		table_close(heap, NoLock);
	return ok;
}

static bool
subset_sorted(const int64 *sub, int nsub, const int64 *sup, int nsup)
{
	int			i = 0,
				j = 0;

	while (i < nsub && j < nsup)
	{
		if (sub[i] == sup[j])
			i++, j++;
		else if (sub[i] > sup[j])
			j++;
		else
			return false;
	}
	return i == nsub;
}

/* Plan-time check: do sorted unique vals[0..nvals-1] cover all live members of key? */
bool
sift_f2_scope_members_covered(Oid base_oid, Oid summary_oid, int ord, int64 key, const int64 *vals, int nvals)
{
	Relation	base = try_relation_open(base_oid, AccessShareLock);
	Relation	summary = OidIsValid(summary_oid) ? try_index_open(summary_oid, AccessShareLock) : NULL;
	Relation	owner = summary != NULL ? summary : base;
	Snapshot	snap = NULL;
	int64	   *live = NULL;
	int			nlive = 0;
	bool		ok = false;

	if (base != NULL && (!OidIsValid(summary_oid) || summary != NULL))
	{
		snap = sift_f2s_fresh_snapshot();
		if (snap != NULL && live_key_members(base, owner, base->rd_rel->relkind != RELKIND_INDEX, ord, snap, NULL, key, &live, &nlive))
			ok = subset_sorted(live, nlive, vals, nvals);
		if (live != NULL)
			pfree(live);
		if (snap != NULL)
			UnregisterSnapshot(snap);
	}
	if (summary != NULL)
		index_close(summary, NoLock);
	if (base != NULL)
		relation_close(base, NoLock);
	return ok;
}

/*
 * Runtime proof before reading a stored scope summary when the query carries an extra member
 * array filter (has_member_cover: prove M(K) subset A) or a materialized dimension CTE
 * (has_member_rel: prove D == M(K) with unique non-NULL members).
 */
bool
sift_f2_scope_verify_member_cover(CustomScanState *css, const ScopeSpec *sp, Relation base, const SiftF2Scope *sc,
								  SiftKeyMap *km, Snapshot snap, int period, const int64 *keys, uint32 nkeys,
								  const char **fallback)
{
	Relation	owner = sc->summary != NULL ? sc->summary : base;
	int64	   *live = NULL;
	int			nlive = 0;
	bool		ok = false;

	if (!sp->has_member_cover && !sp->has_member_rel)
		return true;
	if (nkeys != 1)
	{
		*fallback = "member coverage proof requires a single bound scope key";
		return false;
	}
	if (!live_key_members(base, owner, sp->is_table, sp->ord, snap, km, keys[0], &live, &nlive))
	{
		*fallback = "live scope member set exceeds memory budget for coverage proof";
		return false;
	}
	if (sp->has_member_cover)
	{
		const CustomScan *cs = (const CustomScan *) css->ss.ps.plan;

		if (cs->custom_exprs == NIL)
			*fallback = "missing member filter expression";
		else
		{
			Expr	   *expr = llast(cs->custom_exprs);
			MemoryContext old_cx = MemoryContextSwitchTo(css->ss.ps.state->es_query_cxt);
			ExprState  *es = ExecInitExpr(expr, &css->ss.ps);
			bool		isnull = false;
			Datum		d;

			MemoryContextSwitchTo(old_cx);
			d = ExecEvalExprSwitchContext(es, css->ss.ps.ps_ExprContext, &isnull);

			if (isnull)
				*fallback = "member filter is NULL";
			else
			{
				int64		stack[64],
						   *vals = NULL;
				const int	nvals = sift_agg_route_keys(exprType((Node *) expr), d, stack, lengthof(stack), &vals);

				if (nvals >= 0 && subset_sorted(live, nlive, vals, nvals))
					ok = true;
				else
					*fallback = "member filter does not cover all live members of the scope key";
				if (vals != NULL && vals != stack)
					pfree(vals);
			}
		}
	}
	else if (sp->has_member_rel)
	{
		const int	idx = 1 + sp->ndim_joins + (sp->key_rel ? 1 : 0);
		PlanState  *ps = list_nth(css->custom_ps, idx);
		int64	   *vals = NULL;
		int			nvals = 0,
					cap = 0;
		bool		bad = false;

		MemoryContext old_cx = MemoryContextSwitchTo(ps->state->es_query_cxt);

		if (period > 0)
			ExecReScan(ps);
		for (;;)
		{
			TupleTableSlot *slot = ExecProcNode(ps);
			bool		isnull = false;
			Datum		d;
			Oid			typid;

			if (TupIsNull(slot))
				break;
			CHECK_FOR_INTERRUPTS();
			d = slot_getattr(slot, 1, &isnull);
			if (isnull)
			{
				if (sp->has_member_subset)
					continue;
				bad = true;
				break;
			}
			typid = TupleDescAttr(slot->tts_tupleDescriptor, 0)->atttypid;
			if (nvals == cap)
			{
				cap = cap == 0 ? 64 : cap * 2;
				vals = vals == NULL ? palloc_array(int64, cap) : repalloc_array(vals, int64, cap);
			}
			vals[nvals++] = sift_int_key(typid, d);
		}
		MemoryContextSwitchTo(old_cx);
		if (sp->has_member_subset)
		{
			if (nvals > 1)
				qsort(vals, nvals, sizeof(int64), sift_cmp_i64);
			ok = subset_sorted(live, nlive, vals, nvals);
		}
		else if (!bad && nvals == nlive)
		{
			if (nvals > 1)
				qsort(vals, nvals, sizeof(int64), sift_cmp_i64);
			for (int i = 1; i < nvals; i++)
				if (vals[i] == vals[i - 1])
				{
					bad = true;
					break;
				}
			if (!bad && (nlive == 0 || memcmp(vals, live, (Size) nlive * sizeof(int64)) == 0))
				ok = true;
		}
		if (!ok)
			*fallback = sp->has_member_subset ? "covering scope does not contain all live members of the scope key" :
				"materialized scope does not match all live members of the scope key";
		if (vals != NULL)
			pfree(vals);
	}
	if (live != NULL)
		pfree(live);
	return ok;
}
