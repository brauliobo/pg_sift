/*
 * col/f2/col_delta/idx.c - the column delta chain of a sift_col index: records, address changes, the patch of a granule (col/f2/col_delta/idx.h). No server call.
 */
#include "postgres.h"

#include "col/f2/col_delta/idx.h"
#include "col/f2/pred/pred.h"
#include "core/damage.h"
#include "core/hash.h"
#include "core/f2/col_delta/batch_enc.h"

/* ---- the records ---- */

uint8
sift_cdi_time_flags(const int *time_cols, const int16 *leaf, int nleaf)
{
	uint8		flags = 0;

	for (int i = 0; i < nleaf; i++)
	{
		flags |= time_cols[0] == leaf[i] + 1 ? SIFT_CDENT_FLAG_HAS_TIME0 : 0;
		flags |= time_cols[1] == leaf[i] + 1 ? SIFT_CDENT_FLAG_HAS_TIME1 : 0;
	}
	return flags;
}

uint32
sift_cdi_encode(uint8 *dst, uint32 cap, const SiftColDeltaTarget *target, TransactionId xmin, CommandId cid, bool subxid, uint8 time_flags, uint64 new_tid, const SiftCellKind *kinds,
				const int16 *leaf, const SiftCell *cell, const bool *key_absent, int nleaf)
{
	SiftColDeltaCol cols[SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR];
	uint8		flags = SIFT_CDENT_FLAG_LEAF_ADDR | time_flags | (subxid ? SIFT_CDENT_FLAG_SUBXID : 0);
	int			n = 0;

	if (nleaf + 1 > SIFT_COL_DELTA_MAX_COLS_LEAF_ADDR)
		return 0;
	cols[n++] = (SiftColDeltaCol) {.attnum = SIFT_CD_ATT_TID_REMAP,.kind = SIFT_CELL_INT,.cell = {.i = (int64) new_tid}};
	for (int i = 0; i < nleaf; i++)
	{
		cols[n++] = (SiftColDeltaCol) {.attnum = (int16) (leaf[i] + 1),.kind = kinds[leaf[i]],.cell = cell[i],.key_absent = key_absent != NULL && key_absent[i]};
		if (cell[i].tag != 0)
			flags |= SIFT_CDENT_FLAG_TAG_BYTE;
	}
	return sift_col_delta_encode(dst, cap, target, xmin, cid, flags, cols, n);
}

/* ---- the address changes of a chain ---- */

static int
slot_cmp(const void *a, const void *b)
{
	const SiftCdRemap *x = a,
			   *y = b;

	if (x->part_gen != y->part_gen)
		return x->part_gen < y->part_gen ? -1 : 1;
	if (x->granule_id != y->granule_id)
		return x->granule_id < y->granule_id ? -1 : 1;
	return (x->row > y->row) - (x->row < y->row);
}

static int
new_cmp(const void *a, const void *b)
{
	const SiftCdRemap *x = a,
			   *y = b;

	if (x->new_tid != y->new_tid)
		return x->new_tid < y->new_tid ? -1 : 1;
	return (x->seq > y->seq) - (x->seq < y->seq);
}

static int
seen_cmp(const void *a, const void *b)
{
	const SiftCdRemap *x = a,
			   *y = b;
	int			c = slot_cmp(x, y);

	return c != 0 ? c : (x->seq > y->seq) - (x->seq < y->seq);
}

static uint32
slot_home(const SiftCdRemapMap *m, uint64 part_gen, uint32 granule_id, uint16 row)
{
	return (uint32) (sift_fmix64(part_gen * SIFT_FIB64 + ((uint64) granule_id << 16 | row)) & m->ht_mask);
}

static uint32
new_home(const SiftCdRemapMap *m, uint64 tid)
{
	return (uint32) (sift_fmix64(tid) & m->ht_mask);
}

