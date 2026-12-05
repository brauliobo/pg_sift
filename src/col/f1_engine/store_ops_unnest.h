/*
 * col/f1_engine/store_ops_unnest.h - the state of one pass of the aggregate scan of a LATERAL unnest over Format 1 (f1_store_ops_unnest.c), shared with the emission of its pairs
 * (f1_store_ops_unnest_emit.c) and the tests of the elements of a row (col/f1_engine/store_ops_unnest_test.c).
 */
#ifndef SIFT_COL_F1_ENGINE_F1_STORE_OPS_UNNEST_H
#define SIFT_COL_F1_ENGINE_F1_STORE_OPS_UNNEST_H

#include "postgres.h"

#include "access/tableam.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/date.h"
#include "utils/float.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "agg/datum.h"
#include "agg/expr/str.h"
#include "agg/filter/pg.h"
#include "agg/gather.h"
#include "agg/expr/pg.h"
#include "agg/pipe.h"
#include "agg/plan/rewrite.h"
#include "agg/qual/bqual.h"
#include "agg/star/run.h"
#include "agg/unnest/late.h"
#include "agg/unnest/unnest.h"
#include "agg/unnest/jsonb.h"
#include "agg/unnest/test.h"
#include "agg/vexpr.h"
#include "agg/vexpr/str.h"
#include "col/f1/store_ops.h"
#include "core/errctx.h"
#include "core/memtrack.h"

StaticAssertDecl(SIFT_F1_MAX_ELEM_COLS == SIFT_AGG_XELEM_COLS, "the element columns of a source are those of the unnest");
StaticAssertDecl(SIFT_F1_MAX_ELEM_ARRAYS == SIFT_AGG_XSTREAMS, "the arrays of a source are the streams of the unnest");

#define OUT_SLOTS	(SIFT_AGG_MAX_COLS + SIFT_AGG_XELEM_COLS + SIFT_AGG_MAX_DERIVE + 1 + SIFT_AGG_XTESTS)
#define MONTH_BITS	12

typedef struct UnCol
{
	int			attno;			/* of the source: the attribute of the index, or SIFT_AGG_JLEAF_VATT + the leaf of a key of a document */
	Oid			typid;
	int			scale;
	SiftAggClass cls;
	bool		month;			/* the month of the date, which PostgreSQL finds through timestamptz and the zone of the session: a date is asked of it once while it holds its slot */
	bool		nan_refused;	/* a numeric column one of whose uses folds no NaN (sift_agg_vec_takes_nan): a NaN of a row the batch keeps is refused */
} UnCol;

/* an arithmetic of the statement (SVD_ARITH): the vector of the pairs each of its columns is, and whether the column is a float8 */
typedef struct UnArith
{
	int			nin;
	int			in[SIFT_AGG_MAX_CASE + 1];
	bool		f64[SIFT_AGG_MAX_CASE + 1];
} UnArith;

/* an array whose elements the run reads (stream s of SiftAggExt: 0 the one of the pairs, the others those of the tests): its columns, and how a row read from the heap gives them */
typedef struct UnStream
{
	const SiftAggXElem *el;
	SiftVecType etype[SIFT_AGG_XELEM_COLS];
	AttrNumber	heap_att;		/* the array column of the table, 0: arr */
	ExprState  *arr;			/* the array as an expression of the heap row, NULL: the column heap_att */
	SiftAggRecFn *rec;			/* the set-returning function of a recordset or the members of a map, NULL: unnest or jsonpath */
	int16		typlen;
	bool		typbyval;
	char		typalign;
} UnStream;

