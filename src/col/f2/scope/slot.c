/*
 * col/f2/scope/slot.c - the entity parts of a scope as f2_scope_ent.c reads them: the part opened when a granule asks, its directory of granules, its zones and deletion vectors, and the chunk of
 * the part that holds a leaf of the cubes.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "miscadmin.h"

#include "col/f2/del/delvec.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/cube/absorbed.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/probe.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/hot_cache.h"
#include "col/granule/part/int.h"
#include "core/memtrack.h"
#include "core/int128.h"
#include "core/page_io.h"
#include "table/f2/tbl.h"

#include "col/f2/scope/build_int.h"

SiftF2ScopeSlot *
sift_f2s_slot_of(SiftF2ScopeParts *p, uint32 gidx, uint32 *g)
{
	int			lo = 0,
				hi = p->n - 1;

	if (p->lazy_v3)
	{
		if (p->n > 0)
		{
			while (lo < hi)
			{
				int			mid = (lo + hi + 1) / 2;

				if (p->s[p->slot_order[mid]].base <= gidx)
					lo = mid;
				else
					hi = mid - 1;
			}
			{
				SiftF2ScopeSlot *sl = &p->s[p->slot_order[lo]];

				if (sl->base <= gidx && gidx < sl->base + sl->ng)
				{
					*g = sl->phys_first + (gidx - sl->base);
					return sl;
				}
			}
		}
		return sift_f2s_lazy_slot_load(p, gidx, g);
	}
	while (lo < hi)
	{
		int			mid = (lo + hi + 1) / 2;

		if (p->s[mid].base <= gidx)
			lo = mid;
		else
			hi = mid - 1;
	}
	Assert(p->s[lo].base <= gidx && gidx < p->s[lo].base + p->s[lo].ng);
	*g = p->s[lo].phys_first + (gidx - p->s[lo].base);
	return &p->s[lo];
}

void
sift_f2s_gen_map_init(SiftGenMap *gm, uint32 expected)
{
	uint32		cap = 16;

	while (cap < expected * 2)
		cap *= 2;
	gm->gen = palloc0((Size) cap * sizeof(uint64));
	gm->val = palloc((Size) cap * sizeof(uint32));
	gm->mask = cap - 1;
}

static inline uint32
gen_slot(const SiftGenMap *gm, uint64 gen)
{
	return (uint32) ((gen * UINT64_C(0x9E3779B97F4A7C15)) >> 32) & gm->mask;
}

void
sift_f2s_gen_map_put(SiftGenMap *gm, uint64 gen, uint32 val)
{
	uint32		at = gen_slot(gm, gen);

	while (gm->gen[at] != 0 && gm->gen[at] != gen)
		at = (at + 1) & gm->mask;
	gm->gen[at] = gen;
	gm->val[at] = val;
}

bool
sift_f2s_gen_map_find(const SiftGenMap *gm, uint64 gen, uint32 *val)
{
	for (uint32 at = gen_slot(gm, gen); gm->gen[at] != 0; at = (at + 1) & gm->mask)
		if (gm->gen[at] == gen)
		{
			*val = gm->val[at];
			return true;
		}
	return false;
}

/* The first slot of a part generation: the map holds the slots seen so far and takes the ones added since (the slot array may move, the indexes do not) */
SiftF2ScopeSlot *
sift_f2s_slot_of_gen(SiftF2ScopeParts *p, uint64 gen)
{
	uint32		at;

	if (p->gen_map_n != p->n)
	{
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

		if (p->gen_map.gen == NULL || (uint32) p->n * 2 > p->gen_map.mask + 1)
		{
			sift_f2s_gen_map_init(&p->gen_map, (uint32) p->n * 2);
			p->gen_map_n = 0;
		}
		for (int i = p->gen_map_n; i < p->n; i++)
		{
			uint32		have;

			if (p->s[i].part_gen != 0 &&
				(!sift_f2s_gen_map_find(&p->gen_map, p->s[i].part_gen, &have) ||
				 (!sift_f2s_slot_dirty(p, &p->s[have]) && sift_f2s_slot_dirty(p, &p->s[i]))))
				sift_f2s_gen_map_put(&p->gen_map, p->s[i].part_gen, (uint32) i);
		}
		p->gen_map_n = p->n;
		MemoryContextSwitchTo(old);
	}
	return gen != 0 && sift_f2s_gen_map_find(&p->gen_map, gen, &at) ? &p->s[at] : NULL;
}

const struct SiftVariantExcSummary *
sift_f2s_slot_exc(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 *n)
{
	if ((s->d.section_flags & (SIFT_PART_DESC_KNOWN_SECTIONS | SIFT_PART_DESC_VARIANT_EXC)) == SIFT_PART_DESC_KNOWN_SECTIONS)
	{
		*n = 0;
		return NULL;
	}
	if (!s->exc_read)
	{
		uint64		len;
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

		s->exc = sift_part_read_section(p->rel, sift_f2s_slot_part(p, s), SEC_VARIANT_EXC, &len);
		s->nexc = s->exc == NULL ? 0 : (uint32) (len / sizeof(SiftVariantExcSummary));
		s->exc_read = true;
		MemoryContextSwitchTo(old);
	}
	*n = s->nexc;
	return s->exc;
}

