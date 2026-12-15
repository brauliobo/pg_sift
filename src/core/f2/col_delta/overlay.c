/*
 * core/f2/col_delta/overlay.c - what one snapshot sees of a chain of column delta pages, laid over the columns a scan decodes (core/f2/col_delta/col_delta.h).
 *
 * A row's patches are read oldest to newest and the newest the snapshot sees of a column wins. A patch never decides whether a row exists: the deletion vector and the pending
 * deletes do, and a reader that does not see the row never asks for its patches. No server call: the snapshot is SiftColDeltaOps.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "utils/memutils.h"

#include "core/cachebudget.h"
#include "core/cmp.h"
#include "core/host.h"
#include "core/memtrack.h"
#include "core/f2/col_delta/batch_enc.h"
#include "core/f2/col_delta/col_delta.h"

/* ---- the map of a part ---- */

typedef struct Collected
{
	uint32		granule;
	uint32		seq;
	uint64		cut;
	SiftColDeltaPatch p;
} Collected;

static int
cell_cmp(uint32 granule_a, const SiftColDeltaPatch *a, uint32 granule_b, const SiftColDeltaPatch *b)
{
	if (granule_a != granule_b)
		return granule_a < granule_b ? -1 : 1;
	return sift_col_delta_cell_cmp(a, b);
}

static int
collected_cmp(const void *a, const void *b)
{
	const Collected *x = a,
			   *y = b;
	int			c = cell_cmp(x->granule, &x->p, y->granule, &y->p);

	return c != 0 ? c : x->seq < y->seq ? -1 : x->seq > y->seq;
}

static void
collected_sort_cmp(Collected *v, size_t n)
{
	qsort(v, n, sizeof(Collected), collected_cmp);
}

static inline int64
collected_key(const Collected *x)
{
	uint32		cell = ((uint32) (x->p.attnum - INT16_MIN) << 16) | x->p.row_ordinal;

	return (int64) ((uint64) x->granule << 32 | cell) ^ PG_INT64_MIN;
}

static inline void *
collected_alloc(size_t bytes)
{
	/* check-memory: allow overlay sort scratch sized by collected patches, freed when sort finishes */
	return MemoryContextAllocHuge(CurrentMemoryContext, bytes);
}

#define COLLECTED_ZERO(x) ((int64) 0)
#define COLLECTED_SEQ(x) ((x)->seq)
SIFT_DEFINE_RADIX_SORT(collected_sort, Collected, collected_key, COLLECTED_ZERO, COLLECTED_SEQ, collected_alloc, pfree, collected_sort_cmp)

static bool
same_cell(const Collected *a, const Collected *b)
{
	return cell_cmp(a->granule, &a->p, b->granule, &b->p) == 0;
}

#define COLLECT_STR_CHUNK	65536

typedef struct StrChunk
{
	struct StrChunk *next;
	Size		left;
	char	   *at;
} StrChunk;

struct SiftColDeltaCollector
{
	Collected  *v;
	uint64		n;
	uint64		cap;
	uint32		seq;
	uint64		cur_cut;
	uint64		tid_bloom;
	StrChunk   *strs;			/* the strings of the patches, copied off the page they were read from */
};

SiftColDeltaCollector *
sift_col_delta_collector_new(void)
{
	return palloc0(sizeof(SiftColDeltaCollector));
}

void
sift_col_delta_collector_free(SiftColDeltaCollector *c)
{
	while (c->strs != NULL)
	{
		StrChunk   *next = c->strs->next;

		pfree(c->strs);
		c->strs = next;
	}
	if (c->v != NULL)
		pfree(c->v);
	pfree(c);
}

uint64
sift_col_delta_collected(const SiftColDeltaCollector *c)
{
	return c->n;
}

static bool
is_string(const SiftColDeltaPatch *p)
{
	return SIFT_CDCOL_KIND(p->flags) == SIFT_CELL_STR && (p->flags & SIFT_CDCOL_IS_NULL) == 0;
}

