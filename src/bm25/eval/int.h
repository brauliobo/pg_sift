#ifndef SIFT_EVAL_INT_H
#define SIFT_EVAL_INT_H

#include "bm25/attr.h"
#include "core/filter.h"
#include "core/tidbridge.h"
#include "bm25/parallel.h"
#include "bm25/query/query.h"
#include "core/visibility/visibility.h"
#include "bm25/kernels/kernels.h"
#include "bm25/hitspill.h"
#include "bm25/wbuf.h"
#include "bm25/segment/segment.h"
#include "core/cmp.h"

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

#define SIFT_BIND_SCORE		0x01	/* weigh the leaves for the ranker (idf from all segments) */
#define SIFT_PLAN_MAX_EXPANSIONS 32768

typedef struct SiftPlan SiftPlan;

/*
 * ANDs all queries (several @@> quals on one index) and resolves terms per
 * segment. The queries must outlive the plan. Wildcard, prefix, regex and
 * fuzzy leaves expand to the union of the segments' dictionary terms; above
 * sift.max_expansions a leaf is wide (one term, see bm25/prefix.h).
 */
extern SiftPlan *sift_plan_bind(SiftIndexState *st, SiftQuery **queries, int nqueries, int flags);

/*
 * Restricts the ranked search to the tuples the filter keeps, a superset of those that pass the
 * caller's own quals: superblocks, blocks and documents it drops are never bounded, scored or
 * verified. Call before sift_rank_begin; the filter must outlive the ranker. Iteration and counts
 * ignore it.
 */
extern void sift_plan_set_filter(SiftPlan *plan, const SiftFilter *filter);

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

/* Phrase recheck of a heap-order candidate's text; needed when the plan has a phrase */
extern bool sift_plan_recheck(SiftPlan *plan, text *doc);
extern bool sift_plan_recheck_needed(const SiftPlan *plan);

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

typedef struct SiftMatchIter SiftMatchIter;

/* The matches of an unranked iteration of a text plan as keys, in heap order: a SiftHybridHitFn (hybrid.h) over a SiftMatchKeys that sift_iter_begin filled in */
typedef struct SiftMatchKeys
{
	SiftMatchIter *it;
	SiftPageMatch pm;
	int			word;
} SiftMatchKeys;

/* The next match of a page in heap order, taken off the page from *word on (the next page starts at word 0) */
extern bool sift_match_page_next(SiftPageMatch *pm, int *word, SiftKey *key);

static inline bool
sift_page_sure(const SiftPageMatch *pm, int off)
{
	return pm->sure[(off - 1) / 64] >> ((off - 1) % 64) & 1;
}

/*
 * A parallel scan visits the superblock ranges [lo, hi) that next hands out,
 * ascending, instead of all of them (next returns false when none is left).
 */
typedef bool (*SiftNextRangeFn) (void *arg, uint32 *lo, uint32 *hi);

extern SiftMatchIter *sift_iter_begin(SiftPlan *plan);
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

#endif

extern SiftRanker *sift_rank_begin(SiftPlan *plan, int64 k, SiftVerifyFn verify, void *arg);
extern bool sift_rank_next(SiftRanker *r, ItemPointer tid, float4 *score);
/* The tuple at tid is dead to every snapshot, not only to the one of the statement: the ranker leaves its doc out of the next searches (bm25/deadkeys.h) */
extern void sift_rank_dead_tid(SiftRanker *r, ItemPointer tid);
extern void sift_rank_end(SiftRanker *r);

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
 * The visible matches page by page in heap order, what sift_eval_count counts: fn gets the offsets
 * (bit off-1) that survive visibility and the phrase recheck of every page with any. Returns the
 * total.
 */
typedef void (*SiftPageFn) (void *arg, BlockNumber blk, const uint64 *offmask);

extern int64 sift_eval_pages(SiftPlan *plan, SiftVis *vis, SiftVerifyFn verify, void *arg,
							 SiftPageFn fn, void *fnarg);

/* The postings a bound plan reads, as sift_eval_estimate_src's: for a caller that has bound it already */
extern double sift_plan_est_postings(const SiftPlan *plan);

