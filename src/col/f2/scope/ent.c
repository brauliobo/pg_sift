/*
 * col/f2/scope/ent.c - the entity parts of a scope as the source a summary is built from (the granules, their zones and rows) and as the entity side the queries over it read
 * (deletion vectors, strides, cubes of whole granules, the rings of the order leaves).
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/tableam.h"
#include "miscadmin.h"
#include "utils/snapmgr.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/probe.h"
#include "col/f2/del/delvec.h"
#include "col/f2/scope/scope.h"
#include "col/f2/l0/stage.h"
#include "col/f2/part/vis.h"
#include "col/scope/scope.h"
#include "core/cmp.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "table/f2/tbl.h"

#include "col/f2/scope/int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_meas.h"
#include "col/f2/store/jsonb_path.h"

/* The pairs are read when a granule that mixes members of other keys asks for them: a whole-key read of a clean summary never does */
SiftF2ScopeParts *
sift_f2s_parts_new(Relation rel, SiftF2Store *store, Relation heap, const SiftF2ScopeCfg *sc, Snapshot snap, SiftScopePairMap *pm, int nparts)
{
	SiftF2ScopeParts	   *p = palloc0(sizeof(SiftF2ScopeParts));

	p->excl_leaf = -1;
	p->gone_span = SIFT_SPAN_ALL;
	p->added_span = SIFT_SPAN_ALL;
	p->need = SIFT_SCOPE_NEED_ALL;
	p->s = palloc(Max(nparts, 1) * sizeof(SiftF2ScopeSlot));
	p->cap = nparts;
	p->rel = rel;
	p->store = store;
	p->heap = heap;
	p->sc = sc;
	p->snap = snap;
	p->predicate = sift_f2s_predicate_init(p);
	p->pm = pm;
	p->dec_slot = -1;
	p->batch_slot = -1;
	for (int i = 0; i < SIFT_F2S_EXCL_SLOTS; i++)
		p->xcache[i].slot = -1;
	return p;
}

static SiftScopePairMap *
parts_pairs(SiftF2ScopeParts *p)
{
	if (p->pm == NULL && p->pair_gen != 0)
		p->pm = sift_f2s_object_pairs(p);
	if (p->pm == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

		p->pm = sift_f2s_load_pairs(p->heap, p->sc->owner != NULL ? p->sc->owner : p->rel, p->sc, p->snap != NULL ? p->snap : GetLatestSnapshot(), p->km, false);
		MemoryContextSwitchTo(old);
	}
	return p->pm;
}

SiftF2ScopeSlot *
sift_f2s_parts_add(SiftF2ScopeParts *p, const SiftPartDesc *d, uint64 part_id, uint32 base, uint32 ng)
{
	SIFT_INVARIANT(p->n < p->cap, "scope parts: %d parts added to room for %d", p->n + 1, p->cap);
	p->s[p->n] = (SiftF2ScopeSlot) {.part_gen = d->part_gen,.part_id = part_id,.d = *d,.base = base,.ng = ng};
	return &p->s[p->n++];
}

/* The rows of granule g of the entity part decoded for the summary: the member, the time (in the microseconds the summary counts months in) and the leaves of the cube; only the ascending rows at[0..nat) when at is given */
typedef struct RowSel
{
	const uint16 *at;
	uint32		n;
} RowSel;

static const int64 *
col_ints(const SiftGranuleView *v, int leaf, RowSel sel, const uint8 **nulls)
{
	int64	   *o = palloc(Max(sel.n, 1) * sizeof(int64));
	bool	   *nl = palloc(Max(sel.n, 1));

	if (sel.at != NULL)
		sift_granule_point_ints(v, leaf, sel.at, (uint16) sel.n, o, nl);
	else
		sift_granule_ints(v, leaf, o, nl);
	*nulls = (const uint8 *) nl;
	return o;
}

static const int64 *
col_f8(const SiftGranuleView *v, int leaf, RowSel sel, const uint8 **nulls)
{
	double	   *o = palloc(Max(sel.n, 1) * sizeof(double));
	bool	   *nl = palloc(Max(sel.n, 1));

	if (sel.at != NULL)
		sift_granule_point_f8(v, leaf, sel.at, (uint16) sel.n, o, nl);
	else
		sift_granule_f8(v, leaf, o, nl);
	*nulls = (const uint8 *) nl;
	return (const int64 *) o;
}

static const int64 *
scaled_ints(const SiftGranuleView *v, int leaf, RowSel sel, int64 unit, const uint8 **nulls)
{
	int64	   *t = (int64 *) col_ints(v, leaf, sel, nulls);

	for (uint32 i = 0; unit != 1 && i < sel.n; i++)
		t[i] = sift_scope_scale_time(t[i], unit);
	return t;
}

/* The cfg with the leaves as the chunks of the part number them */
static SiftF2ScopeCfg
phys_cfg(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	SiftF2ScopeCfg c = *p->sc;

	c.member_leaf = sift_f2s_slot_phys(p, s, c.member_leaf);
	if (c.time_leaf >= 0)
		c.time_leaf = sift_f2s_slot_phys(p, s, c.time_leaf);
	for (int q = 1; q < c.nrings; q++)
		c.ring_leaf[q - 1] = sift_f2s_slot_phys(p, s, c.ring_leaf[q - 1]);
	for (int d = 0; d < c.shape.ndims; d++)
		c.dim_leaf[d] = sift_f2s_slot_phys(p, s, c.dim_leaf[d]);
	for (int m = 0; m < sift_f2s_base_measures(&c); m++)
		c.meas_leaf[m] = sift_f2s_slot_phys(p, s, c.meas_leaf[m]);
	return c;
}

