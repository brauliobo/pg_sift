/*
 * col/f2/scope/over_open.c - opens the overlay of a summary read: the partitions the summary names (with their pending deletes and unsettled inserts), the parts it does not name, and
 * the rows of the slabs and unnamed parts that meet the read span, bounded by the overlay row cap.
 */
/* check-memory: allow-allocs the rows kept are the overlay of one snapshot, which sift_f2s_overlay_open bounds */
#include "postgres.h"

#include "access/xact.h"

#include "core/page_io.h"
#include "core/memtrack.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/del/pend.h"
#include "col/f2/key_sig.h"
#include "col/f2/l0/slab.h"
#include "col/f2/marks.h"
#include "col/f2/part/vis.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/hot_cache.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_meas.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/jsonb_path.h"
#include "col/f2/tier/host.h"

/* The rows of the overlay a read is worth over a summary of object_rows: a tenth of them, within bounds */
uint64
sift_f2s_overlay_rows(uint64 object_rows)
{
	return Min(Max(object_rows / 100 * SIFT_SCOPE_OVERLAY_PCT, SIFT_SCOPE_OVERLAY_MIN_ROWS), SIFT_SCOPE_OVERLAY_MAX_ROWS);
}

/* The same for the parts the summary names */
uint64
sift_f2s_overlay_cap(const SiftF2ScopeParts *p)
{
	uint64		object_rows = 0;

	for (int i = 0; i < p->n; i++)
		object_rows += p->s[i].d.nrows;
	return sift_f2s_overlay_rows(object_rows);
}

static inline bool
sift_pdel_idx_may_hit_part(const SiftPendDelIndex *px, const SiftPartDesc *d)
{
	return px != NULL && px->n > 0 && !sift_part_tid_excludes(d, px->tid_min, px->tid_max);
}

static inline bool
slab_time_slot_ok(const SiftF2ScopeParts *p, const SiftF2Rel *f, const SiftL0Bounds *b, int i, uint32 flag)
{
	const int64 u = p->sc->time_unit;

	if (f->spec.time_cols[i] - 1 != p->sc->time_leaf || (b->flags & flag) == 0)
		return true;
	return b->time_max[i] >= b->time_min[i] &&
		sift_scope_span_meets(&p->added_span, sift_scope_scale_time(b->time_min[i], u), sift_scope_scale_time(b->time_max[i], u));
}

static bool
slab_meets_span(const SiftF2ScopeParts *p, const SiftF2Rel *f, const SiftPartTailView *tail, const SiftF2KeySet *ks)
{
	if (!sift_f2_l0_bounds_wanted(tail, ks, NULL, sift_f2_spec_key_sig(&f->spec)))
		return false;
	if (p->added_span.all || p->sc->time_leaf < 0 || tail->l0_bounds.flags == 0)
		return true;
	return slab_time_slot_ok(p, f, &tail->l0_bounds, 0, SIFT_L0B_HAS_TIME0) &&
		slab_time_slot_ok(p, f, &tail->l0_bounds, 1, SIFT_L0B_HAS_TIME1);
}

static bool
entry_meets_span(const SiftF2ScopeParts *p, const SiftF2Rel *f, const SiftPartitionEntry *e, const SiftPartTailView *tail)
{
	if (p->added_span.all || p->sc->time_leaf < 0)
		return true;
	for (int i = 0; i < SIFT_MANIFEST_TIME_COLS; i++)
	{
		uint32		flag = i == 0 ? SIFT_PARTENTRY_HAS_TIME0 : SIFT_PARTENTRY_HAS_TIME1;

		if (f->spec.time_cols[i] - 1 == p->sc->time_leaf && (e->flags & flag))
		{
			const int64 u = p->sc->time_unit;
			const uint32 dirty = i == 0 ? SIFT_CDLA_DIRTY_TIME0 : SIFT_CDLA_DIRTY_TIME1;

			if (tail->has_col_delta && (tail->col_delta.flags & dirty))
				return true;

			if (e->time_max[i] < e->time_min[i] ||
				!sift_scope_span_meets(&p->added_span, sift_scope_scale_time(e->time_min[i], u), sift_scope_scale_time(e->time_max[i], u)))
				return false;
		}
	}
	return true;
}

