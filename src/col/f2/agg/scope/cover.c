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
 * Prove M(scope_b, key) subset M(cover_scope, cover_key) under snap without materializing the
 * covering 2-leg UNION. When scope_b's pairs relation matches leg1.via_rel on the same columns,
 * a single btree probe on leg1(key, cover_key) proves containment in O(1); otherwise fall back
 * to probing each live member of scope_b directly in O(|scope_b|), failing fast on first miss.
 */
static bool
verify_cover_probe(CustomScanState *css, const ScopeSpec *sp, Relation base, Relation owner,
				   SiftKeyMap *km, Snapshot snap, int64 key, const char **fallback)
{
	SiftScopeUnionProbe pr;
	SiftScopeLeg blegs[2];
	int64	   *live = NULL;
	int			nlive = 0;
	bool		ok = true;

	if (!sift_agg_scope_union_probe_open(&pr, sp->cover_scope_ix, sp->cover_scope_ord, sp->cover_key))
	{
		*fallback = "covering scope probe indexes are unavailable";
		return false;
	}
	if (sift_scope_legs(owner, sp->ord, blegs) == 1 &&
		blegs[0].rel == pr.legs[1].via_rel &&
		blegs[0].member == pr.legs[1].via_member &&
		blegs[0].key == pr.legs[1].via_join &&
		(pr.legs[1].via_pred == NIL || equal(pr.legs[1].via_pred, blegs[0].pred)) &&
		sift_agg_scope_union_probe_has_via_key(&pr, key, snap))
	{
		sift_agg_scope_union_probe_close(&pr);
		return true;
	}
	if (!live_key_members(base, owner, sp->is_table, sp->ord, snap, km, key, &live, &nlive))
	{
		sift_agg_scope_union_probe_close(&pr);
		*fallback = "live scope member set exceeds memory budget for coverage proof";
		return false;
	}
	for (int i = 0; i < nlive; i++)
	{
		CHECK_FOR_INTERRUPTS();
		if (!sift_agg_scope_union_probe_has_member(&pr, live[i], css->ss.ps.ps_ExprContext, snap))
		{
			ok = false;
			break;
		}
	}
	if (live != NULL)
		pfree(live);
	sift_agg_scope_union_probe_close(&pr);
	if (!ok)
		*fallback = "covering scope does not contain all live members of the scope key";
	return ok;
}

/*
 * Runtime proof before reading a stored scope summary when the query carries an extra member
 * array filter (has_member_cover: prove M(K) subset A), a materialized dimension CTE
 * (has_member_rel: prove D == M(K) or M(K) subset D), or a 2-leg UNION covering semi-join
 * (has_cover_probe: prove M(K) subset M(cover_scope, cover_key) via direct btree probes).
 */
bool
sift_f2_scope_verify_member_cover(CustomScanState *css, const ScopeSpec *sp, Relation base, const SiftF2Scope *sc,
								  SiftKeyMap *km, Snapshot snap, ExprState *member_cover, Oid member_cover_type,
								  const int64 *keys, uint32 nkeys, const char **fallback)
{
	Relation	owner = sc->summary != NULL ? sc->summary : base;
	int64	   *live = NULL;
	int			nlive = 0;
	bool		ok = false;

	if (!sp->has_member_cover && !sp->has_member_rel && !sp->has_cover_probe)
		return true;
	if (nkeys != 1)
	{
		*fallback = "member coverage proof requires a single bound scope key";
		return false;
	}
	if (sp->has_cover_probe)
		return verify_cover_probe(css, sp, base, owner, km, snap, keys[0], fallback);
	if (!live_key_members(base, owner, sp->is_table, sp->ord, snap, km, keys[0], &live, &nlive))
	{
		*fallback = "live scope member set exceeds memory budget for coverage proof";
		return false;
	}
	if (sp->has_member_cover)
	{
		if (member_cover == NULL)
			*fallback = "missing member filter expression";
		else
		{
			bool		isnull = false;
			Datum		d = ExecEvalExprSwitchContext(member_cover, css->ss.ps.ps_ExprContext, &isnull);

			if (isnull)
				*fallback = "member filter is NULL";
			else
			{
				int64		stack[64],
						   *vals = NULL;
				const int	nvals = sift_agg_route_keys(member_cover_type, d, stack, lengthof(stack), &vals);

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
		if (sp->has_member_subset && nlive == 0)
			ok = true;
		else
		{
			SiftScopeInputLayout layout;
			PlanState  *ps;
			uint8	   *seen = nlive > 0 ? palloc0(((Size) nlive + 7) / 8) : NULL;
			int			nseen = 0;
			bool		bad = false;
			MemoryContext old_cx;

			sift_agg_scope_input_layout(sp, list_length(css->custom_ps), -1, &layout);
			SIFT_INVARIANT(layout.ps_member_rel >= 0, "scope member_rel child missing from layout");
			ps = list_nth(css->custom_ps, layout.ps_member_rel);
			old_cx = MemoryContextSwitchTo(ps->state->es_query_cxt);

			for (;;)
			{
				TupleTableSlot *slot = ExecProcNode(ps);
				bool		isnull = false;
				Datum		d;
				Oid			typid;
				int64		v;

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
				v = sift_int_key(typid, d);
				if (sp->has_member_subset)
				{
					const uint32 pos = sift_i64_lower_bound(live, (uint32) nlive, v);

					if (pos < (uint32) nlive && live[pos] == v && !(seen[pos >> 3] & (1U << (pos & 7))))
					{
						seen[pos >> 3] |= (uint8) (1U << (pos & 7));
						if (++nseen == nlive)
							break;
					}
				}
				else
				{
					const uint32 pos = nlive > 0 ? sift_i64_lower_bound(live, (uint32) nlive, v) : 0;

					if (pos >= (uint32) nlive || live[pos] != v || (seen[pos >> 3] & (1U << (pos & 7))))
					{
						bad = true;
						break;
					}
					seen[pos >> 3] |= (uint8) (1U << (pos & 7));
					nseen++;
				}
			}
			MemoryContextSwitchTo(old_cx);
			ok = sp->has_member_subset ? (nseen == nlive) : (!bad && nseen == nlive);
			if (seen != NULL)
				pfree(seen);
		}
		if (!ok)
			*fallback = sp->has_member_subset ? "covering scope does not contain all live members of the scope key" :
				"materialized scope does not match all live members of the scope key";
	}
	if (live != NULL)
		pfree(live);
	return ok;
}
