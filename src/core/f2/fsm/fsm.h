/*
 * core/fsm.h - the allocator of format major 2: power-of-two size classes over a data zone, a bitmap slab for the one-block metadata pages, and a deferred-reuse queue.
 *
 * Block 0 is the metapage, block 1 the root of this allocator (SIFT_PT_FSM_META) and [2, meta_slab_end) the first metadata slab, whose first block is the root of
 * the partition directory at the start: the one-block pages of the manifest, the part headers and the lists of the allocator itself come from the bitmaps of the slabs, so that the copy on write of
 * a manifest never pins the end of the file. Everything after it is the data zone, handed out in extents of 1, 4, 16, 64, 256 or 1024 blocks. The root holds the descriptors of
 * SIFT_FSM_ROOT_SLABS slabs; the slabs after those, which a horizon held back by a long snapshot makes, are on a chain of SIFT_PT_FSM_SLABS pages (core/f2/fsm/chain.c).
 *
 * The free extents of a class are a stack of SIFT_PT_FSM_PAGE pages: an allocation pops the last entry of the head page (the head and the root are the only pages it
 * writes), a release is a push on the queue of released extents. An extent released goes to that queue with the transaction that released it (P4): it is reusable only once the
 * horizon has passed it, which sift_fsm_reclaim finds out, merging the matured extents with the free ones, coalescing adjacent runs and cutting them into classes again.
 * All of it runs under the lock of block 0, exclusive but for an allocation from the lists, which shares it with other allocations (the order of the locks is block 0, block 1, the pages of
 * the lists), so a record of generic WAL here never holds more than the 4 pages the logger allows.
 */
#ifndef SIFT_FSM_H
#define SIFT_FSM_H

#include "core/host.h"

#include "core/extent.h"
#include "core/f2/meta.h"
#include "core/xlog.h"

#define SIFT_FSM_MAGIC			0x46534D32U		/* "FSM2" */
#define SIFT_FSM_VERSION		3
#define SIFT_FSM_NCLASSES		11
#define SIFT_FSM_POOL_SPAN		32				/* the blocks of the window of a batch of metadata pages: a bit of pool_mask for each */
#define SIFT_FSM_CLASS_BLOCKS(c) (1U << (c))
#define SIFT_FSM_MAX_EXTENT		SIFT_FSM_CLASS_BLOCKS(SIFT_FSM_NCLASSES - 1)
#define SIFT_FSM_META_SLAB		256				/* the most blocks of a metadata slab, the first one included */
#define SIFT_FSM_SPARSE_SCAN_MAX 64				/* list pages scanned per bounded sparse-repack invocation */
#define SIFT_FSM_REHOME_SLACK	4	/* the free pages the slabs below keep over the pages they take down: the pages one commit writes before the ones it replaces are reclaimed (the list of its partition, the leaf and the two interior pages of the directory) */
#define SIFT_FSM_SLAB_FIRST		8				/* the blocks of the first and of the second slab: each next one is twice as big, up to SIFT_FSM_META_SLAB, so that a small index reserves little */
#define SIFT_FSM_SLAB_GROWTH	5				/* the slabs that double: SIFT_FSM_SLAB_FIRST << SIFT_FSM_SLAB_GROWTH == SIFT_FSM_META_SLAB */
StaticAssertDecl((SIFT_FSM_SLAB_FIRST << SIFT_FSM_SLAB_GROWTH) == SIFT_FSM_META_SLAB, "the slabs grow to the largest");

typedef struct SiftFsmMetaPageData
{
	uint32		magic;
	uint16		version;
	uint8		window_first;
	uint8		window_target;
	uint32		crc32c;
	BlockNumber pool_lo;		/* the first block of the window of the last batch of metadata pages leased to a pool (core/shm/lease.h); 0: none */
	BlockNumber class_head[SIFT_FSM_NCLASSES];			/* the head SIFT_PT_FSM_PAGE of the free extents of each class, or InvalidBlockNumber */
	uint32		class_free_extents[SIFT_FSM_NCLASSES];
	uint32		swept_start;	/* the life of the shared memory of the server that swept the orphans last, which a crash restart renews (core/f2/fsm/sweep.c); 0: never */
	uint32		meta_free_count;	/* free blocks over all slabs */
	BlockNumber quarantine_head;	/* first queue page, accepting new releases */
	BlockNumber quarantine_tail;	/* last page in list order */
	uint32		quarantine_extents;
	uint32		pool_mask;		/* a bit for each block of that window that the batch took: a page of it that nothing names belongs to a pool that a restart or a crash lost, and the orphan sweep frees it */
	uint64		quarantine_blocks;
} SiftFsmMetaPageData;

