/*
 * agg/par/par.h - the parallel Sift Aggregate: two strategies over one scan and one transport, chosen by the planner from the estimated number of groups (no GUC: the constants below are those
 * of the cost model of agg/cost/model.h and of PostgreSQL's own settings).
 *
 *   SAGG_P_TWO_STAGE            few groups: every participant aggregates its morsels into a table of its own; the first to finish keeps its table and the others hand it their groups as records; after one
 *                             barrier it merges them and emits the result. Workers return no tuple.
 *   SAGG_P_RADIX_GROUPED        many groups: a participant aggregates into a small table (SIFT_PAR_LOCAL_BYTES) that stays in its cache and, when it is full, scatters the groups as records into
 *                             SIFT_PAR_RADIX_PARTS partitions by the hash of the key; after one barrier every participant claims whole partitions, merges and finishes them, and emits their groups itself, through
 *                             the Gather above it: no group is merged by one process alone, none is emitted twice.
 *   SAGG_P_RADIX_UNGROUPED_DIST count, sum or avg of DISTINCT values of no keys: the distinct values are scattered by the hash of the value, each partition counts its values exactly and adds the count to a shared word (and its sums to the state of its participant); one
 *                             participant emits the row.
 *
 * Both strategies carry the groups as the records of the engine (a header of SiftAggRecHdr and a payload the engine of the node reads: group.c for the node, a table of the test for the tests) through
 * the chunks and the spill files of agg/par/radix.h, so a partial state that outgrows its share of memory leaves for a file and nothing fails. A two-stage run whose groups turn out to be many (a
 * participant's table passes its share of the hash memory, or the chunks run out) sets a flag: after the barrier every participant hands its table over and the run goes on as the radix strategy.
 *
 * The shared state is one block, the DSM chunk of the node, with offsets and no pointer (SiftAggParDsmHdr); the barrier has three phases: 0 scan, 1 merge, 2 (the distinct strategy only) every partition counted.
 */
#ifndef SIFT_AGG_PAR_PAR_H
#define SIFT_AGG_PAR_PAR_H

#include "core/host.h"

#include "storage/barrier.h"
#include "storage/dsm.h"
#include "storage/ipc.h"
#include "utils/wait_event.h"

#include "col/dict_stats.h"
#include "core/par/budget.h"
#include "core/par/morsel.h"
#include "agg/par/radix.h"
#include "agg/acc.h"
#include "agg/engine.h"

#define SIFT_AGG_PAR_DSM_MAGIC		0x53365041U
#define SIFT_PAR_TWO_STAGE_MAX_GROUPS	65536U		/* SIFT_DIRECT_MAX of agg/cost/model.h */
#define SIFT_PAR_TWO_STAGE_MERGE_RATIO	0.05		/* est_groups * workers at most this share of the rows: the merge is not the scan's tail */
#define SIFT_PAR_MIN_GRANULES_PER_W	2U
#define SIFT_PAR_RADIX_PARTS		64U
#define SIFT_PAR_RADIX_PARTS_WIDE	256U			/* 256 buckets from SIFT_PAR_WIDE_WORKERS workers */
#define SIFT_PAR_WIDE_WORKERS		4
#define SIFT_PAR_LOCAL_GROUPS		65536U			/* the slots the coordinator of the partitions is told for a local table (agg/par/radix.h): a participant of this node makes its own */
#define SIFT_PAR_LOCAL_BYTES		((uint64) 32 << 20)	/* the table of a participant: it is handed over at this many bytes, or at its share of the hash memory when that is less; the groups of a query that fit it are exported once, at the end of the scan */
#define SIFT_PAR_MIN_SHARE_BYTES	SIFT_PAR_BUDGET_MIN_SLICE
#define SIFT_PAR_SCAN_BYTES			(3 * SIFT_PAR_MIN_SHARE_BYTES + 4 * BLCKSZ)
#define SIFT_PAR_MAX_DIST			PG_UINT16_MAX
#define SIFT_PAR_DIST_FLAT_SHARE	0.3			/* the share of the rows whose values a participant of a query of no keys hands over: it dedups them first */

typedef enum SiftAggParStrategy
{
	SAGG_P_SERIAL = 0,
	SAGG_P_TWO_STAGE = 1,
	SAGG_P_RADIX_GROUPED = 2,
	SAGG_P_RADIX_UNGROUPED_DIST = 3,
	SAGG_P_ROWS = 4
} SiftAggParStrategy;

