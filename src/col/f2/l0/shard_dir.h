/*
 * l0_shard_dir.h - the sharded active L0 slab of a hot partition: K lock-striped slab chains behind one directory page
 * (SIFT_L0_SLAB_SHARD_DIR), with O(1) reverse-linked appends, a directory scan for readers and the
 * two-phase copy-on-write flush that seals the active slabs while writers go on into a fresh directory.
 *
 * Pages are handled as BLCKSZ images through SiftL0PageIO, so the same code runs on buffers (generic WAL records) and on the
 * page store of the standalone test. No page type, GUC or reloption is added: the directory is a SIFT_PT_L0_SLAB page.
 */
#ifndef SIFT_L0_SHARD_DIR_H
#define SIFT_L0_SHARD_DIR_H

#include "col/f2/l0/group_commit.h"
#include "col/f2/l0/href.h"
#include "col/f2/l0/slab.h"
#include "col/f2/del/pend.h"

#include "access/transam.h"
#include "storage/bufpage.h"

#define SIFT_L0_SHARD_ABS_MAX		SIFT_L0_GC_MAX_SHARDS
#define SIFT_L0_SHARD_DIR_MAGIC		0x4C305344U		/* "L0SD" */

#define SIFT_L0_REC_PAGES			4		/* MAX_GENERIC_XLOG_PAGES: pages one WAL record may carry */
#define SIFT_L0_FRESH_MAX			(SIFT_L0_SHARD_ABS_MAX + 4)	/* the pages a directory and its shard slabs take together, and the successor pages of a record */

#define SIFT_L0_FLUSH_NONE			0U
#define SIFT_L0_FLUSH_ASYNC			1U		/* queue SIFT_MK_SLAB_FLUSH */
#define SIFT_L0_FLUSH_QUEUED		2U		/* a writer has queued it */
#define SIFT_L0_FLUSH_NOW			3U		/* the hard cap: the writer flushes inline */
#define SIFT_L0_FLUSH_RUNNING		4U		/* a writer is flushing it inline */

#define SIFT_L0_PAGE_DATA_OFFSET	SIFT_PAGE_DATA_OFFSET

/* The flags of SiftL0ShardDirData.dir_flags */
#define SIFT_L0_DIR_HEAPREF			UINT16_C(1)		/* the shard slabs are SIFT_L0_SLAB_HEAPREF chains */
#define SIFT_L0_DIR_PD_PAGES		UINT16_C(2)		/* pd_pages counts each pending-delete chain, uncapped */

typedef struct SiftL0ShardDirData
{
	uint32		dir_magic;
	uint16		nshards;
	uint16		dir_flags;
	uint64		dir_gen;
	BlockNumber draining_slab_blk;
	uint32		pad;
	BlockNumber slab_tail[SIFT_L0_SHARD_ABS_MAX];
	uint16		slab_pages[SIFT_L0_SHARD_ABS_MAX];
	uint32		slab_rows[SIFT_L0_SHARD_ABS_MAX];
	BlockNumber pd_tail[SIFT_L0_SHARD_ABS_MAX];
	uint16		pd_pages[SIFT_L0_SHARD_ABS_MAX];
} SiftL0ShardDirData;

StaticAssertDecl(sizeof(SiftL0ShardDirData) == 152, "SiftL0ShardDirData is 152 bytes");
StaticAssertDecl(sizeof(SiftL0SlabPageData) + sizeof(SiftL0ShardDirData) <= SIFT_PAGE_PAYLOAD,
				 "SiftL0ShardDirData must fit on one SIFT_PT_L0_SLAB page");

#define SIFT_L0_SL(pg)		((SiftL0SlabPageData *) ((char *) (pg) + SIFT_L0_PAGE_DATA_OFFSET))
#define SIFT_L0_PD(pg)		((SiftPendDelPageData *) ((char *) (pg) + SIFT_L0_PAGE_DATA_OFFSET))
static inline uint32
sift_l0_shard_of(int procno, uint32 nshards)
{
	return (uint32) procno & (nshards - 1);
}

