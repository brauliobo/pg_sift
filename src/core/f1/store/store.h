/*
 * core/f1/store/store.h - page IO, metapage/directory access, extent allocation,
 * segment byte streams and WAL helpers.
 *
 * Only this module reads or writes the metapage, the directory and the free
 * list. Crash-safety protocol (recovery relies on these, in WAL order):
 *
 * P1 Reachability. A page becomes reachable only from the directory, the free
 *    list or the metapage. Its content is WAL-logged (full image) before the
 *    record that makes it reachable, so replay never exposes an unlogged page.
 * P2 Atomic switch. Segment add/drop/replace, metapage totals and the freeing
 *    of dropped extents are one generic WAL record: metapage, directory, at
 *    most one free-list page, at most one caller page (registered in that
 *    order, which is also the buffer lock order on a standby). Releases that
 *    do not fit an existing free-list page go to new free-list pages that are
 *    logged first and linked by that same record.
 * P3 Allocation. Taking blocks off the free list, or raising high_water, is
 *    logged before the blocks are written. Extending the relation logs a full
 *    image of the new last block in the same record, so after replay the
 *    physical size is >= high_water. A crash between allocation and
 *    publication leaves orphans (allocated, unreferenced), never two owners;
 *    sift_store_orphans finds them for the sweep.
 * P4 Reuse. Released extents carry safexid = the releasing transaction's
 *    xid, assigned before the directory lock, so every snapshot that could
 *    hold the old directory has xmin <= safexid. They are reused once safexid
 *    precedes the index's GlobalVis horizon, i.e. as soon as the releasing
 *    transaction and those readers are gone. (In parallel mode, which cannot
 *    assign an xid, safexid is the next xid read after the lock: as safe,
 *    reusable once a later xid completes. A lazy VACUUM is left out of the
 *    snapshots and of the horizon, its xid included, so a reader that began
 *    after that xid was assigned could see it as passed: a VACUUM releases
 *    with the next xid too, and its truncation, which excludes every reader
 *    (P7), counts every released extent as reusable.) New content enters a reused
 *    block's buffer only inside the critical section that logs it, so
 *    WAL-before-data orders it after the release record.
 * P5 Standby. Generic WAL raises no recovery conflicts. Readers check page
 *    type/gen; a mismatch for a generation the replayed directory no longer
 *    lists raises ERRCODE_T_R_SERIALIZATION_FAILURE (retry), anything else is
 *    ERRCODE_INDEX_CORRUPTED.
 * P6 Generations. sift_store_new_gen logs the reservation before any page
 *    carries the gen, so durable pages never share a gen across segments.
 * P7 Truncation. The reusable free run at the end of the relation is given back
 *    in two steps, in this order: one record writes the free list without it
 *    and lowers high_water to its start (P2), then RelationTruncate cuts the
 *    file. A crash between them leaves a file longer than high_water, which
 *    allocation extends over and the next truncation cuts; the reverse order
 *    could leave the free list past the end. Only blocks that are reusable (P4)
 *    go, and the caller holds AccessExclusiveLock on the index (conditionally,
 *    like VACUUM's truncation of a heap): no backend then has a scan, a
 *    directory copy or an open write target, a standby replays the lock before
 *    the truncation and cancels what holds the index there, and the relcache
 *    entries (the write buffer appenders' cached lane tails) are invalidated before
 *    the lock is released.
 * P7a Online truncation. A VACUUM while a physical standby streams does not take that
 *    lock (the standby would stall every record behind it for as long as its longest
 *    query on the index runs): it takes an ExclusiveLock, which is not WAL-logged and
 *    keeps the writers out and not the readers, and gives back the free run only if
 *    every record in it is reusable by the horizon (the oldest snapshot of the server,
 *    the feedback of a standby included), the same test a rewrite applies before it
 *    reuses a block. A scan reads only the blocks its directory copy lists, which no
 *    snapshot that could hold a copy of it lists any more, so nothing reads the cut run.
 *    Records released after the oldest snapshot stay until it ends. The records cleared
 *    by the horizon are logged as a recovery conflict (sift.standby_conflicts), as for a
 *    reuse, for a standby that sends no feedback.
 *
 * Store records are not transactional and nothing here flushes WAL: a change
 * is durable once WAL is flushed past it, by the commit of a transaction that
 * has an xid and wrote WAL (a releasing sift_dir_update qualifies), the WAL
 * writer or a checkpoint. A crash may lose recent changes (whose blocks then
 * become orphans) but never exposes a partial one. Index content stays
 * durable through the commits of the inserting transactions.
 *
 * Readers must take a registered snapshot (MyProc->xmin) before sift_dir_read
 * and keep it for as long as they use the directory copy: that is what P4
 * waits for. Unlogged and temporary indexes skip WAL; under wal_level=minimal
 * a relfilenode created in the current transaction skips WAL and is synced at
 * commit.
 * P8 Liveness. A pass that clears the liveness bits of a directory (VACUUM, the fold of the tombstone marks) clears a unit with a record of its own, so a crash keeps a
 *    prefix of the pass. It visits the scope segments of a column index, which hold copies of rows of the other segments, before those (sift_dir_clear_order): the prefix
 *    may end a copy and keep its row, never keep a copy whose row is ended.
 */
