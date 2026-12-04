/*
 * col/f2/cube/build_int.h - what build.c (the granules, the nodes) and evict.c (the budget: evict open nodes, spill month cubes) of the summary
 * build share: the accumulators of a key and the state of one build.
 */
#ifndef SIFT_COL_SCOPE_BUILD_INT_H
#define SIFT_COL_SCOPE_BUILD_INT_H

#include "storage/buffile.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/l1_meas.h"
#include "col/f2/cube/wire.h"

/* Where a spill of the month cubes of level 2 of a key begins in the spill file of the build; file -1: none */
typedef struct SpillAt
{
	int			file;
	off_t		off;
} SpillAt;

typedef struct KeyExclAcc
{
	SiftScopeCubeAcc all;
	SiftScopeMonthTable months;
	SiftScopeDayTable days;
} KeyExclAcc;

typedef struct KeyAcc
{
	uint32		ord;			/* ordinal in the pair map */
	int64		scope_key;
	uint32		narrivals;		/* refs appended so far: the arrival ordinal of the next one */
	SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
	uint16		nrefs;
	bool		impure;
	bool		has_null_time;
	bool		members_unknown;	/* a clustered granule: its members are not listed, so the node keeps a range only */
	int64		mlo,
				mhi;
	uint32		mcount;
	int64		last_member;
	int64	   *members;		/* coded members of the open node */
	uint32		nmembers;
	uint32		capmembers;
	uint32		first_arrival;
	SiftScopeCubeAcc l1_all;
	SiftScopeMonthTable l1_months;
	SiftScopeDayTable l1_days;
	StringInfoData l1_rows;		/* compact deferred impure rows materialized on L1 flush */
	SiftScopeCubeAcc l2_all;
	SiftScopeMonthTable l2_months;
	SiftScopeDayTable l2_days;
	KeyExclAcc *l1_excl;		/* lazily allocated when excluded rows hit open L1 node */
	KeyExclAcc *excl;			/* lazily allocated when excluded rows flush to L2 */
	uint64		member_total;
	SiftTopKHeap *ring;			/* the rings of the key: ring 0 of the time leaf, then the extra order leaves */
	SiftMonthMapAcc mmap;
	Size		est_base;		/* the bytes the accumulators of the key hold, in three parts: what stays, the open node, the month cubes of level 2 */
	Size		est_open;
	Size		est_l2m;
	SpillAt		spill;			/* the latest spill of the month cubes of level 2 (evict.c, SpillHead) */
} KeyAcc;

typedef struct NodeRec
{
	SiftScopeL1Node d;			/* key_ordinal: the ordinal in the pair map until the end */
	uint32		pm_ord;
	uint32		block_len;
	uint64		block_off;
	uint32		first_arrival;
} NodeRec;

struct SiftScopeBuild
{
	MemoryContext mcxt;
	MemoryContext caller;		/* the context the sources allocate in: what they return lives as long as the caller says */
	SiftScopeBuildSpec spec;
	SiftScopePairMap *pm;
	KeyAcc	  **acc;
	uint32		nactive;
	Size		live;
	Size		open_live;		/* of live, what the open level-1 nodes hold */
	Size		l2m_live;		/* of live, what the month cubes of level 2 hold */
	Size		budget;
	Size	   *open_size;		/* the bytes of the open node of each key: what a flush of it gives back */
	Size	   *l2m_size;		/* the bytes of the level-2 month/day tables of each key */
	SiftMaxHeap open;			/* keys with >= SIFT_SCOPE_L1_MIN refs in their open node, largest on top */
	SiftMaxHeap open_small;		/* keys with < SIFT_SCOPE_L1_MIN refs in their open node, largest on top */
	SiftMaxHeap l2m_heap;		/* keys with level-2 month/day cubes in memory, largest est_l2m on top */
	BufFile    *spills;			/* the month cubes of level 2 that went out of memory */
	const SiftScopeGranMask *mask;
	SiftScopePool l0pool;
	SiftScopeL0SliceEntry *slices;
	uint32		nslices;
	uint32		capslices;
	SiftScopePool l1pool;
	NodeRec    *nodes;
	uint32		nnodes;
	uint32		capnodes;
	SiftScopePartMapEntry *parts;
	uint32		nparts;
	uint32		cap_parts;
	uint32		total_granules;
	SiftScopeDict dict;
	uint32	   *slot_of_key;	/* per granule scratch: slot of a key in this granule, UINT32_MAX none */
	SiftScopeBuildStats stats;
	uint32		nrings;
	uint32		depth[SIFT_SCOPE_TOPK_RINGS_CAP];	/* the rows each ring keeps for a key */
	SiftHomeSet homes;			/* the entity runs of the granule in hand and the homes of every entity so far (a scope clustered by primary key) */
	SiftEntityMonthAcc *em;		/* shared per-entity monthly summary accumulator */
	MemoryContextCallback reset_cb;
	bool		closed;
};