typedef struct LeafTerm
{
	char	   *term;
	int			len;
	SiftTermInfo info;
	bool		blob_pinned;
	const uint8 *blob;			/* a wide prefix's term: its blob in memory (NULL: inline); else read from the segment */
	float4		w;				/* scoring leaves: (boost * idf) * (k1 + 1), idf of the df over all segments */
} LeafTerm;

/* A query leaf and its dictionary terms in every segment */
typedef struct EvalLeaf
{
	const SiftQNode *node;
	uint8		field;			/* the index field the leaf searches (1..), 0: the whole text */
	SiftTermMatcher *m;			/* NULL for a plain term */
	uint32		hash;			/* plain term: sift_term_hash */
	bool		gram;			/* indexed prefix term ([field] SEP prefix): exact lookup in segments, prefix match in wbufs */
	bool		scoring;		/* a positive leaf: counts in the score */
	const SiftQNode *phrase;	/* the phrase this leaf is a term of, or NULL */
	int			optional;		/* phrase number for conditional scoring, or -1 */
	char	   *wide;			/* prefix with more terms than sift.max_expansions: the term it reads as (indexed_leaf's) */
	int			widelen;
	char	   *wide_key;		/* wide: the name of the leaf for the cache of unions (NULL when too long to be one) */
	int			wide_keylen;
	bool		deferred;		/* wide in a ranked plan: terms are the few that can matter to a search (the largest bounds first), the others are read when a K-th score does not settle them */
	float4		wide_w;			/* wide: the weight of the leaf */
	bool		warm;			/* deferred, weighed from the memo (bm25/wmemo.c): its top terms are not chosen, and the search of warm_k hits reads the terms that reach warm_theta */
	float4		warm_theta;
	int64		warm_k;
	uint8	   *tail_mb;		/* [nsegs] deferred: the largest bound of a term that is not in terms, 0 for none */
	uint8	   *all_mb;			/* [nsegs] deferred: the largest bound of any term of the leaf */
	double		tail_none;		/* estimate: P(no document has any term of the prefix past the limit) over all segments */
	double		tail_postings;
	double		tail_terms;
	int		   *nterms;			/* [nsegs] */
	LeafTerm  **terms;			/* [nsegs] */
	int			nuniq;			/* distinct terms over all segments, ascending, with their weights */
	LeafTerm  **uniq;
	HTAB	   *mtab;			/* scoring: df of the leaf's terms in the write buffer docs (WbufTermEnt) */
} EvalLeaf;

/* What a scoring plan keeps of a write buffer doc to score it once the weights are known: its lengths and the best tf of each scoring leaf it has */
typedef struct WbufTfs
{
	uint16		dl;
	uint8		nfields;		/* of field_dl, NULL for a doc written without */
	int32		n;				/* of leaf (ascending) and tf */
	const uint16 *field_dl;
	const int32 *leaf;
	const uint8 *tf;
} WbufTfs;

/* A live matching doc of a write buffer */
typedef struct WbufHit
{
	SiftKey		key;
	float4		score;
	bool		needs_heap;		/* true when a phrase was not decided by inline wbuf positions */
	WbufTfs    *tfs;
} WbufHit;

typedef enum EvalKind
{
	EN_NOTHING,
	EN_LEAF,
	EN_AND,
	EN_OR,
	EN_NOT,						/* the live documents the child does not match; a child of an EN_AND with a positive child is only subtracted */
	EN_ALL						/* every live document */
} EvalKind;

typedef struct EvalNode
{
	EvalKind	kind;
	int			leaf;
	int			nchild;
	struct EvalNode **child;
	int			phrase;			/* the phrase (PhraseCheck) this subtree is the relaxation of, -1: none */
} EvalNode;

/*
 * A phrase the index decides from the positions of its terms where its segments have them: leaf[i] is
 * the leaf of the i-th term, order the terms by ascending df (the rarest term narrows the candidates
 * first). A required phrase (on a path of ANDs from the root) refines the final matches; an optional
 * one (under an OR) is a cursor of its own that yields the docs which hold it.
 */
