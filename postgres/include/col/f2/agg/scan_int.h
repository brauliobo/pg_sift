#ifndef SIFT_COL_F2_AGG_SCAN_INT_H
#define SIFT_COL_F2_AGG_SCAN_INT_H
extern void (*const sift_vtbl_f2_agg_host[])(void);
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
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
typedef struct SiftAggScan AggScan;
#define sift_f2_agg_part_dict_offer ((bool (*)(void *arg, const SiftPartDesc *d, const SiftGranuleDict *dicts)) sift_vtbl_f2_agg_host[20])
#define sift_f2_agg_sink ((void (*)(void *arg, const SiftF2Batch *b)) sift_vtbl_f2_agg_host[21])
#define sift_f2_agg_zone_tests ((const SiftColPrune *(*)(const SiftAggSpec *spec, Relation host, const struct SiftAggStarRun *star, int *n, SiftAggScanStats *stats)) sift_vtbl_f2_agg_host[25])
extern bool sift_f2_index_datum(const SiftColDef *def, Oid typid, int16 typlen, bool typbyval, const ColView *head, int r, MemoryContext cx, Datum *d);
#define sift_f2_table_datum ((bool (*)(const SiftColDef *def, Oid typid, int16 typlen, bool bare, const ColView *cv, int r, MemoryContext cx, Datum *d)) sift_vtbl_f2_agg_host[44])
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
extern void sift_f2_unnest_scope_sink(void *arg, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args);
#include "col/f2/ffi.h"
#include "col/f2/preagg/ffi.h"
extern void two_preagg_batch_flush(void *arg);
extern bool two_preagg_try_granule(void *arg, const SiftF2GranOffer *o);
typedef struct SiftDerivedListBindCtx SiftDerivedListBindCtx;
extern SiftDerivedListPart *sift_derived_list_bind_part(SiftDerivedListBindCtx *lctx, const SiftF2GranOffer *o, Relation source, const SiftPart *part, const SiftPreaggStored *stored, const SiftDerivedRecord *record);
#define sift_derived_list_gran_ok ((bool (*)(const SiftDerivedListPart *derived, const SiftPreaggPredBind *pbind, const SiftF2GranOffer *o)) sift_vtbl_f2_agg_host[15])
extern bool sift_derived_list_granule_current(SiftDerivedListBindCtx *lctx, SiftDerivedListPart *lookup, const SiftF2GranOffer *o, const SiftDerivedRecord *record);
struct SiftAggMapPreagg;
#endif /* SIFT_COL_F2_AGG_SCAN_INT_H */
