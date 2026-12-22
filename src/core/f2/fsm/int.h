/*
 * core/f2/fsm/int.h - what the files of the allocator of format major 2 share (core/f2/fsm/fsm.c, fsm/slab.c, fsm/chain.c, fsm/reclaim.c, fsm/rehome.c, fsm/release_guard.c, fsm/check.c, fsm/sweep.c): the page layouts, the context of a call, the walk of a list and the slab directory.
 */
#ifndef SIFT_CORE_F2_FSM_INT_H
#define SIFT_CORE_F2_FSM_INT_H

#include "core/host.h"

#include "core/f2/fsm/fsm.h"
#include "core/page_io.h"
#include "core/spool.h"

/* The queue is a preorder list of perfect binary trees (skew binary digits).
 * A new head joins the first two equal ranks. The head's entries remain
 * writable without changing any ancestor. */
#define SIFT_FSM_PAGE_DIRECTORY (UINT16_C(1) << 2)

typedef struct SiftQueueDirectory
{
	FullTransactionId min_safexid;
	FullTransactionId children_min;
	uint32		children_count;
	uint32		rank;
	BlockNumber right;
	BlockNumber after;
	BlockNumber repair_tree;
	uint32		repair_path;
} SiftQueueDirectory;

StaticAssertDecl(sizeof(SiftQueueDirectory) <= 3 * sizeof(SiftFsmExtent), "queue directory fits its trailer");

#define FSMQ(p) ((SiftQueueDirectory *) ((char *) (p) + offsetof(SiftFsmPageData, ext) + (p)->nentries * sizeof(SiftFsmExtent)))

static inline uint32
sift_fsm_struct_head(const SiftFsmPageData *p)
{
	return p->size_class == SIFT_FSM_CLASS_STRUCT_Q ? p->pad : 0;
}

static inline Size
sift_fsm_list_bytes(const SiftFsmPageData *p)
{
	return offsetof(SiftFsmPageData, ext) + (sift_fsm_struct_head(p) + p->nentries) * sizeof(SiftFsmExtent) +
		((p->flags & SIFT_FSM_PAGE_DIRECTORY) ? sizeof(SiftQueueDirectory) : 0);
}

#define FSMM(page)	((SiftFsmMetaPageData *) SiftPageGetData(page))
#define SLABS(page)	((SiftFsmSlabTable *) (SiftPageGetData(page) + SIFT_FSM_SLABS_OFF))
#define SIFT_FSM_CHAINP(page) ((SiftFsmChainPageData *) SiftPageGetData(page))
#define FSMP(page)	((SiftFsmPageData *) SiftPageGetData(page))
#define FSMV2(page)	((SiftFsmRootV2 *) (SiftPageGetData(page) + SIFT_FSM_ROOT_V2_OFF))

#define FSMSTRUCT(page) ((SiftFsmStructQueue *) (SiftPageGetData(page) + SIFT_FSM_STRUCT_OFF))
#define FSMFENCE(page) ((SiftFsmStructFence *) (SiftPageGetData(page) + SIFT_FSM_STRUCT_FENCE_OFF))

static inline bool
sift_fsm_root_has_struct(Page root)
{
	return FSMM(root)->version == SIFT_FSM_VERSION;
}

static inline bool
sift_fsm_root_v2(Page root)
{
	return FSMM(root)->version == SIFT_FSM_VERSION;
}

static inline bool
sift_fsm_root_has_replay_fence(Page root)
{
	return ((PageHeader) root)->pd_upper == SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_FENCE_OFF;
}

static inline uint32
sift_fsm_root_slabs(Page root)
{
	return sift_fsm_root_has_replay_fence(root) ? SIFT_FSM_ROOT_SLABS : SIFT_FSM_ROOT_SLABS_V3;
}

static inline int
sift_fsm_window_slot(Page root, int cls)
{
	int			slot = cls - FSMM(root)->window_first;

	return sift_fsm_root_v2(root) && slot >= 0 && slot < SIFT_FSM_WINDOW_CLASSES ? slot : -1;
}

static inline void
sift_fsm_window_forget(Page root, int cls)
{
	int			slot = sift_fsm_window_slot(root, cls);

	if (slot >= 0)
		FSMV2(root)->window_prev[slot] = InvalidBlockNumber;
}