#ifndef SIFT_STORE_H
#define SIFT_STORE_H
#include "core/host.h"
#include "core/f1/page.h"
#include "core/page.h"
#include "core/xlog.h"
#include "core/sift.h"
#ifdef SIFT_TESTING
/*
 * Testing knobs (sift.test_*, 0 = off): pages a SHARED write target writes before it fails, extents a
 * segment stream may use, a block allocated by another backend after every run a SHARED stream takes
 */
extern PGDLLIMPORT int sift_test_fail_pages;
extern PGDLLIMPORT int sift_test_max_extents;
extern PGDLLIMPORT bool sift_test_run_gap;
#endif
/*
 * ERROR (ERRCODE_INDEX_CORRUPTED, or serialization failure on a standby) on
 * mismatch. buf must be locked and be the only buffer lock the caller holds:
 * on a standby the mismatch path unlocks it to consult the directory.
 */
extern void sift_store_check_page(Relation index, Buffer buf, SiftPageType type, uint64 gen);
/*
 * Directory snapshot: plain copy of metapage + directory (invariant I3), of any number of entries up to SIFT_DIR_WIDE_MAX. It is one allocation made by
 * sift_dir_read and its end holds the segments, so a copy of the bytes sift_dir_bytes says is a copy of the snapshot (the shared views of a scan do that);
 * never declare one or size one with sizeof. chain lists the blocks of a chained directory, its root first, in the memory context of the read: it is meaningful in the snapshot
 * sift_dir_read returned and not in a copy of its bytes.
 */
typedef struct SiftDirSnapshot
{
	SiftMetaPageData meta;
	uint32		version;
	int			nsegs;
	bool		partial;		/* sift_dir_read_range left out entries of the directory */
	BlockNumber *chain;
	int			nchain;
	SiftSegEntry segs[FLEXIBLE_ARRAY_MEMBER];
} SiftDirSnapshot;
extern int	sift_dir_cap(const SiftMetaPageData *meta);
extern void sift_dir_part_inherit(const uint64 *old, int nold, const SiftSegEntry *neu, int nneu);
extern void sift_dir_part_replace(const uint64 *old, int nold, const SiftSegEntry *neu, int nneu, const uint8 (*lo)[SIFT_BOUND_BYTES]);
static inline bool
sift_dir_layout_differs(const SiftDirSnapshot *snap, uint32 hash)
{
	return snap->meta.analyzer_hash != hash && sift_segs_have_layout(snap->segs, snap->nsegs);
}
static inline void
sift_lane_layout_error(Relation index, const char *what)
{
	ereport(ERROR,
			(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
			 errmsg("index \"%s\" was built with other %s", RelationGetRelationName(index), what),
			 errhint("Use REINDEX to apply the new options.")));
}
static inline Size
sift_dir_bytes(const SiftDirSnapshot *dir)
{
	return offsetof(SiftDirSnapshot, segs) + dir->nsegs * sizeof(SiftSegEntry);
}
/* The caller holds no buffer lock: the metapage comes first in lock order */
extern uint32 sift_store_meta_flags(Relation index);
extern bool sift_store_meta_has_flag(Relation index, uint32 flag);
extern SiftDirSnapshot *sift_dir_read(Relation index);
extern SiftDirSnapshot *sift_dir_read_range(Relation index, const SiftKeyRange *keys);
extern SiftDirSnapshot *sift_dir_read_segs(Relation index);
extern SiftDirSnapshot *sift_dir_alloc(int n);
extern SiftDirSnapshot *sift_dir_copy(const SiftDirSnapshot *snap);
extern void sift_dir_free(SiftDirSnapshot *snap);
typedef struct SiftIndexStats SiftIndexStats;
extern void sift_bm25_stats_snap(Relation index, const SiftDirSnapshot *snap, SiftIndexStats *st);
extern bool sift_store_meta_peek(Relation index, uint32 *hash, uint32 *flags);
extern void sift_store_rekey_layout(Relation index, uint32 hash);
/*
 * The directory's version through a pinned directory buffer, without its content lock: for a reader that compares it with a version it
 * read before (sift_vis_sb_mask), once per superblock. The version is one aligned word that a directory update stores under the exclusive
 * lock, and the read follows the caller's earlier read with a read barrier, so a store that preceded what the caller saw is seen.
 */