typedef struct UnRun
{
	const SiftAggSpec *spec;
	const SiftAggExt *x;
	Relation	index;
	SiftAggScanStats *stats;
	SiftAggPipe *pipe;
	SiftAggSource *src;
	uint64		reread_unit;	/* the unit of the source (its units decoded so far) of the last row read again from the heap: grans_reread counts each once */
	SiftBatchSel bs;
	SiftBatchSel obs;			/* the pairs of a call of emit_pairs */
	int			ncols;
	UnCol		cols[SIFT_AGG_MAX_COLS];
	UnArith		arith[SIFT_AGG_MAX_DERIVE];
	SiftAggPgExpr *pg[SIFT_AGG_MAX_DERIVE];	/* an SVD_PG_EXPR derivation: its evaluator, the vector of the pairs each of its inputs is, and its result */
	int			pgslot[SIFT_AGG_MAX_DERIVE][SIFT_AGG_MAX_COLS];
	SiftVxOut	pgout[SIFT_AGG_MAX_DERIVE];
	const bool *derive_on;		/* the derivations a pair whose read raised computes (agg/unnest/pairs.h sift_un_derive_joined, sift_un_derive_unlate), NULL: all */
	int			nel;			/* the columns of the element */
	int			row_slot;		/* the slot of the number of the row of each pair, for an EXISTS over the elements (-1: none) */
	bool		eused[SIFT_AGG_XELEM_COLS];	/* the statement reads the column; the others are read for the values their leaf cannot hold */
	bool		has_elems;		/* the leaves of the index hold the elements of every array: the rows they cannot hold are read from the heap */
	int			nst;			/* the arrays whose elements the run reads: the one of the pairs and those of the tests (SiftAggExt.nstreams) */
	UnStream	st[SIFT_AGG_XSTREAMS];
	SiftF1ElemSpec espec[SIFT_AGG_XSTREAMS];	/* of each array, its leaves */
	uint64		poison[SIFT_VEC_WORDS];	/* the rows of the batch whose arrays the leaves cannot hold, of any array */
	SiftF1UnitSink *cube;		/* answers the units whose rollup of the array holds the statement (store_ops_unnest_cube.c), NULL: every unit is read */
	SiftColPrune *elems;		/* the units the elements of the list rule out (SiftF1Scan.elems), NULL: none */
	SiftAggInput in;				/* the columns of the table the run reads, as its source gives them */
	EState	   *estate;			/* the expressions of a row read from the heap, over a virtual row of the columns they read */
	ExprContext *econtext;
	TupleTableSlot *heap_slot;
	List	   *heap_atts;		/* the columns of the heap row those expressions read */
	AttrNumber	hatt[MaxHeapAttributeNumber];
	Datum		hval[MaxHeapAttributeNumber];
	bool		hnull[MaxHeapAttributeNumber];
	ExprState  *hqual;			/* the clauses of the WHERE only the heap row decides (SiftAggExt.heap_where), NULL without them */
	SiftAggLateProbe *probe;		/* the expressions that read a member whose cast raised (SiftAggExt.late_probe) */
	SiftClause	where;
	bool		has_where;
	bool		where_flags;	/* the WHERE clause reads the flag of a test, which the rows the leaves cannot hold have from the heap */
	SiftVec   **wvecs;
	int		   *wcol;			/* the column of each vector the WHERE clause reads (-1: not one of the table) */
	SiftAggBq   *bq;				/* the quals of the table no scan key says (SiftAggSpec.vqual), NULL: none */
	int			nbq;
	int			bqcol[SIFT_AGG_MAX_COLS];	/* the column of the batch each input of bq is */
	SiftVec		bqv[SIFT_AGG_MAX_COLS];
	SiftAggElemEval *eev;		/* the quals of the element of a lateral unnest */
	SiftAggRowTests *tests;		/* the tests of the elements of a row (SiftAggExt.test), NULL without any */
	int			ntests;
	int			outer_slot[SIFT_AGG_XTESTS * SIFT_AGG_XCMPS];	/* the column of the batch each comparison of a test is with */
	AttrNumber	outer_att[SIFT_AGG_XTESTS * SIFT_AGG_XCMPS];	/* and its column of the heap */
	ExprState  *heap_test[SIFT_AGG_XTESTS];	/* a jsonpath test: the call a row the leaves cannot hold is decided by */
	bool		flag_where[SIFT_AGG_XTESTS];
	bool		flag_used[SIFT_AGG_XTESTS];
	uint64	   *flag_valid[SIFT_AGG_XTESTS];
	int64	   *flag_data[SIFT_AGG_XTESTS];
	SiftVec		flagv[SIFT_AGG_XTESTS];	/* the flag of each row of the batch */
	uint64		held[SIFT_VEC_WORDS];	/* the rows of the batch the tests are decided for (those the layout holds) */
	uint64		yes[SIFT_AGG_XTESTS][SIFT_VEC_WORDS];
	uint64		known[SIFT_AGG_XTESTS][SIFT_VEC_WORDS];
	SiftVec    *out[OUT_SLOTS];
	uint64	   *out_valid[OUT_SLOTS];
	uint64		out_nan[SIFT_AGG_MAX_COLS][SIFT_VEC_WORDS];	/* the NaN cells of the pairs of a numeric column of the table */
	void	   *out_data[OUT_SLOTS];
	SiftVec		outv[OUT_SLOTS];
	SiftVec		fv[SIFT_AGG_MAX_COLS];	/* the columns of the rows of a batch, those that are months computed */
	int64	   *mdata[SIFT_AGG_MAX_COLS];
	uint64	   *mvalid[SIFT_AGG_MAX_COLS];
	int32	   *month_key;
	int32	   *month_val;
	Datum		month_unit;
	uint32	   *pidx;
	uint32	   *eidx;
	MemoryContext bcx;			/* the array of the row being taken apart */
} UnRun;