StaticAssertDecl(sizeof(SiftFsmMetaPageData) == 136, "SiftFsmMetaPageData must be 136 bytes");

/* A metadata slab: the blocks [start, start + nblocks) with a bit per block, set when the block is free */
typedef struct SiftFsmSlab
{
	BlockNumber start;
	uint32		nblocks;
	uint64		free[SIFT_FSM_META_SLAB / 64];
} SiftFsmSlab;

StaticAssertDecl(sizeof(SiftFsmSlab) == 40, "SiftFsmSlab must be 40 bytes");

/* The slab descriptors of the root and of each page of its chain, kept in address order after the first one */
typedef struct SiftFsmSlabTable
{
	uint32		nslabs;
	BlockNumber chain;			/* the next SIFT_PT_FSM_SLABS page of the chain (the first one in the root), 0: none (block 0 is the metapage) */
	SiftFsmSlab slab[FLEXIBLE_ARRAY_MEMBER];
} SiftFsmSlabTable;

#define SIFT_FSM_SLABS_OFF		sizeof(SiftFsmMetaPageData)
#define SIFT_FSM_WINDOW_CLASSES	3

typedef struct SiftFsmRootV2
{
	FullTransactionId quarantine_min_safexid;
	uint32		quarantine_min_count;
	BlockNumber window_prev[SIFT_FSM_WINDOW_CLASSES];
} SiftFsmRootV2;

StaticAssertDecl(sizeof(SiftFsmRootV2) == 24, "SiftFsmRootV2 must be 24 bytes");

typedef struct SiftFsmStructQueue
{
	uint64		struct_epoch;
	BlockNumber head;
	BlockNumber tail;
	uint32		extents;
	uint32		reserved;
	uint64		blocks;
} SiftFsmStructQueue;

StaticAssertDecl(sizeof(SiftFsmStructQueue) == 32, "SiftFsmStructQueue must be 32 bytes");

typedef struct SiftFsmStructFence
{
	uint64		epoch;
	XLogRecPtr	lsn;
} SiftFsmStructFence;

#define SIFT_FSM_STRUCT_FENCE_BYTES 16
StaticAssertDecl(sizeof(SiftFsmStructFence) == SIFT_FSM_STRUCT_FENCE_BYTES, "the structural replay fence is 16 bytes");

#define SIFT_FSM_SLAB_ARRAY_OFF (SIFT_FSM_SLABS_OFF + offsetof(SiftFsmSlabTable, slab))
#define SIFT_FSM_STAMP_OFF		(SIFT_PAGE_PAYLOAD - sizeof(uint64))
#define SIFT_FSM_ROOT_V2_OFF	(SIFT_FSM_STAMP_OFF - sizeof(SiftFsmRootV2))
#define SIFT_FSM_STRUCT_OFF		(SIFT_FSM_ROOT_V2_OFF - sizeof(SiftFsmStructQueue))
#define SIFT_FSM_STRUCT_FENCE_OFF (SIFT_FSM_STRUCT_OFF - SIFT_FSM_STRUCT_FENCE_BYTES)
#define SIFT_FSM_ROOT_SLABS_V3	((SIFT_FSM_STRUCT_OFF - SIFT_FSM_SLAB_ARRAY_OFF) / sizeof(SiftFsmSlab))
#define SIFT_FSM_ROOT_SLABS		((SIFT_FSM_STRUCT_FENCE_OFF - SIFT_FSM_SLAB_ARRAY_OFF) / sizeof(SiftFsmSlab))

StaticAssertDecl(BLCKSZ != 8192 || SIFT_FSM_STRUCT_OFF == 8088, "the structural queue starts at byte 8088 of the allocator root payload");
StaticAssertDecl(BLCKSZ != 8192 || SIFT_FSM_ROOT_SLABS == 198, "the v3 root holds 198 slab descriptors");

