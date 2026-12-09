/*
 * col/f2/uniq/slab.c - the hashes of the keys in the L0 slabs, for the writers of UNIQUE indexes (f2_uniq_slab.h).
 *
 * A slab of an index is appended to past its last reference and replaced as a whole when it is flushed, so what a backend knows of a slab stays right while the last reference it
 * folded is still the reference at that place of the chain: the new references are folded, and a chain whose reference there changed (the slab was flushed and began again) is folded from the
 * first. The stamp of the chain, read before its references, says whether anything was appended since: a stamp that is older than the references only makes the next look fold again.
 *
 * check-memory: allow-allocs the tables follow the references of the slabs of the index being written, each at most SLAB_SLOTS wide and in the budget of core/cachebudget.h
 */
#include "postgres.h"

#include "access/tableam.h"
#include "lib/ilist.h"
#include "utils/hsearch.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

#include "col/f2/f2.h"
#include "col/f2/scan/ord_stream.h"
#include "col/f2/uniq/slab.h"
#include "col/f2/l0/batch_codec.h"
#include "col/f2/l0/slab.h"
#include "col/f2/l0/shard_dir.h"
#include "col/f2/l0/href_fetch.h"
#include "core/cachebudget.h"
#include "core/compat.h"
#include "core/damage.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/walk.h"
#include "core/hash.h"
#include "core/page_io.h"

#define SLAB_SLOTS		16384		/* exact open-addressing up to 8192 keys, then blocked Bloom filter */
#define SLAB_SLOTS_MIN	256
#define SLAB_BLOOM_WORDS 8
#define SLAB_BLOOM_PROBES 6
#define SLAB_BLOOM_BLOCKS_MAX 2048	/* 128 KiB: holds >131K keys at ~1.5% FPR */
#define SLAB_BLOOM_BLOCKS_MIN 256

typedef struct SlabTail
{
	BlockNumber blk;
	uint64		page_gen;
	SiftChainStamp stamp;
	uint32		nrefs;			/* href: page_rows on blk; rev batch: nbatches on blk; fwd batch: total rows */
	uint32		page_used;		/* rev batch: SiftPageGetUsed on blk */
	SiftL0HeapRef last;			/* href: last ref on blk when nrefs > 0 */
	bool		stamped;
} SlabTail;

typedef struct SlabFilter
{
	MemoryContext cx;
	uint64		part_id;
	uint64		used;			/* sift_cache_tick() of its last use */
	bool		stamped;
	bool		is_dir;
	uint64		dir_gen;
	BlockNumber tail;
	SlabTail	shard[SIFT_L0_SHARD_ABS_MAX];
	BlockNumber draining_blk;
	bool		draining_sealed;
	SlabTail	draining_shard[SIFT_L0_SHARD_ABS_MAX];
	uint32		count;			/* distinct hashes inserted into tab or bloom */
	bool		full;
	uint32		nslots;			/* a power of two, SLAB_SLOTS_MIN while the slab is small, at most SLAB_SLOTS */
	uint64	   *tab;			/* open addressing on the hash, 0 for a free place */
	uint64	   *bloom;			/* blocked Bloom filter once scaled past SLAB_SLOTS / 2 */
	uint32		bblocks;
} SlabFilter;

typedef struct FilterKey
{
	uint64		part_id;
	RelFileLocator locator;
} FilterKey;

typedef struct FilterEntry
{
	FilterKey	key;
	SlabFilter *filter;
	dlist_node node;
} FilterEntry;

static HTAB *filters;
static dlist_head filter_lru = DLIST_STATIC_INIT(filter_lru);

static void
tab_insert(uint64 *tab, uint32 nslots, uint64 fp)
{
	uint32		i = (uint32) fp & (nslots - 1);

	while (tab[i] != 0 && tab[i] != fp)
		i = (i + 1) & (nslots - 1);
	tab[i] = fp;
}

static void
bloom_put_fp(uint64 *bloom, uint32 bblocks, uint64 fp)
{
	const uint64 h1 = sift_fmix64(fp);
	const uint64 h2 = sift_fmix64(h1);
	uint64	   *block = &bloom[(h1 & (bblocks - 1)) * SLAB_BLOOM_WORDS];

	for (int j = 0; j < SLAB_BLOOM_PROBES; j++)
	{
		const uint32 b = (h2 >> (9 * j)) & 511;

		block[b >> 6] |= UINT64CONST(1) << (b & 63);
	}
}

