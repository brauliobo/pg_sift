/*
 * bm25/deadkeys.c - the docs of immutable segments that a heap check found dead to every snapshot (bm25/deadkeys.h).
 */
#include "core/host.h"

#include "bm25/deadkeys.h"
#include "bm25/kernels/kernels.h"
#include "core/cachebudget.h"
#include "core/popcount.h"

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
	HTAB	   *bounds;
	uint64		used;
} DeadSeg;

typedef struct DeadBlock
{
	uint32		block;
	uint64		off[SIFT_BLK_PAGES][SIFT_OFFMASK_WORDS];
} DeadBlock;

typedef struct BoundKey
{
	uint64		term_off;
	uint32		sb;
	uint32		pad;
} BoundKey;

typedef struct BoundEntry
{
	BoundKey	key;
	uint8		blk[SIFT_BLKS_PER_SB];
} BoundEntry;

static HTAB *segments;
static MemoryContext segments_cx;
static DeadSeg *recent;
static DeadSeg *oldest;

static uint64
deadkeys_oldest(void *ctx)
{
	(void) ctx;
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
deadkeys_evict_one(void *ctx)
{
	DeadSeg    *s = oldest;

	(void) ctx;
	if (s)
		deadkeys_drop(s);
	return s != NULL;
}

static const SiftCacheKind deadkeys_kind = {"bm25_dead_docs", deadkeys_oldest, deadkeys_evict_one, NULL};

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
	s->bounds = NULL;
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

	if (sift_cache_limit_bytes() == 0 || off < 0 || off >= SIFT_OFFMASK_WORDS * 64)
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

bool
sift_deadkeys_clear(const SiftSegment *seg, uint32 sb, int b, uint64 (*res)[SIFT_OFFMASK_WORDS])
{
	DeadKey		k = deadkey(seg);
	uint32		block = sb * SIFT_BLKS_PER_SB + b;
	DeadSeg    *s;
	DeadBlock  *e;
	bool		hit = false;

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
		hit = true;
	}
	sift_host_cache_unlock();
	return hit;
}

bool
sift_deadkeys_has_bounds(const SiftSegment *seg)
{
	DeadKey		k = deadkey(seg);
	DeadSeg    *s;
	bool		has;

	sift_host_cache_lock();
	s = segments ? hash_search(segments, &k, HASH_FIND, NULL) : NULL;
	has = s != NULL && s->bounds != NULL;
	sift_host_cache_unlock();
	return has;
}

bool
sift_deadkeys_apply_bounds(const SiftSegment *seg, uint64 term_off, uint32 sb,
						   const uint8 disk[SIFT_BLKS_PER_SB], uint8 out[SIFT_BLKS_PER_SB])
{
	DeadKey		k = deadkey(seg);
	BoundKey	bk = {.term_off = term_off,.sb = sb,.pad = 0};
	DeadSeg    *s;
	BoundEntry *e;
	bool		applied = false;

	sift_host_cache_lock();
	s = segments ? hash_search(segments, &k, HASH_FIND, NULL) : NULL;
	e = (s && s->bounds) ? hash_search(s->bounds, &bk, HASH_FIND, NULL) : NULL;
	if (e)
	{
		for (int b = 0; b < SIFT_BLKS_PER_SB; b++)
			out[b] = Min(disk[b], e->blk[b]);
		deadkeys_unlink(s);
		deadkeys_touch(s);
		applied = true;
	}
	sift_host_cache_unlock();
	return applied;
}