/* The summary of the changes [first, first + n) of slot: added to sums */
static void
summary_add(SiftCdSummary *s, const SiftCdRemap *r, int at)
{
	BlockNumber blk = (BlockNumber) (r->new_tid >> 16);

	if (s->n == 0)
		*s = (SiftCdSummary) {.part_gen = r->part_gen,.granule_id = s->granule_id,.blk_min = blk,.blk_max = blk,.first = at};
	s->blk_min = Min(s->blk_min, blk);
	s->blk_max = Max(s->blk_max, blk);
	s->blk_bloom |= sift_tid_block_bit(r->new_tid);
	s->n++;
}

/* The hashes of the two orders and the sums of each part and of each granule, in the one pass that slot allows */
static void
remap_index(SiftCdRemapMap *m)
{
	uint32		cap = 64;

	m->parts = palloc(m->n * sizeof(SiftCdSummary));
	m->grans = palloc(m->n * sizeof(SiftCdSummary));
	for (int i = 0; i < m->n; i++)
	{
		const SiftCdRemap *r = &m->slot[i];

		if (m->nparts == 0 || m->parts[m->nparts - 1].part_gen != r->part_gen)
			m->parts[m->nparts++] = (SiftCdSummary) {0};
		if (m->ngrans == 0 || m->grans[m->ngrans - 1].part_gen != r->part_gen || m->grans[m->ngrans - 1].granule_id != r->granule_id)
			m->grans[m->ngrans++] = (SiftCdSummary) {.granule_id = r->granule_id};
		summary_add(&m->parts[m->nparts - 1], r, i);
		summary_add(&m->grans[m->ngrans - 1], r, i);
	}
	if (m->n <= SIFT_CD_REMAP_HASH_MIN)
		return;
	while (cap < 2 * (uint32) m->n)
		cap *= 2;
	m->ht_mask = cap - 1;
	m->slot_ht = palloc0(cap * sizeof(uint32));
	m->new_ht = palloc0(cap * sizeof(uint32));
	for (int i = 0; i < m->n; i++)
	{
		uint32		h = slot_home(m, m->slot[i].part_gen, m->slot[i].granule_id, m->slot[i].row);

		while (m->slot_ht[h] != 0)
			h = (h + 1) & m->ht_mask;
		m->slot_ht[h] = i + 1;
		h = new_home(m, m->by_new[i].new_tid);
		while (m->new_ht[h] != 0)
			h = (h + 1) & m->ht_mask;
		m->new_ht[h] = i + 1;
	}
}

SiftCdRemapMap *
sift_cd_remap_build(const SiftColDeltaChain *chain, const SiftColDeltaOps *ops)
{
	SiftCdRemap *v = NULL;
	int			n = 0,
				cap = 0,
				m = 0;
	uint32		seq = 0;
	SiftCdRemapMap *map;

	for (int i = 0; i < chain->npages; i++)
	{
		const char *page = sift_col_delta_chain_page(chain, i);
		SiftColDeltaRecs recs;
		SiftColDeltaEntryHdr h;
		const uint8 *rec;

		sift_col_delta_recs_init(&recs, sift_col_delta_page_first(page), sift_col_delta_page_end(page));
		while (sift_col_delta_recs_next(&recs, &rec, &h))
		{
			SiftColDeltaPatch col;

			if ((h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) != 0 && h.ncols > 0 && ops->visible(ops->ctx, h.xmin, h.cid) &&
				sift_col_delta_decode_col(rec + sizeof(h), rec + h.rec_bytes, &col) != NULL && col.attnum == SIFT_CD_ATT_TID_REMAP)
			{
				if (n == cap)
				{
					cap = Max(16, cap * 2);
					v = v != NULL ? repalloc(v, cap * sizeof(SiftCdRemap)) : palloc(cap * sizeof(SiftCdRemap));
				}
				v[n++] = (SiftCdRemap) {h.part_gen, h.granule_id, h.row_ordinal, (uint64) col.val.i, seq};
			}
			seq++;
		}
	}
	if (n == 0)
		return NULL;
	qsort(v, n, sizeof(SiftCdRemap), seen_cmp);
	map = palloc0(sizeof(SiftCdRemapMap));
	map->slot = palloc(n * sizeof(SiftCdRemap));
	for (int i = 0; i < n; i++)
		if (i + 1 == n || slot_cmp(&v[i], &v[i + 1]) != 0)
			map->slot[m++] = v[i];
	map->n = m;
	map->by_new = memcpy(palloc(m * sizeof(SiftCdRemap)), map->slot, m * sizeof(SiftCdRemap));
	qsort(map->by_new, m, sizeof(SiftCdRemap), new_cmp);
	pfree(v);
	remap_index(map);
	return map;
}