/* ---- the planner's decision: numbers in, a strategy out (agg/par/plan.c) ---- */

typedef struct SiftAggParInput
{
	bool		parallel_scan;		/* sift.parallel_scan */
	bool		has_rls;			/* row security or a security barrier applies */
	const char *hazard;		/* why a target, qual, having or group expression or an aggregate does not run in a worker (NULL: all do) */
	bool		exact_float;		/* sift.agg_exact_float */
	bool		float_sum_avg;		/* a sum or avg of a float */
	bool		has_distinct;		/* a count(DISTINCT) */
	bool		force;				/* sift.test_agg_par_min_rows = 0: takes the workers the settings allow, whatever the rows, the granules and the cost say */
	int			max_workers;		/* max_parallel_workers_per_gather */
	int			nkeys;
	int			nsets;
	int			naggs;
	double		est_rows;			/* rows the scan accepts */
	double		granule_workers;	/* the worker budget after accounting for scan granules */
	double		est_groups;			/* output groups of all the sets of keys, >= 1 */
	double		state_bytes;		/* of one group: its key and accumulators */
	double		hash_limit;			/* get_hash_memory_limit() */
	/* the workers the cost model of agg/cost/model.h picks (0: the serial plan is cheaper) given the most the granules allow */
	int			(*cost_workers) (void *arg, int max_by_granules);
	void	   *cost_arg;
} SiftAggParInput;

/* SAGG_P_SERIAL with *why the rule that keeps it serial (NULL: no workers asked for) */
extern SiftAggParStrategy sift_agg_par_choose_strategy(const SiftAggParInput *in, int *nworkers, const char **why);

/* ---- the records ---- */

#define AGGREC_WIDE		0x0001		/* the key is the bytes after the accumulators */
#define AGGREC_PLAIN		0x0002		/* the state of a set of no keys */
#define AGGREC_DIST		0x0004		/* a distinct value of a group (or of the query): the payload is the engine's */

/*
 * The header of every record, whatever the engine puts after it: the transport reads len (a multiple of 8) and hash64 (at offset 8, where agg/par/radix.h partitions by it); set_idx is the grouping set,
 * key the inline key of the group or the reference of a wide one.
 */
typedef struct SiftAggRecHdr
{
	uint32		len;
	uint16		set_idx;
	uint16		flags;
	uint64		hash64;
	SiftInlineKey16 key;
} SiftAggRecHdr;

StaticAssertDecl(offsetof(SiftAggRecHdr, hash64) == 8 && sizeof(SiftAggRecHdr) == 32, "the hash is where the partitions read it");

#define AGGREC_DIST_INT		0x0008		/* a value of an integer COUNT(DISTINCT), see SiftAggDistRec */
#define AGGREC_DATUM_KEYS	0x0010
#define AGGREC_DIST_FUSED	0x0020		/* AGGREC_DIST_INT carrying uint64 arm_mask for fused group slot */

/* A value of an integer COUNT(DISTINCT) (agg/par/dist.h): slot is the aggregate index, the plen bytes of its group (its nulls and its key) follow it */
typedef struct SiftAggDistRec
{
	uint32		len;
	uint16		plen;
	uint16		flags;
	uint64		hash64;
	int64		value;
	uint16		slot;
	uint16		pad;
} SiftAggDistRec;

StaticAssertDecl(sizeof(SiftAggDistRec) % 8 == 0 && offsetof(SiftAggDistRec, hash64) == offsetof(SiftAggRecHdr, hash64) && offsetof(SiftAggDistRec, flags) == offsetof(SiftAggRecHdr, flags), "a record of a value has the head of every record");

typedef void (*SiftAggRecPut) (void *arg, const uint8 *rec, uint32 len);
/* The room for a record of len bytes of the hash that the transport gives, for the engine to build the record in it at once, or NULL when it has none that size (the engine then puts the record) */
typedef uint8 *(*SiftAggRecRoom) (void *arg, uint64 hash, uint32 len);

typedef struct SiftAggRecSink
{
	SiftAggRecPut put;
	SiftAggRecRoom room;				/* NULL: every record is put */
	void	   *arg;
} SiftAggRecSink;

