/*
 * col/f2/scope/ent_batch.c - the cubes of a batch of members of the entity parts (SiftScopeEntity.members_cubes): the granules whose member zone holds one of them are decoded once for
 * all of them, however many of the members the granule holds.
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/marks.h"
#include "col/f2/pred/pred.h"
#include "col/f2/scope/mem.h"
#include "col/granule/filter.h"
#include "col/skip/skip.h"
#include "col/f2/cube/span.h"
#include "core/cmp.h"

#define BATCH_MAX SIFT_SCOPE_MEMBERS_BATCH

/* The slot of a member in the batch: open-addressed, 2 * BATCH_MAX slots of idx + 1 */
static inline uint32
member_at(const int64 *members, const uint16 *ht, int64 member)
{
	uint32		at = (uint32) (((uint64) member * UINT64_C(0x9E3779B97F4A7C15)) >> 40) & (2 * BATCH_MAX - 1);

	while (ht[at] != 0 && members[ht[at] - 1] != member)
		at = (at + 1) & (2 * BATCH_MAX - 1);
	return at;
}

/* A granule whose time zone leaves the span holds no row of it */
static bool
zone_meets_span(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const SiftScopeSpan *span)
{
	SiftZone	z;

	if (span->all)
		return true;
	z = sift_f2s_slot_zone(p, s, p->sc->time_leaf, g);
	return !(z.flags & SIFT_ZONE_NONE) && sift_scope_span_meets(span, sift_scope_scale_time(z.min, p->sc->time_unit), sift_scope_scale_time(z.max, p->sc->time_unit));
}

static void
fold_granule(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const int64 *members, const uint16 *ht,
			 SiftScopeSpan span, SiftScopeCubeAcc *out, MemoryContext out_cx)
{
	const uint16 *gone;
	const uint32 ngone = sift_f2s_granule_excl(p, s, g, &gone);
	uint16		rows[SIFT_GRANULE_ROWS];
	uint16		owners[SIFT_GRANULE_ROWS];
	uint32		n = 0;
	SiftScopeRows r = {0};
	int64	   *sel_members;
	MemoryContext old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));

	sift_f2s_decode_cols(p, s, g, NULL, 0, SIFT_F2S_NEED_MEMBER, &r);
	sel_members = palloc(Max(r.n, 1) * sizeof(*sel_members));
	for (uint32 i = 0; i < r.n; i++)
	{
		uint16		slot;

		if ((r.excluded != NULL && r.excluded[i]) || r.member_null[i] || sift_f2s_has_row(gone, ngone, i))
			continue;
		slot = ht[member_at(members, ht, r.member[i])];
		if (slot != 0)
		{
			Assert(n < lengthof(rows));
			sel_members[n] = r.member[i];
			rows[n] = i;
			owners[n++] = slot - 1;
		}
	}
	if (n > 0)
	{
		sift_f2s_decode_cols(p, s, g, rows, n, SIFT_F2S_NEED_ALL & ~SIFT_F2S_NEED_MEMBER, &r);
		r.member = sel_members;
		r.member_null = palloc0(n);
	}
	MemoryContextSwitchTo(out_cx);
	for (uint32 i = 0; i < n; i++)
		if (span.all || sift_scope_span_has(&span, r.time[i], r.time_null[i]))
			sift_scube_add_row(&out[owners[i]], &r, i, NULL, p->sc->bin_cut);
	MemoryContextSwitchTo(old);
}