void
sift_cd_remap_free(SiftCdRemapMap *m)
{
	if (m == NULL)
		return;
	pfree(m->slot);
	pfree(m->by_new);
	pfree(m->parts);
	pfree(m->grans);
	if (m->slot_ht != NULL)
	{
		pfree(m->slot_ht);
		pfree(m->new_ht);
	}
	pfree(m);
}

/* The last entry of by_new that has the address: the row the heap gave it to most recently */
static const SiftCdRemap *
latest_by_new(const SiftCdRemapMap *m, uint64 tid)
{
	int			a = 0,
				b = m->n;

	while (a < b)
	{
		int			mid = a + (b - a) / 2;

		if (m->by_new[mid].new_tid <= tid)
			a = mid + 1;
		else
			b = mid;
	}
	return a > 0 && m->by_new[a - 1].new_tid == tid ? &m->by_new[a - 1] : NULL;
}

/* The first entry of the slot-ordered array that is not before the place */
static int
slot_lower(const SiftCdRemapMap *m, const SiftCdRemap *key)
{
	int			a = 0,
				b = m->n;

	while (a < b)
	{
		int			mid = a + (b - a) / 2;

		if (slot_cmp(&m->slot[mid], key) < 0)
			a = mid + 1;
		else
			b = mid;
	}
	return a;
}

const SiftCdRemap *
sift_cd_remap_by_new(const SiftCdRemapMap *m, uint64 tid)
{
	const SiftCdRemap *latest = NULL;

	if (m == NULL)
		return NULL;
	if (m->new_ht == NULL)
		return latest_by_new(m, tid);
	for (uint32 h = new_home(m, tid); m->new_ht[h] != 0; h = (h + 1) & m->ht_mask)
		if (m->by_new[m->new_ht[h] - 1].new_tid == tid)
			latest = &m->by_new[m->new_ht[h] - 1];
	return latest;
}

uint64
sift_cd_remap_new_tid(const SiftCdRemapMap *m, uint64 part_gen, uint32 granule_id, uint16 row)
{
	SiftCdRemap key = {part_gen, granule_id, row, 0};
	int			i;

	if (m == NULL)
		return 0;
	if (m->slot_ht != NULL)
	{
		for (uint32 h = slot_home(m, part_gen, granule_id, row); m->slot_ht[h] != 0; h = (h + 1) & m->ht_mask)
			if (slot_cmp(&m->slot[m->slot_ht[h] - 1], &key) == 0)
				return m->slot[m->slot_ht[h] - 1].new_tid;
		return 0;
	}
	i = slot_lower(m, &key);
	return i < m->n && slot_cmp(&m->slot[i], &key) == 0 ? m->slot[i].new_tid : 0;
}

bool
sift_cd_remap_supersedes(const SiftCdRemapMap *m, uint64 part_gen, uint32 granule_id, uint16 row, uint64 raw_tid)
{
	uint64		now = sift_cd_remap_new_tid(m, part_gen, granule_id, row);

	return now != 0 && now != raw_tid;
}

/* The summary of the part or of the granule that the key is the place of, NULL when no change is there */
static const SiftCdSummary *
summary_find(const SiftCdSummary *v, int n, uint64 part_gen, uint32 granule_id)
{
	int			a = 0,
				b = n;

	while (a < b)
	{
		int			mid = a + (b - a) / 2;

		if (v[mid].part_gen < part_gen || (v[mid].part_gen == part_gen && v[mid].granule_id < granule_id))
			a = mid + 1;
		else
			b = mid;
	}
	return a < n && v[a].part_gen == part_gen && v[a].granule_id == granule_id ? &v[a] : NULL;
}

