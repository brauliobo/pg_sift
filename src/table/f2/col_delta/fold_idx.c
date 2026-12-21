/*
 * table/f2/col_delta/fold_idx.c - the patches of a chain as the columns hold them now: the ones a compaction folds, gathered by part and granule in the one pass that classifies the chain
 * (table/f2/col_delta/fold.c), so that a granule finds its folds without reading the chain again; and a patch a numeric column took as a scaled integer before ALTER TABLE .. TYPE widened it,
 * as the numeric the column keeps now.
 */
#include "postgres.h"

#include "common/hashfn.h"
#include "core/bounds.h"

#include "col/f2/gbuf/gbuf.h"
#include "col/f2/part/granule_state.h"
#include "col/f2/store/schema.h"
#include "core/memtrack.h"
#include "core/f2/col_delta/batch_enc.h"
#include "table/f2/col_delta/col_delta.h"

#define FOLD_WIN_MAX_PATCHES	2048
#define FOLD_GRAN_TRACK_MAX		65536

typedef struct FoldPageInfo
{
	uint64		part_gen_bloom;
	uint32		glo;
	uint32		ghi;
} FoldPageInfo;

struct SiftColDeltaFoldIdx
{
	int			ngens;
	const uint64 *gens;			/* the parts rewritten, ascending */
	bool	   *has_part;
	uint32	   *ngranules;		/* one past the last granule a record folds into */
	uint32	   *gcap;
	uint32	  **gcount;			/* patches per granule up to min(ngranules, FOLD_GRAN_TRACK_MAX) */
	FoldPageInfo *pages;
	int			npages;
	uint8	   *fold_bits;		/* 1 bit per folded record seq */
	uint32		bits_cap;
	MemoryContext wcx;			/* per-window scratch + map, reset on window change */
	bool		has_win;
	bool		win_tid_only;
	int			win_gen;
	uint32		win_lo;
	uint32		win_hi;
	SiftColDeltaPartMap *win_map;
};

SiftColDeltaFoldIdx *
sift_col_delta_fold_idx_new(const uint64 *gens, int ngens, int npages)
{
	SiftColDeltaFoldIdx *x = palloc0(sizeof(SiftColDeltaFoldIdx));

	x->ngens = ngens;
	x->gens = gens;
	x->has_part = palloc0(sizeof(bool) * Max(ngens, 1));
	x->ngranules = palloc0(sizeof(uint32) * Max(ngens, 1));
	x->gcap = palloc0(sizeof(uint32) * Max(ngens, 1));
	x->gcount = palloc0(sizeof(uint32 *) * Max(ngens, 1));
	x->npages = npages;
	x->pages = palloc(sizeof(FoldPageInfo) * Max(npages, 1));
	for (int i = 0; i < npages; i++)
		x->pages[i] = (FoldPageInfo) {.glo = PG_UINT32_MAX};
	x->wcx = sift_mem_allocset_create(CurrentMemoryContext, "sift column delta fold window");
	return x;
}

static void
fold_bit_set(SiftColDeltaFoldIdx *x, uint32 seq)
{
	uint32		byte = seq >> 3;

	if (byte >= x->bits_cap)
	{
		uint32		ncap = Max(256, x->bits_cap);

		while (ncap <= byte)
			ncap = Min(ncap * 2, (uint32) MaxAllocSize);
		/* check-memory: allow 1 bit per folded record seq in the partition chain */
		x->fold_bits = x->fold_bits ? repalloc(x->fold_bits, ncap) : palloc(ncap);
		memset(x->fold_bits + x->bits_cap, 0, ncap - x->bits_cap);
		x->bits_cap = ncap;
	}
	x->fold_bits[byte] |= (uint8) (1U << (seq & 7));
}

static inline bool
fold_bit_test(const SiftColDeltaFoldIdx *x, uint32 seq)
{
	uint32		byte = seq >> 3;

	return byte < x->bits_cap && (x->fold_bits[byte] & (1U << (seq & 7))) != 0;
}