static bool
bloom_has_fp(const SlabFilter *f, uint64 fp)
{
	const uint64 h1 = sift_fmix64(fp);
	const uint64 h2 = sift_fmix64(h1);
	const uint64 *block = &f->bloom[(h1 & (f->bblocks - 1)) * SLAB_BLOOM_WORDS];

	for (int j = 0; j < SLAB_BLOOM_PROBES; j++)
	{
		const uint32 b = (h2 >> (9 * j)) & 511;

		if ((block[b >> 6] & (UINT64CONST(1) << (b & 63))) == 0)
			return false;
	}
	return true;
}

static void
tab_to_bloom(SlabFilter *f)
{
	Size		cur_bytes = (Size) f->nslots * sizeof(uint64);
	uint32		bblocks = SLAB_BLOOM_BLOCKS_MAX;
	uint64	   *bloom;

	while (bblocks >= SLAB_BLOOM_BLOCKS_MIN)
	{
		Size		bytes = (Size) bblocks * SLAB_BLOOM_WORDS * sizeof(uint64);

		if (bytes <= cur_bytes || sift_cache_room(bytes - cur_bytes))
			break;
		bblocks >>= 1;
	}
	if (bblocks < SLAB_BLOOM_BLOCKS_MIN)
	{
		f->full = true;
		return;
	}
	bloom = MemoryContextAllocZero(f->cx, (Size) bblocks * SLAB_BLOOM_WORDS * sizeof(uint64));
	for (uint32 i = 0; i < f->nslots; i++)
		if (f->tab[i] != 0)
			bloom_put_fp(bloom, bblocks, f->tab[i]);
	pfree(f->tab);
	f->tab = NULL;
	f->nslots = 0;
	f->bloom = bloom;
	f->bblocks = bblocks;
}

static void
tab_grow(SlabFilter *f)
{
	uint32		nslots = f->nslots * 2;
	uint64	   *tab;

	if (!sift_cache_room(nslots * sizeof(uint64)))
	{
		tab_to_bloom(f);
		return;
	}
	tab = MemoryContextAllocZero(f->cx, nslots * sizeof(uint64));
	for (uint32 i = 0; i < f->nslots; i++)
		if (f->tab[i] != 0)
			tab_insert(tab, nslots, f->tab[i]);
	pfree(f->tab);
	f->tab = tab;
	f->nslots = nslots;
}

static void
tab_put(SlabFilter *f, uint64 fp)
{
	if (f->bloom != NULL)
	{
		bloom_put_fp(f->bloom, f->bblocks, fp);
		f->count++;
		if (f->count >= f->bblocks * 128)
			f->full = true;
		return;
	}
	uint32		i = (uint32) fp & (f->nslots - 1);

	while (f->tab[i] != 0 && f->tab[i] != fp)
		i = (i + 1) & (f->nslots - 1);
	if (f->tab[i] != 0)
		return;
	f->tab[i] = fp;
	f->count++;
	if (f->count >= SLAB_SLOTS / 2)
		tab_to_bloom(f);
	else if (f->count * 2 >= f->nslots)
		tab_grow(f);
}

static bool
tab_has(const SlabFilter *f, uint64 fp)
{
	if (f->bloom != NULL)
		return bloom_has_fp(f, fp);
	for (uint32 i = (uint32) fp & (f->nslots - 1); f->tab[i] != 0; i = (i + 1) & (f->nslots - 1))
		if (f->tab[i] == fp)
			return true;
	return false;
}

static void
filter_reset(SlabFilter *f)
{
	if (f->bloom != NULL)
	{
		pfree(f->bloom);
		f->bloom = NULL;
		f->bblocks = 0;
	}
	if (f->tab == NULL || f->nslots > SLAB_SLOTS_MIN)
	{
		if (f->tab != NULL)
			pfree(f->tab);
		f->nslots = SLAB_SLOTS_MIN;
		f->tab = MemoryContextAllocZero(f->cx, SLAB_SLOTS_MIN * sizeof(uint64));
	}
	else
		memset(f->tab, 0, f->nslots * sizeof(uint64));
	f->count = 0;
	memset(f->shard, 0, sizeof(f->shard));
	f->draining_blk = InvalidBlockNumber;
	f->draining_sealed = false;
	memset(f->draining_shard, 0, sizeof(f->draining_shard));
	f->is_dir = false;
	f->dir_gen = 0;
	f->full = false;
}

