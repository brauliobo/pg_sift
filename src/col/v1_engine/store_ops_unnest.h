/*
 * col/v1_engine/store_ops_unnest.h - the state of one pass of the aggregate scan of a LATERAL unnest over Format 1 (v1_store_ops_unnest.c), shared with the emission of its pairs
 * (v1_store_ops_unnest_emit.c) and the tests of the elements of a row (col/v1_engine/store_ops_unnest_test.c).
 */
#ifndef SIFT_COL_V1_ENGINE_V1_STORE_OPS_UNNEST_H
#define SIFT_COL_V1_ENGINE_V1_STORE_OPS_UNNEST_H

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
#include "col/v1/store_ops.h"
#include "core/errctx.h"
#include "core/memtrack.h"

StaticAssertDecl(SIFT_V1_MAX_ELEM_COLS == SIFT_V6_XELEM_COLS, "the element columns of a source are those of the unnest");
StaticAssertDecl(SIFT_V1_MAX_ELEM_ARRAYS == SIFT_V6_XSTREAMS, "the arrays of a source are the streams of the unnest");

#define OUT_SLOTS	(SIFT_V6_MAX_COLS + SIFT_V6_XELEM_COLS + SIFT_V6_MAX_DERIVE + 1 + SIFT_V6_XTESTS)
#define MONTH_BITS	12

typedef struct UnCol
{
	int			attno;			/* of the source: the attribute of the index, or SIFT_V6_JLEAF_VATT + the leaf of a key of a document */
	Oid			typid;
	int			scale;
	SiftV6Class cls;
	bool		month;			/* the month of the date, which PostgreSQL finds through timestamptz and the zone of the session: a date is asked of it once while it holds its slot */
} UnCol;

/* an arithmetic of the statement (SVD_ARITH): the vector of the pairs each of its columns is, and whether the column is a float8 */
typedef struct UnArith
{
	int			nin;
	int			in[SIFT_V6_MAX_CASE + 1];
	bool		f64[SIFT_V6_MAX_CASE + 1];
} UnArith;

/* an array whose elements the run reads (stream s of SiftV6Ext: 0 the one of the pairs, the others those of the tests): its columns, and how a row read from the heap gives them */
typedef struct UnStream
{
	const SiftV6XElem *el;
	SiftVecType etype[SIFT_V6_XELEM_COLS];
	AttrNumber	heap_att;		/* the array column of the table, 0: arr */
	ExprState  *arr;			/* the array as an expression of the heap row, NULL: the column heap_att */
	SiftV6RecFn *rec;			/* the set-returning function of a recordset or the members of a map, NULL: unnest or jsonpath */
	int16		typlen;
	bool		typbyval;
	char		typalign;
} UnStream;

