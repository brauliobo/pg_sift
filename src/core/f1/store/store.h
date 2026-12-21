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
#include "core/store/relocate.h"

#include "core/f1/page.h"
#include "core/page_io.h"
#include "core/range.h"
#include "core/xlog.h"
#include "core/damage.h"
#include "core/spool.h"

#ifdef SIFT_TESTING
/*
 * Testing knobs (sift.test_*, 0 = off): pages a SHARED write target writes before it fails, extents a
 * segment stream may use, a block allocated by another backend after every run a SHARED stream takes
 */
extern PGDLLIMPORT int sift_test_fail_pages;
extern PGDLLIMPORT int sift_test_max_extents;
extern PGDLLIMPORT bool sift_test_run_gap;
extern void sift_store_test_init(void);
#endif

/* sift.standby_conflicts: reuse of released blocks is logged as a recovery conflict (log_reuse in core/f1/freelist/freelist.c) */
extern void sift_wal_flush_inserted(void);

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

/* The directory entries a writer keeps the index within: the policy of the writers (SIFT_DIR_POLICY_MAX; sift.test_limits lowers it), or for a sift_col index the capacity: its partitions make as many as its bytes ask */
extern int	sift_dir_cap(const SiftMetaPageData *meta);

/* The entries old[0..nold) a directory update replaces by neu[0..nneu), each a partition of its own, with the lineage the rules give it; lo: their lower bounds or NULL (core/f1/dirchain/dirchain.h) */
/* The entries neu[0..nneu) replace old[0..nold), all of one partition: they are in it (a rewrite, a vacuum step) */
extern void sift_dir_part_inherit(const uint64 *old, int nold, const SiftSegEntry *neu, int nneu);

extern void sift_dir_part_replace(const uint64 *old, int nold, const SiftSegEntry *neu, int nneu, const uint8 (*lo)[SIFT_BOUND_BYTES]);

/*
 * Do the segments of the index hold documents written under other options than hash (the analyzer of a BM25 index, the leaf list of a column index)? An index with
 * no such segment has written nothing under the options of its metapage, so they do not count: its first write takes the current ones (sift_lane_refresh)
 */
static inline bool
sift_dir_layout_differs(const SiftDirSnapshot *snap, uint32 hash)
{
	return snap->meta.analyzer_hash != hash && sift_segs_have_layout(snap->segs, snap->nsegs);
}

/* The one error of an index whose segments were written under other options than it has (a read or a write): 55000, REINDEX; what names the options, "analyzer options" or "column definitions" */
static inline void
sift_lane_layout_error(Relation index, const char *what)
{
	ereport(ERROR,
			(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
			 errmsg("index \"%s\" was built with other %s", RelationGetRelationName(index), what),
			 errhint("Use REINDEX to apply the new options.")));
}

/* The bytes of a directory copy that matter: the segments it lists, not the room for the most the directory holds */
static inline Size
sift_dir_bytes(const SiftDirSnapshot *dir)
{
	return offsetof(SiftDirSnapshot, segs) + dir->nsegs * sizeof(SiftSegEntry);
}

/* The caller holds no buffer lock: the metapage comes first in lock order */
/* The flags of the metapage, read alone: what the planner asks of each index it may use. An index whose file is empty is being built (a statement the build runs plans it): it has no flags */
extern uint32 sift_store_meta_flags(Relation index);
/* Whether the metapage holds the flag, read as it is: a page that is not a metapage holds none, and no error is raised for it (the report of the flags of an index that may be damaged) */
extern bool sift_store_meta_has_flag(Relation index, uint32 flag);
/* Atomically sets SIFT_META_BM25_64BIT and raises format_minor monotonically to SIFT_FORMAT_MINOR_BM25_F21 without rewriting existing 1.x segments; returns true if upgraded */
extern bool sift_store_meta_upgrade_bm25_f21(Relation index);
/* Returns the F1 metapage format_minor (0 if empty or not F1). */
extern uint16 sift_store_meta_minor(Relation index);
/* Atomically raises the F1 metapage format_minor to at least target_minor; returns true if upgraded. */
extern bool sift_store_meta_upgrade_minor(Relation index, uint16 target_minor);
extern SiftDirSnapshot *sift_dir_read(Relation index);
/* The directory of the partitions that may hold a key of the range, and the entries that are no partition's (core/range.h sift_range_span) */
extern SiftDirSnapshot *sift_dir_read_range(Relation index, const SiftKeyRange *keys);
extern SiftDirSnapshot *sift_dir_read_segs(Relation index);
/* An empty snapshot (zero entries, zero meta) with room for n entries */
extern SiftDirSnapshot *sift_dir_alloc(int n);
/* A copy of the snapshot in the current memory context, with no chain (the copy outlives the read) */
extern SiftDirSnapshot *sift_dir_copy(const SiftDirSnapshot *snap);
/* Frees a snapshot and the chain sift_dir_read listed with it */
extern void sift_dir_free(SiftDirSnapshot *snap);
typedef struct SiftIndexStats SiftIndexStats;
extern void sift_bm25_stats_snap(Relation index, const SiftDirSnapshot *snap, SiftIndexStats *st);
/* Replaces the snapshot a long-lived owner keeps in *slot (NULL at first) by a fresh read, kept in cxt */
extern void sift_dir_reload(Relation index, SiftDirSnapshot **slot, MemoryContext cxt);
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
extern bool sift_dir_corpus_stats(Relation index, uint64 *ndocs, uint64 *sum_dl, uint64 *seg_bytes);
/* The metapage of the index is written anew, in a truncated file whose directory versions start again: the copy kept of the directory before goes */
extern void sift_dir_memo_drop(Relation index);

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
/* Publish a completed SHARED write target; subsequent abort frees only unpublished allocations. */
extern void sift_wt_publish(SiftWriteTarget *wt, const SiftDirChange *chg);

