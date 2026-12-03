/*
 * agg/join/par.h - Parallel DSM coordination & shared read-only build buffer for
 * Parallel Custom Scan (Sift Hash Join).
 *
 * When a parallel-aware Sift Hash Join runs under Gather with N workers:
 * - First participant claims the build phase and writes serialized (key, minimal-tuple) records
 *   into DSM if the build side fits within the DSM buffer cap (shared read-only across all workers,
 *   eliminating redundant build scans!).
 * - If the build side exceeds the DSM buffer cap, workers fall back cleanly to independent
 *   Grace hash joins over their parallel-divided partial outer probe stream (zero deadlocks,
 *   zero work_mem blowup).
 * - Worker execution statistics (probe_rows, spilled_bytes, peak_bytes) are aggregated in DSM
 *   for EXPLAIN ANALYZE on the leader.
 */
#ifndef SIFT_AGG_JOIN_PAR_H
#define SIFT_AGG_JOIN_PAR_H

#include "postgres.h"

#include "access/parallel.h"
#include "port/atomics.h"
#include "storage/condition_variable.h"

#include "agg/join/grace.h"

#define SIFT_JPAR_MAGIC		0x534A5031U
#define SIFT_JPAR_MAX_DSM	(8 * 1024 * 1024)

typedef enum SiftJoinParState
{
	SJPAR_UNCLAIMED = 0,
	SJPAR_BUILDING = 1,
	SJPAR_SHARED_READY = 2,
	SJPAR_LOCAL_FALLBACK = 3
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
	pg_atomic_uint32 state;
	ConditionVariable cv;
	pg_atomic_uint64 build_rows;
	pg_atomic_uint64 probe_rows;
	pg_atomic_uint64 spilled_bytes;
	pg_atomic_uint64 peak_bytes;
	pg_atomic_uint32 partitions;
	pg_atomic_uint32 participants;
	uint64		buf_cap;
	uint64		buf_used;
	uint64		rec_count;
	/* followed by MAXALIGN'd payload bytes of serialized build records */
} SiftJoinParDsm;

extern Size sift_jpar_dsm_estimate(uint64 est_build_bytes);
extern void sift_jpar_dsm_init(void *coordinate, uint64 est_build_bytes);
extern void sift_jpar_dsm_reinit(void *coordinate);
extern bool sift_jpar_try_claim_build(SiftJoinParDsm *dsm);
extern SiftJoinParState sift_jpar_wait_build(SiftJoinParDsm *dsm);
extern bool sift_jpar_buf_append(SiftJoinParDsm *dsm, const void *key, uint32 klen, bool key_null,
								 const void *payload, uint32 plen);
extern void sift_jpar_publish(SiftJoinParDsm *dsm, bool shared_ok);
extern void sift_jpar_replay_into(const SiftJoinParDsm *dsm, SiftGraceJoin *gj);
extern void sift_jpar_record_stats(SiftJoinParDsm *dsm, const SiftGraceStats *st, bool is_builder);
extern void sift_jpar_read_stats(const SiftJoinParDsm *dsm, SiftGraceStats *out);

#endif							/* SIFT_AGG_JOIN_JOIN_PAR_H */