bool
sift_f2s_slot_leaf_exact(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int phys)
{
	uint64		mask;
	uint32		n;
	const struct SiftVariantExcSummary *ex;

	if (phys < 0)
		return false;
	if ((s->d.section_flags & (SIFT_PART_DESC_KNOWN_SECTIONS | SIFT_PART_DESC_VARIANT_EXC)) == SIFT_PART_DESC_KNOWN_SECTIONS)
		return true;
	if ((s->d.section_flags & SIFT_PART_DESC_EXACT_MASK) && phys < 64)
		return ((s->d.variant_exact_mask >> phys) & 1ULL) != 0;
	if (phys < 64 && sift_scope_exact_cache_get(&p->rel->rd_locator, s->part_gen, &mask))
		return ((mask >> phys) & 1ULL) != 0;
	ex = sift_f2s_slot_exc(p, s, &n);
	mask = UINT64_MAX;
	for (uint32 i = 0; i < n; i++)
		if (ex[i].col < 64)
			mask &= ~(UINT64_C(1) << ex[i].col);
	sift_scope_exact_cache_put(&p->rel->rd_locator, s->part_gen, mask);
	for (uint32 i = 0; i < n; i++)
		if (ex[i].col == (uint32) phys)
			return false;
	return true;
}

static const struct SiftPreaggPart *
sift_f2s_slot_preagg(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	if (!s->preagg_read)
	{
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

		s->preagg = sift_preagg_part_open(p->rel, sift_f2s_slot_part(p, s));
		s->preagg_read = true;
		MemoryContextSwitchTo(old);
	}
	return s->preagg;
}

static char *
batch_alloc(SiftF2ScopeParts *p, MemoryContext cx, Size size)
{
	sift_phase_visit(sift_resource_id(scope_build_project, batch_alloc_visits, count));
	if (p->batch_mem == NULL)
		return MemoryContextAlloc(cx, size);
	{
		const Size	used = sift_mem_used(p->batch_mem);

		if (size > p->batch_mem->hard_limit || used > p->batch_mem->hard_limit - size)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope build needs %zu bytes for projected granule data", size),
							errhint("Raise maintenance_work_mem.")));
	}
	return sift_mem_alloc(p->batch_mem, cx, size);
}

static void
read_headers(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, uint32 hdrlen)
{
	const SiftGranuleDesc *dir = sift_f2s_slot_gdesc(p, s, g);
	const SiftSecDirEntry *gs = sift_part_section(s->part, SEC_GRANULES);
	const uint32 slot_end = s->phys_first + s->ng;
	const uint32 end = Min(s->first + s->count, slot_end);
	MemoryContext cx = sift_f2s_cx(p, &p->batch_cx, "sift scope batch headers");
	SiftByteRange ranges[SLOT_BATCH_MAX_GRANS];
	Size		room = SLOT_BATCH_MAX_BYTES;
	uint32		n = 0;

	sift_phase_visit(sift_resource_id(scope_build_project, read_headers_visits, count));
	MemoryContextReset(cx);
	if (p->batch_mem != NULL)
	{
		const Size	held = sift_mem_used(p->batch_mem);
		const Size	budget = p->batch_mem->hard_limit;

		room = sift_mem_shared_pressure(p->batch_mem) == SIFT_MEM_HARD ? 0 :
			Min(room, budget - Min(held, budget));
	}
	Assert(g >= s->phys_first && g < end && end <= slot_end);
	while (n < SLOT_BATCH_MAX_GRANS && n < end - g)
	{
		const SiftGranuleDesc *gd = &dir[n];

		if (!sift_part_granule_fits(s->part, gs, gd))
			SIFT_CORRUPT(p->rel, "Granule %u of the scope base lies outside its section.", g + n);
		if (n > 0 && gd->data_len > room)
			break;
		ranges[n] = (SiftByteRange) {gs->off + gd->data_off, hdrlen, n * hdrlen};
		n++;
		if (gd->data_len >= room)
			break;
		room -= gd->data_len;
	}
	p->batch_headers = batch_alloc(p, cx, n * hdrlen);
#ifdef SIFT_TESTING
	elog(DEBUG2, "scope span batch %d " UINT64_FORMAT " %u %u %u", MyProcPid, s->part_gen, g, n, n * hdrlen);
	for (uint32 i = 0; i < n; i++)
		elog(DEBUG2, "scope span read %d " UINT64_FORMAT " %u -1 " UINT64_FORMAT " %u", MyProcPid, s->part_gen, g + i, ranges[i].off, ranges[i].len);
#endif
	sift_part_read_ranges(p->rel, s->part, ranges, n, p->batch_headers, SIFT_IOS_MAINT_SEQ);
	p->batch_slot = (int) (s - p->s);
	p->batch_g0 = g;
	p->batch_g1 = g + n;
}

