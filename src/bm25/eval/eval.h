/*
 * bm25/eval/eval.h - query engine: bind a query to an index snapshot, then
 * iterate matches in heap order, rank top-k, or count.
 *
 * Independent of the planner: used by amgetbitmap, Sift BM25 Search, Sift BM25 Count,
 * selectivity estimation and sift.verify. Statistics (N, avgdl, df, idf)
 * are frozen at bind time, so rescans of the same plan are consistent.
 * Every object lives in the context passed to sift_state_open().
 *
 * Index semantics are relaxed (bm25/query/query.h): a positive phrase is the AND
 * of its terms (narrowed by the stored positions where the segment has them),
 * a phrase under NOT excludes nothing, and the page match says whether the
 * candidates need the recheck.
 */
#ifndef SIFT_BM25_EVAL_H
#define SIFT_BM25_EVAL_H

#include "bm25/attr.h"
#include "core/filter.h"
#include "core/tidbridge.h"
#include "bm25/parallel.h"
#include "bm25/query/query.h"
#include "core/visibility/visibility.h"

typedef struct SiftDirSnapshot SiftDirSnapshot;

/* Opened index: directory snapshot, analyzer, options, lazily opened segments */
typedef struct SiftIndexState
{
	Relation	index;
	SiftDirSnapshot *dir;
	SiftAnalyzer *analyzer;
	int			nfields;
	MemoryContext mcxt;
	void	   *priv;			/* eval-private: opened segments */
} SiftIndexState;

/*
 * Reads the directory (the caller's snapshot keeps the segments alive, store
 * P4). ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE when the analyzer options
 * changed since the build.
 */
extern SiftIndexState *sift_state_open(Relation index, MemoryContext mcxt);
/* The same for queries that are analyzed already (a term of its own): no analyzer is made, and a query text cannot be analyzed with it */
extern void sift_state_close(SiftIndexState *st);	/* releases buffers only */

/* The same on a directory snapshot read elsewhere: the participants of a parallel scan share one */
extern SiftIndexState *sift_state_open_dir(Relation index, MemoryContext mcxt, const SiftDirSnapshot *dir);

/* Parse + analyze q with the index analyzer; allocates in CurrentMemoryContext */
extern SiftQuery *sift_state_query(SiftIndexState *st, const char *q, int len);

/*
 * The query of one index qual: a query text, or (any) the OR of the texts of an array (body @@> ANY (array)), which analyzes
 * to the tree of "q1 OR q2 OR ..." with each element a whole query. texts are not copied.
 */
typedef struct SiftQuerySrc
{
	text	  **texts;
	int			ntexts;
	bool		any;
} SiftQuerySrc;

extern SiftQuery *sift_state_query_any(SiftIndexState *st, text *const *texts, int n);

#define SIFT_BIND_SCORE		0x01	/* weigh the leaves for the ranker (idf from all segments) */
#define SIFT_BIND_CAPPED	0x02	/* stop expanding at the limit instead of raising (estimates) */
#define SIFT_BIND_NO_READS	0x04	/* the walk of the write buffers is no read of a search: it is not noted for their promotion (the lookup of a key of a UNIQUE index) */
#define SIFT_PLAN_MAX_EXPANSIONS 32768

typedef struct SiftPlan SiftPlan;

/*
 * ANDs all queries (several @@> quals on one index) and resolves terms per
 * segment. The queries must outlive the plan. Wildcard, prefix, regex and
 * fuzzy leaves expand to the union of the segments' dictionary terms; above
 * sift.max_expansions a leaf is wide (one term, see bm25/prefix.h).
 */
extern SiftPlan *sift_plan_bind(SiftIndexState *st, SiftQuery **queries, int nqueries, int flags);
/* Bind with candidate TIDs in place before accumulating write buffer matches. */
extern SiftPlan *sift_plan_bind_bridge(SiftIndexState *st, SiftQuery **queries, int nqueries, int flags, const SiftTidBridge *bridge);

/*
 * A ranked plan reads a wide leaf as the few terms with the largest bounds until a search finds that the others could change a result
 * (sift_plan_tail_settled, with the K-th score of a search of those terms); sift_plan_widen then reads the terms that could (bm25/tail.c), all of them
 * for a theta of -infinity, which the unranked iteration and the counts need from the start (they widen the plan themselves).
 */