static uint64
unsettled_part_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, FullTransactionId xmin, uint64 budget)
{
	const SiftGranuleDesc *dir = sift_f2s_slot_gdir(p, s);
	SiftPart   *part = sift_f2s_slot_part(p, s);
	uint64		unseen = 0;

	for (uint32 off = 0; off < s->ng && unseen <= budget; off++)
	{
		const uint32 g = s->phys_first + off;

		if (sift_vis_granule_inserts_settled(&s->d, &dir[g], xmin))
			continue;
		MemoryContext old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));
		SiftRowVer *vers = sift_part_read_vers(p->rel, part, dir, g);

		MemoryContextSwitchTo(old);
		for (uint32 r = 0; r < dir[g].nrows && unseen <= budget; r++)
			unseen += !sift_vis_inserted_cached(&p->xc, vers[r].xmin, vers[r].cmin);
	}
	return unseen;
}

/* Prune partitions by span/keys/read-mask before counting pending deletes, cap by max_rows, and mark s->unseen per-part by TID overlap */
static bool
load_partitions(SiftF2ScopeParts *p, const SiftManifestRead *mr, const SiftScopeMeta *m, uint64 max_rows, uint64 *rows)
{
	sift_phase_visit(sift_resource_id(scope_read_overlay, load_partitions_visits, count));
	const FullTransactionId xmin = sift_vis_snap_xmin(p->snap);
	const SiftF2Rel f = sift_f2_store_rel(p->store);
	SiftF2KeySet ks;
	bool		ks_empty = false,
				ok = true;
	const bool	use_ks = sift_f2s_added_keyset(p, mr, &f, &ks, &ks_empty);
	const SiftScopeReadMask *mask = NULL;
	const bool	have_mask = p->nfkeys > 0 && p->nchanged == 0 && m != NULL && (p->bridge_rows != 0 || sift_f2s_pend_need_mask(p, mr));
	bool	   *wanted = palloc0(Max(mr->n, 1));
	uint64		npend = p->bridge_rows, eligible = 0;
	SiftGenMap	part_at;

	*rows = 0;
	p->read_slab = palloc0(Max(mr->n, 1));
	sift_f2s_gen_map_init(&part_at, (uint32) mr->n);
	for (int k = 0; k < mr->n; k++)
		sift_f2s_gen_map_put(&part_at, mr->entries[k].part_id + 1, (uint32) k);
	if (have_mask)
	{
		mask = sift_f2s_keys_mask(p, &p->added_span);
		for (int i = 0; i < p->n + p->nadd; i++)
		{
			uint32		k;

			if (sift_f2s_gen_map_find(&part_at, p->s[i].part_id + 1, &k) &&
				(i >= p->n || sift_rmask_want_span(mask, p->s[i].base, p->s[i].ng)))
				wanted[k] = true;
		}
	}
	else
		memset(wanted, true, mr->n);
	for (int k = 0; ok && k < mr->n; k++)
	{
		const SiftPartitionEntry *e = &mr->entries[k];
		int			ndead = 0;
		const SiftPartTailView *tail = &p->tails[k];
		const bool	keys = !sift_scope_span_empty(p->added_span) && !ks_empty && (!use_ks || sift_f2_entry_overlaps(e, &ks));

		p->read_slab[k] = keys && slab_meets_span(p, &f, tail, use_ks ? &ks : NULL);
		wanted[k] = keys && (wanted[k] || tail->has_col_delta) && entry_meets_span(p, &f, e, tail);
		if (!wanted[k] && !p->read_slab[k])
			continue;
		uint64	   *dead = sift_f2_pending_dead_head(p->rel, e->part_id, p->tails[k].pd_head, p->snap, &ndead);

		npend += ndead;
		p->px_part[k] = sift_pdel_idx_chain(dead, ndead, NULL);
		p->px_built[k] = true;
		/* MEM[MEM-SCOPE-07]: partition slabs stream one at a time in added_open (was all mr->n resident) */
		if (dead != NULL)
			pfree(dead);
		ok = npend <= max_rows;
	}
	for (int i = 0; ok && i < p->n + p->nadd; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		const bool	settled = sift_vis_part_inserts_settled(&s->d, xmin);
		uint32		k;

		if (!sift_f2s_gen_map_find(&part_at, s->part_id + 1, &k))
		{
			s->partition = -1;
			continue;
		}
		s->partition = k;
		s->pruned = !wanted[k] || (use_ks && !sift_f2_part_overlaps(&s->d, &ks));
		if (s->pruned)
			continue;
		eligible += s->d.nrows;
		const bool	pending_hits = p->px_part[k] != NULL && (p->tails[k].has_col_delta ||
															sift_pdel_idx_may_hit_part(p->px_part[k], &s->d));
		const bool	px_hits = pending_hits || s->bridge_dead != NULL;

		s->px = sift_f2s_slot_pending(p, s, pending_hits ? p->px_part[k] : NULL);
		if (i >= p->n)
		{
			s->unseen = px_hits || !settled;
			*rows += s->d.nrows;
		}
		else if (!settled && (!have_mask || sift_rmask_want_span(mask, s->base, s->ng)))
		{
			uint64		unseen = unsettled_part_rows(p, s, xmin, max_rows - Min(*rows, max_rows));

			*rows += unseen;
			s->unseen = px_hits || unseen > 0;
		}
		else
			s->unseen = px_hits;
		ok = *rows <= max_rows;
	}
	pfree(wanted);
	if (!ok)
		SIFT_XS_WHY(fallback, "overlay row limit exceeded");
	return ok && sift_f2s_replacements(p, max_rows, eligible);
}

