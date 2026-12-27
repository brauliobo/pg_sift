#ifndef SIFT_COL_F2_AGG_TWO_PREAGG_INT_H
#define SIFT_COL_F2_AGG_TWO_PREAGG_INT_H

#include "postgres.h"
#include "agg/group/ffi.h"
#include "agg/star/star.h"
#include "agg/unnest/ffi.h"
#include "nodes/nodeFuncs.h"
#include "port/pg_bitutils.h"
#include "agg/unnest/cells_two.h"
#include "col/f2/f2.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/agg/preagg_source.h"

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
#include "agg/ffi.h"
#include "agg/filter/ffi.h"
#include "agg/expr/pg.h"
#include "agg/plan/ffi.h"
#include "agg/accumulator.h"
#include "agg/qual/bqual.h"
#include "agg/star/ffi.h"
#include "core/memtrack.h"
#include "col/f2/agg/unnest/ffi.h"
#include "agg/vexpr/vexpr.h"
#include "col/ffi.h"
#include "col/f2/sink/ext.h"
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

/* a map of a document whose members are columns of the rows: one more group of the pull, after the arrays of the streams */
typedef struct UnMap
{
	int			group;
	int			key;
	int			value;
} UnMap;

/* An array of the rows whose elements the run reads (a stream of SiftAggExt): the element columns of the pull, and how a row read from the heap is taken apart */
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

/* run.c: the run of spec over its own pull (ps the leaves it reads, pull not begun), one batch of the pull, its end */
extern void sift_f2_unnest_open(UnRun *u, const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, SiftAggScanStats *stats,
								SiftAggStarRun *star);
extern void sift_f2_unnest_batch(UnRun *u, const SiftF2ExtBatch *b);
extern void sift_f2_unnest_close(UnRun *u);

/* xtest.c: scope member filter/sink and dict-bitmask SIMD row-test evaluation */
extern void sift_f2_unnest_scope_sink(void *arg, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args);
#include "col/f2/pred/ffi.h"
#include "col/f2/lookup/deps.h"
#include "agg/scope/ffi.h"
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

typedef struct TwoSharedComp
{
	uint32		refs;
	SiftPreaggGran gran;
	TwoCompIndex ix;
} TwoSharedComp;

typedef struct TwoPreaggBatch TwoPreaggBatch;
typedef struct TwoSharedScan TwoSharedScan;

typedef struct TwoSpineProbeEntry
{
	uint64		hash;
	uint32		valid;
	uint32		off;
	uint32		count;
	bool		used;
	TwoKeyValue vals[SIFT_STAR_MAX_KEYS];
} TwoSpineProbeEntry;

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

/* The distinct values of one integer IN predicate in order, for the spans of a star read */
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

