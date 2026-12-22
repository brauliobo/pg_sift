/*
 * bm25/prefix_cache.c - process-wide LRU cache of wide-leaf union blobs built by bm25/prefix.c.
 */
#include "core/host.h"

#include "bm25/kernels/kernels.h"
#include "bm25/prefix.h"
#include "core/cachebudget.h"
#include "core/fmv.h"

/* A blob is named by the segment (index file and generation), superblock span, and the term it stands for */
typedef struct CacheKey
{
	RelFileLocator rel;
	uint64		gen;
	BlockNumber header_blk;
	uint64		live_ndocs;		/* the union holds live docs only: another VACUUM makes another blob */
	uint32		sb_lo;
	uint32		sb_hi;
	uint16		keylen;
	bool		scoring;
	uint8		min_bound;		/* the union leaves the terms with a smaller bound out: 0 is the union of all of them */
	char		key[SIFT_PREFIX_KEY_MAX];
} CacheKey;

typedef struct CacheEnt
{
	CacheKey	key;			/* first: the hash key */
	SiftTermInfo info;
	uint8	   *blob;			/* with its padding; NULL for an inline term */
	uint8		left_out;		/* the largest bound among the terms the union left out */
	uint64		nterms;			/* dictionary terms matched by the leaf in this segment */
	Size		size;
	uint64		used;			/* sift_cache_tick() of its last use */
	bool		stale;
	int			pins;			/* a pinned entry is out of the eviction list */
	struct CacheEnt *newer;		/* the entries by use: the list ends are the newest and the oldest */
	struct CacheEnt *older;
} CacheEnt;

static HTAB *cache;
static MemoryContext cache_cx;
static CacheEnt *cache_newest;
static CacheEnt *cache_lru;

static void
cache_key(const SiftSegment *seg, const char *key, int keylen, bool scoring, int min_bound,
		  uint32 sb_lo, uint32 sb_hi, CacheKey *k)
{
	uint64		sum_dl;

	memset(k, 0, sizeof(CacheKey));
	k->rel = seg->index->rd_locator;
	k->gen = seg->entry.gen;
	k->header_blk = seg->entry.header_blk;
	sift_seg_live_totals((SiftSegment *) seg, &k->live_ndocs, &sum_dl);
	k->sb_lo = sb_lo;
	k->sb_hi = sb_hi;
	k->keylen = keylen;
	k->scoring = scoring;
	k->min_bound = (uint8) min_bound;
	memcpy(k->key, key, keylen);
}

static uint8 *
blob_copy(MemoryContext mcxt, const uint8 *blob, const SiftTermInfo *info, int flags)
{
	uint8	   *c;

	if (blob == NULL)
		return NULL;
	c = MemoryContextAllocAligned(mcxt, (Size) info->post_len + SIFT_KERN_PAD, SIFT_SIMD_ALIGN, flags);
	if (c != NULL)
		memcpy(c, blob, (Size) info->post_len + SIFT_KERN_PAD);
	return c;
}

static void
cache_unlink(CacheEnt *e)
{
	if (e->newer)
		e->newer->older = e->older;
	else
		cache_newest = e->older;
	if (e->older)
		e->older->newer = e->newer;
	else
		cache_lru = e->newer;
}

static void
cache_link_newest(CacheEnt *e)
{
	e->newer = NULL;
	e->older = cache_newest;
	if (cache_newest)
		cache_newest->newer = e;
	else
		cache_lru = e;
	cache_newest = e;
	e->used = sift_cache_tick();
}

static uint64
cache_oldest(void *ctx)
{
	(void) ctx;
	return cache_lru ? cache_lru->used : UINT64_MAX;
}

static void
cache_drop(CacheEnt *e)
{
	if (e->pins == 0 && !e->stale)
		cache_unlink(e);
	if (e->blob)
		sift_cache_free(e->blob);
	hash_search(cache, &e->key, HASH_REMOVE, NULL);
}

static bool
cache_evict_one(void *ctx)
{
	(void) ctx;
	if (cache_lru == NULL)
		return false;
	cache_drop(cache_lru);
	return true;
}

static const SiftCacheKind prefix_kind = {"bm25_prefix", cache_oldest, cache_evict_one, NULL};

/* Pinned unions remain valid until the context of the caller is reset. */
void
sift_prefix_drop_file(const RelFileLocator *loc)
{
	HASH_SEQ_STATUS seq;
	CacheEnt   *e;

	sift_host_cache_lock();
	if (cache)
	{
		hash_seq_init(&seq, cache);
		while ((e = hash_seq_search(&seq)) != NULL)
			if (memcmp(&e->key.rel, loc, sizeof(*loc)) == 0)
			{
				if (e->pins > 0)
					e->stale = true;
				else
					cache_drop(e);
			}
	}
	sift_host_cache_unlock();
}

static void
cache_put(const CacheKey *k, const SiftTermInfo *info, const uint8 *blob, uint8 left_out, uint64 nterms)
{
	Size		size = sizeof(CacheEnt) + (blob ? (Size) info->post_len + SIFT_KERN_PAD : 0);
	CacheEnt   *e;
	uint8	   *copy;

	if (cache == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(CacheKey),.entrysize = sizeof(CacheEnt)};

		cache_cx = sift_cache_create_context("sift cache prefix");
		ctl.hcxt = cache_cx;
		cache = hash_create("sift prefix cache", 64, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		sift_cache_register(&prefix_kind);
	}
	if (size > sift_cache_limit_bytes() / 2 || !sift_cache_room(size) || hash_search(cache, k, HASH_FIND, NULL) != NULL)
		return;
	e = hash_search(cache, k, HASH_ENTER, NULL);
	if ((copy = blob_copy(cache_cx, blob, info, MCXT_ALLOC_HUGE | MCXT_ALLOC_NO_OOM)) == NULL && blob != NULL)
	{
		hash_search(cache, k, HASH_REMOVE, NULL);
		return;
	}
	e->info = *info;
	e->blob = copy;
	e->left_out = left_out;
	e->nterms = nterms;
	e->size = size;
	e->pins = 0;
	e->stale = false;
	cache_link_newest(e);
	if (!sift_cache_commit())
		cache_drop(e);
}