StaticAssertDecl(BLCKSZ != 8192 || SIFT_FSM_ROOT_V2_OFF == 8120, "the v2 summary starts at byte 8120 of the allocator root payload");

/*
 * A page of the chain of the slabs that the root has no room for (core/f2/fsm/chain.c): it occupies a block of its first slab, claimed with it in one record, and leaves the chain with that
 * slab once the page holds nothing else. While the root names a chain, the metapage carries SIFT_ROCOMPAT_FSM_CHAIN.
 */
#define SIFT_FSM_CHAIN_MAGIC	0x46534C42U		/* "FSLB" */

typedef struct SiftFsmChainPageData
{
	uint32		magic;
	uint16		flags;
	uint16		pad;
	uint32		crc32c;
	uint32		pad2;
	SiftFsmSlabTable slabs;
} SiftFsmChainPageData;

StaticAssertDecl(offsetof(SiftFsmChainPageData, slabs) == 16, "SiftFsmChainPageData header is 16 bytes");

#define SIFT_FSM_CHAIN_SLABS	((SIFT_PAGE_PAYLOAD - offsetof(SiftFsmChainPageData, slabs.slab)) / sizeof(SiftFsmSlab))

/*
 * The slabs of the root and of its chain as one list sorted by ascending slab->start (base), read under the lock of the root that the caller holds (the pages of the chain only change under its
 * exclusive lock): slab[k] is on page on[k] (0 the root, which the caller holds, the others copies). has_free_bits and lowest_free maintain O(1) lowest-address free slab lookup alongside O(log S)
 * binary search in sift_fsm_dir_find. A writer gives the record its changes go to (core/f2/fsm/int.h), which registers a page of the chain the first time it changes it.
 */
#define SIFT_FSM_DIR_INDEXED	1

typedef struct SiftFsmSlabDir
{
	Relation	rel;
	SiftXlog   *x;
	uint32		n;
	SiftFsmSlab **slab;			/* sorted in ascending slab->start order */
	int		   *on;
	uint64	   *has_free_bits;	/* 1 bit per slab k (0..n-1): set iff slab[k] has a free block */
	uint64	   *has_partial_bits;	/* 1 bit per slab k: set iff slab[k] is a warm/partially-occupied slab with free space */
	uint32		has_free_words;
	int			lowest_free;	/* lowest k with has_free_bits[k] set, or -1 */
	int			lowest_partial;	/* lowest k with has_partial_bits[k] set, or -1 */
	int			npages;
	int			maxpages;
	BlockNumber *blk;			/* blk[0] is the root */
	Page	   *page;
	bool	   *own;			/* a copy of the page, not the root of the caller or a page of the record */
} SiftFsmSlabDir;

extern SiftFsmSlabDir sift_fsm_dir_read(Relation rel, Page root, SiftXlog *x);
extern void sift_fsm_dir_free(SiftFsmSlabDir *d);

#define SIFT_FSM_PAGE_DEFERRED	(UINT16_C(1) << 0)
#define SIFT_FSM_PAGE_STRUCT_BATCH (UINT16_C(1) << 1)
#define SIFT_FSM_CLASS_QUEUE	SIFT_FSM_NCLASSES		/* size_class of a page of the queue of released extents */

#define SIFT_FSM_CLASS_STRUCT_Q (SIFT_FSM_CLASS_QUEUE + 1)

typedef struct SiftFsmExtent
{
	BlockNumber start;
	uint32		nblocks;
	union
	{
		FullTransactionId safexid;
		uint64 retire_epoch;
	};
} SiftFsmExtent;

StaticAssertDecl(sizeof(SiftFsmExtent) == 16, "SiftFsmExtent must be 16 bytes");

typedef struct SiftFsmPageData
{
	uint32		magic;
	uint16		flags;			/* SIFT_FSM_PAGE_DEFERRED: a page of the queue */
	uint16		size_class;
	uint32		crc32c;
	uint32		nentries;
	BlockNumber next_blk;
	uint32		pad;			/* SIFT_FSM_CLASS_STRUCT_Q: logical head offset (nonzero gated on SIFT_F24_FSM_STRUCT_HEAD) */
	SiftFsmExtent ext[FLEXIBLE_ARRAY_MEMBER];
} SiftFsmPageData;