static void
filter_drop(FilterEntry *e)
{
	dlist_delete(&e->node);
	sift_cache_delete_context(e->filter->cx);
	(void) hash_search(filters, &e->key, HASH_REMOVE, NULL);
}

static FilterEntry *
filter_oldest(void)
{
	FilterEntry *e;

	if (dlist_is_empty(&filter_lru))
		return NULL;
	e = dlist_tail_element(FilterEntry, node, &filter_lru);
	return sift_cache_used_in_xact(e->filter->used) ? NULL : e;
}

static uint64
filters_oldest(void *ctx pg_attribute_unused())
{
	FilterEntry *e = filter_oldest();

	return e != NULL ? e->filter->used : UINT64_MAX;
}

static bool
filters_evict_one(void *ctx pg_attribute_unused())
{
	FilterEntry *e = filter_oldest();

	if (e == NULL)
		return false;
	filter_drop(e);
	return true;
}

static const SiftCacheKind filters_kind = {"col_f2_uniq_slab", filters_oldest, filters_evict_one, NULL};

static SlabFilter *
filter_make(uint64 part_id)
{
	MemoryContext cx = sift_cache_create_context("sift cache unique slab hashes");
	SlabFilter *f = MemoryContextAllocZero(cx, sizeof(SlabFilter));

	f->cx = cx;
	f->nslots = SLAB_SLOTS_MIN;
	f->tab = MemoryContextAllocZero(cx, SLAB_SLOTS_MIN * sizeof(uint64));
	f->part_id = part_id;
	f->draining_blk = InvalidBlockNumber;
	return f;
}