static inline void
two_preagg_sort_stored(TwoPreaggCtx *ctx)
{
	const SiftStarDim *rdim = ctx->range_dim >= 0 ? ctx->u->pipe->dim[ctx->range_dim] : NULL;
	int			req_leaves[SIFT_AGG_MAX_KEYS + SIFT_STAR_MAX_KEYS + SIFT_STAR_MAX_DIMS + 1];
	bool		req_is_str[SIFT_AGG_MAX_KEYS + SIFT_STAR_MAX_KEYS + SIFT_STAR_MAX_DIMS + 1];
	int			nreq = 0;

	if (ctx->ext != NULL)
	{
		for (int i = 0; i < ctx->outer_spec->nkeys && nreq < (int) lengthof(req_leaves); i++)
			if (ctx->ext->keys[i].kind == STWO_KEY_ATTR && ctx->sp.attr_raw_leaf[i] >= 0)
			{
				req_leaves[nreq] = ctx->sp.attr_raw_leaf[i];
				req_is_str[nreq++] = sift_agg_class(ctx->outer_spec->key[i].typid) == SAGG_C_TEXT;
			}
		for (int s = 0; s < ctx->ext->n_spine_keys && nreq < (int) lengthof(req_leaves); s++)
			if (ctx->ext->spine_keys[s].kind == STWO_KEY_ATTR && ctx->sp.spine_attr_raw_leaf[s] >= 0)
			{
				req_leaves[nreq] = ctx->sp.spine_attr_raw_leaf[s];
				req_is_str[nreq++] = sift_agg_class(exprType(list_nth((List *) ctx->ext->spine_cell_keys, s))) == SAGG_C_TEXT;
			}
		for (uint32 m = ctx->ext->lookup_dims; m != 0 && nreq < (int) lengthof(req_leaves); m &= m - 1)
		{
			const int	d = pg_rightmost_one_pos32(m);

			if (ctx->sp.lookup_leaf[d] >= 0)
			{
				req_leaves[nreq] = ctx->sp.lookup_leaf[d];
				req_is_str[nreq++] = false;
			}
		}
		if (ctx->ext->mapping_entity_dim >= 0 && ctx->sp.entity_raw_leaf >= 0 && nreq < (int) lengthof(req_leaves))
		{
			req_leaves[nreq] = ctx->sp.entity_raw_leaf;
			req_is_str[nreq++] = false;
		}
	}
	sift_preagg_stored_sort(ctx->stored, ctx->inner_spec->derived_list_preagg, ctx->u->vet.heap, ctx->u->host,
							&(SiftPreaggCovReq) {
								ctx->u->ps.pred, ctx->u->ps.npred, req_leaves, req_is_str, NULL, nreq,
								ctx->range_leaf, sift_agg_preagg_range_month_aligned(rdim),
								ctx->month_leaf, ctx->cal_stride, ctx->cal_date_source
							});
}

typedef struct SiftDerivedListBindCtx
{
	const UnRun *u;
	const SiftTwoExtPlan *ext;
	MemoryContext cache_cx;
	List	   *qual_cache;
	List	   *mvcc_cache;
	bool		static_quals_ready;
	List	   *static_quals_canon;
	List	   *validations;
	SiftMemTracker *validation_mem;
} SiftDerivedListBindCtx;

extern SiftDerivedListPart *sift_derived_list_bind_part(SiftDerivedListBindCtx *lctx, const SiftF2GranOffer *o,
														Relation source, const SiftPart *part,
														const SiftPreaggStored *stored, const SiftDerivedRecord *record);
extern bool sift_derived_list_gran_ok(const SiftDerivedListPart *derived, const SiftPreaggPredBind *pbind,
									  const SiftF2GranOffer *o);
extern bool sift_derived_list_granule_current(SiftDerivedListBindCtx *lctx, SiftDerivedListPart *lookup,
											  const SiftF2GranOffer *o, const SiftDerivedRecord *record);
extern void sift_derived_list_close_validations(List *validations);

extern void two_preagg_open_stored(TwoPreaggCtx *ctx);
extern void two_preagg_close_stored(TwoPreaggCtx *ctx);

typedef struct MapReqLeaf
{
	int			raw_leaf;
	bool		is_str;
	bool		month_inv;
} MapReqLeaf;

typedef struct MapReqBind
{
	int			dim;			/* cube dim index, -1: zone-const */
	int			phys_leaf;		/* phys leaf in part for zone-const */
	bool		is_month;		/* true: dim is SIFT_PDIM_MONTH for a month-invariant DATE expr */
} MapReqBind;

typedef struct MapAttrKey
{
	int			req_idx;
	int			slot;			/* u->pipe->key_slot[key_idx] (< u->ncols) */
} MapAttrKey;

typedef struct MapJExpr
{
	bool		is_jexpr;		/* true: x->jexpr[idx], false: spec->derive[idx] */
	bool		owned;			/* true when mj->pg was opened per-scan and must be closed */
	int			idx;
	SiftAggPgExpr *pg;
	int			nin;
	uint8		src_kind[SIFT_AGG_MAX_COLS];
	int			pay[SIFT_AGG_MAX_COLS];
	SiftVxOut	out;
} MapJExpr;

