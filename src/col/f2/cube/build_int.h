/*
 * col/f2/cube/build_int.h - what build.c (the granules, the nodes), evict.c (the budget: evict open nodes, drop month cubes) and build_end.c (the
 * object, the runs) of the summary build share: the accumulators of a key and the state of one build.
 *
 * A build holds its keys in runs (build_run.c): when the state left after eviction reaches the run budget, each key of the run writes a raw record of
 * its accumulators to a temporary pool and the run starts again with no key; the end merges the records of each key and lays the key out.
 */
#ifndef SIFT_COL_SCOPE_BUILD_INT_H
#define SIFT_COL_SCOPE_BUILD_INT_H

#include "common/hashfn.h"
#include "storage/buffile.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/mpost.h"
#include "col/f2/cube/l1_meas.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/cube/wire.h"
#include "core/memtrack.h"

typedef struct SiftMemberRun
{
	uint16		start;			/* first row ordinal in granule */
	uint16		len;			/* contiguous row count */
	uint16		excl;			/* 0 = included, 1 = excluded */
	uint16		uid;			/* compact distinct-member id (0..63), or UINT16_MAX */
} SiftMemberRun;

typedef struct SiftMemberFold
{
	int64		member;
	SiftScopeCubeAcc all;
	SiftScopeMonthTable months;
	SiftScopeDayTable days;
	SiftScopeCubeAcc excl_all;
	SiftScopeMonthTable excl_months;
	SiftScopeDayTable excl_days;
	uint32		ninc;
	uint32		nexcl;
	bool		has_inc;
	bool		has_excl;
} SiftMemberFold;

typedef struct SiftMembership
{
	uint16		hi;				/* owner key ordinal >> 16 */
	uint16		lo;				/* owner key ordinal & 0xffff */
	uint16		run;			/* index into SiftMemberships.runs (bit 15: 1 = included, 0 = excluded) */
} SiftMembership;

typedef struct SiftMemberships
{
	MemoryContext cx;
	BufFile    *file;
	SiftMembership *items;
	SiftMemberRun *runs;
	void	   *mtab;
	uint32		nuniq;
	uint32		nruns;
	uint32		capruns;
	uint32		n;
	uint32		cap;
	uint64		total;			/* number of (ord, run) pairs */
	uint64		row_total;		/* logical expanded (ord, row) count */
	uint64		pos;
	uint64		head;			/* (ord << 32) | (inc << 31) | run_idx, or UINT64_MAX */
	Size		peak;
	bool		sorted;			/* items[] naturally non-decreasing so qsort is skipped */
	bool		no_uid;			/* skip distinct-member tracking when folding is disabled */
	uint64		last_key;
} SiftMemberships;

extern uint32 sift_sbld_run_put(SiftMemberships *m, uint32 start, uint32 len, uint32 uid, bool excluded);
extern uint32 sift_sbld_run_uid(SiftMemberships *m, int64 member);
extern void sift_sbld_member_put(SiftMemberships *m, uint32 ord, uint32 run_idx, bool excluded);
extern void sift_sbld_member_sort(SiftMemberships *m);
extern void sift_sbld_member_next(SiftMemberships *m);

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

#define KEYS_INIT			64		/* the keys a run makes room for at first */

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
	uint64		open_part_id;	/* owning base partition id of open L1 / current partition acc */
	uint64		open_part_gen;	/* part generation of open L1 when l1_full_shape keeps nodes part-gen aligned */
	bool		pcontrib_flushed;	/* at least one partition contribution flushed to b->pcw */
} KeyAcc;

typedef struct NodeRec
{
	SiftScopeL1Node d;			/* key_ordinal: the ordinal in the pair map until the end */
	uint32		pm_ord;
	uint32		block_len;
	uint64		block_off;
	uint32		first_arrival;
	uint64		part_id;
} NodeRec;