static FilterEntry *
filter_get(Relation index, uint64 part_id)
{
	FilterKey	key;
	FilterEntry *e;

	memset(&key, 0, sizeof(key));
	key.part_id = part_id;
	key.locator = index->rd_locator;
	e = filters != NULL ? hash_search(filters, &key, HASH_FIND, NULL) : NULL;
	if (e == NULL)
	{
		if (!sift_cache_room(8192))
			return NULL;
		if (filters == NULL)
		{
			HASHCTL		ctl = {.keysize = sizeof(FilterKey),.entrysize = sizeof(FilterEntry),.hcxt = sift_cache_root_context()};

			filters = hash_create("sift unique slab filters", 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
			sift_cache_register(&filters_kind);
		}
		SlabFilter *f = filter_make(part_id);

		e = hash_search(filters, &key, HASH_ENTER, NULL);
		e->filter = f;
		dlist_push_head(&filter_lru, &e->node);
	}
	else
		dlist_move_head(&filter_lru, &e->node);
	e->filter->used = sift_cache_tick();
	return e;
}

static bool
same_ref(const SiftL0HeapRef *a, const SiftL0HeapRef *b)
{
	return memcmp(&a->ctid, &b->ctid, sizeof(ItemPointerData)) == 0 && a->xmin == b->xmin;
}

bool
sift_uniq_fold_tids(Relation heap, const ItemPointerData *tids, uint32 n, SiftUniqSlabKeyFn key_fp, void *arg, SiftUniqFpPut put, void *put_arg)
{
	IndexFetchTableData *fetch = sift_table_index_fetch_begin(heap);
	TupleTableSlot *slot = table_slot_create(heap, NULL);
	bool		room = true;

	for (uint32 i = 0; i < n && room; i++)
	{
		bool		again = false,
					dead = false;

		if (table_index_fetch_tuple(fetch, (ItemPointer) &tids[i], SnapshotAny, slot, &again, &dead))
		{
			uint64		fp = key_fp(arg, slot);

			room = fp == 0 || put(put_arg, fp);
		}
	}
	ExecDropSingleTupleTableSlot(slot);
	table_index_fetch_end(fetch);
	return room;
}

static bool
tab_put_fn(void *arg, uint64 fp)
{
	SlabFilter *f = arg;

	tab_put(f, fp);
	return !f->full;
}

/* Folds the tuples at tids[nrefs..n) */
static void
filter_fold(SlabFilter *f, Relation heap, const ItemPointerData *tids, uint32 from, uint32 n, SiftUniqSlabKeyFn key_fp, void *arg)
{
	if (!f->full)
		(void) sift_uniq_fold_tids(heap, tids + from, n - from, key_fp, arg, tab_put_fn, f);
}

/* The slab of references: walks backward from tail stopping at s->blk when still in the chain, folding only new references */
static void
refresh_refs(SlabFilter *f, SlabTail *s, Relation index, Relation heap, BlockNumber tail, SiftChainStamp stamp, bool reset_on_miss, SiftUniqSlabKeyFn key_fp, void *arg)
{
	ItemPointerData *tids = NULL;
	uint32		n = 0,
				cap = 0,
				tail_rows = 0;
	uint64		tail_gen = 0;
	SiftL0HeapRef tail_last = {0};
	bool		matched = false;
	SiftWalk	w = SIFT_WALK_INIT(index, "the reference chain of an L0 slab");

	for (BlockNumber blk = tail; sift_walk_on(&w, blk);)
	{
		Buffer		buf = sift_blk_read(index, blk, BUFFER_LOCK_SHARE);
		Page		pg = BufferGetPage(buf);
		const SiftL0SlabPageData *sl = SIFT_L0_SL(pg);
		uint64		pgen = SiftPageGetOpaque(pg)->gen;
		const SiftL0HeapRef *refs = SIFT_L0_HREF_PTR(pg);
		uint32		prows = sl->page_rows;
		uint32		from = 0;
		BlockNumber prev = sl->prev_blk;

		sift_page_expect(index, pg, blk, SIFT_PT_L0_SLAB, 0, (uint32) f->part_id);
		if (sl->magic != SIFT_L0_SLAB_MAGIC || (sl->flags & SIFT_L0_SLAB_HEAPREF) == 0 || prows > SIFT_L0_HEAPREF_CAP || !sift_l0_slab_sum_ok(pg, false))
			SIFT_CORRUPT(index, "Block %u: the slab of partition %u is damaged.", blk, (uint32) f->part_id);
		if (blk == tail)
		{
			tail_gen = pgen;
			tail_rows = prows;
			if (prows > 0)
				tail_last = refs[prows - 1];
		}
		if (s->stamped && blk == s->blk && pgen == s->page_gen && prows >= s->nrefs &&
			(s->nrefs == 0 || same_ref(&refs[s->nrefs - 1], &s->last)))
		{
			from = s->nrefs;
			matched = true;
		}
		if (prows > from)
		{
			uint32		add = prows - from;

			if (n + add > cap)
			{
				uint32		max_cap = (uint32) (MaxAllocSize / sizeof(ItemPointerData));

				if ((uint64) n + add > max_cap)
					SIFT_CORRUPT(index, "Block %u: the reference chain of partition %u holds more than %u references.", blk, (uint32) f->part_id, max_cap);
				cap = Min(Max(cap ? cap * 2 : 256, n + add), max_cap);
				tids = tids ? repalloc(tids, (Size) cap * sizeof(ItemPointerData))
					: palloc((Size) cap * sizeof(ItemPointerData));
			}
			for (uint32 i = from; i < prows; i++)
				tids[n++] = refs[i].ctid;
		}
		UnlockReleaseBuffer(buf);
		if (matched)
			break;
		blk = prev;
	}
	if (!matched && reset_on_miss && f->stamped)
	{
		bool		was_dir = f->is_dir;
		uint64		dg = f->dir_gen;
		BlockNumber ft = f->tail;

		filter_reset(f);
		f->tail = ft;
		f->is_dir = was_dir;
		f->dir_gen = dg;
		f->stamped = true;
	}
	if (n > 0)
		filter_fold(f, heap, tids, 0, n, key_fp, arg);
	if (tids != NULL)
		pfree(tids);
	s->blk = tail;
	s->page_gen = tail_gen;
	s->nrefs = tail_rows;
	s->last = tail_last;
	s->stamp = stamp;
	s->stamped = true;
}

static bool
same_stamp(SiftChainStamp a, SiftChainStamp b)
{
	return a.lsn == b.lsn && a.count == b.count && a.pages == b.pages;
}

/* The slab of batches: walks backward stopping at s->blk for reverse chains, or uses an incremental row watermark for forward chains */
static void
refresh_batches(SlabFilter *f, SlabTail *s, Relation index, Relation heap, BlockNumber tail, SiftChainStamp stamp, bool rev, bool reset_on_miss, SiftUniqSlabKeyFn key_fp, void *arg)
{
	const SiftPartSpec *spec = &sift_f2_rel(index)->spec;
	/* check-memory: allow bounded to one micro-slab: SIFT_L0_SLAB_MAX_PAGES pages */
	SiftRowBuf *rb = sift_rowbuf_new(spec);
	ItemPointerData *tids;
	uint32		from_row = 0;

	if (rev)
	{
		uint64		tail_gen = 0;
		uint32		tail_batches = 0,
					tail_used = 0;
		bool		matched = false;
		SiftWalk	w = SIFT_WALK_INIT(index, "the L0 slab chain");

		for (BlockNumber blk = tail; sift_walk_on(&w, blk);)
		{
			Buffer		buf = sift_blk_read(index, blk, BUFFER_LOCK_SHARE);
			Page		pg = BufferGetPage(buf);
			const SiftL0SlabPageData *sl = SIFT_L0_SL(pg);
			uint64		pgen = SiftPageGetOpaque(pg)->gen;
			uint32		used = SiftPageGetUsed(pg),
						off = sizeof(SiftL0SlabPageData);
			uint16		nb = sl->nbatches;
			uint16		start_b = 0;
			BlockNumber prev = sl->prev_blk;

			sift_page_expect(index, pg, blk, SIFT_PT_L0_SLAB, 0, (uint32) f->part_id);
			if (sl->magic != SIFT_L0_SLAB_MAGIC || used < sizeof(SiftL0SlabPageData) || !sift_l0_slab_sum_ok(pg, false))
				SIFT_CORRUPT(index, "Block %u: the slab of partition %u is damaged.", blk, (uint32) f->part_id);
			if (blk == tail)
			{
				tail_gen = pgen;
				tail_batches = nb;
				tail_used = used;
			}
			if (s->stamped && blk == s->blk && pgen == s->page_gen && nb >= s->nrefs && used >= s->page_used)
			{
				start_b = (uint16) s->nrefs;
				off = s->page_used;
				matched = true;
			}
			for (uint16 i = start_b; i < nb; i++)
			{
				const SiftL0BatchHeader *b = sift_l0_page_batch_at(index, blk, i, SiftPageGetData(pg), used, off);

				sift_l0_decode_batch(index, rb, spec, b, 0);
				off += b->bytes;
			}
			UnlockReleaseBuffer(buf);
			if (matched)
				break;
			blk = prev;
		}
		if (!matched && reset_on_miss && f->stamped)
		{
			bool		was_dir = f->is_dir;
			uint64		dg = f->dir_gen;
			BlockNumber ft = f->tail;

			filter_reset(f);
			f->tail = ft;
			f->is_dir = was_dir;
			f->dir_gen = dg;
			f->stamped = true;
		}
		s->blk = tail;
		s->page_gen = tail_gen;
		s->nrefs = tail_batches;
		s->page_used = tail_used;
		s->stamp = stamp;
		s->stamped = true;
	}
	else
	{
		SiftChainStamp fwd_stamp = sift_l0_slab_stamp(index, f->part_id, tail);

		if (s->stamped && s->blk == tail && same_stamp(s->stamp, fwd_stamp))
		{
			sift_rowbuf_free(rb);
			return;
		}
		sift_l0_slab_read(index, f->part_id, tail, rb, spec, GetActiveSnapshot(), NULL, NULL);
		if (!s->stamped || s->blk != tail || (uint32) rb->n < s->nrefs)
		{
			if (reset_on_miss && f->stamped)
			{
				bool		was_dir = f->is_dir;
				uint64		dg = f->dir_gen;
				BlockNumber ft = f->tail;

				filter_reset(f);
				f->tail = ft;
				f->is_dir = was_dir;
				f->dir_gen = dg;
				f->stamped = true;
			}
			s->nrefs = 0;
		}
		from_row = s->nrefs;
		s->blk = tail;
		s->nrefs = (uint32) rb->n;
		s->stamp = fwd_stamp;
		s->stamped = true;
	}
	if ((uint32) rb->n > from_row)
	{
		tids = palloc((rb->n - from_row) * sizeof(ItemPointerData));
		for (int i = from_row; i < rb->n; i++)
			sift_f2_tid_set(&tids[i - from_row], rb->tid[i]);
		filter_fold(f, heap, tids, 0, rb->n - from_row, key_fp, arg);
		pfree(tids);
	}
	sift_rowbuf_free(rb);
}

static SiftChainStamp
chain_stamp(Relation index, uint64 part_id, BlockNumber tail, bool *href, bool *rev, SiftL0ShardDirData *dir, bool *dir_sealed)
{
	Buffer		buf = sift_blk_read(index, tail, BUFFER_LOCK_SHARE);
	Page		page = BufferGetPage(buf);
	const SiftL0SlabPageData *sl = SIFT_L0_SL(page);
	SiftChainStamp stamp = {.lsn = PageGetLSN(page),.count = sl->chain_rows,.pages = sl->chain_pages};

	sift_page_expect(index, page, tail, SIFT_PT_L0_SLAB, 0, (uint32) part_id);
	if (sl->magic != SIFT_L0_SLAB_MAGIC || !sift_l0_slab_sum_ok(page, dir != NULL))
		SIFT_CORRUPT(index, "Block %u: the slab of partition %u is damaged.", tail, (uint32) part_id);
	*href = (sl->flags & SIFT_L0_SLAB_HEAPREF) != 0;
	if (rev != NULL)
		*rev = (sl->flags & SIFT_L0_SLAB_REV) != 0;
	if (dir != NULL && sift_l0_page_is_dir(page))
	{
		if (SiftPageGetUsed(page) < sizeof(SiftL0SlabPageData) + sizeof(SiftL0ShardDirData))
			SIFT_CORRUPT(index, "Block %u: the shard directory of partition %u is cut short.", tail, (uint32) part_id);
		*dir = *SIFT_L0_DIR(page);
		if (dir->dir_magic != SIFT_L0_SHARD_DIR_MAGIC || dir->nshards > SIFT_L0_SHARD_ABS_MAX)
			SIFT_CORRUPT(index, "Block %u: the shard directory of partition %u names %u shards.", tail, (uint32) part_id, dir->nshards);
		if (dir_sealed != NULL)
			*dir_sealed = (sl->flags & SIFT_L0_SLAB_SEALED) != 0;
	}
	UnlockReleaseBuffer(buf);
	return stamp;
}

static void
refresh_shard(SlabFilter *f, SlabTail *s, Relation index, Relation heap, BlockNumber tail, bool reset_on_miss, SiftUniqSlabKeyFn key_fp, void *arg)
{
	bool		href,
				rev;
	SiftChainStamp stamp = chain_stamp(index, f->part_id, tail, &href, &rev, NULL, NULL);

	if (s->stamped && s->blk == tail && (href || rev) && same_stamp(s->stamp, stamp))
		return;
	if (f->full && !reset_on_miss)
		return;
	if (href)
		refresh_refs(f, s, index, heap, tail, stamp, reset_on_miss, key_fp, arg);
	else
		refresh_batches(f, s, index, heap, tail, stamp, rev, reset_on_miss, key_fp, arg);
}

static void
refresh_draining(SlabFilter *f, Relation index, Relation heap, BlockNumber draining_blk, SiftUniqSlabKeyFn key_fp, void *arg)
{
	bool		href,
				sealed = false;
	SiftL0ShardDirData ddir = {0};

	if (f->draining_blk != draining_blk)
	{
		f->draining_blk = draining_blk;
		f->draining_sealed = false;
		memset(f->draining_shard, 0, sizeof(f->draining_shard));
	}
	if (f->draining_sealed || f->full)
		return;
	(void) chain_stamp(index, f->part_id, draining_blk, &href, NULL, &ddir, &sealed);
	if (ddir.nshards == 0)
		refresh_shard(f, &f->draining_shard[0], index, heap, draining_blk, false, key_fp, arg);
	else
	{
		for (int i = 0; i < ddir.nshards && !f->full; i++)
			refresh_shard(f, &f->draining_shard[i], index, heap, ddir.slab_tail[i], false, key_fp, arg);
	}
	if (sealed)
		f->draining_sealed = true;
}

static void
filter_refresh(SlabFilter *f, Relation index, Relation heap, BlockNumber tail, SiftUniqSlabKeyFn key_fp, void *arg)
{
	bool		href;
	SiftL0ShardDirData dir = {0};

	(void) chain_stamp(index, f->part_id, tail, &href, NULL, &dir, NULL);
	if (dir.nshards == 0)
	{
		if (f->stamped && f->is_dir)
			filter_reset(f);
		f->tail = tail;
		f->is_dir = false;
		f->stamped = true;
		refresh_shard(f, &f->shard[0], index, heap, tail, true, key_fp, arg);
		return;
	}
	bool		check_promoted_miss = false;

	if (!f->stamped)
	{
		f->tail = tail;
		f->is_dir = true;
		f->dir_gen = dir.dir_gen;
		f->stamped = true;
	}
	else if (!f->is_dir)
	{
		/* A cold chain promoted to shard 0 keeps its watermark in shard[0]. */
		f->tail = tail;
		f->is_dir = true;
		f->dir_gen = dir.dir_gen;
		check_promoted_miss = true;
	}
	else if (f->tail != tail)
	{
		if (dir.draining_slab_blk == f->tail)
		{
			memcpy(f->draining_shard, f->shard, sizeof(f->shard));
			f->draining_blk = dir.draining_slab_blk;
			f->draining_sealed = false;
			memset(f->shard, 0, sizeof(f->shard));
		}
		else if (dir.draining_slab_blk == InvalidBlockNumber && f->draining_blk != InvalidBlockNumber)
		{
			uint64		active_rows = 0;

			f->draining_blk = InvalidBlockNumber;
			f->draining_sealed = false;
			memset(f->draining_shard, 0, sizeof(f->draining_shard));
			for (int i = 0; i < dir.nshards; i++)
				active_rows += dir.slab_rows[i];
			if (f->count > 2 * active_rows + 8192)
			{
				filter_reset(f);
				f->is_dir = true;
			}
		}
		else
		{
			filter_reset(f);
			f->is_dir = true;
		}
		f->tail = tail;
		f->dir_gen = dir.dir_gen;
		f->stamped = true;
	}
	if (dir.draining_slab_blk != InvalidBlockNumber)
		refresh_draining(f, index, heap, dir.draining_slab_blk, key_fp, arg);
	for (int i = 0; i < dir.nshards && !f->full; i++)
		refresh_shard(f, &f->shard[i], index, heap, dir.slab_tail[i], i == 0 && check_promoted_miss, key_fp, arg);
}

void
sift_uniq_slab_forget(const RelFileLocator *locator)
{
	dlist_mutable_iter iter;

	dlist_foreach_modify(iter, &filter_lru)
	{
		FilterEntry *e = dlist_container(FilterEntry, node, iter.cur);

		if (RelFileLocatorEquals(e->key.locator, *locator))
			filter_drop(e);
	}
}

const SiftPlanSnapshot *
sift_uniq_slab_prune(Relation index, Relation heap, const SiftPlanSnapshot *plan, const uint8 *lo, const uint8 *hi, uint64 fp64, SiftUniqSlabKeyFn key_fp, void *arg, MemoryContext cx)
{
	SiftPlanSnapshot *pruned = NULL;

	if (plan->tails == NULL)
		plan = sift_plan_hydrated_get(index, cx);
	for (int i = sift_f2_first_reaching(plan, lo); i < plan->npartitions; i++)
	{
		const SiftPartitionEntry *e = &plan->partitions[i];
		BlockNumber l0_head = plan->tails[i].l0_head;
		FilterEntry *cached;

		if (!sift_manifest_overlaps(e->key_lo, e->key_hi, NULL, hi))
			break;
		if (l0_head == InvalidBlockNumber)
			continue;
		cached = filter_get(index, e->part_id);
		if (cached == NULL)
			continue;
		SlabFilter *f = cached->filter;

		filter_refresh(f, index, heap, l0_head, key_fp, arg);
		if (f->full || tab_has(f, fp64))
			continue;
		if (pruned == NULL)
		{
			pruned = MemoryContextAlloc(cx, sizeof(SiftPlanSnapshot));
			*pruned = *plan;
			pruned->partitions = MemoryContextAlloc(cx, Max(plan->npartitions, 1) * sizeof(SiftPartitionEntry));
			memcpy(pruned->partitions, plan->partitions, plan->npartitions * sizeof(SiftPartitionEntry));
			pruned->tails = MemoryContextAlloc(cx, Max(plan->npartitions, 1) * sizeof(SiftPartTailView));
			memcpy(pruned->tails, plan->tails, plan->npartitions * sizeof(SiftPartTailView));
		}
		pruned->partitions[i].l0_slab_blk = InvalidBlockNumber;
		pruned->tails[i].l0_head = InvalidBlockNumber;
	}
	return pruned != NULL ? pruned : plan;
}