void
sift_f2s_project_want(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftF2ScopeCfg *sc, SiftScopeNeedMask mask,
					  uint32 need, uint8 want_extra, int excl_phys, bool *want)
{
	sift_phase_visit(sift_resource_id(scope_read_overlay, f2s_project_want_visits, count));
	want[sc->member_leaf] |= (need & SIFT_F2S_NEED_MEMBER) != 0;
	if (sc->time_leaf >= 0)
		want[sc->time_leaf] |= (need & SIFT_F2S_NEED_TIME) != 0;
	if (excl_phys >= 0)
		want[excl_phys] = true;
	if (need & SIFT_F2S_NEED_DIMS)
		sift_f2s_dims_want(p, s, mask.dim_mask, want);
	if (need & SIFT_F2S_NEED_MEAS)
	{
		for (int m = 0; m < sift_f2s_base_measures(sc); m++)
			if ((mask.meas_mask >> m & 1) && sc->meas_leaf[m] >= 0)
				want[sc->meas_leaf[m]] = true;
		sift_f2s_maps_want(p, s, mask.map_mask, want);
		sift_f2s_lists_want(p, s, mask.map_mask, want);
	}
	for (int q = 1; q < sc->nrings; q++)
		want[sc->ring_leaf[q - 1]] |= (want_extra >> (q - 1) & 1) != 0;
}

enum { DEC_BATCH = 1, DEC_MEMBER_FIRST = 2, DEC_REUSE_MEMBER = 4 };

#ifdef SIFT_TESTING
static bool
probe_member_owned_quiet(const SiftF2ScopeParts *p, int64 member)
{
	SiftScopePairProbe *pr = p->pm != NULL ? p->pm->probe : NULL;
	bool		saved = pr != NULL ? pr->quiet : false;
	bool		owned;

	if (pr != NULL)
		pr->quiet = true;
	owned = sift_f2s_member_owned(p, member);
	if (pr != NULL)
		pr->quiet = saved;
	return owned;
}

static bool
probe_members_any_owned_quiet(const SiftF2ScopeParts *p, const int64 *member, const uint8 *member_null, uint32 n)
{
	SiftScopePairProbe *pr = p->pm != NULL ? p->pm->probe : NULL;
	bool		saved = pr != NULL ? pr->quiet : false;
	bool		owned;

	if (pr != NULL)
		pr->quiet = true;
	owned = sift_f2s_members_any_owned(p, member, member_null, n, NULL);
	if (pr != NULL)
		pr->quiet = saved;
	return owned;
}
#endif

static const int64 *
decode_member_col(const SiftF2ScopeCfg *sc, const SiftF2ScopeSlot *s, uint32 g, const SiftGranuleView *v, RowSel sel, const uint8 **nulls)
{
#ifdef SIFT_TESTING
	if (client_min_messages <= DEBUG2)
		elog(DEBUG2, "scope member decode: part=" UINT64_FORMAT " g=%u", s->part_id, g);
#endif
	return sc->mem != NULL ? sift_f2s_mem_ints(sc->mem, v, sc->member_leaf, sel.at, sel.n, nulls) : col_ints(v, sc->member_leaf, sel, nulls);
}

/* The deleted rows of the selection that the summary leaves out belong to no cube */
static void
exclude_absorbed(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, uint32 g, RowSel sel, SiftScopeRows *r)
{
	uint32		na;
	const uint16 *a = sift_f2s_absorbed_rows(p, s, g, &na);
	uint8	   *ex = (uint8 *) r->excluded;

	sift_phase_visit(sift_resource_id(scope_read_overlay, exclude_absorbed_visits, count));
	if (na == 0)
		return;
	if (ex == NULL)
		r->excluded = ex = palloc0(Max(sel.n, 1));
	for (uint32 i = 0; i < sel.n; i++)
		if (sift_f2s_has_row(a, na, sel.at != NULL ? sel.at[i] : i))
			ex[i] = 1;
}