StaticAssertDecl(offsetof(SiftFsmPageData, ext) == 24, "SiftFsmPageData header is 24 bytes");

#define SIFT_FSM_PAGE_CAP		((SIFT_PAGE_PAYLOAD - offsetof(SiftFsmPageData, ext)) / sizeof(SiftFsmExtent))
#define SIFT_FSM_QUEUE_CAP (SIFT_FSM_PAGE_CAP - 3)
/* The root page (block 1) of an index being created: no free extent, nothing queued, and the first metadata slab [slab_start, slab_start + SIFT_FSM_SLAB_FIRST) free but for its first block (the root of the partition directory) */
extern void sift_fsm_build_root(Page page, BlockNumber slab_start);

/*
 * One extent of exactly nblocks (at most 1024): cut off the front of a free extent that holds it, whose rest goes back to the lists, or cut from the end of the relation. Logged before the caller
 * writes a block of it (P3).
 */
extern SiftExtent sift_fsm_alloc(Relation rel, uint32 nblocks);
struct SiftBulkRun;
extern void sift_fsm_alloc_bulk_extent(Relation rel, uint32 want_blocks, SiftExtent *out, struct SiftBulkRun **run_out);
extern bool sift_fsm_try_bulk_extent(Relation rel, uint32 want_blocks, SiftExtent *out);

/* npages in extents that all lie below block max_blk, lowest first: power-of-two pieces, or with one_run one extent of all of them when one lies no higher than the first piece (what a part moved down needs); the number of extents, or 0 when the free space below max_blk does not hold them (the file never grows for it) */
extern int	sift_fsm_alloc_below(Relation rel, uint64 npages, BlockNumber max_blk, bool one_run, SiftExtent *out, int max);

/* Allocate the stream in extents of at most chunk blocks, advancing next after each allocation. */
extern int sift_fsm_alloc_stream(Relation rel, uint64 nblocks, SiftExtent *out, int max);
extern void sift_fsm_alloc_stream_into(Relation rel, uint64 nblocks, uint32 chunk, SiftExtent *out, int max, volatile int *next);

/*
 * One page of metadata, from the bitmaps of the slabs (a new slab is taken from the data zone when all are full): from the pool of pages that writers of the file took in advance (core/shm/lease.h) when
 * it has one, which takes no exclusive lock of block 0 and one record of the root for a batch of them
 */
extern BlockNumber sift_fsm_alloc_meta_page(Relation rel);
extern bool sift_fsm_meta_has_spare(Relation rel);

/* The pages of the pool of the file go back to the slabs: before whoever looks for the pages that nothing names (the sweep of the orphans, the check of the blocks) */
extern void sift_fsm_meta_pool_drain(Relation rel);

/* Queues the extents for reuse once safexid is past the horizon (an invalid safexid: at once); a one-block extent of a slab goes back to its bitmap at that time */
extern void sift_fsm_release(Relation rel, const SiftExtent *ext, int n, FullTransactionId safexid);

/* The remaining ownership is updated before each committed batch gives up its buffers. */
extern void sift_fsm_release_unpublished(Relation rel, SiftExtent *ext, int *n);
extern void sift_fsm_release_unpublished_quiet(Relation rel, SiftExtent *ext, int *n);
extern void sift_fsm_release_unpublished_blocks(Relation rel, const BlockNumber *blocks, int *n);
extern void sift_fsm_release_unpublished_blocks_quiet(Relation rel, const BlockNumber *blocks, int *n);

/* Error-safe quiet release for unwind paths: catches any secondary error, flushes it, and notes orphans so the caller's original error is never masked */
extern void sift_fsm_release_quiet(Relation rel, const SiftExtent *ext, int n, FullTransactionId safexid);
extern void sift_fsm_release_blocks_quiet(Relation rel, const BlockNumber *blks, int n);