/*
 * A change of the metapage alone, one WAL record: the directory is not touched, so its version stays and no scan that holds a copy of it is told of a change. fn changes the page and says
 * whether it did (false: nothing is logged). For what a reader keeps in the metapage that is not part of a segment switch (the scope counter, col/f1/scope/paid.c); not for the fields a switch of the
 * directory owns.
 */
typedef bool (*SiftMetaMutator) (SiftMetaPageData *meta, void *arg);
extern void sift_meta_update(Relation index, SiftMetaMutator fn, void *arg);

/* Reserves a fresh segment generation (logged, P6) */
extern uint64 sift_store_new_gen(Relation index);

/* Is xid older than every snapshot (the heap's GlobalVis horizon)? */
extern bool sift_store_removable(Relation index, FullTransactionId xid);

/*
 * While on, every extent released is reusable at once and every free record counts as reusable: for a caller that holds AccessExclusiveLock on
 * the relation (VACUUM's space step, sift_maint_space), which no scan, write buffer appender or other step can hold at the same time (P7).
 * The caller turns it off again before it releases the lock, also on error.
 */
extern void sift_store_space_exclusive(Relation index, bool on);
extern void sift_store_cut_online(bool on);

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
extern void sift_store_dir_test_books(void);
extern void sift_store_dir_test_unlocked(void);
#define SIFT_DIR_TEST_UNLOCKED() sift_store_dir_test_unlocked()
#define SIFT_DIR_TEST_ENTER() sift_store_dir_test_enter()
#define SIFT_DIR_TEST_LEAVE(publish) sift_store_dir_test_leave(publish)
#define SIFT_DIR_TEST_BOOKS() sift_store_dir_test_books()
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
#define SIFT_DIR_TEST_BOOKS() ((void) 0)
#define SIFT_DIR_TEST_UNLOCKED() ((void) 0)
#define SIFT_CLEAR_TEST_POINT() ((void) 0)
#endif
extern uint64 sift_store_space_written(void);

/* A host's extra physical links in a copied lane page. Edits only this page; no allocation or IO. */
/* Where each block of the runs a relocation reads from goes: old[i] is copied to fresh[i], and a block is found by its place in the runs sorted by start */
typedef struct SiftRelocMap
{
	int			n;
	const SiftExtent *old;
	const SiftExtent *fresh;
	int		   *by_start;
} SiftRelocMap;

extern BlockNumber sift_store_relocated_block(BlockNumber blk, const SiftRelocMap *map);

/* Copy through a tracked SHARED target into exact free runs below limit, within budget; zero if they do not fit. Publish with sift_wt_publish. */
extern uint64 sift_store_relocate(Relation rel, SiftWriteTarget *wt, const SiftSegEntry *entry, const SiftExtent *old, int n,
								 BlockNumber limit, uint64 budget, SiftSegEntry *fresh, SiftRelocatePage relocate_page);

/* Moves the highest runs of an immutable segment of an index, up to budget, into free runs below them; the header page is written again at the lowest free block. Zero if no free run lies below. Publish the entry and the released runs together with sift_wt_publish. */
extern uint64 sift_store_shift(Relation rel, SiftWriteTarget *wt, const SiftSegEntry *entry, uint64 budget, SiftSegEntry *fresh,
							   SiftExtent **release, int *nrelease);