typedef struct SiftL0PageIO
{
	void	   *ctx;
	BlockNumber (*alloc) (void *ctx);	/* a block from the local metadata batch (no Block-0 lock); its page is not formatted */
	bool		(*alloc_pooled) (void *ctx, BlockNumber *blks, int n);	/* n blocks from the pool of the file, all or none (false): no allocator, Block 0 or extension, for a writer under a shared lock */
	void		(*release) (void *ctx, const BlockNumber *blocks, int n);	/* to the FSM quarantine: readers of an older manifest may still hold it */
	void		(*record_begin) (void *ctx);
	char	   *(*record_page) (void *ctx, BlockNumber blk, SiftPageType type, bool full_image);	/* exclusively locked working copy (a full image is a page of type); at most SIFT_L0_REC_PAGES per record */
	void		(*record_done) (void *ctx);	/* one WAL record for every page of the record; unlocks them */
	void		(*record_abort) (void *ctx);
	const char *(*read_lock) (void *ctx, BlockNumber blk, SiftPageType type);	/* SIFT_BUF_LOCK_SHARE */
	void		(*read_unlock) (void *ctx, BlockNumber blk);
} SiftL0PageIO;

/* Cache line of one hot partition: where the writers go, so the fast path reads no directory page. Written under the stripes of the shards it changes */
typedef struct pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftL0ShardShm
{
	RelFileLocator locator;
	uint64		part_id;
	pg_atomic_uint64 write_epoch;
	pg_atomic_uint32 dir_blk;
	pg_atomic_uint32 nshards;
	pg_atomic_uint32 tail[SIFT_L0_SHARD_ABS_MAX];
	pg_atomic_uint32 pd_tail[SIFT_L0_SHARD_ABS_MAX];
	pg_atomic_uint32 flush_wanted;	/* SIFT_L0_FLUSH_* */
	pg_atomic_uint32 claimed;		/* the generation of the key above: 0 for an entry never used, odd while the key is being set */
	pg_atomic_uint32 heapref;		/* the shard slabs hold SiftL0HeapRef[] (SIFT_L0_DIR_HEAPREF), not batch records */
	pg_atomic_uint32 active;		/* the backends that hold the entry (sift_l0_hot_find, sift_l0_hot_claim): it is given to no other partition meanwhile */
} SiftL0ShardShm;

StaticAssertDecl(sizeof(SiftL0ShardShm) == PG_CACHE_LINE_SIZE, "SiftL0ShardShm is one cache line");

#define SIFT_L0_HOT_SLOTS			2048
#define SIFT_L0_HOT_PROBES			32

/*
 * The shared table of the hot partitions: a partition has its entry at the hash of its key or in the next SIFT_L0_HOT_PROBES - 1. An entry no backend holds goes to another partition, one
 * whose partition is cold first: the partition it leaves finds its directory in its anchor again and loads it into another entry (sift_l0_settle).
 */
typedef struct SiftL0HotTable
{
	SiftShmLock claim_lock;
	SiftL0ShardShm shm[SIFT_L0_HOT_SLOTS];
} SiftL0HotTable;

extern void sift_l0_hot_init(SiftL0HotTable *t, int tranche);

/* page and the payload callbacks run under the shared page lock. after_page runs after unlocking. */
typedef struct SiftL0ScanVisitor
{
	void		(*batch) (void *ctx, const SiftL0BatchHeader *rec);
	void		(*dels) (void *ctx, const SiftL0GcDel *dels, uint32 n);
	void		(*refs) (void *ctx, const SiftL0HeapRef *refs, uint32 n);	/* the references of a SIFT_L0_SLAB_HEAPREF page, oldest page last */
	void		(*page) (void *ctx, BlockNumber blk, const char *pg);
	void		(*after_page) (void *ctx, BlockNumber blk);
	void		(*slab) (void *ctx, BlockNumber head);	/* visit slab anchors without walking their data or delete chains */
	bool		(*stop) (void *ctx);
	void	   *ctx;
} SiftL0ScanVisitor;

/* Page images */

/* Whether the page is a directory, and a copy of it */
extern bool sift_l0_page_is_dir(const char *pg);