static void
decode_sel(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 *at, uint32 nat, uint32 need, uint32 dflags, SiftScopeRows *r)
{
	sift_phase_visit(sift_resource_id(scope_read_overlay, decode_sel_visits, count));
	const SiftF2ScopeCfg ph = phys_cfg(p, s), *sc = &ph;
	SiftPart   *part = sift_f2s_slot_part(p, s);
	bool	   *want = palloc0(part->hdr.ncols);
	const uint8 want_extra = r->want_extra;
	const bool	want_filter = r->want_filter && p->excl_leaf >= 0;
	const int	excl_phys = want_filter ? sift_f2s_slot_phys(p, s, p->excl_leaf) : -1;
	const SiftScopeNeedMask mask = r->has_need ? r->need : p->need;
	const bool	batch = (dflags & DEC_BATCH) != 0;
	const bool	em_needed = sift_f2s_em_needed(p);
	const bool	reuse = (dflags & DEC_REUSE_MEMBER) != 0 && at == NULL && (need & SIFT_F2S_NEED_MEMBER) != 0 &&
		p->has_mem_gidx && g >= s->phys_first && p->mem_gidx == s->base + (g - s->phys_first);
	const bool	member_first = batch && (dflags & DEC_MEMBER_FIRST) != 0 && at == NULL && (need & SIFT_F2S_NEED_MEMBER) != 0 &&
		p->pm != NULL && !em_needed && (sc->mem == NULL || reuse);
	const uint8 dset_p1 = (need & SIFT_F2S_NEED_MEAS) && sc->shape.ndsets >= 2 && sc->dset_filter_meas >= 0 &&
		(((mask.meas_mask | mask.map_mask) >> sc->dset_filter_meas) & 1) ? (uint8) (sc->dset_filter_meas + 1) : 0;
	SiftF2sGranView gv;
	RowSel		sel;

	sift_phase_visit(sift_resource_id(scope_build_project, decode_sel_visits, count));
	sift_f2s_project_want(p, s, sc, mask, reuse ? (need & ~SIFT_F2S_NEED_MEMBER) : need, want_extra, excl_phys, want);
	sift_f2s_view_open(&gv, p, s, g, want, batch, member_first, reuse ? -1 : sc->member_leaf, excl_phys);
	sel = (RowSel) {at, at != NULL ? nat : gv.gd.nrows};
	*r = (SiftScopeRows) {.n = sel.n,.want_extra = want_extra,.want_filter = want_filter,.dset_filter_meas_p1 = dset_p1,
		.member = reuse ? p->mem_vals : NULL,.member_null = reuse ? p->mem_nulls : NULL};
	if (excl_phys >= 0)
	{
		const uint8 *enl;
		uint8	   *ex = palloc(Max(sel.n, 1));

		(void) col_ints(&gv.v, excl_phys, sel, &enl);
		for (uint32 i = 0; i < sel.n; i++)
			ex[i] = !enl[i];
		r->excluded = ex;
	}
	else if (want_filter && !s->map->missing_null[p->excl_leaf])
		r->excluded = memset(palloc(Max(sel.n, 1)), 1, Max(sel.n, 1));
	exclude_absorbed(p, s, g, sel, r);
	if (p->predicate != NULL && !sift_f2s_predicate_filter(p, s, &gv.v, at, r))
	{
		if (batch)
		{
			r->n = 0;
			return;
		}
		r->excluded = memset(palloc(sel.n), 1, sel.n);
	}
	if (member_first)
	{
		if (r->member == NULL)
		{
			sift_f2s_view_project_member(&gv, sc->member_leaf);
			r->member = decode_member_col(sc, s, g, &gv.v, sel, &r->member_null);
		}
		if (!sift_f2s_members_any_owned(p, r->member, r->member_null, sel.n, r))
		{
#ifdef SIFT_TESTING
			sift_f2_scope_proj_em_stats.member_first_skips++;
#endif
			SIFT_SCOPE_NOTE_DECODED(s->part_id, r->n);
			return;
		}
	}
	sift_f2s_view_project_all(&gv);
	if ((need & SIFT_F2S_NEED_MEMBER) && r->member == NULL)
		r->member = decode_member_col(sc, s, g, &gv.v, sel, &r->member_null);
#ifdef SIFT_TESTING
	if (batch && at == NULL && !member_first && (need & SIFT_F2S_NEED_MEMBER) && (need & ~SIFT_F2S_NEED_MEMBER) != 0 &&
		p->pm != NULL && !em_needed && !probe_members_any_owned_quiet(p, r->member, r->member_null, sel.n))
		sift_f2_scope_proj_em_stats.non_member_payload_decodes++;
#endif
	if (sc->time_leaf >= 0 && (need & SIFT_F2S_NEED_TIME))
		r->time = scaled_ints(&gv.v, sc->time_leaf, sel, sc->time_unit, &r->time_null);
	for (int q = 1; q < sc->nrings; q++)
		if (want_extra >> (q - 1) & 1)
			r->extra[q - 1] = scaled_ints(&gv.v, sc->ring_leaf[q - 1], sel, sc->ring_unit[q - 1], &r->extra_null[q - 1]);
	if (need & SIFT_F2S_NEED_DIMS)
		sift_f2s_dims_decode(p, s, &gv.v, at, sel.n, mask.dim_mask, r);
	for (int m = 0; m < sift_f2s_base_measures(sc) && (need & SIFT_F2S_NEED_MEAS); m++)
	{
		const int	phys = sc->meas_leaf[m];

		if (!(mask.meas_mask >> m & 1) || phys < 0)
			continue;
		r->meas[m] = (sc->shape.float_meas >> m & 1) ? col_f8(&gv.v, phys, sel, &r->meas_null[m]) : col_ints(&gv.v, phys, sel, &r->meas_null[m]);
		if (gv.v.hdr->chunks[phys + 1].flags & SIFT_CHUNK_HAS_OVERFLOW)
		{
			uint8	   *un = palloc(Max(sel.n, 1));
			uint8	   *tag = palloc(Max(gv.gd.nrows, 1));

			sift_granule_tags(&gv.v, phys, tag);
			for (uint32 i = 0; i < sel.n; i++)
			{
				const uint32 row = sel.at != NULL ? sel.at[i] : i;

				un[i] = r->meas_null[m][i] ? (!sift_f2_path_tag_exact(tag[row]) ? SIFT_MEAS_ASIDE : 1) : 0;
			}
			pfree(tag);
			r->meas_null[m] = un;
		}
	}
	if ((need & SIFT_F2S_NEED_MEAS) && mask.map_mask != 0)
	{
		sift_f2s_maps_decode(p, s, &gv.v, at, mask.map_mask, r);
		sift_f2s_lists_decode(p, s, &gv.v, at, mask.map_mask, r);
	}
	SIFT_SCOPE_NOTE_DECODED(s->part_id, r->n);
}

static void
decode_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, SiftScopeRows *r)
{
	decode_sel(p, s, g, NULL, 0, SIFT_F2S_NEED_ALL, DEC_BATCH | DEC_REUSE_MEMBER, r);
}

