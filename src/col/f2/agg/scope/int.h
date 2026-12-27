/*
 * col/f2/agg/scope/int.h - the executor of the scope aggregate of Format 2 (run.c, topn.c): the plans of the scope planner (agg/scope/scope.h) read from the summary of col/f2/scope/scope.h.
 */
#ifndef SIFT_COL_F2_AGG_SCOPE_INT_H
#define SIFT_COL_F2_AGG_SCOPE_INT_H

#include "postgres.h"

#include "nodes/extensible.h"

#include "agg/scope/ext.h"
#include "col/f2/scope/scope.h"

typedef struct SiftScopeMerge SiftScopeMerge;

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

/* The values of an SDFLT_IN_SET array (dim_set.c): sorted, each once; missing: a text the dictionary does not hold; empty: the array has no element */
typedef struct SiftScopeDimSet
{
	int64	   *vals;
	int			n;
	bool		has_null;
	bool		missing;
	bool		empty;
} SiftScopeDimSet;

typedef struct SiftScopeJoinKeys
{
	int			nkeys;
	int64	   *keys;
} SiftScopeJoinKeys;

typedef struct SiftScopeFilterExec
{
	int64		str_code;
	bool		str_missing;
	SiftScopeDimSet set;
} SiftScopeFilterExec;

typedef struct SiftScopeDimExec
{
	SiftScopeJoinKeys *joins;
	SiftScopeFilterExec *filters;
} SiftScopeDimExec;

extern PGDLLIMPORT const CustomScanMethods sift_agg_scope_plan_methods;

/* cover.c: Top-N window reach check and live member coverage proofs */
extern bool sift_f2_scope_members_covered(Oid base_oid, Oid summary_oid, int ord, int64 key, const int64 *vals, int nvals);

#endif							/* SIFT_COL_F2_AGG_SCOPE_INT_H */