/* ---- the engine: what a participant folds rows into and what finishes a group; group.c for the node ---- */

typedef struct SiftAggParWorkerStats
{
	uint64		morsels_stolen;
	uint64		parts_scanned;
	uint64		grans_scanned;
	uint64		grans_pruned_zone;
	uint64		grans_pruned_bloom;
	uint64		grans_pruned_skip;
	uint64		grans_pruned_search;
	uint64		grans_pruned_tid;
	uint64		grans_pruned_router;
	uint64		l0_slabs_read;
	uint64		bytes_compressed;
	uint64		bytes_decoded;
	uint64		cache_hits[SIFT_CACHE_CLS_COUNT];
	uint64		cache_misses[SIFT_CACHE_CLS_COUNT];
	uint64		coverage_direct;
	uint64		coverage_parts;
	uint64		coverage_granules;
	uint64		coverage_residual;
	uint64		grans_preagg;
	uint64		grans_preagg_delta;
	uint64		grans_preagg_super;
	uint64		grans_preagg_net;
	uint64		grans_except_read;
	uint64		point_rows;
	uint64		grans_pruned_dict;
	uint64		cfilt_grans_total;
	uint64		cfilt_grans_hit;
	uint64		rows_scanned;
	uint64		heap_reread_rows;
	uint64		heap_vet_rows;
	uint64		log_vet_rows;
	uint64		heap_rows_dead;
	uint64		heap_vet_blocks;
	uint64		heap_vet_why[SIFT_VET_NWHY];
	uint64		aio_batches;
	uint64		aio_blocks;
	uint64		groups_emitted;
	uint64		radix_parts_claimed;
	uint64		radix_parts_spilled;
	uint64		spill_bytes;
	uint64		peak_mem_bytes;
	uint64		topk_dropped;	/* the groups the heap of an ORDER BY .. LIMIT of the participant left out */
	uint64		workers;		/* 1 for a parallel worker, 0 for the leader: summed, the workers that ran */
	uint64		dirty_rows;
#ifdef SIFT_TESTING
	uint64		dict_code_u32_decodes;
	uint64		dict_code_i64_temps;
	uint64		dict_str_view_allocs;
	uint64		dict_group_batches;
	uint64		dict_dist_batches;
	uint64		dict_shared_batches;
	uint64		pad[3];
#else
	uint64		pad[9];
#endif
} SiftAggParWorkerStats;

/* the counters of the participants are an array in the shared block, each a whole number of cache lines; a run is palloc'd, so the type has no alignment of its own */
StaticAssertDecl(sizeof(SiftAggParWorkerStats) % PG_CACHE_LINE_SIZE == 0, "a participant's counters do not share a cache line with another's");

extern void sift_agg_par_fold_stats(SiftAggParWorkerStats *st, const SiftAggScanStats *cur, const SiftAggScanStats *seen);

typedef struct SiftAggTopKRun SiftAggTopKRun;

static inline uint32
sift_agg_par_two_stage_cap(uint32 workers)
{
	return Min(SIFT_PAR_TWO_STAGE_MAX_GROUPS, 262144U / workers);
}

