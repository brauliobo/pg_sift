#ifndef SIFT_AGG_PAR_PAR_H
#define SIFT_AGG_PAR_PAR_H
#include "access/parallel.h"
#include "agg/ht/ffi.h"
#include "core/par/ffi.h"
#include "port/atomics.h"
#include "storage/barrier.h"
#include "storage/buffile.h"
#include "storage/dsm.h"
#include "storage/shm_mq.h"
#include "storage/shm_toc.h"
#include "storage/sharedfileset.h"
#include "storage/spin.h"
#include "core/host.h"
#include "storage/ipc.h"
#include "utils/wait_event.h"
#include "col/col.h"
#include "agg/accumulator.h"
#include "agg/engine.h"
#define SIFT_MAX_RADIX_PARTS	256
#define SIFT_RADIX_MAX_WORKERS	256
#define SIFT_RADIX_CHUNK_SIZE	(64 * 1024)
/* Hard cap on the upfront DSM chunk pool: /dev/shm is finite and shared across backends; excess blocks spill to single per-worker BufFile */
#define SIFT_RADIX_DSM_POOL_MAX_BYTES	((Size) 64 << 20)
#define SIFT_RADIX_DSM_POOL_MAX_CHUNKS	((uint32) (SIFT_RADIX_DSM_POOL_MAX_BYTES / SIFT_RADIX_CHUNK_SIZE))
/* a participant stages up to this much per partition before it appends a block to the partition (dynamically scaled down for 256 buckets / tight work_mem) */
#define SIFT_RADIX_STAGE		8192
#define SIFT_RADIX_STAGE_MIN	512
typedef struct SiftRadixPart
{
	pg_atomic_uint64 head;
	slock_t		rollover;
	pg_atomic_uint64 est_rows;	/* the records pushed, added once by each participant when its scan is done: an upper bound of the groups */
	pg_atomic_uint32 spilled;	/* a participant wrote a block of this partition to its file */
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRadixPart;
/* The header of a chunk, on a line of its own: the committers of the blocks and the writers of the payload do not share a line */
typedef struct SiftRadixChunk
{
	uint32		next_chunk;		/* the head this chunk replaced */
	pg_atomic_uint32 committed;	/* payload bytes committed */
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRadixChunk;
StaticAssertDecl(sizeof(SiftRadixPart) == PG_CACHE_LINE_SIZE, "a radix partition is one cache line");
StaticAssertDecl(sizeof(SiftRadixChunk) == PG_CACHE_LINE_SIZE, "the header of a radix chunk is one cache line");
typedef struct SiftRadixSpillDir
{
	int32		fn;				/* -1 when this participant wrote no spill file */
	uint32		pad;
	int64		off;
} SiftRadixSpillDir;
typedef struct SiftParCoord
{
	uint32		n_parts;
	uint8		radix_bits;
	uint32		max_chunks;
	uint32		local_cap;
	uint32		rescan_gen;		/* the generation of the spill files: a rescan of the node never meets the files of the scan before it */
	uint32		n_participants;
	uint32		stage_cap;
	Size		mq_size;		/* the bytes of the queue of a worker */
	Size		chunk_pool_off;
	Size		mq_off;
	Size		morsel_off;
	pg_atomic_uint32 next_part pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint32 next_free_chunk pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	Barrier		phase_barrier pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint64 total_rows_scanned pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	pg_atomic_uint64 total_groups_out pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	SharedFileSet spill_files pg_attribute_aligned(PG_CACHE_LINE_SIZE);
	SiftRadixPart parts[SIFT_MAX_RADIX_PARTS];
	SiftRadixSpillDir spill_dir[SIFT_RADIX_MAX_WORKERS];
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftParCoord;
StaticAssertDecl(offsetof(SiftParCoord, next_free_chunk) - offsetof(SiftParCoord, next_part) >= PG_CACHE_LINE_SIZE &&
				 offsetof(SiftParCoord, phase_barrier) - offsetof(SiftParCoord, next_free_chunk) >= PG_CACHE_LINE_SIZE &&
				 offsetof(SiftParCoord, total_rows_scanned) - offsetof(SiftParCoord, phase_barrier) >= PG_CACHE_LINE_SIZE &&
				 offsetof(SiftParCoord, total_groups_out) - offsetof(SiftParCoord, total_rows_scanned) >= PG_CACHE_LINE_SIZE &&
				 offsetof(SiftParCoord, parts) % PG_CACHE_LINE_SIZE == 0,
				 "the hot words of the coordinator are on lines of their own");
extern SiftParCoord *sift_par_coord_init(void *raw, dsm_segment *seg, uint32 max_chunks, int n_workers, uint32 total_granules,
										 uint32 local_cap);
extern SiftParCoord *sift_par_coord_init_custom(void *raw, dsm_segment *seg, uint32 n_parts_radix, uint32 max_chunks, int n_workers, uint32 local_cap);
extern void sift_par_coord_reset(SiftParCoord *c);
extern shm_mq_handle *sift_par_worker_attach(SiftParCoord *c, dsm_segment *seg);
extern shm_mq_handle **sift_par_leader_queues(SiftParCoord *c, dsm_segment *seg, ParallelContext *pcxt);
typedef struct SiftRadixLocal SiftRadixLocal;
typedef struct SiftRadixSpillReader SiftRadixSpillReader;
typedef void (*SiftRadixConsume) (void *arg, const void *rec, uint32 len);
typedef struct SiftRadixSink SiftRadixSink;
extern SiftRadixSink *sift_radix_sink_new(shm_mq_handle *mqh, SiftRadixConsume consume, void *arg);
extern void sift_radix_sink_put(SiftRadixSink *s, const void *rec, uint32 len);
extern void sift_radix_sink_finish(SiftRadixSink *s);
extern void sift_radix_drain(shm_mq_handle **mqh, int n, SiftRadixConsume consume, void *arg);
#define SIFT_AGG_PAR_DSM_MAGIC		0x53365041U
#define SIFT_PAR_LOCAL_GROUPS		65536U			/* the slots the coordinator of the partitions is told for a local table (agg/par/par.h): a participant of this node makes its own */
#define SIFT_PAR_MIN_SHARE_BYTES	SIFT_PAR_BUDGET_MIN_SLICE
#define SIFT_PAR_MAX_DIST			PG_UINT16_MAX
typedef enum SiftAggParStrategy
{
	SAGG_P_SERIAL = 0,
	SAGG_P_TWO_STAGE = 1,
	SAGG_P_RADIX_GROUPED = 2,
	SAGG_P_RADIX_UNGROUPED_DIST = 3,
	SAGG_P_ROWS = 4
} SiftAggParStrategy;
typedef struct SiftAggRecHdr
{
	uint32		len;
	uint16		set_idx;
	uint16		flags;
	uint64		hash64;
	SiftInlineKey16 key;
} SiftAggRecHdr;
StaticAssertDecl(offsetof(SiftAggRecHdr, hash64) == 8 && sizeof(SiftAggRecHdr) == 32, "the hash is where the partitions read it");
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
typedef uint8 *(*SiftAggRecRoom) (void *arg, uint64 hash, uint32 len);
typedef struct SiftAggRecSink
{
	SiftAggRecPut put;
	SiftAggRecRoom room;				/* NULL: every record is put */
	void	   *arg;
} SiftAggRecSink;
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
typedef struct SiftAggTopKRun SiftAggTopKRun;
typedef struct SiftAggParEngine
{
	void	   *env;
	void	   *(*local_new) (void *env, bool whole);
	void	   *(*scan_new) (void *env);
	void		(*local_free) (void *local);
	void		(*scan_hook) (void *env, void (*fn) (void *arg), SiftAggRecPut put, void *arg);
	/* Folds the rows of the morsel (the part is an index into the parts of the shared block) */
	void		(*scan_morsel) (void *local, const SiftMorsel *m, SiftAggParWorkerStats *stats);
	void		(*scan_unmatched) (void *local);
	uint64		(*local_load) (const void *local);
	uint64		(*local_groups) (const void *local);
	void		(*local_export) (void *local, const SiftAggRecSink *sink);
	void		(*local_merge) (void *local, const uint8 *rec);
	/* The records of a block of a partition (whole records, one after the other), merged with one switch of memory context and one check of the memory for all of them */
	void		(*local_merge_block) (void *local, const uint8 *block, uint32 len);
	void		(*local_bound) (void *local);
	void		(*local_presize) (void *local, uint64 n);
	void		(*local_finish) (void *local);
	bool		(*local_next) (void *local, Datum *values, bool *isnull);
	void		(*local_offer) (void *local, SiftAggTopKRun *topk);
	uint64		(*local_dist_count) (const void *local, uint32 slot);
	void		(*local_set_dist) (void *local, uint32 slot, uint64 total);
	void		(*local_take_sums) (void *into, const void *from);
	bool		(*local_reset) (void *local);
} SiftAggParEngine;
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
	Size		part_ref_bytes;
	Size		parts_off;
	Size		staged_dead_off;
	Size		morsel_off;
	Size		coord_off;
	Size		plain_off;
	Size		dist_off;
	Size		stats_off;
	Size		lookup_off;			/* the lookup tables of the joins, which the leader read (agg/star/ffi.h: sift_agg_star_flat_write) */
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
/* Lays the block out in raw (sift_agg_par_dsm_size bytes) and initializes every shared word; granules[p] is the granules of part p */
extern SiftAggParDsmHdr *sift_agg_par_dsm_init(void *raw, dsm_segment *seg, const SiftAggParShape *sh, const uint32 *granules);
extern SiftAggParDsmHdr *sift_agg_par_dsm_block(void *chunk);
extern void sift_agg_par_dsm_reinit(SiftAggParDsmHdr *hdr, const uint32 *granules);
typedef union SiftAggParDistTotal
{
	pg_atomic_uint64 v;
	char		pad[PG_CACHE_LINE_SIZE];
} SiftAggParDistTotal;
StaticAssertDecl(sizeof(SiftAggParDistTotal) == PG_CACHE_LINE_SIZE, "a distinct total owns its cache line");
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
extern uint64 sift_agg_par_worker_budget(const SiftAggParDsmHdr *hdr);
extern uint64 sift_agg_par_share(const SiftAggParDsmHdr *hdr);
extern bool sift_agg_par_next(SiftAggParRun *r, Datum *values, bool *isnull);
#ifdef SIFT_TESTING
extern void sift_agg_test_checkpoint(const SiftAggParRun *r, bool handoff);
#endif
#endif	/* SIFT_AGG_PAR_PAR_H */
