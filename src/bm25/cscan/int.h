/*
 * bm25/cscan/int.h - shared between cscan.c and cscan_keyed.c.
 */
#ifndef SIFT_CSCAN_INT_H
#define SIFT_CSCAN_INT_H

#include "utils/sortsupport.h"

#include "bm25/eval/eval.h"
#include "bm25/hitspill.h"
#include "bm25/planner/planner.h"

typedef enum SiftColKind
{
	COL_VAR,					/* heap column attno (0: whole row, < 0: system column) */
	COL_SCORE,
	COL_MAX_SCORE,
	COL_COUNT
} SiftColKind;

typedef struct SiftCol
{
	SiftColKind kind;
	int			attno;
	int			gidx;			/* SIFT_MODE_COUNT: index into gcol[] for COL_VAR */
} SiftCol;

typedef struct SiftTotals
{
	int64		searches;			/* searches of the ranker */
	int64		sb_scanned;
	int64		blocks_scored;
	int64		blocks_skipped;
	int64		candidates;
	int64		verified;
	int64		heap_checks;
	int64		heap_pages;
	int64		filter_sbs;			/* pushdown: what the bitmaps kept, summed over the scans */
	int64		filter_exact;
	int64		filter_lossy;
} SiftTotals;

/* Heap pages of an unordered scan read ahead, and the gap from the previous page that is worth a read of its own */
#define PREFETCH_PAGES	16
#define PREFETCH_GAP	8
/*
 * A match of a keyed scan that is among the rows of the best leading keys: its index entry, its keys (those
 * of the boundary row for the rows tied with it) and the score the ranker gives it
 */
typedef struct KeyRow
{
	ItemPointerData tid;
	float4		score;
	Datum	   *key;
	bool	   *isnull;
} KeyRow;

typedef struct SiftScanState
{
	CustomScanState css;
	SiftScanMode mode;
	Oid			indexoid;
	Oid			heapoid;
	int64		k;
	List	   *queries;			/* ExprState */
	bool	   *query_any;			/* per query: an array of queries, ORed (body @@> ANY (array)) */
	ExprState  *quals;				/* residual quals over the scan tuple */
	ExprState  *cuts;				/* cutoffs of the score, over the scan tuple of a ranked row */
	Relation	heap;
	bool		heap_opened;
	int64		late_rows;			/* > 0: the plan asked the ranker for the hits that this many rows take through the quals (SIFT_PRIV_LATE) */
	int64		nread;				/* late quals: hits read from the ranker, and those that passed */
	int64		nkept;
	float4	   *group_floor;		/* the k-th best score the searches of the partitions of one LIMIT raise (SIFT_PRIV_GROUP) */
	bool		ties;				/* the rows go to an incremental sort under a LIMIT of k rows: the ranker keeps the hits tied with the k-th (SIFT_PRIV_TIES) */
	bool		late;				/* a ranked scan checks the quals on the rows it hands out, not on every candidate */
	bool		secure;				/* a policy or security barrier view hides rows: no counter of the index in EXPLAIN ANALYZE */
	Relation	index;
	IndexInfo  *iinfo;
	TupleTableSlot *heapslot;
	int			ncols;
	SiftCol    *col;
	MemoryContext cxt;				/* everything of one scan */
	MemoryContext tmpcx;			/* one candidate's text; the executor's context of the query, not a child of cxt (a rescan resets cxt) */
	bool		started;
	bool		empty;				/* a query is NULL: no rows */
	bool		done;				/* count: row returned */
	int			ngcols;				/* grouped count: number of INCLUDE group keys (0: scalar count) */
	int			gcol[SIFT_ATTR_MAXCOLS];
	AttrNumber	gattno[SIFT_ATTR_MAXCOLS];
	Oid			gtype[SIFT_ATTR_MAXCOLS];
	SiftGroupCounts gcounts;
	int			gpos;
	bool		gdone;
	bool		need_heap;
	SiftIndexState *st;
	SiftPlan   *plan;
	PlanState  *bitmap;				/* ranked pushdown: bitmap of the tuples the other quals keep */
	double		gate,				/* the bitmap is built when the query matches between gate and gate_to documents */
				gate_to;
	SiftFilter *filter;
	SiftAttrTest *attr;			/* tests of INCLUDE columns the ranker applies (SIFT_PRIV_ATTR) */
	int			nattr;
	ExprState **attr_param;		/* per-test Param ExprState (NULL for Const tests), length nattr_base */
	Oid		   *attr_ptype;		/* per-test Param scalar or array-element type */
	int			nattr_base;		/* tests from SIFT_PRIV_ATTR before semi tests are appended */
	List	   *semi;			/* SIFT_PRIV_SEMI */
	bool		semi_done;
	SiftMatchIter *it;
	SiftRanker *rank;
	SiftVis		vis;
	bool		vis_open;
	float4		max_score;
	SiftPageMatch pm;
	SiftPageMatch ahead[PREFETCH_PAGES];	/* matches read from the iterator, whose heap pages are being read */
	int			ahead_pos;
	int			ahead_n;
	BlockNumber ahead_blk;				/* last page read from the iterator */
	bool		ahead_done;
	int			wd;
	uint64		mask;
	uint32		vm_sb;
	uint64		allvis[SIFT_PAGEMASK_WORDS];
	int64		nsearches;
	SiftTotals	tot;
	SiftPar		par;				/* parallel-aware plan run with workers: par.sh is the shared state */
	/* keyed scan: by the leading sort keys, then by score */
	int			nkeys;				/* 0: by score alone */
	ExprState **keyexpr;
	SortSupportData *keysort;
	int		   *keyinclude;
	Oid		   *keytype;
	int16	   *keylen;
	bool	   *keybyval;
	MemoryContext kcx;				/* the rows of the current round */
	KeyRow	  **krows;				/* in order of keys, score and entry */
	SiftHitSpill *kties;
	SiftHit		ktie;
	bool		ktie_ready;
	int64		knties;
	int64		nkrows,
				kpos,				/* rows handed up */
				kheld,				/* the best keys' rows the current round keeps, besides the ties of the last */
				kpasses;			/* rounds so far */
	bool		kcomplete;			/* the round holds every match */
	bool		(*epq_score) (struct SiftScanState *ss, float4 *score);	/* the score of the row version of an EvalPlanQual recheck; NULL: from the index's plan */
} SiftScanState;