/*
 * A cached blob answers a scoring request, and the other way round only with its own kind; the union of all the terms answers a request that leaves terms out
 * (it holds them, which the caller's score allows), and a union that leaves terms out answers the request for the same bound only. A full-segment union also
 * answers any narrowed [sb_lo, sb_hi] request. The caller holds the cache lock and pins the entry before it lets go.
 */
static CacheEnt *
cache_find(const SiftSegment *seg, const char *key, int keylen, bool scoring, int min_bound, uint32 sb_lo, uint32 sb_hi)
{
	const SiftSegHeaderData *h = seg->hdr;
	const int	bounds[2] = {0, min_bound};
	const uint32 rlo[2] = {h->sb_lo, sb_lo};
	const uint32 rhi[2] = {h->sb_hi, sb_hi};
	int			nr = (sb_lo != h->sb_lo || sb_hi != h->sb_hi) ? 2 : 1;
	CacheEnt   *e = NULL;
	CacheKey	k;

	if (cache == NULL)
		return NULL;
	for (int r = 0; r < nr && e == NULL; r++)
		for (int b = 0; b < (min_bound > 0 ? 2 : 1) && e == NULL; b++)
			for (int plain = 0; plain <= !scoring && e == NULL; plain++)
			{
				cache_key(seg, key, keylen, !plain, bounds[b], rlo[r], rhi[r], &k);
				e = hash_search(cache, &k, HASH_FIND, NULL);
				if (e && e->stale)
					e = NULL;
			}
	return e;
}

bool
sift_prefix_cache_has(const SiftSegment *seg, const char *key, int keylen, bool scoring,
					  int min_bound, uint32 sb_lo, uint32 sb_hi, int lim)
{
	const SiftSegHeaderData *h = seg->hdr;
	CacheEnt   *e;
	bool		found;

	if (key == NULL || keylen <= 0 || keylen > SIFT_PREFIX_KEY_MAX || sift_cache_limit_bytes() == 0)
		return false;
	sb_lo = Max(sb_lo, h->sb_lo);
	sb_hi = Min(sb_hi, h->sb_hi);
	if (sb_lo > sb_hi)
		return false;
	sift_host_cache_lock();
	e = cache_find(seg, key, keylen, scoring, min_bound, sb_lo, sb_hi);
	found = e != NULL && e->nterms > (uint64) lim;
	sift_host_cache_unlock();
	return found;
}

static void
cache_unpin(void *arg)
{
	CacheEnt   *e = arg;

	sift_host_cache_lock();
	if (--e->pins == 0)
	{
		if (e->stale)
			cache_drop(e);
		else
			cache_link_newest(e);
	}
	sift_host_cache_unlock();
}

/*
 * The cache is one for all the threads of a host that has them (sift_host_cache_lock: no lock in PostgreSQL, where a backend is alone): its table, lists and
 * copies are touched under the lock, the build of a union never is, so queries for different prefixes build at once.
 */
const uint8 *
sift_prefix_union(SiftSegment *seg, SiftTermMatcher *m, const char *key, int keylen, const SiftScoreRef *ref,
				  bool scoring, int min_bound, uint32 sb_lo, uint32 sb_hi, MemoryContext mcxt,
				  SiftTermInfo *info, uint8 *left_out, bool *pinned)
{
	const SiftSegHeaderData *h = seg->hdr;
	bool		cached = key != NULL && keylen <= SIFT_PREFIX_KEY_MAX && sift_cache_limit_bytes() > 0;
	const uint8 *blob;
	uint8		left = 0;
	uint64		nterms = 0;

	*pinned = false;
	sb_lo = Max(sb_lo, h->sb_lo);
	sb_hi = Min(sb_hi, h->sb_hi);
	if (sb_lo > sb_hi)
	{
		memset(info, 0, sizeof(SiftTermInfo));
		info->slot = -1;
		if (left_out)
			*left_out = 0;
		return NULL;
	}
	if (cached)
	{
		CacheEnt   *e;
		MemoryContextCallback *pin = MemoryContextAlloc(mcxt, sizeof(*pin));

		sift_host_cache_lock();
		e = cache_find(seg, key, keylen, scoring, min_bound, sb_lo, sb_hi);
		if (e)
		{
			*info = e->info;
			if (left_out)
				*left_out = e->left_out;
			if (e->pins++ == 0)
				cache_unlink(e);
			sift_host_cache_unlock();
			*pin = (MemoryContextCallback) {.func = cache_unpin,.arg = e};
			MemoryContextRegisterResetCallback(mcxt, pin);
			*pinned = true;
			return e->blob;
		}
		sift_host_cache_unlock();
		pfree(pin);
	}
	blob = sift_prefix_union_build(seg, m, ref, scoring, min_bound, sb_lo, sb_hi, mcxt, info, &left, &nterms);
	if (cached)
	{
		CacheKey	k;

		cache_key(seg, key, keylen, scoring, min_bound, sb_lo, sb_hi, &k);
		sift_host_cache_lock();
		cache_put(&k, info, blob, left, nterms);
		sift_host_cache_unlock();
	}
	if (left_out)
		*left_out = left;
	return blob;
}
