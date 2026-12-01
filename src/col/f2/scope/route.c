/*
 * col/f2/scope/route.c - the granule mask of a scan for some keys of a summary (f2_scope_route.h), in the numbering of each part.
 */
#include "postgres.h"

#include "access/table.h"
#include "utils/memutils.h"

#include "core/memtrack.h"
#include "core/popcount.h"
#include "col/f2/cache.h"
#include "col/f2/f2.h"
#include "col/f2/scope/scope.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/route.h"

/* A router earns its cost when the keys take at most this share of the granules; above it the scan reads nearly all of them anyway */
#define ROUTE_MAX_SHARE_PCT		60

static int
part_by_gen(const void *a, const void *b)
{
	const SiftScopeRoutePart *x = a,
			   *y = b;

	return x->part_gen < y->part_gen ? -1 : x->part_gen > y->part_gen;
}

static SiftScopeRouter *
router_of(const SiftScopeMeta *m, const SiftScopeReadMask *mask, const SiftPlanSnapshot *plan)
{
	SiftScopeRouter *r = palloc0(sizeof(SiftScopeRouter));

	r->mask = *mask;
	r->parts = palloc(Max(m->hdr.nparts, 1) * sizeof(SiftScopeRoutePart));
	for (uint32 e = 0; e < m->hdr.nparts; e++)
	{
		const SiftScopePartMapEntry *p = sift_scope_part_at(m, e, &(SiftScopePartMapEntry) {0});

		if (p->part_gen != 0)
			r->parts[r->nparts++] = (SiftScopeRoutePart) {p->part_gen, p->base_granule_idx, p->ngranules,
				sift_rmask_want_span(mask, p->base_granule_idx, p->ngranules)};
	}
	qsort(r->parts, r->nparts, sizeof(SiftScopeRoutePart), part_by_gen);
	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPlanPartList *list = &plan->partlists[i];

		r->parts_touched += plan->partitions[i].l0_slab_blk != InvalidBlockNumber;
		for (int p = 0; p < list->nparts; p++)
			r->parts_touched += sift_scope_router_wants_part(r, list->parts[p].part_gen);
	}
	return r;
}

static void
member_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	const SiftZone z = sift_f2s_slot_zone(p, s, p->sc->member_leaf, g);

	h->member = (SiftScopeZone) {.min = z.min,.max = z.max,.has_min_max = !(z.flags & SIFT_ZONE_NONE)};
}

static void
timed_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	const SiftZone z = sift_f2s_slot_zone(p, s, p->sc->time_leaf, g);

	h->time = (SiftScopeZone) {.min = z.min * p->sc->time_unit,.max = z.max * p->sc->time_unit,.has_min_max = !(z.flags & SIFT_ZONE_NONE)};
	member_head(arg, gidx, h);
}

void
sift_f2s_read_mask(SiftF2ScopeParts *p, const SiftScopeMeta *m, const int64 *keys, uint32 nkeys, const int64 *changed, uint32 nchanged, const SiftScopeSpan *span, SiftScopeReadMask *mask)
{
	const SiftScopeGranSource src = {.arg = p,.head = span->all ? member_head : timed_head};

	sift_scope_rmask_build(m, keys, nkeys, changed, nchanged, &src, span, mask);
}

/* Date month maps store scaled microseconds. An existing map can wrap on dates outside that range. */
static bool
route_time_safe(Relation rel, const SiftPlanSnapshot *plan)
{
	const SiftF2Rel *f = sift_f2_rel(rel);

	for (int i = 0; i < SIFT_MANIFEST_TIME_COLS; i++)
		if (f->spec.time_cols[i] == f->spec.time_col)
		{
			const int64 unit = f->time_unit[i];
			const int flag = i == 0 ? SIFT_PARTENTRY_HAS_TIME0 : SIFT_PARTENTRY_HAS_TIME1;

			if (unit == 1)
				return true;
			for (int j = 0; j < plan->npartitions; j++)
			{
				const SiftPartitionEntry *e = &plan->partitions[j];

				if ((e->flags & flag) && (e->time_min[i] < PG_INT64_MIN / unit || e->time_max[i] > PG_INT64_MAX / unit))
					return false;
			}
			return true;
		}
	return false;
}