/* Whether a change of the summary lies in a block the map says is not all-visible: the summary says no for most, and the changes are walked for the rest */
static bool
summed_in_dirty(const SiftCdRemapMap *m, const SiftCdSummary *s, const SiftVmDirtySet *ds)
{
	if (s == NULL || !sift_vm_dirty_overlaps_bloom(ds, s->blk_min, s->blk_max, s->blk_bloom))
		return false;
	for (int i = s->first; i < s->first + s->n; i++)
		if (sift_vm_dirty_overlaps(ds, (BlockNumber) (m->slot[i].new_tid >> 16), (BlockNumber) (m->slot[i].new_tid >> 16)))
			return true;
	return false;
}

bool
sift_cd_remap_part_in_dirty(const SiftCdRemapMap *m, uint64 part_gen, const SiftVmDirtySet *ds)
{
	return m != NULL && summed_in_dirty(m, summary_find(m->parts, m->nparts, part_gen, 0), ds);
}

bool
sift_cd_remap_granule_in_dirty(const SiftCdRemapMap *m, uint64 part_gen, uint32 granule_id, const SiftVmDirtySet *ds)
{
	return m != NULL && summed_in_dirty(m, summary_find(m->grans, m->ngrans, part_gen, granule_id), ds);
}

void
sift_cd_remap_cursor_init(SiftCdRemapCursor *cur, const SiftCdRemapMap *rm, uint64 part_gen, uint32 granule_id)
{
	const SiftCdSummary *s = rm != NULL ? summary_find(rm->grans, rm->ngrans, part_gen, granule_id) : NULL;

	*cur = (SiftCdRemapCursor) {.rm = rm,.pos = s != NULL ? s->first : 0,.end = s != NULL ? s->first + s->n : 0};
}

void
sift_cd_remap_part_cursor_init(SiftCdRemapCursor *cur, const SiftCdRemapMap *rm, uint64 part_gen)
{
	const SiftCdSummary *s = rm != NULL ? summary_find(rm->parts, rm->nparts, part_gen, 0) : NULL;

	*cur = (SiftCdRemapCursor) {.rm = rm,.pos = s != NULL ? s->first : 0,.end = s != NULL ? s->first + s->n : 0};
}

uint64
sift_cd_remap_cursor_new_tid(SiftCdRemapCursor *cur, uint16 row)
{
	while (cur->pos < cur->end && cur->rm->slot[cur->pos].row < row)
		cur->pos++;
	return cur->pos < cur->end && cur->rm->slot[cur->pos].row == row ? cur->rm->slot[cur->pos].new_tid : 0;
}

/* ---- what a scan lays over a part ---- */

/* The arrays of a leaf's view copied, so that a patch is written over a copy: the tag array is made when the leaf had none. A leaf of a key-exists predicate has its key bits alone */
static void
copy_view(ColView *v, int n, MemoryContext cx)
{
	MemoryContext old = MemoryContextSwitchTo(cx);

	if (v->keyp != NULL)
		v->keyp = memcpy(palloc(Max(n, 1) * sizeof(bool)), v->keyp, n * sizeof(bool));
	if (v->isnull != NULL)
	{
		v->isnull = memcpy(palloc(Max(n, 1) * sizeof(bool)), v->isnull, n * sizeof(bool));
		v->tag = v->tag != NULL ? memcpy(palloc(Max(n, 1)), v->tag, n) : palloc0(Max(n, 1));
		if (v->kind == SIFT_CELL_INT)
			v->i = memcpy(palloc(Max(n, 1) * sizeof(int64)), v->i, n * sizeof(int64));
		else if (v->kind == SIFT_CELL_F8)
			v->f = memcpy(palloc(Max(n, 1) * sizeof(double)), v->f, n * sizeof(double));
		else if (v->dcode != NULL)
			v->dcode = memcpy(palloc(Max(n, 1) * sizeof(uint32)), v->dcode, n * sizeof(uint32));
		else
		{
			v->s = memcpy(palloc(Max(n, 1) * sizeof(char *)), v->s, n * sizeof(char *));
			v->slen = memcpy(palloc(Max(n, 1) * sizeof(uint32)), v->slen, n * sizeof(uint32));
		}
	}
	MemoryContextSwitchTo(old);
}