extern Buffer sift_dir_pin(Relation index);
extern uint32 sift_dir_version_peek(Buffer dirbuf);
/* sift_dir_read, or the copy this backend kept of the directory when block 1 is still at its version (core/f1/store/dirmemo.c): for a reader that opens the index for each statement; no lock of block 0 or 1 */
extern SiftDirSnapshot *sift_dir_read_memo(Relation index);
/* The directory's version alone, read under its share lock: bumped by every directory update */
extern uint32 sift_dir_version(Relation index);
/*
 * Atomic directory update: locks metapage and directory exclusively, lets fn
 * edit working copies (fn must not ereport or allocate), records extents
 * released by the change in the free list with safexid = the caller's top
 * transaction id (assigned if needed, P4), and logs everything with one generic WAL
 * record (metapage, directory, free list page, at most one extra buffer
 * already exclusively locked by the caller, whose working copy fn edits; NULL
 * when there is none). fn may reserve generations (meta->next_gen++) and edit
 * totals; it must not touch high_water or freelist_head. Bumps the directory
 * version. Released blocks must be allocated and not already free.
 */
typedef void (*SiftDirMutator) (SiftMetaPageData *meta, SiftDirectoryData *dir, Page extra,
								void *arg);
typedef enum SiftChainBelowMode
{
	SIFT_CHAIN_BELOW_STRICT = 0,	/* ERROR 55000 when free blocks below chain_below do not hold the new chain */
	SIFT_CHAIN_BELOW_FALLBACK,		/* prefer below chain_below, fall back to normal allocation so segment publication never aborts */
	SIFT_CHAIN_BELOW_DEFER,			/* skip the update cleanly (*chain_deferred = true) when free blocks below chain_below run out */
} SiftChainBelowMode;
typedef struct SiftDirChange
{
	SiftDirMutator fn;			/* NULL: only release */
	void	   *arg;
	const SiftExtent *release;
	int			nrelease;
	Buffer		extra;			/* InvalidBuffer if none */
	bool		immediate;		/* no snapshot can hold the released extents (a relation still being written by its creator): reusable at once */
	int			nadd;			/* the entries fn adds to the directory at most (a mutator that only edits or removes: 0); the working copy has room for the entries it has and these */
	BlockNumber chain_below;	/* a chained directory: its pages at or above this block are written again below it (the shrink of the file); 0: they stay */
	SiftChainBelowMode chain_below_mode;	/* behavior when reusable free blocks below chain_below cannot hold the new chain */
	bool	   *chain_deferred;	/* optional out-flag: set true when SIFT_CHAIN_BELOW_DEFER skips the update */
} SiftDirChange;
typedef struct SiftWriteTarget SiftWriteTarget;
extern void sift_dir_update(Relation index, const SiftDirChange *chg);
/* The same for a step that wrote through wt (NULL: it wrote nothing): the blocks wt took belong to the directory from this update on, so a later error does not return them again */
extern void sift_dir_publish(Relation index, const SiftDirChange *chg, SiftWriteTarget *wt);
extern void sift_wt_publish(SiftWriteTarget *wt, const SiftDirChange *chg);
typedef bool (*SiftMetaMutator) (SiftMetaPageData *meta, void *arg);
extern void sift_meta_update(Relation index, SiftMetaMutator fn, void *arg);
extern uint64 sift_store_new_gen(Relation index);
extern bool sift_store_removable(Relation index, FullTransactionId xid);
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_space_crash;
extern PGDLLIMPORT bool sift_test_space_error;
extern void sift_store_space_test_point(int phase);
#define SIFT_SPACE_TEST_POINT(phase) sift_store_space_test_point(phase)
extern PGDLLIMPORT int sift_test_crash_dir;
extern PGDLLIMPORT int sift_test_crash_kind;
extern PGDLLIMPORT bool sift_test_crash_worker;
extern PGDLLIMPORT bool sift_test_crash_chain;
extern PGDLLIMPORT int sift_test_dir_updates;
extern void sift_store_dir_test_point(bool after);
extern void sift_store_dir_test_chain_point(void);
#define SIFT_DIR_TEST_POINT(after) sift_store_dir_test_point(after)
#define SIFT_DIR_TEST_CHAIN_POINT() sift_store_dir_test_chain_point()
extern void sift_store_dir_test_enter(void);
extern void sift_store_dir_test_leave(bool publish);
extern void sift_store_dir_test_unlocked(void);
#define SIFT_DIR_TEST_UNLOCKED() sift_store_dir_test_unlocked()
#define SIFT_DIR_TEST_ENTER() sift_store_dir_test_enter()
#define SIFT_DIR_TEST_LEAVE(publish) sift_store_dir_test_leave(publish)
extern PGDLLIMPORT int sift_test_crash_clear;
extern PGDLLIMPORT int sift_test_clears;
extern void sift_store_clear_test_point(void);
#define SIFT_CLEAR_TEST_POINT() sift_store_clear_test_point()
#else
#define SIFT_SPACE_TEST_POINT(phase) ((void) 0)
#define SIFT_DIR_TEST_POINT(after) ((void) 0)
#define SIFT_DIR_TEST_CHAIN_POINT() ((void) 0)
#define SIFT_DIR_TEST_ENTER() ((void) 0)
#define SIFT_DIR_TEST_LEAVE(publish) ((void) 0)
#define SIFT_DIR_TEST_UNLOCKED() ((void) 0)
#define SIFT_CLEAR_TEST_POINT() ((void) 0)
#endif
/* Where each block of the runs a relocation reads from goes: old[i] is copied to fresh[i], and a block is found by its place in the runs sorted by start */
typedef struct SiftRelocMap
{
	int			n;
	const SiftExtent *old;
	const SiftExtent *fresh;
	int		   *by_start;
} SiftRelocMap;
typedef struct SiftCheck SiftCheck;
typedef struct SiftErrCtx SiftErrCtx;
typedef struct SiftF1VerifyOps
{
	const char *tracker_name, *cxt_name;
	void		(*step_store) (void *ctx);
	void		(*after_store) (void *ctx);
	void		(*step_segment) (void *ctx);
	void		(*step_totals) (void *ctx);
	bool		(*step_extra) (SiftCheck *ck, void *ctx);
	void		(*step_heap) (void *ctx);
	void		(*cleanup) (void *ctx);
	int			seg_test_gate;
} SiftF1VerifyOps;
extern void sift_f1_verify_run(SiftCheck *ck, Relation index, bool heapallindexed,
							   const SiftF1VerifyOps *ops, void *ctx,
							   SiftDirSnapshot **snap_p, const SiftSegEntry **seg_p,
							   MemoryContext *cxt_out, Snapshot *snap_out, SiftErrCtx *errctx);