static const char *
collector_keep(SiftColDeltaCollector *c, const char *s, Size len)
{
	char	   *dst;

	if (c->strs == NULL || c->strs->left < len)
	{
		Size		cap = Max((Size) COLLECT_STR_CHUNK, len);
		StrChunk   *k = palloc(sizeof(StrChunk) + cap);

		*k = (StrChunk) {.next = c->strs,.left = cap,.at = (char *) (k + 1)};
		c->strs = k;
	}
	dst = c->strs->at;
	memcpy(dst, s, len);
	c->strs->at += len;
	c->strs->left -= len;
	return dst;
}

static Collected *
collect_slot(SiftColDeltaCollector *c, const SiftColDeltaEntryHdr *h)
{
	Collected  *e;

	if (c->n == c->cap)
	{
		c->cap = Max((uint64) 64, c->cap * 2);
		/* check-memory: allow collector buffer for a partition's patches, freed once the part map takes or drops it */
		c->v = c->v != NULL ? repalloc_huge(c->v, sizeof(Collected) * (Size) c->cap) : MemoryContextAllocHuge(CurrentMemoryContext, sizeof(Collected) * (Size) c->cap);
	}
	e = &c->v[c->n++];
	e->granule = h->granule_id;
	e->seq = c->seq;
	e->cut = c->cur_cut;
	return e;
}

static void
collect_done(SiftColDeltaCollector *c, const SiftColDeltaEntryHdr *h)
{
	c->seq++;
	c->tid_bloom |= sift_cd_tid_bit(sift_col_delta_hdr_tid(h));
}

/* Reverse page walks retain the on-disk order of visible versions. Both the
 * page depth and the number of rows on a page fit in sixteen bits. */
void
sift_col_delta_collector_page(SiftColDeltaCollector *c, uint16 depth)
{
	c->seq = (uint32) depth << 16;
}

void
sift_col_delta_collector_set_cut(SiftColDeltaCollector *c, uint64 cut)
{
	c->cur_cut = cut;
}

void
sift_col_delta_collect_record(SiftColDeltaCollector *c, const uint8 *rec, const SiftColDeltaEntryHdr *h)
{
	const uint8 *p = rec + sizeof(*h),
			   *end = rec + h->rec_bytes;

	for (int k = 0; k < h->ncols; k++)
	{
		Collected  *e = collect_slot(c, h);

		p = sift_col_delta_decode_col(p, end, &e->p);
		SIFT_INVARIANT(p != NULL, "a column delta page was read before it was checked");
		if (is_string(&e->p))
			e->p.val.s = collector_keep(c, e->p.val.s, e->p.vlen);
		e->p.row_ordinal = h->row_ordinal;
	}
	collect_done(c, h);
}

static void
collect_batch_row(SiftColDeltaCollector *c, const SiftColDeltaRecs *recs, const SiftColDeltaEntryHdr *h)
{
	for (int k = 0; k < h->ncols; k++)
	{
		Collected  *e = collect_slot(c, h);

		sift_col_delta_recs_patch(recs, k, &e->p);
		if (is_string(&e->p))
			e->p.val.s = collector_keep(c, e->p.val.s, e->p.vlen);
	}
	collect_done(c, h);
}

static void
collect_entry(SiftColDeltaCollector *c, const uint8 *p, const SiftColDeltaEntryHdr *h)
{
	SiftColDeltaRecs recs;
	SiftColDeltaEntryHdr row;
	const uint8 *rec;

	if ((h->flags & SIFT_CDENT_FLAG_BATCH) == 0)
	{
		sift_col_delta_collect_record(c, p, h);
		return;
	}
	sift_col_delta_recs_init_hdrs(&recs, p, p + h->rec_bytes);
	while (sift_col_delta_recs_next(&recs, &rec, &row))
	{
		if (rec != NULL)
			sift_col_delta_collect_record(c, rec, &row);
		else
			collect_batch_row(c, &recs, &row);
	}
}

uint32
sift_col_delta_page_cut(const char *page, uint32 from_used, uint64 part_gen, bool (*keep) (void *ctx, TransactionId xmin), void *ctx)
{
	const uint8 *data = (const uint8 *) SiftPageGetData(page);
	const uint8 *p = from_used > 0 ? data + from_used : sift_col_delta_page_first(page);
	const uint8 *end = sift_col_delta_page_end(page);

	if (part_gen != 0 && (sift_col_delta_page_hdr(page)->part_gen_bloom & sift_cd_part_bit(part_gen)) == 0)
		return SiftPageGetUsed(page);
	for (SiftColDeltaEntryHdr h; p < end; p += h.rec_bytes)
	{
		memcpy(&h, p, sizeof(h));
		if ((part_gen == 0 || h.part_gen == part_gen) && !keep(ctx, h.xmin))
			return (uint32) (p - data);
	}
	return SiftPageGetUsed(page);
}