static void
add_unnamed_slot(SiftF2ScopeParts *p, const SiftPartDesc *d, uint64 part_id, const SiftPendDelIndex *dead)
{
	SiftPart   *part = d->ngranules == 0 ? sift_part_open_desc(p->rel, d, (uint32) part_id) : NULL;
	uint32		ng = part != NULL ? part->hdr.ngranules : d->ngranules;

	if (ng == 0)
		return;
	if (p->n + p->nadd == p->cap)
		p->s = repalloc(p->s, (p->cap = Max(p->cap * 2, 16)) * sizeof(SiftF2ScopeSlot));
	p->s[p->n + p->nadd++] = (SiftF2ScopeSlot) {.part_gen = d->part_gen,.part_id = part_id,.d = *d,.ng = ng,.part = part,.bridge_dead = dead};
}

/* The parts of the manifest the summary does not name, after the ones it does */
static void
add_unnamed_parts(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan, const SiftScopeMeta *m)
{
	SiftGenMap	named;
	uint32		nbu = 0,
				at;
	const SiftBridgeUnnamed *bu;

	sift_f2s_meta_map(m, &named);
	for (int k = 0; k < plan->npartitions; k++)
		for (int j = 0; j < plan->partlists[k].nparts; j++)
			if (!sift_f2s_gen_map_find(&named, plan->partlists[k].parts[j].part_gen, &at) &&
				!sift_f2s_bridge_is_replacement(p, plan->partlists[k].parts[j].part_gen))
				add_unnamed_slot(p, &plan->partlists[k].parts[j], plan->partitions[k].part_id, NULL);
	bu = sift_f2s_bridge_unnamed(p, &nbu);
	for (uint32 i = 0; i < nbu; i++)
		if (!sift_f2s_bridge_is_replacement(p, bu[i].desc.part_gen))
			add_unnamed_slot(p, &bu[i].desc, bu[i].part_id, bu[i].dead);
}

static bool slot_paths_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s);