static inline Size
sift_fsm_root_prefix(Page root)
{
	return SIFT_FSM_SLAB_ARRAY_OFF + SLABS(root)->nslabs * sizeof(SiftFsmSlab);
}

static inline bool
sift_fsm_root_layout_ok(Page root)
{
	const PageHeaderData *h = (const PageHeaderData *) root;

	if (FSMM(root)->magic != SIFT_FSM_MAGIC || FSMM(root)->version != SIFT_FSM_VERSION)
		return false;
	return (sift_fsm_root_has_replay_fence(root) || h->pd_upper == SIFT_PAGE_DATA_OFFSET + SIFT_FSM_STRUCT_OFF) &&
		SiftPageGetUsed(root) == sift_fsm_root_prefix(root);
}

static inline void
sift_fsm_window_popped(Page root, int cls, BlockNumber head)
{
	int			slot = sift_fsm_window_slot(root, cls);

	if (slot >= 0 && FSMV2(root)->window_prev[slot] == head)
		FSMV2(root)->window_prev[slot] = InvalidBlockNumber;
}

extern void sift_fsm_root_v2_init(Page root, SiftFsmRootV2 summary);
extern void sift_fsm_root_struct_init(Page root);
extern Page sift_fsm_xlog_root(Relation rel, SiftXlog *x);
extern void sift_fsm_release_mvcc_in(Relation rel, SiftXlog *x, Page root, const SiftExtent *ext, int n, FullTransactionId safexid);

/* STOR[STOR-F2-03]: FSM small-index meta reserve and multi-extent fallback (cuts EOF growth) */
#define SIFT_FSM_META_RESERVE	16	/* free metadata blocks kept for ordinary writes and slab recycling */
#define SIFT_FSM_SMALL_META_RESERVE	8
#define SIFT_FSM_SMALL_SLAB_LIMIT	3
#define SIFT_FSM_KEEP_SLABS		2/* the slabs a quiet relation keeps: the first, and one warm one so that a burst does not claim and give back a slab in turn */
#define SIFT_FSM_SMALL_CLASS	2	/* the free extents of the classes below (1 and 2 blocks) are what a stream takes last before it extends the file */
#define SIFT_FSM_REUSE_PIECES	64		/* a stream takes no more than this many extents of one class for what it still wants ... */
#define SIFT_FSM_SMALL_PIECES	4		/* ... and of a class below SIFT_FSM_SMALL_CLASS, so that a part is never a run of single blocks */
#define SIFT_FSM_LAG_PRESSURE_DIV 10	/* a standby-safe quarantine holding more than 1/this of the index is released at the raw horizon */
#define SIFT_FSM_STRUCT_RECLAIM_MAX_PAGES 64
#define SIFT_FSM_STRUCT_RECYCLE_MAX_SLABS 4
#define SIFT_FSM_LAG_MIN_BLOCKS	64		/* floor on quarantine lag pressure so small relations keep standby-safe quarantine */

/* One call of the allocator: block 0 held by the caller, exclusively unless shared says otherwise */
typedef struct FsmCtx
{
	Relation	rel;
	Buffer		buf0;
	bool		exclusive;		/* the caller holds AccessExclusiveLock on the relation: no scan, and so no reader of an older manifest, exists, whatever the safexid of a retired extent (core/f1/freelist/freelist.c, space mode) */
	FullTransactionId standby_horizon;	/* valid with exclusive: a standby streams, whose queries a scan of this primary does not see, and an extent is reclaimed once its safexid precedes this */
	bool		reclaimed_batch;
	bool		recycled_empty;
	bool		coalesced;		/* sift_fsm_coalesce_lists ran: one bounded pass per call of the allocator */
	bool		in_reclaim;		/* reclaim_locked is under way: it needs pages of the slabs itself and must not be asked to reclaim from inside */
	bool		trim_inner_slabs;
	bool		keep_empty;		/* the slabs with no page in use are not given back (sift_fsm_recycle_empty_slabs): the caller made them to fill them */
	bool		shared;			/* block 0 is held shared: an allocation from the lists, which sift_fsm_ctx_exclusive turns into an exclusive hold where it must */
	FullTransactionId horizon;	/* what the queue of released extents is matured against, taken before block 0 (sift_fsm_ctx_horizon); invalid: nothing in it is matured */
	FullTransactionId standby_lag;	/* the standby-safe horizon taken with it while a physical standby streams (invalid: none streams) */
	bool		vacuum_reading;	/* a VACUUM read lock-free when horizon was taken */
} FsmCtx;