typedef struct SiftAggParEngine
{
	void	   *env;
	/*
	 * A state the rows or the records fold into. whole: it is the state of the whole answer (a serial run, the table the two-stage run keeps, the row of the distinct strategy), so a set of no
	 * keys emits its row though nothing was folded into it; a state of one partition emits the row of that set only if the records of the set were merged into it. The distinct values of a
	 * state are counted when it is finished; a participant's state is exported before that and the values travel as AGGREC_DIST records.
	 */
	void	   *(*local_new) (void *env, bool whole);
	/* The state a participant folds its rows into: presized for the groups it holds before it hands them over, where the state of a partition is for the groups of one partition */
	void	   *(*scan_new) (void *env);
	void		(*local_free) (void *local);
	/* fn(arg) is called after every batch the scan folds into a state, so that a participant that holds too much hands it over between two batches of a morsel, not after the whole of it; put(arg, rec, len) flushes oversized per-batch distinct buffers mid-batch */
	void		(*scan_hook) (void *env, void (*fn) (void *arg), SiftAggRecPut put, void *arg);
	/* Folds the rows of the morsel (the part is an index into the parts of the shared block) */
	void		(*scan_morsel) (void *local, const SiftMorsel *m, SiftAggParWorkerStats *stats);
	void		(*scan_unmatched) (void *local);
	/* The bytes of the groups and distinct values it holds: the participant empties it into the partitions when this passes its export_cap */
	uint64		(*local_load) (const void *local);
	uint64		(*local_groups) (const void *local);
	/* Every group as records (the state of each, and the pending distinct values); the state is empty afterwards. A set of no keys gives its record even when it holds no row */
	void		(*local_export) (void *local, const SiftAggRecSink *sink);
	void		(*local_merge) (void *local, const uint8 *rec);
	/* The records of a block of a partition (whole records, one after the other), merged with one switch of memory context and one check of the memory for all of them */
	void		(*local_merge_block) (void *local, const uint8 *block, uint32 len);
	/* Finish exporting before the keeper starts merging. */
	void		(*local_bound) (void *local);
	/* Reserve room in a partition that is about to merge at most n groups. */
	void		(*local_presize) (void *local, uint64 n);
	/* The state is final: local_next gives the groups, once each */
	void		(*local_finish) (void *local);
	bool		(*local_next) (void *local, Datum *values, bool *isnull);
	/* The final state's groups offered to the heap of a ORDER BY .. LIMIT, which makes the Datums of the keys of those that stay only */
	void		(*local_offer) (void *local, SiftAggTopKRun *topk);
	/* The distinct strategy: the number of distinct values of aggregate slot the partitions merged into local, and the total that the final state is given */
	uint64		(*local_dist_count) (const void *local, uint32 slot);
	void		(*local_set_dist) (void *local, uint32 slot, uint64 total);
	/* The sums of the DISTINCT values a partition merged into from (counted by local_dist_count first), added to the state of the aggregates of into */
	void		(*local_take_sums) (void *into, const void *from);
	/* The state of a partition emptied for the records of the next one (its tables and buffers are kept): a participant counts one partition after another in one state. False when the state
	 * spilled: its tables and files are gone, and the caller makes another */
	bool		(*local_reset) (void *local);
} SiftAggParEngine;

/* ---- the shared block ---- */