typedef struct PhraseCheck
{
	int			nterms;
	int		   *leaf;
	int		   *order;
	int		   *offs;			/* position of term i from the first, NULL: adjacent */
	bool		required;
	bool		exclude;
	EvalNode   *node;
} PhraseCheck;

struct SiftPlan
{
	SiftIndexState *st;
	MemoryContext mcxt;
	int			nsegs;
	int		   *segno;			/* directory index of each immutable segment */
	SiftSegment **seg;
	int			nwbuf;
	int		   *wbufno;			/* directory index of each write buffer */
	WbufHit	   *mhit;			/* live matches of the write buffers, ascending */
	int64		nmhit;
	uint64		seg_ndocs;		/* live documents and tokens of the immutable segments */
	uint64		seg_sum_dl;
	uint64		wbuf_ndocs;		/* live documents and tokens of the write buffers */
	uint64		wbuf_sum_dl;
	int			nleaves;
	int			maxleaves;
	int			exp_budget;		/* global expansion budget across all leaves of this plan */
	int			exp_used;		/* expanded terms consumed so far in plan_bind */
	int			ndeferred;		/* deferred leaves (EvalLeaf.deferred) */
	EvalLeaf   *leaves;
	EvalNode   *root;
	EvalNode   *sure;			/* unranked plans with a phrase: the matches the bitmaps decide alone, NULL when none */
	SiftQuery **queries;
	int			nqueries;
	bool		recheck;		/* ranked scans: a phrase that is not required, every candidate is rechecked in the heap */
	PhraseCheck *phr;			/* phrases decided by positions where the segment has them; the heap decides the other candidates */
	int			nphr;
	int			phrcap;
	int		   *pleaf;			/* the distinct leaves of the required phrases */
	int			npleaf;
	bool	   *phok;			/* [nsegs * nphr] the segment holds the positions of all terms of the phrase */
	bool	   *segheap;		/* [nsegs] some phrase is not decided by the segment's positions */
	bool		wbuf_heap;		/* some write buffer match needs heap phrase recheck */
	bool		heap;			/* some candidates need the heap recheck */
	EvalNode   *score_root;
	bool		complement;		/* a branch matches documents that no leaf hits (NOT x alone, a NOT under an OR): the ranker also walks zero-score matches */
	bool		rescore;		/* a phrase the score depends on: the exact score comes from the text */
	bool		capped;			/* estimate: stop expanding at the limit */
	bool		no_reads;		/* SIFT_BIND_NO_READS */
	bool		scoring;
	const SiftFilter *filter;	/* ranked search: the tuples worth scoring */
	const SiftTidBridge *bridge;	/* ranked search: the tuples a structured scan kept, as page masks per superblock (a finalized bridge) */
	const SiftAttrTest *attrs;	/* ranked search: tests of INCLUDE columns the docs of a block pass before they are scored */
	int			nattrs;
	SiftBm25	bm;
	/*
	 * A leaf of a field is scored with the length of the field in the doc and the average of that length over the docs that keep it (the live docs of the
	 * segments of format SIFT_SEGFMT_FIELDDL and of the write buffers): the sums here, and bmf the parameters made of them. The segments of older formats
	 * do not keep it: their docs score the whole text's length.
	 */
	int			nfields;
	uint32		fmask;			/* the fields (bit f - 1) a scoring leaf searches */
	bool		fscored;		/* some doc has the lengths of its fields */
	uint64		seg_fdocs;
	uint64		seg_fsum[SIFT_MAX_FIELDS];
	uint64		wbuf_fdocs;
	uint64		wbuf_fsum[SIFT_MAX_FIELDS];
	SiftBm25	bmf[SIFT_MAX_FIELDS];
	SiftPlanStats stats;
};

/*
 * Decides the required phrases of a doc from the positions of their terms. The caller points the
 * context at the terms' groups of the doc's SB (posctx_group) and names the doc (phrases_hold).
 */
