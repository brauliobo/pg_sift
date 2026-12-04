/*
 * bm25/deadkeys.c - the docs of immutable segments that a heap check found dead to every snapshot (bm25/deadkeys.h).
 */
#include "core/host.h"

#include "bm25/deadkeys.h"
#include "core/cachebudget.h"

typedef struct DeadKey
{
	RelFileLocator rel;
	uint32		unused;
	uint64		gen;
} DeadKey;

typedef struct DeadSeg
{
	DeadKey		key;
	struct DeadSeg *older;
	struct DeadSeg *newer;
	MemoryContext cx;
	HTAB	   *blocks;
	uint64		used;
} DeadSeg;

typedef struct DeadBlock
{
	uint32		block;
	uint64		off[SIFT_BLK_PAGES][SIFT_OFFMASK_WORDS];
} DeadBlock;

static HTAB *segments;
static MemoryContext segments_cx;
static DeadSeg *recent;
static DeadSeg *oldest;

static uint64
deadkeys_oldest(void)
{
	return oldest ? oldest->used : UINT64_MAX;
}

static void
deadkeys_unlink(DeadSeg *s)
{
	if (s->older)
		s->older->newer = s->newer;
	else
		oldest = s->newer;
	if (s->newer)
		s->newer->older = s->older;
	else
		recent = s->older;
}

static void
deadkeys_touch(DeadSeg *s)
{
	s->newer = NULL;
	s->older = recent;
	if (recent)
		recent->newer = s;
	else
		oldest = s;
	recent = s;
	s->used = sift_cache_tick();
}

static void
deadkeys_drop(DeadSeg *s)
{
	deadkeys_unlink(s);
	sift_cache_delete_context(s->cx);
	hash_search(segments, &s->key, HASH_REMOVE, NULL);
}

static bool
deadkeys_evict_one(void)
{
	DeadSeg    *s = oldest;

	if (s)
		deadkeys_drop(s);
	return s != NULL;
}

static void
deadkeys_evict_all(void)
{
	while (deadkeys_evict_one())
		;
}

static const SiftCacheKind deadkeys_kind = {"bm25_dead_docs", deadkeys_oldest, deadkeys_evict_one, deadkeys_evict_all};

static DeadKey
deadkey(const SiftSegment *seg)
{
	return (DeadKey) {.rel = seg->index->rd_locator,.gen = seg->entry.gen};
}

/* The entry of the segment, made complete before it enters the table: a failure on the way leaves no entry without its blocks */
static DeadSeg *
deadkeys_segment(const DeadKey *key)
{
	HASHCTL		bctl = {.keysize = sizeof(uint32),.entrysize = sizeof(DeadBlock)};
	HTAB	   *blocks;
	DeadSeg    *s;

	if (segments == NULL)
	{
		HASHCTL		ctl = {.keysize = sizeof(DeadKey),.entrysize = sizeof(DeadSeg),
			.hcxt = segments_cx = sift_cache_create_context("sift cache dead docs")};

		segments = hash_create("sift dead segments", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		sift_cache_register(&deadkeys_kind);
	}
	if ((s = hash_search(segments, key, HASH_FIND, NULL)) != NULL)
		return s;
	bctl.hcxt = sift_cache_create_context_in(CurrentMemoryContext, "sift cache dead segment");
	blocks = hash_create("sift dead blocks", 4, &bctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	s = hash_search(segments, key, HASH_ENTER, NULL);
	PG_TRY();
	{
		sift_cache_adopt_in(bctl.hcxt, segments_cx);
	}
	PG_CATCH();
	{
		hash_search(segments, key, HASH_REMOVE, NULL);
		PG_RE_THROW();
	}
	PG_END_TRY();
	s->cx = bctl.hcxt;
	s->blocks = blocks;
	deadkeys_touch(s);
	return s;
}

void
sift_deadkeys_note(const SiftSegment *seg, SiftKey key)
{
	BlockNumber page = sift_key_block(key);
	uint32		block = page / SIFT_BLK_PAGES;
	int			off = (key & 0xFFFF) - 1;
	DeadKey		k = deadkey(seg);
	DeadSeg    *s;
	DeadBlock  *e;
	bool		found;

	if (sift_backend_cache_kb <= 0 || off < 0 || off >= SIFT_OFFMASK_WORDS * 64)
		return;
	sift_host_cache_lock();
	s = segments ? hash_search(segments, &k, HASH_FIND, NULL) : NULL;
	e = s ? hash_search(s->blocks, &block, HASH_FIND, NULL) : NULL;
	if (e == NULL && sift_cache_room(sizeof(DeadBlock)))
	{
		s = deadkeys_segment(&k);
		e = hash_search(s->blocks, &block, HASH_ENTER, &found);
		if (!found)
			memset(e->off, 0, sizeof(e->off));
	}
	if (e)
	{
		e->off[page % SIFT_BLK_PAGES][off / 64] |= UINT64CONST(1) << (off % 64);
		deadkeys_unlink(s);
		deadkeys_touch(s);
		if (!sift_cache_commit())
			deadkeys_drop(s);
	}
	sift_host_cache_unlock();
}

void
sift_deadkeys_clear(const SiftSegment *seg, uint32 sb, int b, uint64 (*res)[SIFT_OFFMASK_WORDS])
{
	DeadKey		k = deadkey(seg);
	uint32		block = sb * SIFT_BLKS_PER_SB + b;
	DeadSeg    *s;
	DeadBlock  *e;

	sift_host_cache_lock();
	s = segments ? hash_search(segments, &k, HASH_FIND, NULL) : NULL;
	e = s ? hash_search(s->blocks, &block, HASH_FIND, NULL) : NULL;
	if (e)
	{
		for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
			for (int w = 0; w < SIFT_OFFMASK_WORDS; w++)
				res[pg][w] &= ~e->off[pg][w];
		deadkeys_unlink(s);
		deadkeys_touch(s);
	}
	sift_host_cache_unlock();
}

void
sift_deadkeys_drop_file(const RelFileLocator *loc)
{
	sift_host_cache_lock();
	for (DeadSeg *s = oldest, *next; s; s = next)
	{
		next = s->newer;
		if (memcmp(&s->key.rel, loc, sizeof(*loc)) == 0)
			deadkeys_drop(s);
	}
	sift_host_cache_unlock();
}