/* The code of the string in the dictionary (its strings are in byte order), or d->n when it holds none such */
static uint32
dict_code(const SiftGranuleDict *d, const char *s, uint32 len)
{
	uint32		lo = 0,
				hi = d->n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (sift_f2_str_cmp(d->bytes + d->off[mid], d->off[mid + 1] - d->off[mid], s, len) < 0)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < d->n && sift_f2_str_cmp(d->bytes + d->off[lo], d->off[lo + 1] - d->off[lo], s, len) == 0 ? lo : d->n;
}

/* The leaf as strings instead of codes: a patch wrote a string its dictionary does not hold */
static void
dict_to_strings(ColView *v, int n, MemoryContext cx)
{
	const char **s = MemoryContextAllocZero(cx, Max(n, 1) * sizeof(char *));
	uint32	   *slen = MemoryContextAllocZero(cx, Max(n, 1) * sizeof(uint32));

	for (int r = 0; r < n; r++)
		if (!v->isnull[r])
		{
			s[r] = v->dict->bytes + v->dict->off[v->dcode[r]];
			slen[r] = v->dict->off[v->dcode[r] + 1] - v->dict->off[v->dcode[r]];
		}
	v->s = s;
	v->slen = slen;
	v->dcode = NULL;
	v->dict = NULL;
}

/* A string patch of a leaf read as codes keeps the codes when the dictionary holds the string, as it does for most updates of a column of few values */
static void
put_str(ColView *v, int r, bool isnull, const SiftColDeltaPatch *p, int n, MemoryContext cx)
{
	if (v->dcode != NULL)
	{
		uint32		code = isnull ? 0 : dict_code(v->dict, p->val.s, p->vlen);

		if (code < v->dict->n)
		{
			((uint32 *) v->dcode)[r] = code;
			return;
		}
		dict_to_strings(v, n, cx);
	}
	((const char **) v->s)[r] = isnull ? NULL : p->val.s;
	((uint32 *) v->slen)[r] = isnull ? 0 : p->vlen;
}

static void
put_cell(ColView *v, const SiftColDeltaPatch *p, int n, MemoryContext cx)
{
	int			r = p->row_ordinal;
	bool		isnull = (p->flags & SIFT_CDCOL_IS_NULL) != 0;

	if (v->keyp != NULL)
		((bool *) v->keyp)[r] = (p->flags & SIFT_CDCOL_KEY_ABSENT) == 0;
	if (v->isnull == NULL)
		return;
	if (SIFT_CDCOL_KIND(p->flags) != v->kind)
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt column delta: a patch of leaf %d holds cell kind %d, the leaf holds %d", p->attnum, (int) SIFT_CDCOL_KIND(p->flags), (int) v->kind));
	((bool *) v->isnull)[r] = isnull;
	((uint8 *) v->tag)[r] = (p->flags & SIFT_CDCOL_HAS_TAG) != 0 ? p->tag : 0;
	if (v->kind == SIFT_CELL_INT)
		((int64 *) v->i)[r] = isnull ? 0 : p->val.i;
	else if (v->kind == SIFT_CELL_F8)
		((double *) v->f)[r] = isnull ? 0 : p->val.f;
	else
		put_str(v, r, isnull, p, n, cx);
}

/* A patch names a row of the granule (n rows) and a column, or the address of the row */
static void
patch_check(const SiftColDeltaPatch *p, int n)
{
	if (p->row_ordinal >= n || p->attnum < SIFT_CD_ATT_TID_REMAP)
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt column delta: a patch names row %u of a granule of %d rows, column %d", p->row_ordinal, n, p->attnum));
}