bool
sift_col_delta_collect_page(SiftColDeltaCollector *c, const char *page, uint32 from_used, uint32 to_used, uint64 part_gen, uint32 ngranules, uint32 granule, const SiftColDeltaOps *ops, const char **why)
{
	const uint8 *data = (const uint8 *) SiftPageGetData(page);
	const uint8 *p = from_used > 0 ? data + from_used : sift_col_delta_page_first(page);
	const uint8 *end = data + to_used;

	if ((sift_col_delta_page_hdr(page)->part_gen_bloom & sift_cd_part_bit(part_gen)) == 0)
		return true;
	for (SiftColDeltaEntryHdr h; p < end; p += h.rec_bytes)
	{
		memcpy(&h, p, sizeof(h));
		if (h.part_gen != part_gen || !ops->visible(ops->ctx, h.xmin, h.cid))
			continue;
		if (h.granule_id >= ngranules)
		{
			*why = "a column delta record names a granule the part does not have";
			return false;
		}
		if (granule != PG_UINT32_MAX && h.granule_id != granule)
			continue;
		sift_col_delta_collector_set_cut(c, sift_col_delta_record_cut(page, p + h.rec_bytes));
		collect_entry(c, p, &h);
	}
	return true;
}

void
sift_col_delta_collect_page_by_gen(const char *page, uint32 from_used, uint32 to_used, const SiftColDeltaOps *ops, SiftColDeltaCollectorForGen for_gen, void *ctx)
{
	const uint8 *data = (const uint8 *) SiftPageGetData(page);
	const uint8 *p = from_used > 0 ? data + from_used : sift_col_delta_page_first(page);
	const uint8 *end = data + to_used;

	for (SiftColDeltaEntryHdr h; p < end; p += h.rec_bytes)
	{
		SiftColDeltaCollector *c;

		memcpy(&h, p, sizeof(h));
		if (!ops->visible(ops->ctx, h.xmin, h.cid))
			continue;
		c = for_gen(ctx, h.part_gen, h.granule_id);
		if (c != NULL)
		{
			sift_col_delta_collector_set_cut(c, sift_col_delta_record_cut(page, p + h.rec_bytes));
			collect_entry(c, p, &h);
		}
	}
}

static bool
collected_sorted(const Collected *v, uint64 n)
{
	for (uint64 i = 1; i < n; i++)
		if (collected_cmp(&v[i - 1], &v[i]) > 0)
			return false;
	return true;
}

/* The patches sorted and each (granule, attribute, row) once, the newest: the records of one statement come in the order of the rows it read, which is the order of the map */
static uint64
latest_only(Collected *v, uint64 n)
{
	uint64		kept = 0;

	if (!collected_sorted(v, n))
	{
		if (n <= 4096)
			collected_sort_cmp(v, n);
		else
			collected_sort(v, n);
	}
	for (uint64 i = 0; i < n; i++)
	{
		if (kept > 0 && same_cell(&v[kept - 1], &v[i]))
			v[kept - 1] = v[i];
		else
			v[kept++] = v[i];
	}
	return kept;
}

/* The strings of the patches copied where the map holds them: what they pointed into (the pages of a chain, the pool of another map) can go */
static void
own_strings(SiftColDeltaPartMap *m)
{
	Size		total = 0,
				at = 0;

	for (uint64 i = 0; i < m->npatches; i++)
		total += is_string(&m->patch_pool[i]) ? m->patch_pool[i].vlen : 0;
	if (total == 0)
		return;
	/* check-memory: allow string pool for a partition's delta map under the mapcache budget */
	m->strpool = MemoryContextAllocHuge(CurrentMemoryContext, total);
	for (uint64 i = 0; i < m->npatches; i++)
	{
		SiftColDeltaPatch *p = &m->patch_pool[i];

		if (!is_string(p))
			continue;
		memcpy(m->strpool + at, p->val.s, p->vlen);
		p->val.s = m->strpool + at;
		at += p->vlen;
	}
}