/*
 * The same inside the record of a manifest commit (P2): sift_fsm_prepare_release makes room at the head of the queue for n <= SIFT_FSM_QUEUE_CAP extents (its own record, under block 0 of its own:
 * it may grow the metadata slabs, extend the relation and reclaim) before the commit takes block 0; under it, sift_fsm_release_room tells whether the room is still there (no other release took it
 * meanwhile) and sift_fsm_release_in adds the extents to x, where the commit registered block 0 (the root and the tail page, no other).
 */
/* ERROR (54000) when a high-water mark at start moved n blocks on would reach the virtual lock blocks of the relation (SIFT_F2_LOCK_FLOOR) */
extern void sift_fsm_high_water_check(Relation rel, BlockNumber start, uint32 n);
extern void sift_fsm_prepare_release(Relation rel, int n);
extern Buffer sift_fsm_reserve_release(Relation rel, int n, int nstruct);
extern bool sift_fsm_release_room(Relation rel, int n);
extern bool sift_fsm_prepare_struct_release(Relation rel, int n);
extern bool sift_fsm_struct_release_room(Relation rel, int n);
extern void sift_fsm_release_in(Relation rel, SiftXlog *x, const SiftExtent *ext, int n, FullTransactionId safexid);

/* Moves the extents whose safexid has passed the horizon to the free lists, coalesced and cut into classes again; returns the blocks that became free */
extern void sift_fsm_reclaim_maintenance(Relation rel);
extern uint64 sift_fsm_reclaim(Relation rel);

/* Under AccessExclusiveLock no reader of an older manifest remains. keep_empty retains the empty allocator slabs for the caller. */
extern uint64 sift_fsm_reclaim_exclusive(Relation rel, bool keep_empty);

/*
 * Gives the extents that nothing names back to the allocator: what a crash, or a failure after the write of a part and before the commit that names it, leaves allocated. It has the relation to itself
 * (ExclusiveLock, which no standby replays, taken without waiting unless held, the load lock, no VACUUM reading the manifest) and frees nothing, DEBUG1 says why, when the relation holds
 * what it cannot name (core/f2/fsm/sweep.c); the blocks freed. sift_fsm_tail_shrink, which every VACUUM ends with, runs it until it completes once for each relation and server start, and again after an error path left extents (sift_fsm_note_orphans).
 */
extern uint64 sift_fsm_sweep_orphans(Relation rel);

/* Whether this server has not swept the orphans of the relation yet, or an error path left extents in it since: until a complete sweep, what a crash or that error left allocated is not a leak */
extern bool sift_fsm_sweep_due(Relation rel);
/* Records that a freshly built relation has no orphans from an earlier server start (swept_start = the life of the shared memory) */
extern void sift_fsm_mark_clean_init(Relation rel);

/* An error path of a writer could not give back the extents it took: the next VACUUM sweeps the relation (no lock is taken, no page is read) */
extern void sift_fsm_note_orphans(const RelFileLocator *loc);

/* Records that this backend has uncommitted FSM allocations for rel so FATAL/ABORT exit paths always note orphans */
extern void sift_fsm_track_alloc(Relation rel);

/* Whether every extent of the relation has a name that a pass over its parts finds: a sift_table keeps its wide values in extents that only a granule or a micro-slab names, so a table with a column of variable length has not */
extern bool sift_fsm_names_all_extents(Relation rel);

typedef struct SiftFsmStats
{
	uint64		class_blocks[SIFT_FSM_NCLASSES];
	uint32		class_extents[SIFT_FSM_NCLASSES];
	uint64		meta_free;
	uint64		meta_total;
	uint64		struct_pending_blocks;
	uint64		meta_idle;		/* the blocks of the slabs with no page in use that can be given back */
	uint64		quarantine_blocks;
	uint64		tail_blocks;	/* the free and queued blocks that end at the high-water mark: what a cut of the file can give back */
	uint32		quarantine_extents;
	uint32		pages;			/* blocks held by the lists themselves */
} SiftFsmStats;