void
sift_f2s_decode_cols(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 *at, uint32 nat, uint32 need, SiftScopeRows *r)
{
	decode_sel(p, s, g, at, nat, need, 0, r);
}

static SiftScopeZone
zone_of(const SiftZone *z, int64 unit)
{
	return (SiftScopeZone) {.min = sift_scope_scale_time(z->min, unit),.max = sift_scope_scale_time(z->max, unit),.nnull = z->nnull,.has_min_max = !(z->flags & SIFT_ZONE_NONE)};
}

/* The source of a build: the zones of the part directories, and the rows decoded for the granules that need them */
static void
src_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	SiftZone	z = sift_f2s_slot_zone(p, s, p->sc->member_leaf, g);

	*h = (SiftScopeGranHead) {.nrows = sift_f2s_slot_gdesc(p, s, g)->nrows,.member = zone_of(&z, 1)};
	(void) sift_f2s_absorbed_rows(p, s, g, &h->nabsorbed);
	if (p->sc->time_leaf >= 0)
	{
		z = sift_f2s_slot_zone(p, s, p->sc->time_leaf, g);
		h->time = zone_of(&z, p->sc->time_unit);
	}
	if (p->excl_leaf >= 0)
	{
		z = sift_f2s_slot_zone(p, s, p->excl_leaf, g);
		h->has_filter_zone = true;
		h->filter = zone_of(&z, 1);
	}
	for (int q = 1; q < p->sc->nrings; q++)
	{
		z = sift_f2s_slot_zone(p, s, p->sc->ring_leaf[q - 1], g);
		h->extra_topk[q - 1] = zone_of(&z, p->sc->ring_unit[q - 1]);
	}
}

static void
src_cube(void *arg, uint32 gidx, SiftScopeGranCube *c)
{
	SiftF2ScopeParts	   *p = arg;
	uint32		g;
	SiftF2ScopeSlot	   *s = sift_f2s_slot_of(p, gidx, &g);
	MemoryContext p_cx = GetMemoryChunkContext(p);
	MemoryContext old_cx = MemoryContextSwitchTo(p_cx);
	uint32		nabsorbed;

#ifdef SIFT_TESTING
	if (p->build != NULL && p->pm != NULL && !sift_scope_build_em_live(p->build))
	{
		const SiftZone mz = sift_f2s_slot_zone(p, s, p->sc->member_leaf, g);

		if (!(mz.flags & SIFT_ZONE_NONE) && mz.nnull == 0 && mz.min == mz.max && !probe_member_owned_quiet(p, mz.min))
			sift_f2_scope_proj_em_stats.em_post_sparse_cube_reads++;
	}
#endif
	if (p->cube_live)
	{
		sift_scube_clear(&p->all);
		sift_smonth_clear(&p->months);
		sift_sday_clear(&p->days);
	}
	else
	{
		sift_scube_init(&p->all, p->sc->shape);
		sift_smonth_init(&p->months);
		sift_sday_init(&p->days);
		p->cube_live = true;
	}
	if (sift_f2s_absorbed_rows(p, s, g, &nabsorbed) == NULL && sift_f2s_preagg_single_day(p, s, g, &p->all, &p->months, &p->days))
	{
		MemoryContextSwitchTo(old_cx);
		*c = (SiftScopeGranCube) {.all = &p->all,.months = &p->months,.days = &p->days};
		return;
	}
	{
		MemoryContext old;

		if (!p->has_last_gidx || p->last_gidx != gidx || p->last_view_old != p->view_old)
		{
			if (p->last_cx == NULL)
				p->last_cx = sift_mem_allocset_create(p_cx, "sift scope last granule");
			else
				MemoryContextReset(p->last_cx);
			old = MemoryContextSwitchTo(p->last_cx);
			p->last_rows = (SiftScopeRows) {.want_extra = p->sc->nrings > 1 ? (1U << (p->sc->nrings - 1)) - 1 : 0,.want_filter = p->excl_leaf >= 0};
			decode_rows(p, s, g, &p->last_rows);
			MemoryContextSwitchTo(old);
			p->last_gidx = gidx;
			p->last_view_old = p->view_old;
			p->has_last_gidx = true;
		}
		sift_scube_add_rows(&p->all, &p->last_rows, NULL, p->last_rows.n, NULL, p->sc->bin_cut);
		if (p->sc->time_leaf >= 0)
		{
			sift_smonth_add_rows(&p->months, p->sc->shape, &p->last_rows, NULL, p->last_rows.n, NULL, p->sc->bin_cut);
			sift_sday_add_rows(&p->days, p->sc->shape, &p->last_rows, NULL, p->last_rows.n, NULL, p->sc->bin_cut);
		}
	}
	MemoryContextSwitchTo(old_cx);
	*c = (SiftScopeGranCube) {.all = &p->all,.months = &p->months,.days = &p->days};
}

static void
src_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	SiftF2ScopeParts	   *p = arg;
	uint32		g;
	SiftF2ScopeSlot	   *s = sift_f2s_slot_of(p, gidx, &g);
	MemoryContext old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));
	decode_sel(p, s, g, NULL, 0, SIFT_F2S_NEED_ALL, DEC_BATCH | DEC_REUSE_MEMBER | DEC_MEMBER_FIRST, r);
	MemoryContextSwitchTo(old);
	*map = NULL;
}

typedef struct TimeRow
{
	int64		time;
	uint32		row;
} TimeRow;

