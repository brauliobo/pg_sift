/*
 * col/f2/scope/absorb_delta.c - the measure cells a summary counts (col/f2/cube/absorbed.h): a decode for it patches them into the
 * measures, a read replaces only the rows whose cells differ, and a refresh counts the cells its settled column deltas leave when each
 * is a plain measure.
 */
/* check-memory: allow-allocs the settled column deltas of a part, its cells and the rows a refresh moves, as its parts hold them */
#include "postgres.h"

#include "col/f2/cube/absorbed.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/int.h"
#include "core/bounds.h"
#include "core/f2/manifest/tail.h"
#include "core/horizon.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/xid_cache.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/io.h"

static const SiftPartitionEntry *
slot_entry(const SiftF2ScopeParts *p, const SiftF2ScopeSlot *s)
{
	sift_phase_visit(sift_resource_id(scope_refresh_absorb, slot_entry_visits, count));
	for (int k = 0; k < p->mr.n; k++)
		if (p->mr.entries[k].part_id == s->part_id)
			return &p->mr.entries[k];
	SIFT_SEG_CORRUPT(p->rel, s->part_gen, "The scope summary counts column deltas of a part no partition holds.");
}

/* The column delta chain of partition e, the records of part part_gen only; false when it has none */
static bool
part_chain(Relation rel, const SiftPartitionEntry *e, uint64 version, uint64 part_gen, SiftColDeltaChain *chain)
{
	const SiftColDeltaPrune prune = {.part_gen = part_gen};
	SiftPartTailView tv;

	sift_part_tail_read(rel, e, &tv);
	return tv.has_col_delta && sift_col_delta_read_captured_chain(rel, e, &tv, version, &prune, chain);
}

/* The measures of the rows at (all of the granule when NULL, n of them) with the cells the view counts patched in */
void
sift_f2s_patch_counted(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, uint32 g, const uint16 *at, uint32 n, SiftMeasMask meas_mask, SiftScopeRows *r)
{
	uint32		nc;
	const SiftScopeAbsorbedCell *c = sift_scope_absorbed_cells(sift_f2s_view_absorbed(p), s->part_gen, g, &nc);

	sift_phase_visit(sift_resource_id(scope_read_overlay, f2s_patch_counted_visits, count));
	for (int m = 0; nc > 0 && m < sift_f2s_base_measures(p->sc); m++)
	{
		const int16 att = sift_f2_delta_attnum(p->store, p->sc->meas_leaf[m]);
		uint32		i = 0;

		if (!sift_mm_test(meas_mask, (uint32) m) || r->meas[m] == NULL)
			continue;
		for (uint32 k = 0; k < nc; k++)
		{
			if (c[k].attnum != att)
				continue;
			while (at != NULL && i < n && at[i] < c[k].row)
				i++;
			if (at == NULL)
				i = c[k].row;
			if (i >= n || (at != NULL && at[i] != c[k].row))
				continue;
			((uint8 *) r->meas_null[m])[i] = (c[k].flags & SIFT_CDCOL_IS_NULL) != 0;
			memcpy((char *) r->meas[m] + (Size) i * sizeof(c[k].val), &c[k].val, sizeof(c[k].val));
		}
	}
}

/* The cells of the column deltas of the granule the snapshot sees (gm) are those the summary counts: the rows a read replaces are the same */
bool
sift_f2s_gran_counted(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, const SiftColDeltaGranMap *gm)
{
	uint32		nc,
				k = 0;
	const SiftScopeAbsorbedCell *c = sift_scope_absorbed_cells(p->absorbed, s->part_gen, gm->granule_id, &nc);
	SiftColDeltaPatchIter it;

	sift_phase_visit(sift_resource_id(scope_read_overlay, f2s_gran_counted_visits, count));
	if (nc == 0)
		return false;
	sift_col_delta_patches_all(&it, gm);
	for (const SiftColDeltaPatch *x; (x = sift_col_delta_patch_next(&it)) != NULL;)
	{
		if (x->attnum == SIFT_CD_ATT_TID_REMAP)
			continue;
		if (k == nc || c[k].attnum != x->attnum || c[k].row != x->row_ordinal || c[k].flags != x->flags || c[k].val != sift_col_delta_patch_bits(x))
			return false;
		k++;
	}
	return k == nc;
}

static bool
settled_rec(void *ctx, TransactionId xmin, CommandId cid)
{
	return sift_xid_horizon_status(ctx, xmin) == SIFT_H_COMMITTED_OLD;
}