static void
fold_part(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftF2Rel *f, const SiftF2KeySet *keys, const SiftKeyPlan *plan,
		  SiftColPred pred, SiftPredSet *ps, const int64 *members, const uint16 *ht, SiftScopeSpan span,
		  SiftScopeCubeAcc *out, MemoryContext out_cx)
{
	const SiftColDef *def = &p->store->schema->cols[pred.col];
	const int	leaf = sift_f2s_slot_phys(p, s, pred.col);
	SiftPart   *part = sift_f2s_slot_part(p, s);
	SiftF2Spans spans;
	int			ns = 1;
	const bool	coded = p->sc->mem != NULL;
	const SiftPartDict *dict;
	const SiftDictPredCache *dc;
	SiftSkipReader *skip;
	SiftSkipQuery *query;

	if (leaf < 0)
		return;
	spans.items = spans.local;
	spans.local[0][0] = s->phys_first;
	spans.local[0][1] = s->phys_first + s->ng;
	if (s->map == NULL)
		ns = sift_f2_granule_spans(p->rel, part, f, keys, plan, &spans, CurrentMemoryContext);
	if (ns == 0)
	{
		sift_f2_spans_release(&spans);
		return;
	}
	pred.col = leaf;
	dict = coded ? sift_part_dict_load(p->rel, part, leaf, SIFT_DICT_KIND_STR) : NULL;
	dc = dict != NULL ? sift_dict_pred_prepare(&pred, dict->n, dict->off, dict->bytes) : NULL;
	if (dc != NULL && dc->n_matches == 0)
	{
		sift_f2_spans_release(&spans);
		return;
	}
	skip = sift_skip_open(p->rel, part);
	query = sift_skip_query(skip, def, &pred, dc, ps);
	for (int j = 0; j < ns; j++)
	{
		const uint32 lo = Max(spans.items[j][0], s->phys_first);
		const uint32 hi = Min(spans.items[j][1], s->phys_first + s->ng);

		for (uint32 g = lo; g < hi; g++)
		{
			const SiftZone z = sift_f2s_slot_zone(p, s, p->sc->member_leaf, g);

			if (!zone_meets_span(p, s, g, &span))
				continue;
			if (!coded && sift_f2_zone_verdict(def, &pred, &z, sift_f2s_slot_gdir(p, s)[g].nrows, false, ps) == Z_NONE)
				continue;
			if (query != NULL && sift_skip_probe(p->rel, part, skip, query, g, false) == SIFT_SKIP_PRUNE)
				continue;
			fold_granule(p, s, g, members, ht, span, out, out_cx);
		}
	}
	sift_f2_spans_release(&spans);
}

void
sift_f2s_member_mask(void *arg, const int64 *members, uint32 n, uint32 first, uint32 ng, bool *keep)
{
	SiftF2ScopeParts *p = arg;
	uint32		local;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, first, &local);
	SiftF2Mem  *mem = p->sc->mem;
	int			leaf = sift_f2s_slot_phys(p, s, p->sc->member_leaf);
	const SiftColDef *def = &p->store->schema->cols[p->sc->member_leaf];
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope member filter");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftPart   *part = sift_f2s_slot_part(p, s);
	const SiftPartDict *dict = leaf >= 0 ? sift_part_dict_load(p->rel, part, leaf, SIFT_DICT_KIND_STR) : NULL;
	SiftSkipReader *skip = leaf >= 0 ? sift_skip_open(p->rel, part) : NULL;

	Assert(local == s->phys_first);
	if (leaf < 0)
	{
		memset(keep, true, ng);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cx);
		return;
	}
	sift_f2s_mem_hold(mem);
	MemoryContext batch = sift_mem_allocset_create(cx, "sift scope filter batch");
	for (uint32 at = 0; at < n;)
	{
		SiftColValue values[BATCH_MAX] = {0};
		SiftColPred pred = {.col = leaf,.op = SIFT_COLOP_IN,.nvals = Min(n - at, BATCH_MAX),.vals = values};
		SiftPredSet ps = {.cx = batch};
		const SiftDictPredCache *dc;
		SiftSkipQuery *query;

		MemoryContextSwitchTo(batch);
		for (uint32 i = 0; i < pred.nvals; i++)
			values[i].v.s = sift_f2s_mem_bytes(mem, members[at + i], &values[i].len);
		dc = dict != NULL ? sift_dict_pred_prepare(&pred, dict->n, dict->off, dict->bytes) : NULL;
		if (dc == NULL || dc->n_matches != 0)
		{
			query = sift_skip_query(skip, def, &pred, dc, &ps);
			for (uint32 g = 0; g < ng; g++)
				if (!keep[g])
					keep[g] = query == NULL || sift_skip_probe(p->rel, part, skip, query, local + g, false) != SIFT_SKIP_PRUNE;
		}
		at += pred.nvals;
		MemoryContextSwitchTo(cx);
		MemoryContextReset(batch);
	}
	sift_f2s_mem_release(mem);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