static inline NodeRec
sift_sbld_node_at(const SiftScopeSection *nodes, uint32 idx)
{
	NodeRec		node;

	sift_scope_bytes_read(nodes, (uint64) idx * sizeof(node), sizeof(node), &node);
	return node;
}

typedef struct TimeRuns
{
	SiftScopeSort order;
	SiftScopePool cubes;
	SiftScopePool directory;
	SiftScopePool block;
} TimeRuns;

typedef struct EndWork
{
	SiftScopePool nodes;
	SiftScopeSort ordered;
	SiftScopeSort remap;
	TimeRuns	time;
} EndWork;

struct SiftScopeBuild
{
	EndWork		end_work;
	MemoryContext mcxt;
	MemoryContext out_cx;		/* the context the build began in, which outlasts it: where the object is written, as a writer of the caller may allocate there */
	MemoryContext run_cx;		/* what the build keeps across its runs (sift_sbld_state_begin): the pools, the slices, the homes, the entity months */
	MemoryContext acc_cx;		/* of the run, what its keys hold: the accumulators, the key directory, the nodes; measured against acc_limit, reset when it is cut */
	MemoryContext excl_cx;		/* of acc_cx, the KeyExclAcc of the keys: a slab, as an AllocSet would round each up to twice its size */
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
	Size		room;			/* of budget, what the envelope left the build when it began: what its pools, runs and merges are sized to */
	Size		env_cap;		/* current envelope room capped by budget, updated on each measure */
	Size		acc_limit;		/* the bytes acc_cx may hold: the remaining budget adjusted for memory pressure */
	Size		gran_peak;		/* the most a granule held in gran_cx */
	Size		acc_room;		/* acc_limit in the bytes the accounting counts, scaled by what acc_cx had allocated at the last granule */
	SiftMemTracker mem;			/* admission and peak memory of the whole build */
	uint32		run_granules;	/* the granules the run took */
	bool		in_granule;		/* a granule is in hand: a run cut now splits its keys between two runs */
	uint64		evictions;		/* the open nodes the build evicted or flushed at a cut: the nodes of a key are in arrival order */
	SiftScopePool raw[2];		/* the records of the runs cut so far (build_run.c), and those of a level of their merge */
	uint32		raw_at;			/* the pool of raw that holds the runs */
	uint64	   *run_end;		/* where each run ends in its pool */
	uint32		nruns;
	uint32		capruns;
	Size	   *open_size;		/* the bytes of the open node of each key of the run, by index: what a flush of it gives back */
	Size	   *l2m_size;		/* the bytes of the level-2 month/day tables of each key of the run, by index */
	SiftMaxHeap open;			/* keys with >= SIFT_SCOPE_L1_MIN refs in their open node, largest on top */
	SiftMaxHeap open_small;		/* keys with < SIFT_SCOPE_L1_MIN refs in their open node, largest on top */
	SiftMaxHeap l2m_heap;		/* keys with level-2 month/day cubes in memory, largest est_l2m on top */
	SiftScopePool spills;
	bool		spills_open;
	const SiftScopeGranMask *mask;
	SiftScopePool l0pool;
	SiftScopePool entries_pool;
	SiftScopePool l1pool;
	SiftScopePoolBudget local_pool_budget;
	SiftScopePoolBudget *pool_budget;
	NodeRec    *nodes;
	uint32		nnodes;
	uint32		capnodes;
	SiftScopePartMapEntry *parts;
	SiftScopeSection list_cube;
	uint64	   *part_ids;
	uint32	   *part_phys_first;
	uint64		first_part_id;
	bool		has_part_ids;
	bool		multi_part_ids;
	uint64		cur_part_id;
	uint64		cur_part_gen;
	SiftPartContribWriter pcw;
	SiftScopeSection pcw_sec;
	SiftScopePartContribHdr pcw_hdr;
	bool		pcw_ready;
	uint32		nparts;
	uint32		cap_parts;
	uint32		total_granules;
	SiftScopeDict dict;
	SiftScopeBuildStats stats;
	uint32		nrings;
	uint32		depth[SIFT_SCOPE_TOPK_RINGS_CAP];	/* the rows each ring keeps for a key */
	const SiftTopKOrder *ring_order;	/* NULL: the parts are in the order of the object */
	SiftHomeSet homes;			/* the entity runs of the granule in hand and the homes of every entity so far (a scope clustered by primary key) */
	SiftMpostAcc mpost;			/* partition-local physical member postings */
	SiftEntityMonthAcc *em;		/* shared per-entity monthly summary accumulator */
	MemoryContextCallback reset_cb;
	MemoryContextCallback run_cb;
	MemoryContextCallback key_cb;
	bool		closed;
#ifdef SIFT_TESTING
	uint64		directory_hash;
	uint64		memberships;
	uint64		membership_spills;
#endif
};