SiftGranuleView
sift_f2s_build_view(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, SiftGranuleDesc *gd)
{
	const uint32 hdrlen = sift_part_granule_hdrlen(s->part);
	const char *rec;
	SiftGranuleView v;

	sift_phase_visit(sift_resource_id(scope_build_project, f2s_build_view_visits, count));
	if (p->batch_slot != s - p->s || g < p->batch_g0 || g >= p->batch_g1)
		read_headers(p, s, g, hdrlen);
	*gd = *sift_f2s_slot_gdesc(p, s, g);
	rec = p->batch_headers + (g - p->batch_g0) * hdrlen;
	if (!sift_part_granule_head_ok(s->part, rec, gd))
		SIFT_CORRUPT(p->rel, "Granule %u of the scope base does not start with its header.", g);
	v = sift_granule_open_part(p->rel, s->part, rec, gd->data_len, gd);
#ifdef SIFT_TESTING
	if (client_min_messages <= DEBUG2)
	{
		const uint64 base = sift_part_section(s->part, SEC_GRANULES)->off + gd->data_off;

		elog(DEBUG2, "scope span record %d " UINT64_FORMAT " %u " UINT64_FORMAT " %u %u", MyProcPid, s->part_gen, g, base, gd->data_len, v.hdr->nchunks);
		for (int i = 1; i < v.hdr->nchunks; i++)
			elog(DEBUG2, "scope span chunk %d " UINT64_FORMAT " %u %d " UINT64_FORMAT " %u", MyProcPid, s->part_gen, g, i,
				 base + v.hdr->chunks[i].off, v.hdr->chunks[i].len);
	}
#endif
	return v;
}

/* The header window stays live across a claim. Only the current granule owns payload, even for records larger than the window. */
void
sift_f2s_project(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, SiftGranuleView *v, bool *want)
{
	const SiftGranuleHeader *h = v->hdr;
	const uint64 base = sift_part_section(s->part, SEC_GRANULES)->off + sift_f2s_slot_gdesc(p, s, g)->data_off;
	const char **chunks = palloc0(h->nchunks * sizeof(*chunks));
	SiftByteRange *ranges = palloc(h->nchunks * sizeof(*ranges));
	Size		bytes = 0;
	int			n = 0;

	sift_phase_visit(sift_resource_id(scope_build_project, f2s_project_visits, count));
	for (int c = 1; c < h->nchunks; c++)
	{
		const SiftChunkRef *ref = &h->chunks[c];
		const int	group = ref->flags >> SIFT_CHUNK_GROUP_SHIFT;

		if (want[c - 1] && (ref->flags & SIFT_CHUNK_ELEMS) && group + 1 < h->nchunks)
			want[group] = true;
	}
	for (int c = 1; c < h->nchunks; c++)
	{
		const SiftChunkRef *ref = &h->chunks[c];

		if (v->chunks != NULL)
			chunks[c] = v->chunks[c];
		if (!want[c - 1] || chunks[c] != NULL || ref->len == 0)
			continue;
		ranges[n++] = (SiftByteRange) {base + ref->off, ref->len, bytes};
		bytes = MAXALIGN(bytes + ref->len);
#ifdef SIFT_TESTING
		elog(DEBUG2, "scope span read %d " UINT64_FORMAT " %u %d " UINT64_FORMAT " %u", MyProcPid, s->part_gen, g, c, ranges[n - 1].off, ranges[n - 1].len);
#endif
	}
	if (n > 0)
	{
		char	   *buf = batch_alloc(p, CurrentMemoryContext, bytes);
		int			i = 0;

		sift_part_read_ranges(p->rel, s->part, ranges, n, buf, SIFT_IOS_MAINT_SEQ);
		for (int c = 1; c < h->nchunks; c++)
			if (want[c - 1] && chunks[c] == NULL && h->chunks[c].len != 0)
				chunks[c] = buf + ranges[i++].dst_off;
	}
	v->chunks = chunks;
	pfree(ranges);
}

bool
sift_f2s_em_needed(const SiftF2ScopeParts *p)
{
	if (p->build != NULL)
		return sift_scope_build_em_live(p->build);
	return p->sc->time_leaf >= 0;
}

bool
sift_f2s_member_owned(const SiftF2ScopeParts *p, int64 member)
{
	SiftScopeOwners it;
	uint32		ord;

	if (p->pm == NULL)
		return true;
	it = sift_spm_owners(p->pm, member);
	return sift_spm_next(&it, &ord);
}

