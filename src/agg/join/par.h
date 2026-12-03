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

typedef struct SiftJoinParRec
{
	uint32		klen;
	uint32		plen;
	uint8		key_null;
	uint8		pad[3];
} SiftJoinParRec;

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

extern Size sift_jpar_dsm_estimate(uint64 est_build_bytes, int nworkers);
extern void sift_jpar_dsm_init(void *coordinate, uint64 est_build_bytes, int nworkers);
extern void sift_jpar_dsm_reinit(void *coordinate);
extern uint64 sift_jpar_worker_work_mem(const SiftJoinParDsm *dsm);
extern int	sift_jpar_attach(SiftJoinParDsm *dsm, bool *attached);
extern void sift_jpar_detach(SiftJoinParDsm *dsm, bool *attached);
extern void sift_jpar_guard_push(SiftJoinParDsm *dsm, bool *attached, bool is_builder);
extern void sift_jpar_guard_pop(void);
extern bool sift_jpar_try_claim_build(SiftJoinParDsm *dsm);
extern void sift_jpar_mark_error(SiftJoinParDsm *dsm);
extern bool sift_jpar_has_error(const SiftJoinParDsm *dsm);
extern bool sift_jpar_buf_append(SiftJoinParDsm *dsm, const void *key, uint32 klen, bool key_null,
								 const void *payload, uint32 plen);
extern void sift_jpar_publish(SiftJoinParDsm *dsm, bool shared_ok);
extern SiftJoinParState sift_jpar_arrive_and_wait(SiftJoinParDsm *dsm, int phase);
typedef void (*SiftJparBuildFn) (void *arg, bool to_dsm, bool *dsm_ok);
extern void sift_jpar_run_build(SiftJoinParDsm *dsm, SiftGraceJoin *gj, MemoryContext cx,
								SiftJparBuildFn build_fn, void *arg, bool *is_builder);
extern void sift_jpar_replay_into(const SiftJoinParDsm *dsm, SiftGraceJoin *gj);
extern void sift_jpar_record_stats(SiftJoinParDsm *dsm, const SiftGraceStats *st, bool is_builder);
extern void sift_jpar_read_stats(const SiftJoinParDsm *dsm, SiftGraceStats *out);
extern SiftJoinParDsm *sift_jpar_worker_attach(void *coordinate);
extern void sift_jpar_finish_stats(const SiftJoinParDsm *dsm, SiftGraceStats *out);

#endif							/* SIFT_AGG_JOIN_PAR_H */