/*
 * One call for every run of blocks the directory and the free list account for, in the order of the walk: what it is ("segment extent", "segment header",
 * "liveness run", "write buffer header", "write buffer page", "free extent", "free list page", "metapage and directory"), the generation of its segment (0 for none),
 * the first block, the blocks, and for a free extent whether the horizon still holds it (a snapshot may read it: it is not reusable yet)
 */
typedef void (*SiftExtentVisit) (void *arg, const char *what, uint64 gen, BlockNumber start, uint64 nblocks, bool pending);
extern void sift_store_extent_map(Relation index, SiftExtentVisit visit, void *arg);
/*
 * The free-list pages in chain order, each share-locked and validated while visit runs on it (blk is its block);
 * visit returns false to stop. metabuf is locked: it guards the list.
 */
typedef bool (*SiftFreeListVisit) (BlockNumber blk, const SiftFreeListData *fl, void *arg);
extern void sift_freelist_walk(Relation index, Buffer metabuf, SiftFreeListVisit visit, void *arg);
typedef struct SiftFreeStats
{
	int64		pages;			/* pages of the list itself */
	int64		records;
	int64		blocks;
	int64		reusable;		/* blocks whose releasing transactions are older than every snapshot */
	int64		largest;		/* largest free extent in blocks */
} SiftFreeStats;
extern SiftFreeStats sift_store_free_stats(Relation index);
extern void sift_store_init_meta(SiftWriteTarget *wt, const SiftOptions *opts, uint32 analyzer_hash, const char *analyzer_config);
extern void sift_store_init_meta_ex(SiftWriteTarget *wt, float4 k1, float4 b, uint32 analyzer_hash, uint32 flags);
extern int	sift_recycle(Relation index);
/*
 * Write targets (allocate in CurrentMemoryContext):
 *   BULK   ambuild into a new relfilenode: smgr_bulk_*, single writer, WAL
 *          skipped when not needed; blocks 0-1 are written at finish.
 *   INIT   ambuildempty: BULK on the init fork, always WAL-logged.
 *   LAYOUT the metapage and the empty directory of an empty relation that exists already (the first writer
 *          of a table): the pages reach the file only after their WAL is flushed.
 *   SHARED promotion/merge: shared buffers, each page logged as a full image
 *          when written; unused allocated blocks go back to the free list at
 *          finish.
 * Pages written through a target are reachable only after the caller
 * publishes them with sift_dir_update() after sift_wt_finish().
 */