bool
sift_f2s_members_any_owned(const SiftF2ScopeParts *p, const int64 *member, const uint8 *member_null, uint32 n, SiftScopeRows *r)
{
	bool		have = false;
	int64		prev = 0;

	if (p->pm == NULL)
		return true;
	for (uint32 i = 0; i < n; i++)
	{
		int64		m;
		SiftScopeOwners it,
					orig;
		uint32		ord;

		if (member_null != NULL && member_null[i])
			continue;
		m = member[i];
		if (have && m == prev)
			continue;
		have = true;
		prev = m;
		orig = it = sift_spm_owners(p->pm, m);
		if (it.pos < it.end &&
			((p->pm->probe == NULL || p->pm->scope_keys == NULL) || sift_spm_next(&it, &ord)))
		{
			if (r != NULL && orig.pm == p->pm && (p->pm->probe == NULL || p->pm->probe->lookup_member == NULL) && p->pm->base == NULL)
			{
				r->first_owned_row = i;
				r->has_first_owners = true;
				r->first_owners_pm = orig.pm;
				r->first_owners_pos = orig.pos;
				r->first_owners_end = orig.end;
			}
			return true;
		}
	}
	return false;
}

void
sift_f2s_view_open(SiftF2sGranView *gv, SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g,
				   bool *want, bool batch, bool member_first, int member_phys, int excl_phys)
{
	SiftPart   *part = sift_f2s_slot_part(p, s);

	*gv = (SiftF2sGranView) {.p = p, .s = s, .g = g, .want = want, .batch = batch};
	if (batch)
	{
		bool	   *first = want;

		gv->v = sift_f2s_build_view(p, s, g, &gv->gd);
		if (p->predicate != NULL)
		{
			first = palloc0(part->hdr.ncols);
			sift_f2s_predicate_want(p, s, first);
			if (excl_phys >= 0)
				first[excl_phys] = true;
		}
		else if (member_first)
		{
			first = palloc0(part->hdr.ncols);
			if (member_phys >= 0)
				first[member_phys] = true;
			if (excl_phys >= 0)
				first[excl_phys] = true;
		}
		else
			gv->projected_all = true;
		sift_f2s_project(p, s, g, &gv->v, first);
	}
	else
	{
		char	   *rec;

		if (p->predicate != NULL)
			sift_f2s_predicate_want(p, s, want);
		rec = sift_f2s_slot_granule_cols(p, s, g, want, &gv->gd);
		gv->v = sift_granule_open_part(p->rel, part, rec, gv->gd.data_len, &gv->gd);
		gv->projected_all = true;
	}
}

void
sift_f2s_view_project_member(SiftF2sGranView *gv, int member_phys)
{
	if (gv->projected_all || !gv->batch || member_phys < 0)
		return;
	if (gv->v.chunks != NULL && gv->v.chunks[member_phys + 1] != NULL)
		return;
	{
		SiftPart   *part = sift_f2s_slot_part(gv->p, gv->s);
		bool	   *mw = palloc0(part->hdr.ncols);

		mw[member_phys] = true;
		sift_f2s_project(gv->p, gv->s, gv->g, &gv->v, mw);
	}
}

void
sift_f2s_view_project_all(SiftF2sGranView *gv)
{
	if (gv->projected_all || !gv->batch)
		return;
	sift_f2s_project(gv->p, gv->s, gv->g, &gv->v, gv->want);
	gv->projected_all = true;
}

char *
sift_f2s_slot_granule_cols(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const bool *want, SiftGranuleDesc *gd)
{
	SiftPart   *part = sift_f2s_slot_part(p, s);
	char	   *rec;

	sift_phase_visit(sift_resource_id(scope_build_project, f2s_slot_granule_cols_visits, count));
	*gd = *sift_f2s_slot_gdesc(p, s, g);
	/* check-memory: allow bounded to one granule record */
	rec = MemoryContextAllocHuge(CurrentMemoryContext, gd->data_len);
	sift_part_read_granule_into(p->rel, part, g, want, gd, rec);
	return rec;
}

static uint32
nonnull_rows(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, uint16 *out)
{
	const SiftGranuleDesc *gd;
	MemoryContext old;
	uint16		n;

	if (!sift_f2s_slot_excl(p, s))
		return 0;
	gd = &sift_f2s_slot_gdir(p, s)[g];
	if (s->excl_zones[g].nnull == gd->nrows)
		return 0;
	if (s->excl_zones[g].nnull == 0)
	{
		for (uint32 i = 0; i < gd->nrows; i++)
			out[i] = (uint16) i;
		return gd->nrows;
	}
	old = MemoryContextSwitchTo(sift_f2s_cx(p, &p->xcx, "sift scope exclusion"));
	n = sift_part_read_nonnull_rows(p->rel, s->part, gd, sift_f2s_slot_phys(p, s, p->excl_leaf), out, SIFT_GRANULE_ROWS);
	MemoryContextSwitchTo(old);
	MemoryContextReset(p->xcx);
	return n;
}

/* The summary the parts are read for, and the deleted rows it leaves out */
void
sift_f2s_parts_meta(SiftF2ScopeParts *p, const SiftScopeMeta *meta)
{
	MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));
	SiftScopeAbsorbed *a = NULL;

	sift_phase_visit(sift_resource_id(scope_read_overlay, f2s_parts_meta_visits, count));
	if (meta->absorbed.len > 0)
	{
		a = palloc(sizeof(*a));
		sift_scope_absorbed_read(&meta->absorbed, a);
	}
	MemoryContextSwitchTo(old);
	p->meta = meta;
	p->absorbed = p->absorbed_old = a;
}