void
sift_col_delta_fold_idx_add(SiftColDeltaFoldIdx *x, int gen, int page, uint32 seq, const SiftColDeltaEntryHdr *h)
{
	x->has_part[gen] = true;
	x->ngranules[gen] = Max(x->ngranules[gen], h->granule_id + 1);
	fold_bit_set(x, seq);
	x->pages[page].part_gen_bloom |= sift_cd_part_bit(h->part_gen);
	x->pages[page].glo = Min(x->pages[page].glo, h->granule_id);
	x->pages[page].ghi = Max(x->pages[page].ghi, h->granule_id);
	if (h->granule_id < FOLD_GRAN_TRACK_MAX)
	{
		if (h->granule_id >= x->gcap[gen])
		{
			uint32		ncap = Max(16, x->gcap[gen]);

			while (ncap <= h->granule_id)
				ncap = Min(ncap * 2, FOLD_GRAN_TRACK_MAX);
			/* check-memory: allow patch counts per granule bounded by FOLD_GRAN_TRACK_MAX */
			x->gcount[gen] = x->gcount[gen] ? repalloc(x->gcount[gen], (Size) ncap * sizeof(uint32)) : palloc((Size) ncap * sizeof(uint32));
			memset(x->gcount[gen] + x->gcap[gen], 0, (Size) (ncap - x->gcap[gen]) * sizeof(uint32));
			x->gcap[gen] = ncap;
		}
		x->gcount[gen][h->granule_id] += h->ncols;
	}
}

bool
sift_col_delta_fold_idx_has_part(const SiftColDeltaFoldIdx *x, int gen)
{
	return x->has_part[gen];
}

int64
sift_col_delta_patch_bits(const SiftColDeltaPatch *p)
{
	if (p->flags & SIFT_CDCOL_IS_NULL)
		return 0;
	return SIFT_CDCOL_KIND(p->flags) == SIFT_CELL_STR ? (int64) hash_bytes_extended((const unsigned char *) p->val.s, p->vlen, 0) : p->val.i;
}

uint64
sift_col_delta_fold_idx_part_digest(SiftColDeltaFoldIdx *x, int gen, SiftColDeltaFoldPageFn page_fn, void *page_ctx, int npages, uint32 nrecords)
{
	uint64		digest = 0;

	sift_phase_visit(sift_resource_id(col_granule_refresh, fold_idx_part_digest_visits, count));
	for (uint32 g = 0; g < x->ngranules[gen]; g++)
	{
		const SiftColDeltaGranMap *gm = sift_col_delta_fold_idx_gran(x, gen, g, page_fn, page_ctx, npages, nrecords, false);
		SiftColDeltaPatchIter it;

		sift_col_delta_patches_all(&it, gm);
		for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
			if (p->attnum != SIFT_CD_ATT_TID_REMAP)
				digest += sift_col_delta_cell_digest(g, p->row_ordinal, p->attnum, p->flags, sift_col_delta_patch_bits(p));
	}
	return digest;
}

void
sift_col_delta_fold_idx_reset(SiftColDeltaFoldIdx *x)
{
	if (x == NULL)
		return;
	MemoryContextReset(x->wcx);
	x->has_win = false;
	x->win_map = NULL;
}