/* A leaf the scope reads only as one of its plain measures: a change to it moves no row from a key, a granule or a bucket */
static bool
plain_measure(const SiftF2ScopeCfg *sc, int excl_leaf, int leaf)
{
	sift_phase_visit(sift_resource_id(scope_refresh_absorb, plain_measure_visits, count));
	if (leaf < 0 || leaf == sc->member_leaf || leaf == sc->time_leaf || leaf == excl_leaf)
		return false;
	for (int q = 1; q < sc->nrings; q++)
		if (leaf == sc->ring_leaf[q - 1])
			return false;
	for (int d = 0; d < sc->shape.ndims; d++)
		if (leaf == sc->dim_leaf[d])
			return false;
	return true;
}

/* The attributes of the plain measures of the scope a summary (meta) counts, as the pages of a column delta chain bloom them */
static uint64
counted_bloom(const SiftF2Store *store, const SiftF2ScopeCfg *sc, const SiftScopeMeta *meta)
{
	const int	excl = (meta->hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) ? sift_scope_null_filter_leaf(meta) : -1;
	uint64		bloom = 0;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, counted_bloom_visits, count));
	for (int m = 0; m < sift_f2s_base_measures(sc); m++)
		if (m != sc->dset_filter_meas && plain_measure(sc, excl, sc->meas_leaf[m]))
			bloom |= sift_cd_att_bit(sift_f2_delta_attnum(store, sc->meas_leaf[m]));
	return bloom;
}

/* A column a record changes is a plain measure the summary counts with the kind of its cells */
static bool
countable_col(const SiftF2ScopeParts *p, const SiftColDeltaPatch *pt)
{
	const SiftF2ScopeCfg *sc = p->sc;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, countable_col_visits, count));
	if (pt->flags & (SIFT_CDCOL_HAS_TAG | SIFT_CDCOL_KEY_ABSENT))
		return false;
	for (int m = 0; m < sift_f2s_base_measures(sc); m++)
		if (m != sc->dset_filter_meas && sc->meas_leaf[m] >= 0 && pt->attnum == sift_f2_delta_attnum(p->store, sc->meas_leaf[m]))
			return plain_measure(sc, p->excl_leaf, sc->meas_leaf[m]) &&
				((pt->flags & SIFT_CDCOL_IS_NULL) || SIFT_CDCOL_KIND(pt->flags) == (sift_mm_test(sc->shape.float_meas, (uint32) m) ? SIFT_CELL_F8 : SIFT_CELL_INT));
	return false;
}

/* The cell a summary counts of a patch of a granule, false when it is not one of its plain measures */
static bool
counted_cell(const SiftF2ScopeParts *p, uint32 g, const SiftColDeltaPatch *pt, SiftScopeAbsorbedCell *c)
{
	if (!countable_col(p, pt))
		return false;
	*c = (SiftScopeAbsorbedCell) {.granule = g,.row = pt->row_ordinal,.attnum = pt->attnum,.flags = pt->flags,.val = sift_col_delta_patch_bits(pt)};
	return true;
}

/* The cells of a part a refresh counts */
typedef struct PartCells
{
	SiftScopeAbsorbedCell *v;
	uint32		n,
				cap;
} PartCells;

/* The cells the settled column deltas of the part of a slot leave, false when one is not a plain measure or the part has no chain */
static bool
read_part(SiftF2ScopeParts *p, SiftF2ScopeSlot *s, SiftXidHorizonCache *now, PartCells *out)
{
	const uint32 ng = sift_f2s_slot_part(p, s)->hdr.ngranules;
	SiftColDeltaChain chain;
	SiftColDeltaOps ops;
	SiftColDeltaPartMap *map;
	const char *why = NULL;
	bool		countable = true;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, read_part_visits, count));
	if (!part_chain(p->rel, slot_entry(p, s), p->mr.version, s->part_gen, &chain))
		return false;
	sift_col_delta_ops_make(&ops, now, settled_rec);
	map = sift_col_delta_build_part_map(&chain, s->part_gen, ng, &ops, &why, NULL);
	if (why != NULL)
		SIFT_SEG_CORRUPT(p->rel, s->part_gen, "%s", why);
	for (uint32 g = 0; map != NULL && countable && g < ng; g++)
	{
		SiftColDeltaPatchIter it;

		sift_col_delta_patches_all(&it, sift_col_delta_gran_map(map, g));
		for (const SiftColDeltaPatch *pt; countable && (pt = sift_col_delta_patch_next(&it)) != NULL;)
		{
			if (pt->attnum == SIFT_CD_ATT_TID_REMAP)
				continue;
			if (out->n == out->cap)
				out->v = sift_scope_grow_array(out->v, &out->cap, sizeof(*out->v), "scope counted cells");
			countable = counted_cell(p, g, pt, &out->v[out->n++]);
		}
	}
	if (map != NULL)
		sift_col_delta_part_map_free(map);
	return countable;
}

