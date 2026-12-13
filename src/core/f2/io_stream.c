/*
 * core/io_stream.c - the reads of format major 2 through a PostgreSQL ReadStream (core/io_stream.h).
 */
#include "core/host.h"
#include "core/progress.h"

#include "access/parallel.h"
#include "executor/instrument.h"
#include "port/atomics.h"
#include "storage/bufmgr.h"
#include "storage/read_stream.h"

#include "core/cache_lru.h"
#include "core/shm/dsmreg.h"
#include "core/compat.h"
#include "core/maint/pace.h"
#include "core/f2/io_stream.h"
#include "core/maint/pacer.h"

#ifdef SIFT_TESTING
bool		sift_test_io_read_stream = true;
#define IO_STREAM_ON	sift_test_io_read_stream
#else
#define IO_STREAM_ON	true
#endif

#define SIFT_IOS_RING_KB			2048
#define SIFT_IOS_RING_MIN_BLOCKS	16

/* The next block of the stream, from the arrays in memory: false at the end. This is all the stream's callback does */
static bool
next_block(SiftExtentReadStream *ios, SiftIoBufMeta *meta)
{
	if (ios->reqs != NULL)
	{
		if (ios->req_cursor >= ios->nreqs)
			return false;
		meta->req_idx = ios->req_cursor;
		meta->blkno = ios->reqs[ios->req_cursor++].blkno;
		return true;
	}
	if (ios->cur_lpage >= ios->end_lpage)
		return false;
	while (ios->ext_cursor + 1 < ios->nextents && ios->pagestart[ios->ext_cursor + 1] <= ios->cur_lpage)
		ios->ext_cursor++;
	meta->req_idx = (uint32) ios->cur_lpage;
	meta->blkno = ios->extents[ios->ext_cursor].start + (BlockNumber) (ios->cur_lpage - ios->pagestart[ios->ext_cursor]);
	ios->cur_lpage++;
	return true;
}

static BlockNumber
stream_cb(ReadStream *stream, void *callback_private_data, void *per_buffer_data)
{
	SiftIoBufMeta *meta = per_buffer_data;

	return next_block(callback_private_data, meta) ? meta->blkno : InvalidBlockNumber;
}

/* A maintenance worker reads through the ring it has: what it brings into the shared buffers replaces the pages of its ring, never those of the queries */
static BufferAccessStrategy
strategy_of(SiftIoMode mode, bool ring)
{
	if (sift_maint_ring != NULL)
		return sift_maint_ring;
	switch (mode)
	{
		case SIFT_IOS_FULL_SEQ:
		case SIFT_IOS_SELECTIVE:
			return ring ? GetAccessStrategyWithSize(BAS_BULKREAD, SIFT_IOS_RING_KB) : NULL;
		case SIFT_IOS_MAINT_SEQ:
			return GetAccessStrategy(BAS_VACUUM);
		default:
			return NULL;
	}
}

static void
begin(SiftExtentReadStream *ios, SiftIoMode mode, uint64 nblocks)
{
	int			flags;

	switch (mode)
	{
		case SIFT_IOS_FULL_SEQ:
			flags = READ_STREAM_FULL | READ_STREAM_SEQUENTIAL;
			break;
		case SIFT_IOS_MAINT_SEQ:
			flags = READ_STREAM_FULL | READ_STREAM_MAINTENANCE | READ_STREAM_SEQUENTIAL;
			ios->paced = true;
			break;
		case SIFT_IOS_SELECTIVE:
			flags = READ_STREAM_FULL;
			break;
		default:
			flags = READ_STREAM_DEFAULT;
			break;
	}
	ios->bas = strategy_of(mode, nblocks > 0 && nblocks >= Min((uint64) NBuffers / 4, SIFT_IOS_RING_MIN_BLOCKS));
	ios->stream = NULL;
	if (IO_STREAM_ON)
		ios->stream = read_stream_begin_relation(flags | SIFT_READ_STREAM_BATCHING, ios->bas, ios->rel, MAIN_FORKNUM, stream_cb, ios, sizeof(SiftIoBufMeta));
}

