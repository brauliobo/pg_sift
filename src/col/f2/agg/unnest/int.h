/*
 * col/f2/agg/unnest/int.h - the state of one pass of the aggregate scan of a LATERAL unnest (col/f2/agg/unnest/run.c), shared with the emission of its pairs (col/f2/agg/unnest/emit.c).
 */
#ifndef SIFT_COL_F2_AGG_UNNEST_INT_H
#define SIFT_COL_F2_AGG_UNNEST_INT_H

#include "postgres.h"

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
#include "col/f2/agg/unnest/par.h"
#include "agg/budget.h"
#include "agg/filter/pg.h"
#include "agg/datum.h"
#include "agg/expr/str.h"
#include "agg/gather.h"
#include "agg/group/fast.h"
#include "agg/expr/pg.h"
#include "agg/plan/rewrite.h"
#include "agg/pipe.h"
#include "agg/qual/bqual.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_two.h"
#include "agg/unnest/late.h"
#include "agg/star/run.h"
#include "agg/unnest/unnest.h"
#include "agg/unnest/jsonb.h"
#include "agg/unnest/pairs.h"
#include "core/memtrack.h"
#include "col/f2/agg/unnest/run.h"
#include "agg/vet.h"
#include "col/f2/agg/colstat.h"
#include "agg/vexpr/str.h"
#include "col/am.h"
#include "col/f2/sink/ext.h"
#include "col/f2/agg/map_preagg.h"
#include "agg/unnest/test.h"
#include "core/errctx.h"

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

#include "col/f2/agg/late_stats.h"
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

/* the leaves of the host of the pull, an index or a sift_table: their definitions, the first leaf of each attribute of the host and the leaves of the top-level keys of its documents */
typedef struct UnLeaves
{
	const SiftColSchema *schema;
	const int  *first;
	const bool *key_leaf;
} UnLeaves;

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

/* the attribute of the heap a column of the host is: of the index, or the table's own */
static inline AttrNumber
heap_attno(const UnRun *u, int att)
{
	return u->table ? att : u->host->rd_index->indkey.values[att - 1];
}

/* the vector of the pipe the flag of test k is: after the derivations */
static inline int
flag_slot(const UnRun *u, int k)
{
	return u->ncols + u->nel + u->spec->nderive + k;
}

/* run.c: the run of spec over its own pull (ps the leaves it reads, pull not begun), one batch of the pull, its end */
extern void sift_f2_unnest_open(UnRun *u, const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, SiftAggScanStats *stats,
								SiftAggStarRun *star);
extern void sift_f2_unnest_batch(UnRun *u, const SiftF2ExtBatch *b);
extern List *sift_f2_unnest_path_bounds(const SiftAggExt *x);
extern void sift_f2_unnest_path_recheck(UnRun *u, const SiftF2ExtBatch *b);
extern void sift_f2_unnest_close(UnRun *u);
/* the granules the pull read since its counts were since, and those its zones ruled out unread; those the cubes answered are their reader's */
extern void sift_f2_unnest_count_grans(const UnRun *u, const SiftF2PullStats *since);
extern void sift_f2_unnest_emit_pairs(UnRun *u, const SiftVec *fact, const SiftVec *elems, uint32 m);
/* cols.c: the columns of the table the statement reads, the scope weights and the outer columns of the tests (UnRun.cols); a numeric column of the table read as its scaled integer,
 * whose NaN cells the pull marks */