/* When SEC_SCOPE_ENTITY_MONTH is absent, restrict part scans using SEC_SCOPE_ENT_ROUTE (or SEC_SCOPE_MEMBER_KEYS) + L1 member Blooms */
static bool *
route_want_slots(SiftF2ScopeParts *p, const int64 *members, uint32 n)
{
	const SiftScopeMeta *m = p->meta;
	uint64		rgen = 0;
	bool		use_ent_route;
	bool		use_member_keys;
	int64		homes[64];
	int64	   *all_homes = NULL;
	uint32		nhomes_all = 0,
				cap_homes = 0;
	bool	   *want;

	if (m == NULL || p->n == 0)
		return NULL;
	use_ent_route = m->ent_route.len > 0 && sift_scope_ent_route_gen(m, &rgen);
	use_member_keys = !use_ent_route && (m->pair_ckpt_v2.len > 0 || m->member_keys.len > 0);
	if (!use_ent_route && !use_member_keys)
		return NULL;
	for (uint32 i = 0; i < n; i++)
	{
		uint32		nh = 0;

		if (use_ent_route)
		{
			SiftEntRouteKind rk = sift_scope_ent_route(m, members[i], homes, lengthof(homes), &nh);

			if (rk == SIFT_ROUTE_NONE)
				continue;
			if (nh > lengthof(homes))
			{
				if (all_homes != NULL)
					pfree(all_homes);
				return NULL;
			}
		}
		else
		{
			nh = sift_scope_member_keys(m, members[i], homes, lengthof(homes));
			if (nh == 0 || nh > lengthof(homes))
			{
				if (all_homes != NULL)
					pfree(all_homes);
				return NULL;
			}
		}
		for (uint32 j = 0; j < nh; j++)
		{
			if (nhomes_all == cap_homes)
			{
				cap_homes = Max(cap_homes * 2, 32);
				all_homes = all_homes == NULL ? palloc(cap_homes * sizeof(int64)) : repalloc(all_homes, cap_homes * sizeof(int64));
			}
			all_homes[nhomes_all++] = homes[j];
		}
	}
	want = palloc0((Size) p->n);
	{
		const uint64 max_gen = use_ent_route ? rgen : m->hdr.max_part_gen;

		for (int i = 0; i < p->n; i++)
			if (p->s[i].part_gen > max_gen)
				want[i] = true;
	}
	if (nhomes_all > 0)
	{
		int64		sorted_m[BATCH_MAX];
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];

		memcpy(sorted_m, members, n * sizeof(int64));
		sift_sort_i64(sorted_m, n);
		sift_sort_i64(all_homes, nhomes_all);
		for (uint32 k = 0; k < nhomes_all; k++)
		{
			SiftScopeL2Root scratch;
			const SiftScopeL2Root *r;

			if (k > 0 && all_homes[k] == all_homes[k - 1])
				continue;
			r = sift_scope_l2_find(m, all_homes[k], &scratch);
			if (r == NULL)
			{
				pfree(all_homes);
				pfree(want);
				return NULL;
			}
			for (uint32 ni = 0; ni < r->l1_count; ni++)
			{
				const SiftScopeL1Node *nd = sift_scope_node_at(m, r->l1_first + ni, &(SiftScopeL1Node) {0});
				uint32		nr;

				if (!sift_scope_node_hits_any(m, nd, sorted_m, n))
					continue;
				nr = sift_scope_node_refs(m, nd, refs);
				for (uint32 ri = 0; ri < nr; ri++)
				{
					uint32		local_g;
					SiftF2ScopeSlot *slot = sift_f2s_slot_of(p, refs[ri].global_granule_idx, &local_g);

					if (slot != NULL)
						want[slot - p->s] = true;
				}
			}
		}
		pfree(all_homes);
	}
	return want;
}