/* the vector of the pipe the flag of test k is: after the derivations */
static inline int
flag_slot(const UnRun *u, int k)
{
	return u->ncols + u->nel + u->spec->nderive + k;
}

/* the column of the heap row that is attribute att of the index (of a table: its own column) */
static inline AttrNumber
un_heap_column(const UnRun *u, int att)
{
	return u->spec->is_table ? (AttrNumber) att : u->index->rd_index->indkey.values[att - 1];
}

static inline SiftVecType
un_vec_type(SiftAggClass cls)
{
	return cls == SAGG_C_F64 ? SVEC_F64 : cls == SAGG_C_TEXT ? SVEC_STRVIEW : SVEC_I64;
}

/* the arrays of the run the source reads the elements of */
static inline SiftF1Scan
un_scan(const UnRun *u, const SiftF1Range *range)
{
	return (SiftF1Scan) {.range = range,.elem = u->has_elems ? u->espec : NULL,.nelem = u->has_elems ? u->nst : 0};
}

/* the column of the batches a column of the statement is read from */
extern int	sift_f1_unnest_col_index(UnRun *u, const SiftAggCol *c, bool month);
/* the pairs of (row, element) into the vectors of the pairs, and on to the groups: pidx[i] names the row of fact and eidx[i] the element of elems of pair i (SIFT_GATHER_NONE: a NULL one) */
extern void sift_f1_unnest_emit_pairs(UnRun *u, const SiftVec *fact, const SiftVec *elems, uint32 m);
/* the pairs of one row whose elements are in ev: those the bitmap keeps (NULL: all), and for a left join a NULL element when it has none */
extern void sift_f1_unnest_emit_row(UnRun *u, const SiftVec *fact, const SiftVec *ev, const uint64 *keep, uint32 nel, uint32 row, ErrorData *const *late);
/* the m tuples of a rollup of the elements as pairs of no row, the element columns of the dimensions in ev: those keep has go through the derivations, the FILTER clauses and the sets of keys, acc[t * naggs + j] the state of aggregate j of tuple t */
extern void sift_f1_unnest_emit_cells(UnRun *u, const SiftVec *ev, const uint64 *keep, const AggAcc *acc, uint32 m);
extern void sift_f1_unnest_heap_open(UnRun *u, Relation heap);
extern void sift_f1_unnest_heap_close(UnRun *u);
/* the elements of array s of the heap row loaded, as columns: how many; with err, the data exception of the function is left there (sift_agg_recfn_call) */
extern uint32 sift_f1_unnest_heap_elems(UnRun *u, int s, SiftVec *ev, ErrorData **err);
/* the row at tag of the heap, as the virtual row the expressions of the run read (their columns are those registered with sift_f1_unnest_heap_expr, sift_f1_unnest_heap_qual
 * and sift_f1_unnest_heap_att); false when the clauses only the heap row decides rule it out */