void
sift_ios_begin_range(SiftExtentReadStream *ios, Relation rel, const SiftExtent *extents, const uint64 *pagestart, uint32 nextents, uint64 first_lpage, uint64 end_lpage,
					 SiftPageType expect_type, uint64 expect_gen, uint32 expect_part_id, SiftIoMode mode)
{
	*ios = (SiftExtentReadStream) {.rel = rel,.expect_type = expect_type,.expect_gen = expect_gen,.expect_part_id = expect_part_id,.extents = extents,.pagestart = pagestart,
		.nextents = nextents,.cur_lpage = first_lpage,.end_lpage = end_lpage};
	while (ios->ext_cursor + 1 < nextents && pagestart[ios->ext_cursor + 1] <= first_lpage)
		ios->ext_cursor++;
	sift_progress_requests(1);
	begin(ios, mode, end_lpage - first_lpage);
}

void
sift_ios_begin_reqs(SiftExtentReadStream *ios, Relation rel, const SiftBlockReq *reqs, uint32 nreqs, SiftPageType expect_type, uint64 expect_gen, uint32 expect_part_id, SiftIoMode mode)
{
	*ios = (SiftExtentReadStream) {.rel = rel,.expect_type = expect_type,.expect_gen = expect_gen,.expect_part_id = expect_part_id,.reqs = reqs,.nreqs = nreqs};
	sift_progress_requests(nreqs);
	begin(ios, mode, nreqs);
}

Buffer
sift_ios_next(SiftExtentReadStream *ios, SiftIoBufMeta *meta)
{
	Buffer		buf;
	SiftIoBufMeta m;

	if (ios->paced)
		sift_f2_pace_pages(1);
	if (ios->stream != NULL)
	{
		void	   *per_buffer = NULL;

		buf = read_stream_next_buffer(ios->stream, &per_buffer);
		if (!BufferIsValid(buf))
			return InvalidBuffer;
		m = *(SiftIoBufMeta *) per_buffer;
	}
	else
	{
		if (!next_block(ios, &m) || m.blkno == InvalidBlockNumber)
			return InvalidBuffer;
		buf = ReadBufferExtended(ios->rel, MAIN_FORKNUM, m.blkno, RBM_NORMAL, ios->bas);
	}
	sift_progress_page();
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	sift_page_expect(ios->rel, BufferGetPage(buf), m.blkno, ios->expect_type, ios->expect_gen, ios->expect_part_id);
	if (meta != NULL)
		*meta = m;
	return buf;
}

void
sift_ios_end(SiftExtentReadStream *ios)
{
	if (ios->stream != NULL)
		read_stream_end(ios->stream);
	if (ios->bas != NULL && ios->bas != sift_maint_ring)
		FreeAccessStrategy(ios->bas);
}

void
sift_ios_exec_slices(Relation rel, const SiftBlockReq *reqs, uint32 nreqs, const SiftCopySlice *slices, char *dst_base, SiftPageType expect_type, uint64 expect_gen, uint32 expect_part_id,
					 SiftIoMode mode)
{
	SiftExtentReadStream ios;
	SiftIoBufMeta meta;
	Buffer		buf;

	sift_ios_begin_reqs(&ios, rel, reqs, nreqs, expect_type, expect_gen, expect_part_id, mode);
	while (BufferIsValid(buf = sift_ios_next(&ios, &meta)))
	{
		const SiftBlockReq *r = &reqs[meta.req_idx];

		for (uint32 s = r->slice_first; s < r->slice_first + r->slice_count; s++)
			memcpy(dst_base + slices[s].dst_off, SiftPageGetData(BufferGetPage(buf)) + slices[s].page_off, slices[s].len);
		UnlockReleaseBuffer(buf);
	}
	sift_ios_end(&ios);
}

/* ---- Format 2.1 wide column-stream block-read seam (backed by core/shm/block_cache.h) ---- */

static SiftWideIoStats wide_io_stats = {0};

#ifdef SIFT_TESTING
typedef struct WideIoShm
{
	pg_atomic_uint64 blocks_read;
	pg_atomic_uint64 disk_bytes_read;
	pg_atomic_uint64 raw_bytes_served;
	pg_atomic_uint64 streams_opened;
	pg_atomic_uint64 cache_hits;
	pg_atomic_uint64 cache_misses;
} WideIoShm;

