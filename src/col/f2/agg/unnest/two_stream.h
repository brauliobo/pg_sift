#ifndef SIFT_F2_AGG_UNNEST_TWO_STREAM_H
#define SIFT_F2_AGG_UNNEST_TWO_STREAM_H

#include "agg/exec/int.h"
#include "agg/filter/eval.h"
#include "agg/two/fold.h"
#include "agg/two/hash.h"

#define STREAM_MAX_AGGS 8

typedef struct StreamOutput
{
	int slot;
	const Const *constant;
} StreamOutput;

typedef struct StreamArm
{
	SiftAggState *state;
	List *sub_tlist;
	StreamOutput *out;
	int key[SIFT_AGG_MAX_KEYS];
	int id;
	uint32 notnull;
	uint32 key_mask;
	int dim[SIFT_STAR_MAX_DIMS];
	int pay[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_PAY];
} StreamArm;

typedef struct StreamPlan
{
	const SiftAggSpec *outer;
	StreamArm *arm;
	StreamArm *base;
	int narms;
	int nout;
	bool residual;
	int nroots;
	int nchildren;
	int8 rollup_parent[32];
	uint8 roots[32];
	uint8 children[32];
	List *resid;
	SiftClause filter[STREAM_MAX_AGGS];
} StreamPlan;

struct SiftAggPipe;

extern bool sift_two_stream_date_key(const SiftAggExt *x, const Node *n, const struct SiftAggPipe *dims);
extern bool sift_two_stream_arm(StreamArm *arm, PlanState *node, int id_attno, int nout);
extern bool sift_two_stream_match(StreamPlan *plan);
extern bool sift_two_stream_specs(const SiftAggSpec *const *specs, int n);
extern bool sift_two_stream_bind(StreamPlan *plan);

/* the arm a stream reads its rows and lookups through: the one with the most dimensions, then keys */
static inline int
sift_two_stream_rank(const SiftAggSpec *spec)
{
	return spec->ext->ndims * (SIFT_AGG_MAX_KEYS + 1) + spec->nkeys;
}

static inline void
sift_two_stream_ht_reset(uint32 *ht, uint32 ht_mask, uint32 *count, bool *ht_dirty)
{
	*count = 0;
	if (*ht_dirty)
	{
		memset(ht, 0, (Size) (ht_mask + 1) * sizeof(uint32));
		*ht_dirty = false;
	}
}

static inline void
sift_two_stream_ht_put(uint32 *ht, uint32 ht_mask, uint64 hash, uint32 idx)
{
	uint32		s = (uint32) hash & ht_mask;

	while (ht[s] != 0)
		s = (s + 1) & ht_mask;
	ht[s] = idx + 1;
}

static inline bool
sift_two_stream_words_eq(const int64 *a, const int64 *b, uint32 compare)
{
	for (uint32 m = compare; m != 0; m &= m - 1)
	{
		const int	k = __builtin_ctz(m);

		if (a[k] != b[k])
			return false;
	}
	return true;
}

extern void sift_two_stream_build_rollup_dag(StreamPlan *plan);
#endif