/* The pool of the map cut to its patches, the granules pointed at their place in it (they follow one another in it) */
static void
shrink_pool(SiftColDeltaPartMap *m)
{
	uint64		at = 0;

	/* check-memory: allow shrinking collected array to exact patch count */
	m->patch_pool = repalloc_huge(m->patch_pool, sizeof(SiftColDeltaPatch) * (Size) m->npatches);
	for (uint32 g = 0; g < m->ndirty_granules; at += m->grans[g++].npatches)
		m->grans[g].patches = m->patch_pool + at;
}

/* The first of the n patches at or after (attnum, row) */
static const SiftColDeltaPatch *
first_not_before(const SiftColDeltaPatch *v, uint32 n, int16 attnum, int32 row)
{
	uint32		lo = 0,
				hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		const SiftColDeltaPatch *p = &v[mid];

		if (p->attnum < attnum || (p->attnum == attnum && p->row_ordinal < row))
			lo = mid + 1;
		else
			hi = mid;
	}
	return v + lo;
}

static void
map_put(SiftColDeltaPartMap *m, uint32 granule, const SiftColDeltaPatch *p, uint32 n, uint64 bloom, uint64 cut)
{
	SiftColDeltaGranMap *g;

	if (m->ndirty_granules == 0 || m->grans[m->ndirty_granules - 1].granule_id != granule)
	{
		g = &m->grans[m->ndirty_granules++];
		*g = (SiftColDeltaGranMap) {.granule_id = granule,.patches = &m->patch_pool[m->npatches]};
		m->granule_dirty_bits[granule / 64] |= UINT64CONST(1) << (granule % 64);
	}
	else
		g = &m->grans[m->ndirty_granules - 1];
	memcpy(m->patch_pool + m->npatches, p, sizeof(*p) * n);
	m->npatches += n;
	g->npatches += n;
	g->attnum_bloom |= bloom;
	if (cut > g->delta_cut)
		g->delta_cut = cut;
	m->dirty_attnum_bloom |= bloom;
	if (cut > m->delta_cut)
		m->delta_cut = cut;
}

/* The patches of the newest layers of a map, granule by granule, that a merge takes in */
typedef struct OldCells
{
	const SiftColDeltaPartMap *m;
	int			nlayers;
	uint32		g;
	SiftColDeltaPatchIter it;
	const SiftColDeltaPatch *p;	/* the next, of granule m->grans[g]; NULL: none left */
} OldCells;

static void sift_col_delta_patches_top(SiftColDeltaPatchIter *it, const SiftColDeltaGranMap *gm, int nlayers);

static void
old_next(OldCells *o)
{
	while ((o->p = sift_col_delta_patch_next(&o->it)) == NULL && ++o->g < o->m->ndirty_granules)
		sift_col_delta_patches_top(&o->it, &o->m->grans[o->g], o->nlayers);
}

static void
old_begin(OldCells *o, const SiftColDeltaPartMap *m, int nlayers)
{
	*o = (OldCells) {.m = m,.nlayers = nlayers};
	if (m == NULL || nlayers == 0 || m->ndirty_granules == 0)
		return;
	sift_col_delta_patches_top(&o->it, &m->grans[0], nlayers);
	old_next(o);
}

static void
put_old_before(SiftColDeltaPartMap *m, OldCells *o, const Collected *next)
{
	const SiftColDeltaGranMap *g = &o->m->grans[o->g];
	const SiftColDeltaPatch *end = o->p + 1;
	uint64		bloom = sift_cd_att_bit(o->p->attnum);

	if (o->it.n == 1)
	{
		end = o->it.end[0];
		if (next != NULL && next->granule == g->granule_id)
			end = first_not_before(o->p, end - o->p, next->p.attnum, next->p.row_ordinal);
		o->it.at[0] = end;
		bloom = g->attnum_bloom;
	}
	map_put(m, g->granule_id, o->p, end - o->p, bloom, g->delta_cut);
	old_next(o);
}

/* The own patches of the newest nlayers layers of the map */
static uint64
top_patches(const SiftColDeltaPartMap *m, int nlayers)
{
	uint64		n = 0;

	for (; m != NULL && nlayers-- > 0; m = m->under)
		n += m->npatches;
	return n;
}