/* The rows (granule << 16 | row) whose cells differ between was (nw) and now (nn), both in order */
static uint64 *
moved_rows(const SiftScopeAbsorbedCell *was, uint32 nw, const SiftScopeAbsorbedCell *now, uint32 nn, uint32 *n)
{
	uint64	   *rows = NULL;
	uint32		cap = 0;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, moved_rows_visits, count));
	*n = 0;
	for (uint32 i = 0, j = 0; i < nw || j < nn;)
	{
		const int	cmp = i == nw ? 1 : j == nn ? -1 : was[i].granule != now[j].granule ? (was[i].granule < now[j].granule ? -1 : 1) :
			was[i].attnum != now[j].attnum ? (was[i].attnum < now[j].attnum ? -1 : 1) : (was[i].row > now[j].row) - (was[i].row < now[j].row);
		const SiftScopeAbsorbedCell *c = cmp <= 0 ? &was[i] : &now[j];

		if (cmp != 0 || was[i].flags != now[j].flags || was[i].val != now[j].val)
		{
			if (*n == cap)
				rows = sift_scope_grow_array(rows, &cap, sizeof(*rows), "scope moved rows");
			rows[(*n)++] = (uint64) c->granule << 16 | c->row;
		}
		i += cmp <= 0;
		j += cmp >= 0;
	}
	return rows;
}

/*
 * The cells the summary a refresh writes (a) counts: of each part it holds, those the column deltas whose writers committed before horizon
 * leave when each is a plain measure, else those the old summary counts. The rows whose cells change move (sift_f2s_moved).
 */
void
sift_f2s_absorb_deltas(SiftF2ScopeParts *p, SiftScopeAbsorbed *a, FullTransactionId horizon, SiftScopeRowHits *hits)
{
	SiftXidHorizonCache *now = palloc(sizeof(*now));
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope counted cells");

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, f2s_absorb_deltas_visits, count));
	sift_xid_horizon_init(now, horizon);
	for (int i = 0; i < p->n; i++)
	{
		SiftF2ScopeSlot *s = &p->s[i];
		const SiftScopeAbsorbedDelta *old = sift_scope_absorbed_delta(p->absorbed_old, s->part_gen);
		PartCells	pc = {0};
		MemoryContext was = MemoryContextSwitchTo(cx);
		bool		countable;
		uint64	   *moved;
		uint32		nmoved;

		if (s->part_gen == 0 || s->pruned)
		{
			MemoryContextSwitchTo(was);
			continue;
		}
		(void) sift_f2s_slot_phys(p, s, p->sc->member_leaf);
		countable = read_part(p, s, now, &pc) && s->map == NULL;
		MemoryContextSwitchTo(was);
		a->seen = horizon;
		if (countable)
		{
			moved = moved_rows(old != NULL ? p->absorbed_old->cells + old->off : NULL, old != NULL ? (uint32) old->n : 0, pc.v, pc.n, &nmoved);
			if (nmoved > 0)
			{
				sift_scope_absorbed_set_cells(a, s->part_gen, pc.v, pc.n);
				sift_f2s_moved(p, s, moved, nmoved, hits);
				pfree(moved);
			}
		}
		MemoryContextReset(cx);
	}
	MemoryContextDelete(cx);
	pfree(now);
}

/*
 * The partition has column deltas of the measures of bloom that a refresh after the one that wrote the summary (a) has not read, some settled: those of the
 * pages from the newest back to the first all of whose writers precede the horizon that refresh had. In-place appends widen the newest
 * page before the anchor, so the pages say it and the anchor does not.
 */
