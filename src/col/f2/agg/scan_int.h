#ifndef SIFT_COL_F2_AGG_SCAN_INT_H
#define SIFT_COL_F2_AGG_SCAN_INT_H
#include "postgres.h"
#include "agg/ffi.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/scan/int.h"
#include "col/granule/filter.h"
typedef SiftAggDocCacheEntry AggDocCacheEntry;
typedef struct AggMapLayout
{
	int			group_leaf;
	const int64 *len_ptr;
	SiftArrayLayout lay;
} AggMapLayout;
#define SIFT_AGG_MAX_MAP_LAYOUTS	8
typedef struct AggCol
{
	int			leaf;
	int			attno;
	int			scale;
	bool		json;
	bool		jtype;			/* json: the column is the JSON type of the key (SiftAggCol.jtype), not its value */
	bool		jsonb_cast;		/* json: SiftAggCol.jsonb_cast, a value of the exception that is no number raises */
	bool		jint;			/* json: SiftAggCol.jint, the integer cast of the text of an integer leaf */
	uint8		jbase;			/* jtype: the SIFT_COLTAG_* of a row that holds a value of the leaf (a number, a string, a boolean) */
	Oid			typid;
	SiftAggClass cls;
	bool		nan_ok;			/* a numeric whose every use is the argument of an aggregate that folds a NaN (sift_agg_agg_takes_nan) */
	SiftVec		vec;
	void	   *buf;			/* owned SIFT_VEC_ALIGN buffer (vec.data borrows ColView when zero-copy) */
	uint64		valid[SIFT_VEC_WORDS];
	uint64		nan[SIFT_VEC_WORDS];
	bool		key_only;		/* a key and no argument: a numeric/uuid key can stay native (datum.c) */
	uint8		dict_caps;		/* AGG_DCAP_* bits from every consumer of this column */
	SiftKeyDict kdict;			/* the dictionary of the batch (prefix is SiftGranuleDict) and its part gen */
	const SiftColDef *def;		/* a DATUM column: its head leaf (the leaves after it that its value is made of are lane columns) */
	int16		typlen;			/* a DATUM column: the length and the passing of its type */
	bool		typbyval;
	bool		bare;			/* is_table, and the cell holds the bare bytes of the value (sift_f2_type_bare_bytes), not its datum image */
	bool		is_table;		/* the leaf is a cell of a sift_table: the datum of the attribute, not the bytes a sift_col index or the path of a document holds */
	bool		lane;			/* a leaf the datum of the column before it is made of: it is decoded with that one, and has no vector of its own */
	bool		member_key;		/* lane: the #key leaf of a map member, decoded as dictionary codes when available */
	uint8		stage;			/* AggStage: earliest execution stage that needs this column */
	int			jmember;		/* SiftAggCol.jmember: the column reads a member of a document by a path (col/f2/agg/member.c) */
	const AggMember *member;		/* jmember: the member it reads (of a path the index declares, the column's own leaf holds it) */
	const SiftGranuleDict *member_dict;	/* last dict resolved for member->name */
	uint64		member_dict_gen;	/* AggScan.batch_gen when member_dict was resolved */
	uint32		member_code;	/* resolved dict code in member_dict, UINT32_MAX if absent */
	uint64		gates;			/* bit f - 1: an aggregate with FILTER clause f takes the column (SiftAggCall.fclause) */
	bool		fcol_used;		/* a FILTER clause reads this column (gated by preceding conjuncts in gate_raises) */
	bool		ungated;		/* something else reads the column on every row the batch quals keep: a key, an aggregate with no FILTER, a derivation */
	uint64		fclause_reads;	/* bit f: FILTER clause f reads this column directly */
	bool		non_filter_use;	/* true when a non-FILTER consumer (WHERE/JOIN/GROUP/agg/derived) reads this column */
} AggCol;
typedef struct AggBin AggBin;
struct SiftAggScan
{
	const SiftAggSpec *spec;
	SiftAggGroup *group;
	SiftAggRows *rows;			/* a row Top-N: the kept rows go here instead of the group */
	SiftAggBatchFn emit;			/* where the batches go instead of the group: the engine of a participant of a parallel run */
	void	   *emit_arg;
	SiftAggGroup *into;			/* the group of the participant emit folds the batches of the morsel into: its FILTERs say the rows of a filtered argument (NULL: none) */
	SiftAggScanStats *stats;
	SiftAggVet	vet;
	Relation	rows_rel;		/* where a row whose member the leaves cannot answer is read again by its address: the heap of an index, or the sift_table */
	Snapshot	rows_snap;
	SiftAggVet	reread;			/* the fetch of those rows, begun at the first (sift_f2_agg_member_end ends it) */
	bool		members;		/* a column reads a member its leaves may not answer (of a map, or the integer cast of a float8 leaf): the batches keep the addresses of their rows */
	SiftAggPreagg *preagg;		/* the cubes of the granules a part keeps (col/f1/preagg/preagg.h) */
	int			ncols;
	int			cols_cap;
	AggCol	   *cols;
	const SiftVec *scope_member;
	SiftVec   **keyvec;
	SiftVec   **argvec;
	int			nbins;
	AggBin	   *bins;
	int			nderived;
	SiftAggDerived  *derived;
	bool		is_table;		/* the host is a sift_table: the cells of its leaves are the datum of the attribute */
	Relation	host;			/* the index, or the sift_table, the scan reads: the columns of the quals the keys do not say are those of its input */
	SiftAggBq   *bq;				/* those quals (SiftAggSpec.vqual), run over every batch */
	SiftAggBq   *bq_uncast;		/* those of them that convert no value of a JSON key that can raise: the rows PostgreSQL keeps before the cast of the others runs (NULL: none) */
	SiftBatchSel bs;
	uint64		read_again[SIFT_VEC_WORDS];	/* the rows of the batch whose value of a JSON key the leaf could not hold, read from the payload of its exception */
	MemoryContext cx;			/* what the setup of the scan allocates, deleted by sift_f2_agg_scan_end */
	MemoryContext batch_cx;
	uint32		shortcuts;		/* the SC_* ways past the rows of the scan the statement may take (col/f2/agg/scan.c), decided once it is set up */
	bool		count_only;
	bool		minmax_only;	/* every aggregate is a MIN or MAX of an integer column and nothing else is asked: the zones of a part answer it */
	const SiftPartDesc *visible_part;	/* the part whose rows part_offer found all-visible: its batches are not vetted */
	AggVisMap	vis;
	AggColStat  *stat;			/* an ungrouped aggregate of integer columns: the totals of the parts it has read whole */
	const SiftColDef *defs;		/* the leaves of the index or table, by id */
	struct SiftAggStarRun *star;	/* the dimensions of a star join (NULL: none) */
	SiftAggPipe *pipe;			/* the dimensions of a star join (agg/accumulator.h) */
	const int  *first;			/* the first leaf of each attribute of the host */
	SiftVec   **fact;			/* the vectors of the columns, for the pipe, and for a row Top-N the heap addresses of the rows (tidvec) after them */
	SiftVec		tidvec;
	const SiftClause *gate;		/* an arm of a pass over the union of the keys of its arms: the rows it takes */
	bool		shared_batch;	/* true when cur_batch->views is shared across multiple arms in a cohort */
	const SiftScopeRouter *router;	/* a scan for the facts of one scope key: the granules the summary of the scope does not name for it are not read (f2_scope_route.h) */
	bool		all_visible;	/* the run of granules being read is of a frozen part with no deletion: its rows need no look at the heap */
	bool		plan_fenced;	/* the visibility fence starts from the manifest the leader planned the units at (SiftParPartRef.manifest_ver) */
	IndexScanDesc scan;			/* a scan that is begun apart from its run (sift_agg_scan_begin) */
	SiftStoreScan *store_scan;	/* the same for a sift_table, which has no index to scan */
	bool		unsatisfiable;	/* a sift_table whose quals no row satisfies */
	int		   *leaves;
	int			nleaves;
	SiftAggRecheck recheck;		/* a fold: whether the heap keeps a row the stored values could not decide */
	void	   *recheck_arg;
	int			nstore;			/* a fold: the columns that are a column of the index; the others (the score) are the caller's */
	SiftAggFoldCol *pub;
	SiftClause *gate_clause;	/* the FILTER clauses of the statement when a column that can raise is read under them only: a row raises when one of its gates keeps it (NULL: none) */
	bool		has_gated_args;	/* true when gate_clause can skip filling FILTER-only ARG columns */
	uint64		fclause_provable;	/* bit f: FILTER clause f can be proven TRUE per granule from zones */
	uint64		batch_filter_all_true;	/* bit f: FILTER clause f is proven TRUE for every row in cur_batch */
	const SiftF2Batch *cur_batch;	/* active batch during sift_f2_agg_sink (provides deferred leaf/elem loaders) */
	uint64		batch_gen;		/* monotonic per-granule generation invalidating pointer-keyed caches */
	AggDocCacheEntry *doc_cache;	/* per-slice (tid, att) doc reread cache in batch_cx */
	int			doc_cache_n;
	int			doc_cache_cap;
	uint64		doc_cache_last_tid;
	bool		doc_cache_has_tid;
	const ColView *map_lay_views;	/* granule views pointer for cached SiftArrayLayouts */
	int			map_lay_n;
	AggMapLayout map_lay[SIFT_AGG_MAX_MAP_LAYOUTS];
	MemoryContext map_lay_cx;
	struct SiftAggParScan *par;	/* the granules of the scan that the compute threads of the backend fold (agg/par/ffi.h) */
	struct SiftAggPinRun *pin;	/* the same for the statements of par/pinrun.h */
	SiftF2GranCounts grans;		/* the granules of the index scan, added to stats after each pass and morsel */
	uint64		grans0;			/* stats->grans when scan began, to count scanned units without preagg */
};
typedef struct SiftAggScan AggScan;
extern void sift_f2_agg_batch_prove_filters(AggScan *s, const SiftF2Batch *b);
extern void sift_f2_agg_scan_setup(AggScan *s, const SiftColDef *defs, const int *first, struct SiftAggStarRun *star);
extern void sift_f2_agg_scan_end(AggScan *s);
extern bool *sift_f2_agg_dict_leaves(const AggScan *s);
extern bool sift_f2_agg_part_dict_offer(void *arg, const SiftPartDesc *d, const SiftGranuleDict *dicts);
extern void sift_f2_agg_configure_scan(AggScan *s, IndexScanDesc scan, Relation index, const SiftColPrune *zones, int nzones, bool *dict_leaves, bool (*part_sink) (void *, const SiftPartDesc *, bool, bool *));
extern void sift_f2_agg_sink(void *arg, const SiftF2Batch *b);
extern const SiftColPrune *sift_f2_agg_zone_tests(const SiftAggSpec *spec, Relation host, const struct SiftAggStarRun *star, int *n, SiftAggScanStats *stats);
extern void sift_f2_agg_ext_preds(const SiftAggSpec *spec, Relation rel, const SiftColSchema *schema, const int *first, SiftColPred **out, int *nout);
extern void sift_f2_agg_flush_grans(AggScan *s);
extern void sift_f2_agg_derive_columns(AggScan *s);
extern void sift_f2_agg_bin_keys(AggScan *s, const SiftBatchSel *bs);
extern uint16 sift_f2_agg_vet_slice(AggScan *s, const SiftPartDesc *part, const uint64 *live, const uint64 *tid, SiftVetWhy why, int off, int n);
extern void sift_f2_agg_fold_slice(AggScan *s, const ColView *views, const float4 *score, const uint64 *tid, uint64 part_gen, int off, int n);
extern bool sift_f2_agg_batch_visible(const AggScan *s, const SiftF2Batch *b);
extern void sift_f2_agg_ensure_col_leaves(AggScan *s, int i, const uint64 *mask, bool count_payload);
extern void sift_f2_agg_fill_one_col(AggScan *s, int i, const ColView *views, const uint64 *tid, const float4 *score, uint64 part_gen, int off, int n, const uint64 *mask, int active, uint64 ***raises);
extern bool sift_f2_agg_fold_prepare(AggScan *s, const ColView *views, const float4 *score, const uint64 *tid, uint64 part_gen, int off, int n);
extern void sift_f2_agg_refuse_nans(const AggScan *s);
extern bool sift_f2_index_datum(const SiftColDef *def, Oid typid, int16 typlen, bool typbyval, const ColView *head, int r, MemoryContext cx, Datum *d);
extern bool sift_f2_table_datum(const SiftColDef *def, Oid typid, int16 typlen, bool bare, const ColView *cv, int r, MemoryContext cx, Datum *d);
#include "agg/ext.h"
#include "agg/star/ffi.h"
#include "agg/vec.h"
#include "nodes/nodeFuncs.h"
#include "port/pg_bitutils.h"
#include "col/f2/f2.h"
#include "col/f2/journal.h"
#include "access/tableam.h"
#include "executor/executor.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/float.h"
#include "utils/fmgroids.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "core/cachebudget.h"
#include "col/f2/meta.h"
#include "col/ffi.h"
#include "col/f2/part/ffi.h"
#include "core/pg.h"
StaticAssertDecl(SIFT_AGG_XELEM_COLS <= SIFT_F2_PULL_MAX_CHILD, "an element column is a child leaf of the pull");
typedef struct UnCol
{
	int			leaf;
	SiftAggClass cls;
	bool		month;			/* the month of the date, which PostgreSQL finds through timestamptz and the zone of the session: a date is asked of it once while it holds its slot */
	bool		json;			/* the leaf of a key of a jsonb document: a row that holds a value of another JSON type than the leaf's has it as the payload of an exception */
	bool		jtype;			/* the column is jsonb_typeof(doc -> 'key') as text */
	uint8		jbase;			/* jtype: the SIFT_COLTAG_* of a row that holds a value of the leaf */
	Oid			typid;			/* json: the type the statement reads the value as (the `->` text or its cast) */
	bool		jint;			/* json: SiftAggCol.jint, the integer cast of the text of an integer leaf */
	bool		read;			/* the statement reads the column itself; it may be only the source of a test of the elements */
	bool		jsonb_cast;		/* json: SiftAggCol.jsonb_cast, the cast of the jsonb of the value */
	AttrNumber	heap_att;
	const char *key;
	int			keylen;
	bool		member;			/* a member of a document read by a path (SiftAggCol.jmember), converted as the statement does */
	int			map;			/* member: 1 + the map among those of the pull whose member it is, the leaf of the column its lengths; 0: a path the index declares, the leaf of its values */
	List	   *path;			/* member: the keys from the document of heap_att to the member, key the last */
	bool		length;			/* member: jsonb_array_length of the list whose group is the leaf (path: the keys to the list) */
	bool		ileaf;			/* member: a path whose leaf holds integers or booleans, which the pull reads as int64 (a map's values are floats) */
	const Const *numeric_match; /* member: jsonb_eq with an exact integer constant on a float8 leaf */
	int			mask;			/* 1 + the key-presence mask of the pull (SiftF2PullMask) the column is: whether the document has the key of the leaf, 1 or 0; 0: a column of values */
	bool		nan_refused;	/* a numeric column one of whose uses folds no NaN (sift_agg_vec_takes_nan): a NaN of a row the batch keeps is refused */
	uint64		key_dict_gen;	/* gcx_gen of cached dict resolution for map member key */
	const SiftGranuleDict *key_dict;
	uint32		key_code;		/* resolved dict code for UnCol.key, UINT32_MAX if absent */
} UnCol;
typedef SiftAggDocCacheEntry UnDocCacheEntry;
typedef struct UnMap UnMap;
typedef struct UnStream
{
	const SiftAggXElem *el;
	int			nchild;			/* the element columns of the pull and how each is decoded */
	int			child_slot[SIFT_AGG_XELEM_COLS];	/* element slot of each pull child */
	SiftVecType ctype[SIFT_AGG_XELEM_COLS];
	SiftVecType etype[SIFT_AGG_XELEM_COLS];	/* the columns of the element as the pairs and the tests read them */
	AttrNumber	heap_att;		/* the array column of the table */
	ExprState  *arr;			/* the array of a row of the heap when it is an expression (SiftAggExt.elem_array), else NULL: the column heap_att */
	int16		typlen;
	bool		typbyval;
	char		typalign;
	SiftAggRecFn *rec;
} UnStream;
typedef struct UnElemMat
{
	SiftStrView *dict_sv;
	SiftStrView *out;
	uint32		lo;
	uint32		hi;
	bool		has_range;
} UnElemMat;
typedef struct UnRun
{
	List *path_bounds;
	const SiftAggSpec *spec;
	const SiftAggExt *x;
	Relation	host;			/* the index, or the sift_table */
	bool		table;
	SiftAggScanStats *stats;
	SiftAggVet	vet;
	AggVisMap	vis;			/* fenced for an index: the map is trusted for the rows of the part of the batch while it is current */
	uint64		vis_part_gen;	/* part_gen of last part checked by sift_agg_vis_part_visible */
	bool		vis_part_set;
	bool		vis_part_ok;
	SiftAggStarRun *star;
	bool	   *stream_rejected;
	SiftAggRows *rows;
	SiftVec		tidv;
	SiftAggPipe *pipe;
	SiftBatchSel bs;
	SiftBatchSel obs;			/* the pairs of a call of emit_pairs */
	int			ncols;
	int			cols_cap;
	UnCol	   *cols;			/* dynamically sized [cols_cap] */
	int			nmasks;			/* the columns that are key-presence masks (UnCol.mask) */
	int			nel;			/* the columns of the element of the pairs (stream 0) */
	int			row_slot;		/* the slot of the number of the row of each pair, for an EXISTS over the elements (-1: none) */
	bool		eused[SIFT_AGG_XELEM_COLS];	/* the statement reads the column; the others are read for the values their leaf cannot hold */
	int			nst;
	UnStream	st[SIFT_AGG_XSTREAMS];	/* st[0]: the array of the pairs, or the first one the tests read */
	int			nmaps;
	int			maps_cap;
	UnMap	   *map;			/* dynamically sized [maps_cap] */
	EState	   *estate;			/* the quals of the table as a row of the heap is tested with them */
	ExprContext *econtext;
	TupleTableSlot *hrow;		/* the heap row the vet holds, in the virtual slot the node compiled the quals of the table for */
	ExprState  *hqual;
	SiftAggLateProbe *probe;		/* the expressions that read a member whose cast raised (SiftAggExt.late_probe) */
	SiftClause	where;
	bool		has_where;
	bool		where_flags;	/* the WHERE reads the flag of a test: a row whose array the leaves cannot hold has none, and is the heap's */
	bool		where_preds;	/* every qual of the table is a predicate of the pull: a granule whose zones say every row passes them needs none */
	bool		where_empty;	/* proven impossible: no fact row can satisfy the quals of the table and star keys */
	List	   *vqual_exact;	/* vqual clauses exactly enforced by ps.pred (map_preagg skips re-compiling them into eb.vq) */
	SiftClause	pre_vet;		/* necessary non-raising restrictions derived from vqual before heap visibility vetting */
	int			pv_col[SIFT_CLAUSE_MAX_PREDS];
	int			npv_cols;
	SiftVec   **wvecs;
	int		   *wcol;			/* the column of each vector the WHERE clause reads */
	SiftAggElemEval *eev;		/* the quals of the element of a lateral unnest */
	SiftAggBq   *bq;				/* the quals of the table no scan key says (SiftAggSpec.vqual), NULL: none */
	int			nbq;
	int			bqcol[SIFT_AGG_MAX_COLS];	/* the column of the batch each input of bq is */
	SiftVec		bqv[SIFT_AGG_MAX_COLS];
	SiftAggRowTests *tests;		/* the tests of the elements of a row (SiftAggExt.test), NULL without any */
	int			ntests;
	int			outer_slot[SIFT_AGG_XTESTS * SIFT_AGG_XCMPS];	/* the column of the batch each comparison of a test is with */
	AttrNumber	outer_att[SIFT_AGG_XTESTS * SIFT_AGG_XCMPS];	/* and its column of the heap */
	int			doc_slot[SIFT_AGG_XTESTS];	/* the column of the batch that is the presence of the document of a test (SiftAggXTest.doc_leaf), -1: none */
	ExprState  *heap_test[SIFT_AGG_XTESTS];	/* a jsonpath test: the call a row the leaves cannot hold is decided by */
	bool		flag_used[SIFT_AGG_XTESTS];	/* a FILTER of the statement reads the flag of the test */
	uint64	   *flag_valid[SIFT_AGG_XTESTS];
	int64	   *flag_data[SIFT_AGG_XTESTS];
	SiftVec		flagv[SIFT_AGG_XTESTS];	/* the flag of each row of the batch */
	uint64		held[SIFT_VEC_WORDS];	/* the rows of the batch the tests are decided for (those the layout holds) */
	uint64		failed[SIFT_VEC_WORDS];	/* of those, the ones that fail a test the statement keeps its rows by */
	uint64		raised[SIFT_VEC_WORDS];	/* the rows of the batch a cast of whose columns raises */
	uint64		heap[SIFT_VEC_WORDS];	/* the rows of the batch read from the heap: those whose array the index cannot hold, and the raised */
	uint64		yes[SIFT_AGG_XTESTS][SIFT_VEC_WORDS];
	uint64		known[SIFT_AGG_XTESTS][SIFT_VEC_WORDS];
	SiftUnEmit	em;
	SiftVec	   *fv;				/* [ncols]: the columns of the rows of a batch, those that are months computed or keys of a document with the values of their exceptions */
	void	  **jdata;			/* [ncols] */
	uint64	  **jvalid;			/* [ncols] */
	SiftF2Pull *pull;
	int64		reread_gran;	/* the granule of the pull (its granules read so far) of the last row read again from the heap: grans_reread counts each once */
	SiftF2PullSpec ps;
	int		   *pcol;			/* [ncols]: the column of the pull each column of the run is: itself, or the column of the shared pull of fused arms (arms.c) */
	Snapshot	snap;
	SiftUnPairs *pairs;			/* the plain unnest the compute threads fold: the pairs of the leader's own folds (par_plain) */
	uint32		pulled;			/* the batches of the index the pass has read */
	uint32		seen;			/* the batches of the first pass (0 in it): those of the batches again that it read have their rows of the heap and their counts in the groups already */
	uint32	   *pidx;
	uint32	   *eidx;
	MemoryContext bcx;			/* the columns of the rows of a batch */
	SiftMemTracker rmt;			/* a row read from the heap, taken apart (agg_unnest_heap_row): its array or document and the rows of its function, reset after each row */
	MemoryContext ccx;			/* a chunk of the elements of that row, at most SIFT_VEC_LEN, reset after each */
	SiftUnPairBuf hb;			/* cross-row pair accumulator for heap-reread rows */
	SiftKeyDict elem_kdict[SIFT_AGG_XSTREAMS][SIFT_AGG_XELEM_COLS];	/* SiftKeyDict wrapper (gen = 0) per stream for SVEC_DICT32 element vectors */
	MemoryContext mat_cx;		/* generation-scoped dict views and materialized element buffers */
	uint64		mat_gen;
	uint64		mat_reserved;
	SiftAggBudget *budget;
	UnElemMat	mat[SIFT_AGG_XSTREAMS][SIFT_AGG_XELEM_COLS];
	struct UnDictMap *dict_map;	/* dictionary-level derivation and LEFT JOIN mapping cache for SAGG_E_EACH* */
	uint32		parent_match_mask;	/* bit d set: parent_match[d][0..b->n-1] holds pre-probed dim row for parent */
	uint32	   *parent_match[SIFT_STAR_MAX_DIMS];
	uint32	   *parent_match_out[SIFT_STAR_MAX_DIMS];
	int			scope_col;		/* the column of the batch holding the scope member (spec->scope_weights), -1: none */
	struct UnXTest *xtest;		/* dict-bitmask SIMD evaluator for simple == / != element row tests */
	UnDocCacheEntry *doc_cache;	/* per-batch (tid, att) doc reread cache in bcx */
	int			doc_cache_n;
	int			doc_cache_cap;
	uint64		doc_cache_last_tid;
	bool		doc_cache_has_tid;
	const struct SiftTwoCoverage *two_cov;
	int			cov_date_col;
	uint64		cov_cache_gen;
	uint32		cov_cache_g;
	bool		cov_cache_valid;
	const struct SiftTwoGranCov *cov_cache_entry;
} UnRun;
extern void sift_f2_unnest_open(UnRun *u, const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, SiftAggScanStats *stats, SiftAggStarRun *star);
extern void sift_f2_unnest_batch(UnRun *u, const SiftF2ExtBatch *b);
extern void sift_f2_unnest_close(UnRun *u);
extern void sift_f2_unnest_scope_sink(void *arg, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args);
#include "col/f2/ffi.h"
#include "col/f2/preagg/ffi.h"
typedef struct TwoReqAttr
{
	int			raw_leaf;
	bool		is_str;
	Oid			typid;
} TwoReqAttr;
typedef struct TwoJExpr
{
	bool		is_jexpr;
	bool		pg_owned;
	int			idx;
	SiftAggPgExpr *pg;
	int			nin;
	int			in_dim[SIFT_AGG_MAX_COLS];
	int			in_idx[SIFT_AGG_MAX_COLS];
	Oid			in_typid[SIFT_AGG_MAX_COLS];
} TwoJExpr;
typedef struct TwoLookupKey
{
	int			dim;
	int			zleaf;
	const SiftZone *zones;
	bool		zones_done;
} TwoLookupKey;
typedef struct TwoPartBind
{
	struct TwoPartBind *next;
	int			cov_miss;
	double		score;
	bool		usable;
	bool		is_list;
	bool		elem_only;
	bool		has_dist;
	bool		reads_lookup;
	struct SiftDerivedListPart *derived;
	struct SiftPreaggStored *stored;
	const struct SiftDerivedRecord *record;
	const SiftPreaggPart *pp;
	int			cube;
	int			key_dim;
	int			cdim[SIFT_AGG_XELEM_COLS];
	uint64		gran_nn_mask;	/* mapped_notnull_elem_mask verified per granule via nn_check_cube */
	int			nn_check_cube;	/* cube in pp checked for non-null dims (-1: none) */
	uint16		nn_check_dim_mask;
	int			nn_meas;		/* >= 0: measure index for elem_notnull_cols, -1: none */
	int			attr_dim[SIFT_AGG_MAX_KEYS];	/* cube dim for STWO_KEY_ATTR, -1: zone/none */
	int			attr_zleaf[SIFT_AGG_MAX_KEYS];	/* physical leaf for zone-const STWO_KEY_ATTR */
	const SiftZone *attr_zones[SIFT_AGG_MAX_KEYS];
	bool		attr_zones_done[SIFT_AGG_MAX_KEYS];
	int			spine_attr_dim[SIFT_STAR_MAX_KEYS];
	int			spine_attr_zleaf[SIFT_STAR_MAX_KEYS];
	const SiftZone *spine_attr_zones[SIFT_STAR_MAX_KEYS];
	bool		spine_attr_zones_done[SIFT_STAR_MAX_KEYS];
	int			jattr_dim[SIFT_AGG_MAX_KEYS * 2];
	int			jattr_zleaf[SIFT_AGG_MAX_KEYS * 2];
	const SiftZone *jattr_zones[SIFT_AGG_MAX_KEYS * 2];
	bool		jattr_zones_done[SIFT_AGG_MAX_KEYS * 2];
	TwoLookupKey lookup[SIFT_STAR_MAX_DIMS];
	TwoLookupKey entity_key;
	int			mapped_zleaf;	/* physical leaf for mapped_raw_leaf, -1: none */
	const SiftZone *mapped_zones;
	bool		mapped_zones_done;
	bool		enum_used;		/* true when filter_ecol uses SIFT_PCUBE_ELEM_ENUM */
	uint64		enum_hash[SIFT_TWO_CELLS_MAX_AGGS];
	int			comp_cube;		/* companion filter cube index, -1: none */
	int			comp_filter_dim;
	int			comp_nn_meas;
	int			comp_dim_map[SIFT_PREAGG_MAX_DIMS];
	bool		comp_is_str;
	int64		filter_code[SIFT_TWO_CELLS_MAX_AGGS];	/* -1: unused, -2: absent from dict when comp_is_str */
	int			meas[SIFT_TWO_CELLS_MAX_AGGS];
	uint8		dist_mode[SIFT_TWO_CELLS_MAX_AGGS];
	int			dist[SIFT_TWO_CELLS_MAX_AGGS];
	bool		dist_str[SIFT_TWO_CELLS_MAX_AGGS];
	uint8		bin_mask[SIFT_TWO_CELLS_MAX_AGGS];
	const SiftZone *dist_zones[SIFT_TWO_CELLS_MAX_AGGS];
	bool		dist_zones_done[SIFT_TWO_CELLS_MAX_AGGS];
	SiftPreaggPredBind pbind;
	SiftPreaggElemBind eb;
	SiftKeyDict dict[SIFT_PREAGG_MAX_DIMS];
	SiftKeyDict ddict[SIFT_PREAGG_MAX_DIST];
} TwoPartBind;
typedef struct TwoCompIndex
{
	const SiftPreaggCubeDesc *cd;
	const SiftPreaggGran *gran;
	uint32		mask;
	int32	   *slots;
} TwoCompIndex;
typedef union TwoKeyValue
{
	SiftStrView str;
	uint64		words[2];
} TwoKeyValue;
typedef struct TwoSharedComp TwoSharedComp;
typedef struct TwoPreaggBatch TwoPreaggBatch;
typedef struct TwoSharedScan TwoSharedScan;
typedef struct TwoSpineProbeEntry TwoSpineProbeEntry;
typedef struct TwoSpineState
{
	struct TwoHash *hash;
	TupleTableSlot *probe_slot;
	ExprContext *spine_cx;
	ExprState  *spine_expr[SIFT_AGG_MAX_KEYS];
	int			lookup_leaf[SIFT_STAR_MAX_DIMS];
	uint32		lookup_expand;
	const SiftStarDim *entity_star;
	int			entity_raw_leaf;
	int			attr_raw_leaf[SIFT_AGG_MAX_KEYS];
	int			spine_attr_raw_leaf[SIFT_STAR_MAX_KEYS];
	bool		filter_is_str[SIFT_TWO_CELLS_MAX_AGGS];
	const char *filter_str[SIFT_TWO_CELLS_MAX_AGGS];
	uint32		filter_len[SIFT_TWO_CELLS_MAX_AGGS];
	int64		filter_int[SIFT_TWO_CELLS_MAX_AGGS];
	MemoryContext batch_cx;
	TwoKeyValue const_key[SIFT_AGG_MAX_KEYS];
	uint32		const_valid;
	int			njexpr;
	TwoJExpr	jexpr[SIFT_AGG_MAX_KEYS];
	int			key_jexpr[SIFT_AGG_MAX_KEYS];
	int			spine_jexpr[SIFT_STAR_MAX_KEYS];
	int			njattr;
	TwoReqAttr	jattr[SIFT_AGG_MAX_KEYS * 2];
	bool		spine_depends_expand;
	bool		spine_cache_ok;
	uint8		spine_key_type[SIFT_STAR_MAX_KEYS];
	MemoryContext probe_cache_cx;
	TwoSpineProbeEntry *probe_cache;
	int64	   *probe_rows;
	uint32		probe_rows_n;
	uint32		probe_rows_cap;
} TwoSpineState;
typedef struct TwoPullProgress
{
	uint64		grans0;
	bool		used_fallback;
	bool		gran_bailed;
} TwoPullProgress;
typedef struct TwoStarIn
{
	const void *src;
	int			nsrc;
	const int64 *vals;
	uint16		n;
} TwoStarIn;
typedef struct TwoPreaggCtx
{
	struct TwoGranSet *served;
	UnRun	   *u;
	const SiftAggSpec *outer_spec;
	SiftAggGroup *outer_group;
	const SiftTwoCellsPlan *plan;
	const SiftTwoExtPlan *ext;
	const SiftAggSpec *inner_spec;
	SiftAggElemEval *eev;
	uint64		eev_cols;
	int			range_dim;
	int			range_leaf;
	int			month_leaf;
	int64		cal_stride;
	Oid			cal_typid;
	bool		cal_date_source;
	bool		use_vq_cells;
	bool		use_month_cells;
	bool		has_const_month;
	int64		const_month;
	bool		has_period_row;
	uint32		period_row;
	uint32		lookup_row[SIFT_STAR_MAX_DIMS];
	uint32		lookup_dim_mult[SIFT_STAR_MAX_DIMS];
	SiftPreaggFilterDim fdims[SIFT_STAR_MAX_DIMS];
	int			nfdims;
	uint64		lookup_mult;
	int			rpay[SIFT_AGG_MAX_KEYS];
	SiftVec		rvec[SIFT_AGG_MAX_KEYS];
	uint64	   *rvalid[SIFT_AGG_MAX_KEYS];
	SiftPredSet *psets;
	uint32	   *match_rows;
	uint32		match_cap;
	SiftVec		ev[SIFT_AGG_XELEM_COLS];
	SiftVec		kv_buf[SIFT_AGG_MAX_KEYS];
	SiftVec	   *keyvec[SIFT_AGG_MAX_KEYS];
	SiftVec		dv;
	SiftVec	  **argvec;
	int64	   *dvals;
	uint32		dvals_cap;
	AggAcc	   *acc;
	MemoryContext pcx;
	MemoryContext part_cx;
	MemoryContext payload_cx;
	SiftMemTracker validation_mem;
	MemoryContext gcx;
	MemoryContext gran_scratch_cx;
	TwoStarIn  *star_in;
	TwoPreaggBatch *batch;
	TwoSharedScan *shared;
	uint64		part_gen;
	bool		bound;
	const SiftVariantExcSummary *exceptions;
	int			nexceptions;
	SiftDerivedRecord bound_record;
	SiftPreaggBindLayout layout;
	uint64		dict_gen;
	bool		layout_mapped;
	AttrNumber	layout_outputs[2];
	TwoPartBind pb;
	TwoPartBind *derived_cubes;
	List       *stored;
	bool		stored_shared;
	uint64		stored_rejected_mask;
	bool		permanent_no_cube;
	bool		gran_data_rejected;
	TwoPullProgress progress;
	bool		allow_partial_month;
	bool		gran_partial;
	bool		gran_no_months;
	bool		derived_shared;
	SiftPreaggMonthPlan mplan;
	bool		stored_granules;
	struct SiftDerivedListBindCtx *list_bind;
	TwoCompIndex comp_ix;
	TwoSharedComp *shared_comp;
	uint64	   *null_sub_zero_mask;
	TwoSpineState sp;
} TwoPreaggCtx;
extern SiftVec two_preagg_scratch_vec(SiftVecType type);
extern void two_preagg_alloc_key_vec(TwoPreaggCtx *ctx, int i, Oid typid);
extern bool two_preagg_spine_init(TwoPreaggCtx *ctx);
extern void two_preagg_spine_close(TwoPreaggCtx *ctx);
extern void two_preagg_batch_flush(void *arg);
extern bool two_preagg_try_granule(void *arg, const SiftF2GranOffer *o);
extern void two_preagg_const_keys(TwoPreaggCtx *ctx);
typedef struct SiftDerivedListBindCtx SiftDerivedListBindCtx;
extern SiftDerivedListPart *sift_derived_list_bind_part(SiftDerivedListBindCtx *lctx, const SiftF2GranOffer *o, Relation source, const SiftPart *part, const SiftPreaggStored *stored, const SiftDerivedRecord *record);
extern bool sift_derived_list_gran_ok(const SiftDerivedListPart *derived, const SiftPreaggPredBind *pbind, const SiftF2GranOffer *o);
extern bool sift_derived_list_granule_current(SiftDerivedListBindCtx *lctx, SiftDerivedListPart *lookup, const SiftF2GranOffer *o, const SiftDerivedRecord *record);
extern void sift_derived_list_close_validations(List *validations);
extern void two_preagg_open_stored(TwoPreaggCtx *ctx);
extern void two_preagg_close_stored(TwoPreaggCtx *ctx);
struct SiftAggMapPreagg;
extern SiftAggPgExpr *sift_agg_map_dim_open_rcol_expr(SiftAggMapPreagg *m, Expr *e, List *vars, uint8 *src_kind, int *pay, int *nin_out, bool *uses_elem0, SiftAggPgExpr ***cache_slot, int ncache, int idx, bool *owned_out);
extern bool sift_agg_map_month_start_of_cell(const SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int32 *d0_out, bool *ok_out);
#endif /* SIFT_COL_F2_AGG_SCAN_INT_H */