extern bool sift_f1_unnest_heap_load(UnRun *u, uint64 tag);
extern ExprState *sift_f1_unnest_heap_expr(UnRun *u, Expr *e);
extern ExprState *sift_f1_unnest_heap_qual(UnRun *u);
extern void sift_f1_unnest_heap_att(UnRun *u, AttrNumber att);
/* a row the leaves cannot hold: the array of its heap row taken apart and its pairs; _loaded: of the row sift_f1_unnest_heap_load loaded */
extern void sift_f1_unnest_emit_heap_row(UnRun *u, const SiftAggBatch *b, uint32 row);
extern void sift_f1_unnest_emit_loaded_row(UnRun *u, uint32 row);
/* The row of an EXISTS whose function raised err: one pair with no element (ev: the types of the columns of the element), which raises it when it reaches the conditions of the join */
extern void sift_f1_unnest_emit_late_row(UnRun *u, const SiftVec *ev, uint32 row, ErrorData *err);
/* the tests of the rows of the batch on the elements of each array (eb NULL: none, every row is decided from the heap), and the flags the statement reads */
extern void sift_f1_unnest_decide_tests(UnRun *u, const SiftAggBatch *b, const SiftF1ElemBatch *const *eb);
/* the rows of the batch with no lateral relation: the rows the tests keep are one pair each, those the leaves cannot hold are the heap's */
extern void sift_f1_unnest_emit_tested(UnRun *u, const SiftAggBatch *b);
/* a row whose tests the leaves cannot decide: its tests from the heap row, and when the statement keeps it its pair (no lateral relation) or the pairs of its elements */
extern void sift_f1_unnest_tests_from_heap(UnRun *u, uint64 tag, uint32 row);
extern void sift_f1_unnest_setup_tests(UnRun *u);
/* the run of spec (its source not opened: u->in its columns, u->espec its elements when u->has_elems), one batch of a source with the elements of its rows, its end */
extern void sift_f1_unnest_open(UnRun *u, const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, SiftAggScanStats *stats, const SiftAggStarRun *star);
extern void sift_f1_unnest_batch(UnRun *u, const SiftAggBatch *b, const SiftF1ElemBatch *const *eb);
/* the rows of the superblocks of range (NULL: every row) into the groups of the open run; keys: those of the dimensions of a star join, which prune the units it reads */
extern void sift_f1_unnest_read(UnRun *u, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const SiftF1Range *range);
extern void sift_f1_unnest_close(UnRun *u);
/*
 * store_ops_unnest_cube.c: the sink that answers units of the open run over host (the index, or the sift_table) from the rollup of their array, into the group of its pipe; NULL when the
 * statement is not one the rollups hold
 */
extern SiftF1UnitSink *sift_f1_unnest_cube_begin(UnRun *u, Relation host);
/*
 * store_ops_unnest_count.c: the sink that answers count(*) of the rows whose list owns one value from the point directories of the segments, into the group of the pipe of the open run, next the
 * sink of the units it does not answer (NULL: they are read); next when the statement is no such count. Not for a participant of a parallel run, whose morsels split the units of a segment
 */
extern SiftF1UnitSink *sift_f1_unnest_count_begin(const UnRun *u, SiftF1UnitSink *next);

#endif							/* SIFT_COL_F1_ENGINE_F1_STORE_OPS_UNNEST_H */