extern void sift_f2_unnest_setup_cols(UnRun *u, const UnLeaves *r);
extern bool sift_f2_unnest_nan_col(const UnCol *c);
/* rows.c: the rows of the batch in the TID range whose heap row the snapshot sees; then those the batch quals keep (u->bq), on the columns as the statement reads them (u->fv) */
extern uint16 sift_f2_unnest_vet_rows(UnRun *u, const SiftF2ExtBatch *b);
/* necessary non-raising restrictions derived from vqual, applied before heap visibility vetting; false when none is left */
extern void sift_f2_unnest_pre_vet_add(UnRun *u, const UnLeaves *r, const ScanKeyData *key, bool allow_null, int *next_group);
extern bool sift_f2_unnest_restrict_pre_vet(UnRun *u, const SiftF2ExtBatch *b);
/* the rows of the batch no inner or semi join on columns of the table matches leave it, so that no heap row of theirs is read: false when none is left */
extern bool sift_f2_unnest_star_filter(UnRun *u, const SiftF2ExtBatch *b);
/* pre-probe parent-only LEFT JOIN dimensions on surviving parents so post-expansion pipe probes are avoided */
extern void sift_f2_unnest_star_parent_left(UnRun *u, const SiftF2ExtBatch *b);
extern uint16 sift_f2_unnest_restrict_quals(UnRun *u, const SiftF2ExtBatch *b);
/* the rows the tests failed (UnRun.failed) leave the batch, but those whose cast raises, which the heap decides: false when none is left */
extern bool sift_f2_unnest_drop_failed(UnRun *u, int n);
/* the batch quals of the spec (SiftAggSpec.vqual), over the columns of the batch the pull decodes */
extern void sift_f2_unnest_setup_bq(UnRun *u, const UnLeaves *r);
/* run.c: the column of the batch that is the column c of the table (its month when month), added to those the pull decodes when it is not one of them */
extern void sift_f2_unnest_grow_cols(UnRun *u);
extern int	sift_f2_unnest_col_index(UnRun *u, const UnLeaves *r, const SiftAggCol *c, bool month);
extern void sift_f2_unnest_emit_heap_row(UnRun *u, const SiftVec *fact, uint64 tid, uint32 row);
extern void sift_f2_unnest_heap_flush(UnRun *u, const SiftVec *fact);
/* member.c: the column of the batch that is the member c reads by a path, and its values on the rows the statement keeps */
extern int	sift_f2_unnest_member_col(UnRun *u, const UnLeaves *r, const SiftAggCol *c);
/* the members of the rows of the batch the layout holds; a row whose array it cannot hold is the heap's, which the quals of the table decide before its members are cast */
extern void sift_f2_unnest_member_column(UnRun *u, int i, const SiftF2ExtBatch *b, const SiftBatchSel *bs);
/* the member of column i (none: not a member) of row r from the heap row the vet holds, once the quals of the table keep it */
extern void sift_f2_unnest_member_heap_col(UnRun *u, int i, uint32 r);
/* json.c: the leaf of a key of a document as column i of the batch, with the value of the rows it could not hold read from the payload of their exception, for the rows the statement keeps */
extern void sift_f2_unnest_json_column(UnRun *u, int i, const SiftF2ExtBatch *b, const SiftBatchSel *bs);
/* PostgreSQL's error for the value of the key of a document of column i at row r of the batch that its leaf could not hold, when its cast raises (a row the quals of the statement keep) */
extern void sift_f2_unnest_json_raise_col(UnRun *u, int i, uint32 r);
extern void sift_f2_unnest_emit_test_heap_row(UnRun *u, uint64 tid, uint32 row);
typedef enum SiftUnnestQualsState
{
	SIFT_UNNEST_QUALS_PARTIAL = 0,	/* some quals not covered or need recheck */
	SIFT_UNNEST_QUALS_EXACT,		/* every qual is an exact predicate of the pull */
	SIFT_UNNEST_QUALS_EMPTY			/* proven impossible: no fact row can satisfy the quals and star keys */
} SiftUnnestQualsState;

/*
 * the quals of the table on columns of an index, and the keys of the dimensions of a star join (star), as predicates of their leaves: the pull reads no granule whose zones they leave out (the
 * batches are filtered by the quals again) (where.c); distinguishes exact coverage, partial/unsupported quals, and proven-empty conjunctions
 */
