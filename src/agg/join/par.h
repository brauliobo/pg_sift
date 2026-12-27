/*
 * agg/join/par.h - Parallel DSM coordination & shared read-only build buffer for
 * Parallel Custom Scan (Sift Hash Join).
 *
 * When a parallel-aware Sift Hash Join runs under Gather with N workers:
 * - Participants coordinate the build phase via a PostgreSQL Barrier (storage/barrier.h)
 *   and shared atomic error_flag, guarded by PG_TRY / PG_CATCH and a before_shmem_exit
 *   hook so builder errors, OOM, or query cancels detach cleanly and wake all peers immediately.
 * - First participant claims the build phase and writes serialized (key, minimal-tuple) records
 *   into DSM if the build side fits within the bounded per-worker budget (eliminating redundant
 *   build scans without duplicating N * work_mem across N workers).
 * - If the build side exceeds the bounded budget, each worker falls back cleanly to independent
 *   Grace hash joins bounded by work_mem / Max(nparticipants, 1).
 * - Worker execution statistics (probe_rows, spilled_bytes, peak_bytes) are aggregated in DSM
 *   for EXPLAIN ANALYZE on the leader.
 */
#ifndef SIFT_AGG_JOIN_PAR_H
#define SIFT_AGG_JOIN_PAR_H

#include "postgres.h"

#include "access/parallel.h"
#include "port/atomics.h"
#include "storage/barrier.h"

#include "agg/join/grace.h"

#define SIFT_JPAR_MAGIC		0x534A5032U
#define SIFT_JPAR_MAX_DSM	(8 * 1024 * 1024)

typedef enum SiftJoinParState
{
	SJPAR_SHARED_READY = 0,
	SJPAR_LOCAL_FALLBACK = 1,
	SJPAR_ABORTED = 2
} SiftJoinParState;

typedef struct SiftJoinParDsm
{
	uint32		magic;
	Barrier		build_barrier;
	pg_atomic_uint32 build_claimed;
	pg_atomic_uint32 shared_ready;
	pg_atomic_uint32 error_flag;
	pg_atomic_uint64 build_rows;
	pg_atomic_uint64 probe_rows;
	pg_atomic_uint64 spilled_bytes;
	pg_atomic_uint64 peak_bytes;
	pg_atomic_uint32 partitions;
	pg_atomic_uint32 participants;
	pg_atomic_uint32 workers;
	uint32		nparticipants;
	uint64		buf_cap;
	uint64		buf_used;
	uint64		rec_count;
	/* followed by MAXALIGN'd payload bytes of serialized build records */
} SiftJoinParDsm;

typedef void (*SiftJparBuildFn) (void *arg, bool to_dsm, bool *dsm_ok);

#endif							/* SIFT_AGG_JOIN_PAR_H */