const uint16 *
sift_f2s_absorbed_rows(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, uint32 g, uint32 *n)
{
	return sift_scope_absorbed_rows(p->view_old ? p->absorbed_old : p->absorbed, s->part_gen, g, n);
}

/* rows (ascending) less the deleted rows the summary no longer counts: those are not in its cubes to be taken out */
static uint32
without_absorbed(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s, uint32 g, uint16 *rows, uint32 n)
{
	uint32		na,
				w = 0;
	const uint16 *a = sift_f2s_absorbed_rows(p, s, g, &na);

	sift_phase_visit(sift_resource_id(scope_read_overlay, without_absorbed_visits, count));
	for (uint32 i = 0, j = 0; i < n; i++)
	{
		while (j < na && a[j] < rows[i])
			j++;
		if (j == na || a[j] != rows[i])
			rows[w++] = rows[i];
	}
	return w;
}

static uint32
granule_excl_mode(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 **rows, bool for_summary)
{
	sift_phase_visit(sift_resource_id(scope_read_overlay, granule_excl_mode_visits, count));
	const int	slot = (int) (s - p->s);
	SiftF2ScopeExcl *x = &p->xcache[(g + 5 * slot + (for_summary ? 1 : 0)) % SIFT_F2S_EXCL_SLOTS];
	const SiftDvGran *dg;
	uint16	   *dead,
			   *gone;
	uint32		nd = 0,
				nn = 0;

	if (x->slot == slot && x->g == g && x->for_summary == for_summary && x->view_old == p->view_old)
	{
		*rows = x->rows;
		return x->n;
	}
	if (p->xscratch == NULL)
		p->xscratch = MemoryContextAlloc(GetMemoryChunkContext(p), 3 * SIFT_GRANULE_ROWS * sizeof(uint16));
	dead = p->xscratch;
	gone = dead + SIFT_GRANULE_ROWS;
	if ((dg = sift_f2s_slot_dv(p, s, g)) != NULL)
		nd = sift_dv_visible_rows(dg, p->snap, dead, SIFT_GRANULE_ROWS);
	if (p->excl_leaf >= 0 && (!for_summary || slot >= p->n || p->need_summary_excl))
		nn = nonnull_rows(p, s, g, gone);
	x->n = sift_excl_union_u16(dead, nd, gone, nn, gone + SIFT_GRANULE_ROWS, SIFT_GRANULE_ROWS);
	SIFT_INVARIANT(x->n <= SIFT_GRANULE_ROWS, "scope entity: %u rows leave a granule of at most %u", x->n, (uint32) SIFT_GRANULE_ROWS);
	x->n = sift_f2s_unseen_rows(p, s, g, gone + SIFT_GRANULE_ROWS, x->n);
	if (s->nreplaced > 0)
	{
		uint32		lo = 0, hi = s->nreplaced, n = 0;

		while (lo < hi)
		{
			uint32		mid = lo + (hi - lo) / 2;

			if (s->replaced[mid] >> 16 < g)
				lo = mid + 1;
			else
				hi = mid;
		}
		while (lo < s->nreplaced && s->replaced[lo] >> 16 == g)
			dead[n++] = (uint16) s->replaced[lo++];
		x->n = sift_excl_union_u16(gone + SIFT_GRANULE_ROWS, x->n, dead, n, gone, SIFT_GRANULE_ROWS);
		memcpy(gone + SIFT_GRANULE_ROWS, gone, x->n * sizeof(uint16));
	}
	if (for_summary)
		x->n = without_absorbed(p, s, g, gone + SIFT_GRANULE_ROWS, x->n);
	if (x->rows != NULL)
		pfree(x->rows);
	x->rows = MemoryContextAlloc(GetMemoryChunkContext(p), Max(x->n, 1) * sizeof(uint16));
	memcpy(x->rows, gone + SIFT_GRANULE_ROWS, x->n * sizeof(uint16));
	x->slot = slot;
	x->g = g;
	x->for_summary = for_summary;
	x->view_old = p->view_old;
	*rows = x->rows;
	return x->n;
}

uint32
sift_f2s_granule_excl(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 **rows)
{
	return granule_excl_mode(p, s, g, rows, false);
}

uint32
sift_f2s_granule_gone(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 **rows)
{
	return granule_excl_mode(p, s, g, rows, true);
}