#define IN_BUILD(b)	MemoryContext old_cx_ = MemoryContextSwitchTo((b)->mcxt); (b)->caller = old_cx_
#define OUT_BUILD()	MemoryContextSwitchTo(old_cx_)

#define SRC_CALL(b, call) \
	do { \
		MemoryContext o_ = MemoryContextSwitchTo((b)->caller); \
		call; \
		MemoryContextSwitchTo(o_); \
	} while (0)

static inline bool
sift_sbld_l1_meas_only(const SiftScopeBuild *b)
{
	return (b->spec.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
}

static inline SiftScopeShape
sift_sbld_l1_shape(const SiftScopeBuild *b)
{
	return sift_sbld_l1_meas_only(b) ? sift_scope_meas_only_shape(b->spec.shape) : b->spec.shape;
}

/* Encodes the open L1 node of a key into *n and *blk (in CurrentMemoryContext) without appending to l1pool/nodes */
extern void sift_sbld_encode_l1_node(SiftScopeBuild *b, KeyAcc *k, NodeRec *n, StringInfo blk);
/* Folds a key's open L1 cubes into its running L2 cubes (in CurrentMemoryContext) */
extern void sift_sbld_fold_l1_to_l2(SiftScopeBuild *b, KeyAcc *k);
/* Writes the open node of a key to the level-1 pool and folds its cubes into the level-2 ones; release: the arrays of the node go back to the allocator */
extern void sift_sbld_flush_l1(SiftScopeBuild *b, KeyAcc *k, bool release);
extern void sift_sbld_ensure_excl(const SiftScopeBuild *b, KeyAcc *k);
extern void sift_sbld_fold_gran_l1_meas(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeGranCube *gc, bool all_excl);
extern void sift_sbld_cut_excl_l1_meas(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows, const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map);
extern void sift_sbld_cut_dset_l1_meas(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows, const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map, const SiftScopeCubeAcc *thin);
/* Buffers impure rows in compact form until L1 flush (or fold cap) */
extern void sift_sbld_l1_push_rows(SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows, const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map);
extern void sift_sbld_l1_materialize(SiftScopeBuild *b, KeyAcc *k);
/* Brings the bytes the build counts for a key and the eviction heaps up to what the key holds now */
extern void sift_sbld_account(SiftScopeBuild *b, KeyAcc *k);
/* The month cubes of level 2 of a key that went to the spill file come back into its table */
extern void sift_sbld_unspill(SiftScopeBuild *b, KeyAcc *k);
/* Brings the accumulators back under the budget: flushes open nodes, then spills month cubes */
extern void sift_sbld_evict_if_over(SiftScopeBuild *b);
/* MemoryContext reset callback closing spill/pool BufFiles and entity-month state on abort */
extern void sift_scope_build_reset_cb(void *arg);

#endif							/* SIFT_COL_SCOPE_BUILD_INT_H */