/* The counters of each session, at the proc number of its leader: the workers of a parallel query add to those of their leader, and no other session touches them */
static WideIoShm *wide_shm;
static bool wide_shm_tried;

static int
wide_shm_slots(void)
{
	return MaxBackends + NUM_AUXILIARY_PROCS;
}

static void
wide_shm_init(SIFT_DSM_INIT_ARGS)
{
	WideIoShm  *s = ptr;

	for (int i = 0; i < wide_shm_slots(); i++)
	{
		pg_atomic_init_u64(&s[i].blocks_read, 0);
		pg_atomic_init_u64(&s[i].disk_bytes_read, 0);
		pg_atomic_init_u64(&s[i].raw_bytes_served, 0);
		pg_atomic_init_u64(&s[i].streams_opened, 0);
		pg_atomic_init_u64(&s[i].cache_hits, 0);
		pg_atomic_init_u64(&s[i].cache_misses, 0);
	}
}

static WideIoShm *
wide_shm_get(void)
{
	if (wide_shm == NULL && IsInParallelMode())
		wide_shm = sift_dsm_find("sift_wide_io_stats_2", NULL);
	else if (wide_shm == NULL && !wide_shm_tried)
	{
		/* MEM[MEM-SHM-27]: DSM wide stream I/O test counters (48 B per proc, SIFT_TESTING only) */
		wide_shm = sift_dsm_try("sift_wide_io_stats_2", wide_shm_slots() * sizeof(WideIoShm), wide_shm_init);
		wide_shm_tried = true;
	}
	return wide_shm == NULL ? NULL : &wide_shm[ParallelLeaderProcNumber == INVALID_PROC_NUMBER ? MyProcNumber : ParallelLeaderProcNumber];
}

#define WIDE_STAT_ADD(field, delta) \
	do { \
		WideIoShm *_ws = wide_shm_get(); \
		wide_io_stats.field += (delta); \
		if (_ws != NULL) \
			pg_atomic_fetch_add_u64(&_ws->field, (delta)); \
	} while (0)
#else
#define WIDE_STAT_ADD(field, delta) (wide_io_stats.field += (delta))
#endif

void
sift_ios_wide_note_stream(void)
{
	WIDE_STAT_ADD(streams_opened, 1);
}

void
sift_ios_wide_note_disk(uint64 bytes)
{
	WIDE_STAT_ADD(disk_bytes_read, bytes);
}

typedef struct WideBlkKey
{
	RelFileLocator locator;
	BlockNumber header_blk;
	uint32		part_id;
	uint64		part_gen;
	uint32		stream_id;
	uint32		block_idx;
} WideBlkKey;

typedef struct WideBlkEntry
{
	WideBlkKey	key;
	SiftCacheLruNode node;
	uint32		bytes;
	char	   *data;
} WideBlkEntry;

static void
wide_blk_drop(void *entry)
{
	WideBlkEntry *e = entry;

	if (e->data != NULL)
	{
		sift_cache_free(e->data);
		e->data = NULL;
	}
}

static SiftCacheLru wide_blk_lru;
static const SiftCacheKind wide_blk_kind = SIFT_CACHE_LRU_KIND("core_f2_wide_blocks", &wide_blk_lru);
static SiftCacheLru wide_blk_lru = SIFT_CACHE_LRU("sift cache wide blocks", WideBlkKey, WideBlkEntry, node, wide_blk_drop, &wide_blk_kind);

