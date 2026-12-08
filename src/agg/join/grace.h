/*
 * agg/join/grace.h - the partitioned (Grace) hash join of Sift Aggregate: an inner, left, semi or anti equi-join whose build side does not fit in half of the hash memory (work_mem * hash_mem_multiplier) is not refused back to
 * PostgreSQL's row-at-a-time join but split into radix partitions (16..256, agg/spill.h) that go through BufFile temporary files and are joined one at a time within the budget.
 *
 * The build side is read into a hash table of exact key bytes while it is under budget (half of the hash memory: the other half is the probe side's and the output's). At the first overflow the rows of every
 * partition but one go to their files and the table keeps that partition (the hybrid hash join: the probe rows of the resident partition are joined as they arrive, the others are written to the probe
 * files of their partitions); a second overflow sends the resident partition away too. sift_gjoin_next then joins each pair of files: the build file is loaded into the table when it fits; when it does not,
 * both files are split again by a different hash (up to SIFT_GJOIN_MAX_LEVEL levels); a partition that still does not fit (more rows with one key than the budget holds) is joined in chunks of the build
 * file, one scan of the probe file for each chunk, with a bit for each probe row telling whether it has matched (the bits are in a temporary file, a window of them in memory). The rows are the same as PostgreSQL's hash join whatever the budget; their order is not.
 *
 * A key is the bytes the caller makes of the join columns (equal bytes, equal keys); a NULL key never matches: the build row is dropped, an inner or semi probe row is dropped, a left or anti probe row is
 * emitted with no match (NOT EXISTS, not NOT IN). The join takes equi conditions only: a residual qual of the join is the caller's to apply to the pairs (a left join with one is PostgreSQL's).
 */
#ifndef SIFT_AGG_JOIN_GRACE_H
#define SIFT_AGG_JOIN_GRACE_H

#include "core/host.h"

#define SIFT_GJOIN_MAX_LEVEL	4

typedef enum SiftJoinType
{
	SGJ_INNER,
	SGJ_LEFT,
	SGJ_SEMI,
	SGJ_ANTI,
	SGJ_RIGHT,
	SGJ_FULL
} SiftJoinType;

typedef struct SiftGraceStats
{
	uint64		build_rows;
	uint64		probe_rows;
	uint64		spilled_bytes;	/* written to temporary files, both sides */
	uint32		partitions;		/* of the first split */
	uint32		max_level;		/* 0: no spill, 1: one split, more: a partition split again */
	uint32		chunk_passes;	/* scans of a probe file for a chunk of an unsplittable partition */
	uint64		peak_bytes;
} SiftGraceStats;

typedef struct SiftGraceJoin SiftGraceJoin;

/*
 * build is NULL for the probe row of a left/full join that matched nothing, and for anti/semi rows;
 * probe is NULL for the build row of a right/full join that matched nothing.
 */
typedef struct SiftJoinPair
{
	const uint8 *probe;
	uint32		plen;
	const uint8 *build;
	uint32		blen;
} SiftJoinPair;

/* Optional residual join-qual predicate evaluated on key-matched candidate pairs before recording a match */
typedef bool (*SiftJoinMatchFn) (void *ctx, const SiftJoinPair *pair);

/* The build side takes half of hash_mem_bytes. est_build_bytes is zero when unknown. */
extern SiftGraceJoin *sift_gjoin_create(MemoryContext cx, SiftJoinType type, uint64 hash_mem_bytes, uint64 est_build_bytes);
extern void sift_gjoin_set_filter(SiftGraceJoin *j, SiftJoinMatchFn fn, void *ctx);
extern void sift_gjoin_build(SiftGraceJoin *j, const void *key, uint32 klen, bool key_null, const void *payload, uint32 plen);
/* Every build row is in: the probe rows may come */
extern void sift_gjoin_build_done(SiftGraceJoin *j);
extern void sift_gjoin_probe(SiftGraceJoin *j, const void *key, uint32 klen, bool key_null, const void *payload, uint32 plen);
/* Exhaust each probe before giving the next. A pair is valid until the next call. */
extern bool sift_gjoin_probe_next(SiftGraceJoin *j, SiftJoinPair *pair);
extern bool sift_gjoin_next(SiftGraceJoin *j, SiftJoinPair *pair);
extern const SiftGraceStats *sift_gjoin_stats(const SiftGraceJoin *j);
extern void sift_gjoin_free(SiftGraceJoin *j);

#endif							/* SIFT_AGG_JOIN_GRACE_H */