typedef struct MapResidExpr
{
	bool		owned;			/* true when mr->pg was opened per-scan and must be closed */
	SiftAggPgExpr *pg;
	int			nin;
	uint8		src_kind[SIFT_AGG_MAX_COLS];
	int			pay[SIFT_AGG_MAX_COLS];
} MapResidExpr;

typedef struct MapDimCtx
{
	int			ldim;			/* entity-keyed inner lookup dim index, -1: none */
	int			ldim_req;		/* req_leaves[] index for ldim join key, -1: none */
	bool		ldim_has_bounds;
	int64		ldim_min;
	int64		ldim_max;
	uint32		ldim_nkeys;		/* count of non-null keys in ldim */
	bool		has_mem_filter;	/* true when ldim or folded/IN integer membership prices cubes */
	int			mem_leaf;		/* raw leaf of integer membership key, -1: none */
	int			mem_in_pred;	/* index in u->ps.pred[] for SIFT_COLOP_IN, -1: none */
	bool		mem_has_bounds;
	int64		mem_min;
	int64		mem_max;
	uint32		mem_nkeys;		/* count of distinct/non-null keys in membership filter */
	int64	   *mem_in_vals;	/* sorted unique values of mem_in_pred, NULL if none */
	uint32		mem_in_nvals;
	uint32		ldim_row;		/* current 1-based matched dim row */
	uint32		ldim_pay_used;	/* bitmask of ldim payload cols gathered */
	SiftVec		lvec[SIFT_STAR_MAX_PAY];
	uint64	   *lvalid[SIFT_STAR_MAX_PAY];
	int			kdim;			/* map-key LEFT JOIN lookup dim index, -1: none */
	int			kdim_elem_key;	/* join key index (0 or 1) for SAGG_SRC_ELEM(slot=0) */
	int			kdim_attr_key;	/* join key index (0 or 1) for SAGG_SRC_ATTR, -1 if 1-key */
	int			kdim_req;		/* req[] index for kdim SAGG_SRC_ATTR join key, -1 if 1-key */
	uint32		kdim_row;		/* current 1-based matched kdim row (0 = unmatched LEFT JOIN) */
	uint32		kdim_pay_used;	/* bitmask of kdim payload cols gathered */
	SiftVec		kvec[SIFT_STAR_MAX_PAY];
	uint64	   *kvalid[SIFT_STAR_MAX_PAY];
	int			nreq;
	MapReqLeaf	req[SIFT_AGG_MAX_KEYS * 2 + 1];
	int			nattr;
	MapAttrKey	attr[SIFT_AGG_MAX_KEYS * 2 + 1];
	bool		month_shifted;
	bool		month_in_jexpr;
	SiftMonthUnit month_unit;
	int			month_derive_idx;
	int			month_jexpr_idx;
	int			month_date_slot;
	int			month_iv_pay;	/* >= 0 on rdim, -1: const_iv */
	Interval	month_const_iv;
	int64	   *shift_data;
	uint64	   *shift_valid;
	SiftVec		shift_vec;
	int			njexpr;
	MapJExpr	jexpr[SIFT_AGG_MAX_KEYS];
	int			key_jexpr[SIFT_AGG_MAX_KEYS];
	int			nresid;
	MapResidExpr resid[SIFT_AGG_MAX_KEYS];
	bool		resid_uses_elem0;
	bool		has_ldim_derive;
	bool		derive_on[SIFT_AGG_MAX_DERIVE];
} MapDimCtx;

typedef struct MapDimBind
{
	MapReqBind	req[SIFT_AGG_MAX_KEYS * 2 + 1];
	const SiftZone **req_zones;
	bool	   *req_zones_done;
} MapDimBind;