const SiftColDeltaGranMap *
sift_col_delta_fold_idx_gran(SiftColDeltaFoldIdx *x, int gen, uint32 granule_id, SiftColDeltaFoldPageFn page_fn, void *page_ctx, int npages, uint32 nrecords, bool tid_remap_only)
{
	uint32		win_hi,
				patches = 0;
	int			pages_lim = Min(npages, x->npages);
	MemoryContext old;
	SiftColDeltaCollector *c;

	if (granule_id >= x->ngranules[gen])
		return NULL;
	if (x->has_win && x->win_gen == gen && granule_id >= x->win_lo && granule_id < x->win_hi && (!x->win_tid_only || tid_remap_only))
	{
		if (x->win_map == NULL)
			return NULL;
		return sift_col_delta_gran_map(x->win_map, granule_id);
	}
	sift_col_delta_fold_idx_reset(x);
	win_hi = granule_id + 1;
	if (granule_id < x->gcap[gen])
	{
		patches = x->gcount[gen][granule_id];
		while (win_hi < x->ngranules[gen] && win_hi < x->gcap[gen] && patches + x->gcount[gen][win_hi] <= FOLD_WIN_MAX_PATCHES)
			patches += x->gcount[gen][win_hi++];
		if (patches == 0)
		{
			x->has_win = true;
			x->win_gen = gen;
			x->win_lo = granule_id;
			x->win_hi = win_hi;
			x->win_tid_only = tid_remap_only;
			return NULL;
		}
	}
	old = MemoryContextSwitchTo(x->wcx);
	c = sift_col_delta_collector_new();
	for (int i = 0; i < pages_lim; i++)
	{
		const FoldPageInfo *pi = &x->pages[i];
		uint32		first_seq,
					nrec,
					left;
		const char *pg;
		SiftColDeltaRecs recs;
		const uint8 *rec;
		SiftColDeltaEntryHdr h;

		if ((pi->part_gen_bloom & sift_cd_part_bit(x->gens[gen])) == 0 || pi->ghi < granule_id || pi->glo >= win_hi)
			continue;
		pg = page_fn(page_ctx, i, &first_seq, &nrec);
		sift_col_delta_recs_init(&recs, sift_col_delta_page_first(pg), sift_col_delta_page_end(pg));
		left = nrec;
		while (left > 0 && sift_col_delta_recs_next(&recs, &rec, &h))
		{
			uint32		seq = first_seq++;

			left--;
			if (seq >= nrecords)
				break;
			if (fold_bit_test(x, seq) && h.part_gen == x->gens[gen] && h.granule_id >= granule_id && h.granule_id < win_hi &&
				(!tid_remap_only || (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) != 0))
			{
				sift_col_delta_collector_set_cut(c, sift_col_delta_record_cut(pg, recs.p));
				sift_col_delta_collect_record(c, rec, &h);
			}
		}
	}
	x->win_map = sift_col_delta_part_map_take(c, x->gens[gen], win_hi);
	sift_col_delta_collector_free(c);
	MemoryContextSwitchTo(old);
	x->has_win = true;
	x->win_gen = gen;
	x->win_lo = granule_id;
	x->win_hi = win_hi;
	x->win_tid_only = tid_remap_only;
	if (x->win_map == NULL)
		return NULL;
	return sift_col_delta_gran_map(x->win_map, granule_id);
}

static int
cmp_col_digest_attnum(const void *a, const void *b)
{
	const SiftGranuleColDigest *da = (const SiftGranuleColDigest *) a;
	const SiftGranuleColDigest *db = (const SiftGranuleColDigest *) b;

	return (da->attnum > db->attnum) - (da->attnum < db->attnum);
}

