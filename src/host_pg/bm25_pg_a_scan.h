/*
 * host_pg/bm25_pg_a_scan.h - Shared CScanPg state and helpers for BM25 scan/fb.
 */
#ifndef SIFT_BM25_PG_A_SCAN_H
#define SIFT_BM25_PG_A_SCAN_H

#include "host_pg/bm25_pg_a.h"
#include "utils/sortsupport.h"

#include "bm25/eval/int.h"
#include "bm25/ffi.h"

typedef enum SiftBm25ColKind
{
	COL_VAR,					/* heap column attno (0: whole row, < 0: system column) */
	COL_SCORE,
	COL_MAX_SCORE,
	COL_COUNT
} SiftBm25ColKind;

typedef struct SiftCol
{
	SiftBm25ColKind kind;
	int			attno;
	int			gidx;			/* SIFT_MODE_COUNT: index into gcol[] for COL_VAR */
} SiftCol;

/* Heap pages of an unordered scan read ahead, and the gap from the previous page that is worth a read of its own */
#define PREFETCH_PAGES	16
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
#include "utils/tuplestore.h"

typedef struct Bm25aWrapState
{
	CustomScanState css;
	void	   *rs;
	TupleTableSlot *(*next_cb) (void *);
} Bm25aWrapState;

typedef struct CScanHead
{
	SiftIndexState *st;
	SiftPlan   *plan;
	SiftFilter *filter;
	SiftFilter *kfilter;
	SiftRanker *rank;
	SiftMatchIter *it;
	SiftHitSpill *ktie_in;
	SiftHitSpill *kties;
	Relation	heap;
	Relation	index;
	TupleTableSlot *heapslot;
	void	   *kcache_rs;
	MemoryContext cxt;
	MemoryContext tmpcx;
	MemoryContext kcx;
	float4	   *group_floor;
	void	   *vis_ptr;
	void	   *par_ptr;
	void	   *bitmap;
	void	   *quals;
	void	   *attr_ptr;
	bool		(*vcb) (void *, ItemPointer, bool, text **);
	void	   *varg;
	int			ncols;
	int			ngcols;
	int			nkeys;
	int			nattr;
	int			nattr_base;
	bool		vis_open;
	bool		has_attr_param;
	bool		heap_is_pg_heap;
	bool		kincluded;
	int			gcol[SIFT_ATTR_MAXCOLS];
	int			ahead_pos;
	int			ahead_n;
	BlockNumber ahead_blk;
	bool		ahead_done;
	SiftPageMatch ahead[PREFETCH_PAGES];
} CScanHead;

typedef struct CScanPg
{
	CScanHead	hd;
	CustomScanState *node;
	bool		heap_opened;
	IndexInfo  *iinfo;
	TupleTableSlot *loadslot, *rowslot;
	List	   *queries, *semi;
	bool	   *query_any;
	ExprState  *cuts, *secure_expr;
	ExprState **attr_param;
	Oid		   *attr_ptype;
	SiftCol    *col;
	AttrNumber	gattno[SIFT_ATTR_MAXCOLS];
	Oid			gtype[SIFT_ATTR_MAXCOLS];
	ExprState **keyexpr;
	SortSupportData *keysort;
	int16	   *keylen;
	Oid		   *keytype;
	int		   *keyinclude;
	bool	   *keybyval;
	SiftVis		vis;
	SiftPar		par;
	Datum	   *kkey;
	bool	   *knull;
	Size		kbytes;
	int			nclause;
	ExprState **fb_doc, **fb_query;
	bool	   *fb_any;
	Oid		   *fb_index;
	SiftAnalyzer **fb_an;
	SiftQuery **fb_q;
	Tuplestorestate *fb_rows;
	TableScanDesc fb_scan;
	TupleTableSlot *fb_saved_slot;
} CScanPg;

extern SiftStatus bm25a_cscan_exec_leaf_try(CustomScanState *node, Oid idxoid, CScanPg *h, TupleTableSlot *(*ncb) (void *), TupleTableSlot *(*ecb) (void *), bool *epq_out, TupleTableSlot **sl_out, SiftErrBuf *err);
extern void bm25a_csc_init_cols(CScanPg *h, CustomScan *cs, int mode);
extern TupleTableSlot *bm25a_csc_fill_slot(CScanPg *h, float4 sc, float4 max_sc);
extern bool bm25a_csc_ranked_vis(CScanPg *h, ItemPointer tid);
extern bool bm25a_csc_verify_kept(void *arg, ItemPointer tid, bool wd, text **doc);
extern bool bm25a_csc_group_verify(void *arg, ItemPointer tid, bool wd, text **doc, int64 *ks, uint8 *nm);

#endif