/* What the statement makes of the cubes of one part: the cube of the elements and where each dimension and aggregate is in it */
typedef struct MapBind
{
	bool		usable;
	bool		has_dist;
	bool		is_per_fact;
	const SiftPreaggPart *pp;
	struct SiftDerivedListPart *derived;
	SiftPreaggStored *stored;
	int			stored_idx;
	const SiftDerivedRecord *record;
	int			cube;
	int			nn_dim;
	int			nn_meas;
	SiftPreaggScopeBind scope;	/* common scope composition binding */
	int			key_dim;		/* dimension of #key (elem col 0), -1: none */
	int			cdim[SIFT_AGG_XELEM_COLS];	/* of each element column the statement reads as a dimension, the dimension of the cube */
	int		   *meas;			/* of each aggregate the measure of the cube it reads, MAP_ROWS_ONLY, MAP_ROWS_COUNT, MAP_DIST_ONLY, MAP_DIM_COUNT or MAP_BIN_COUNT */
	uint8	   *dist_mode;		/* DistSrc per aggregate */
	int		   *dist;			/* of each COUNT(DISTINCT) aggregate: cube dim, part phys leaf, or dist column (-1: none) */
	bool	   *dist_str;		/* whether dist[j] holds dictionary-coded strings */
	int		   *dist_nn_meas;	/* cube measure index whose count_nonnull > 0 gates COUNT(DISTINCT), or -1 */
	const SiftZone **dist_zones;
	bool	   *dist_zones_done;
	SiftPreaggPredBind pbind;
	SiftPreaggElemBind eb;
	MapDimBind	db;
	int			bcol;			/* the element column only FILTER clauses read that is the bin measure of the cube: each cell goes on as one cell a bin, -1: none */
	bool		bin_direct;		/* true: all FILTER/WHERE clauses compiled into bin_mask[] (no synthetic bin rows) */
	uint8		where_bin_mask;	/* 6-bit mask from elem_where when bin_direct (0x3F: none) */
	uint8	   *bin_mask;		/* [naggs]: 6-bit mask of bins (0..4 value bins, 5 NULL) when bin_direct */
	bool		enum_direct;	/* true: FILTER/WHERE/GROUP BY answered from SIFT_PCUBE_ELEM_ENUM */
	bool		enum_where;		/* true: elem_where equality answered from enum_where_hash */
	bool		enum_nn;		/* true: enum counts must use sift_pag_fact_enum_nn */
	int			enum_group_col;	/* element column grouped via SIFT_PCUBE_ELEM_ENUM, -1: none */
	const SiftPartDict *enum_dict;	/* dictionary for enum_group_col */
	uint64		enum_where_hash;/* sift_pag_enum_hash(const) when enum_where */
	uint64	   *enum_hash;		/* [naggs]: sift_pag_enum_hash(const) when enum_direct */
	SiftKeyDict dict[SIFT_PREAGG_MAX_DIMS];	/* of each dimension of strings */
	SiftKeyDict ddict[SIFT_PREAGG_MAX_DIST];	/* of each distinct column of strings */
	uint64		cd_att_bloom;
	const Bitmapset *cd_inputs;
} MapBind;

typedef struct MapStoredPartCache
{
	SiftPreaggStored *stored;
	MemoryContext cx;
	uint64		derived_gen;
	SiftDerivedRecord rec;
	MapBind		pb;
	bool		usable;
	bool		has_budget_rej;
	uint64		rej_part_nbytes;
	uint64		rej_wlen;
	double		rej_work;
	double		rej_time_frac;
	uint16		rej_bound_mask;
	bool		rej_all_blocks;
	bool		rej_has_dist;
	uint64		part_gen_cached;
	const SiftPart *part;
	struct SiftDerivedListPart *derived;
	SiftPreaggCellCounts *counts;
	int			rej_cube;
	uint64		row_elems_gen;
	double		row_elems;
} MapStoredPartCache;