typedef struct ExtVec
{
	SiftFsmExtent *v;
	Size		n;
	Size		max;
} ExtVec;

extern void sift_fsm_extvec_add(ExtVec *e, BlockNumber start, uint32 nblocks, FullTransactionId safexid);
extern int	sift_fsm_ext_cmp(const void *a, const void *b);
/* The extents of v by start */
extern void sift_fsm_ext_sort(ExtVec *v);
extern void sift_fsm_check_root(Relation rel, Buffer buf);
extern BlockNumber sift_fsm_walk_list(Relation rel, BlockNumber head, uint16 size_class, ExtVec *out, ExtVec *pages);

/* fsm.c: what the slab code and the reclaim need of the lists and of block 0 */
extern int	sift_fsm_class_floor(uint64 nblocks);
extern void sift_fsm_init_list_page(Page page, uint16 size_class, uint16 flags, BlockNumber next);
/* A sealed list page of size_class whose entries fit it; a page of free extents that is linked holds at least one */
extern bool sift_fsm_list_page_ok(Page page, uint16 size_class);
extern void sift_fsm_list_seal(Page page);
extern Buffer sift_fsm_lock_root(Relation rel);
extern Buffer sift_fsm_share_root(Relation rel);
extern Buffer sift_fsm_lock_list_page(Relation rel, BlockNumber blk, uint16 size_class);
extern Buffer sift_fsm_share_list_page(Relation rel, BlockNumber blk, uint16 size_class);
extern FsmCtx sift_fsm_ctx_open(Relation rel);
extern void sift_fsm_ctx_horizon(FsmCtx *c);
extern void sift_fsm_queue_new_head(FsmCtx *c);
extern void sift_fsm_prepare_struct_tail(FsmCtx *c, int n);
extern void sift_fsm_ctx_close(FsmCtx *c);
extern void sift_fsm_ctx_catch(FsmCtx *c, uint32 holdoff);
extern bool sift_fsm_pop_class_try(FsmCtx *c, SiftXlog *x, int cls, SiftFsmExtent *e, uint32 holdoff);
extern uint32 sift_fsm_push_free_run_step(FsmCtx *c, SiftXlog *x, BlockNumber start, uint32 n, uint32 holdoff);
extern void sift_fsm_prepare_release_try(FsmCtx *c, uint32 holdoff);
extern BlockNumber sift_fsm_alloc_meta_page_try(FsmCtx *c, bool *grew, uint32 holdoff);
typedef struct FsmOutput
{
	SiftSpool  *stream;
	Size		n;
	Size		matched;
} FsmOutput;

typedef struct FsmPending
{
	SiftSpool  *stream;
	Size		n;
	uint64		blocks;
	SiftFsmRootV2 summary;
} FsmPending;

extern void sift_fsm_repack_write_try(FsmCtx *c, SiftXlog *x, const ExtVec *idle, SiftFsmExtent home,
									  const BlockNumber *take_root, int ntake_root, SiftSpool *put_root,
									  const BlockNumber *heads, const FsmOutput *byclass, const bool *keep, bool meta_only,
									  BlockNumber qhead, BlockNumber qtail, const FsmPending *pending, BlockNumber *new_hw, BlockNumber cut, uint32 holdoff);
extern void sift_fsm_repack_lists_newlog_try(Relation rel, SiftNewPageLog *lists,
											 const FsmOutput *byclass, const bool *keep, bool meta_only,
											 const FsmPending *pending, const BlockNumber *taken,
											 BlockNumber *heads, BlockNumber *qhead, BlockNumber *qtail,
											 uint32 holdoff);