/*
 * The map of the patches the newest nlayers layers of old show and of v (sorted, each cell once), the patches of v the newer; old may be NULL. in_place (no old): the patches are packed over v
 * itself, front to back (a patch is no longer than the Collected it is read from), and the map keeps that array, cut to them
 */
static SiftColDeltaPartMap *
map_of(const SiftColDeltaPartMap *old, int nlayers, Collected *v, uint64 nv, uint64 part_gen, uint32 ngranules, uint64 tid_bloom, bool in_place, bool strings)
{
	SiftColDeltaPartMap *m = palloc0(sizeof(SiftColDeltaPartMap));
	OldCells	o;
	uint64		nold = top_patches(old, nlayers);
	uint64		ni = 0;
	uint32		ngran_max = nv > 0;

	for (uint64 i = 1; i < nv; i++)
		ngran_max += v[i].granule != v[i - 1].granule;
	if (nold > 0)
		ngran_max += old->ndirty_granules;
	m->nlayers = 1;
	m->part_gen = part_gen;
	m->ngranules = ngranules;
	m->dirty_tid_bloom = tid_bloom | (old != NULL ? old->dirty_tid_bloom : 0);
	m->granule_dirty_bits = palloc0(sizeof(uint64) * ((ngranules + 63) / 64));
	/* check-memory: allow patch pool for a partition's delta map under the mapcache budget */
	m->patch_pool = in_place ? (SiftColDeltaPatch *) v : MemoryContextAllocHuge(CurrentMemoryContext, sizeof(SiftColDeltaPatch) * (Size) Max(nold + nv, 1));
	m->grans = palloc(sizeof(SiftColDeltaGranMap) * Max(ngran_max, 1));
	for (old_begin(&o, old, nlayers); o.p != NULL || ni < nv;)
	{
		int			c = o.p == NULL ? 1 : ni >= nv ? -1 : cell_cmp(old->grans[o.g].granule_id, o.p, v[ni].granule, &v[ni].p);

		if (c < 0)
			put_old_before(m, &o, ni < nv ? &v[ni] : NULL);
		else
		{
			SiftColDeltaPatch p = v[ni].p;

			map_put(m, v[ni].granule, &p, 1, sift_cd_att_bit(p.attnum), v[ni].cut);
			ni++;
			if (c == 0)
				old_next(&o);
		}
	}
	if (in_place)
		shrink_pool(m);
	if (strings)
		own_strings(m);
	return m;
}

/* The map laid over under, a shared map: its granules are those of both, each over the one of under it names, and under is held until the map goes */
static void
lay_over(SiftColDeltaPartMap *m, SiftColDeltaPartMap *under)
{
	SiftColDeltaGranMap *g = palloc(sizeof(SiftColDeltaGranMap) * Max(m->ndirty_granules + under->ndirty_granules, 1));
	uint32		i = 0,
				j = 0,
				n = 0;

	while (i < m->ndirty_granules || j < under->ndirty_granules)
	{
		const SiftColDeltaGranMap *u = j < under->ndirty_granules ? &under->grans[j] : NULL;
		bool		own = i < m->ndirty_granules && (u == NULL || m->grans[i].granule_id <= u->granule_id);

		g[n] = own ? m->grans[i++] : (SiftColDeltaGranMap) {.granule_id = u->granule_id};
		if (u != NULL && g[n].granule_id == u->granule_id)
		{
			g[n].under = u;
			g[n].attnum_bloom |= u->attnum_bloom;
			if (u->delta_cut > g[n].delta_cut)
				g[n].delta_cut = u->delta_cut;
			j++;
		}
		n++;
	}
	pfree(m->grans);
	m->grans = g;
	m->ndirty_granules = n;
	for (uint32 w = 0; w < (Min(m->ngranules, under->ngranules) + 63) / 64; w++)
		m->granule_dirty_bits[w] |= under->granule_dirty_bits[w];
	m->dirty_attnum_bloom |= under->dirty_attnum_bloom;
	m->dirty_tid_bloom |= under->dirty_tid_bloom;
	if (under->delta_cut > m->delta_cut)
		m->delta_cut = under->delta_cut;
	m->under = sift_col_delta_part_map_ref(under);
	m->nlayers = under->nlayers + 1;
}