bool
sift_col_delta_fold_idx_gran_state(SiftColDeltaFoldIdx *x, int gen, uint32 granule_id, SiftColDeltaFoldPageFn page_fn, void *page_ctx, int npages, uint32 nrecords, uint64 *delta_cut, uint64 *hash_lo, uint64 *hash_hi, SiftGranuleColDigest **cols_out, uint32 *ncols_out)
{
	const SiftColDeltaGranMap *gm = sift_col_delta_fold_idx_gran(x, gen, granule_id, page_fn, page_ctx, npages, nrecords, false);
	SiftColDeltaPatchIter it;
	SiftGranuleColDigest *cols = NULL;
	uint32		ncols = 0;
	uint32		cap = 0;
	uint64		h0 = 0, h1 = 0;
	bool		any = false;

	sift_phase_visit(sift_resource_id(col_granule_refresh, fold_idx_state_visits, count));
	*delta_cut = 0;
	*hash_lo = 0;
	*hash_hi = 0;
	if (cols_out != NULL)
		*cols_out = NULL;
	if (ncols_out != NULL)
		*ncols_out = 0;
	if (gm == NULL)
		return false;
	sift_col_delta_patches_all(&it, gm);
	for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
	{
		uint32		idx = ncols;

		if (p->attnum == SIFT_CD_ATT_TID_REMAP)
			continue;
		any = true;
		for (uint32 i = 0; i < ncols; i++)
			if (cols[i].attnum == p->attnum)
			{
				idx = i;
				break;
			}
		if (idx == ncols)
		{
			if (ncols == cap)
			{
				cap = cap == 0 ? 8 : cap * 2;
				cols = cols == NULL ? palloc_array(SiftGranuleColDigest, cap) : repalloc_array(cols, SiftGranuleColDigest, cap);
			}
			cols[ncols++] = (SiftGranuleColDigest) {
				.attnum = p->attnum,
				.hash_lo = SIFT_GSTATE_HASH_SEED0,
				.hash_hi = SIFT_GSTATE_HASH_SEED1
			};
		}
		sift_granule_state_digest_patch(&cols[idx].hash_lo, &cols[idx].hash_hi, p);
	}
	if (!any)
	{
		if (cols != NULL)
			pfree(cols);
		return false;
	}
	for (uint32 i = 0; i < ncols; i++)
	{
		sift_granule_state_digest_finish(true, &cols[i].hash_lo, &cols[i].hash_hi);
		h0 ^= cols[i].hash_lo;
		h1 ^= cols[i].hash_hi;
	}
	if (h0 == 0 && h1 == 0)
		h0 = 1;
	if (ncols > 1)
		qsort(cols, ncols, sizeof(SiftGranuleColDigest), cmp_col_digest_attnum);
	*delta_cut = gm->delta_cut;
	*hash_lo = h0;
	*hash_hi = h1;
	if (cols_out != NULL && ncols_out != NULL)
	{
		*cols_out = cols;
		*ncols_out = ncols;
	}
	else if (cols != NULL)
		pfree(cols);
	return true;
}

void
sift_col_delta_patch_widen(SiftColDeltaPatch *p, uint8 scale)
{
	bool		isnull = (p->flags & SIFT_CDCOL_IS_NULL) != 0;

	if (SIFT_CDCOL_KIND(p->flags) != SIFT_CELL_INT)
		return;
	if (!isnull)
	{
		const struct varlena *v = (const struct varlena *) DatumGetPointer(sift_f2_num64_datum(p->val.i, scale));

		p->val.s = (const char *) v;
		p->vlen = (uint16) VARSIZE_ANY(v);
	}
	p->flags = (uint8) ((p->flags & ~SIFT_CDCOL_KIND_MASK) | SIFT_CDCOL_PACK_FLAGS(false, SIFT_CELL_STR));
}

void
sift_col_delta_patch_widened(const SiftF2GranuleBuf *gb, int16 attnum, uint8 scale, bool *isnull, const char **s, uint32 *slen)
{
	SiftColDeltaPatchIter it;

	sift_col_delta_patches_of(&it, gb->patch != NULL ? gb->patch_arg : NULL, attnum);
	for (const SiftColDeltaPatch *at; (at = sift_col_delta_patch_next(&it)) != NULL;)
	{
		SiftColDeltaPatch p = *at;
		uint16		r = p.row_ordinal;

		sift_col_delta_patch_widen(&p, scale);
		isnull[r] = (p.flags & SIFT_CDCOL_IS_NULL) != 0;
		s[r] = isnull[r] ? NULL : memcpy(palloc(p.vlen), p.val.s, p.vlen);
		slen[r] = isnull[r] ? 0 : p.vlen;
	}
}