/* Walks every list and checks it (counts, magics, checksums, no block twice); ERROR when the allocator is damaged */
extern SiftFsmStats sift_fsm_check(Relation rel);
/* What holds the quarantine of released extents back, in O(1): its blocks, the oldest valid safexid in the queue, the horizons a reclaim compares it with and whether a VACUUM reads */
typedef struct SiftFsmQuarantinePeek
{
	uint64		blocks;
	FullTransactionId min_safexid;	/* invalid: the queue has no valid safexid */
	FullTransactionId horizon;
	FullTransactionId standby_horizon;	/* effective standby lag horizon (matching reclaim.c) */
	FullTransactionId feedback_horizon;	/* invalid: no physical standby feedback xmin */
	uint64		struct_pending_blocks;
	bool		vacuum_reading;
	bool		struct_reader_blocked;
	bool		struct_replay_blocked;
} SiftFsmQuarantinePeek;

#include "core/ops.h"

extern FullTransactionId sift_fsm_quarantine_lag(Relation rel, uint64 held, FullTransactionId standby_lag);
extern SiftFsmQuarantinePeek sift_fsm_quarantine_peek(Relation rel);
extern const char *sift_fsm_reclaim_blocker(Relation rel, const SiftFsmQuarantinePeek *p);
extern SiftShrinkBlock sift_fsm_tail_blocker(Relation rel);
extern SiftShrinkBlock sift_fsm_shrink_block(Relation rel, uint16 shrink_blocked);

#define SIFT_FSM_PIN_BACKPRESSURE_PCT	30
#define SIFT_FSM_PIN_MIN_BLOCKS			32

/* O(1) counts from Block 1 (SIFT_FSM_BLKNO) without walking or sorting the free lists */
extern SiftFsmStats sift_fsm_stats_fast(Relation rel);
extern uint64 sift_fsm_tail_blocks_fast(Relation rel, BlockNumber hw, BlockNumber nblocks);
extern BlockNumber sift_fsm_effective_high_water(Relation rel, BlockNumber hw, BlockNumber nblocks);
extern uint64 sift_fsm_reusable_blocks(Relation rel);

typedef struct SiftFsmRecycleCounters
{
	uint64		slabs_recycled;
	uint64		suffix_blocks_recycled;
	uint64		pages_recycled;
	uint64		sparse_pages_rehomed;
	uint64		dir_scans;
} SiftFsmRecycleCounters;

extern SiftFsmRecycleCounters sift_fsm_recycle_counters;
/* True when MVCC quarantine holds >= min_blocks (or SIFT_FSM_PIN_MIN_BLOCKS) and >= 30% of live blocks after attempting reclaim */
extern bool sift_fsm_quarantine_backpressure_min(Relation rel, uint64 min_blocks);
extern bool sift_fsm_quarantine_backpressure(Relation rel);
extern bool sift_fsm_quarantine_backpressure_for(Relation rel, uint64 extra_blocks);

/*
 * The free run at the end of the file given back: the matured extents are reclaimed (under the lock of the cut, the quarantined ones too: no reader of an older manifest can be there), and when at least SIFT_TAIL_SHRINK_FREE_PCT of the blocks are free (and at least
 * SIFT_TAIL_SHRINK_MIN_BLOCKS of them) the run that ends at the high-water mark is left out of the lists and the mark lowered to its start in one record, then the file is cut (P7). While a standby streams
 * nothing is cut under sift.standby_conflicts (standby_skipped): a standby replays the lock of the cut and cancels the queries that hold the relation there. With it off the file is cut as a
 * VACUUM of a heap cuts it, and the quarantined extents of the cut are only those released before the standby-safe horizon (core/maint/pace.h). The standby guard precedes the sweep and reclaim.
 * The cut tries AccessExclusiveLock on the index without ever queueing for it, every SIFT_TAIL_SHRINK_WAIT_MS ms: SIFT_TAIL_SHRINK_FOREGROUND_TRIES times in a VACUUM of a session,
 * SIFT_TAIL_SHRINK_BACKGROUND_TRIES times in autovacuum and in the workers of sift, where a worker stops at once while a job of a higher tier waits for a worker. Still busy, nothing is cut
 * and lock_skipped says so (a later pass tries again).
 */
#define SIFT_TAIL_SHRINK_FREE_PCT	3
#define SIFT_TAIL_SHRINK_MIN_BLOCKS	4
#define SIFT_TAIL_SHRINK_WAIT_MS	5
#define SIFT_TAIL_SHRINK_FOREGROUND_TRIES	50
#define SIFT_TAIL_SHRINK_BACKGROUND_TRIES	10