/* Reads the anchor (a directory or a cold single slab) and every chain it reaches; follow_draining adds the sealed directory a flush is still writing out */
extern void sift_l0_scan(const SiftL0PageIO *io, BlockNumber anchor, const SiftL0ScanVisitor *v, bool follow_draining);

typedef struct SiftL0Totals
{
	uint64		rows;
	uint32		pages;
	uint32		pd_pages;
} SiftL0Totals;

typedef void (*SiftL0AnchorFn) (void *ctx, BlockNumber new_anchor, SiftL0Totals totals);

typedef struct SiftL0Flush
{
	const SiftL0PageIO *io;
	SiftL0GroupCommit *gc;
	SiftL0ShardShm *shm;
	BlockNumber old_dir;
	BlockNumber active_dir;
	BlockNumber replacement;
	FullTransactionId floor;
	uint32 flush_now_pages;
} SiftL0Flush;

#ifndef SIFT_HREF_STANDALONE

#include "col/f2/l0/href_fetch.h"

/* The most references one slot of the group commit holds: a statement with more goes to the lock of the partition (a directory is flushed to a part first) */
#define SIFT_L0_HOT_MAX_REFS		(SIFT_L0_GC_MAX_BYTES / sizeof(SiftL0HeapRef))

#define SIFT_L0_NOT_HOT				2U
#define SIFT_L0_OTHER_KIND			3U
#define SIFT_L0_HOT_MOVED			5U

static inline bool
sift_l0_hot_result(uint32 hot, SiftL0Append *result)
{
	switch (hot)
	{
		case SIFT_L0_GC_APPLIED:
			*result = SIFT_L0_APPENDED;
			return true;
		case SIFT_L0_HOT_MOVED:
			*result = SIFT_L0_MOVED;
			return true;
		case SIFT_L0_OTHER_KIND:
			*result = SIFT_L0_NO_ROOM;
			return true;
		default:
			return false;
	}
}

/* Where a writer that holds the lock of the partition goes on: the cold chain, the directory (it leaves the lock and submits), or nowhere (the shared table is full) */
typedef enum SiftL0Route
{
	SIFT_L0_COLD,
	SIFT_L0_HOT,
	SIFT_L0_REFUSED
} SiftL0Route;

/* Whether the lock of the partition is held by another backend now (a probe that takes it and lets it go when it is free) */

/* Calls visit for every block a directory owns, its own, its slab and pending delete pages, and those of the directory it drains; ctx and the page as the scan has it share-locked */
extern void sift_l0_dir_pages(Relation rel, uint64 part_id, BlockNumber anchor, void (*visit) (void *ctx, BlockNumber blk, const char *pg), void *ctx);

/* The flushes of the slabs of this backend, counted by a testing build only (l0/stats_test.c): a cond of SIFT_L0_NOTE_IF is not evaluated in a release build */
typedef enum SiftL0Event
{
	SIFT_L0_EV_SLAB_FLUSH,		/* a slab or directory written out as a part */
	SIFT_L0_EV_HREF_FLUSH,		/* of those, a chain of heap references */
	SIFT_L0_EV_COLD_HREF_FLUSH,	/* a full cold chain of references a writer flushed before its append */
	SIFT_L0_EV_DIRECT_L1,		/* rows enough for level 1 written there, not to level 0 */
	SIFT_L0_EV_STORM_DEFER,		/* a writer that found the hard-cap flush of a directory run by another and went on */
	SIFT_L0_NEVENTS
} SiftL0Event;

#ifdef SIFT_TESTING
extern int64 sift_l0_events[SIFT_L0_NEVENTS];
#define SIFT_L0_NOTE_IF(cond, ev)	((cond) ? (void) sift_l0_events[ev]++ : (void) 0)
#else
#define SIFT_L0_NOTE_IF(cond, ev)	((void) 0)
#endif
#define SIFT_L0_NOTE(ev)			SIFT_L0_NOTE_IF(true, ev)

#endif							/* !SIFT_HREF_STANDALONE */

#endif							/* SIFT_L0_SHARD_DIR_H */
