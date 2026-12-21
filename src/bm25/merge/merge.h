/*
 * bm25/merge/merge.h - which segments to merge: the tiered policy shared by the hosts ("Shared core").
 * How a merge is carried out (runs in PostgreSQL, a lockstep stream in SQLite) and how the result replaces its inputs in the
 * directory are the host's.
 */
#ifndef SIFT_MERGE_H
#define SIFT_MERGE_H

#include "bm25/segment/segment.h"

#ifdef SIFT_TESTING
typedef struct SiftMergeWork
{
	int64		loads, visits, orderings, comparisons, additions, removals, rechecks, publications, recycles, max_inputs, workspace;
} SiftMergeWork;
extern SiftMergeWork sift_merge_work;
#define MERGE_WORK(expr) (sift_merge_work.expr)
#else
#define MERGE_WORK(expr) ((void) 0)
#endif

#define SIFT_MERGE_FANIN		8		/* segments of a tier that trigger a merge (the default of a host that lets it be set) */
#define SIFT_MERGE_MAX_SEGMENTS	32		/* more directory entries than this trigger a merge of the smallest segments (2 * fanin from a fanin of 16 up) */
#define SIFT_MERGE_MIN_FANIN	2		/* the range of merge_fanin of the PostgreSQL host */
#define SIFT_MERGE_MAX_FANIN	32
/* STOR[STOR-BM25-10]: dead-seg rewrite threshold 50%->25% + drop dead wbuf docs on promote (step.c:473) */
#define SIFT_MERGE_DEAD_PCT		25		/* percent of dead documents from which a lone segment is rewritten */

/* Directory entries from which the policy merges the smallest segments: never fewer than the tiers it waits for need (2 * fanin) */
#define SIFT_MERGE_ENTRIES(fanin)	Max(SIFT_MERGE_MAX_SEGMENTS, 2 * (fanin))

typedef struct SiftMergeQueue
{
	const SiftSegEntry **order;
	int			n;
	int			eligible;
	int			irreducible;
	int			count;
	int			first;
	uint64		cap;
} SiftMergeQueue;

extern void sift_merge_exclude(SiftMergeQueue *q, int i);
extern void sift_merge_replace(SiftMergeQueue *q, SiftDirSnapshot *snap, int n, const SiftSegEntry *out);

typedef struct SiftMergePolicy
{
	uint64		tier_base;		/* bytes: segments below tier_base * fanin are tier 0, then every fanin-fold of size is a tier */
	int			fanin;
	bool		(*mostly_dead) (Relation index, const SiftSegEntry *e);	/* NULL: the BM25 segment reader's test */
	int			dead_pct;		/* a lone segment with this percent or more of its documents dead is rewritten (1 to 100; 0 = SIFT_MERGE_DEAD_PCT) */
	uint64		max_merge_bytes;	/* 0 for an uncapped host */
	bool		subtier_ratio;	/* keep tier-0 merges within one fanin-fold ratio in bytes and docs */
	SiftMergeQueue *queue;		/* retained by a caller that applies the published replacements */
} SiftMergePolicy;

/*
 * The immutable segments of snap to merge now, in sel (room for snap->nsegs entries), and their number: fanin or more of one tier
 * (at most 2 * fanin of it), else the smallest fanin when the directory has more than SIFT_MERGE_ENTRIES(fanin) entries, else a
 * lone segment that is dead_pct percent or more dead. force: all of them, a lone one only if some of its documents are dead (the rewrite
 * drops them and their terms). 0 when there is nothing to merge.
 */
extern int	sift_merge_pick(Relation index, const SiftMergePolicy *policy, const SiftDirSnapshot *snap, bool force,
							SiftSegEntry *sel);

/* Are the n segments e[0..n) of one tier */
extern int	sift_merge_tier(uint64 bytes, uint64 floor_bytes, int fanin);
extern bool	sift_merge_same_tier(const SiftMergePolicy *policy, const SiftSegEntry *e, int n);

/* qsort order of segment entries: smallest first */
extern int	sift_seg_bytes_cmp(const void *a, const void *b);

/* Only the last of those: the first segment (smallest first) of which dead_pct percent or more of the documents are dead, else 0. */
extern int	sift_merge_pick_dead(Relation index, const SiftMergePolicy *policy, const SiftDirSnapshot *snap, SiftSegEntry *sel);

/* Immutable segments in snap that cannot pair with any other immutable segment within max_merge_bytes (0 when uncapped). */
extern int	sift_merge_irreducible(const SiftDirSnapshot *snap, uint64 max_merge_bytes);

#endif							/* SIFT_MERGE_H */