/* The counters of the two-stage strategy's merge that EXPLAIN prints: the records that went through the chunks and their bytes */
typedef struct SiftParPartialRing
{
	pg_atomic_uint64 total_recs;
	pg_atomic_uint64 total_bytes;
	uint32		max_chunks;
	uint32		pad;
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftParPartialRing;

typedef struct SiftAggParDsmHdr
{
	uint32		magic;
	uint16		strategy;
	uint16		nworkers_planned;
	uint32		n_parts;			/* the parts the morsels are over */
	uint32		n_staged_dead;
	uint32		n_aggs;
	uint32		n_dist;
	uint32		radix_nparts;
	uint32		radix_max_chunks;
	uint32		rescan_gen;
	dsm_handle	seg_handle;			/* the workers find their segment by it: InitializeWorkerCustomScan has the table of contents, not the segment */
	uint32		plain_slot_bytes;	/* of the record each participant leaves for the final state (the distinct strategy) */
	uint32		n_children;			/* the relations the parts are of (the partitions of a table, else one) */
	bool		streamed;
	bool		alone;				/* the leader runs the scan by itself (its lookup tables need passes of the scan, or join no row): the workers return nothing */

	/* byte offsets from this header, each on a cache line */
	Size		part_ref_bytes;
	Size		parts_off;
	Size		staged_dead_off;
	Size		morsel_off;
	Size		coord_off;
	Size		plain_off;
	Size		dist_off;
	Size		stats_off;
	Size		lookup_off;			/* the lookup tables of the joins, which the leader read (agg/star/run.h: sift_agg_star_flat_write) */
	Size		lookup_bytes;
	Size		total_bytes;

	Barrier		phase_barrier pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint32 next_pid pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint32 keeper pg_attribute_aligned(PG_CACHE_LINE_SIZE);		/* the participant that keeps its table (two-stage) */
	pg_atomic_uint32 final_emitter pg_attribute_aligned(PG_CACHE_LINE_SIZE);	/* the one that emits the single row (distinct) */
	pg_atomic_uint32 escalated pg_attribute_aligned(PG_CACHE_LINE_SIZE);	/* the two-stage run turned into a radix one */
	pg_atomic_uint32 overflow_risk pg_attribute_aligned(PG_CACHE_LINE_SIZE);	/* a state handed to the partitions may overflow: checked once cooperatively before emission */
	pg_atomic_uint32 overflow_next_part pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint32 aborted pg_attribute_aligned(PG_CACHE_LINE_SIZE);		/* a participant aborted: no survivor emits partial rows */
	SiftParPartialRing ring;
	SiftParMemBudget mem_budget;		/* fixed slots, including late arrivals */
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftAggParDsmHdr;

/* What the block holds, for its size and its offsets */
typedef struct SiftAggParShape
{
	SiftAggParStrategy strategy;
	int			nworkers;
	uint32		n_parts;
	Size		part_ref_bytes;
	uint32		n_children;
	uint32		n_staged_dead;
	uint32		n_aggs;
	uint32		n_dist;
	uint32		granules_total;
	uint32		max_chunks;
	uint32		radix_nparts;
	uint32		plain_slot_bytes;
	Size		lookup_bytes;
	uint64		mem_budget;
	Size		prefix_bytes;
	Size		leader_bytes;
	Size		shared_bytes;
	uint32		consumers;
} SiftAggParShape;

extern uint32 sift_agg_par_chunks(SiftAggParStrategy strategy, double expected_bytes);
extern uint32 sift_agg_par_radix_parts(SiftAggParStrategy strategy, int nworkers);
extern int	sift_agg_par_fit_workers(int workers, bool rows, bool distinct);
extern bool sift_agg_par_admit_fits(const SiftAggParShape *sh, Size plan_window);
extern Size sift_agg_par_admit(SiftAggParShape *sh, Size plan_window);
extern Size sift_agg_par_dsm_size(const SiftAggParShape *sh);
/* Lays the block out in raw (sift_agg_par_dsm_size bytes) and initializes every shared word; granules[p] is the granules of part p */
extern SiftAggParDsmHdr *sift_agg_par_dsm_init(void *raw, dsm_segment *seg, const SiftAggParShape *sh, const uint32 *granules);
extern SiftAggParDsmHdr *sift_agg_par_dsm_block(void *chunk);
extern void sift_agg_par_dsm_reinit(SiftAggParDsmHdr *hdr, const uint32 *granules);

static inline SiftParCoord *
sift_agg_par_coord(SiftAggParDsmHdr *h)
{
	return (SiftParCoord *) ((char *) h + h->coord_off);
}

/* The deletes the leader's transaction made in relation child that are not written yet: the block holds n_children + 1 offsets (in addresses) of the lists, then the lists */
static inline uint64 *
sift_agg_par_staged_starts(const SiftAggParDsmHdr *h)
{
	return (uint64 *) ((char *) h + h->staged_dead_off);
}

static inline const uint64 *
sift_agg_par_staged_dead(const SiftAggParDsmHdr *h, uint32 child, uint32 *n)
{
	const uint64 *start = sift_agg_par_staged_starts(h);

	*n = (uint32) (start[child + 1] - start[child]);
	return start + h->n_children + 1 + start[child];
}

static inline SiftMorselQueue *
sift_agg_par_morsels(SiftAggParDsmHdr *h)
{
	return (SiftMorselQueue *) ((char *) h + h->morsel_off);
}

static inline SiftAggParWorkerStats *
sift_agg_par_stats(SiftAggParDsmHdr *h, int pid)
{
	return (SiftAggParWorkerStats *) ((char *) h + h->stats_off) + pid;
}

/* One counter a line: the participants that end partitions add to every one of them */
typedef union SiftAggParDistTotal
{
	pg_atomic_uint64 v;
	char		pad[PG_CACHE_LINE_SIZE];
} SiftAggParDistTotal;

StaticAssertDecl(sizeof(SiftAggParDistTotal) == PG_CACHE_LINE_SIZE, "a distinct total owns its cache line");

static inline pg_atomic_uint64 *
sift_agg_par_dist_total(SiftAggParDsmHdr *h, uint32 s)
{
	return &((SiftAggParDistTotal *) ((char *) h + h->dist_off))[s].v;
}

/* ---- the run of one participant ---- */

typedef enum SiftAggParStage
{
	SAGG_S_NEW,
	SAGG_S_LOCAL,					/* emitting the table this participant kept */
	SAGG_S_PARTS,					/* claiming and emitting partitions */
	SAGG_S_DONE
} SiftAggParStage;

typedef struct SiftAggParRun
{
	SiftAggParDsmHdr *hdr;
	SiftParCoord *coord;
	const SiftAggParEngine *eng;
	SiftAggTopKRun *topk;			/* the heap the groups of the participant go to instead of the Gather */
	int			pid;
	bool		attached;
	bool		admitted;
	uint32		generation;
	SiftAggParStage stage;
	void	   *local;				/* the state the scan folds into; the kept table, or the one of the final row */
	void	   *plocal;				/* the state of the partitions: holds the one being emitted while emitting, else it is empty */
	bool		emitting;
	SiftRadixLocal *rl;
	SiftRadixSpillReader *spill_reader;
	uint32		parts_seen;
	SiftAggParWorkerStats stats;
	uint64		ring_recs;
	uint64		ring_bytes;
	uint64		export_cap;			/* the bytes a table holds before it is handed to the partitions: sift_agg_par_share */
	uint32		tick;				/* tuples since the last interrupt check */
#ifdef SIFT_TESTING
	SiftExecDictStats dict_stats0;
#endif
} SiftAggParRun;

/* The hash memory share of one participant after accounting for the DSM chunk pool, and its export threshold (at most SIFT_PAR_LOCAL_BYTES) */
extern uint64 sift_agg_par_worker_budget(const SiftAggParDsmHdr *hdr);
extern uint64 sift_agg_par_share(const SiftAggParDsmHdr *hdr);
extern SiftAggParRun *sift_agg_par_run_new(SiftAggParDsmHdr *hdr, const SiftAggParEngine *eng, SiftAggTopKRun *topk);
/* The next finished group of this participant, false when it has no more; the first call runs the scan */
extern bool sift_agg_par_next(SiftAggParRun *r, Datum *values, bool *isnull);
/* The next group of a final state, or with a heap every group of it offered there (false at once) */
extern bool sift_agg_par_local_next(SiftAggParRun *r, void *local, Datum *values, bool *isnull);
extern uint64 sift_agg_par_local_cap(const void *env, uint64 budget);
/* Leaves the barrier if this participant is still at it, publishes its counters, frees it */
extern void sift_agg_par_run_publish(const SiftAggParRun *r);
extern void sift_agg_par_run_end(SiftAggParRun *r);
/* Runs body, so that an error in it or the exit of the process leaves the barrier of the others at once, not waiting for this participant */
extern void sift_agg_par_guarded(SiftAggParRun *r, void (*body) (SiftAggParRun *r));

/* the pieces the strategies share (agg/par/scan.c) */
extern int	sift_agg_par_attach(SiftAggParRun *r);
extern void sift_agg_par_leave(SiftAggParRun *r);
extern void sift_agg_par_scan(SiftAggParRun *r, void (*relief) (void *r));
#ifdef SIFT_TESTING
extern void sift_agg_test_checkpoint(const SiftAggParRun *r, bool handoff);
#endif
extern void sift_agg_par_export(SiftAggParRun *r);
extern void sift_agg_par_export_plain(SiftAggParRun *r);
extern void sift_agg_par_finish_stages(SiftAggParRun *r);
extern void sift_agg_par_merge_part(SiftAggParRun *r, void *into, uint32 part);
extern void sift_agg_par_merge_part_keep(SiftAggParRun *r, void *into, uint32 part, bool keep);
extern void sift_agg_par_check_overflow(SiftAggParRun *r);
extern bool sift_agg_par_claim_part(SiftAggParRun *r, uint32 *part);
extern uint32 sift_agg_par_barrier_event(void);

/* the strategies (agg/par/twostage.c, agg/par/radix_run.c) */
extern bool sift_agg_par_two_stage_next(SiftAggParRun *r, Datum *values, bool *isnull);
extern bool sift_agg_par_radix_next(SiftAggParRun *r, Datum *values, bool *isnull);
extern bool sift_agg_par_dist_next(SiftAggParRun *r, Datum *values, bool *isnull);
extern bool sift_agg_par_emit_parts(SiftAggParRun *r, Datum *values, bool *isnull);

#endif							/* SIFT_AGG_PAR_PAR_H */