typedef enum SiftWriteMode
{
	SIFT_WRITE_BULK,
	SIFT_WRITE_SHARED,
	SIFT_WRITE_INIT,
	SIFT_WRITE_LAYOUT
} SiftWriteMode;
extern SiftWriteTarget *sift_wt_begin(Relation index, SiftWriteMode mode);
extern bool sift_wt_bm25_f21(const SiftWriteTarget *wt);
extern Relation sift_wt_index(const SiftWriteTarget *wt);
extern void sift_wt_finish(SiftWriteTarget *wt);	/* flush + WAL-log all pages */
extern void sift_wt_expect(SiftWriteTarget *wt, uint64 bytes);
/*
 * SHARED targets: after an ERROR rolled the writing transaction back, gives every block the target
 * took (written or not, published or not: the caller found nothing published) back to the free list.
 */
extern void sift_wt_abort(SiftWriteTarget *wt);
/* SHARED targets: gives back extents of blocks the target took and wrote, that nothing published (a build merging its own runs); they are not the target's any more */
extern void sift_wt_release(SiftWriteTarget *wt, SiftExtent *ext, int n);
/*
 * Extents of a stream, the same bookkeeping in every store: the writer collects the blocks of its pages into extents
 * (runs of contiguous blocks), the reader maps a logical page to its block through the first logical page of each extent.
 */