static bool
route_mask(Relation rel, SiftF2Store *store, const SiftPlanSnapshot *plan, const SiftScopeMeta *m, int ord, Snapshot snap,
		   const int64 *keys, uint32 nkeys, SiftKeyMap *km, const SiftScopeSpan *span, SiftScopeReadMask *mask)
{
	const SiftManifestRead mr = {.entries = plan->partitions,.n = plan->npartitions,.version = plan->manifest_version};
	const SiftScopeSpan all = SIFT_SPAN_ALL;
	SiftF2ScopeCfg cfg;
	int64	   *changed;
	uint32		nchanged;

	if (!sift_f2s_deltas_clear(rel, store, ord, &mr) || !sift_f2s_pair_edits(rel, ord, m, snap, keys, nkeys, km, &changed, &nchanged))
		return false;
	if (!span->all && !route_time_safe(rel, plan))
		span = &all;
	if (nchanged == 0)
		sift_scope_rmask_build(m, keys, nkeys, NULL, 0, NULL, span, mask);
	else
	{
		SiftF2ScopeParts *p;
		Relation	heap;
		uint64		missing;

		sift_f2s_cfg(rel, store, ord, &cfg);
		if (sift_f2s_mem_leaf(&store->schema->cols[cfg.member_leaf]))
			return false;
		heap = sift_f2s_is_table(store) ? rel : table_open(sift_scope_fact_oid(rel), AccessShareLock);
		p = sift_f2s_parts_new(rel, store, heap, &cfg, snap, NULL, m->hdr.nparts);
		missing = sift_f2s_named_parts(p, plan, m);
		if (missing == 0)
			sift_f2s_read_mask(p, m, keys, nkeys, changed, nchanged, span, mask);
		if (heap != rel)
			table_close(heap, NoLock);
		if (missing != 0)
			return false;
	}
	return mask->kept * 100 <= (uint64) mask->n * ROUTE_MAX_SHARE_PCT;
}

SiftScopeRouter *
sift_f2_scope_build_router(Relation rel, int ord, Snapshot snap, const int64 *keys, uint32 nkeys, SiftKeyMap *km, const SiftScopeSpan *span, MemoryContext mcxt)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	MemoryContext scratch,
				old;
	const SiftPlanSnapshot *plan;
	SiftScopeMeta m;
	const SiftScopeMeta *meta = &m;
	const SiftManifestScopeRef *ref;
	SiftScopeReadMask mask;
	SiftScopeRouter *r = NULL;

	if (snap->snapshot_type != SNAPSHOT_MVCC || sift_f2s_unreadable(rel, store, snap) || !sift_f2s_supported(rel, store, ord))
		return NULL;
	scratch = sift_mem_allocset_create(mcxt, "sift scope router");
	old = MemoryContextSwitchTo(scratch);
	plan = sift_plan_cache_get(rel, scratch);
	ref = sift_f2_scope_ref(plan, ord);
	if (ref != NULL)
		sift_f2_scope_open_ref(rel, ref, &m, SIFT_SMETA_OPEN_LAZY_TOPK);
	if (ref != NULL && sift_f2s_schema_matches(store, meta) && route_mask(rel, store, plan, meta, ord, snap, keys, nkeys, km, span, &mask))
	{
		const Size bytes = Max((mask.n + UINT64CONST(63)) / 64, 1) * sizeof(uint64);

		MemoryContextSwitchTo(mcxt);
		mask.want = memcpy(palloc(bytes), mask.want, bytes);
		r = router_of(meta, &mask, plan);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	return r;
}

static const SiftScopeRoutePart *
route_part(const SiftScopeRouter *r, uint64 part_gen)
{
	uint32		lo = 0,
				hi = r->nparts;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (r->parts[mid].part_gen < part_gen)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < r->nparts && r->parts[lo].part_gen == part_gen ? &r->parts[lo] : NULL;
}

uint32
sift_scope_router_nparts(const SiftScopeRouter *r)
{
	return r->parts_touched;
}

bool
sift_scope_router_wants_part(const SiftScopeRouter *r, uint64 part_gen)
{
	const SiftScopeRoutePart *p = route_part(r, part_gen);

	return p == NULL || p->wanted;
}

bool
sift_scope_router_wants(const SiftScopeRouter *r, uint64 part_gen, uint32 granule)
{
	const SiftScopeRoutePart *p = route_part(r, part_gen);

	return p == NULL || granule >= p->ngranules || sift_rmask_want(&r->mask, p->base + granule);
}

static bool
sift_scope_router_wants_any(const SiftScopeReadMask *mask, const SiftScopeRoutePart *p, uint32 lo, uint32 hi)
{
	return hi > p->ngranules || sift_rmask_want_span(mask, p->base + lo, hi - lo);
}

int
sift_scope_router_filter_spans(const SiftScopeRouter *r, uint64 part_gen, uint32 spans[][2], int nspans)
{
	const SiftScopeRoutePart *p = route_part(r, part_gen);
	int			n = 0;

	if (p == NULL)
		return nspans;
	for (int i = 0; i < nspans; i++)
		if (sift_scope_router_wants_any(&r->mask, p, spans[i][0], spans[i][1]))
		{
			spans[n][0] = spans[i][0];
			spans[n++][1] = spans[i][1];
		}
	return n;
}

bool
sift_scope_router_sparse(const SiftScopeRouter *r, uint64 part_gen, uint32 ngranules)
{
	const SiftScopeRoutePart *p = route_part(r, part_gen);
	uint32		n = Min(ngranules, 9);

	if (p != NULL && ngranules <= p->ngranules)
	{
		n = 0;
		for (uint32 g = p->base, end = g + ngranules; g < end && n <= 8;)
		{
			const uint32 offset = g & 63;
			const uint32 bits = Min(end - g, 64 - offset);

			n += sift_pc64((r->mask.want[g >> 6] >> offset) << (64 - bits));
			g += bits;
		}
	}
	return n <= 8;
}