/* The online shrink: moves what an immutable segment holds above keep, up to budget, into the reusable free runs below it (no exclusive lock, the allocator asked run by run); the header page is written again below as well. Zero if nothing moved. Publish the entry and the released runs together with sift_wt_publish. */
extern uint64 sift_store_shrink(Relation rel, SiftWriteTarget *wt, const SiftSegEntry *entry, BlockNumber keep, uint64 budget, SiftSegEntry *fresh,
								SiftExtent **release, int *nrelease);

/* The immutable segments of a directory, its chained pages and the reusable free runs, read once for the end the online shrink can move the file to */
typedef struct SiftShrinkLayout SiftShrinkLayout;
extern SiftShrinkLayout *sift_store_shrink_layout(Relation rel, const SiftDirSnapshot *snap);
extern void sift_store_shrink_layout_free(SiftShrinkLayout *l);
/* The blocks of the segments and of the chained directory at or above keep: what the shrink has to move */
extern int64 sift_store_shrink_above(const SiftShrinkLayout *l, BlockNumber keep);
/* Whether every block above keep moves below it, by the picks of sift_store_shrink and of the chain step (chain_spare more blocks when a chained page moves) */
extern bool sift_store_shrink_fits(const SiftShrinkLayout *l, BlockNumber keep, uint32 chain_spare);

typedef struct SiftSbRange
{
	uint32		lo, hi;
} SiftSbRange;

extern uint64 sift_dir_shared_sbs(const SiftDirSnapshot *snap, SiftSbRange **ranges_out, int *nranges_out, uint64 *listed_out);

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
extern int64 sift_store_free_below(Relation index, BlockNumber limit, uint32 min_run);

/* The reusable runs of at least min_run blocks, read once: the bisection of the space step probes it for the blocks free below a limit without a walk of the list each time */
typedef struct SiftFreeProfile SiftFreeProfile;
extern SiftFreeProfile *sift_store_free_profile(Relation index, uint32 min_run);
extern int64 sift_free_profile_below(const SiftFreeProfile *p, BlockNumber limit);
extern void sift_free_profile_free(SiftFreeProfile *p);

/*
 * Initializes metapage + empty directory (ambuild, ambuildempty) via a BULK
 * or INIT write target; the pages are written by sift_wt_finish with the
 * final high-water mark. A BULK build numbers its segments from gen 1 and
 * sets meta->next_gen when it publishes them.
 */
extern void sift_store_init_meta(SiftWriteTarget *wt, const SiftOptions *opts, uint32 analyzer_hash, const char *analyzer_config);
/* The same with the scoring constants and the metapage flags given (a column index: k1 = b = 0, schema hash, SIFT_COL_META_FLAG) */
extern void sift_store_init_meta_ex(SiftWriteTarget *wt, float4 k1, float4 b, uint32 analyzer_hash, uint32 flags);

/*
 * Allocation. Extents are runs of contiguous blocks; reused from the free
 * list when safexid is past the horizon (first fit), else by extending the
 * relation. With bufs, the nblocks (<= SIFT_ALLOC_MAX_LOCKED) returned
 * buffers are pinned, exclusively locked and initialized with type/gen, and
 * that initialization is already WAL-logged: callers log their own changes
 * as generic WAL deltas. With bufs = NULL (maintenance lock holders only) the
 * blocks are untouched; each must be initialized and logged in one critical
 * section before it is published.
 */
#define SIFT_ALLOC_MAX_LOCKED	32

extern Buffer sift_alloc_page(Relation index, SiftPageType type, uint64 gen);
extern BlockNumber sift_alloc_extent(Relation index, uint32 nblocks, SiftPageType type,
									 uint64 gen, Buffer *bufs);

/*
 * Clears the safexid of free-list records past the horizon and coalesces
 * adjacent reusable records; returns the number of records made reusable.
 * Allocation also checks the horizon itself, so this only speeds it up.
 */
extern int	sift_recycle(Relation index);

/*
 * Blocks at the end of the file that sift_store_truncate would give back (an estimate: the free
 * list can change before the caller has the lock).
 */
extern BlockNumber sift_store_tail_blocks(Relation index);

/*
 * Gives back the blocks at the end of the relation that are free (and reusable) and the file past
 * high_water (P7); returns how many. The caller holds AccessExclusiveLock on the index and the
 * maintenance lock exclusively. Frees the list's own pages as well when they are in the way.
 */