typedef struct PosCtx
{
	const SiftPlan *plan;
	MemoryContext mcxt;
	SiftPostingCursor **pc;		/* [leaf] the term's cursor and its group in the SB */
	const sift_grp **g;
	int		   *wpage;			/* [leaf] the walk over the group's pages: the term has widx pages below wpage, */
	uint32	   *widx;
	uint32	   *wrank;			/* ... holding wrank postings */
	SiftPosBuf *pb;				/* [leaf] positions in the current doc */
	uint64	   *stamp;			/* [leaf] the doc pb belongs to */
	uint64		doc;
	int			page;			/* the current doc: page of the SB and offset - 1 */
	int			off;
	uint32	   *start;			/* scratch: the phrase starts that fit the terms so far */
	uint32		startcap;
} PosCtx;

/*
 * What the iterator keeps of a segment's tree: the leaves' cursors, from which the phrase walkers
 * read the groups of the matches, and the context that decides phrases
 */
typedef struct IterCurs
{
	SiftPostingCursor ***leafpc;	/* [leaf] -> the cursors of the leaf's terms in this segment */
	PosCtx	   *pos;
} IterCurs;

struct SiftMatchIter
{
	bool		zero;
	SiftPlan   *plan;
	sift_cur  **root;			/* per segment, NULL: no matches */
	sift_cur  **sure;			/* per segment: the matches that need no recheck, NULL: none (plan->sure) */
	const sift_grp **grp;		/* scratch: current group per segment */
	int64		mpos;			/* next write buffer match */
	uint32		next_sb;
	uint32		bridge_pos;	/* the bridge superblock being visited */
	int64		flt_pos;		/* the filter's superblock at or after next_sb */
	uint32		sb_end;			/* the visited range ends before this superblock */
	SiftNextRangeFn next_range;	/* parallel: where the next range comes from */
	void	   *range_arg;
	uint32		sb;
	int			page;			/* next page of the loaded SB to return */
	uint64		pages[SIFT_PAGEMASK_WORDS];
	uint64	  (*om)[SIFT_OFFMASK_WORDS];	/* merged offset masks by page of the SB */
	PosCtx	   *pos;
	IterCurs   *curs;				/* [segment] */
	uint64		heap[SIFT_PAGEMASK_WORDS];	/* pages of the SB whose candidates the heap must recheck */
	uint64		spages[SIFT_PAGEMASK_WORDS];	/* the same for the matches that need no recheck */
	uint64	  (*som)[SIFT_OFFMASK_WORDS];
	uint64		apages[SIFT_PAGEMASK_WORDS];
	uint64	  (*aom)[SIFT_OFFMASK_WORDS];
};

/*
 * The cursors of one segment's tree. The ranker repositions them (posting
 * cursors rewind, operator cursors reset) and scores from the posting
 * cursors of the leaves; the iterator needs neither (cs NULL).
 */
typedef struct SegCurs
{
	List	   *posting;			/* SiftPostingCursor * */
	List	   *ops;				/* sift_cur * */
	SiftPostingCursor ***leafpc;	/* [leaf] -> the cursors of the leaf's terms in this segment */
	sift_cur  **leafor;				/* [leaf] -> its OR, for the multi-term scoring leaves the ranker narrows per unit */
} SegCurs;

#define BLK_SLOTS	(SIFT_BLK_PAGES * SIFT_KERN_SLOTS)

typedef uint64 BlockMask[SIFT_BLK_PAGES][SIFT_OFFMASK_WORDS];

typedef struct GidUB
{
	uint32		gid;
	float4		ub[SIFT_BLKS_PER_SB];
} GidUB;

/* Bounds of a leaf's postings per SB, ascending gid; pos walks them while the units are built */
typedef struct LeafUB
{
	int			n;
	int			pos;
	GidUB	   *list;
} LeafUB;