bool
sift_f2s_preagg_single_day(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g,
						   SiftScopeCubeAcc *all, SiftScopeMonthTable *months, SiftScopeDayTable *days)
{
	const SiftF2ScopeCfg *sc = p->sc;
	const SiftGranuleDesc *gdir;
	const SiftPreaggPart *pp;
	int			cube = -1;
	int			m_idx[SIFT_SCOPE_MEAS_CAP];
	SiftPreaggGran pg;
	const SiftPreaggGroupHdr *grp;
	int64		tmin = 0,
				tmax = 0;
	int32		day_id = 0,
				month_id = 0;

	if (p->excl_leaf >= 0 || p->predicate != NULL || sc->shape.ndims != 0 || sc->shape.nrollups != 0 || sc->shape.bin_meas != 0 ||
		sc->shape.ndsets != 0 || sc->map_meas != NULL || sc->list_meas != NULL || sc->path_meas != 0 ||
		!(s->d.ext_flags & SIFT_PART_EXT_PREAGG))
		return false;
	gdir = sift_f2s_slot_gdesc(p, s, g);
	if (gdir->flags & SIFT_GDESC_PREAGG_SKIP)
		return false;
	if (sc->time_leaf >= 0)
	{
		SiftZone	tz = sift_f2s_slot_zone(p, s, sc->time_leaf, g);

		if ((tz.flags & SIFT_ZONE_NONE) || tz.nnull != 0)
			return false;
		tmin = sift_scope_scale_time(tz.min, sc->time_unit);
		tmax = sift_scope_scale_time(tz.max, sc->time_unit);
		if (!sift_day_time_ok(tmin) || !sift_day_time_ok(tmax))
			return false;
		day_id = sift_scope_day_of(tmin);
		if (day_id != sift_scope_day_of(tmax))
			return false;
		month_id = sift_scope_month_of(tmin);
	}
	pp = sift_f2s_slot_preagg(p, s);
	if (pp == NULL)
		return false;
	for (int k = 0; k < pp->hdr.ncubes; k++)
	{
		if ((pp->cube[k].flags & SIFT_PCUBE_KIND) == 0 && pp->cube[k].ndims == 0)
		{
			cube = k;
			break;
		}
	}
	if (cube < 0)
		return false;
	for (int m = 0; m < sc->shape.nmeas; m++)
	{
		int			phys = sift_f2s_slot_phys(p, s, sc->meas_leaf[m]);
		bool		found = false;

		if (phys < 0 || !sift_f2s_slot_leaf_exact(p, s, phys))
			return false;
		for (int pm = 0; pm < pp->cube[cube].nmeasures; pm++)
			if (pp->cube[cube].meas_leaf[pm] == phys)
			{
				m_idx[m] = pm;
				found = true;
				break;
			}
		if (!found)
			return false;
	}
	sift_preagg_gran_read(p->rel, pp, cube, g, &pg);
	if (pg.ncells != 1)
	{
		pfree(pg.cells);
		return false;
	}
	grp = sift_pag_group(&pp->cube[cube], pg.cells, 0);
	for (int m = 0; m < sc->shape.nmeas; m++)
	{
		const SiftPreaggMeasure *pm = sift_pag_measure(&pp->cube[cube], grp, m_idx[m]);

		if (pm->flags & (SIFT_PM_SUM_OVERFLOW | SIFT_PM_HAS_NAN | SIFT_PM_HAS_PINF | SIFT_PM_HAS_NINF))
		{
			pfree(pg.cells);
			return false;
		}
	}
	all->row_count = grp->row_count;
	all->has_time = sc->time_leaf >= 0;
	all->time_min = tmin;
	all->time_max = tmax;
	for (int m = 0; m < sc->shape.nmeas; m++)
	{
		const SiftPreaggMeasure *pm = sift_pag_measure(&pp->cube[cube], grp, m_idx[m]);
		SiftScopeLeafAgg *la = &all->leaf[m];
		bool		flt = (sc->shape.float_meas >> m) & 1U;

		la->nnull = grp->row_count - pm->count_nonnull;
		if (flt)
		{
			la->zflags = SIFT_SLA_FLOAT;
			la->sum_f = pm->u.f.sum_hi + pm->u.f.sum_lo;
			if (pm->count_nonnull > 0)
			{
				memcpy(&la->min, &pm->u.f.min_f, sizeof(int64));
				memcpy(&la->max, &pm->u.f.max_f, sizeof(int64));
			}
		}
		else
		{
			la->sum = sift_i128_from_parts(pm->u.i.sum_hi, (uint64) pm->u.i.sum_lo);
			la->min = pm->u.i.min_i;
			la->max = pm->u.i.max_i;
		}
	}
	if (sc->time_leaf >= 0)
	{
		sift_smonth_merge_cube(months, sc->shape, month_id, all, NULL);
		sift_sday_merge_cube(days, sc->shape, day_id, all, NULL);
	}
	pfree(pg.cells);
	return true;
}

const SiftGranuleDesc *
sift_f2s_slot_gdir(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	Assert(s->scan == NULL);
	if (s->gdir == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

		SiftPart   *part = sift_f2s_slot_part(p, s);

		s->count = part->hdr.ngranules;
		s->gdir = sift_part_granule_dir(p->rel, part);
		MemoryContextSwitchTo(old);
	}
	return s->gdir;
}