/* newest first: the later time, then the later row */
static inline bool
newer(const TimeRow *a, const TimeRow *b)
{
	return a->time != b->time ? a->time > b->time : a->row > b->row;
}

static void
oldest_down(TimeRow *h, uint32 n, uint32 at)
{
	TimeRow		v = h[at];

	for (uint32 c; (c = 2 * at + 1) < n; at = c)
	{
		if (c + 1 < n && newer(&h[c], &h[c + 1]))
			c++;
		if (!newer(&v, &h[c]))
			break;
		h[at] = h[c];
	}
	h[at] = v;
}

/* The newest max rows of the order leaf of a granule: the leaf alone is decoded, and a heap of the newest keeps the cut in one pass */
static uint32
src_tail_ring(void *arg, uint32 gidx, uint32 ring, uint32 max, SiftScopeTail *out)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	SiftScopeRows r = {.want_extra = ring > 0 ? 1U << (ring - 1) : 0};
	TimeRow    *h;
	uint32		n = 0;
	MemoryContext old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));

	if (p->has_last_gidx && p->last_gidx == gidx && (ring == 0 || (p->last_rows.want_extra & (1U << (ring - 1)))))
		r = p->last_rows;
	else
		decode_sel(p, s, g, NULL, 0, ring == 0 ? SIFT_F2S_NEED_TIME : 0, 0, &r);
	{
		const int64 *val = ring == 0 ? r.time : r.extra[ring - 1];
		const uint8 *nl = ring == 0 ? r.time_null : r.extra_null[ring - 1];

		h = palloc(Max(Min(r.n, max), 1) * sizeof(TimeRow));
		for (uint32 i = 0; i < r.n && max > 0; i++)
		{
			const TimeRow c = {val[i], i};

			if (nl[i])
				continue;
			if (n < max)
			{
				uint32		at = n++;

				for (; at > 0 && newer(&h[(at - 1) / 2], &c); at = (at - 1) / 2)
					h[at] = h[(at - 1) / 2];
				h[at] = c;
			}
			else if (newer(&c, &h[0]))
			{
				h[0] = c;
				oldest_down(h, n, 0);
			}
		}
	}
	for (uint32 k = n; k > 0; k--)
	{
		out[k - 1] = (SiftScopeTail) {h[0].time, h[0].row};
		h[0] = h[k - 1];
		oldest_down(h, k - 1, 0);
	}
	MemoryContextSwitchTo(old);
	return n;
}

/* The home of an entity: the first key it has. A query for the entity reads the granules of that key, which hold every row of it, whether the rows are clustered on disk or not */
static uint32
src_runs(void *arg, uint32 gidx, SiftEntHome *out)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	SiftScopePairMap *pm = parts_pairs(p);
	const SiftZone z = sift_f2s_slot_zone(p, s, p->sc->member_leaf, g);
	SiftScopeRows r = {0};
	int64	   *m;
	uint32		n = 0,
				u = 0;
	bool		multi;
	MemoryContext old;

	if (!(z.flags & SIFT_ZONE_NONE) && z.nnull == 0 && z.min == z.max)
	{
		out[0] = (SiftEntHome) {z.min, sift_spm_primary_key(pm, z.min, &multi)};
		return 1;
	}
	if (!(p->has_mem_gidx && p->mem_gidx == gidx))
	{
		MemoryContext mcx = sift_f2s_cx(p, &p->mem_cx, "sift scope member");

		MemoryContextReset(mcx);
		old = MemoryContextSwitchTo(mcx);
		decode_sel(p, s, g, NULL, 0, SIFT_F2S_NEED_MEMBER, p->build != NULL ? DEC_BATCH : 0, &r);
		MemoryContextSwitchTo(old);
		p->has_mem_gidx = r.member != NULL;
		p->mem_gidx = gidx;
		p->mem_n = r.n;
		p->mem_vals = r.member;
		p->mem_nulls = r.member_null;
	}
	old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));
	m = palloc(Max(p->mem_n, 1) * sizeof(int64));
	for (uint32 i = 0; i < p->mem_n; i++)
		if (!p->mem_nulls[i])
			m[n++] = p->mem_vals[i];
	qsort(m, n, sizeof(int64), sift_cmp_i64);
	for (uint32 i = 0; i < n; i++)
		if (i == 0 || m[i] != m[i - 1])
			out[u++] = (SiftEntHome) {m[i], sift_spm_primary_key(pm, m[i], &multi)};
	MemoryContextSwitchTo(old);
	return u;
}

/* The rows of the parts, how many of them have no value in a leaf, and how many of its granule zones start above the zone before them, from the zones of the granules */
void
sift_f2s_leaf_shape(SiftF2ScopeParts *p, int leaf, SiftF2LeafShape *sh)
{
	bool		has_prev = false;
	int64		prev_min = 0;

	*sh = (SiftF2LeafShape) {0};
	for (int i = 0; i < p->n; i++)
		for (uint32 off = 0; off < p->s[i].ng; off++)
		{
			const uint32 g = p->s[i].phys_first + off;
			const SiftZone z = sift_f2s_slot_zone(p, &p->s[i], leaf, g);

			sh->nrows += sift_f2s_slot_gdir(p, &p->s[i])[g].nrows;
			sh->nnull += z.nnull;
			if (z.flags & SIFT_ZONE_NONE)
				continue;
			/* STOR[STOR-SCOPE-01]: rising zones counted across parts (0 B wire; drops 12 B * k * keys rings) */
			sh->nzones += has_prev;
			sh->nrise += has_prev && z.min > prev_min;
			prev_min = z.min;
			has_prev = true;
		}
}

