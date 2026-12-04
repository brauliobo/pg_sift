/*
 * col/f2/agg/scope/int.h - the executor of the scope aggregate of Format 2 (run.c, topn.c): the plans of the scope planner (agg/scope/scope.h) read from the summary of col/f2/scope/scope.h.
 */
#ifndef SIFT_COL_F2_AGG_SCOPE_INT_H
#define SIFT_COL_F2_AGG_SCOPE_INT_H

#include "postgres.h"

#include "nodes/extensible.h"

#include "agg/scope/ext.h"
#include "col/f2/scope/scope.h"

/* The cells of the leaves (leaves[0 .. nleaves - 1]) of the newest rows of a key under the order of the statement, from its ring and the rows the summary lacks; false: the join answers */
extern bool sift_agg_scope_topn(SiftF2Scope *sc, const ScopeSpec *sp, int64 key, bool no_key, int tie_leaf, const int *leaves, int nleaves, SiftF2ScopeCell **out, int *nout);

typedef struct SiftScopeMerge SiftScopeMerge;
typedef void (*SiftScopeEmit)(void *arg, Datum key, int32 month, const SiftScopeCubeAcc *cube);

extern SiftScopeMerge *sift_scope_merge_begin(const ScopeSpec *spec);
extern void sift_scope_merge_add(SiftScopeMerge *merge, Datum key, int32 month, const ScopeSpec *spec, const SiftScopeCubeAcc *cube);
extern void sift_scope_merge_emit(SiftScopeMerge *merge, SiftScopeEmit emit, void *arg);

typedef struct SiftScopeMonthWindow
{
	bool		ranged;
	bool		empty;
	bool		has_lo;
	bool		hi_max;
	int64		lo;
	int64		hi;
	int32		first;
	int32		last;
} SiftScopeMonthWindow;

/* The value of the time bucket a row of the summary is in: its start as a date or a timestamp, an infinity for the bucket of the infinite rows */
extern Datum sift_f2_scope_bucket_datum(Oid type, ScopeTimeGrain grain, int32 bucket);
/* A bucket of a date leaf that starts at 294277-01-01 or later holds dates that are no timestamp: date_trunc raises on them, and so the bucket has no label */
extern bool sift_f2_scope_bucket_ok(Oid time_type, ScopeTimeGrain grain, int32 bucket);

extern bool sift_f2_scope_month_window(ExprContext *ec, const ScopeSpec *spec, ExprState *const *lo, const Oid *lo_type,
									   ExprState *const *hi, const Oid *hi_type, SiftScopeMonthWindow *w);

#define SIFT_SCOPE_DIM_JOIN_MAX_KEYS 256

typedef struct SiftScopeDimExec
{
	bool		prepared;
	bool		ok;
	int			njoin_keys[SCOPE_DIM_JOINS_MAX];
	int64	   *join_keys[SCOPE_DIM_JOINS_MAX];
	int64		str_code[SCOPE_DIM_FILTERS_MAX];
	bool		str_missing[SCOPE_DIM_FILTERS_MAX];
} SiftScopeDimExec;

typedef void (*SiftScopeEmitRow) (void *arg, Datum *vals, bool *nulls);

extern bool sift_f2_scope_dim_prepare(CustomScanState *css, const ScopeSpec *sp, SiftF2Scope *sc, SiftScopeDimExec *dx);
extern void sift_f2_scope_dim_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx, const SiftScopeCubeAcc *cube,
								   Datum key, int32 month, SiftScopeEmitRow emit, void *arg, bool *inexact);

extern PGDLLIMPORT const CustomScanMethods sift_agg_scope_plan_methods;

#endif							/* SIFT_COL_F2_AGG_SCOPE_INT_H */