typedef struct UnRun
{
	const SiftV6Spec *spec;
	const SiftV6Ext *x;
	Relation	index;
	SiftV6ScanStats *stats;
	SiftV6Pipe *pipe;
	SiftV6Source *src;
	uint64		reread_unit;	/* the unit of the source (its units decoded so far) of the last row read again from the heap: grans_reread counts each once */
	SiftBatchSel bs;
	SiftBatchSel obs;			/* the pairs of a call of emit_pairs */
	int			ncols;
	UnCol		cols[SIFT_V6_MAX_COLS];
	UnArith		arith[SIFT_V6_MAX_DERIVE];
	SiftV6PgExpr *pg[SIFT_V6_MAX_DERIVE];	/* an SVD_PG_EXPR derivation: its evaluator, the vector of the pairs each of its inputs is, and its result */
	int			pgslot[SIFT_V6_MAX_DERIVE][SIFT_V6_MAX_COLS];
	SiftVxOut	pgout[SIFT_V6_MAX_DERIVE];
	int			nel;			/* the columns of the element */
	int			row_slot;		/* the slot of the number of the row of each pair, for an EXISTS over the elements (-1: none) */
	bool		eused[SIFT_V6_XELEM_COLS];	/* the statement reads the column; the others are read for the values their leaf cannot hold */
	bool		has_elems;		/* the leaves of the index hold the elements of every array: the rows they cannot hold are read from the heap */
	int			nst;			/* the arrays whose elements the run reads: the one of the pairs and those of the tests (SiftV6Ext.nstreams) */
	UnStream	st[SIFT_V6_XSTREAMS];
	SiftV1ElemSpec espec[SIFT_V6_XSTREAMS];	/* of each array, its leaves */
	uint64		poison[SIFT_VEC_WORDS];	/* the rows of the batch whose arrays the leaves cannot hold, of any array */
	SiftV1UnitSink *cube;		/* answers the units whose rollup of the array holds the statement (store_ops_unnest_cube.c), NULL: every unit is read */
	SiftColPrune *elems;		/* the units the elements of the list rule out (SiftV1Scan.elems), NULL: none */
	SiftV6Input in;				/* the columns of the table the run reads, as its source gives them */
	EState	   *estate;			/* the expressions of a row read from the heap, over a virtual row of the columns they read */
	ExprContext *econtext;
	TupleTableSlot *heap_slot;
	List	   *heap_atts;		/* the columns of the heap row those expressions read */
	AttrNumber	hatt[MaxHeapAttributeNumber];
	Datum		hval[MaxHeapAttributeNumber];
	bool		hnull[MaxHeapAttributeNumber];
	ExprState  *hqual;			/* the clauses of the WHERE only the heap row decides (SiftV6Ext.heap_where), NULL without them */
	SiftV6LateProbe *probe;		/* the expressions that read a member whose cast raised (SiftV6Ext.late_probe) */
	SiftClause	where;
	bool		has_where;
	bool		where_flags;	/* the WHERE clause reads the flag of a test, which the rows the leaves cannot hold have from the heap */
	SiftVec   **wvecs;
	int		   *wcol;			/* the column of each vector the WHERE clause reads (-1: not one of the table) */
	SiftV6Bq   *bq;				/* the quals of the table no scan key says (SiftV6Spec.vqual), NULL: none */
	int			nbq;
	int			bqcol[SIFT_V6_MAX_COLS];	/* the column of the batch each input of bq is */
	SiftVec		bqv[SIFT_V6_MAX_COLS];
	SiftV6ElemEval *eev;		/* the quals of the element of a lateral unnest */
	SiftV6RowTests *tests;		/* the tests of the elements of a row (SiftV6Ext.test), NULL without any */
	int			ntests;
	int			outer_slot[SIFT_V6_XTESTS * SIFT_V6_XCMPS];	/* the column of the batch each comparison of a test is with */
	AttrNumber	outer_att[SIFT_V6_XTESTS * SIFT_V6_XCMPS];	/* and its column of the heap */
	ExprState  *heap_test[SIFT_V6_XTESTS];	/* a jsonpath test: the call a row the leaves cannot hold is decided by */
	bool		flag_where[SIFT_V6_XTESTS];
	bool		flag_used[SIFT_V6_XTESTS];
	uint64	   *flag_valid[SIFT_V6_XTESTS];
	int64	   *flag_data[SIFT_V6_XTESTS];
	SiftVec		flagv[SIFT_V6_XTESTS];	/* the flag of each row of the batch */
	uint64		held[SIFT_VEC_WORDS];	/* the rows of the batch the tests are decided for (those the layout holds) */
	uint64		yes[SIFT_V6_XTESTS][SIFT_VEC_WORDS];
	uint64		known[SIFT_V6_XTESTS][SIFT_VEC_WORDS];
	SiftVec    *out[OUT_SLOTS];
	uint64	   *out_valid[OUT_SLOTS];
	void	   *out_data[OUT_SLOTS];
	SiftVec		outv[OUT_SLOTS];
	SiftVec		fv[SIFT_V6_MAX_COLS];	/* the columns of the rows of a batch, those that are months computed */
	int64	   *mdata[SIFT_V6_MAX_COLS];
	uint64	   *mvalid[SIFT_V6_MAX_COLS];
	int32	   *month_key;
	int32	   *month_val;
	Datum		month_unit;
	uint32	   *pidx;
	uint32	   *eidx;
	MemoryContext bcx;			/* the array of the row being taken apart */
	MemoryContext cast_cx;		/* the integers of the value of jsonb_each cast from a float8 leaf (sift_v6_elem_int_cast), NULL when the statement reads none */
	int64	   *cast_ints;
	uint32		cast_cap;
	uint64		cast_poison[SIFT_VEC_WORDS + 1];	/* the poison rows of the batch and those whose integer only the heap tells */
	SiftV1ElemBatch cast_eb;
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
un_vec_type(SiftV6Class cls)
{
	return cls == SV6C_F64 ? SVEC_F64 : cls == SV6C_TEXT ? SVEC_STRVIEW : SVEC_I64;
}

/* the arrays of the run the source reads the elements of */
static inline SiftV1Scan
un_scan(const UnRun *u, const SiftV1Range *range)
{
	return (SiftV1Scan) {.range = range,.elem = u->has_elems ? u->espec : NULL,.nelem = u->has_elems ? u->nst : 0};
}

/* the column of the batches a column of the statement is read from */
extern int	sift_v1_unnest_col_index(UnRun *u, const SiftV6Col *c, bool month);
/* the pairs of (row, element) into the vectors of the pairs, and on to the groups: pidx[i] names the row of fact and eidx[i] the element of elems of pair i (SIFT_GATHER_NONE: a NULL one) */
extern void sift_v1_unnest_emit_pairs(UnRun *u, const SiftVec *fact, const SiftVec *elems, uint32 m);
/* the pairs of one row whose elements are in ev: those the bitmap keeps (NULL: all), and for a left join a NULL element when it has none */
extern void sift_v1_unnest_emit_row(UnRun *u, const SiftVec *fact, const SiftVec *ev, const uint64 *keep, uint32 nel, uint32 row, ErrorData *const *late);
/* the pairs of m rows that are one pair each, the members of a map already gathered */
extern void sift_v1_unnest_run_pairs(UnRun *u, uint32 m);
/* the m tuples of a rollup of the elements as pairs of no row, the element columns of the dimensions in ev: those keep has go through the derivations, the FILTER clauses and the sets of keys, acc[t * naggs + j] the state of aggregate j of tuple t */
extern void sift_v1_unnest_emit_cells(UnRun *u, const SiftVec *ev, const uint64 *keep, const V6Acc *acc, uint32 m);
extern void sift_v1_unnest_heap_open(UnRun *u, Relation heap);
extern void sift_v1_unnest_heap_close(UnRun *u);
/* the elements of array s of the heap row loaded, as columns: how many; with err, the data exception of the function is left there (sift_v6_recfn_call) */
extern uint32 sift_v1_unnest_heap_elems(UnRun *u, int s, SiftVec *ev, ErrorData **err);
/* the row at tag of the heap, as the virtual row the expressions of the run read (their columns are those registered with sift_v1_unnest_heap_expr, sift_v1_unnest_heap_qual
 * and sift_v1_unnest_heap_att); false when the clauses only the heap row decides rule it out */
extern bool sift_v1_unnest_heap_load(UnRun *u, uint64 tag);
extern ExprState *sift_v1_unnest_heap_expr(UnRun *u, Expr *e);
extern ExprState *sift_v1_unnest_heap_qual(UnRun *u);
extern void sift_v1_unnest_heap_att(UnRun *u, AttrNumber att);
/* a row the leaves cannot hold: the array of its heap row taken apart and its pairs; _loaded: of the row sift_v1_unnest_heap_load loaded */
extern void sift_v1_unnest_emit_heap_row(UnRun *u, const SiftV6Batch *b, uint32 row);
extern void sift_v1_unnest_emit_loaded_row(UnRun *u, uint32 row);
/* the tests of the rows of the batch on the elements of each array (eb NULL: none, every row is decided from the heap), and the flags the statement reads */
extern void sift_v1_unnest_decide_tests(UnRun *u, const SiftV6Batch *b, const SiftV1ElemBatch *const *eb);
/* the rows of the batch with no lateral relation: the rows the tests keep are one pair each, those the leaves cannot hold are the heap's */
extern void sift_v1_unnest_emit_tested(UnRun *u, const SiftV6Batch *b);
/* a row whose tests the leaves cannot decide: its tests from the heap row, and when the statement keeps it its pair (no lateral relation) or the pairs of its elements */
extern void sift_v1_unnest_tests_from_heap(UnRun *u, uint64 tag, uint32 row);
extern void sift_v1_unnest_setup_tests(UnRun *u);
/* the run of spec (its source not opened: u->in its columns, u->espec its elements when u->has_elems), one batch of a source with the elements of its rows, its end */
extern void sift_v1_unnest_open(UnRun *u, const SiftV6Spec *spec, SiftV6Group *g, Relation heap, Relation index, SiftV6ScanStats *stats, const SiftV6StarRun *star);
extern void sift_v1_unnest_batch(UnRun *u, const SiftV6Batch *b, const SiftV1ElemBatch *const *eb);
/* the rows of the superblocks of range (NULL: every row) into the groups of the open run; keys: those of the dimensions of a star join, which prune the units it reads */
extern void sift_v1_unnest_read(UnRun *u, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const SiftV1Range *range);
extern void sift_v1_unnest_close(UnRun *u);
/*
 * store_ops_unnest_cube.c: the sink that answers units of the open run over host (the index, or the sift_table) from the rollup of their array, into the group of its pipe; NULL when the
 * statement is not one the rollups hold
 */
extern SiftV1UnitSink *sift_v1_unnest_cube_begin(UnRun *u, Relation host);
/*
 * store_ops_unnest_count.c: the sink that answers count(*) of the rows whose list owns one value from the point directories of the segments, into the group of the pipe of the open run, next the
 * sink of the units it does not answer (NULL: they are read); next when the statement is no such count. Not for a participant of a parallel run, whose morsels split the units of a segment
 */
extern SiftV1UnitSink *sift_v1_unnest_count_begin(const UnRun *u, SiftV1UnitSink *next);

#endif							/* SIFT_COL_V1_ENGINE_V1_STORE_OPS_UNNEST_H */