/* Does every part hold the leaf in a chunk of the form the store gives it, and keep no exception of it (a value the chunk could not hold: a NaN is a number the cubes would count as NULL) */
bool
sift_f2s_leaf_direct(SiftF2ScopeParts *p, int leaf)
{
	if (!sift_f2s_is_table(p->store))
		return true;
	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		int			phys = sift_f2s_slot_phys(p, s, leaf);

		if (phys < 0 || (s->map != NULL && s->map->mode[leaf] != SIFT_CMAP_DIRECT) || !sift_f2s_slot_leaf_exact(p, s, phys))
			return false;
	}
	return true;
}

bool
sift_f2s_parts_exact(SiftF2ScopeParts *p)
{
	const SiftF2ScopeCfg *sc = p->sc;

	if (!sift_f2s_leaf_direct(p, sc->member_leaf) || (sc->time_leaf >= 0 && !sift_f2s_leaf_direct(p, sc->time_leaf)))
		return false;
	for (int d = 0; d < sc->shape.ndims; d++)
		if (!sift_f2s_leaf_direct(p, sc->dim_leaf[d]))
			return false;
	for (int m = 0; m < sift_f2s_base_measures(sc); m++)
		if (!sift_f2s_leaf_direct(p, sc->meas_leaf[m]))
			return false;
	return true;
}

SiftScopeGranSource
sift_f2s_source(SiftF2ScopeParts *p)
{
	return (SiftScopeGranSource) {p, src_head, src_cube, src_tail_ring, src_rows, src_runs, sift_f2s_member_mask};
}

/* The rows as the summary a refresh replaces counts them */
#define OLD_VIEW(p, call) do { SiftF2ScopeParts *op = (p); op->view_old = true; call; op->view_old = false; } while (0)

static void
old_head(void *arg, uint32 gidx, SiftScopeGranHead *h)
{
	OLD_VIEW(arg, src_head(arg, gidx, h));
}

static void
old_cube(void *arg, uint32 gidx, SiftScopeGranCube *c)
{
	OLD_VIEW(arg, src_cube(arg, gidx, c));
}

static void
old_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	OLD_VIEW(arg, src_rows(arg, gidx, r, map));
}

SiftScopeGranSource
sift_f2s_old_source(SiftF2ScopeParts *p)
{
	return (SiftScopeGranSource) {p, old_head, old_cube, NULL, old_rows, NULL, sift_f2s_member_mask};
}

/* The entity side of the queries over a summary: the deletions a snapshot sees, the strides, the cubes of whole granules, the members of a key */
/*
 * The rows of granule g that leave the cubes of the summary for the query: the rows a deletion vector holds as the snapshot sees it, and, for a query that asks for the rows whose leaf is
 * NULL (`deleted_at IS NULL`), the rows whose leaf is not. Ascending, kept for the granule last asked for.
 */
bool
sift_f2s_has_row(const uint16 *rows, uint32 n, uint32 row)
{
	uint32		lo = 0,
				hi = n;

	SIFT_BISECT(uint32, m, lo, hi, rows[m] < row);
	return lo < n && rows[lo] == row;
}

static bool
ent_live(void *arg, uint32 gidx, uint32 row)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	const uint16 *rows;
	const uint32 n = sift_f2s_granule_gone(p, s, g, &rows);

	return !sift_f2s_has_row(rows, n, row);
}

static bool
owns_member(SiftF2ScopeParts *p, int64 member, int64 key)
{
	return sift_spm_owns_key(parts_pairs(p), member, key);
}

static bool
ent_owns(void *arg, int64 member, int64 key)
{
	return owns_member(arg, member, key);
}

static bool
ent_old_owns(void *arg, int64 member, int64 key, bool *owns)
{
	SiftF2ScopeParts *p = arg;

	if (p->npair_unknown > 0 && bsearch(&member, p->pair_unknown, p->npair_unknown, sizeof(member), sift_cmp_i64) != NULL)
		return false;
	*owns = sift_spm_owns_key(p->pm_object, member, key);
	return true;
}

/* The queried keys (ascending) a member belongs to: the shorter of its keys and the queried ones is looked up in the other */
static uint32
ent_owns_count(void *arg, int64 member, const int64 *keys, uint32 nkeys, bool semi)
{
	SiftScopePairMap *pm = parts_pairs(arg);
	SiftScopeOwners it = sift_spm_owners(pm, member);
	uint32		ord, owners = 0;

	if (it.end - it.pos <= nkeys)
		while (!(semi && owners > 0) && sift_spm_next(&it, &ord))
		{
			int64		k = sift_spm_key_of(pm, ord);

			owners += bsearch(&k, keys, nkeys, sizeof(int64), sift_cmp_i64) != NULL;
		}
	else
		for (uint32 j = 0; j < nkeys && !(semi && owners > 0); j++)
			owners += sift_spm_owns_key(pm, member, keys[j]);
	return owners;
}

bool
sift_f2s_owns(SiftF2ScopeParts *p, int64 member, int64 key)
{
	return owns_member(p, member, key);
}

bool
sift_f2s_owns_any(SiftF2ScopeParts *p, int64 member, const int64 *keys, uint32 nkeys)
{
	return ent_owns_count(p, member, keys, nkeys, true) > 0;
}