extern void sift_fsm_ctx_try(FsmCtx *c, void (*fn)(FsmCtx *, void *), void *arg, uint32 holdoff);
typedef struct ReclaimArg { BlockNumber *new_hw; uint64 freed; } ReclaimArg;
extern void sift_fsm_reclaim_cb(FsmCtx *c, void *arg);
extern void sift_fsm_extend_high_water_try(FsmCtx *c, SiftXlog *x, BlockNumber start, uint32 n, uint32 holdoff);
extern void sift_fsm_note_shrink_try(Relation rel, Buffer buf, SiftXlog *x, uint16 blocked, bool cut, uint32 holdoff);

static inline int
sift_fsm_queue_pages_for(Size n)
{
	return (int) ((n + SIFT_FSM_QUEUE_CAP - 1) / SIFT_FSM_QUEUE_CAP);
}

static inline int
sift_fsm_pages_for(Size n)
{
	return (int) ((n + SIFT_FSM_PAGE_CAP - 1) / SIFT_FSM_PAGE_CAP);
}
extern void sift_fsm_ctx_exclusive(FsmCtx *c);
extern void sift_fsm_root_seal(Page page);
extern bool sift_fsm_pop_class_in(FsmCtx *c, SiftXlog *x, Page root, int cls, SiftFsmExtent *e, BlockNumber *emptied);
extern int sift_fsm_push_class_in(FsmCtx *c, SiftXlog *x, Page root, int cls, const SiftFsmExtent *ext, int n);
extern void sift_fsm_push_free_run(FsmCtx *c, BlockNumber start, uint32 n);
extern bool sift_fsm_alloc_reused_locked(FsmCtx *c, uint32 want_blocks, SiftExtent *out);
extern BlockNumber sift_fsm_high_water(FsmCtx *c);
extern void sift_fsm_set_high_water(FsmCtx *c, SiftXlog *x, BlockNumber high_water);
extern void sift_fsm_set_chain_flag(FsmCtx *c, SiftXlog *x, bool on);
extern void sift_fsm_xlog_done(FsmCtx *c, SiftXlog *x);
extern void sift_fsm_xlog_abort_own(FsmCtx *c, SiftXlog *x);
/* The PG_CATCH of a record x under the ctx (x where a longjmp keeps it): its pages but block 0 go, holdoff the count before the first of them was locked */
extern void sift_fsm_xlog_catch(FsmCtx *c, SiftXlog *x, uint32 holdoff);
extern void sift_fsm_reclaim_batch(FsmCtx *c);
extern uint64 sift_fsm_reclaim_struct_batch(FsmCtx *c, uint32 max_pages);
extern uint64 sift_fsm_struct_pending(Page root);
extern void sift_fsm_walk_struct_queue(Relation rel, Page root, ExtVec *out, ExtVec *pages);
extern void sift_fsm_quarantine_note(SiftFsmRootV2 *v2, FullTransactionId xid);
extern void sift_fsm_queue_summarize(SiftFsmPageData *page);
typedef struct FsmQueueTree
{
	BlockNumber blk;
	SiftQueueDirectory dir;
	SiftFsmRootV2 summary;
	BlockNumber next;
	uint32		local_count;
} FsmQueueTree;

typedef struct FsmQueueForest
{
	FsmQueueTree trees[32];
	int			n;
} FsmQueueForest;

extern void sift_fsm_queue_push(FsmQueueForest *forest, BlockNumber blk, SiftFsmPageData *p);
extern void sift_fsm_queue_load(Relation rel, BlockNumber head, FsmQueueForest *forest);
extern bool sift_fsm_queue_select(Relation rel, BlockNumber head, FullTransactionId minimum);
extern void sift_fsm_quarantine_refresh(Relation rel, Page root, const SiftFsmPageData *queue);
extern void sift_fsm_xlog_release_own(FsmCtx *c, SiftXlog *x);

extern bool sift_fsm_spill_root_slab(FsmCtx *c, SiftXlog *x, Page root, uint32 capacity);
extern bool sift_fsm_coalesce_lists(FsmCtx *c, int target);
extern bool sift_fsm_coalesce_window(FsmCtx *c, int target);
extern void sift_fsm_coalesce_classes(Relation rel, ExtVec *data, ExtVec *byclass);
extern bool sift_fsm_payload_replayed(Relation rel, Page meta, XLogRecPtr qpage_lsn);
extern void sift_fsm_preview_cut(FsmCtx *c, void *arg);
extern uint64 sift_fsm_reclaim_locked(FsmCtx *c, BlockNumber *new_hw);