extern BlockNumber sift_store_truncate(Relation index);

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
extern void sift_wt_bulk_pages(SiftWriteTarget *wt, Size bytes);
/* Whether a write target should emit Format 2.1 64-bit BM25 segments (persisted metapage flag, never session GUC) */
extern bool sift_wt_bm25_f21(const SiftWriteTarget *wt);
/* The index a target writes */
extern Relation sift_wt_index(const SiftWriteTarget *wt);
extern void sift_wt_finish(SiftWriteTarget *wt);	/* flush + WAL-log all pages */
#ifdef SIFT_TESTING
/* core/f1/store/test.c: a test segment of payload bytes of content seed (0: zeros), written in pieces and aligned as the header records */
extern void sift_test_write_segment(SiftWriteTarget *wt, uint64 gen, uint64 payload, uint64 seed, uint32 piece, uint32 align,
									SiftSegEntry *entry);
#endif

/*
 * SHARED targets: the bytes the streams written through wt will take about (upper bound of a merge,
 * a promotion's write buffer pages). Streams then reuse free space in runs as short as a 256th of it
 * rather than extending the file for long ones.
 */
extern void sift_wt_expect(SiftWriteTarget *wt, uint64 bytes);

/*
 * SHARED targets: makes the I/O charged to wt (a page written through it, and what sift_wt_charge adds for pages the caller reads)
 * sleep for every 16 pages as the pacer says for a step of tier (a SiftPacerTier, core/maint/pacer.h), like vacuum_cost_delay; a target that is not paced (the default) never sleeps.
 */
extern void sift_wt_charge(SiftWriteTarget *wt, uint64 pages);

/*
 * SHARED targets: the page that would take the WAL this backend wrote since this call past kb_per_sec kilobytes per second waits (interruptibly)
 * before it is written, so a long merge cannot take the WAL of the foreground; 0 (the default) never waits.
 */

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