/* The member and the time of a granule: decoded once for all its strides, which the scans of a key ask for one after the other */
static const SiftScopeRows *
stride_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g)
{
	if (p->dec_slot != (int) (s - p->s) || p->dec_g != g)
	{
		MemoryContext cx = sift_f2s_cx(p, &p->dcx2, "sift scope stride granule");
		MemoryContext old;

		MemoryContextReset(cx);
		old = MemoryContextSwitchTo(cx);
		p->dec_rows = (SiftScopeRows) {0};
		decode_sel(p, s, g, NULL, 0, SIFT_F2S_NEED_MEMBER | SIFT_F2S_NEED_TIME, 0, &p->dec_rows);
		MemoryContextSwitchTo(old);
		p->dec_slot = (int) (s - p->s);
		p->dec_g = g;
	}
	return &p->dec_rows;
}

static uint32
ent_strides(void *arg, uint32 gidx, const SiftTimeStride **out)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	MemoryContext cx = sift_f2s_cx(p, &p->scx, "sift scope strides");
	MemoryContext old;
	SiftTimeStride *st = NULL;
	int			n;

	MemoryContextReset(cx);
	old = MemoryContextSwitchTo(cx);
	if (p->store->spec.time_col == p->sc->time_leaf + 1)
		st = sift_part_read_tstride(p->rel, sift_f2s_slot_part(p, s), g, &n);
	if (st == NULL)
	{
		const SiftScopeRows *r = stride_rows(p, s, g);

		st = palloc(SIFT_GRANULE_STRIDES * sizeof(*st));
		n = sift_tstride_build(r->time, r->time_null, r->n, st);
	}
	else if (p->sc->time_unit != 1)
		for (int i = 0; i < n; i++)
		{
			st[i].time_min = sift_scope_scale_time(st[i].time_min, p->sc->time_unit);
			st[i].time_max = sift_scope_scale_time(st[i].time_max, p->sc->time_unit);
		}
	MemoryContextSwitchTo(old);
	*out = st;
	return n;
}

static uint32
ent_scan_stride(void *arg, uint32 gidx, uint32 stride, bool impure, int64 key, SiftScopeNewest *out)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	const uint16 *dead;
	uint32		n = 0,
				nd = sift_f2s_granule_excl(p, s, g, &dead);
	const SiftScopeRows *r = stride_rows(p, s, g);
	const uint32 end = Min(r->n, (stride + 1) * SIFT_TSTRIDE_ROWS);

	for (uint32 i = stride * SIFT_TSTRIDE_ROWS; i < end; i++)
		if (!((r->excluded != NULL && r->excluded[i]) || r->time_null[i] || sift_f2s_has_row(dead, nd, i) || (impure && (r->member_null[i] || !owns_member(p, r->member[i], key)))))
			out[n++] = (SiftScopeNewest) {r->time[i], gidx, i};
	return n;
}

static bool
ent_any_dirty(void *arg)
{
	return ((const SiftF2ScopeParts *) arg)->any_dirty;
}

static bool
ent_part_dirty(void *arg, uint64 part_gen)
{
	SiftF2ScopeParts *p = arg;
	SiftF2ScopeSlot *s = sift_f2s_slot_of_gen(p, part_gen);

	return s != NULL && sift_f2s_slot_dirty(p, s);
}

static uint32
ent_dead_count(void *arg, uint32 gidx, uint32 *nrows)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	const uint16 *rows;
	uint32		nabsorbed;

	(void) sift_f2s_absorbed_rows(p, s, g, &nabsorbed);
	*nrows = sift_f2s_slot_gdesc(p, s, g)->nrows - nabsorbed;
	return sift_f2s_granule_gone(p, s, g, &rows);
}

static SiftScopeRows *
dead_rows_of(SiftF2ScopeParts *p, uint32 gidx)
{
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	SiftScopeRows all = {0};
	SiftScopeRows *r;
	const uint16 *ords;
	const uint32 nd = sift_f2s_granule_gone(p, s, g, &ords);
	const bool	few = nd * 8 < sift_f2s_slot_gdesc(p, s, g)->nrows;
	MemoryContext old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));

	all.want_filter = p->meta_excl_covered;
	decode_sel(p, s, g, few ? ords : NULL, few ? nd : 0, SIFT_F2S_NEED_ALL, 0, &all);
	MemoryContextSwitchTo(p->dcx);
	r = palloc0(sizeof(SiftScopeRows));
	r->n = nd;
	r->dset_filter_meas_p1 = all.dset_filter_meas_p1;
#define PICK(a, T) do { T *o = palloc(Max(nd, 1) * sizeof(T)); for (uint32 i = 0; i < nd; i++) o[i] = ((const T *) (all.a))[few ? i : ords[i]]; r->a = o; } while (0)
	PICK(member, int64);
	PICK(member_null, uint8);
	if (all.excluded != NULL)
		PICK(excluded, uint8);
	if (all.time != NULL)
	{
		PICK(time, int64);
		PICK(time_null, uint8);
	}
	for (int d = 0; d < p->sc->shape.ndims; d++)
		if (all.dim[d] != NULL)
			PICK(dim[d], int64);
	for (int m = 0; m < p->sc->shape.nmeas; m++)
		if (all.meas[m] != NULL)
		{
			PICK(meas[m], int64);
			PICK(meas_null[m], uint8);
		}
#undef PICK
	MemoryContextSwitchTo(old);
	return r;
}

static void
ent_dead_rows(void *arg, uint32 gidx, SiftScopeRows *r, const SiftScopeDictMap **map)
{
	SiftF2ScopeParts *p = arg;

	if (p->dead_rows == NULL)
	{
		p->dcx = sift_mem_allocset_create(GetMemoryChunkContext(p), "sift scope dead rows");
		p->dead_rows = MemoryContextAllocZero(p->dcx, (p->s[p->n - 1].base + p->s[p->n - 1].ng) * sizeof(SiftScopeRows *));
	}
	if (p->dead_rows[gidx] == NULL)
		p->dead_rows[gidx] = dead_rows_of(p, gidx);
	*r = *p->dead_rows[gidx];
	*map = NULL;
}