/*
 * The new layer takes in the newest layers of old while its patches are no fewer than those of the next one and the merge frees that one (nothing else holds it), or while the layers would pass the
 * bound: the layers grow from the newest to the oldest, so that a patch is copied into a new layer a number of times that grows as the log of the patches, and a layer another holder keeps is copied
 * only when the bound leaves no room
 */
SiftColDeltaPartMap *
sift_col_delta_part_map_merge(SiftColDeltaPartMap *old, bool old_goes, SiftColDeltaCollector *c, uint64 part_gen, uint32 ngranules)
{
	uint64		n = latest_only(c->v, c->n);
	SiftColDeltaPartMap *under = old;
	uint64		size = n;
	int			taken = 0;
	bool		strings = c->strs != NULL;
	SiftColDeltaPartMap *m;

	for (bool frees = old_goes; under != NULL; under = under->under, taken++)
	{
		frees = frees && under->refcnt == 1;
		if (!(frees && size >= under->npatches) && under->nlayers < SIFT_COL_DELTA_MAP_LAYERS)
			break;
		size += under->npatches;
		strings |= under->strpool != NULL;
	}
	m = map_of(old, taken, c->v, n, part_gen, ngranules, c->tid_bloom, false, strings);
	if (under != NULL)
		lay_over(m, under);
	return m;
}

SiftColDeltaPartMap *
sift_col_delta_part_map_take(SiftColDeltaCollector *c, uint64 part_gen, uint32 ngranules)
{
	SiftColDeltaPartMap *m;

	if (c->n == 0)
		return NULL;
	m = map_of(NULL, 0, c->v, latest_only(c->v, c->n), part_gen, ngranules, c->tid_bloom, true, c->strs != NULL);
	c->v = NULL;
	c->n = c->cap = 0;
	return m;
}

SiftColDeltaPartMap *
sift_col_delta_build_part_map(SiftColDeltaChain *chain, uint64 part_gen, uint32 ngranules, const SiftColDeltaOps *ops,
							  const char **why, const SiftColDeltaMapObserver *observer)
{
	SiftColDeltaCollector *c = sift_col_delta_collector_new();
	SiftColDeltaPartMap *m = NULL;
	bool		ok = true;

	*why = NULL;
	for (int i = 0; i < chain->npages && ok; i++)
	{
		CHECK_FOR_INTERRUPTS();
		ok = sift_col_delta_collect_page(c, sift_col_delta_chain_page(chain, i), 0, SiftPageGetUsed(sift_col_delta_chain_page(chain, i)), part_gen, ngranules, PG_UINT32_MAX, ops, why);
	}
	if (ok && c->n > 0)
		m = sift_col_delta_part_map_take(c, part_gen, ngranules);
	if (observer != NULL)
	{
		if (observer->pages_read != NULL)
			*observer->pages_read += chain->npages;
		observer->before_release(observer->arg);
	}
	sift_col_delta_chain_free(chain);
	sift_col_delta_collector_free(c);
	return m;
}

SiftColDeltaPartMap *
sift_col_delta_build_gran_map_at_cut(SiftColDeltaChain *chain, uint64 part_gen, uint32 ngranules, uint32 granule,
									 uint64 max_cut, const SiftColDeltaOps *ops, const char **why)
{
	SiftColDeltaCollector *c = sift_col_delta_collector_new();
	SiftColDeltaPartMap *m = NULL;
	bool		ok = true;

	*why = NULL;
	for (int i = 0; i < chain->npages && ok; i++)
	{
		const char *page = sift_col_delta_chain_page(chain, i);
		const uint8 *p = sift_col_delta_page_first(page);
		const uint8 *end = sift_col_delta_page_end(page);

		CHECK_FOR_INTERRUPTS();
		if ((sift_col_delta_page_hdr(page)->part_gen_bloom & sift_cd_part_bit(part_gen)) == 0)
			continue;
		for (SiftColDeltaEntryHdr h; p < end; p += h.rec_bytes)
		{
			uint64		rec_cut;

			memcpy(&h, p, sizeof(h));
			if (h.part_gen != part_gen || !ops->visible(ops->ctx, h.xmin, h.cid))
				continue;
			if (h.granule_id >= ngranules)
			{
				*why = "a column delta record names a granule the part does not have";
				ok = false;
				break;
			}
			if (h.granule_id != granule)
				continue;
			rec_cut = sift_col_delta_record_cut(page, p + h.rec_bytes);
			if (rec_cut > max_cut)
				continue;
			sift_col_delta_collector_set_cut(c, rec_cut);
			collect_entry(c, p, &h);
		}
	}
	if (ok && c->n > 0)
		m = sift_col_delta_part_map_take(c, part_gen, ngranules);
	sift_col_delta_chain_free(chain);
	sift_col_delta_collector_free(c);
	return m;
}

