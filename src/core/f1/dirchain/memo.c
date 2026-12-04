/*
 * core/f1/dirchain/memo.c - the whole chain of a directory at a version, memoized per backend (see core/f1/dirchain/int.h).
 *
 * A directory update stores a new version and a chain is immutable under one, so the entries of an index at a version are the same wherever they were read: a statement that
 * asks for the directory again (each of its writers does, to find a segment, to open the tombstone log, to add a segment) copies the memo instead of reading and checking every
 * page of the chain. One entry per index, dropped by the budget the backend's caches share (core/cachebudget.h) and by a newer version, least recently used first.
 */
#include "core/host.h"

#include "utils/memutils.h"

#include "core/f1/dirchain/int.h"

static void
memo_free(void *entry)
{
	sift_cache_free(((DirMemo *) entry)->data);
}

static uint64 memo_oldest(void);
static bool memo_evict_one(void);
static void memo_evict_all(void);
static const SiftCacheKind memo_kind = {"core_dirchain", memo_oldest, memo_evict_one, memo_evict_all};

/* MEM[MEM-IDLE-19]: cachebudget directory chain memo HTAB (16 init; evictable LRU) */
/* MEM[MEM-CORE-05]: cachebudget dirchain HTAB (16 init; bounded by sift_cache_room) */
static SiftCacheLru memos = SIFT_CACHE_LRU("sift cache directories", RelFileLocator, DirMemo, node, memo_free, &memo_kind);

static uint64
memo_oldest(void)
{
	return sift_cache_lru_oldest(&memos);
}

static bool
memo_evict_one(void)
{
	return sift_cache_lru_evict(&memos);
}

static void
memo_evict_all(void)
{
	sift_cache_lru_clear(&memos);
}

/* Where the arrays of a chain of nsegs entries lie in one allocation: entries, leaves, interior pages, blocks */
static Size
memo_bytes_of(int nsegs, const SiftDirChain *c)
{
	return nsegs * sizeof(SiftSegEntry) + c->nleaves * sizeof(SiftChainRef) + c->ninner * sizeof(SiftDirInner) + c->nblocks * sizeof(BlockNumber);
}

DirMemo *
sift_dirchain_memo_keep(Relation index, uint64 version, const SiftSegEntry *segs, int nsegs, const SiftDirChain *chain)
{
	Size		bytes = memo_bytes_of(nsegs, chain);
	DirMemo    *e;
	char	   *at;

	sift_dirchain_memo_drop(index);
	if (!sift_cache_room(bytes))
		return NULL;
	at = MemoryContextAlloc(sift_cache_lru_context(&memos), Max(bytes, 1));
	PG_TRY();
	{
		e = sift_cache_lru_enter(&memos, &index->rd_locator);
	}
	PG_CATCH();
	{
		sift_cache_free(at);
		PG_RE_THROW();
	}
	PG_END_TRY();
	e->root = chain->root;
	e->version = version;
	e->bytes = bytes;
	e->nsegs = nsegs;
	e->data = at;
	e->segs = (SiftSegEntry *) at;
	memcpy(at, segs, nsegs * sizeof(SiftSegEntry));
	at += nsegs * sizeof(SiftSegEntry);
	e->chain = *chain;
	e->chain.leaf = (SiftChainRef *) at;
	memcpy(at, chain->leaf, chain->nleaves * sizeof(SiftChainRef));
	at += chain->nleaves * sizeof(SiftChainRef);
	e->chain.inner = (SiftDirInner *) at;
	memcpy(at, chain->inner, chain->ninner * sizeof(SiftDirInner));
	at += chain->ninner * sizeof(SiftDirInner);
	e->chain.blocks = (BlockNumber *) at;
	memcpy(at, chain->blocks, chain->nblocks * sizeof(BlockNumber));
	e->chain.maxblocks = chain->nblocks;
	return e;
}

DirMemo *
sift_dirchain_memo_find(Relation index, BlockNumber root, uint64 version)
{
	DirMemo    *e = sift_cache_lru_find(&memos, &index->rd_locator);

	if (e == NULL || e->root != root || e->version != version)
		return NULL;
	sift_cache_lru_touch(&memos, e);
	return e;
}

void
sift_dirchain_memo_drop(Relation index)
{
	DirMemo    *e = sift_cache_lru_find(&memos, &index->rd_locator);

	if (e)
		sift_cache_lru_remove(&memos, e);
}