extern void sift_plan_widen(SiftPlan *plan, float4 theta);
extern bool sift_plan_tail_settled(const SiftPlan *plan, float4 theta);
/* The terms the plan leaves out reach the bound of those it reads: no search of them can settle it, so it is widened at once (bm25/tail.c) */
extern bool sift_plan_tail_doomed(const SiftPlan *plan);
/* A leaf weighed from the memo (bm25/wmemo.c) is widened to the K-th score the memo has for k hits, or gets its top terms; and a search remembers its K-th score */
extern bool sift_plan_warm_begin(SiftPlan *plan, int64 k);
extern void sift_plan_remember_theta(const SiftPlan *plan, int64 k, float4 theta);

/*
 * Restricts the ranked search to the tuples the filter keeps, a superset of those that pass the
 * caller's own quals: superblocks, blocks and documents it drops are never bounded, scored or
 * verified. Call before sift_rank_begin; the filter must outlive the ranker. Iteration and counts
 * ignore it.
 */
extern void sift_plan_set_filter(SiftPlan *plan, const SiftFilter *filter);

/*
 * The same for the TIDs a structured scan kept (core/tidbridge.h), a finalized bridge that must outlive the ranker. Only its superblocks are units; a segment
 * superblock whose docmap pages the bridge has none of is not read, and the offsets of a block are cut to the bridge's before the documents are scored. The match
 * iterator also restricts matches to the bridge. A lossy page keeps every offset of the page: the caller's own verification stays the judge of a tuple.
 */
extern void sift_plan_set_tidbridge(SiftPlan *plan, const SiftTidBridge *bridge);
/* Reads the term blobs of the plan's leaves in all its segments as one batch of reads, before the searches open them */
extern void sift_plan_prefetch_blobs(const SiftPlan *plan);
/* Tests of INCLUDE columns the ranker applies to the docs of a block; they must outlive the plan */
extern void sift_plan_set_attrs(SiftPlan *plan, const SiftAttrTest *tests, int n);

/* The documents the bound query is expected to match (the estimate of sift_eval_estimate_src, from the bound dictionaries) */
extern double sift_plan_docs(const SiftPlan *plan);

/* The version of the directory the plan read (sift_vis_begin) */
extern uint32 sift_plan_dir_version(const SiftPlan *plan);

/*
 * Parallel scoring. Scores depend on the directory and on the write
 * buffers, which move under concurrent writers, so one participant binds,
 * exports what the others cannot recompute (the directory snapshot, the
 * write buffers' statistics and matches) and everyone, the exporter
 * included, binds from that. The export is palloc'd in the current context.
 */
extern void *sift_plan_export(const SiftPlan *plan, Size *len);
extern const SiftDirSnapshot *sift_shared_dir(const void *shared);
extern void *sift_dir_export(const SiftDirSnapshot *dir, Size *len);
extern void *sift_index_dir_export(Relation index, Size *len);
extern SiftIndexState *sift_state_open_shared(Relation index, MemoryContext mcxt, const void *shared);
extern SiftPlan *sift_plan_bind_shared(SiftIndexState *st, SiftQuery **queries, int nqueries, int flags,
									   const void *shared);

/* Statistics after bind and iteration, for EXPLAIN */
typedef struct SiftPlanStats
{
	double		ndocs;
	double		avgdl;
	int			nsegments;
	int			nwbuf;
	int64		sb_scanned;
	int64		blocks_scored;
	int64		blocks_skipped;
	int64		candidates;
	int64		verified;
	int64		searches;		/* searches of the ranker (a drained one repeats them with more hits) */
	float4		theta;
} SiftPlanStats;

extern const SiftPlanStats *sift_plan_stats(const SiftPlan *plan);

/* Does the text of one document match every query of the plan, and what does it score (a plan bound with SIFT_BIND_SCORE), by the text alone: the tuple of an EvalPlanQual recheck */
extern bool sift_plan_eval_doc(SiftPlan *plan, text *doc, float4 *score);

/* Phrase recheck of a heap-order candidate's text; needed when the plan has a phrase */
extern bool sift_plan_recheck(SiftPlan *plan, text *doc);
extern bool sift_plan_recheck_needed(const SiftPlan *plan);
extern bool sift_plan_recheck_possible(const SiftPlan *plan);

/*
 * Unordered matches in heap order, one page per call: offmask holds matched
 * live offsets (bit off-1); recheck when some of them need the text (a phrase
 * the stored positions do not decide: segments without them, write buffer matches,
 * a negated phrase), all but those in sure, which the index decides alone. Pages of different segments sharing a block are
 * merged (disjoint by invariant I1). Holds no buffer between calls.
 */
typedef struct SiftPageMatch
{
	BlockNumber blk;
	uint64		offmask[SIFT_OFFMASK_WORDS];
	uint64		sure[SIFT_OFFMASK_WORDS];	/* subset of offmask, only with recheck */
	uint64		attr_sure[SIFT_OFFMASK_WORDS];
	bool		recheck;
} SiftPageMatch;