void
sift_col_delta_part_map_free(SiftColDeltaPartMap *m)
{
	if (m == NULL)
		return;
	SIFT_INVARIANT(m->under == NULL, "a column delta part map that lies over a shared one was freed as one owner's");
	if (m->strpool != NULL)
		pfree(m->strpool);
	pfree(m->granule_dirty_bits);
	pfree(m->patch_pool);
	pfree(m->grans);
	pfree(m);
}

static MemoryContext pm_root = NULL;

MemoryContext
sift_col_delta_part_map_context(MemoryContext cx)
{
	return sift_cache_create_context_in(cx, "sift cache f2 column delta part map");
}

/* The map is built in its context under cx, so that an error frees it; it moves under the cache when it is complete and takes its first reference */
SiftColDeltaPartMap *
sift_col_delta_part_map_share(MemoryContext map_cx, SiftColDeltaPartMap *map)
{
	if (map == NULL)
	{
		MemoryContextDelete(map_cx);
		return NULL;
	}
	if (pm_root == NULL)
		pm_root = sift_cache_create_context("sift cache f2 column delta part maps");
	MemoryContextSetParent(map_cx, pm_root);
	map->cx = map_cx;
	map->refcnt = 1;
	map->bytes = MemoryContextMemAllocated(map_cx, true) + (map->under != NULL ? map->under->bytes : 0);
	return map;
}

void
sift_col_delta_part_map_unref(SiftColDeltaPartMap *map)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, col_delta_part_map_unref_visits, count));
	if (map == NULL)
		return;
	SIFT_INVARIANT(map->cx != NULL && map->refcnt > 0, "a column delta part map was given back more often than it was held");
	if (--map->refcnt == 1)
	{
		for (int i = 0; i < 2; i++)
			if (map->owners[i])
				sift_lru_release(map->owners[i]);
	}
	else if (map->refcnt == 0)
	{
		SiftColDeltaPartMap *under = map->under;
		Size		freed = map->bytes - (under != NULL ? under->bytes : 0);

		sift_cache_delete_context(map->cx);
		sift_mem_release_os(freed);
		sift_col_delta_part_map_unref(under);
	}
}

static void
unref_callback(void *arg)
{
	sift_col_delta_part_map_unref(arg);
}

void
sift_col_delta_part_map_hold_in(MemoryContext cx, SiftColDeltaPartMap *map)
{
	MemoryContextCallback *cb = MemoryContextAlloc(cx, sizeof(*cb));

	cb->func = unref_callback;
	cb->arg = sift_col_delta_part_map_ref(map);
	MemoryContextRegisterResetCallback(cx, cb);
}

const SiftColDeltaGranMap *
sift_col_delta_gran_map(const SiftColDeltaPartMap *m, uint32 granule_id)
{
	uint32		lo = 0,
				hi;

	if (m == NULL)
		return NULL;
	hi = m->ndirty_granules;
	if (granule_id >= m->ngranules || (m->granule_dirty_bits[granule_id / 64] & (UINT64CONST(1) << (granule_id % 64))) == 0)
		return NULL;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (m->grans[mid].granule_id < granule_id)
			lo = mid + 1;
		else
			hi = mid;
	}
	return &m->grans[lo];
}

/* ---- the patches of a column ---- */

