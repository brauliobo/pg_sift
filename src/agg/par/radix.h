/*
 * agg/par/radix.h - the parallel aggregation of the 2048-row engine in two phases, with no leader that merges: GROUP BY and
 * count(DISTINCT) scale with the workers because the merge is as parallel as the scan.
 *
 * Phase 1 (scan): every participant (the leader is 0, worker w is w + 1) claims morsels of granules, aggregates into a small local
 * table (SiftParCoord.local_cap slots) that stays in its cache, and when it is full scatters its groups, by the radix bits of the hash
 * kept in each slot, into the SIFT_RADIX_PARTS partitions: a record per group (its state) and a record per distinct value of a
 * count(DISTINCT), the pair partitioned with its group, so that one partition holds everything of the groups it owns. A partition
 * is a list of 64 KB chunks of the shared segment; a participant stages 8 KB per partition (64 partitions of it are 512 KB) and appends a block to the chunk list,
 * reserving room with compare-and-exchange in the head chunk. When that chunk cannot take a block, the participant publishes a new
 * head and links it to the previous one. Once the pool runs out, each participant appends overflow blocks of a partition sequentially
 * to a per-(worker, partition) file. After the scan barrier each participant
 * merges the records of its chunks and of its spill files into a table of its own (no other participant holds a key of it, so there
 * is no lock) and emits the finished groups. A worker emits into a queue to the leader, which drains the queues after its own
 * partitions.
 *
 * A participant that attaches after the barrier has passed has nothing to scan: the work it would claim is gone and every record
 * is written. The record layout is private to this file.
 */
#ifndef SIFT_AGG_PAR_RADIX_H
#define SIFT_AGG_PAR_RADIX_H

#include "access/parallel.h"
#include "agg/ht/dist.h"
#include "agg/ht/rec.h"
#include "core/par/morsel.h"
#include "agg/ht/ht.h"
#include "port/atomics.h"
#include "storage/barrier.h"
#include "storage/buffile.h"
#include "storage/dsm.h"
#include "storage/shm_mq.h"
#include "storage/shm_toc.h"
#include "storage/sharedfileset.h"
#include "storage/spin.h"

#define SIFT_MIN_RADIX_PARTS	4
#define SIFT_MAX_RADIX_PARTS	256
#define SIFT_RADIX_MAX_WORKERS	256
#define SIFT_RADIX_CHUNK_SIZE	(64 * 1024)
#define SIFT_RADIX_NO_CHUNK		UINT32_MAX
/* Hard cap on the upfront DSM chunk pool: /dev/shm is finite and shared across backends; excess blocks spill to single per-worker BufFile */
#define SIFT_RADIX_DSM_POOL_MAX_BYTES	((Size) 64 << 20)
#define SIFT_RADIX_DSM_POOL_MAX_CHUNKS	((uint32) (SIFT_RADIX_DSM_POOL_MAX_BYTES / SIFT_RADIX_CHUNK_SIZE))
/* a participant stages up to this much per partition before it appends a block to the partition (dynamically scaled down for 256 buckets / tight work_mem) */
#define SIFT_RADIX_STAGE		8192
#define SIFT_RADIX_STAGE_MIN	512
#define SIFT_RADIX_MQ_SIZE		(64 * 1024)
/* the queue of a worker when there are this many workers: the leader reads them in turn, and a full queue stalls its worker */
#define SIFT_RADIX_MQ_WIDE_WORKERS	8
#define SIFT_RADIX_MQ_WIDE_SIZE	(256 * 1024)
/* a participant takes this many chunks of the pool at a time when the pool is at least this many times its participants, and one otherwise */
#define SIFT_RADIX_CHUNK_BATCH	4
#define SIFT_RADIX_BATCH_POOL	32
/* the local table is also emptied when its count(DISTINCT) sets hold this many values */
#define SIFT_PAR_LOCAL_DIST_MAX	65536
/* A partition head packs the current chunk index and its reserved bytes. Chunks link to older heads. */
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
	/* the records follow */
} pg_attribute_aligned(PG_CACHE_LINE_SIZE) SiftRadixChunk;

#define SIFT_RADIX_PAYLOAD		(SIFT_RADIX_CHUNK_SIZE - sizeof(SiftRadixChunk))

StaticAssertDecl(sizeof(SiftRadixPart) == PG_CACHE_LINE_SIZE, "a radix partition is one cache line");
StaticAssertDecl(sizeof(SiftRadixChunk) == PG_CACHE_LINE_SIZE, "the header of a radix chunk is one cache line");

typedef struct SiftRadixSpillDir
{
	int32		fn;				/* -1 when this participant wrote no spill file */
	uint32		pad;
	int64		off;
} SiftRadixSpillDir;

/* The hot words of the coordinator are each on a cache line */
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

/*
 * Initializes the coordinator in the shared memory of seg, at raw (sift_par_coord_size() bytes, any alignment), and returns it: the
 * coordinator is on the first cache line boundary of raw, and it is the one the workers are given. The leader is the receiver of
 * the queues. local_cap: the slots of a local table.
 */
extern SiftParCoord *sift_par_coord_init(void *raw, dsm_segment *seg, uint32 max_chunks, int n_workers, uint32 total_granules,
										 uint32 local_cap);
extern SiftParCoord *sift_par_coord_init_custom(void *raw, dsm_segment *seg, uint32 n_parts_radix, uint32 max_chunks, int n_workers, uint32 local_cap);
/* The coordinator as it was after the init, for a rescan: the partitions and the pool empty, the barrier fresh, the files of the scan before it gone */
extern void sift_par_coord_reset(SiftParCoord *c);
/* A worker joins: the file set of the spills and the queue to the leader */
extern shm_mq_handle *sift_par_worker_attach(SiftParCoord *c, dsm_segment *seg);
/* The leader's handles of the queues of the workers launched, once they are */
extern shm_mq_handle **sift_par_leader_queues(SiftParCoord *c, dsm_segment *seg, ParallelContext *pcxt);

/* The participant id: the leader 0, worker w w + 1 */

/* The local table of a participant in Phase 1 */
typedef struct SiftRadixLocal SiftRadixLocal;

extern void sift_radix_put(SiftRadixLocal *l, uint64 hash, const void *rec, uint32 len);

typedef struct SiftRadixSpillReader SiftRadixSpillReader;

/* Calls fn for each block of whole records of the partition (the chunks, then the files of the participants, each deleted once read unless keep, for a partition scanned more than once): the records of a
 * block are at its offsets of their lengths */
typedef void (*SiftRadixBlockFn) (void *arg, const uint8 *block, uint32 len);

/* The output of a participant: a record at a time, to the consumer (the leader) or to its queue (a worker) */
typedef void (*SiftRadixConsume) (void *arg, const void *rec, uint32 len);
typedef struct SiftRadixSink SiftRadixSink;

extern SiftRadixSink *sift_radix_sink_new(shm_mq_handle *mqh, SiftRadixConsume consume, void *arg);
extern void sift_radix_sink_put(SiftRadixSink *s, const void *rec, uint32 len);
extern void sift_radix_sink_finish(SiftRadixSink *s);
/* The leader: reads the queues to their ends, a record at a time to consume. It takes what each has in turn and sleeps only when none has: a slow worker does not hold the others */
extern void sift_radix_drain(shm_mq_handle **mqh, int n, SiftRadixConsume consume, void *arg);

#endif							/* SIFT_AGG_PAR_RADIX_H */
