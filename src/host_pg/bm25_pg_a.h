#ifndef SIFT_BM25_PG_A_H
#define SIFT_BM25_PG_A_H
#include "host_pg/ffi_pg.h"
#include "nodes/pathnodes.h"
#include "bm25/analyze/analyze.h"
#define PG_TRY_LEAF(err, body) \
	do { SiftStatus _st; SIFT_HOST_TRY((err), _st) { body; } SIFT_HOST_CATCH(); return _st; } while (0)
typedef struct Bm25aCall
{
	void *p[8];
	uint64 u[6];
	int64 i[6];
	double f[4];
	bool b[4];
} Bm25aCall;
typedef struct Bm25aScanKey
{
	AttrNumber attno;
	uint16 strategy;
	bool is_null;
	Datum arg;
} Bm25aScanKey;
typedef struct Bm25aIndexInfo
{
	Oid relid, heap_relid;
	int nkeyatts, natts;
	bool is_unique, nulls_not_distinct, is_valid, is_ready, has_pred, is_sift_am;
	uint8 relkind;
	bool positions;
	int analyzer_kind, build_segments;
	float4 k1, b;
} Bm25aIndexInfo;
typedef struct Bm25aDocTextState
{
	bool snapshot;
	uint32 batch_left;
	BlockNumber nblocks;
	bool settle, has_window;
	uint32 nwin, wpos, wmax;
} Bm25aDocTextState;
typedef struct Bm25aDirMeta
{
	uint32 version;
	int nsegs;
	uint32 meta_flags;
	bool layout_differs;
} Bm25aDirMeta;
typedef struct Bm25aLexRes
{
	int status, len;
} Bm25aLexRes;
typedef struct Bm25aFuncArgs
{
	int nargs;
	bool isnull[6];
	Datum vals[6];
	Oid arg0_type, collation;
	MemoryContext fn_mcxt;
	void *fn_extra, *rsinfo;
	bool arg0_is_const;
} Bm25aFuncArgs;
typedef struct Bm25aSupportInfo
{
	int kind;
	Oid funcid;
	bool is_match_func, is_match_idx_func, is_join, has_root;
	PlannerInfo *root;
	Node *arg0, *arg1, *arg2;
	int var_relid;
	bool arg1_is_nonnull_const, arg2_is_const;
	Oid arg2_oid;
	bool idx_matches_am_single;
	Oid idx_oid, idx_collation;
} Bm25aSupportInfo;
typedef struct Bm25aSharedInfo
{
	int nparticipants;
	Size budget, scan_budget, resident_budget;
	int unique_partitions;
	bool f21;
	int nworkers_launched;
	double reltuples, indexed;
	int peak_kb;
} Bm25aSharedInfo;
typedef struct BuildStorage
{
	void *fs, *arena, *ref_p, *cut_ptr, *seg_ptr;
	Size budget;
	int npart;
	bool f21;
} BuildStorage;
extern void bm25a_build_storage(const void *shared, BuildStorage *out);
typedef struct Bm25aRangesInfo
{
	int seg_gen;
	bool closed;
	int nruns, nsegs, nranges, writers;
	bool stream, external_fst;
	Size writer_mem;
	uint64 fst_estimate;
	bool is_worker;
	int worker_num;
} Bm25aRangesInfo;
typedef struct Bm25aVarlenaInfo
{
	int kind, raw_size, ext_size, codec;
	Oid toast_relid, toast_valueid;
	const uint8 *data_ptr;
	int data_len;
} Bm25aVarlenaInfo;
typedef struct Bm25aCScanPlanInfo
{
	Oid indexoid, heapoid;
	int mode;
	int64 k, late_rows;
	double gate, gate_to;
	bool ties;
	int group_id;
	bool secure;
	int nqueries, nattrs, nsemi, nkeys, ncols, ngcols;
	bool has_quals, has_cuts, has_bitmap, has_param_attrs, explain_only;
} Bm25aCScanPlanInfo;
typedef struct Bm25aColDesc
{
	int kind, attno, gidx;
} Bm25aColDesc;
typedef struct Bm25aHybridBatch
{
	int n;
	bool has_score;
	const uint64 *tid, *live;
	const uint8 *col_tag;
	const bool *col_isnull;
	const char *const *col_s;
	const uint32 *col_slen;
} Bm25aHybridBatch;
typedef struct SiftBuildParLayoutC
{
	Size participants, partitions, unique_offset, parts_offset, spool_offset, spool_budget, queue_offset, shared_size, budget, resident_budget;
} SiftBuildParLayoutC;
extern SiftStatus bm25a_rs_own_try(MemoryContext cx, void *p, void (*d) (void *), void **o, SiftErrBuf *e);
extern SiftStatus bm25a_run_in_subxact_try(void (*cb) (void *), void *arg, bool *had_err, SiftErrBuf *e);
extern Oid bm25a_rel_must_exist(Oid r);
extern bool bm25a_relid_is_sift_table(Oid r);
extern SiftStatus bm25a_leaf_sys(int op, Bm25aCall *a, SiftErrBuf *err);
extern SiftStatus bm25a_leaf_doc(int op, Bm25aCall *a, SiftErrBuf *err);
extern SiftStatus bm25a_leaf_uniq(int op, Bm25aCall *a, SiftErrBuf *err);
extern SiftStatus bm25a_leaf_funcs(int op, Bm25aCall *a, SiftErrBuf *err);
extern SiftStatus bm25a_leaf_build(int op, Bm25aCall *a, SiftErrBuf *err);
extern SiftStatus bm25a_leaf_extract(int op, Bm25aCall *a, SiftErrBuf *err);
extern SiftStatus bm25a_leaf_ranges(int op, Bm25aCall *a, SiftErrBuf *err);
extern SiftStatus bm25a_leaf_cscan(int op, Bm25aCall *a, SiftErrBuf *err);
extern SiftStatus bm25a_leaf_fb(int op, Bm25aCall *a, SiftErrBuf *err);
extern SiftStatus bm25a_leaf_facet(int op, Bm25aCall *a, SiftErrBuf *err);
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
#define PREFETCH_PAGES	16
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