/* The layers of the granule from the newest, at most nlayers, each the patches [lo(layer), hi(layer)) it has of the range */
static void
iter_init(SiftColDeltaPatchIter *it, const SiftColDeltaGranMap *gm, int nlayers, int16 attnum, bool all)
{
	it->n = 0;
	if (gm != NULL && !all && (gm->attnum_bloom & sift_cd_att_bit(attnum)) == 0)
		return;
	for (const SiftColDeltaGranMap *g = gm; g != NULL && nlayers-- > 0; g = g->under)
	{
		const SiftColDeltaPatch *lo = all ? g->patches : first_not_before(g->patches, g->npatches, attnum, 0);
		const SiftColDeltaPatch *hi = all ? g->patches + g->npatches : first_not_before(g->patches, g->npatches, attnum + 1, 0);

		if (lo == hi)
			continue;
		it->at[it->n] = lo;
		it->end[it->n++] = hi;
	}
}

void
sift_col_delta_patches_all(SiftColDeltaPatchIter *it, const SiftColDeltaGranMap *gm)
{
	iter_init(it, gm, SIFT_COL_DELTA_MAP_LAYERS, 0, true);
}

static void
sift_col_delta_patches_top(SiftColDeltaPatchIter *it, const SiftColDeltaGranMap *gm, int nlayers)
{
	iter_init(it, gm, nlayers, 0, true);
}

void
sift_col_delta_patches_of(SiftColDeltaPatchIter *it, const SiftColDeltaGranMap *gm, int16 attnum)
{
	iter_init(it, gm, SIFT_COL_DELTA_MAP_LAYERS, attnum, false);
}

/* The patch of the cell among the n, NULL when none */
static const SiftColDeltaPatch *
patch_of_row(const SiftColDeltaPatch *v, uint32 n, int16 attnum, uint16 row)
{
	const SiftColDeltaPatch *at = first_not_before(v, n, attnum, row);

	return at < v + n && at->attnum == attnum && at->row_ordinal == row ? at : NULL;
}

const SiftColDeltaPatch *
sift_col_delta_find_row(const SiftColDeltaGranMap *gm, int16 attnum, uint16 row)
{
	const SiftColDeltaPatch *p;

	if (gm == NULL || (gm->attnum_bloom & sift_cd_att_bit(attnum)) == 0)
		return NULL;
	for (p = NULL; p == NULL && gm != NULL; gm = gm->under)
		p = patch_of_row(gm->patches, gm->npatches, attnum, row);
	return p;
}

static bool
patch_is_null(const SiftColDeltaPatch *p)
{
	return (p->flags & SIFT_CDCOL_IS_NULL) != 0;
}

static void
apply_cell(SiftColDeltaCells *cells, const SiftColDeltaPatch *p, int16 attnum)
{
	uint16		r = p->row_ordinal;
	bool		isnull = patch_is_null(p);

	SIFT_INVARIANT(SIFT_CDCOL_KIND(p->flags) == cells->kind, "a column delta of attribute %d is of another kind than its column", attnum);
	cells->isnull[r] = isnull;
	if (p->tag != 0 && *cells->tagp == NULL)
		*cells->tagp = MemoryContextAllocZero(cells->cx, cells->nrows);
	if (*cells->tagp != NULL)
		(*cells->tagp)[r] = p->tag;
	if (cells->kind == SIFT_CELL_INT)
		cells->i[r] = isnull ? 0 : p->val.i;
	else if (cells->kind == SIFT_CELL_F8)
		cells->f[r] = isnull ? 0 : p->val.f;
	else
	{
		char	   *copy = NULL;

		if (!isnull)
		{
			copy = MemoryContextAlloc(cells->cx, (Size) p->vlen + 1);
			memcpy(copy, p->val.s, p->vlen);
			copy[p->vlen] = '\0';
		}
		cells->s[r] = (SiftStrCell) {.p = copy,.len = isnull ? 0 : p->vlen,.isnull = isnull};
	}
}

void
sift_col_delta_apply_cells(SiftColDeltaCells *cells, const SiftColDeltaGranMap *gm, int16 attnum)
{
	SiftColDeltaPatchIter it;

	sift_col_delta_patches_of(&it, gm, attnum);
	if (cells->kind == SIFT_CELL_STR)
	{
		for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
			apply_cell(cells, p, attnum);
		return;
	}
	for (int i = it.n - 1; i >= 0; i--)
		for (const SiftColDeltaPatch *p = it.at[i]; p < it.end[i]; p++)
			apply_cell(cells, p, attnum);
}
