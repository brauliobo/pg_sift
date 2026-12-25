/*
 * host_pg/bm25_pg_a_scan.h - Shared CScanPg state and helpers for bm25_pg_a_{scan,fb}.c.
 */
#ifndef SIFT_BM25_PG_A_SCAN_H
#define SIFT_BM25_PG_A_SCAN_H

#include "host_pg/bm25_pg_a.h"
#include "bm25/cscan/int.h"
#include "bm25/eval/int.h"
#include "utils/sortsupport.h"
#include "utils/tuplestore.h"

typedef struct Bm25aWrapState
{
	CustomScanState css;
	void *rs;
	TupleTableSlot *(*next_cb) (void *);
} Bm25aWrapState;

typedef struct KeyedPage
{
	BlockNumber blk;
	int hint;
	uint64 live[SIFT_OFFMASK_WORDS];
	SiftAttrBlock *attrs;
	uint8 *rows;
} KeyedPage;

typedef struct CScanPg
{
	CustomScanState *node;
	Relation heap, index;
	bool heap_opened;
	IndexInfo *iinfo;
	TupleTableSlot *heapslot, *loadslot, *rowslot;
	MemoryContext cxt, tmpcx, kcx;
	List *queries, *semi;
	bool *query_any;
	ExprState *quals, *cuts, *secure_expr;
	SiftAttrTest *attr;
	int nattr, nattr_base;
	ExprState **attr_param;
	Oid *attr_ptype;
	float4 *group_floor;
	PlanState *bitmap;
	SiftCol *col;
	int ncols, ngcols;
	int gcol[SIFT_ATTR_MAXCOLS];
	AttrNumber gattno[SIFT_ATTR_MAXCOLS];
	Oid gtype[SIFT_ATTR_MAXCOLS];
	int nkeys;
	ExprState **keyexpr;
	SortSupportData *keysort;
	int16 *keylen;
	Oid *keytype;
	int *keyinclude;
	bool *keybyval;
	SiftIndexState *st;
	SiftPlan *plan;
	SiftFilter *filter, *kfilter;
	SiftRanker *rank;
	SiftMatchIter *it;
	bool (*vcb) (void *, ItemPointer, bool, text **);
	void *varg;
	SiftVis vis;
	bool vis_open;
	SiftPar par;
	SiftPageMatch ahead[PREFETCH_PAGES];
	int ahead_pos, ahead_n;
	BlockNumber ahead_blk;
	bool ahead_done;
	Datum *kkey;
	bool *knull, kincluded;
	KeyedPage kcache;
	SiftHitSpill *ktie_in, *kties;
	Size kbytes;
	int nclause;
	ExprState **fb_doc, **fb_query;
	bool *fb_any;
	Oid *fb_index;
	SiftAnalyzer **fb_an;
	SiftQuery **fb_q;
	Tuplestorestate *fb_rows;
	TableScanDesc fb_scan;
	TupleTableSlot *fb_saved_slot;
} CScanPg;

extern SiftStatus bm25a_cscan_exec_leaf_try(CustomScanState *node, Oid idxoid, CScanPg *h, TupleTableSlot *(*ncb) (void *), TupleTableSlot *(*ecb) (void *), bool *epq_out, TupleTableSlot **sl_out, SiftErrBuf *err);
extern SiftStatus bm25a_cscan_start_op_try(int op, CScanPg *h, int mode, int64 k, bool ties, int nkeys, bool need_max, bool (*vcb) (void *, ItemPointer, bool, text **), void *varg, bool *empty_io, bool *nh_out, float4 *ms_out, double *pd_out, Bm25aScanStats *st_out, SiftErrBuf *err);

extern void bm25a_csc_init_cols(CScanPg *h, CustomScan *cs, int mode);
extern TupleTableSlot *bm25a_csc_fill_slot(CScanPg *h, float4 sc, float4 max_sc);
extern bool bm25a_csc_ranked_vis(CScanPg *h, ItemPointer tid);
extern bool bm25a_csc_verify_kept(void *arg, ItemPointer tid, bool wd, text **doc);

#endif