/* Every row of granule g, and a flag for each of the nd rows of ords that are gone (NULL: none is) */
static const uint8 *
decode_flag_dead(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, SiftScopeRows *r, const uint16 *ords, uint32 nd)
{
	uint8	   *flags;

	decode_sel(p, s, g, NULL, 0, SIFT_F2S_NEED_ALL, 0, r);
	if (nd == 0)
		return NULL;
	flags = palloc0(Max(r->n, 1));
	for (uint32 i = 0; i < nd; i++)
		flags[ords[i]] = 1;
	return flags;
}

static void
ent_granule_rows(void *arg, uint32 gidx, SiftScopeRows *r, const uint8 **dead, const SiftScopeDictMap **map)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	const uint16 *ords;
	const uint32 nd = sift_f2s_granule_gone(p, s, g, &ords);
	MemoryContext old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));

	r->want_extra = 0;
	*dead = NULL;
	if (r->span != NULL && p->sc->time_leaf >= 0)
		sift_f2s_span_rows(p, s, g, r, ords, nd, dead);
	else
		*dead = decode_flag_dead(p, s, g, r, ords, nd);
	MemoryContextSwitchTo(old);
	*map = NULL;
}

static bool
ent_granule_cube(void *arg, uint32 gidx, int32 month, SiftScopeCubeAcc *out, const SiftScopeDictMap **map)
{
	SiftF2ScopeParts	   *p = arg;
	uint32		g;
	SiftF2ScopeSlot	   *s = sift_f2s_slot_of(p, gidx, &g);
	SiftScopeRows r = {0};
	MemoryContext old;

	*map = NULL;
	old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));
	decode_sel(p, s, g, NULL, 0, SIFT_F2S_NEED_ALL, 0, &r);
	MemoryContextSwitchTo(old);
	sift_scube_init(out, p->sc->shape);
	for (uint32 i = 0; i < r.n; i++)
		if ((r.excluded == NULL || !r.excluded[i]) &&
			(month == SIFT_SCOPE_NO_MONTH || (!r.time_null[i] && sift_scope_month_of(r.time[i]) == month)))
			sift_scube_add_row(out, &r, i, NULL, p->sc->bin_cut);
	if (out->row_count > 0)
		return true;
	sift_scube_free(out);
	return false;
}

static bool
ent_ring_zone(void *arg, uint32 gidx, uint32 ring, int64 *min, int64 *max)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	const SiftZone z = sift_f2s_slot_zone(p, s, p->sc->ring_leaf[ring - 1], g);

	if (z.flags & SIFT_ZONE_NONE)
		return false;
	*min = sift_scope_scale_time(z.min, p->sc->ring_unit[ring - 1]);
	*max = sift_scope_scale_time(z.max, p->sc->ring_unit[ring - 1]);
	return true;
}

static uint32
ent_scan_ring(void *arg, uint32 gidx, uint32 ring, bool impure, int64 key, int64 lo, int64 hi, SiftScopeNewest *out)
{
	SiftF2ScopeParts *p = arg;
	uint32		g;
	SiftF2ScopeSlot *s = sift_f2s_slot_of(p, gidx, &g);
	SiftScopeRows r = {.want_extra = 1U << (ring - 1)};
	const uint16 *gone;
	const uint32 ng = sift_f2s_granule_excl(p, s, g, &gone);
	uint32		n = 0;
	MemoryContext old = MemoryContextSwitchTo(sift_f2s_gcx_reset(p));

	decode_sel(p, s, g, NULL, 0, impure ? SIFT_F2S_NEED_MEMBER : 0, 0, &r);
	for (uint32 i = 0; i < r.n; i++)
	{
		const int64 v = r.extra[ring - 1][i];

		if ((r.excluded != NULL && r.excluded[i]) || r.extra_null[ring - 1][i] || v < lo || v > hi || sift_f2s_has_row(gone, ng, i) || (impure && (r.member_null[i] || !owns_member(p, r.member[i], key))))
			continue;
		out[n++] = (SiftScopeNewest) {v, gidx, i};
	}
	MemoryContextSwitchTo(old);
	return n;
}

SiftScopeEntity
sift_f2s_entity(SiftF2ScopeParts *p)
{
	return (SiftScopeEntity) {p, ent_live, ent_strides, ent_scan_stride, sift_f2s_member_cube, ent_part_dirty, ent_dead_count, ent_dead_rows, ent_granule_rows, ent_granule_cube, ent_owns,
							  ent_ring_zone, ent_scan_ring, p->added ? sift_f2s_added_cube : NULL, p->added ? sift_f2s_added_months : NULL, sift_f2s_gone_cube, ent_owns_count, sift_f2s_members_cubes, p->pm_object != NULL ? ent_old_owns : NULL, ent_any_dirty, p->meta_excl_covered};
}

void
sift_f2s_decode_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 *at, uint32 nat, bool member_only, SiftScopeRows *r)
{
	decode_sel(p, s, g, at, nat, member_only ? SIFT_F2S_NEED_MEMBER : SIFT_F2S_NEED_ALL, 0, r);
}

SiftScopePairMap *
sift_f2s_pairs(SiftF2ScopeParts *p)
{
	return parts_pairs(p);
}