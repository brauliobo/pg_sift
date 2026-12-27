#ifndef SIFT_RUNS_H
#define SIFT_RUNS_H
#include "core/host.h"
#include "core/sift.h"
#include "bm25/analyze/analyze.h"
#include "bm25/segment/segment.h"
#ifdef SIFT_TESTING
extern PGDLLIMPORT int sift_test_run_docs;
extern PGDLLIMPORT int sift_test_fanin;
extern PGDLLIMPORT int sift_test_segment_postings;
/* blocks of 64 kB the buffer's pool has (0 = 60000) */
extern PGDLLIMPORT int sift_test_pool_blocks;
extern PGDLLIMPORT int sift_test_range_bytes;
extern PGDLLIMPORT void (*sift_test_merge_term) (uint32 nterms, uint64 df);
#define TEST_MERGE_TERM(nterms, df)	do { if (sift_test_merge_term) sift_test_merge_term(nterms, df); } while (0)
extern void mem_sample(void);
#define TEST_KNOB(knob, normal)	((knob) > 0 ? (knob) : (normal))
#else
#define TEST_MERGE_TERM(nterms, df)	((void) 0)
#define TEST_KNOB(knob, normal)	(normal)
#endif
typedef struct SiftInvBuf SiftInvBuf;
typedef struct SiftRun SiftRun;
struct SiftRun
{
	SiftSpool  *spool;
	SiftSpoolArena *arena;
	SiftSpoolRef storage;
	Size		resident_limit;
	uint64		ndocs;
	uint64		maxdf;			/* postings of its largest term */
	uint64		maxblob;		/* bytes the largest term takes of a segment, at most */
	uint64		dict;			/* bytes the terms take of a segment's dictionary, at most */
	uint64		sum_dl;			/* of its docs */
	uint64		trailer;		/* where the term samples start after its end, 0 for a run without (see run_finish) */
	int			level;			/* merge passes the run has been through (spill cascade) */
	FileSet *fileset;		/* NULL for a temporary file, else the file sift_run_file(worker, id) of the set */
	int			worker;
	int			id;
	int			nfields;
	uint64		sum_fdl[FLEXIBLE_ARRAY_MEMBER];
};
extern SiftInvBuf *sift_inv_create(Size budget, MemoryContext mcxt, bool positions);
extern bool sift_inv_add(SiftInvBuf *buf, ItemPointer tid, SiftTermFreq *terms,
						 int nterms, uint32 dl);
extern bool sift_inv_full(const SiftInvBuf *buf);
extern bool sift_inv_empty(const SiftInvBuf *buf);
extern void sift_inv_write(SiftInvBuf *buf, SiftWriteTarget *wt, uint64 gen,
						   const SiftScoreRef *ref, SiftSegEntry *entry);
extern SiftRun *sift_inv_spill(SiftInvBuf *buf);
extern SiftRun *sift_run_from_segment(SiftSegment *seg, const SiftScoreRef *ref, MemoryContext mcxt);
extern void sift_runs_write(SiftRun **runs, int nruns, SiftWriteTarget *wt, uint64 gen,
							const SiftScoreRef *ref, SiftSegEntry *entry);
typedef struct RunHome
{
	FileSet *fileset;
	SiftSpoolArena *arena;
	int			worker;
	int			nfiles;			/* ids taken */
	Size		resident_budget;
	Size		resident_used;
	uint64		merge_done;
	uint64		merge_total;
	void		(*progress) (uint64 done, uint64 total);
} RunHome;
#define MAX_MERGE_FANIN	256
typedef struct SiftSegReadPlan
{
	uint64		edges[2 * MAX_MERGE_FANIN];
	int			nedges;
	int			depth;
	Size		inputs;
} SiftSegReadPlan;
typedef struct SiftTermCut
{
	int			len;
	char		term[SIFT_MAX_TERM_BYTES];
} SiftTermCut;
#define MAX_RANGES		64
typedef struct SiftRunPlan
{
	SiftTermCut *cuts;
	SiftSpoolRef starts;
#ifdef SIFT_TESTING
	uint64		samples;
	uint64		decodes;
	uint64		comparisons;
	uint64		trailer;
	uint64		reads;
	uint64		copied;
	Size		peak;
	int			disk;
	int			live;
#endif
} SiftRunPlan;
/*
 * bm25/merge/merge.h - which segments to merge: the tiered policy shared by the hosts ("Shared core").
 * How a merge is carried out (runs in PostgreSQL, a lockstep stream in SQLite) and how the result replaces its inputs in the
 * directory are the host's.
 */
#define SIFT_MERGE_FANIN		8		/* segments of a tier that trigger a merge (the default of a host that lets it be set) */
#define SIFT_MERGE_MAX_SEGMENTS	32		/* more directory entries than this trigger a merge of the smallest segments (2 * fanin from a fanin of 16 up) */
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
extern int	sift_merge_pick(Relation index, const SiftMergePolicy *policy, const SiftDirSnapshot *snap, bool force,
							SiftSegEntry *sel);
extern bool	sift_merge_same_tier(const SiftMergePolicy *policy, const SiftSegEntry *e, int n);
extern int	sift_merge_pick_dead(Relation index, const SiftMergePolicy *policy, const SiftDirSnapshot *snap, SiftSegEntry *sel);
#endif							/* SIFT_RUNS_H */