/* One dictionary term of a leaf in a segment and its group in the unit's SB */
typedef struct RkTerm
{
	SiftPostingCursor *pc;			/* the tree's cursor: bounds, clone source */
	SiftPostingCursor *sc;			/* own cursor for scoring: the tree's seeks skip groups */
	SiftPostingCursor *gc;			/* the cursor g belongs to: pc when the tree already decoded it, else sc */
	uint64		post_off;			/* unique term blob offset in segment (UINT64_MAX for inline terms) */
	float4		w;
	const SiftGroupBounds *gb;		/* bounds per SB, ascending gid */
	int			ngb;
	uint8	   *win_max;			/* [nwin] max bound per SIFT_POST_WINDOW groups (resident terms with varying bounds) */
	uint32		nwin;
	float4		ubw;				/* bound weight: ub = ubw * blk_bound */
	float4		tub;				/* the largest ub of the term in the segment */
	float4		blk_ub;				/* refined block upper bound (128-doc BMW or u8 blk_bound) */
	const SiftGroupBounds *bb;		/* bounds in the unit's SB, NULL when the term has no posting there (valid once located) */
	uint8		eff_bb[SIFT_BLKS_PER_SB];	/* effective block bounds in the unit's SB (bb->blk_bound tightened by live bounds cache) */
	bool		located;			/* bb is known for the unit's SB */
	bool		sought;				/* the term's group of the unit's SB was looked up: g is it, or NULL for none */
	bool		live;				/* may lift a document over theta somewhere in the unit */
	bool		act;				/* scores in the current block */
	uint32		pce;				/* RankSeg.epoch the cursors are positioned in */
	uint32		sce;
	const sift_grp *g;				/* NULL: no postings in this SB */
	uint8	   *tf;
	uint32		tfcap;
	bool		based;				/* all_tf1 and base are known for the group of the unit */
	bool		tf_whole;			/* tf holds the tf of every posting of the group */
	int			nblk_tf;			/* blocks of the group whose tf was decoded on their own */
	bool		all_tf1;			/* tf is 1 in the whole group: no tf stream, the scorers take NULL */
	uint32		base[SIFT_BLKS_PER_SB + 1];	/* tf rank of each block's first posting */
} RkTerm;

typedef struct RankSeg
{
	int			s;
	SegCurs		cs;
	sift_cur  **phrase_score;
	const sift_grp **phrase_group;
	sift_cur   *root;
	int64		last;				/* last SB requested from the cursors */
	uint32		epoch;				/* bumped when the cursors go back to the start */
	LeafUB	   *lub;				/* [leaf] */
	float4	   *lmax;				/* [leaf] the largest ub of its terms */
	RkTerm	   *term;
	int			nterm;
	int		   *first;				/* [leaf] index of its first term */
	const sift_grp **ug;			/* [kid of an OR root] the group each kid has in the superblock being ranked, NULL for none */
	int			nug;				/* the kids of the root when it is an OR, else 0 */
	int		   *kidleaf;			/* [kid of an OR root] the scoring leaf the kid is the cursor of, -1 for none */
	bool	   *kidskip;			/* [kid of an OR root] left out of the candidates of the block being scored */
	bool	   *leaf_kid;			/* [leaf] some kid of the root is its cursor */
	bool		inverted;			/* the bridge has far fewer superblocks of the segment than the leaves: its superblocks are the units, no leaf list is merged */
	bool		has_live_bounds;	/* backend cache holds tightened live block bounds for this segment */
	int		   *ordpos;				/* [leaf] scratch of kids_skip: its place in the leaves by bound, -1 for none */
	struct UnitStream *stream;		/* the walk over the segment's units a streamed search makes (rank_stream.c) */
} RankSeg;

typedef struct Unit
{
	int			seg;
	uint32		gid;
	float4		maxub;
	int			nblk;
	float4		ub[SIFT_BLKS_PER_SB];
} Unit;

