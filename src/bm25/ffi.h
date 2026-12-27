#ifndef SIFT_BM25_FFI_H
#define SIFT_BM25_FFI_H

#include "postgres.h"
#include "access/amapi.h"
#include "nodes/pathnodes.h"
#include "nodes/plannodes.h"
#include "nodes/extensible.h"
#include "access/tableam.h"
#include "executor/executor.h"
#include "utils/tuplesort.h"
#include "bm25/analyze/analyze.h"
#include "bm25/doc.h"
#include "bm25/wbuf.h"

#define SIFT_STRATEGY_KEY_EQUAL	3

/* core/handler.c: the IndexAmRoutine the handlers start from; they set the callbacks */
extern IndexAmRoutine *sift_am_routine(int strategies, int support, bool multicol);

/* bm25/build/build.c */
extern IndexBuildResult *sift_ambuild(Relation heap, Relation index, struct IndexInfo *indexInfo);
extern void sift_ambuildempty(Relation index);
extern char *sift_ambuildphasename(int64 phase);

/* bm25/wbuf.c */
extern bool sift_aminsert(Relation index, Datum *values, bool *isnull, ItemPointer heap_tid,
						  Relation heap, IndexUniqueCheck checkUnique, bool indexUnchanged,
						  struct IndexInfo *indexInfo);

/* bm25/maint.c */
extern IndexBulkDeleteResult *sift_ambulkdelete(IndexVacuumInfo *info, IndexBulkDeleteResult *stats,
												IndexBulkDeleteCallback callback, void *callback_state);
extern IndexBulkDeleteResult *sift_amvacuumcleanup(IndexVacuumInfo *info, IndexBulkDeleteResult *stats);

/* bm25/planner/path.c */
extern void sift_amcostestimate(struct PlannerInfo *root, struct IndexPath *path, double loop_count,
								Cost *indexStartupCost, Cost *indexTotalCost,
								Selectivity *indexSelectivity, double *indexCorrelation,
								double *indexPages);
extern void sift_planner_init(void);	/* hooks + custom scan methods, from _PG_init */

/* bm25/amscan.c */
extern IndexScanDesc sift_ambeginscan(Relation index, int nkeys, int norderbys);
extern void sift_amrescan(IndexScanDesc scan, ScanKey keys, int nkeys,
						  ScanKey orderbys, int norderbys);
extern int64 sift_amgetbitmap(IndexScanDesc scan, TIDBitmap *tbm);
extern bool sift_amgettuple(IndexScanDesc scan, ScanDirection dir);
extern void sift_amendscan(IndexScanDesc scan);

typedef enum SiftPushdown
{
	SIFT_PUSHDOWN_OFF,
	SIFT_PUSHDOWN_ON,			/* when the planner's estimate says it is cheaper */
	SIFT_PUSHDOWN_FORCE			/* whenever a bitmap path exists */
} SiftPushdown;

extern PGDLLIMPORT int sift_filter_pushdown;

extern void sift_pushdown_init(void);

extern PGDLLIMPORT const CustomPathMethods sift_fallback_path_methods;
extern PGDLLIMPORT const CustomScanMethods sift_fallback_plan_methods;

typedef struct DocCursor
{
	Tuplesortstate *sort;
	SiftKey		key;			/* of the doc last returned */
	uint16		dl;
	uint32		nterms;
	SiftTermFreq *terms;		/* point into the sorted doc, valid until the next call */
	uint32		maxterms;
	bool		any;
} DocCursor;

typedef struct DocText
{
	bool		snapshot;		/* a snapshot is pushed: the text of the docs of a batch may be out of line, and a worker has none */
	uint32		batch_left;		/* the docs the snapshot serves still */
	Relation	index;
	Relation	heap;
	IndexInfo  *info;
	EState	   *estate;
	TupleTableSlot *slot;
	IndexFetchTableData *fetch;
	SiftAnalyzer *an;
	SiftDocKeys keys;
	BlockNumber nblocks;
	bool		settle;			/* a row missed waits for the writers of the table first, once (doctext_fetch) */
	/* a table whose rows lie in an order of their own: the texts of the next docs read in that order (sift_doctext_prime), and handed out in the order of the docs */
	MemoryContext wcx;
	SiftKey    *wkey;
	text	  **wtext;
	uint64	   *wukey;
	bool	   *whas_ukey;
	uint32		nwin;
	uint32		wpos;
	uint32		wmax;			/* the docs of the next window: it doubles while the texts of a window take less than half of what they may, and halves when they take more */
} DocText;

#endif