typedef struct SiftExtentList
{
	SiftExtent *ext;
	int			n;
	int			cap;
	int			max;			/* extents a stream may use: what a header page lists, less for tests */
} SiftExtentList;
static inline void
sift_extlist_init(SiftExtentList *l)
{
	l->n = 0;
	l->cap = 8;
	l->max = SIFT_MAX_EXTENTS;
	l->ext = palloc(l->cap * sizeof(SiftExtent));
}
/* The next page of the stream is block blk: it extends the last extent when it follows it */
static inline void
sift_extlist_add(SiftExtentList *l, BlockNumber blk)
{
	SiftExtent *last = l->n > 0 ? &l->ext[l->n - 1] : NULL;
	if (last && last->start + last->nblocks == blk)
	{
		last->nblocks++;
		return;
	}
	if (l->n == l->max)
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("sift segment stream needs more than %d extents", l->max),
				 errhint("Run sift.merge() on the index so that the segment is rewritten contiguously, or REINDEX it if this repeats.")));
	if (l->n == l->cap)
	{
		l->cap *= 2;
		l->ext = repalloc(l->ext, l->cap * sizeof(SiftExtent));
	}
	l->ext[l->n++] = (SiftExtent) {blk, 1};
}
static inline uint64
sift_extents_pagestart(const SiftExtent *ext, int n, uint32 *pagestart)
{
	uint64		total = 0;
	for (int i = 0; i < n; i++)
	{
		pagestart[i] = total;
		total += ext[i].nblocks;
	}
	pagestart[n] = total;
	return total;
}
/* The block of logical page lpage; *hint is the extent of the last lookup, where the search starts */
static inline BlockNumber
sift_extents_block(const SiftExtent *ext, const uint32 *pagestart, int n, uint32 lpage, int *hint)
{
	int			lo = *hint;
	if (lpage < pagestart[lo] || lpage >= pagestart[lo + 1])
	{
		int			hi = n - 1;
		lo = 0;
		while (lo < hi)
		{
			int			mid = (lo + hi + 1) / 2;
			if (pagestart[mid] <= lpage)
				lo = mid;
			else
				hi = mid - 1;
		}
		*hint = lo;
	}
	return ext[lo].start + (lpage - pagestart[lo]);
}
/*
 * Sequential byte stream over extents allocated from a write target, as
 * SIFT_PT_DATA pages. Extents grow from 16 to 1024 blocks.
 */
typedef struct SiftStreamWriter SiftStreamWriter;
extern SiftStreamWriter *sift_sw_begin(SiftWriteTarget *wt, uint64 gen);
typedef void (*SiftWriteBytes)(void *arg, const void *data, Size len);
extern uint64 sift_sw_tell(const SiftStreamWriter *sw);
extern void sift_sw_write(SiftStreamWriter *sw, const void *data, size_t len);
extern void sift_sw_write_file(SiftStreamWriter *sw, BufFile *file, uint64 len);
extern void sift_sw_write_spool(SiftStreamWriter *sw, SiftSpool *sp);
extern void sift_sw_write_spool32(SiftStreamWriter *sw, SiftSpool *sp);
extern void sift_sw_align(SiftStreamWriter *sw, size_t align);
extern SiftExtent *sift_sw_finish(SiftStreamWriter *sw, int *nextents);
/*
 * Single non-stream pages (segment header, LIVE pages). The page must be
 * built with sift_page_init and pd_lower must cover its content.
 * sift_wt_reserve returns the first of nblocks contiguous blocks; each of
 * them must then be written with sift_wt_put_page.
 */
extern BlockNumber sift_wt_write_page(SiftWriteTarget *wt, Page page);
extern BlockNumber sift_wt_write_seghdr(SiftWriteTarget *wt, const SiftSegHeaderData *h, const SiftExtent *ext, uint32 n, const void *extra, uint32 extralen);
extern BlockNumber sift_wt_reserve(SiftWriteTarget *wt, uint32 nblocks);
/* The lowest reusable run below limit (up to want blocks, at least min), InvalidBlockNumber when none: a SHARED target only, the file is never extended */
extern BlockNumber sift_wt_reserve_below(SiftWriteTarget *wt, uint32 want, uint32 min, BlockNumber limit, uint32 *got);
extern void sift_wt_put_page(SiftWriteTarget *wt, BlockNumber blkno, Page page);
typedef bool (*SiftSrAheadFn) (void *arg, uint64 *off, uint64 *len);
#define SIFT_SR_PINS	8
/*
 * Stream reader over a segment's extents. sift_sr_get returns a pointer to
 * len bytes at logical offset off: into the buffer page when the range fits
 * one page (pinned + share-locked until the next call or release), else a
 * copy in scratch (caller-provided, >= len bytes). Page type/gen are checked
 * on every page change, and reads past a page's written bytes are corrupt.
 * sift_sr_init allocates a small extent index in CurrentMemoryContext;
 * the remaining fields are private.
 */