typedef struct RankWork
{
	float4		scores[BLK_SLOTS] pg_attribute_aligned(SIFT_SIMD_ALIGN);
	float4		knorm[BLK_SLOTS] pg_attribute_aligned(SIFT_SIMD_ALIGN);
	float4	   *fknorm[SIFT_MAX_FIELDS];	/* the same from the length of a field, for the fields the plan searches (rank_field_knorm) */
	const float4 *lknorm[SIFT_MAX_FIELDS];	/* what the leaves of a field are scored with in the block: fknorm, or knorm for a segment without field lengths */
	float4		leafbuf[BLK_SLOTS] pg_attribute_aligned(SIFT_SIMD_ALIGN);
	float4		tmp[BLK_SLOTS] pg_attribute_aligned(SIFT_SIMD_ALIGN);
	float4		vals[BLK_SLOTS] pg_attribute_aligned(SIFT_SIMD_ALIGN);
	float4		part[BLK_SLOTS] pg_attribute_aligned(SIFT_SIMD_ALIGN);
	uint16		slot[BLK_SLOTS];
	BlockMask	res pg_attribute_aligned(SIFT_SIMD_ALIGN);
	BlockMask	tm pg_attribute_aligned(SIFT_SIMD_ALIGN);
	BlockMask	tmc pg_attribute_aligned(SIFT_SIMD_ALIGN);
	BlockMask	lu pg_attribute_aligned(SIFT_SIMD_ALIGN);
	BlockMask	flt pg_attribute_aligned(SIFT_SIMD_ALIGN);
	BlockMask	cand pg_attribute_aligned(SIFT_SIMD_ALIGN);
	uint8		blk_tf[BLK_SLOTS + SIFT_KERN_PAD];	/* tf of the postings of one block of one term, decoded for the scorer that reads it next */
	uint16		zero[SIFT_KERN_SLOTS];
	const uint16 *dl[SIFT_BLK_PAGES];
	uint8		attab[SIFT_ATTR_TABLE + 1 + SIFT_KERN_PAD];	/* the codes of a block that pass an IN test */
	const SiftAttrTest *attab_test;	/* the test, and the base and code count of the block, that attab was built for (a superblock has one of each) */
	int64		attab_base;
	uint64		attab_unk;
} RankWork;

struct SiftRanker
{
	SiftPlan   *plan;
	SiftVerifyFn verify;
	void	   *arg;
	MemoryContext tmpcx;
	RankSeg    *seg;
	Unit	   *unit;				/* the units, when a search that orders or shares them has asked for them */
	int64		nunit;
	bool		units_built;
	bool		windowed;			/* at least one scoring term reads its bounds in windows */
	float4		floor;				/* the K-th score of the search a widened one repeats: the repeat finds hits above it only (-infinity: none) */
	bool		deferred;			/* the plan's wide leaves read their top terms only: a search whose K-th score does not settle them widens the plan and goes again */
	int			mode;				/* SiftRankMode */
	bool		by_maxub;			/* unit is sorted by descending bound (else by segment, ascending gid) */
	RankWork   *wk;
	float4	   *leafub;				/* [leaf] scratch: its ub in the current block */
	int		   *ord;				/* [leaf] scratch: the leaves present in the block, best bound first */
	double	   *rest;				/* [leaf] scratch: the bounds of the leaves after ord[i], summed in double */
	int64		k;
	int64		K;					/* hits kept by the current search */
	SiftHit    *hit;				/* keyed by the visible tuple's ctid */
	HTAB	   *hot;				/* visible ctid -> index entry, where they differ */
	int64		nhit;
	int64		hitcap;				/* slots of hit */
	int64		pos;
	bool		spill_all;
	SiftHitSpill *spill;			/* an unbounded search that outgrew work_mem keeps its hits here, sorted, instead of in hit (nhit counts them) */
	bool		spill_ok;			/* the search may spill: no limit, not shared with other participants, and the host has a sorter */
	bool		spill_ready;		/* spill_head is the hit at pos */
	SiftHit		spill_head;
	bool		searched;
	int64		fb_read0;			/* ... and what it had read and kept when the last search ended */
	int64		fb_kept0;
	bool		dropping;			/* the consumer drops hits: the next search asks for what its rows take (sift_rank_feedback) */
	int64		fb_read;
	int64		fb_kept;
	int64		fb_want;
	bool		complete;
	bool		ties;				/* the search keeps every hit that ties with its worst one; nothing is asked after them (sift_rank_ties) */
	float4	   *group_floor;		/* the first search starts above this k-th score, which the scans of the other partitions of the LIMIT raised (sift_rank_group_floor) */
	SiftPar    *par;				/* parallel: the first search is shared with the other participants */
	bool		par_active;			/* ... and is running now */
	bool		par_seg;			/* Format 2.1: per-segment/superblock-range dispatch without DSA Unit[] */
	PosCtx	   *phrpos;
	int			verify_seg;
	bool		posok;				/* the phrase walkers sit on the current unit's groups */
};

#endif	/* SIFT_EVAL_INT_H */