extern SiftUnnestQualsState sift_f2_unnest_parse_quals(Relation host, const UnLeaves *r, const List *where, ScanKey star, int nstar, const SiftColPred **preds_out, int *npred_out);
/* Whether every value of an IN list of the dimension's key is among the keys of the exact push of the dimension (an empty list or push is not) */
extern bool sift_f2_unnest_in_dim_keys(const SiftColPred *in, const SiftStarDim *dim);
extern SiftUnnestQualsState sift_f2_unnest_where_preds(UnRun *u, const UnLeaves *r, ScanKey star, int nstar, SiftF2PullSpec *ps);
/* multi-range / disjunctive star-join zone tests (SSP_RANGE_LIST, SSP_EXACT, empty) for raw F2 pull pruning (where.c) */
extern void sift_f2_unnest_star_zones(UnRun *u, const UnLeaves *r, SiftF2PullSpec *ps);
/* required element equalities and inner or semi join keys as predicates of the element leaves (where.c) */
extern void sift_f2_unnest_elem_preds(UnRun *u, const UnLeaves *r, SiftAggStarRun *star, SiftF2PullSpec *ps);
/* whether q is an IS NOT NULL test of element column ecol (where.c) */
extern bool sift_f2_unnest_nn_elem(const Node *q, int ecol);
/* the mask of the six bins around cut that bp passes, ANDed with keep; false when a clause compares to a value off cut (where.c) */
extern bool sift_f2_unnest_bin_mask(const double cut[2], const SiftTwoBinPred *bp, uint8 keep, uint8 *mask_out);

/* the pull of the run ends, its granules read and pruned counted (run.c) */
extern void sift_f2_unnest_open_run(UnRun *u, const SiftAggSpec *spec, SiftAggGroup *g, SiftAggRows *rows, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, SiftAggScanStats *stats,
									SiftAggStarRun *star);
extern void sift_f2_unnest_pull_begin(UnRun *u, SiftAggMapPreagg *map, Snapshot snap);
extern void sift_f2_unnest_pull_end(UnRun *u);

/* dict_map.c: dictionary-level derivation and LEFT JOIN mapping cache for SAGG_E_EACH / SAGG_E_EACH_TEXT */
extern void sift_f2_unnest_dict_open(UnRun *u);
extern void sift_f2_unnest_dict_close(UnRun *u);
/* forgets what the dictionary map made of the dictionaries of a pull that ended */
extern void sift_f2_unnest_dict_reset(UnRun *u);
extern void sift_f2_unnest_dict_begin_batch(UnRun *u, const SiftF2ExtBatch *b, SiftVec *ev);
extern const uint64 *sift_f2_unnest_dict_elem_keep(UnRun *u, const SiftF2ExtBatch *b, const SiftVec *ev);
extern bool sift_f2_unnest_dict_emit_pairs(UnRun *u, const SiftVec *fact, const SiftVec *elems, uint32 m);
extern bool sift_f2_unnest_dict_fill_slot(UnRun *u, const SiftF2ExtBatch *b, UnParSlot *sl, uint32 first, uint32 nelems);
extern bool sift_f2_unnest_dict_drv_active(const UnRun *u, int k);
extern bool sift_f2_unnest_dict_dim_1key(const UnRun *u, int d);
extern bool sift_f2_unnest_dict_dim_2key(const UnRun *u, int d, int *attr_slot, int *attr_key_idx, int *elem_key_idx);

/* par.c */
extern bool sift_f2_unnest_par_ok(const UnRun *u);

/* xtest.c: scope member filter/sink and dict-bitmask SIMD row-test evaluation */
extern bool sift_f2_unnest_scope_filter(UnRun *u, const SiftF2ExtBatch *b);
extern void sift_f2_unnest_scope_sink(void *arg, const SiftBatchSel *bs, SiftVec *const *keys, SiftVec *const *args);
extern void sift_f2_unnest_xtest_open(UnRun *u);
extern void sift_f2_unnest_xtest_close(UnRun *u);
extern uint32 sift_f2_unnest_xtest_eval(UnRun *u, const SiftF2ExtBatch *b, const SiftAggStreamIn *in);
extern void sift_f2_unnest_materialize_dict(UnRun *u, int s, int c, const SiftF2ElemStream *es, uint32 lo, uint32 hi, SiftVec *v);
extern void sift_f2_unnest_xtest_materialize_rem(UnRun *u, const SiftF2ExtBatch *b, SiftVec ev[][SIFT_AGG_XELEM_COLS], uint32 rem);

/* two_stream.c */
extern bool sift_f2_unnest_apply_two_cov_mask(UnRun *u, const SiftF2ExtBatch *b, int words);

#endif							/* SIFT_COL_F2_AGG_UNNEST_INT_H */