const SiftGranuleDesc *
sift_f2s_slot_gdesc(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g)
{
	sift_phase_visit(sift_resource_id(scope_build_project, f2s_slot_gdesc_visits, count));
	if (s->scan == NULL)
		return &sift_f2s_slot_gdir(p, s)[g];
	if (g < s->first || g >= s->first + s->count)
	{
		SiftPart   *part = sift_f2s_slot_part(p, s);
		const SiftSecDirEntry *sec = sift_part_section(part, SEC_GRANULE_DIR);

		if (sec == NULL || part->hdr.ngranules < s->phys_first + s->ng ||
			sec->len != (uint64) part->hdr.ngranules * sizeof(*s->gdir) || g >= s->end)
			SIFT_SEG_CORRUPT(p->rel, s->part_gen, "The granule directory does not hold granule %u.", g);
#ifdef SIFT_TESTING
		if (s->count != 0)
			sift_f2s_note_window(s->scan);
#endif
		MemoryContextReset(s->window);
		s->zones = NULL;
		s->first = g;
		s->count = Min(s->end - g, SLOT_BATCH_MAX_GRANS);
		s->gdir = MemoryContextAlloc(s->window, s->count * sizeof(*s->gdir));
		sift_part_read_section_bytes(p->rel, part, sec, (uint64) g * sizeof(*s->gdir), s->count * sizeof(*s->gdir), s->gdir);
#ifdef SIFT_TESTING
		if (s->scan->windows == 0 || g == 0)
			sift_test_granule_dir_loads++;
		s->scan->windows++;
		s->scan->directory_bytes += s->count * sizeof(*s->gdir);
		s->scan->max_window = Max(s->scan->max_window, s->count);
#endif
	}
	return &s->gdir[g - s->first];
}

/* The chunk of the part that holds the leaf: the leaf itself in an index and in a part that has the schema of the table */
int
sift_f2s_slot_phys(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf)
{
	if (!s->map_read)
	{
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

		s->map = p->store->host->build_col_map != NULL ? p->store->host->build_col_map(p->store, p->rel, sift_f2s_slot_part(p, s), CurrentMemoryContext) : NULL;
		s->map_read = true;
		MemoryContextSwitchTo(old);
	}
	return s->map == NULL ? leaf : s->map->phys_col[leaf];
}

/* The zones of the chunk phys of the part, read once */
static SiftZone *
slot_col_zones(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int phys)
{
	SiftPart   *part = sift_f2s_slot_part(p, s);

	MemoryContext cx = s->window != NULL ? s->window : GetMemoryChunkContext(p);
	const uint32 part_ng = part->hdr.ngranules;
	const Size	len = (Size) (s->window != NULL ? s->count : part_ng) * sizeof(SiftZone);

	if (s->zones == NULL)
		s->zones = MemoryContextAllocZero(cx, part->hdr.ncols * sizeof(*s->zones));
	if (s->zones[phys] == NULL)
	{
		const SiftSecDirEntry *sec = sift_part_section(part, SEC_ZONES);
		const Size	bytes = (Size) part_ng * sizeof(SiftZone);

		if (sec == NULL || sec->len != (uint64) part->hdr.ncols * bytes)
			SIFT_CORRUPT(p->rel, "The zones of part %llu are not those of its granules.", (unsigned long long) s->part_gen);
		s->zones[phys] = MemoryContextAlloc(cx, Max(len, 1));
		sift_part_read_section_bytes(p->rel, part, sec, (uint64) phys * bytes + (uint64) s->first * sizeof(SiftZone), len, s->zones[phys]);
#ifdef SIFT_TESTING
		if (s->scan != NULL)
			s->scan->zone_bytes += len;
#endif
	}
	return s->zones[phys];
}

/* The zone of a leaf the part predates (ADD COLUMN): every row holds the default of the leaf */
static SiftZone
missing_zone(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf, uint32 g)
{
	return (SiftZone) {.flags = SIFT_ZONE_NONE,.nnull = s->map->missing_null[leaf] ? sift_f2s_slot_gdesc(p, s, g)->nrows : 0};
}

SiftZone
sift_f2s_slot_zone(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf, uint32 g)
{
	int			phys;

	if (p->sc->mem != NULL && leaf == p->sc->member_leaf)
		return (SiftZone) {.flags = SIFT_ZONE_NONE};
	phys = sift_f2s_slot_phys(p, s, leaf);
	if (s->scan != NULL)
		(void) sift_f2s_slot_gdesc(p, s, g);
	return phys < 0 ? missing_zone(p, s, leaf, g) : slot_col_zones(p, s, phys)[g - s->first];
}

bool
sift_f2s_slot_excl(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	if (p->excl_leaf < 0)
		return false;
	if (s->excl_zones == NULL)
	{
		const uint32 part_ng = sift_f2s_slot_part(p, s)->hdr.ngranules;
		const int	phys = sift_f2s_slot_phys(p, s, p->excl_leaf);
		uint64		nnull = 0;

		if (phys >= 0)
			s->excl_zones = slot_col_zones(p, s, phys);
		else
		{
			s->excl_zones = MemoryContextAlloc(GetMemoryChunkContext(p), Max(part_ng, 1) * sizeof(SiftZone));
			for (uint32 g = 0; g < part_ng; g++)
				s->excl_zones[g] = missing_zone(p, s, p->excl_leaf, g);
		}
		for (uint32 g = 0; g < part_ng; g++)
			nnull += s->excl_zones[g].nnull;
		s->excl_all_null = nnull == s->d.nrows;
	}
	return !s->excl_all_null;
}