#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_tail_wait_gate;	/* sift.test_tail_wait_gate */
#define SIFT_TAIL_WAIT_GATE() sift_test_hold(sift_test_tail_wait_gate)
#else
#define SIFT_TAIL_WAIT_GATE() ((void) 0)
#endif

typedef struct SiftTailShrinkResult
{
	uint64		blocks_truncated;
	bool		lock_skipped;
	bool		standby_skipped;
} SiftTailShrinkResult;

typedef struct SiftTailCoarse
{
	uint64		reusable;
	uint64		quarantine;
	uint64		meta_free;		/* meta_free_count + popcount(pool_mask) */
	uint64		struct_pending;
	uint64		beyond_hw;		/* nblocks > hw ? nblocks - hw : 0 */
	uint64		total;			/* sum of the five above */
} SiftTailCoarse;

extern const char *sift_fsm_tail_policy(void);
extern bool sift_fsm_tail_enough(uint64 blocks, BlockNumber total, bool relocated);
extern SiftTailCoarse sift_fsm_tail_coarse(Relation rel, BlockNumber hw, BlockNumber nblocks);
extern bool sift_fsm_tail_coarse_eligible(const SiftTailCoarse *coarse, BlockNumber hw, bool relocated);
extern uint64 sift_fsm_tail_pending_meta_blocks(Relation rel, BlockNumber end);
extern SiftTailShrinkResult sift_fsm_tail_lock(Relation rel, bool retry_worker);
extern uint64 sift_fsm_suffix_blocks(Relation rel, BlockNumber nblocks, uint64 *matured);
extern SiftTailShrinkResult sift_fsm_tail_shrink(Relation rel, bool relocated);
/* A scan or cursor of this backend has the relation open besides its caller: the AccessExclusiveLock of an exclusive cut, which never conflicts with the backend's own locks, keeps no reader of an older manifest out then */
extern bool sift_fsm_scanned_here(Relation rel);

/* The free blocks this backend holds for the relation file (the extents a move of a part prefers) are dropped with the file: set_new_filelocator and TRUNCATE (core/f2/fsm/cache.c) */
extern void sift_fsm_cache_discard_rel(Relation rel);

/* Is the block one of a metadata slab */
extern bool sift_fsm_is_meta_block(Relation rel, BlockNumber blk);

/*
 * The pages in use of the metadata slabs that start at or above from that the free pages of the slabs below it do not hold (0: all fit): a commit that rewrites a page takes the lowest free one.
 * for_move: the pages that the commits which move them write, and the reserve the slabs must keep free for the ones above to be given back, are asked of the slabs below too.
 */
extern Relation sift_fsm_meta_move_set(Relation rel);
extern bool sift_fsm_move_meta_below(Relation rel, BlockNumber cut, uint32 pages);
extern uint32 sift_fsm_meta_short_below(Relation rel, BlockNumber from, bool for_move);


/* The start of the highest metadata slab if it pins the tail or can be freed with room already below it. */
extern BlockNumber sift_fsm_slab_rehome_start(Relation rel, BlockNumber end);
extern BlockNumber sift_fsm_rehome_cut(Relation rel, BlockNumber top, BlockNumber end);
extern bool sift_fsm_rehome_ready(Relation rel, BlockNumber top, BlockNumber cut);

/* The pages in use of the metadata slabs that start at or above from */
extern uint32 sift_fsm_meta_used_from(Relation rel, BlockNumber from);

/* The free space under from becomes slabs as far as the slabs below it lack room for the pages of the ones at or above it to be moved down and for those to leave the file; false when the slabs below, with all the space that was there, still do not hold the pages in use above */
extern bool sift_fsm_slab_room_below(Relation rel, BlockNumber from);

/* The pages of the lists of the allocator (the free extents of each class and the queue) that lie at or above from are written to the lowest free pages of the slabs, when those are lower; the pages moved */
extern uint32 sift_fsm_rehome_lists(Relation rel, BlockNumber from);

#endif							/* SIFT_FSM_H */
