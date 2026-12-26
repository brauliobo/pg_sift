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

#define FSMM(page)	((SiftFsmMetaPageData *) SiftPageGetData(page))
#define SLABS(page)	((SiftFsmSlabTable *) (SiftPageGetData(page) + SIFT_FSM_SLABS_OFF))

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

/* A sealed list page of size_class whose entries fit it; a page of free extents that is linked holds at least one */
extern Buffer sift_fsm_share_root(Relation rel);
extern FsmCtx sift_fsm_ctx_open(Relation rel);
extern void sift_fsm_ctx_horizon(FsmCtx *c);
extern void sift_fsm_ctx_close(FsmCtx *c);
extern void sift_fsm_ctx_try(FsmCtx *c, void (*fn)(FsmCtx *, void *), void *arg, uint32 holdoff);
typedef struct ReclaimArg { BlockNumber *new_hw; uint64 freed; } ReclaimArg;
extern bool sift_fsm_alloc_reused_locked(FsmCtx *c, uint32 want_blocks, SiftExtent *out);
extern BlockNumber sift_fsm_high_water(FsmCtx *c);
extern void sift_fsm_set_high_water(FsmCtx *c, SiftXlog *x, BlockNumber high_water);
/* The PG_CATCH of a record x under the ctx (x where a longjmp keeps it): its pages but block 0 go, holdoff the count before the first of them was locked */
extern void sift_fsm_reclaim_batch(FsmCtx *c);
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

extern void sift_fsm_queue_load(Relation rel, BlockNumber head, FsmQueueForest *forest);
extern bool sift_fsm_queue_select(Relation rel, BlockNumber head, FullTransactionId minimum);
extern void sift_fsm_quarantine_refresh(Relation rel, Page root, const SiftFsmPageData *queue);
extern void sift_fsm_xlog_release_own(FsmCtx *c, SiftXlog *x);

extern void sift_fsm_coalesce_classes(Relation rel, ExtVec *data, ExtVec *byclass);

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

/* The slabs past the second whose every block is free go back to the data zone (one record each), a page of the chain with its last slab; the number of blocks returned */
static inline bool
sift_fsm_root_may_recycle(const SiftFsmMetaPageData *m, const SiftFsmSlabTable *t)
{
	const uint32 reserve = sift_fsm_meta_reserve(t->nslabs);

	return ((t->chain != 0 || t->nslabs > SIFT_FSM_KEEP_SLABS) && m->meta_free_count > reserve) ||
		((t->chain != 0 || t->nslabs > 1) && m->meta_free_count >= reserve + SIFT_TAIL_SHRINK_MIN_BLOCKS);
}
extern uint32 sift_fsm_recycle_slabs_batch(FsmCtx *c, uint32 limit, bool truncating);
extern BlockNumber sift_fsm_rehome_list_page(FsmCtx *c, int cls, BlockNumber prev, BlockNumber blk);

#endif