typedef struct SiftStreamReader
{
	Relation	index;
	MemoryContext mcxt;			/* where the read-ahead stream is made */
	const SiftExtent *extents;
	int			nextents;
	uint64		gen;
	Buffer		buf;			/* current page or InvalidBuffer: one of pin[] */
	BlockNumber blkno;
	bool		locked;			/* buf share-locked */
	Buffer		pin[SIFT_SR_PINS];	/* the pages gets went to last, most recent first (InvalidBuffer after them): pinned, never locked, so a get back to one is no buffer lookup */
	BlockNumber pin_blk[SIFT_SR_PINS];
	int			cur;			/* extent of the last lookup */
	uint32		npages;
	uint32	   *pagestart;		/* first logical page of each extent, [nextents + 1] */
	struct ReadStream *stream;	/* read-ahead in progress (sift_sr_ahead, sift_sr_prefetch) */
	SiftSrAheadFn ahead;		/* where the ranges to read ahead come from, until it has no more */
	void	   *ahead_arg;
	bool		cold;			/* reads waited for the device since sift_sr_release: the stream starts with the first range */
	int			slow;			/* ... counted */
	int			pf_cur;			/* extent hint of the stream's callback */
	uint32		pf_limit;		/* gets of this page on do not wait for the stream: they are not of the ranges it reads */
	uint32		pf_page;		/* next page of the range the callback yields from ... */
	uint32		pf_end;			/* ... and the page past it */
	Buffer		pf_buf;			/* the stream's next buffer, taken from it but not used yet, or InvalidBuffer */
	uint32		pf_buf_page;	/* its logical page */
	uint32		ra;				/* the pages of the last sequential read of that kind, doubled while the reads go on in order (0: the last miss was not one) */
	int64		miss_page;		/* the page of the last fetch that waited for the device (-9: none): a miss a page or two after it is a sequential read */
	struct BufferAccessStrategyData *bas;	/* the ring the reads go through (the maintenance ring of the process by default: NULL outside the maintenance worker) */
} SiftStreamReader;
extern void sift_sr_init(SiftStreamReader *sr, Relation index, const SiftExtent *extents,
						 int nextents, uint64 gen);
extern const void *sift_sr_get(SiftStreamReader *sr, uint64 off, size_t len, void *scratch);
extern void sift_sr_prefetch(SiftStreamReader *sr, uint64 off, uint64 len);
typedef struct SiftSrRange
{
	uint64		off;
	uint64		len;
} SiftSrRange;
extern uint64 sift_sr_read_ranges(const SiftStreamReader *sr, const SiftSrRange *r, int n);
extern void sift_sr_set_strategy(SiftStreamReader *sr, struct BufferAccessStrategyData *bas);
typedef struct SiftMultiRange
{
	const SiftStreamReader *sr;
	uint64		off;
	uint64		len;
} SiftMultiRange;
extern uint64 sift_sr_prefetch_multi(const SiftMultiRange *ranges, int n);
extern void sift_sr_ahead(SiftStreamReader *sr, SiftSrAheadFn next, void *arg, uint64 upto);
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_ahead_cold;
extern uint64 sift_test_sr_demand;
extern uint64 sift_test_sr_ahead;
#endif
extern void sift_sr_release(SiftStreamReader *sr);
/* Drops the share lock the last read left on its page (a pointer it returned is invalid): the caller may then serve interrupts */
extern void sift_sr_unlock(SiftStreamReader *sr);
extern void sift_sr_point(SiftStreamReader *sr);
/*
 * Blocks referenced by any directory entry, the free list or the metapage
 * and directory themselves (allocates in CurrentMemoryContext). ERROR if a
 * block is referenced twice or lies past the high-water mark.
 */
/* Every block of an immutable segment (header, streams, liveness run) as extents; palloc'd */
extern SiftExtent *sift_store_immutable_extents(Relation index, const SiftSegEntry *s, int *nextents);
extern void sift_store_verify(Relation index);
#ifdef SIFT_TESTING
extern Relation sift_test_open_index_am(Oid relid, LOCKMODE mode, const char *want);
#endif
#endif							/* SIFT_STORE_H */