extern void eval_attrs(SiftScanState *ss, SiftAttrTest **out, int *nout);
extern void load_semi(SiftScanState *ss);
extern TupleTableSlot *fill_scan_slot(SiftScanState *ss, float4 score);
extern bool scan_verify_kept(void *arg, ItemPointer tid, bool want_doc, text **doc);
extern bool ranked_tuple_visible(SiftScanState *ss, ItemPointer tid);
extern void reset_iter(SiftScanState *ss);
extern TupleTableSlot *next_row(SiftScanState *ss, ItemPointer entry);
extern void keyed_search(SiftScanState *ss);
extern void keyed_close(SiftScanState *ss);
extern TupleTableSlot *keyed_next(SiftScanState *ss);

/* A hint larger than this makes the ranker keep more hits than it is likely to hand out: it grows its search past it */
#define LIMIT_HINT_MAX	(1 << 20)

extern void init_cols(SiftScanState *ss, CustomScan *cs);
extern void close_scan(SiftScanState *ss);
extern SiftPlan * bind_queries(SiftScanState *ss, SiftIndexState *st, const void *shared);
extern bool gated(const SiftScanState *ss);
extern TupleTableSlot * scan_next(ScanState *node);
extern bool scan_recheck(ScanState *node, TupleTableSlot *slot);
extern bool epq_substituted(const SiftScanState *ss);
extern TupleTableSlot *epq_next(SiftScanState *ss);
extern void sift_rs_bm25_cscan_accum_totals(SiftTotals *tot, bool has_plan, int64 searches, int64 sb_scanned,
											int64 blocks_scored, int64 blocks_skipped, int64 candidates, int64 verified,
											bool vis_open, int64 heap_checks, int64 heap_pages,
											bool has_filter, int64 filter_sbs, int64 filter_exact, int64 filter_lossy);

#endif