static bool
deltas_unread(Relation rel, const SiftPartitionEntry *e, uint64 version, const SiftScopeAbsorbed *a, FullTransactionId horizon, uint64 bloom)
{
	SiftPartTailView tv;
	SiftColDeltaDiskReader disk = {.rel = rel,.part_id = (uint32) e->part_id,.snap_manifest_ver = version};
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&disk);
	PGAlignedBlock page;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, f2s_deltas_unread_visits, count));
	sift_part_tail_read(rel, e, &tv);
	if (!tv.has_col_delta)
		return false;
	for (BlockNumber blk = sift_col_delta_data_head(&disk, &tv); BlockNumberIsValid(blk);)
	{
		const char *why = reader.read(reader.ctx, blk, page.data);
		const SiftColDeltaPageData *h = sift_col_delta_page_hdr(page.data);

		if (why == NULL)
			why = sift_col_delta_page_check(page.data);
		if (why != NULL)
			SIFT_CORRUPT(rel, "%s (block %u).", why, blk);
		if (FullTransactionIdIsValid(a->seen) && FullTransactionIdPrecedes(h->max_xid, a->seen))
			return false;
		if ((h->attnum_bloom & bloom) != 0 && FullTransactionIdPrecedes(h->min_xid, horizon))
			return true;
		blk = h->prev_blk;
	}
	return false;
}

/* The partitions of mr with settled column deltas of the measures of the scope the summary (old) has not read go to the absorbing ones of d */
void
sift_f2s_diff_deltas(Relation rel, const SiftF2Store *store, const SiftF2ScopeCfg *sc, const SiftScopeMeta *old, const SiftManifestRead *mr, SiftF2PartDiff *d)
{
	const uint64 bloom = counted_bloom(store, sc, old);
	SiftScopeAbsorbed a;
	FullTransactionId horizon;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, f2s_diff_deltas_visits, count));
	if (!sift_f2s_absorbs(old->hdr.flags) || !sift_f24_ext_write_allowed() || bloom == 0)
		return;
	sift_scope_absorbed_read(&old->absorbed, &a);
	horizon = sift_horizon(rel);
	d->absorbing = repalloc_array(d->absorbing, uint64, d->nabsorbing + mr->n);
	for (int k = 0; k < mr->n; k++)
		if (deltas_unread(rel, &mr->entries[k], mr->version, &a, horizon, bloom))
		{
			d->delta_partitions++;
			d->absorbing[d->nabsorbing++] = mr->entries[k].part_id;
		}
	d->nabsorbing = sift_u64_sort_dedup(d->absorbing, d->nabsorbing);
}

/* A summary (meta) of index that absorbs settled column deltas or deletes has unread ones in the partitions of the plan */
bool
sift_f2s_plan_deltas_unread(Relation base, Relation index, const SiftScopeMeta *meta, const SiftPlanSnapshot *plan, uint64 min_absorb)
{
	const SiftScopeStorage storage = {.base = base,.summaries = index};
	const SiftF2Store *store = sift_f2_store_open(base);
	const FullTransactionId horizon = sift_horizon(base);
	SiftF2ScopeCfg cfg;
	SiftScopeAbsorbed a;
	uint64		bloom;
	bool		unread = false;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, plan_deltas_unread_visits, count));
	if (!sift_f2s_absorbs(meta->hdr.flags) || !sift_f24_ext_write_allowed())
		return false;
	sift_f2s_storage_cfg(&storage, store, 0, &cfg);
	bloom = counted_bloom(store, &cfg, meta);
	sift_scope_absorbed_read(&meta->absorbed, &a);
	for (int i = 0; i < plan->npartitions && !unread && bloom != 0; i++)
		unread = deltas_unread(base, &plan->partitions[i], plan->manifest_version, &a, horizon, bloom);
	if (!unread && min_absorb > 0 && plan->total_dead > 0 && plan->partlists != NULL)
	{
		SiftGenMap	named = {0};
		bool		have_named = false;
		uint64		absorbable = 0;

		for (int i = 0; i < plan->npartitions && absorbable < min_absorb; i++)
		{
			if (plan->partitions[i].total_dead == 0)
				continue;
			for (int j = 0; j < plan->partlists[i].nparts && absorbable < min_absorb; j++)
			{
				const SiftPartDesc *d = &plan->partlists[i].parts[j];
				uint64		rows;
				uint32		at;

				if (!sift_f2s_part_at_watermark(d, meta->hdr.flags))
					continue;
				rows = sift_f2s_absorbable_rows(d, &a, horizon);
				if (rows == 0)
					continue;
				if (!have_named)
				{
					sift_f2s_meta_map(meta, &named);
					have_named = true;
				}
				if (sift_f2s_gen_map_find(&named, d->part_gen, &at))
					absorbable += rows;
			}
		}
		if (have_named)
		{
			if (named.gen != NULL)
				pfree(named.gen);
			if (named.val != NULL)
				pfree(named.val);
		}
		unread = absorbable >= min_absorb;
	}
	return unread;
}
