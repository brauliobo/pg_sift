/*
 * col/f2/scope/slot.c - the entity parts of a scope as f2_scope_ent.c reads them: the part opened when a granule asks, its directory of granules, its zones and deletion vectors, and the chunk of
 * the part that holds a leaf of the cubes.
 */
#include "postgres.h"

#include "miscadmin.h"

#include "col/f2/del/delvec.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/cube/int.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/scope/hot_cache.h"
#include "core/memtrack.h"
#include "core/int128.h"
#include "core/page_io.h"
#include "table/f2/tbl.h"

#include "col/f2/scope/int.h"

SiftF2ScopeSlot *
sift_f2s_slot_of(SiftF2ScopeParts *p, uint32 gidx, uint32 *g)
{
	int			lo = 0,
				hi = p->n - 1;

	while (lo < hi)
	{
		int			mid = (lo + hi + 1) / 2;

		if (p->s[mid].base <= gidx)
			lo = mid;
		else
			hi = mid - 1;
	}
	*g = gidx - p->s[lo].base;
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

			if (p->s[i].part_gen != 0 && !sift_f2s_gen_map_find(&p->gen_map, p->s[i].part_gen, &have))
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

#define SLOT_BATCH_MAX_GRANS 64
#define SLOT_BATCH_MAX_BYTES (8U << 20)

char *
sift_f2s_slot_granule_cols(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const bool *want, SiftGranuleDesc *gd)
{
	const SiftGranuleDesc *gdir = sift_f2s_slot_gdir(p, s);
	SiftPart   *part = sift_f2s_slot_part(p, s);
	const int	slot_idx = (int) (s - p->s);
	char	   *rec;

	*gd = gdir[g];
	if (want == NULL)
	{
		const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);

		if (gs != NULL && s->ng > 1 && part->remote == NULL)
		{
			if (p->batch_slot != slot_idx || g < p->batch_g0 || g >= p->batch_g1)
			{
				uint32		cnt = 0;
				uint64		total = 0;
				SiftByteRange ranges[SLOT_BATCH_MAX_GRANS];
				char	   *buf;
				MemoryContext old;

				if (p->batch_cx == NULL)
					p->batch_cx = sift_mem_allocset_create(GetMemoryChunkContext(p), "sift scope batch granules");
				else
					MemoryContextReset(p->batch_cx);
				old = MemoryContextSwitchTo(p->batch_cx);
				while (g + cnt < s->ng && cnt < SLOT_BATCH_MAX_GRANS &&
					   (cnt == 0 || total + gdir[g + cnt].data_len <= SLOT_BATCH_MAX_BYTES))
				{
					uint64		len = gdir[g + cnt].data_len;

					ranges[cnt] = (SiftByteRange) {
						.off = gs->off + gdir[g + cnt].data_off,
						.len = (uint32) len,
						.dst_off = (uint32) total
					};
					total += len;
					cnt++;
				}
				/* check-memory: allow bounded to 8 MiB granule batch window */
				buf = MemoryContextAllocHuge(p->batch_cx, Max(total, 1));
				sift_part_read_ranges(p->rel, part, ranges, (int) cnt, buf, SIFT_IOS_MAINT_SEQ);
				p->batch_rec = palloc(cnt * sizeof(char *));
				p->batch_len = palloc(cnt * sizeof(uint32));
				for (uint32 i = 0; i < cnt; i++)
				{
					p->batch_rec[i] = buf + ranges[i].dst_off;
					p->batch_len[i] = ranges[i].len;
				}
				p->batch_slot = slot_idx;
				p->batch_g0 = g;
				p->batch_g1 = g + cnt;
				MemoryContextSwitchTo(old);
			}
			return p->batch_rec[g - p->batch_g0];
		}
		/* check-memory: allow bounded to one granule record */
		rec = MemoryContextAllocHuge(CurrentMemoryContext, gd->data_len);
		sift_part_read_granule_into(p->rel, part, g, NULL, gd, rec);
		return rec;
	}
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

static uint32
granule_excl_mode(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 **rows, bool for_summary)
{
	const int	slot = (int) (s - p->s);
	SiftF2ScopeExcl *x = &p->xcache[(g + 5 * slot + (for_summary ? 1 : 0)) % SIFT_F2S_EXCL_SLOTS];
	const SiftDvGran *dg;
	uint16	   *dead,
			   *gone;
	uint32		nd = 0,
				nn = 0;

	if (x->slot == slot && x->g == g && x->for_summary == for_summary)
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
	x->n = sift_scope_excl_union(dead, nd, gone, nn, gone + SIFT_GRANULE_ROWS, SIFT_GRANULE_ROWS);
	SIFT_INVARIANT(x->n <= SIFT_GRANULE_ROWS, "scope entity: %u rows leave a granule of at most %u", x->n, (uint32) SIFT_GRANULE_ROWS);
	x->n = sift_f2s_unseen_rows(p, s, g, gone + SIFT_GRANULE_ROWS, x->n);
	if (x->rows != NULL)
		pfree(x->rows);
	x->rows = MemoryContextAlloc(GetMemoryChunkContext(p), Max(x->n, 1) * sizeof(uint16));
	memcpy(x->rows, gone + SIFT_GRANULE_ROWS, x->n * sizeof(uint16));
	x->slot = slot;
	x->g = g;
	x->for_summary = for_summary;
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
	gdir = sift_f2s_slot_gdir(p, s);
	if (gdir[g].flags & SIFT_GDESC_PREAGG_SKIP)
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
	if (s->gdir == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

		s->gdir = sift_part_granule_dir(p->rel, sift_f2s_slot_part(p, s));
		MemoryContextSwitchTo(old);
	}
	return s->gdir;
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

	if (s->zones == NULL)
		s->zones = MemoryContextAllocZero(GetMemoryChunkContext(p), part->hdr.ncols * sizeof(*s->zones));
	if (s->zones[phys] == NULL)
	{
		const SiftSecDirEntry *sec = sift_part_section(part, SEC_ZONES);
		const Size	bytes = (Size) s->ng * sizeof(SiftZone);

		if (sec == NULL || sec->len != (uint64) part->hdr.ncols * bytes)
			SIFT_CORRUPT(p->rel, "The zones of part %llu are not those of its granules.", (unsigned long long) s->part_gen);
		s->zones[phys] = MemoryContextAlloc(GetMemoryChunkContext(p), Max(bytes, 1));
		sift_part_read_section_bytes(p->rel, part, sec, (uint64) phys * bytes, bytes, s->zones[phys]);
	}
	return s->zones[phys];
}

/* The zone of a leaf the part predates (ADD COLUMN): every row holds the default of the leaf */
static SiftZone
missing_zone(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf, uint32 g)
{
	return (SiftZone) {.flags = SIFT_ZONE_NONE,.nnull = s->map->missing_null[leaf] ? sift_f2s_slot_gdir(p, s)[g].nrows : 0};
}

SiftZone
sift_f2s_slot_zone(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, int leaf, uint32 g)
{
	int			phys;

	if (p->sc->mem != NULL && leaf == p->sc->member_leaf)
		return (SiftZone) {.flags = SIFT_ZONE_NONE};
	phys = sift_f2s_slot_phys(p, s, leaf);
	return phys < 0 ? missing_zone(p, s, leaf, g) : slot_col_zones(p, s, phys)[g];
}

bool
sift_f2s_slot_excl(SiftF2ScopeParts *p, SiftF2ScopeSlot *s)
{
	if (p->excl_leaf < 0)
		return false;
	if (s->excl_zones == NULL)
	{
		const int	phys = sift_f2s_slot_phys(p, s, p->excl_leaf);
		uint64		nnull = 0;

		if (phys >= 0)
			s->excl_zones = slot_col_zones(p, s, phys);
		else
		{
			s->excl_zones = MemoryContextAlloc(GetMemoryChunkContext(p), Max(s->ng, 1) * sizeof(SiftZone));
			for (uint32 g = 0; g < s->ng; g++)
				s->excl_zones[g] = missing_zone(p, s, p->excl_leaf, g);
		}
		for (uint32 g = 0; g < s->ng; g++)
			nnull += s->excl_zones[g].nnull;
		s->excl_all_null = nnull == s->d.nrows;
	}
	return !s->excl_all_null;
}

void
sift_f2s_parts_visibility_begin(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan)
{
	p->mr = (SiftManifestRead) {.entries = plan->partitions,.n = plan->npartitions,.version = plan->manifest_version};
	p->tails = plan->tails;
	p->px_part = palloc0(Max(plan->npartitions, 1) * sizeof(SiftPendDelIndex *));
	p->px_built = palloc0(Max(plan->npartitions, 1));
	sift_xid_cache_init(&p->xc, p->snap);
}

void
sift_f2s_stored_visibility(SiftF2ScopeParts *p, const SiftPlanSnapshot *plan)
{
	const FullTransactionId xmin = sift_vis_snap_xmin(p->snap);

	sift_f2s_parts_visibility_begin(p, plan);
	for (int k = 0; k < p->mr.n; k++)
		for (int i = 0; i < p->n + p->nadd; i++)
		{
			SiftF2ScopeSlot *s = &p->s[i];

			if (s->part_id != p->mr.entries[k].part_id)
				continue;
			s->px_lazy = p->tails[k].pd_head != InvalidBlockNumber;
			s->px = s->bridge_dead;
			s->unseen = s->px_lazy || s->px != NULL || !sift_vis_part_inserts_settled(&s->d, xmin);
		}
}

const SiftColDeltaGranMap *
sift_f2s_slot_gran_map(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g)
{
	if (!s->cd_read)
	{
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

		for (int k = 0; k < p->mr.n; k++)
			if (p->mr.entries[k].part_id == s->part_id)
				s->cd = sift_cdi_part_map(p->rel, &p->mr.entries[k], &p->tails[k], p->mr.version, sift_f2s_slot_part(p, s), &p->xc, NULL);
		s->cd_read = true;
		MemoryContextSwitchTo(old);
	}
	return s->cd != NULL ? sift_col_delta_gran_map(s->cd, g) : NULL;
}

const SiftDvGran *
sift_f2s_slot_dv(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g)
{
	if (s->d.dv_blk == InvalidBlockNumber)
		return NULL;
	if (!s->dv_read)
	{
		const SiftGranuleDesc *dir = sift_f2s_slot_gdir(p, s);
		uint16	   *rows = palloc(Max(s->ng, 1) * sizeof(uint16));
		MemoryContext old = MemoryContextSwitchTo(GetMemoryChunkContext(p));

		for (uint32 i = 0; i < s->ng; i++)
			rows[i] = dir[i].nrows;
		s->dv = sift_dv_read_stream(p->rel, &s->d, (uint32) s->part_id, rows, &s->dv_stream_len);
		s->dv_read = true;
		MemoryContextSwitchTo(old);
	}
	return sift_dv_granule(s->dv, g);
}
