/*
 * col/f2/cube/build_int.h - what build.c (the granules, the nodes), evict.c (the budget: evict open nodes, drop month cubes) and build_end.c (the
 * object, the runs) of the summary build share: the accumulators of a key and the state of one build.
 *
 * A build holds its keys in runs: when the tree of the build reaches its budget, the run writes the object of its granules to a temporary pool and
 * starts again empty; the end merges the runs as it merges the objects of the participants of a parallel build (merge.c).
 */
#ifndef SIFT_COL_SCOPE_BUILD_INT_H
#define SIFT_COL_SCOPE_BUILD_INT_H

#include "common/hashfn.h"
#include "storage/buffile.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/l1_meas.h"
#include "col/f2/cube/wire.h"
#include "core/memtrack.h"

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

#define KEYS_INIT			64		/* the keys a run makes room for at first, and the slots of a granule */

typedef struct KeyIndexEntry
{
	uint32		ord;
	uint32		idx;
	char		status;
} KeyIndexEntry;

#define SH_PREFIX	key_index
#define SH_ELEMENT_TYPE KeyIndexEntry
#define SH_KEY_TYPE uint32
#define SH_KEY		ord
#define SH_HASH_KEY(tb, key) murmurhash32(key)
#define SH_EQUAL(tb, a, b) ((a) == (b))
#define SH_SCOPE	static inline
#define SH_DECLARE
#define SH_DEFINE
#include "lib/simplehash.h"

typedef struct KeyAcc
{
	uint32		ord;			/* ordinal in the pair map */
	uint32		idx;			/* index among the keys of the run: of the heaps and of open_size and l2m_size */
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
	SpillAt		spill;
	bool		l2_from_l1;		/* rebuild evicted months and days from full-shape L1 nodes */
	uint32		spill_arrival;	/* end of the most recent spill's L1 arrival range */
} KeyAcc;

/* The object of a run, or of runs merged: level 0 for a run, one more than its sources for a merge; it and what its pool allocates, the blocks a merge reads of it too, live in cx */
typedef struct BuildRunObj
{
	MemoryContext cx;
	SiftScopePool pool;
	uint32		level;
} BuildRunObj;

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
	MemoryContext out_cx;		/* the context the build began in, which outlasts it: where the object is written, as a writer of the caller may allocate there */
	MemoryContext run_cx;		/* what a run holds (sift_sbld_run_begin), reset when it is cut */
	MemoryContext gran_cx;		/* what the granule in hand takes while it is cut into keys: it outlasts a run cut between two of them */
	MemoryContext caller;		/* the context the sources allocate in: what they return lives as long as the caller says */
	SiftScopeBuildSpec spec;
	SiftScopePairMap *pm;
	struct key_index_hash *key_index;	/* the ordinals of the keys of the run: their index in keys */
	KeyAcc	  **keys;			/* the keys the granules of the run touched, by index */
	uint32		nactive;
	uint32		capkeys;
	Size		live;
	Size		open_live;		/* of live, what the open level-1 nodes hold */
	Size		l2m_live;		/* of live, what the month cubes of level 2 hold */
	Size		budget;
	SiftMemTracker mem;			/* the tree of the build: a run is cut when it reaches the budget */
	uint32		run_granules;	/* the granules the run took */
	bool		in_granule;		/* a granule is in hand: a run cut now splits its keys between two runs */
	uint64		run_evictions;	/* the open nodes the run evicted: its nodes are in arrival order */
	BuildRunObj **runs;			/* the objects of the runs cut so far, in the order of their granules */
	uint32		nruns;
	uint32		capruns;
	Size	   *open_size;		/* the bytes of the open node of each key of the run, by index: what a flush of it gives back */
	Size	   *l2m_size;		/* the bytes of the level-2 month/day tables of each key of the run, by index */
	SiftMaxHeap open;			/* keys with >= SIFT_SCOPE_L1_MIN refs in their open node, largest on top */
	SiftMaxHeap open_small;		/* keys with < SIFT_SCOPE_L1_MIN refs in their open node, largest on top */
	SiftMaxHeap l2m_heap;		/* keys with level-2 month/day cubes in memory, largest est_l2m on top */
	BufFile	   *spills;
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
	SiftScopeBuildStats stats;
	uint32		nrings;
	uint32		depth[SIFT_SCOPE_TOPK_RINGS_CAP];	/* the rows each ring keeps for a key */
	const SiftTopKOrder *ring_order;	/* NULL: the parts are in the order of the object */
	SiftHomeSet homes;			/* the entity runs of the granule in hand and the homes of every entity so far (a scope clustered by primary key) */
	SiftEntityMonthAcc *em;		/* shared per-entity monthly summary accumulator */
	MemoryContextCallback reset_cb;
	MemoryContextCallback run_cb;
	bool		closed;
};