void
sift_deadkeys_note_bound(const SiftSegment *seg, uint64 term_off, uint32 sb, int b, uint8 bound)
{
	DeadKey		k = deadkey(seg);
	BoundKey	bk = {.term_off = term_off,.sb = sb,.pad = 0};
	DeadSeg    *s;
	BoundEntry *e;
	bool		found;

	if (sift_cache_limit_bytes() == 0 || b < 0 || b >= SIFT_BLKS_PER_SB || bound >= 255)
		return;
	sift_host_cache_lock();
	s = segments ? hash_search(segments, &k, HASH_FIND, NULL) : NULL;
	e = (s && s->bounds) ? hash_search(s->bounds, &bk, HASH_FIND, NULL) : NULL;
	if (e == NULL && sift_cache_room(sizeof(BoundEntry)))
	{
		s = deadkeys_segment(&k);
		if (s->bounds == NULL)
		{
			HASHCTL		bctl = {.keysize = sizeof(BoundKey),.entrysize = sizeof(BoundEntry),.hcxt = s->cx};

			s->bounds = hash_create("sift live bounds", 4, &bctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		}
		e = hash_search(s->bounds, &bk, HASH_ENTER, &found);
		if (!found)
			memset(e->blk, 255, sizeof(e->blk));
	}
	if (e)
	{
		if (bound < e->blk[b])
			e->blk[b] = bound;
		deadkeys_unlink(s);
		deadkeys_touch(s);
		if (!sift_cache_commit())
			deadkeys_drop(s);
	}
	sift_host_cache_unlock();
}

static inline uint64
row_any(const uint64 row[SIFT_OFFMASK_WORDS])
{
	uint64		has = 0;

	for (int k = 0; k < SIFT_OFFMASK_WORDS; k++)
		has |= row[k];
	return has;
}

bool
sift_deadkeys_live_block(SiftSegment *seg, const SiftDocChunk *dc, int b,
						 const uint64 (*tm)[SIFT_OFFMASK_WORDS], uint64 (*tmc)[SIFT_OFFMASK_WORDS],
						 uint32 *live_pages)
{
	uint32		pages = 0;

	memcpy(tmc, tm, sizeof(uint64) * SIFT_BLK_PAGES * SIFT_OFFMASK_WORDS);
	sift_deadkeys_clear(seg, dc->sb, b, tmc);
	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
	{
		uint64		has = row_any(tmc[pg]);

		if (has && dc->dirty)
			has = sift_seg_page_mask_live(seg, dc, b * SIFT_BLK_PAGES + pg, tmc[pg]);
		if (has)
			pages |= 1u << pg;
	}
	*live_pages = pages;
	return memcmp(tm, tmc, sizeof(uint64) * SIFT_BLK_PAGES * SIFT_OFFMASK_WORDS) != 0;
}

uint8
sift_bm25_row_max_bound(const SiftBm25 *bm, const uint64 *all_row, const uint64 *live_row,
						const uint8 *tf, const uint16 *drow, uint8 max_q, uint8 cur_bound, uint32 *rankp)
{
	uint32		rank = *rankp;

	for (int w = 0; w < SIFT_OFFMASK_WORDS; w++)
	{
		uint64		all = all_row[w];
		uint64		live = live_row[w];

		if (all == 0)
			continue;
		if (live == 0)
		{
			rank += sift_pc64(all);
			continue;
		}
		while (all)
		{
			int			bit = pg_rightmost_one_pos64(all);
			uint64		m = UINT64CONST(1) << bit;

			if (live & m)
			{
				uint8		q = sift_kern_bound_u8(bm, tf ? tf[rank] : 1, drow[w * 64 + bit]);

				if (q > max_q)
				{
					max_q = q;
					if (max_q >= cur_bound)
					{
						*rankp = rank;
						return cur_bound;
					}
				}
			}
			rank++;
			all &= all - 1;
		}
	}
	*rankp = rank;
	return max_q;
}

static uint8
tighten_page_bound(const SiftBm25 *ref, const uint64 all_row[SIFT_OFFMASK_WORDS],
				   const uint64 live_row[SIFT_OFFMASK_WORDS], const uint16 *drow,
				   const uint8 *tf, uint32 *rankp, uint8 max_q, uint8 cur_bound)
{
	return sift_bm25_row_max_bound(ref, all_row, live_row, tf, drow, max_q, cur_bound, rankp);
}

uint8
sift_deadkeys_tighten_bound(SiftSegment *seg, const SiftDocChunk *dc, int b, uint64 term_off,
							float4 k1, float4 bm_b, uint8 field, uint8 cur_bound,
							const uint64 (*tm)[SIFT_OFFMASK_WORDS],
							const uint64 (*tmc)[SIFT_OFFMASK_WORDS], uint32 live_pages,
							const uint8 *tf, const uint16 *zero)
{
	SiftBm25	ref = {.k1 = k1,.b = bm_b,.avgdl = seg->hdr->avgdl_ref};
	const uint16 *dl[SIFT_BLK_PAGES];
	uint8		max_q = 0;
	uint32		rank = 0;

	if (live_pages == 0)
	{
		sift_deadkeys_note_bound(seg, term_off, dc->sb, b, 0);
		return 0;
	}
	if (field && sift_seg_nfields(seg) >= field)
	{
		ref.avgdl = sift_seg_field_avgdl_ref(seg, field - 1);
		sift_seg_block_field_dl(seg, dc, b, live_pages, field - 1, dl);
	}
	else
		sift_seg_block_dl(seg, dc, b, live_pages, dl);
	if (ref.avgdl <= 0.0f)
		ref.avgdl = 1.0f;
	for (int pg = 0; pg < SIFT_BLK_PAGES; pg++)
	{
		max_q = tighten_page_bound(&ref, tm[pg], tmc[pg], dl[pg] ? dl[pg] : zero, tf, &rank, max_q, cur_bound);
		if (max_q >= cur_bound)
			return cur_bound;
	}
	if (max_q < cur_bound)
		sift_deadkeys_note_bound(seg, term_off, dc->sb, b, max_q);
	return max_q;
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
