/*
 * col/f2/agg/scope/run.h - the state of the scope node of Format 2 that run.c drives and run_read.c reads the summary into.
 */
#ifndef SIFT_COL_F2_AGG_SCOPE_RUN_H
#define SIFT_COL_F2_AGG_SCOPE_RUN_H

#include "postgres.h"

#include "nodes/extensible.h"
#include "utils/tuplestore.h"

#include "agg/engine.h"
#include "col/f2/agg/scope/lookup.h"
#include "col/f2/scope/xstats.h"
#include "core/memtrack.h"

typedef struct ScopeState
{
	CustomScanState css;
	ScopeSpec  *spec;
	List	   *scopes;
	SiftScopeMerge *merge;
	Relation	rel;			/* the index that keeps the summary, or the sift_table */
	ExprState  *key;
	Oid			key_type;
	SiftKeyMap *km;				/* the codes of a text, varchar or uuid key of the scope (the statement's own map), NULL for an integer key */
	ExprState **lo;
	Oid		   *lo_type;
	ExprState **hi;
	Oid		   *hi_type;
	ExprState  *limit;
	ExprState  *offset;
	ExprState  *member_cover;
	Oid			member_cover_type;
	MemoryContext rcx;
	MemoryContext row_cx;
	Tuplestorestate *ts;
	TupleTableSlot *ts_slot;
	SiftMemTracker mt;
	bool		mt_init;
	bool		started;
	bool		from_summary;
	bool		emit_key;
	Datum	  **vals;
	bool	  **nulls;
	int			nrows;
	int			cap_rows;
	int			at;
	uint64		keys_read;
	int64		merged_keys;	/* of the cube the keys of a list or of the summary add up to: those that hold a row */
	int64		nkeys;			/* the keys the run had (-1: not run) */
	const char *fallback;		/* why the run took the join (NULL: it read the summary) */
	SiftAggSpec *scan_spec;				/* the newest rows of a key (spec->topk): the columns of the rows */
	bool		inexact;		/* a minimum or maximum cannot be kept after the pair edits, a measure holds NaNs of distinct bits, or a bucket has no label: the join answers */
	SiftScopeServeMode mode;	/* how the summary served the read */
	SiftF2Scope *sc;			/* active summary during read_summary for dim_run */
	SiftScopeDimExec dx;		/* prepared dim join keys & dict codes */
	SiftScopeDimExt dim_ext;	/* extended dim filters, output dim join map, F8<->numeric */
	SiftScopeLookupState *lookup;	/* period-invariant deferred lookup tables for one scope_run */
	ScopeTimeGrain time_grain;	/* month / year / day when spec->by_month is set */
	int			period;			/* the period being read, whose labels its tuples carry */
	uint64		heap_fetches;	/* the rows of a ring fetched by their unique key */
	Datum	   *cur_kr_vals;
	bool	   *cur_kr_nulls;
	Datum	  **kr_vals;
	bool	  **kr_nulls;
	SiftScopeMonthTable *kr_mt;
	bool		buf_cubes;
	SiftScopeCubeAcc *pcubes;
	int64	   *pkey;
	int32	   *pmonth;
	int			npending;
	int			cap_pending;
	const SiftScopeMonthWindow *w_cur;
	int			dset1_meas;
	Datum		member_key_datum;
	bool		member_is_null;
	SiftScopeExecStats xs;		/* EXPLAIN (ANALYZE): what the reads of the summary did */
} ScopeState;

static inline Datum key_datum(const ScopeState *st, int64 key) { return sift_scope_key_datum(st->spec->key_type, st->km, key); }

extern void sift_f2_scope_dim_push_row(void *arg, Datum *v, bool *n);
extern void sift_f2_scope_add_row(ScopeState *st, const SiftScopeCubeAcc *c, int64 key, int32 month);
extern bool sift_f2_scope_read_summary(ScopeState *st, SiftF2Scope *sc, const SiftScopeMonthWindow *w, const int64 *keys, uint32 nkeys);
extern bool sift_f2_scope_list_cube_run(ScopeState *st, SiftF2Scope *sc, const SiftScopeMonthWindow *w, const int64 *keys, uint32 nkeys);

#endif							/* SIFT_COL_F2_AGG_SCOPE_RUN_H */