/* The rows of granule g the key set owns, its gone rows never decoded, each member tested once */
static bool
added_part_granule(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, bool *checked)
{
	SiftScopeRows r = {0},
				selected = {0};
	uint16		live[SIFT_GRANULE_ROWS] = {0},
				rows[SIFT_GRANULE_ROWS] = {0};
	const uint16 *gone;
	const uint32 ngone = sift_f2s_granule_excl(p, s, g, &gone);
	uint32		nlive = 0,
				n = 0;
	int64	   *members;
	MemoryContext old;

	for (uint32 i = 0, nrows = ngone > 0 ? sift_f2s_slot_gdir(p, s)[g].nrows : 0; i < nrows; i++)
		if (!sift_f2s_has_row(gone, ngone, i))
			live[nlive++] = i;
	if (ngone > 0 && nlive == 0)
		return true;
	old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));
	sift_f2s_decode_cols(p, s, g, ngone > 0 ? live : NULL, nlive, SIFT_F2S_NEED_MEMBER, &r);
	members = palloc(Max(r.n, 1) * sizeof(*members));
	for (uint32 i = 0; i < r.n; i++)
		if ((r.excluded == NULL || !r.excluded[i]) && !r.member_null[i] &&
			(a->only_keys == NULL || sift_f2s_owns_any(p, r.member[i], p->fkeys, p->nfkeys)))
		{
			Assert(n < lengthof(rows));
			members[n] = r.member[i];
			rows[n++] = ngone > 0 ? live[i] : i;
		}
	MemoryContextSwitchTo(old);
	if (n == 0)
		return true;
	if (!*checked && !slot_paths_exact(p, s))
		return false;
	*checked = true;
	MemoryContextSwitchTo(p->gcx);
	selected.want_extra = a->want_rings && p->sc->nrings > 1 ? (uint8) ((1U << (p->sc->nrings - 1)) - 1) : 0;
	sift_f2s_decode_cols(p, s, g, rows, n, SIFT_F2S_NEED_ALL & ~SIFT_F2S_NEED_MEMBER, &selected);
	selected.member = members;
	selected.member_null = palloc0(n);
	MemoryContextSwitchTo(old);
	sift_f2s_rowset_room(a, n);
	for (uint32 i = 0; i < n; i++)
		sift_f2s_rowset_put(a, &selected, i, rows[i]);
	return true;
}

void
sift_f2s_prime_slots(SiftF2ScopeParts *p, int first, int end, const SiftScopeReadMask *mask, bool gone)
{
	const SiftPartDesc *parts[SIFT_TIER_FETCH_BATCH];
	int			n = 0;

	for (int i = first; i < end; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];

		if (s->pruned || s->part != NULL || !(s->d.ext_flags & SIFT_PART_EXT_REMOTE) ||
			(gone && !s->dirty && !p->need_summary_excl) || (mask != NULL && i < p->n && !sift_rmask_want_span(mask, s->base, s->ng)))
			continue;
		Assert(n < lengthof(parts));
		parts[n++] = &s->d;
	}
	if (n > 1)
		sift_tier_host_prime(p->rel, parts, n);
}

static bool
granule_in_added_span(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g)
{
	SiftZone	z;

	if (p->added_span.all || p->sc->time_leaf < 0)
		return true;
	z = sift_f2s_slot_zone(p, s, p->sc->time_leaf, g);
	return !(z.flags & SIFT_ZONE_NONE) && sift_scope_span_meets(&p->added_span, sift_scope_scale_time(z.min, p->sc->time_unit), sift_scope_scale_time(z.max, p->sc->time_unit));
}

static bool
added_parts_rows(struct SiftF2ScopeRowSet *a, SiftF2ScopeParts *p)
{
	for (int i = p->n; i < p->n + p->nadd; i++)
	{
		bool		checked = false;
		const uint32 first = a->n;
		SiftSlabCacheKey key = {0};

		if (p->s[i].pruned)
			continue;
		SIFT_XS_ADD(added_parts, 1);
		if (sift_f2s_added_part_cached(a, p, i, &key))
			continue;
		if ((i - p->n) % SIFT_TIER_FETCH_BATCH == 0)
			sift_f2s_prime_slots(p, i, Min(p->n + p->nadd, i + SIFT_TIER_FETCH_BATCH), NULL, false);
		for (uint32 g = 0; g < p->s[i].ng; g++)
		{
			if (!granule_in_added_span(p, &p->s[i], g))
				continue;
			a->cur_slot = i;
			a->cur_g = g;
			if (!added_part_granule(a, p, &p->s[i], g, &checked))
				return false;
		}
		if (key.part_gen != 0)
			sift_f2s_cache_added_part(a, p, &p->s[i], &key, first);
	}
	return true;
}

