#ifndef SIFT_CORE_F2_FSM_FFI_H
#define SIFT_CORE_F2_FSM_FFI_H

#include "core/f2/fsm/fsm.h"
#include "core/host.h"
#include "core/page_io.h"
#include "core/spool.h"
#include "core/f2/manifest/manifest.h"

extern void sift_fsm_struct_reuse_log(Relation rel, const SiftFsmExtent *ext, uint32 n);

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

/* A sealed list page of size_class whose entries fit it; a page of free extents that is linked holds at least one */
extern Buffer sift_fsm_share_root(Relation rel);
extern FsmCtx sift_fsm_ctx_open(Relation rel);
extern void sift_fsm_ctx_horizon(FsmCtx *c);
extern void sift_fsm_ctx_close(FsmCtx *c);
extern void sift_fsm_ctx_try(FsmCtx *c, void (*fn)(FsmCtx *, void *), void *arg, uint32 holdoff);
/* The PG_CATCH of a record x under the ctx (x where a longjmp keeps it): its pages but block 0 go, holdoff the count before the first of them was locked */
extern void sift_fsm_reclaim_batch(FsmCtx *c);

#define SIFT_UNCOMMITTED_EXT_INLINE		8
#define SIFT_UNCOMMITTED_PART_INLINE	4

typedef struct SiftUncommittedPart
{
	SiftPartDesc desc;
	uint32		part_id;
} SiftUncommittedPart;

/*
 * Tracks uncommitted extents and parts written before a manifest commit, releasing them quietly if the path aborts before disarming (e.g. commit failure, race, or cancel).
 */
typedef struct SiftUncommittedGuard
{
	Relation	rel;
	MemoryContext cx;
	SiftExtent *ext;
	int			next;
	int			cap_ext;
	SiftExtent	ext_inline[SIFT_UNCOMMITTED_EXT_INLINE];
	SiftUncommittedPart *parts;
	int			nparts;
	int			cap_parts;
	SiftUncommittedPart part_inline[SIFT_UNCOMMITTED_PART_INLINE];
	bool		armed;
	bool		may_orphan;
} SiftUncommittedGuard;

extern void sift_uncommitted_guard_init(SiftUncommittedGuard *g, Relation rel);
extern BlockNumber sift_uncommitted_guard_alloc_meta(SiftUncommittedGuard *g, Relation rel);
extern void sift_uncommitted_guard_track_extents(SiftUncommittedGuard *g, const SiftExtent *ext, int n);
extern void sift_uncommitted_guard_track_blocks(SiftUncommittedGuard *g, const BlockNumber *blks, int n);
extern void sift_uncommitted_guard_track_part(SiftUncommittedGuard *g, const SiftPartDesc *d, uint32 part_id);
extern void sift_uncommitted_guard_disarm(SiftUncommittedGuard *g);
extern void sift_uncommitted_guard_abort_quiet(SiftUncommittedGuard *g);
extern void sift_uncommitted_guard_rethrow(SiftUncommittedGuard *g, bool committed);
extern void sift_uncommitted_guard_finish(SiftUncommittedGuard *g, bool committed);

#endif