struct SiftAggMapPreagg
{
	UnRun	   *u;
	bool		stored_granules;
	const SiftAggSpec *spec;
	uint64		dims;			/* bit c: element column c is a dimension the statement reads */
	uint64		fonly;			/* bit c: element column c is read by FILTER clauses alone (sift_agg_elem_filter_only) */
	SiftAggElemEval *eev;
	SiftAggElemEval *mapped_eev;
	uint64		mapped_eev_cols;
	SiftTwoExtPlan *list_ext;
	SiftDerivedListBindCtx list_bind;
	SiftMemTracker validation_mem;
	struct SiftDerivedListPart *cur_derived;
	bool		layout_mapped;
	AttrNumber	layout_outputs[2];
	int			nn_col;
	bool		has_count_rows;
	uint64		rows_tag;
	int			range_dim;
	int			range_leaf;
	int			month_key_idx;
	int			month_leaf;
	SiftPreaggFilterDim fdims[SIFT_STAR_MAX_DIMS];
	int			nfdims;
	int64		cal_stride;
	Oid			cal_typid;
	bool		cal_date_source;
	bool		use_vq_cells;
	bool		use_month_cells;
	bool		has_const_month;
	int64		const_month;
	bool		has_period_row;
	uint32		period_row;
	uint32		scope_mult;		/* multiplicity of current cell from scope_weights (default 1) */
	int			rpay[SIFT_AGG_MAX_KEYS];	/* -1: element/derived key, >= 0: range_dim payload col */
	int			dist_rpay[SIFT_AGG_MAX_KEYS];	/* rpay masked by common_mask across grouping sets */
	SiftVec		rvec[SIFT_AGG_MAX_KEYS];
	uint64	   *rvalid[SIFT_AGG_MAX_KEYS];
	SiftVec   **keyvec;
	SiftVec   **argvec;
	SiftPredSet *psets;
	uint32	   *match_rows;
	uint32		match_cap;
	SiftVec		ev[SIFT_AGG_XELEM_COLS];	/* the element columns of a batch of cells */
	SiftVec		dv;				/* the values of one COUNT(DISTINCT) aggregate of a batch of cells */
	int64	   *dvals;
	int		   *dist_aggs;
	bool	   *dist_seen;
	uint32		dvals_cap;
	uint64		keep[SIFT_VEC_WORDS + 1];
	AggAcc	   *acc;
	MemoryContext pcx;			/* what the part in hand is bound to */
	MemoryContext bcx;
	MemoryContext payload_cx;
	MemoryContext gcx;			/* what a granule reads */
	uint64		part_gen;
	bool		part_bound;
	bool		part_exc_loaded;
	const SiftZone *zone_cache[2];
	int			zone_cache_leaf[2];
	bool		zone_cache_loaded[2];
	bool		bound;
	bool		emb_checked;
	bool		emb_unusable;
	bool		preds_checked;
	uint64 dict_gen;
	SiftDerivedRecord bound_record;
	SiftPreaggBindLayout layout;
	SiftPreaggPredBind part_preds;
	MapBind		pb;
	MapStoredPartCache *part_cache;
	int			part_cache_n;
	MapStoredPartCache *cur_cache;
	uint64		members_read;	/* members and parent rows of the whole granules this scan decoded */
	uint64		member_rows_read;	/* the rows of those granules */
	List       *stored;
	List       *lazy_stored;
	uint64		stored_rejected_mask;
	uint64		part_rejected_mask;
	bool		permanent_no_cube;
	bool		part_no_cube;
	MapDimCtx	dim_ctx;
	bool		req_const_null[SIFT_AGG_MAX_KEYS * 2 + 1];
	int64		req_const_val[SIFT_AGG_MAX_KEYS * 2 + 1];
	int64		span_lo[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int64		span_hi[SIFT_PREAGG_VQUAL_MAX_SPANS];
	SiftPreaggMisses misses;
};

/* map_preagg_dim.c */
extern SiftAggPgExpr *sift_agg_map_dim_open_rcol_expr(SiftAggMapPreagg *m, Expr *e, List *vars,
													  uint8 *src_kind, int *pay, int *nin_out,
													  bool *uses_elem0, SiftAggPgExpr ***cache_slot,
													  int ncache, int idx, bool *owned_out);

extern bool sift_agg_map_month_start_of_cell(const SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int32 *d0_out, bool *ok_out);

#endif	/* SIFT_COL_F2_AGG_TWO_PREAGG_INT_H */