static void
members_cubes_batch(void *arg, const int64 *members, uint32 n, SiftScopeSpan span, SiftScopeCubeAcc *out, bool *has)
{
	SiftF2ScopeParts *p = arg;
	uint16		ht[2 * BATCH_MAX] = {0};
	SiftColValue vals[BATCH_MAX] = {0};
	SiftF2Mem  *mem = p->sc->mem;
	const SiftF2Rel f = sift_f2_store_rel(p->store);
	SiftColPred pred = {.col = p->sc->member_leaf,.op = SIFT_COLOP_IN,.nvals = n,.vals = vals};
	SiftF2KeySet keys;
	SiftF2TimeWin time = {0};
	SiftKeyPlan plan;
	SiftPredSet ps = {.cx = CurrentMemoryContext};
	MemoryContext out_cx = CurrentMemoryContext;
	MemoryContext cx;

	SIFT_INVARIANT(n <= BATCH_MAX, "scope entity: a batch of %u members", n);
	if (n == 0)
		return;
	if (!p->any_dirty && p->meta != NULL && (p->meta->hdr.flags & SIFT_SMETA_ENTITY_MONTH) &&
		p->meta->entity_month.len > 0 && !sift_f2s_is_table(p->store) &&
		p->sc->shape.ndims == 0 && p->sc->shape.nrollups == 0 && p->sc->shape.ndsets == 0)
	{
		int32		mo_lo = INT32_MIN,
					mo_hi = INT32_MAX;
		bool		span_ok = span.all;

		if (!span.all)
		{
			mo_lo = sift_scope_month_of(span.lo);
			mo_hi = sift_scope_span_last_month(&span);
			span_ok = sift_scope_span_holds_months(&span, mo_lo, mo_hi);
		}
		if (span_ok)
		{
			const bool	incl_excl = p->excl_leaf < 0;

			for (uint32 i = 0; i < n; i++)
			{
				sift_scube_init(&out[i], p->sc->shape);
				has[i] = sift_scope_entity_month_cube(p->meta, members[i], mo_lo, mo_hi, true, incl_excl, p->sc->shape, &out[i]);
				if (!has[i])
					sift_scube_free(&out[i]);
			}
			return;
		}
	}
	if (mem != NULL)
		sift_f2s_mem_hold(mem);
	for (uint32 i = 0; i < n; i++)
	{
		sift_scube_init(&out[i], p->sc->shape);
		ht[member_at(members, ht, members[i])] = (uint16) (i + 1);
		if (mem != NULL)
			vals[i].v.s = sift_f2s_mem_bytes(mem, members[i], &vals[i].len);
		else
			vals[i].v.i = members[i];
	}
	if (!span.all)
		for (int i = 0; i < SIFT_MANIFEST_TIME_COLS; i++)
			if (p->sc->time_leaf >= 0 && f.spec.time_cols[i] - 1 == p->sc->time_leaf)
			{
				time.use[i] = true;
				time.lo[i] = span.lo == PG_INT64_MIN ? PG_INT64_MIN : span.lo / p->sc->time_unit;
				time.hi[i] = span.hi_open ? PG_INT64_MAX : span.hi / p->sc->time_unit;
			}
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope member part");
	if (sift_f2_key_set(p->rel, &f, &pred, 1, &keys))
	{
		bool	   *want_slot = route_want_slots(p, members, n);

		sift_f2_key_plan(&f, p->store->schema->cols, &pred, 1, &keys, &plan);
		for (int i = 0; i < p->n; i++)
		{
			SiftF2ScopeSlot *s = &p->s[i];
			MemoryContext old;

			if (s->part_gen == 0 || (want_slot != NULL && !want_slot[i]) ||
				!sift_f2_part_overlaps(&s->d, &keys) || !sift_f2_part_meets_time(&s->d, &time))
				continue;
			old = MemoryContextSwitchTo(cx);
			fold_part(p, s, &f, &keys, &plan, pred, &ps, members, ht, span, out, out_cx);
			MemoryContextSwitchTo(old);
			MemoryContextReset(cx);
		}
		if (want_slot != NULL)
			pfree(want_slot);
	}
	MemoryContextDelete(cx);
	if (mem != NULL)
		sift_f2s_mem_release(mem);
	for (uint32 i = 0; i < n; i++)
	{
		has[i] = out[i].row_count > 0;
		if (!has[i])
			sift_scube_free(&out[i]);
	}
}

void
sift_f2s_members_cubes(void *arg, const int64 *members, uint32 n, SiftScopeSpan span, SiftScopeCubeAcc *out, bool *has)
{
	for (uint32 first = 0; first < n; first += BATCH_MAX)
		members_cubes_batch(arg, members + first, Min(n - first, BATCH_MAX), span, out + first, has + first);
}

bool
sift_f2s_member_cube(void *arg, int64 member, SiftScopeSpan span, SiftScopeCubeAcc *out)
{
	bool		has;

	sift_f2s_members_cubes(arg, &member, 1, span, out, &has);
	return has;
}

void
sift_f2s_span_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, SiftScopeRows *r, const uint16 *gone, uint32 ngone, const uint8 **dead)
{
	const SiftScopeRows in = *r;
	SiftScopeRows t = {0};
	uint16		at[SIFT_GRANULE_ROWS];
	int64	   *time;
	uint8	   *time_null;
	uint8	   *flags;
	uint32		n = 0;

	sift_f2s_decode_cols(p, s, g, NULL, 0, SIFT_F2S_NEED_TIME, &t);
	for (uint32 i = 0; i < t.n; i++)
		if (sift_scope_span_has(in.span, t.time[i], t.time_null[i]))
		{
			Assert(n < lengthof(at));
			at[n++] = (uint16) i;
		}
	*r = in;
	r->n = 0;
	if (n == 0)
		return;
	sift_f2s_decode_cols(p, s, g, at, n, SIFT_F2S_NEED_ALL & ~SIFT_F2S_NEED_TIME, r);
	time = palloc(n * sizeof(int64));
	time_null = palloc(n);
	flags = ngone > 0 ? palloc0(n) : NULL;
	for (uint32 i = 0; i < n; i++)
	{
		time[i] = t.time[at[i]];
		time_null[i] = t.time_null[at[i]];
		if (flags != NULL)
			flags[i] = sift_f2s_has_row(gone, ngone, at[i]);
	}
	r->time = time;
	r->time_null = time_null;
	*dead = flags;
}