void
sift_cdi_remap_tids(const SiftColDeltaGranMap *gm, uint64 *tids, int n)
{
	SiftColDeltaPatchIter it;

	if (tids == NULL)
		return;
	sift_col_delta_patches_of(&it, gm, SIFT_CD_ATT_TID_REMAP);
	for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
	{
		patch_check(p, n);
		tids[p->row_ordinal] = (uint64) p->val.i;
	}
}

void
sift_cdi_patch_granule(const SiftColDeltaGranMap *gm, int ncols, ColView *views, uint64 *tids, int n, MemoryContext cx)
{
	bool	   *copied = MemoryContextAllocZero(cx, Max(ncols, 1));
	SiftColDeltaPatchIter it;

	sift_cdi_remap_tids(gm, tids, n);
	sift_col_delta_patches_all(&it, gm);
	for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
	{
		int			leaf = p->attnum - 1;

		patch_check(p, n);
		if (leaf >= 0 && leaf < ncols && (views[leaf].isnull != NULL || views[leaf].keyp != NULL))
		{
			if (!copied[leaf])
				copy_view(&views[leaf], n, cx);
			copied[leaf] = true;
			put_cell(&views[leaf], p, n, cx);
		}
	}
}

/* The leaves of the granule's patches that the scan prunes by, each once and ascending, as the patches are ascending by leaf: their exceptions; returns how many (at most ncols) */
static int
pruned_leaf_excs(const SiftColDeltaGranMap *gm, const bool *pruned_leaf, int ncols, SiftVariantExcSummary *out)
{
	SiftColDeltaPatchIter it;
	int			n = 0,
				last = -1;

	sift_col_delta_patches_all(&it, gm);
	for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
	{
		int			leaf = p->attnum - 1;

		if (leaf >= 0 && leaf < ncols && pruned_leaf[leaf] && leaf != last)
			out[n++] = (SiftVariantExcSummary) {.granule = gm->granule_id,.col = (uint16) leaf};
		last = leaf;
	}
	return n;
}

static int
exc_cmp(const SiftVariantExcSummary *a, const SiftVariantExcSummary *b)
{
	return a->granule != b->granule ? (a->granule < b->granule ? -1 : 1) : (a->col < b->col ? -1 : a->col > b->col);
}

/* exc is ascending by (granule, col), and so are the granules of the map and the patches of a granule: one merge keeps the result ascending, an exception both name once */
const SiftVariantExcSummary *
sift_cdi_exceptions(const SiftColDeltaPartMap *map, const SiftVariantExcSummary *exc, int nexc, const bool *pruned_leaf, int ncols, int *nout)
{
	SiftVariantExcSummary *out,
			   *cds;
	int			extra = 0,
				n = 0,
				i = 0;

	*nout = nexc;
	if (map == NULL)
		return exc;
	cds = palloc(Max(ncols, 1) * sizeof(SiftVariantExcSummary));
	for (uint32 gi = 0; gi < map->ndirty_granules; gi++)
		extra += pruned_leaf_excs(&map->grans[gi], pruned_leaf, ncols, cds);
	if (extra == 0)
	{
		pfree(cds);
		return exc;
	}
	out = palloc((nexc + extra) * sizeof(SiftVariantExcSummary));
	for (uint32 gi = 0; gi < map->ndirty_granules; gi++)
	{
		int			ncd = pruned_leaf_excs(&map->grans[gi], pruned_leaf, ncols, cds);

		for (int k = 0; k < ncd; k++)
		{
			int			c = 1;

			while (i < nexc && (c = exc_cmp(&exc[i], &cds[k])) < 0)
				out[n++] = exc[i++];
			if (i < nexc && c == 0)
				i++;
			out[n++] = cds[k];
		}
	}
	pfree(cds);
	while (i < nexc)
		out[n++] = exc[i++];
	*nout = n;
	return out;
}