void
sift_ios_wide_read_block(const SiftBlockCacheKey *key, uint32 slice_off, uint32 slice_len, char *dst,
						 SiftBlockLoadFn loader, void *loader_arg)
{
	WideBlkKey	wk;
	char	   *volatile raw;
	uint32		got = 0;
	bool		use_cache = key->cacheable && sift_cache_limit_bytes() > 0;
	bool		try_cache;

	WIDE_STAT_ADD(blocks_read, 1);
	WIDE_STAT_ADD(raw_bytes_served, slice_len);
	if (use_cache)
	{
		WideBlkEntry *e;

		memset(&wk, 0, sizeof(wk));
		wk.locator = key->locator;
		wk.header_blk = key->header_blk;
		wk.part_id = key->part_id;
		wk.part_gen = key->part_gen;
		wk.stream_id = key->stream_id;
		wk.block_idx = key->block_idx;
		e = sift_cache_lru_find(&wide_blk_lru, &wk);
		if (e != NULL)
		{
			uint32		hit_blks = (e->bytes + BLCKSZ - 1) / BLCKSZ;

			sift_cache_lru_touch(&wide_blk_lru, e);
			WIDE_STAT_ADD(cache_hits, 1);
			SIFT_INVARIANT(slice_off + slice_len <= e->bytes,
						   "sift: wide stream %u block %u cached %u bytes, need [%u, +%u)",
						   key->stream_id, key->block_idx, e->bytes, slice_off, slice_len);
			memcpy(dst, e->data + slice_off, slice_len);
			pgBufferUsage.shared_blks_hit += hit_blks;
			return;
		}
	}
	try_cache = use_cache && key->cache_put && sift_cache_room(SIFT_WIDE_BLOCK_SIZE);
	raw = MemoryContextAlloc(try_cache ? sift_cache_lru_context(&wide_blk_lru) : CurrentMemoryContext, SIFT_WIDE_BLOCK_SIZE);
	if (try_cache)
	{
		WideBlkEntry *e;

		PG_TRY();
		{
			got = loader(loader_arg, raw, SIFT_WIDE_BLOCK_SIZE);
			WIDE_STAT_ADD(cache_misses, 1);
			SIFT_INVARIANT(slice_off + slice_len <= got, "sift: wide stream %u block %u returned %u bytes, need [%u, +%u)",
						   key->stream_id, key->block_idx, got, slice_off, slice_len);
			memcpy(dst, raw + slice_off, slice_len);
			if (got > 0)
			{
				e = sift_cache_lru_enter(&wide_blk_lru, &wk);
				e->bytes = got;
				e->data = raw;
				raw = NULL;
				if (!sift_cache_commit())
					sift_cache_lru_remove(&wide_blk_lru, e);
			}
		}
		PG_CATCH();
		{
			if (raw != NULL)
				sift_cache_free(raw);
			PG_RE_THROW();
		}
		PG_END_TRY();
		if (raw != NULL)
			sift_cache_free(raw);
		return;
	}
	got = loader(loader_arg, raw, SIFT_WIDE_BLOCK_SIZE);
	WIDE_STAT_ADD(cache_misses, 1);
	SIFT_INVARIANT(slice_off + slice_len <= got, "sift: wide stream %u block %u returned %u bytes, need [%u, +%u)",
				   key->stream_id, key->block_idx, got, slice_off, slice_len);
	memcpy(dst, raw + slice_off, slice_len);
	pfree(raw);
}

const SiftWideIoStats *
sift_ios_wide_stats(void)
{
#ifdef SIFT_TESTING
	WideIoShm  *ws = wide_shm_get();

	if (ws != NULL)
	{
		wide_io_stats.blocks_read = pg_atomic_read_u64(&ws->blocks_read);
		wide_io_stats.disk_bytes_read = pg_atomic_read_u64(&ws->disk_bytes_read);
		wide_io_stats.raw_bytes_served = pg_atomic_read_u64(&ws->raw_bytes_served);
		wide_io_stats.streams_opened = pg_atomic_read_u64(&ws->streams_opened);
		wide_io_stats.cache_hits = pg_atomic_read_u64(&ws->cache_hits);
		wide_io_stats.cache_misses = pg_atomic_read_u64(&ws->cache_misses);
	}
#endif
	return &wide_io_stats;
}

void
sift_ios_wide_stats_reset(void)
{
	memset(&wide_io_stats, 0, sizeof(wide_io_stats));
#ifdef SIFT_TESTING
	{
		WideIoShm  *ws = wide_shm_get();

		if (ws != NULL)
		{
			pg_atomic_write_u64(&ws->blocks_read, 0);
			pg_atomic_write_u64(&ws->disk_bytes_read, 0);
			pg_atomic_write_u64(&ws->raw_bytes_served, 0);
			pg_atomic_write_u64(&ws->streams_opened, 0);
			pg_atomic_write_u64(&ws->cache_hits, 0);
			pg_atomic_write_u64(&ws->cache_misses, 0);
		}
	}
#endif
}