#define IN_BUILD(b)	MemoryContext old_cx_ = MemoryContextSwitchTo((b)->run_cx); (b)->caller = old_cx_
#define OUT_BUILD()	MemoryContextSwitchTo(old_cx_)

#define SRC_CALL(b, call) \
	do { \
		MemoryContext o_ = MemoryContextSwitchTo((b)->caller); \
		call; \
		MemoryContextSwitchTo(o_); \
	} while (0)

/* What the accumulators of the keys may count up to: half of the budget, as the pools and the entity months take a quarter and the allocator keeps more than they count */
static inline Size
sift_sbld_acc_budget(const SiftScopeBuild *b)
{
	return b->budget / 2;
}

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
/* Buffers impure rows in compact form until L1 flush (or fold cap) */
extern void sift_sbld_l1_push_rows(SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows, const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map);
extern void sift_sbld_l1_materialize(SiftScopeBuild *b, KeyAcc *k);
/* Brings the bytes the build counts for a key and the eviction heaps up to what the key holds now */
extern void sift_sbld_account(SiftScopeBuild *b, KeyAcc *k);
extern void sift_sbld_unspill(SiftScopeBuild *b, KeyAcc *k, const SiftScopeSection *sec,
							  const NodeRec *nodes, const uint32 *node_at_arrival);
/* Brings the accumulators back under the budget: flushes open nodes, then drops month cubes that the level-1 nodes hold */
extern void sift_sbld_evict_if_over(SiftScopeBuild *b);
/* MemoryContext reset callbacks closing the BufFiles and the entity months of a run, and the pools of the runs, on abort */
extern void sift_scope_build_reset_cb(void *arg);
extern void sift_scope_build_run_reset_cb(void *arg);
/* The state of a new run in run_cx */
extern void sift_sbld_run_begin(SiftScopeBuild *b);
/* A run may be cut: the build writes a whole object (no mask of granules, no slices of an object it extends) and may write temporary files */
extern bool sift_sbld_runs_allowed(const SiftScopeBuild *b);
/* Writes the object of the run to a pool of its own and starts the next run; merges the runs as they pile up */
extern void sift_sbld_run_cut(SiftScopeBuild *b);
/* Cuts the run when the tree of the build has reached its soft limit */
extern void sift_sbld_cut_if_full(SiftScopeBuild *b);
/* The last run written, the runs merged into out (or the output of the spec) */
extern void sift_sbld_runs_end(SiftScopeBuild *b, StringInfo out);
/* The object of the run in hand to out, or output when it is not NULL; whole: the object of the build, which names the pairs; on an error the files of the build close */
extern void sift_sbld_emit(SiftScopeBuild *b, StringInfo out, SiftScopeWrite *output, bool whole);
/* What each pool of an emit stream may keep in memory: an even share of what the build has left of its budget */
extern uint64 sift_sbld_stream_room(SiftScopeBuild *b);

#endif							/* SIFT_COL_SCOPE_BUILD_INT_H */