static inline bool
sift_page_sure(const SiftPageMatch *pm, int off)
{
	return pm->sure[(off - 1) / 64] >> ((off - 1) % 64) & 1;
}

typedef struct SiftMatchIter SiftMatchIter;

/*
 * A parallel scan visits the superblock ranges [lo, hi) that next hands out,
 * ascending, instead of all of them (next returns false when none is left).
 */
typedef bool (*SiftNextRangeFn) (void *arg, uint32 *lo, uint32 *hi);

extern SiftMatchIter *sift_iter_begin(SiftPlan *plan);
extern void sift_iter_ranges(SiftMatchIter *it, SiftNextRangeFn next, void *arg);
extern bool sift_iter_next(SiftMatchIter *it, SiftPageMatch *out);
extern void sift_iter_end(SiftMatchIter *it);

/*
 * Ranked top-k with verified threshold (plan bound with SIFT_BIND_SCORE).
 * verify is called for every candidate that would enter the top-k, without
 * any buffer lock held: it returns whether the tuple is visible and passes
 * the caller's residual quals, and with want_doc (the plan has a phrase) also
 * the indexed text in *doc, on which the ranker runs the phrase recheck and
 * the exact scoring. *tid goes in as the index entry and comes out as the
 * visible tuple's ctid (they differ along a HOT chain): ties break on that
 * ctid, the one the user sees. k <= 0 means unbounded. sift_rank_next returns
 * the index entries in descending score, ties by ascending ctid, and continues
 * past k by searching again with a larger k; scores stay those of the bind.
 */
typedef bool (*SiftVerifyFn) (void *arg, ItemPointer tid, bool want_doc, text **doc);

typedef struct SiftRanker SiftRanker;

#ifdef SIFT_TESTING
/* the walk of a ranker forced (SiftRankMode), -1: chosen by the query: the three agree on every result */
extern PGDLLIMPORT int sift_test_rank_mode;
extern PGDLLIMPORT bool sift_test_block_tf_check;

/* What the ranker did instead of the default walk (sift._test_read_stats) */
typedef struct SiftRankStats
{
	uint64		inverted_segs;	/* segments whose units are the superblocks of a bridge */
	uint64		bridge_docmap_skips;	/* superblocks whose docmap was not read for want of a page of the bridge */
	uint64		tail_settled;	/* searches of deferred wide leaves whose top terms decided every result */
	uint64		tail_widened;	/* ... and those that went again on the terms that could change one */
	uint64		tail_direct;	/* segments of a leaf that went again on those terms as they are */
	uint64		tail_unioned;	/* ... and on the one union of them */
	uint64		tail_trimmed;	/* ... of which left terms out */
	uint64		zone_drops;
	uint64		floor_searches;	/* first searches that started above the k-th score the scans of the other partitions raised */
	uint64		bmw_window_skips;	/* 8-group windows skipped by window max_score_bound */
	uint64		bmw_unit_skips;		/* units skipped by scoring-block bounds before root-child payload decode */
	uint64		bmw_kid_skips;		/* OR-root children skipped before payload decode */
} SiftRankStats;
extern SiftRankStats sift_rank_stats;
#endif

extern SiftRanker *sift_rank_begin(SiftPlan *plan, int64 k, SiftVerifyFn verify, void *arg);
extern bool sift_rank_next(SiftRanker *r, ItemPointer tid, float4 *score);
/* The tuple at tid is dead to every snapshot, not only to the one of the statement: the ranker leaves its doc out of the next searches (bm25/deadkeys.h) */
extern void sift_rank_dead_tid(SiftRanker *r, ItemPointer tid);
extern float4 sift_rank_max_score(SiftRanker *r);	/* best verified score, runs the search */
extern void sift_rank_end(SiftRanker *r);

/*
 * The consumer is an incremental sort under a LIMIT of k rows (call before the first sift_rank_next; k > 0): the first search keeps, with the k
 * best hits, every hit that ties with the k-th one, and then the scan is at its end, as the sort needs no row after its group. A consumer
 * that drops a hit calls sift_rank_reopen: the ranker goes on as without ties, with the next search.
 */
extern void sift_rank_ties(SiftRanker *r);
extern bool sift_rank_tied(const SiftRanker *r);	/* still in that mode: no sift_rank_reopen left it */

/*
 * The scan is one of the partitions under a MergeAppend under a LIMIT of k rows, each of which searches its k best: cell holds the k-th best
 * score of the searches done so far (-infinity: none). The first search starts above it and, once it holds k hits, raises it.
 */