/* Appends the run of nblocks from start to ext[0..*n), joining the last run when it ends at start (ext has room for one more) */
static inline void
sift_extent_push(SiftExtent *ext, int *n, BlockNumber start, uint32 nblocks)
{
	if (*n > 0 && ext[*n - 1].start + ext[*n - 1].nblocks == start)
		ext[*n - 1].nblocks += nblocks;
	else
		ext[(*n)++] = (SiftExtent) {start, nblocks};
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

/* pagestart[i] = first logical page of extent i, pagestart[n] = the pages of the stream (returned) */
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
/* PostgreSQL host only: a stream whose bytes go to file (offsets count from 0), for a range of a segment that another process appends (bm25/build/ranges.c) */
extern SiftStreamWriter *sift_sw_begin_spool(SiftSpool *spool);
typedef void (*SiftWriteBytes)(void *arg, const void *data, Size len);
extern SiftStreamWriter *sift_sw_begin_emit(SiftWriteBytes emit, void *arg);
extern uint64 sift_sw_tell(const SiftStreamWriter *sw);
extern void sift_sw_write(SiftStreamWriter *sw, const void *data, size_t len);
/* The first len bytes of a temporary file (the spool of a section written out of order), from its start */
extern void sift_sw_write_file(SiftStreamWriter *sw, BufFile *file, uint64 len);
/* All of a spool, which is closed after */
extern void sift_sw_write_spool(SiftStreamWriter *sw, SiftSpool *sp);
/* A spool of uint64 values, each written as its low 32 bits; the spool is closed after */
extern void sift_sw_write_spool32(SiftStreamWriter *sw, SiftSpool *sp);

/*
 * Zero-pads (align: power of two <= SIFT_SIMD_ALIGN) so the next byte's
 * address inside its page buffer is a multiple of align. Buffer pages are
 * PG_IO_ALIGN_SIZE-aligned, so direct pointers from sift_sr_get to data that
 * fits one page are then SIMD-aligned. Logical offsets are not multiples of
 * align (pages hold SIFT_PAGE_PAYLOAD bytes from SIFT_PAGE_DATA_OFFSET).
 */
extern void sift_sw_align(SiftStreamWriter *sw, size_t align);

/* Returns the extent list in stream order (palloc'd), *nextents set */
extern SiftExtent *sift_sw_finish(SiftStreamWriter *sw, int *nextents);

/*
 * Single non-stream pages (segment header, LIVE pages). The page must be
 * built with sift_page_init and pd_lower must cover its content.
 * sift_wt_reserve returns the first of nblocks contiguous blocks; each of
 * them must then be written with sift_wt_put_page.
 */
extern BlockNumber sift_wt_write_page(SiftWriteTarget *wt, Page page);
/* extra, extralen: bytes the header page keeps after its extents (the mirror of a column segment); NULL, 0 for none. They must fit the page with the extents */
extern BlockNumber sift_wt_write_seghdr(SiftWriteTarget *wt, const SiftSegHeaderData *h, const SiftExtent *ext, uint32 n, const void *extra, uint32 extralen);
extern BlockNumber sift_wt_reserve(SiftWriteTarget *wt, uint32 nblocks);
/* The lowest reusable run below limit (up to want blocks, at least min), InvalidBlockNumber when none: a SHARED target only, the file is never extended */
extern BlockNumber sift_wt_reserve_below(SiftWriteTarget *wt, uint32 want, uint32 min, BlockNumber limit, uint32 *got);
extern void sift_wt_put_page(SiftWriteTarget *wt, BlockNumber blkno, Page page);

/*
 * Where read-ahead takes its byte ranges from: the next range the following gets will touch, in ascending order of offset (a range may overlap
 * the one before); false when there are no more.
 */
typedef bool (*SiftSrAheadFn) (void *arg, uint64 *off, uint64 *len);

/* the pages a reader keeps pinned: a unit's reads go back and forth between its header and the pages of its leaves (7 pages in the units of a scope patch) */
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

/* Reads [off, off + len) ahead through a ReadStream for the following gets */
extern void sift_sr_prefetch(SiftStreamReader *sr, uint64 off, uint64 len);

/* A byte range of the segment's stream */
typedef struct SiftSrRange
{
	uint64		off;
	uint64		len;
} SiftSrRange;

extern uint64 sift_sr_read_ranges(const SiftStreamReader *sr, const SiftSrRange *r, int n);

/* The reads of sr go through the ring bas (NULL: none); a host without shared buffers ignores it */
extern void sift_sr_set_strategy(SiftStreamReader *sr, struct BufferAccessStrategyData *bas);

/* A byte range of the stream of a segment, of the several that one prefetch covers */
typedef struct SiftMultiRange
{
	const SiftStreamReader *sr;
	uint64		off;
	uint64		len;
} SiftMultiRange;

/*
 * Reads the pages of ranges of segments that share one relation as one plan: the blocks, sorted and once each, in waves of SIFT_PREFETCH_MAX_BLKS, the blocks that follow each other
 * one read. Returns the blocks it read (0: nothing is read ahead on this host).
 */
#define SIFT_PREFETCH_MAX_BLKS	512
extern uint64 sift_sr_prefetch_multi(const SiftMultiRange *ranges, int n);

/*
 * Reads ahead the ranges next yields, through a ReadStream, once two gets have waited for the device for their pages (every range of the
 * following sift_sr_ahead calls then): a scan whose pages are cached, or that the kernel reads ahead in time, never starts the stream and pays
 * a counter read.
 * effective_io_concurrency = 0 reads nothing ahead. next = NULL ends it. The ranges lie below offset upto; a get from there on (the
 * directories at the end of a segment) is not one the stream waits for.
 */
extern void sift_sr_ahead(SiftStreamReader *sr, SiftSrAheadFn next, void *arg, uint64 upto);

#ifdef SIFT_TESTING
/* sift.test_ahead_cold: every reader reads ahead from its first get, as one whose pages are not in shared buffers does */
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

/*
 * Orphans: blocks below the high-water mark that nothing references and no
 * writer owns. A page whose gen is in the directory (an unlinked write buffer
 * page) or >= next_gen (a segment being written) is in flight, never an
 * orphan. The caller holds the maintenance lock, so the only concurrent
 * writers are write buffer appenders of published segments. seen: where the directory snapshot the scan was made against is returned when there are orphans (the caller frees it), or NULL.
 */
extern struct Bitmapset *sift_store_orphans(Relation index, SiftDirSnapshot **seen);
/* The blocks of the segments snap lists that before does not (a segment created since before was read); ERROR as sift_store_referenced_blocks */
extern struct Bitmapset *sift_store_segment_blocks_since(Relation index, const SiftDirSnapshot *snap, const SiftDirSnapshot *before);
extern SiftExtent *sift_store_block_extents(const struct Bitmapset *set, int *n);

/*
 * Checks metapage, directory, free list (bounds, overlap, chain, reference
 * conflicts) and that the relation covers high_water. ERRCODE_INDEX_CORRUPTED.
 */
extern void sift_store_verify(Relation index);

#ifdef SIFT_TESTING
/* The index of a test function's argument, opened with mode; ERRCODE_WRONG_OBJECT_TYPE for another relation */
extern Relation sift_test_open_index(Oid relid, LOCKMODE mode);
extern Relation sift_test_open_index_am(Oid relid, LOCKMODE mode, const char *want);
extern Relation sift_test_open_store(Oid relid, LOCKMODE mode);
#endif

#endif							/* SIFT_STORE_H */