#define IN_BUILD(b)	MemoryContext old_cx_ = MemoryContextSwitchTo((b)->acc_cx); (b)->caller = old_cx_
#define OUT_BUILD()	MemoryContextSwitchTo(old_cx_)

#define SRC_CALL(b, call) \
	do { \
		MemoryContext o_ = MemoryContextSwitchTo((b)->caller); \
		call; \
		MemoryContextSwitchTo(o_); \
	} while (0)

static inline bool
sift_sbld_key_in_shard(const SiftScopeBuild *b, uint32 ord)
{
	return b->spec.key_shard_n <= 1 || (ord % b->spec.key_shard_n) == b->spec.key_shard_id;
}

static inline bool
sift_sbld_em_in_shard(const SiftScopeBuild *b, int64 member)
{
	return b->spec.key_shard_n <= 1 || ((uint64) member % b->spec.key_shard_n) == b->spec.key_shard_id;
}

static inline bool
sift_sbld_l1_meas_only(const SiftScopeBuild *b)
{
	return (b->spec.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 && !b->spec.l1_full_shape;
}

static inline bool
sift_sbld_mpost_want(const SiftScopeBuild *b, uint32 gidx)
{
	return b->mpost.active && (b->mask == NULL || (gidx >= b->mask->all_lo && gidx < b->mask->all_hi));
}

static inline bool
sift_sbld_track_pcontrib(const SiftScopeBuild *b)
{
	return b->multi_part_ids && (b->spec.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 && sift_shape_needs_pcontrib(b->spec.shape);
}

static inline void
sift_sbld_note_part_id(SiftScopeBuild *b, uint64 part_id)
{
	if (part_id == 0)
		return;
	b->has_part_ids = true;
	if (b->first_part_id == 0)
		b->first_part_id = part_id;
	else if (b->first_part_id != part_id)
		b->multi_part_ids = true;
}

static inline SiftScopeShape
sift_sbld_l1_shape(const SiftScopeBuild *b)
{
	return sift_sbld_l1_meas_only(b) ? sift_scope_meas_only_shape(b->spec.shape) : b->spec.shape;
}

static inline void
sift_sbld_excl_free(KeyExclAcc **e)
{
	if (*e == NULL)
		return;
	sift_scube_free(&(*e)->all);
	sift_smonth_free(&(*e)->months);
	sift_sday_free(&(*e)->days);
	pfree(*e);
	*e = NULL;
}

/* Returns the arrays of the open L1 node of a key to the allocator */
extern void sift_sbld_release_open_l1(KeyAcc *k);
/* Encodes the open L1 node of a key into *n and *blk (in CurrentMemoryContext) without appending to l1pool/nodes */
extern void sift_sbld_encode_l1_node(SiftScopeBuild *b, KeyAcc *k, NodeRec *n, StringInfo blk);
/* Folds a key's open L1 cubes into its running L2 cubes (in CurrentMemoryContext) */
extern void sift_sbld_fold_l1_to_l2(SiftScopeBuild *b, KeyAcc *k);
/* Writes the open node of a key to the level-1 pool and folds its cubes into the level-2 ones; release: the arrays of the node go back to the allocator */
extern void sift_sbld_flush_l1(SiftScopeBuild *b, KeyAcc *k, bool release);
extern void sift_sbld_pcontrib_flush_key(SiftScopeBuild *b, KeyAcc *k);
extern void sift_sbld_part_switch(SiftScopeBuild *b, KeyAcc *k);
extern void sift_sbld_pcontrib_prepare(SiftScopeBuild *b, SiftPartContribWriter *out_pcw, uint64 pool_limit);
extern bool sift_sbld_pcontrib_fold_key(SiftScopeBuild *b, KeyAcc *k, SiftPartContribWriter *out_pcw, uint32 key_ord);
extern void sift_sbld_ensure_excl(const SiftScopeBuild *b, KeyAcc *k);
extern void sift_sbld_fold_gran_l1_meas(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeGranCube *gc, bool all_excl);
extern void sift_sbld_member_note(KeyAcc *k, int64 member, bool coded);
extern void sift_sbld_ref_append(KeyAcc *k, uint32 gidx, uint32 slice_id);
extern void sift_sbld_fold_gran_cube(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeGranCube *gc, bool all_excl);
extern void sift_sbld_cut_excl_l1_meas(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows, const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map);
extern void sift_sbld_cut_excl_rows(const SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows, const SiftScopeDictMap *map, uint32 start, uint32 len);
extern SiftMemberFold *sift_sbld_fold_members(const SiftScopeBuild *b, const SiftScopeRows *rows, const SiftScopeDictMap *map,
											  const SiftMemberRun *runs, uint32 nruns, uint32 nuniq);
extern void sift_sbld_free_member_folds(SiftMemberFold *folds, uint32 nuniq);
/* Buffers impure rows in compact form until L1 flush (or fold cap) */
extern void sift_sbld_l1_push_rows(SiftScopeBuild *b, KeyAcc *k, const SiftScopeRows *rows, const uint32 *sel, uint32 nsel, const SiftScopeDictMap *map);
extern void sift_sbld_l1_materialize(SiftScopeBuild *b, KeyAcc *k);
/* Brings the bytes the build counts for a key and the eviction heaps up to what the key holds now */
extern void sift_sbld_account(SiftScopeBuild *b, KeyAcc *k);
extern void sift_sbld_end_close(EndWork *w, SiftScopeSort *parts, void (*close_file) (BufFile *volatile *));
extern void sift_sbld_key_reset_cb(void *arg);
struct SiftEmitStream;
extern void sift_sbld_time_cut(SiftScopeBuild *b, KeyAcc *k, bool finish);
extern void sift_sbld_time_emit(SiftScopeBuild *b, struct SiftEmitStream *st, KeyAcc *k, SiftKeyRec *rec);
extern void sift_sbld_unspill(SiftScopeBuild *b, KeyAcc *k, const SiftScopeSection *sec,
							  const SiftScopeSection *nodes, uint32 nnodes);
/*
 * Measures what the build holds: acc_limit is the budget less the rest of the build (its pools, and the largest granule so far), within the soft limit of
 * its envelope less what the owner holds there (the pairs, the scan, the output), and acc_room is that
 * in the bytes the accounting counts, scaled by what acc_cx has allocated: the room eviction works to until the next measure, at the end of a granule.
 */
extern void sift_sbld_measure(SiftScopeBuild *b);
/* The bytes the builder may hold beside its used ones: its budget, within the soft limit of its envelope less what the owner holds there (samples the envelope) */
static inline Size
sift_sbld_hard_cap(const SiftScopeBuild *b)
{
	if (b->spec.envelope == NULL)
		return b->budget;
	return Min(b->budget, b->env_cap + (b->spec.envelope->budget - b->spec.envelope->soft_limit) / 2);
}

extern Size sift_sbld_room(SiftScopeBuild *b, Size used);
extern bool sift_sbld_over_budget(const SiftScopeBuild *b);
extern void sift_sbld_enforce_budget(SiftScopeBuild *b);
/* Brings the accumulators back under acc_room: flushes open nodes, then drops month cubes; true when what the keys hold still passes it */
extern bool sift_sbld_evict_if_over(SiftScopeBuild *b);
extern void sift_sbld_drop_l2_run(SiftScopeBuild *b, KeyAcc *k);
/* MemoryContext reset callbacks closing the BufFiles and the entity months of a run, and the pools of the runs, on abort */
extern void sift_scope_build_reset_cb(void *arg);
extern void sift_scope_build_run_reset_cb(void *arg);
/* What the build keeps across its runs, in run_cx, and the state of its first run */
extern void sift_sbld_state_begin(SiftScopeBuild *b);
/* The state of a new run in acc_cx */
extern void sift_sbld_run_begin(SiftScopeBuild *b);
/* A key with nothing accumulated, in CurrentMemoryContext */
extern KeyAcc *sift_sbld_key_new(const SiftScopeBuild *b, uint32 ord);
/* The key of the run with the ordinal ord, made when the run has none */
extern KeyAcc *sift_sbld_key_acc(SiftScopeBuild *b, uint32 ord);
/* qsort comparators: keys by ordinal; nodes by the ordinal of their key, then by arrival */
extern int	sift_sbld_key_ord_cmp(const void *a, const void *b);
extern int	sift_sbld_node_arrival_cmp(const void *a, const void *b);
/* Folds the level-2 months and days of a key that dropped them back from its nodes */
extern void sift_sbld_l2_from_nodes(SiftScopeBuild *b, KeyAcc *k, const SiftScopeSection *l1_sec, const SiftScopeSection *nodes, uint32 n);
/* A run may be cut: the build writes a whole object (no mask of granules, no slices of an object it extends) and may write temporary files */
extern bool sift_sbld_runs_allowed(const SiftScopeBuild *b);
/* Pool memory limit under PostgreSQL's temp_file_limit semantics (0 = none, -1 = unlimited, >0 = positive KB limit). */
static inline uint64
sift_sbld_temp_pool_limit(uint64 full_limit)
{
	return temp_file_limit > 0 ? Min(full_limit, (uint64) BLCKSZ) : full_limit;
}
/* Writes the record of each key of the run to the run pool and starts the next run */
extern void sift_sbld_run_cut(SiftScopeBuild *b);
/* Between two keys of a granule: cuts the run when its keys still hold more than acc_limit after eviction */
extern void sift_sbld_cut_if_full(SiftScopeBuild *b);
/* The last run written, the runs merged and laid out into out (or the output of the spec) */
extern void sift_sbld_runs_end(SiftScopeBuild *b, StringInfo out);
/* The keys of the runs, in the order of the ordinals, each folded from its records in CurrentMemoryContext with its nodes in *nodes */
typedef struct SiftSbldRawIter SiftSbldRawIter;
extern SiftSbldRawIter *sift_sbld_raw_open(const SiftScopeBuild *b);
extern KeyAcc *sift_sbld_raw_next(SiftScopeBuild *b, SiftSbldRawIter *it, const SiftScopeSection *l1_sec, SiftScopeSection *nodes, uint32 *nnodes);
extern void sift_sbld_raw_close(SiftSbldRawIter *it);
/* The object of the build, from the keys of the run in hand or those of the runs, to out, or output when it is not NULL; on an error the files of the build close */
extern void sift_sbld_emit(SiftScopeBuild *b, StringInfo out, SiftScopeWrite *output);
/* What each pool of an emit stream may keep in memory: an even share of what the build has left of its budget, the keys counted in as the emit frees each once written */
extern uint64 sift_sbld_stream_room(SiftScopeBuild *b);

#define SIFT_L1_ROWBUF_FOLD			(256 * 1024)
#define SIFT_L1_ROWBUF_FOLD_SMALL	(512 * 1024)
#define SIFT_L1_ROWBUF_KEEP			(64 * 1024)

#endif							/* SIFT_COL_SCOPE_BUILD_INT_H */