extern void sift_rank_group_floor(SiftRanker *r, float4 *cell);
extern void sift_rank_reopen(SiftRanker *r);

/* The k of the search after one of k hits that was not enough: it grows fast while the hits are few, slowly beyond */
extern int64 sift_rank_next_k(int64 k);

/*
 * The consumer drops hits of its own (quals checked on the rows it takes). It tells how many hits it has read, how many it kept and
 * how many rows it still wants; a search that falls short is followed by one that asks for the hits that many rows take at the rate
 * it kept (with a margin), not for 16 times as many.
 */
extern void sift_rank_feedback(SiftRanker *r, int64 read, int64 kept, int64 want);

/*
 * Makes the ranker one of the participants of a parallel search (call before
 * the first sift_rank_next; k must be known). Its first search scores the
 * units it claims with the shared threshold; the participant that finishes
 * last returns the merged result, identical to the serial one, and the others
 * return nothing. Asking for more than k rows makes the emitter search serially
 * again, as a serial ranker does.
 */
extern void sift_rank_parallel(SiftRanker *r, SiftPar *par);

/*
 * count(*) of visible matches: VM all-visible pages are counted from bitmaps,
 * others through sift_vis_filter_page; with a phrase every candidate goes
 * through verify (visibility and text) and the recheck.
 */
extern int64 sift_eval_count(SiftPlan *plan, SiftVis *vis, SiftVerifyFn verify, void *arg);

/* The same over the superblock ranges next hands out (next may be NULL: all) */
extern int64 sift_eval_count_ranges(SiftPlan *plan, SiftVis *vis, SiftVerifyFn verify, void *arg,
									SiftNextRangeFn next, void *next_arg);

/*
 * Grouped count(*) over int-like INCLUDE columns (bm25/count.c):
 * keys[g * nkeys + k] holds the int64 value of group g's k-th key (0 when NULL),
 * nulls[g] has bit k set when key k is NULL, counts[g] is the visible row count.
 */
typedef struct SiftGroupCounts
{
	int			nkeys;
	int			ngroups;
	int			cap;
	uint32		htcap;
	int64	   *keys;
	uint8	   *nulls;
	int64	   *counts;
	uint32	   *slots;			/* 1-based index into keys/nulls/counts, 0 = empty */
} SiftGroupCounts;

/*
 * Heap fallback for grouped count: verifies visibility, residual quals and (when want_doc)
 * returns the indexed text in *doc; on success fills keys[0..nkeys-1] (0 when NULL) and *nullmask.
 */
typedef bool (*SiftGroupVerifyFn) (void *arg, ItemPointer tid, bool want_doc, text **doc,
								   int64 *keys, uint8 *nullmask);

extern int64 sift_eval_count_grouped(SiftPlan *plan, SiftVis *vis, const int *gcols, int ngcols,
									 SiftGroupVerifyFn verify, void *arg, SiftGroupCounts *gc);

/*
 * The visible matches page by page in heap order, what sift_eval_count counts: fn gets the offsets
 * (bit off-1) that survive visibility and the phrase recheck of every page with any. Returns the
 * total.
 */
typedef void (*SiftPageFn) (void *arg, BlockNumber blk, const uint64 *offmask);
typedef bool (*SiftPageStepFn) (void *arg, BlockNumber blk, const uint64 *offmask);

extern int64 sift_eval_pages(SiftPlan *plan, SiftVis *vis, SiftVerifyFn verify, void *arg,
							 SiftPageFn fn, void *fnarg);
extern int64 sift_eval_pages_ranges(SiftPlan *plan, SiftVis *vis, SiftVerifyFn verify, void *arg,
									SiftPageStepFn fn, void *fnarg, SiftNextRangeFn next, void *next_arg);

/*
 * Planner estimate from term statistics only: matching documents under
 * independence (AND product, OR union, NOT complement), the postings the
 * query reads and its dictionary terms. Never raises the expansion limit
 * (it stops expanding there); parse errors still raise. Opens and closes
 * its own state.
 */
typedef struct SiftEstimate
{
	double		docs;
	double		postings;
	double		terms;
	double		range_terms;	/* of terms: those of a leaf that expanded to several in a segment, read in order from one seek of the dictionary */
	double		ndocs;			/* documents in the index */
} SiftEstimate;

/* The postings a bound plan reads, as sift_eval_estimate_src's: for a caller that has bound it already */
extern double sift_plan_est_postings(const SiftPlan *plan);
extern void sift_eval_estimate_src(Relation index, const SiftQuerySrc *srcs, int nqueries, SiftEstimate *est);

#endif							/* SIFT_BM25_EVAL_H */