void
sift_f2s_plan_part_map(const SiftPlanSnapshot *plan, SiftGenMap *gm)
{
	sift_f2s_gen_map_init(gm, (uint32) plan->npartitions);
	for (int k = 0; k < plan->npartitions; k++)
		sift_f2s_gen_map_put(gm, plan->partitions[k].part_id + 1, (uint32) k);
}

void
sift_f2s_parts_visibility_begin(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan)
{
	p->mr = (SiftManifestRead) {.entries = plan->partitions,.n = plan->npartitions,.version = plan->manifest_version};
	p->tails = plan->tails;
	sift_f2s_plan_part_map(plan, &p->part_id_map);
	p->px_part = palloc0(Max(plan->npartitions, 1) * sizeof(SiftPendDelIndex *));
	p->px_built = palloc0(Max(plan->npartitions, 1));
	sift_xid_cache_init(&p->xc, p->snap);
}

void
sift_f2s_stored_visibility(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan)
{
	const FullTransactionId xmin = sift_vis_snap_xmin(p->snap);

	sift_f2s_parts_visibility_begin(p, plan);
	for (int i = 0; i < p->n + p->nadd; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		uint32		k;

		if (!sift_f2s_gen_map_find(&p->part_id_map, s->part_id + 1, &k))
		{
			s->partition = -1;
			continue;
		}
		s->partition = (int) k;
		s->px_lazy = p->tails[k].pd_head != InvalidBlockNumber;
		s->px = s->bridge_dead;
		s->unseen = s->px_lazy || s->px != NULL || !sift_vis_part_inserts_settled(&s->d, xmin);
	}
}

const SiftColDeltaGranMap *
sift_f2s_slot_gran_map(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g)
{
	if (p->live_overlay)
		return NULL;
	if (p->cd_slot != s)
	{
		MemoryContext cx = sift_f2s_cx(p, &p->cd_cx, "sift scope remaps");
		MemoryContext old = MemoryContextSwitchTo(cx);
		uint32		k;

		MemoryContextReset(cx);
		p->cd = NULL;
		if (p->part_id_map.gen != NULL &&
			sift_f2s_gen_map_find(&p->part_id_map, s->part_id + 1, &k) &&
			p->tails[k].has_col_delta)
			p->cd = sift_cdi_snapshot_map((SiftDeltaPart) {p->rel, &p->mr.entries[k], &p->tails[k], p->mr.version, sift_f2s_slot_part(p, s), &p->xc, NULL});
		p->cd_slot = s;
		MemoryContextSwitchTo(old);
	}
	return sift_f2_delta_ops.changes(p->cd, g);
}

const SiftDvGran *
sift_f2s_slot_dv(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g)
{
	if (s->d.dv_blk == InvalidBlockNumber)
		return NULL;
	if (!s->dv_read)
	{
		const SiftGranuleDesc *dir = sift_f2s_slot_gdir(p, s);
		const uint32 part_ng = sift_f2s_slot_part(p, s)->hdr.ngranules;
		uint16	   *rows = palloc(Max(part_ng, 1) * sizeof(uint16));
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

		for (uint32 i = 0; i < part_ng; i++)
			rows[i] = dir[i].nrows;
		s->dv = sift_dv_read_stream(p->rel, &s->d, (uint32) s->part_id, rows, &s->dv_stream_len);
		s->dv_read = true;
		MemoryContextSwitchTo(old);
	}
	return sift_dv_granule(s->dv, g);
}

int
sift_f2s_parts_in_manifest(const SiftManifestRead *mr)
{
	int			total = 0;

	for (int i = 0; i < mr->n; i++)
		total += mr->entries[i].nparts;
	return total;
}

/* The entity parts of the manifest, in the order the summary numbers their granules */
void
sift_f2s_parts_of_manifest(SiftF2ScopeParts *p, const SiftManifestRead *mr, uint32 flags)
{
	uint32		base = 0;

	for (int i = 0; i < mr->n; i++)
	{
		int			np;
		SiftPartDesc *parts = sift_manifest_read_parts(p->rel, &mr->entries[i], &np);

		for (int k = 0; k < np; k++)
		{
			SiftPart   *part;
			SiftF2ScopeSlot *s;

			if (!sift_f2s_part_at_watermark(&parts[k], flags))
				continue;
			part = sift_part_open_desc(p->rel, &parts[k], (uint32) mr->entries[i].part_id);
			if (part->hdr.ngranules == 0)
				continue;
			s = sift_f2s_parts_add(p, &parts[k], mr->entries[i].part_id, base, part->hdr.ngranules);
			s->part = part;
			base += part->hdr.ngranules;
		}
	}
}