static struct SiftF2ScopeRowSet *
added_open(SiftF2ScopeParts *p, const SiftManifestRead *mr, MemoryContext cx, uint64 rows, uint64 max_rows, bool *ok)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	struct SiftF2ScopeRowSet *a = p->added;

	*ok = true;
	if (p->nadd > 0)
	{
		if (a == NULL)
			a = sift_f2s_rowset_new(p, true);
		*ok = added_parts_rows(a, p);
	}
	for (int k = 0; *ok && k < mr->n; k++)
	{
		if (!p->read_slab[k])
			continue;
		*ok = sift_f2s_added_slab_cached(&a, p, &mr->entries[k], &p->tails[k], p->px_part[k], cx, &rows, max_rows);
	}
	if (*ok && a != NULL && a->n > 0)
		sift_f2s_rowset_finish(p, a);
	MemoryContextSwitchTo(old);
	return *ok && a != NULL && a->n > 0 ? a : NULL;
}

static bool
slot_paths_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	const SiftScopeMapMeasures *maps = p->sc->map_meas;

	if (p->excl_leaf >= 0 && sift_f2s_is_table(p->store))
	{
		int			phys = sift_f2s_slot_phys(p, s, p->excl_leaf);

		if (phys < 0 || (s->map != NULL && s->map->mode[p->excl_leaf] != SIFT_CMAP_DIRECT) || !sift_f2s_slot_leaf_exact(p, s, phys))
			return false;
	}
	for (int j = 0; p->map_meas != 0 && j < maps->n; j++)
		if (p->map_meas >> maps->entry[j].slot & 1 && !sift_f2s_map_part_exact(p, s, &maps->entry[j]))
			return false;
	if (p->list_meas != 0 && !sift_f2s_list_part_exact(p, s, p->list_meas))
		return false;
	if (p->need_complete_maps && !sift_f2s_maps_slot_complete(p, s))
		return false;
	for (int j = 0; j < p->sc->shape.nmeas; j++)
		if ((p->path_meas >> j) & 1 && !sift_f2s_leaf_path_exact(p, s, p->sc->meas_leaf[j]))
			return false;
	return true;
}

static bool
part_paths_exact(SiftF2ScopeParts *p)
{
	const SiftScopeSpan all = SIFT_SPAN_ALL;
	const SiftScopeReadMask none = {0}, *mask;
	bool		exact = true;

	if (p->path_meas == 0 && p->map_meas == 0 && p->list_meas == 0 && (p->excl_leaf < 0 || !sift_f2s_is_table(p->store)))
		return true;
	mask = p->nfkeys != 0 ? sift_f2s_keys_mask(p, &all) : &none;
	for (int i = 0; exact && i < p->n; i++)
	{
		if (i % SIFT_TIER_FETCH_BATCH == 0)
			sift_f2s_prime_slots(p, i, Min(p->n, i + SIFT_TIER_FETCH_BATCH), mask, false);
		if (!p->s[i].pruned && p->s[i].part_gen != 0 && sift_rmask_want_span(mask, p->s[i].base, p->s[i].ng))
			exact = slot_paths_exact(p, &p->s[i]);
	}
	return exact;
}

bool
sift_f2s_overlay_open(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan, const SiftScopeMeta *m)
{
	const SiftManifestRead mr = {.entries = plan->partitions,.n = plan->npartitions,.version = plan->manifest_version};
	uint64		rows;
	const uint64 cap = sift_f2s_overlay_cap(p);
	bool		ok = true;

	p->live_overlay = true;
	sift_f2s_parts_visibility_begin(p, plan);
	add_unnamed_parts(p, plan, m);
	if (!load_partitions(p, &mr, m, cap, &rows) || !part_paths_exact(p))
		return false;
	p->added = added_open(p, &mr, GetMemoryChunkContext(p), rows, cap, &ok);
	return ok;
}
