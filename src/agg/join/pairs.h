/*
 * agg/join/pairs.h - the expressions of a statement over the pairs of a join (agg/pipe.h): its Vars as the columns of the pairs (SiftAggExt.rcol, the columns of the fact table, of the
 * element of its unnest and the payload of its dimensions), each one the virtual attribute 1.. of its place there, which PostgreSQL's evaluator reads from the slot of the column.
 */
#ifndef SIFT_AGG_JOIN_PAIRS_H
#define SIFT_AGG_JOIN_PAIRS_H

#include "postgres.h"

#include "nodes/primnodes.h"

#include "agg/join/shape.h"
#include "agg/plan/int.h"
#include "core/compat.h"

static inline int
sift_agg_join_type_code(JoinType jt)
{
	switch (jt)
	{
		case JOIN_INNER: return 0;
		case JOIN_LEFT: return 1;
		case JOIN_FULL: return 2;
		case JOIN_RIGHT: return 3;
		case JOIN_SEMI: return 4;
		case JOIN_ANTI: return 5;
#if PG_VERSION_NUM >= 180000
		case JOIN_RIGHT_SEMI: return 6;
#endif
		case JOIN_RIGHT_ANTI: return 7;
		case JOIN_UNIQUE_OUTER: return 8;
		case JOIN_UNIQUE_INNER: return 9;
		default: return (int) jt;
	}
}

static inline bool
sift_agg_join_keeps_side(JoinType jt, bool outer)
{
	return outer ? jt == JOIN_LEFT || jt == JOIN_FULL || jt == JOIN_ANTI : jt == JOIN_RIGHT || jt == JOIN_FULL || jt == JOIN_RIGHT_ANTI;
}

static inline bool
sift_agg_join_hash_outer_first(const HashPath *h)
{
	const JoinType jt = h->jpath.jointype;

	return !sift_agg_join_keeps_side(jt, false) && !h->jpath.path.parallel_aware &&
		(sift_agg_join_keeps_side(jt, true) || h->jpath.outerjoinpath->startup_cost < h->jpath.innerjoinpath->total_cost);
}

static inline bool
sift_agg_join_merge_sorts_outer(const MergePath *m)
{
	return m->outersortkeys != NIL && sift_merge_outer_presorted(m) == 0;
}
typedef struct SiftAggGuardDim
{
	Relids		rels;
	SiftAggJoinMode mode;
	bool		has_on;
	int			nkeys;
	const Node *keys[SIFT_STAR_MAX_KEYS];
	uint32		null_safe;
} SiftAggGuardDim;
/* Helpers for path_always_read_first and dim_guard: whole-input unwrapping, nested CustomPath detection, whether a PathTarget or Path subtree may raise, whether root has post-join raising/limit, and whether a SubqueryScanPath is self-blocking */
extern Path *sift_agg_join_whole_input(Path *p);

#endif							/* SIFT_AGG_JOIN_PAIRS_H */
