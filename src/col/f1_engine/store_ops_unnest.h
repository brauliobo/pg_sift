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
#include "agg/unnest/pairs.h"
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

typedef struct UnCol
{
	int			attno;			/* of the source: the attribute of the index, or SIFT_AGG_JLEAF_VATT + the leaf of a key of a document */
	Oid			typid;
	int			scale;
	SiftAggClass cls;
	bool		month;			/* the month of the date, which PostgreSQL finds through timestamptz and the zone of the session: a date is asked of it once while it holds its slot */
	bool		nan_refused;	/* a numeric column one of whose uses folds no NaN (sift_agg_vec_takes_nan): a NaN of a row the batch keeps is refused */
} UnCol;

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
	SiftAggStarRun *star;
	SiftAggPipe *pipe;
	SiftAggSource *src;
	uint64		reread_unit;	/* the unit of the source (its units decoded so far) of the last row read again from the heap: grans_reread counts each once */
	SiftBatchSel bs;
	SiftBatchSel obs;			/* the pairs of a call of emit_pairs */
	int			ncols;
	UnCol		cols[SIFT_AGG_MAX_COLS];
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
	List	   *path_bounds;	/* float8 jsonpath boundary comparisons rechecked on the heap */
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
	SiftUnEmit	em;
	SiftVec		fv[SIFT_AGG_MAX_COLS];	/* the columns of the rows of a batch, those that are months computed */
	uint32	   *pidx;
	uint32	   *eidx;
	MemoryContext bcx;			/* the array of the row being taken apart */
} UnRun;

#endif							/* SIFT_COL_F1_ENGINE_F1_STORE_OPS_UNNEST_H */
