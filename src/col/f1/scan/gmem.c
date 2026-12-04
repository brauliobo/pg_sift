/*
 * col/f1/scan/gmem.c - the rows of the write buffers sorted for the global order of a leaf, made from the batches of a scan or found where the backend kept them from the last scan
 */
/* check-memory: allow-allocs the rows sorted for an order (write buffers and segments without an order block) are at most SIFT_CGORD_MEM_MAX (2 million), checked before the allocation */
#include "postgres.h"
#include "col/f1/point.h"
#include "col/f1/wbuf.h"
#include "core/cachebudget.h"
#include "core/memtrack.h"
#include "core/cmp.h"
#include "common/hashfn.h"
#include "core/hash.h"
#include "col/f1/scan/gmem.h"

/*
 * The rows [cov[i], nrows) of the batches of the write buffers (all of them for NULL), as the pairs of a numeric key (pv, nv) and the addresses of the rows with no value (pn, nn), the
 * rows of a group leaf's value gval only when gleaf >= 0; false when one holds an overflow value of the leaf or an address a block of the global order cannot name
 */
static bool
gord_collect(SiftColSource *src, int leaf, int gleaf, int64 gval, const uint32 *cov, GOrdPair *pv, uint32 *nv, GOrdPair *pn, uint32 *nn)
{
	*nv = *nn = 0;
	for (int i = 0; i < src->nmem + src->ngb; i++)
	{
		const SiftColBatch *b = gord_mem_batch(src, i);
		const SiftCVals *v = &b->col[leaf];

		for (uint32 r = cov ? cov[i] : 0; r < b->nrows; r++)
		{
			if (sift_cbatch_dead(b, r))
				continue;
			if (sift_col_bit_test(v->ovf, r) || (b->keys[r] & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF)
				return false;
			if (gleaf >= 0)
			{
				const SiftCVals *gv = &b->col[gleaf];

				if (sift_col_bit_test(gv->ovf, r) || sift_col_bit_test(gv->nulls, r))
				{
					if (sift_col_bit_test(gv->ovf, r))
						return false;
					continue;
				}
				if (gv->key[r] != gval)
					continue;
			}
			if (sift_col_bit_test(v->nulls, r))
				pn[(*nn)++] = (GOrdPair) {0, (uint64) b->keys[r]};
			else
				pv[(*nv)++] = (GOrdPair) {v->key[r], (uint64) b->keys[r]};
		}
	}
	return true;
}

uint64
gord_mem_rows(const SiftColSource *src)
{
	uint64		n = 0;

	for (int i = 0; i < src->nmem + src->ngb; i++)
		n += gord_mem_batch(src, i)->nrows;
	return n;
}

/* The order of the entries pv (nv, with a value) and pn (nn, without one), in mc; pv is freed, pn left to the caller */
ColGOrdMem *
gord_mem_make(int leaf, int gleaf, int64 gval, MemoryContext mc, GOrdPair *pv, uint32 nv, GOrdPair *pn, uint32 nn)
{
	ColGOrdMem *g;

	gord_pairs_sort(pn, nn);
	g = MemoryContextAllocZero(mc, sizeof(ColGOrdMem));
	g->leaf = leaf;
	g->gleaf = gleaf;
	g->gval = gval;
	g->n = nv + nn;
	g->nvals = nv;
	g->key = MemoryContextAlloc(mc, (Size) (g->n + 1) * sizeof(int64));
	g->tid = MemoryContextAlloc(mc, (Size) (g->n + 1) * sizeof(uint64));
	gmem_ranges(g, mc, pv, nv);
	for (uint32 i = 0; i < nn; i++)
	{
		g->key[nv + i] = 0;
		g->tid[nv + i] = pn[i].tid;
	}
	return g;
}

/* The rows of the write buffers sorted like a segment's entries, in mc; false when collect refuses a row */
static bool
gord_mem_num(SiftColSource *src, int leaf, int gleaf, int64 gval, int v, MemoryContext mc)
{
	uint64		n = gord_mem_rows(src);
	GOrdPair   *pv,
			   *pn;
	uint32		nv,
				nn;

	pv = palloc((n + 1) * sizeof(GOrdPair));
	pn = palloc((n + 1) * sizeof(GOrdPair));
	if (!gord_collect(src, leaf, gleaf, gval, NULL, pv, &nv, pn, &nn))
		return false;
	src->gmem[v] = gord_mem_make(leaf, gleaf, gval, mc, pv, nv, pn, nn);
	pfree(pn);
	return true;
}

/*
 * ---- the order of the buffers' rows kept between scans ----
 * A scan of a table whose write buffer holds rows made this order from the batches, 60 instructions a row on every query. The batches are kept by the backend (col/f1/wbuf/batches.c)
 * and so is the order, named by the state of the sets it was made from (SiftCWbufToken): the same sets with the same rows give the same order, and a set that gained rows (appended
 * since) gives the order extended with them, when their keys fall in its ranges. A scan that holds an order (refs) keeps it alive; an order that left the cache goes with the last scan.
 */
#define GKEPT_N			8

#ifdef SIFT_TESTING
uint64		sift_col_gkept_stat[4];
bool		sift_test_col_gkept_fail = false;
#endif

/* An order bigger than this is made for its scan and not kept (the bound of a kept set of batches) */
#define GKEPT_BYTES		((Size) 16 << 20)

typedef struct GOrdKept
{
	MemoryContext cx;			/* everything of the entry; a child of gkept_cxt while kept, of the scan's context else */
	MemoryContext ext_cx;		/* the child of cx that holds the arrays of the last extension (NULL: none yet): the next one deletes it */
	Oid			db;
	RelFileNumber rel;
	int			ntok;
	SiftCWbufToken *tok;
	int			leaf,
				gleaf;
	int64		gval;
	uint32		collid;
	ColGOrdMem *g;
	int			ncov;			/* the batches the rows of g came from and how many of their rows: only the rows after them are new */
	const SiftColBatch **cb;
	uint32	   *cn;
	uint32		nbuilt;			/* the rows when g was made from the batches, not extended: the ranges were cut for that many */
	int			nfree;			/* a kept order of the segments read in memory, not of the write buffers: the segments it was made from (gen, live rows) */
	GFreeTok   *ftok;
	uint64		used;
	int			refs;
	bool		kept;
} GOrdKept;

static MemoryContext gkept_cxt;

static GOrdKept *gkept[GKEPT_N];

typedef struct GOrdPart GOrdPart;

static GOrdPart *gpart;
static uint64 gpart_used(void);
static void gpart_free(void);

static void
gkept_drop(GOrdKept *k)
{
	for (int i = 0; i < GKEPT_N; i++)
		if (gkept[i] == k)
			gkept[i] = NULL;
	k->kept = false;
	GKEPT_STAT(3);
	if (k->refs == 0)
		sift_cache_delete_context(k->cx);
}

static GOrdKept *
gkept_victim(void)
{
	GOrdKept   *victim = NULL;

	for (int i = 0; i < GKEPT_N; i++)
		if (gkept[i] && gkept[i]->refs == 0 && (victim == NULL || gkept[i]->used < victim->used))
			victim = gkept[i];
	return victim;
}

static uint64
gkept_oldest(void)
{
	GOrdKept   *victim = gkept_victim();

	return Min(victim ? victim->used : UINT64_MAX, gpart_used());
}

/* the least recently used of the unpinned orders and of the rows in groups */
static bool
gkept_evict_one(void)
{
	GOrdKept   *victim = gkept_victim();

	if (gpart != NULL && (victim == NULL || gpart_used() < victim->used))
		gpart_free();
	else if (victim != NULL)
		gkept_drop(victim);
	else
		return false;
	return true;
}

static void
gkept_evict_all(void)
{
	while (gkept_evict_one())
		;
}

static const SiftCacheKind gkept_kind = {"col_wbuf_orders", gkept_oldest, gkept_evict_one, gkept_evict_all};

static MemoryContext
gkept_context(void)
{
	if (gkept_cxt == NULL)
	{
		gkept_cxt = sift_cache_create_context("sift cache write buffer orders");
		sift_cache_register(&gkept_kind);
	}
	return gkept_cxt;
}

static void
gkept_release(void *arg)
{
	GOrdKept   *k = arg;

	if (--k->refs == 0 && !k->kept)
		MemoryContextDelete(k->cx);
}

/* The scan holds k's order from now on */
ColGOrdMem *
gkept_use(SiftColSource *src, GOrdKept *k)
{
	MemoryContext gcx = gorder_cx(src);
	MemoryContextCallback *cb = MemoryContextAlloc(gcx, sizeof(MemoryContextCallback));

	*cb = (MemoryContextCallback) {gkept_release, k};
	MemoryContextRegisterResetCallback(gcx, cb);
	k->refs++;
	k->used = sift_cache_tick();
	return k->g;
}

/* Whether the batches of the scan come from kept sets, so that their state names them */
static bool
gkept_named(const SiftColSource *src)
{
	/* the segments read in memory are not named by a state: an order made from them is made for its scan */
	return src->wtok != NULL && src->nwtok > 0 && src->nmem > 0 && src->ngb == 0;
}

static GOrdKept *
gkept_find(const SiftColSource *src, int leaf, int gleaf, int64 gval, uint32 collid)
{
	if (!gkept_named(src))
		return NULL;
	for (int i = 0; i < GKEPT_N; i++)
	{
		GOrdKept   *k = gkept[i];
		int			t;

		if (k == NULL || k->nfree > 0 || k->db != src->index->rd_locator.dbOid || k->rel != src->index->rd_locator.relNumber || k->leaf != leaf || k->gleaf != gleaf ||
			(gleaf >= 0 && k->gval != gval) || k->collid != collid || k->ntok != src->nwtok)
			continue;
		for (t = 0; t < k->ntok && k->tok[t].serial == src->wtok[t].serial; t++)
			;
		if (t == k->ntok)
			return k;
	}
	return NULL;
}

/*
 * k's order extended with the rows the sets gained since it was made: the new rows go into the ranges, which hold when every key falls in the range of keys the order was cut for, and
 * the rows are no more than twice those it was cut for. The old arrays stay as they were until the new are complete (an error leaves the order as it was). False: made again.
 */
static bool
gkept_extend_in(SiftColSource *src, GOrdKept *k, MemoryContext ncx)
{
	ColGOrdMem *g = k->g;
	uint32	   *cov = palloc0(src->nmem * sizeof(uint32));
	uint64		fresh = 0;
	GOrdPair   *pv,
			   *pn;
	uint32		nv,
				nn,
				nnull = g->n - g->nvals,
				newn;
	uint32	   *add,
			   *pos,
			   *nbstart;
	bool	   *nbdone;
	int64	   *nkey;
	uint64	   *ntid,
			   *nulls;
	GOrdPair   *nraw;
	const SiftColBatch **ncb;
	uint32	   *ncn;
	SiftCWbufToken *ntok;

	if (g->ent != NULL || g->str != NULL)
		return false;
	for (int i = 0; i < src->nmem; i++)
	{
		const SiftColBatch *b = src->mem[i].b;

		for (int j = 0; j < k->ncov; j++)
			if (k->cb[j] == b)
			{
				cov[i] = k->cn[j];
				break;
			}
		if (cov[i] > b->nrows)
			return false;
		fresh += b->nrows - cov[i];
	}
	if (fresh == 0 || g->n + fresh > 2 * (uint64) k->nbuilt + 1024)
		return fresh == 0;
	pv = palloc((fresh + 1) * sizeof(GOrdPair));
	pn = palloc((fresh + 1) * sizeof(GOrdPair));
	if (!gord_collect(src, k->leaf, k->gleaf, k->gval, cov, pv, &nv, pn, &nn))
		return false;
	add = palloc0(((Size) g->nb + 1) * sizeof(uint32));
	for (uint32 i = 0; i < nv; i++)
	{
		uint64		d;

		if (pv[i].key < g->kmin)
			return false;
		d = ((uint64) pv[i].key - (uint64) g->kmin) >> g->shift;
		if (g->nb == 0 || d >= g->nb)
			return false;
		add[d]++;
	}
	newn = g->n + nv + nn;
	nbstart = MemoryContextAllocZero(ncx, ((Size) g->nb + 2) * sizeof(uint32));
	nbdone = MemoryContextAllocZero(ncx, ((Size) g->nb + 1) * sizeof(bool));
	nraw = MemoryContextAlloc(ncx, ((Size) g->nvals + nv + 1) * sizeof(GOrdPair));
	nkey = MemoryContextAllocZero(ncx, ((Size) newn + 1) * sizeof(int64));
	ntid = MemoryContextAllocZero(ncx, ((Size) newn + 1) * sizeof(uint64));
	pos = palloc(((Size) g->nb + 1) * sizeof(uint32));
	for (uint32 b = 0; b < g->nb; b++)
	{
		uint32		old = g->bstart[b + 1] - g->bstart[b];

		nbstart[b + 1] = nbstart[b] + old + add[b];
		pos[b] = nbstart[b];
		memcpy(nraw + pos[b], g->raw + g->bstart[b], old * sizeof(GOrdPair));
		pos[b] += old;
		/* a range that took no row keeps its sorted copy; one that did is sorted again when it is read */
		if (add[b] == 0 && g->bdone[b])
		{
			memcpy(nkey + nbstart[b], g->key + g->bstart[b], old * sizeof(int64));
			memcpy(ntid + nbstart[b], g->tid + g->bstart[b], old * sizeof(uint64));
			nbdone[b] = true;
		}
	}
	for (uint32 i = 0; i < nv; i++)
		nraw[pos[((uint64) pv[i].key - (uint64) g->kmin) >> g->shift]++] = pv[i];
	/* the addresses of the rows with no value, by address */
	nulls = palloc((nnull + nn + 1) * sizeof(uint64));
	memcpy(nulls, g->tid + g->nvals, nnull * sizeof(uint64));
	for (uint32 i = 0; i < nn; i++)
		nulls[nnull + i] = pn[i].tid;
	sift_sort_u64(nulls, nnull + nn);
	memcpy(ntid + g->nvals + nv, nulls, (nnull + nn) * sizeof(uint64));
#ifdef SIFT_TESTING
	if (sift_test_col_gkept_fail)
		elog(ERROR, "kept order of the write buffer: injected failure before the order takes its new arrays");	/* check-errors: allow */
#endif
	/* what can fail is done: the entry changes */
	ncb = MemoryContextAlloc(ncx, src->nmem * sizeof(SiftColBatch *));
	ncn = MemoryContextAlloc(ncx, src->nmem * sizeof(uint32));
	ntok = MemoryContextAlloc(ncx, src->nwtok * sizeof(SiftCWbufToken));
	for (int i = 0; i < src->nmem; i++)
	{
		ncb[i] = src->mem[i].b;
		ncn[i] = src->mem[i].b->nrows;
	}
	memcpy(ntok, src->wtok, src->nwtok * sizeof(SiftCWbufToken));
	pfree(g->key);
	pfree(g->tid);
	pfree(g->raw);
	pfree(g->bstart);
	pfree(g->bdone);
	pfree(k->cb);
	pfree(k->cn);
	pfree(k->tok);
	g->key = nkey;
	g->tid = ntid;
	g->raw = nraw;
	g->bstart = nbstart;
	g->bdone = nbdone;
	g->nvals += nv;
	g->n = newn;
	k->cb = ncb;
	k->cn = ncn;
	k->ncov = src->nmem;
	k->tok = ntok;
	sift_cache_adopt_in(ncx, k->cx);
	if (k->ext_cx != NULL)
		sift_cache_delete_context(k->ext_cx);
	k->ext_cx = ncx;
	GKEPT_STAT(1);
	return true;
}

/* The arrays and the scratch of an extension live in contexts of the statement until it completes: an error or a refusal leaves nothing in the entry */
static bool
gkept_extend(SiftColSource *src, GOrdKept *k)
{
	MemoryContext ncx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache write buffer order extension");
	MemoryContext tmp = sift_mem_allocset_create(CurrentMemoryContext, "sift write buffer order extension scratch");
	MemoryContext old = MemoryContextSwitchTo(tmp);
	bool		ok = gkept_extend_in(src, k, ncx);

	MemoryContextSwitchTo(old);
	MemoryContextDelete(tmp);
	if (ncx->parent != k->cx)
		sift_cache_delete_context(ncx);
	return ok;
}

/* The kept order for the sets of the scan, extended when they gained rows; NULL: none (a kept order the sets left is dropped) */
static GOrdKept *
gkept_current(SiftColSource *src, int leaf, int gleaf, int64 gval, uint32 collid)
{
	GOrdKept   *k = gkept_find(src, leaf, gleaf, gval, collid);
	bool		same = k != NULL;

	for (int t = 0; same && t < k->ntok; t++)
		same = k->tok[t].fills == src->wtok[t].fills;
	if (k != NULL && same)
		GKEPT_STAT(0);
	if (k == NULL || same)
		return k;
	if (k->refs == 0 && gkept_extend(src, k))
		return k;
	gkept_drop(k);
	return NULL;
}

/* k's order is kept by the backend, in place of the one of the same key it replaces (made from sets that are gone) and of the one used least */
static void
gkept_keep(GOrdKept *k)
{
	int			slot = 0;

	MemoryContextSetParent(k->cx, gkept_context());
	for (int i = 0; i < GKEPT_N; i++)
		if (gkept[i] && gkept[i]->db == k->db && gkept[i]->rel == k->rel && gkept[i]->leaf == k->leaf && gkept[i]->gleaf == k->gleaf &&
			(k->gleaf < 0 || gkept[i]->gval == k->gval) && gkept[i]->collid == k->collid && (gkept[i]->nfree > 0) == (k->nfree > 0))
			gkept_drop(gkept[i]);
	for (int i = 0; i < GKEPT_N; i++)
		if (gkept[i] == NULL)
		{
			slot = i;
			break;
		}
		else if (gkept[i]->used < gkept[slot]->used)
			slot = i;
	if (gkept[slot])
		gkept_drop(gkept[slot]);
	gkept[slot] = k;
	k->kept = true;
}

static GOrdKept *
gkept_new(const SiftColSource *src, MemoryContext cx, ColGOrdMem *g, int leaf, int gleaf, int64 gval, uint32 collid)
{
	GOrdKept   *k = MemoryContextAllocZero(cx, sizeof(GOrdKept));

	k->cx = cx;
	k->db = src->index->rd_locator.dbOid;
	k->rel = src->index->rd_locator.relNumber;
	k->leaf = leaf;
	k->gleaf = gleaf;
	k->gval = gval;
	k->collid = collid;
	k->g = g;
	k->nbuilt = g->n;
	return k;
}

/* The order just made in cx, as value v of the scan, kept for the next scan when it is not too big */
static void
gkept_store(SiftColSource *src, MemoryContext cx, int leaf, int gleaf, int64 gval, uint32 collid, int v)
{
	GOrdKept   *k;

	if (!gkept_named(src) || MemoryContextMemAllocated(cx, true) > GKEPT_BYTES)
		return;
	k = gkept_new(src, cx, src->gmem[v], leaf, gleaf, gval, collid);
	k->ntok = src->nwtok;
	k->tok = MemoryContextAlloc(cx, src->nwtok * sizeof(SiftCWbufToken));
	memcpy(k->tok, src->wtok, src->nwtok * sizeof(SiftCWbufToken));
	k->ncov = src->nmem;
	k->cb = MemoryContextAlloc(cx, src->nmem * sizeof(SiftColBatch *));
	k->cn = MemoryContextAlloc(cx, src->nmem * sizeof(uint32));
	for (int i = 0; i < src->nmem; i++)
	{
		k->cb[i] = src->mem[i].b;
		k->cn[i] = src->mem[i].b->nrows;
	}
	gkept_keep(k);
	src->gmem[v] = gkept_use(src, k);
}

/* The order of the segments read in memory (value gval of the group) that an earlier scan kept, when they are the same segments with the same live rows */
struct GOrdKept *
gkept_find_free(const SiftColSource *src, int leaf, int gleaf, int64 gval, const GFreeTok *tok, int n)
{
	/* the rows of a unit that records end are those of the snapshot: an order made with them is not for another scan, and an order made without them is not for this one */
	if (src->dvov != NULL)
		return NULL;
	for (int i = 0; i < GKEPT_N; i++)
	{
		GOrdKept   *k = gkept[i];

		if (k != NULL && k->nfree == n && k->db == src->index->rd_locator.dbOid && k->rel == src->index->rd_locator.relNumber && k->leaf == leaf && k->gleaf == gleaf &&
			(gleaf < 0 || k->gval == gval) && memcmp(k->ftok, tok, n * sizeof(GFreeTok)) == 0)
			return k;
	}
	return NULL;
}

/* The order g of the segments made in cx as value v of the scan, kept for the next scan when it is not too big */
void
gkept_store_free(SiftColSource *src, MemoryContext cx, ColGOrdMem *g, int leaf, int gleaf, int64 gval, const GFreeTok *tok, int n, int v)
{
	GOrdKept   *k;

	if (MemoryContextMemAllocated(cx, true) > GKEPT_BYTES || src->dvov != NULL)
	{
		src->gfmem[v] = g;
		return;
	}
	k = gkept_new(src, cx, g, leaf, gleaf, gval, 0);
	k->nfree = n;
	k->ftok = MemoryContextAlloc(cx, n * sizeof(GFreeTok));
	memcpy(k->ftok, tok, n * sizeof(GFreeTok));
	gkept_keep(k);
	src->gfmem[v] = gkept_use(src, k);
}

/*
 * ---- the rows of the write buffers by value of a group leaf ----
 * A probe for each of many groups (a LATERAL over the entities) reads every row of the buffers to find the rows of its group: with the buffers holding thousands of rows, that is
 * the cost of the probe. After GPART_AFTER such probes the rows are put in groups once, by one pass that counts them and one that places them, and kept by the backend under the state
 * of the sets (SiftCWbufToken) like the orders; the order of a group is made from its rows alone. Rows in buffer order, so that an order made from them is the one the full read makes.
 */
#define GPART_AFTER		3

struct GOrdPart
{
	MemoryContext cx;
	uint64		used;
	Oid			db;
	RelFileNumber rel;
	int			ntok;
	SiftCWbufToken *tok;
	int			leaf,
				gleaf;
	uint32		mask;			/* the table of the values of the group leaf: slots (mask + 1, a power of 2) of the value and of the number of its group + 1 */
	int64	   *gval;
	uint32	   *gid;
	uint32	   *vs;				/* the entries with a value of group g are pv[vs[g] .. vs[g + 1]), those without one pn[ns[g] .. ns[g + 1]) */
	uint32	   *ns;
	GOrdPair   *pv;
	GOrdPair   *pn;
};

static uint64
gpart_used(void)
{
	return gpart != NULL ? gpart->used : UINT64_MAX;
}

static void
gpart_free(void)
{
	GOrdPart   *p = gpart;

	gpart = NULL;
	if (p != NULL)
		sift_cache_delete_context(p->cx);
}

/* The orders of single groups this backend made by reading every row of the write buffers of one index in one state of their sets: the probes of a LATERAL rescan the index each */
typedef struct GDirect
{
	Oid			db;
	RelFileNumber rel;
	int			leaf,
				gleaf;
	uint64		tok;
	int			n;
} GDirect;

static GDirect gdirect;

static uint64
gdirect_tok(const SiftColSource *src)
{
	return hash_bytes_extended((const unsigned char *) src->wtok, src->nwtok * sizeof(SiftCWbufToken), (uint64) src->nwtok);
}

static bool
gdirect_same(const SiftColSource *src, int leaf, int gleaf)
{
	return gdirect.db == src->index->rd_locator.dbOid && gdirect.rel == src->index->rd_locator.relNumber && gdirect.leaf == leaf && gdirect.gleaf == gleaf &&
		gdirect.tok == gdirect_tok(src);
}

static void
gdirect_count(const SiftColSource *src, int leaf, int gleaf)
{
	if (!gdirect_same(src, leaf, gleaf))
		gdirect = (GDirect) {.db = src->index->rd_locator.dbOid,.rel = src->index->rd_locator.relNumber,.leaf = leaf,.gleaf = gleaf,.tok = gdirect_tok(src)};
	gdirect.n++;
}

static uint32
gpart_slot(const GOrdPart *p, int64 val)
{
	uint32		i = (uint32) (sift_fib64((uint64) val) >> 32) & p->mask;

	while (p->gid[i] != 0 && p->gval[i] != val)
		i = (i + 1) & p->mask;
	return i;
}

static bool
gpart_isnull(const SiftCVals *v, uint32 r)
{
	return sift_col_bit_test(v->nulls, r);
}

/* The rows of the buffers put in groups; false when a row is one collect refuses */
static GOrdPart *
gpart_build(SiftColSource *src, int leaf, int gleaf)
{
	uint64		n = gord_mem_rows(src);
	MemoryContext cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache write buffer groups");
	GOrdPart   *p = MemoryContextAllocZero(cx, sizeof(GOrdPart));
	uint32	   *row = MemoryContextAlloc(cx, (n + 1) * sizeof(uint32));
	uint32	   *cv,
			   *cn;
	uint32		ng = 0,
				at = 0,
				fv = 0,
				fn = 0;
	uint32		slots = 1024;

	while (slots < 2 * n)
		slots *= 2;
	p->cx = cx;
	p->db = src->index->rd_locator.dbOid;
	p->rel = src->index->rd_locator.relNumber;
	p->leaf = leaf;
	p->gleaf = gleaf;
	p->mask = slots - 1;
	p->gval = MemoryContextAlloc(cx, (Size) slots * sizeof(int64));
	p->gid = MemoryContextAllocZero(cx, (Size) slots * sizeof(uint32));
	cv = MemoryContextAllocZero(cx, (n + 2) * sizeof(uint32));
	cn = MemoryContextAllocZero(cx, (n + 2) * sizeof(uint32));
	for (int i = 0; i < src->nmem; i++)
	{
		const SiftColBatch *b = src->mem[i].b;
		const SiftCVals *v = &b->col[leaf],
				   *gv = &b->col[gleaf];

		for (uint32 r = 0; r < b->nrows; r++, at++)
		{
			uint32		s;

			if (sift_cbatch_dead(b, r))
			{
				row[at] = PG_UINT32_MAX;
				continue;
			}
			if (sift_col_bit_test(v->ovf, r) || (b->keys[r] & 0xFFFF) >= SIFT_CPOINT_TID_MAXOFF || sift_col_bit_test(gv->ovf, r))
				goto refused;
			if (gpart_isnull(gv, r))
			{
				row[at] = PG_UINT32_MAX;
				continue;
			}
			s = gpart_slot(p, gv->key[r]);
			if (p->gid[s] == 0)
			{
				p->gval[s] = gv->key[r];
				p->gid[s] = ++ng;
			}
			row[at] = p->gid[s] - 1;
			if (gpart_isnull(v, r))
				cn[row[at]]++;
			else
				cv[row[at]]++;
		}
	}
	p->vs = MemoryContextAlloc(cx, (Size) (ng + 1) * sizeof(uint32));
	p->ns = MemoryContextAlloc(cx, (Size) (ng + 1) * sizeof(uint32));
	for (uint32 g = 0; g < ng; g++)
	{
		p->vs[g] = fv;
		p->ns[g] = fn;
		fv += cv[g];
		fn += cn[g];
		cv[g] = p->vs[g];			/* now the next place of its group */
		cn[g] = p->ns[g];
	}
	p->vs[ng] = fv;
	p->ns[ng] = fn;
	p->pv = MemoryContextAlloc(cx, (Size) (fv + 1) * sizeof(GOrdPair));
	p->pn = MemoryContextAlloc(cx, (Size) (fn + 1) * sizeof(GOrdPair));
	at = 0;
	for (int i = 0; i < src->nmem; i++)
	{
		const SiftColBatch *b = src->mem[i].b;
		const SiftCVals *v = &b->col[leaf];

		for (uint32 r = 0; r < b->nrows; r++, at++)
		{
			if (row[at] == PG_UINT32_MAX)
				continue;
			if (gpart_isnull(v, r))
				p->pn[cn[row[at]]++] = (GOrdPair) {0, (uint64) b->keys[r]};
			else
				p->pv[cv[row[at]]++] = (GOrdPair) {v->key[r], (uint64) b->keys[r]};
		}
	}
	pfree(row);
	pfree(cv);
	pfree(cn);
	p->ntok = src->nwtok;
	p->tok = MemoryContextAlloc(cx, src->nwtok * sizeof(SiftCWbufToken));
	memcpy(p->tok, src->wtok, src->nwtok * sizeof(SiftCWbufToken));
	sift_cache_adopt_in(cx, gkept_context());
	return p;
refused:
	sift_cache_delete_context(cx);
	return NULL;
}

/* The rows of the buffers in groups, kept from an earlier scan or made now; NULL when the buffers are not named by a state, are too big, or the scan has not read enough single groups */
static GOrdPart *
gpart_get(SiftColSource *src, int leaf, int gleaf)
{
	GOrdPart   *p = gpart;

	if (!gkept_named(src))
		return NULL;
	if (p != NULL && p->db == src->index->rd_locator.dbOid && p->rel == src->index->rd_locator.relNumber && p->leaf == leaf && p->gleaf == gleaf && p->ntok == src->nwtok &&
		memcmp(p->tok, src->wtok, src->nwtok * sizeof(SiftCWbufToken)) == 0)
	{
		p->used = sift_cache_tick();
		return p;
	}
	if (!gdirect_same(src, leaf, gleaf) || gdirect.n < GPART_AFTER || gord_mem_rows(src) > GKEPT_BYTES / 64)
		return NULL;
	gpart_free();
	if ((gpart = gpart_build(src, leaf, gleaf)) != NULL)
		gpart->used = sift_cache_tick();
	return gpart;
}

/* The order of the group gval made from its rows */
static void
gord_mem_part(SiftColSource *src, const GOrdPart *p, int leaf, int gleaf, int64 gval, int v, MemoryContext mc)
{
	uint32		s = gpart_slot(p, gval),
				g = p->gid[s] - 1;
	uint32		nv = 0,
				nn = 0;
	GOrdPair   *pv,
			   *pn;

	if (p->gid[s] != 0)
	{
		nv = p->vs[g + 1] - p->vs[g];
		nn = p->ns[g + 1] - p->ns[g];
	}
	pv = palloc((nv + 1) * sizeof(GOrdPair));
	pn = palloc((nn + 1) * sizeof(GOrdPair));
	if (nv > 0)
		memcpy(pv, p->pv + p->vs[g], nv * sizeof(GOrdPair));
	if (nn > 0)
		memcpy(pn, p->pn + p->ns[g], nn * sizeof(GOrdPair));
	src->gmem[v] = gord_mem_make(leaf, gleaf, gval, mc, pv, nv, pn, nn);
	pfree(pn);
}

/* The rows of the write buffers and of the segments without an order block sorted like a segment's entries; false when they are more than SIFT_CGORD_MEM_CAP of a read of `rows` rows, or one holds an overflow value of the leaf or an address a block of the global order cannot name */
bool
gord_mem(SiftColSource *src, int leaf, uint64 rows, int gleaf, int64 gval, int v, uint32 collid)
{
	ColGOrdMem *g = src->gmem[v];
	GOrdKept   *k;
	GOrdPart   *part;
	MemoryContext cx;
	bool		ok;

	/* the limit holds for an order that is kept as for one that is made: the buffer may have grown, or the read may allow fewer rows than the one that made it */
	if (gord_mem_rows(src) > SIFT_CGORD_MEM_CAP(collid != 0 && !sift_collate_is_c(collid), rows))
	{
		src->gmem[v] = NULL;
		return false;
	}
	if (g != NULL && g->leaf == leaf && g->gleaf == gleaf && (gleaf < 0 || g->gval == gval) && (g->str != NULL) == (collid != 0))
		return true;
	if ((k = gkept_current(src, leaf, gleaf, gval, collid)) != NULL)
	{
		/* an order extended past the bound leaves the cache once the scan holds it: the scan's release frees it */
		src->gmem[v] = gkept_use(src, k);
		if (MemoryContextMemAllocated(k->cx, true) > GKEPT_BYTES)
			gkept_drop(k);
		return true;
	}
	if (g != NULL && g->own != NULL)
	{
		/* the group before it: a scan of every group would hold a context for each of them */
		MemoryContextDelete(g->own);
		src->gmem[v] = NULL;
	}
	cx = AllocSetContextCreate(gorder_cx(src), "sift cache write buffer order", ALLOCSET_DEFAULT_SIZES);
	if (collid == 0 && gleaf >= 0 && (part = gpart_get(src, leaf, gleaf)) != NULL)
	{
		/* cheap to make again from the groups: not kept with the orders of whole reads, which it would push out */
		gord_mem_part(src, part, leaf, gleaf, gval, v, cx);
		src->gmem[v]->own = cx;
		return true;
	}
	ok = collid != 0 ? gord_mem_text(src, leaf, collid, v, cx) : gord_mem_num(src, leaf, gleaf, gval, v, cx);
	if (!ok)
	{
		src->gmem[v] = NULL;
		MemoryContextDelete(cx);
		return false;
	}
	GKEPT_STAT(2);
	if (gleaf >= 0 && gkept_named(src))
		gdirect_count(src, leaf, gleaf);
	gkept_store(src, cx, leaf, gleaf, gval, collid, v);
	return true;
}