/* fsm/slab.c: the slabs of the root and the claim of a slab */
extern void sift_fsm_slab_init(SiftFsmSlab *s, BlockNumber start, uint32 nblocks);
/* At most cap slabs, each of 1 to SIFT_FSM_META_SLAB blocks inside the relation's block numbers */
extern bool sift_fsm_slabs_ok(const SiftFsmSlabTable *t, uint32 cap);
extern SiftFsmSlab *sift_fsm_slab_insert(SiftFsmSlabTable *t, BlockNumber start, uint32 nblocks);
extern void sift_fsm_slab_add(Page root, BlockNumber start, uint32 nblocks);
extern const SiftFsmSlab *sift_fsm_slab_ending_at(const SiftFsmSlabTable *t, BlockNumber end);
extern uint64 sift_fsm_tail_blocks_and_slab(Relation rel, BlockNumber hw, BlockNumber nblocks, bool *has_end_slab);
extern uint32 sift_fsm_slab_used(const SiftFsmSlab *s);
extern uint32 sift_fsm_slab_used_prefix(const SiftFsmSlab *s);
extern void sift_fsm_claim_slab(FsmCtx *c);
extern void sift_fsm_adopt_slabs(FsmCtx *c, const SiftExtent *ext, int n);
extern int	sift_fsm_alloc_meta_batch(Relation rel, BlockNumber *out, bool pool_lost);
extern void sift_fsm_free_meta_batch(Relation rel, const BlockNumber *blks, int n);

/*
 * fsm/chain.c: the bitmaps of every slab, the root's and the chain's, through a SiftFsmSlabDir. The root is registered in the record by the caller; a change of a page of the chain registers it,
 * so a record that already holds three pages besides the root changes no slab of the chain (sift_fsm_dir_fits)
 */
extern int	sift_fsm_dir_find(const SiftFsmSlabDir *d, BlockNumber blk);
extern bool sift_fsm_dir_fits(const SiftFsmSlabDir *d, BlockNumber blk);
extern BlockNumber sift_fsm_dir_take(SiftFsmSlabDir *d);
extern SiftFsmSlab *sift_fsm_slab_pick(Relation rel, SiftXlog *x, Page root, Page *page);
extern void sift_fsm_slab_page_seal(Page page);
extern void sift_fsm_slab_take_window(Relation rel, SiftXlog *x, Page root, int n, BlockNumber *lo, uint32 *mask);
extern void sift_fsm_dir_claim(SiftFsmSlabDir *d, BlockNumber blk);
extern void sift_fsm_dir_put(SiftFsmSlabDir *d, BlockNumber blk);
extern void sift_fsm_dir_add(SiftFsmSlabDir *d, FsmCtx *c, BlockNumber start, uint32 nblocks);

/* The lowest free block of the slabs taken in the record that holds the root, or InvalidBlockNumber when all are full; a block given back in it */
/* A chain topology stamp occupies the final eight payload bytes, unused by the legacy root. */
static inline uint64 *
sift_fsm_chain_stamp(Page root)
{
	return (uint64 *) (SiftPageGetData(root) + SIFT_FSM_STAMP_OFF);
}

extern bool sift_fsm_slab_contains_in(Relation rel, Page root, SiftXlog *x, BlockNumber blk);
extern BlockNumber sift_fsm_slab_take(Relation rel, SiftXlog *x, Page root);
extern bool sift_fsm_slab_can_put(Relation rel, Page root, SiftXlog *x, BlockNumber blk);
extern void sift_fsm_slab_put(Relation rel, SiftXlog *x, Page root, BlockNumber blk);

/* The blocks taken (free false) or given back in records of their own, as many to each as the pages of the chain fit; the caller holds block 0 */
extern void sift_fsm_slab_mark(Relation rel, const BlockNumber *blk, int n, bool free);

static inline uint32
sift_fsm_meta_reserve(uint32 nslabs)
{
	return nslabs <= SIFT_FSM_SMALL_SLAB_LIMIT ? SIFT_FSM_SMALL_META_RESERVE : SIFT_FSM_META_RESERVE;
}

