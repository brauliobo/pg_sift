/*
 * col/f2/agg/scope/topn_ext.h - multi-key Top-N k-way merge and extended runtime helpers
 * for col/f2/agg/scope/{run.c,run_ext.c,topn.c}.
 */
#ifndef SIFT_COL_F2_AGG_SCOPE_TOPN_EXT_H
#define SIFT_COL_F2_AGG_SCOPE_TOPN_EXT_H

#include "agg/scope/ext.h"
#include "col/f2/agg/scope/int.h"
#include "utils/relcache.h"
#include "utils/snapshot.h"

/* Extended dim executor state: handles FILTER (WHERE dim ...), multi-col dim & LEFT JOIN, MIN/MAX, and F8/INT cast emit */
#define SIFT_SCOPE_DIM_EXT_MAX_KEYS 4096

static inline bool
sift_f2_scope_sorted_has_i64(const int64 *a, int n, int64 key)
{
	int			lo = 0,
				hi = n;

	while (lo < hi)
	{
		const int	mid = lo + (hi - lo) / 2;

		if (a[mid] == key)
			return true;
		if (a[mid] < key)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

typedef struct SiftScopeJoinExt
{
	int64	   *active_fks;
	int			n_active_fks;
	int			n_out;
	uint32		pk_mask;
	int64	   *pk_keys;
	uint8	   *pk_used;
	Datum	   *pk_vals;
	bool	   *pk_nulls;
	int64	  **filter_keys;
	int		   *filter_nkeys;
	bool	   *filter_nulls;
} SiftScopeJoinExt;

typedef struct SiftScopeDimGroupExec
{
	Oid			coll;
	int16		typlen;
	bool		typbyval;
	FmgrInfo   *eq;
	FmgrInfo   *hash;
	Datum		null_val;
	bool		null_isnull;
} SiftScopeDimGroupExec;

typedef struct SiftScopeDerivedInput
{
	int			dim;
	Oid			in_type;
	int32		in_typmod;
	Oid			in_collid;
} SiftScopeDerivedInput;

typedef struct SiftScopeDerivedDim
{
	ExprState  *state;
	TupleTableSlot *slot;
	ExprContext *ectx;
	int			ninputs;
	SiftScopeDerivedInput *inputs;
} SiftScopeDerivedDim;

typedef struct SiftScopeDimExt
{
	bool		use_ext;
	SiftScopeJoinExt *joins;
	SiftScopeDimGroupExec *groups;
	SiftScopeDerivedDim *derived;
	int64	   *fclause_code;
	bool	   *fclause_missing;
	Datum	   *cur_kr_vals;
	bool	   *cur_kr_nulls;
	const SiftScopeMonthWindow *w_cur;
	struct SiftScopeLookupState *lookup;
} SiftScopeDimExt;

extern void sift_f2_scope_map_dim_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
									   const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
									   Datum key, int32 bucket, ScopeTimeGrain grain,
									   SiftScopeEmitRow emit, void *arg, bool *inexact);
struct ScopeAggAcc;

#endif							/* SIFT_COL_F2_AGG_SCOPE_TOPN_EXT_H */