/* Hysteresis threshold for claiming a new metadata slab: larger indexes trim to SIFT_FSM_META_RESERVE (16) and grow below SIFT_FSM_SMALL_META_RESERVE (8). */
#define SIFT_FSM_META_GROW_RESERVE	SIFT_FSM_SMALL_META_RESERVE

/* Size the next metadata slab from live slab blocks; once past the small-slab limit, keep it strictly above the reserve. */
static inline uint32
sift_fsm_next_slab_blocks(const SiftFsmSlabTable *t)
{
	uint32		total = 0,
				n = SIFT_FSM_SLAB_FIRST;

	for (uint32 i = 0; i < t->nslabs; i++)
		total += t->slab[i].nblocks;
	if (t->nslabs + 1 > SIFT_FSM_SMALL_SLAB_LIMIT)
		total = Max(total, sift_fsm_meta_reserve(t->nslabs + 1) + 1);
	while (n < total && n < SIFT_FSM_META_SLAB)
		n *= 2;
	return n;
}

/* Makes metadata blocks available: the matured pages of the queue go back to the bitmaps first, a new slab is claimed only when the free blocks are still under the reserve */
extern void sift_fsm_grow_meta(FsmCtx *c);
extern bool sift_fsm_below_reserve(FsmCtx *c);

/* The slabs past the second whose every block is free go back to the data zone (one record each), a page of the chain with its last slab; the number of blocks returned */
extern Buffer sift_fsm_chain_read_buf(Relation rel, BlockNumber blk, int mode);
extern int	sift_fsm_table_find(const SiftFsmSlabTable *t, BlockNumber blk);
extern bool sift_fsm_slab_all_free(const SiftFsmSlab *s);
static inline bool
sift_fsm_root_may_recycle(const SiftFsmMetaPageData *m, const SiftFsmSlabTable *t)
{
	const uint32 reserve = sift_fsm_meta_reserve(t->nslabs);

	return ((t->chain != 0 || t->nslabs > SIFT_FSM_KEEP_SLABS) && m->meta_free_count > reserve) ||
		((t->chain != 0 || t->nslabs > 1) && m->meta_free_count >= reserve + SIFT_TAIL_SHRINK_MIN_BLOCKS);
}
extern uint32 sift_fsm_recycle_slabs_batch(FsmCtx *c, uint32 limit, bool truncating);
extern uint32 sift_fsm_recycle_empty_slabs(FsmCtx *c, uint32 limit);
extern uint32 sift_fsm_trim_slab_suffixes(FsmCtx *c, uint32 limit);
extern uint32 sift_fsm_recycle_and_trim_slabs(FsmCtx *c, uint32 limit);
extern uint32 sift_fsm_rehome_sparse_lists(FsmCtx *c, uint32 max_pages);
extern uint32 sift_fsm_reclaim_online_slabs(FsmCtx *c, uint32 limit);
extern void sift_fsm_recycle_tail_slabs(FsmCtx *c);
extern BlockNumber sift_fsm_rehome_list_page(FsmCtx *c, int cls, BlockNumber prev, BlockNumber blk);
extern bool sift_fsm_meta_move_active(Relation rel);
extern uint32 sift_fsm_meta_move_short_below(Relation rel, BlockNumber cut, uint32 pages, bool exclusive);
extern uint64 sift_fsm_root_reusable(const SiftFsmMetaPageData *m);

/* The slabs with no page in use, as many as leave the reserve free in the others, for the shrink of the file that cuts the tail; dropped from the root with sift_fsm_slabs_drop */
extern void sift_fsm_slabs_idle(Relation rel, const SiftFsmSlabTable *t, uint32 meta_free, BlockNumber end, bool trim_inner, ExtVec *out);
extern void sift_fsm_slabs_drop(Page root, const ExtVec *idle);

/* fsm/release_guard.c: a release that names a block twice, or one that is no data or metadata block, is an error at the caller that made it */
extern void sift_fsm_release_guard(Relation rel, Page root, const SiftExtent *ext, int n);

/* Backend per-file FSM caches dropped by sift_fsm_cache_discard_rel() when a file is truncated/rebuilt in place */
extern void sift_fsm_chain_memo_forget(const RelFileLocator *loc);
extern void sift_fsm_swept_clean_forget(const RelFileLocator *loc);
extern void sift_fsm_meta_pool_forget(const RelFileLocator *loc);

#endif
