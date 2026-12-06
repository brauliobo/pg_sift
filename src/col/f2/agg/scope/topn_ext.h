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

/* Multi-key Top-N k-way merge: returns up to sp->limit rows across keys[0..nkeys) whose time is in the window w, with each row's winning scope key in *keys_out; false: *why says why the join
 * answers */
extern bool sift_agg_scope_topn_multi(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeMonthWindow *w, const int64 *keys, uint32 nkeys,
									  int tie_leaf, const int *leaves, int nleaves,
									  SiftF2ScopeCell **out, int64 **keys_out, int *nout, const char **why);

/* The value of a cell as a datum of typid */
extern Datum sift_f2_scope_cell_datum(const SiftColDef *d, Oid typid, const SiftF2ScopeCell *c);

/* The rows of a ring whose columns no leaf holds: the index that keeps the summary, the spec, the columns of the tuples (out, tlist) and the leaves of the cells, whose last are the unique key, the
 * ring leaf and the tie leaf (topn_fetch.c) */
typedef struct SiftScopeFetch
{
	Relation	rel;
	const ScopeSpec *sp;
	const SiftAggSpec *out;
	const int  *leaves;
	int			nleaves;
	const List *tlist;
	Snapshot	snap;
} SiftScopeFetch;

/* Each of the n rows fetched by its unique key, the one the ring names when its order values are the cells': its columns of the heap into vals and nulls; false: *why */
extern bool sift_f2_scope_topk_fetch(const SiftScopeFetch *f, const SiftF2ScopeCell *cells, int n, Datum **vals, bool **nulls, uint64 *fetches, const char **why);

/* Extended dim executor state: handles FILTER (WHERE dim ...), JOIN dims GROUP BY d.name, and F8/INT cast emit */
typedef struct SiftScopeDimExt
{
	bool		use_ext;
	int			out_join_idx;			/* index 0..ndim_joins-1 of the 2-col (pk, out_val) dim join, or -1 */
	Oid			out_type;
	int16		out_typlen;
	bool		out_typbyval;
	FmgrInfo   *out_eq;
	FmgrInfo   *out_hash;
	uint32		pk_mask;
	int64	   *pk_keys;
	uint8	   *pk_used;
	Datum	   *pk_vals;
	bool	   *pk_nulls;
	int64	   *fclause_code;			/* per-agg resolved dict code or int64 value for SCOPE_FCLAUSE_DIM_* */
	bool	   *fclause_missing;		/* per-agg dict string not found in canonical dict */
	int			njoin_flt[SCOPE_DIM_JOINS_MAX];
	int64	  **join_flt_keys[SCOPE_DIM_JOINS_MAX];
	int		   *join_flt_nkeys[SCOPE_DIM_JOINS_MAX];
} SiftScopeDimExt;

extern bool sift_f2_scope_dim_ext_needed(CustomScanState *css, const ScopeSpec *sp);
extern bool sift_f2_scope_dim_ext_prepare(CustomScanState *css, const ScopeSpec *sp, SiftF2Scope *sc,
										  SiftScopeDimExec *dx, SiftScopeDimExt *ext);
extern void sift_f2_scope_dim_ext_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
									   const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
									   Datum key, int32 bucket, ScopeTimeGrain grain,
									   SiftScopeEmitRow emit, void *arg, bool *inexact);

/* Collect live months of a key including pair-edited owned members (clamped to w; sets *inexact on wide unindexed spans) */
extern uint32 sift_f2_scope_key_months(SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key,
									   const SiftScopeQueryNeeds *q, const SiftScopeMonthWindow *w,
									   int32 **months_out, bool *inexact);

/* Every row of the key has a time, as its summary node records it with no pair edited since and no added row of a NULL time (nor an excluded one when excl) */
extern bool sift_f2_scope_known_timed(SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key, bool excl);

/* Read year-bucketed and day-bucketed cubes for GROUP BY date_trunc('year'|'day', event_date) */
typedef void (*SiftScopeEmitBucket) (void *arg, const SiftScopeCubeAcc *cube, int64 key, int32 bucket);

extern bool sift_f2_scope_read_years(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeL2Root *root, int64 key,
									 SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w,
									 SiftScopeEmitBucket emit, void *arg, bool *inexact);
extern bool sift_f2_scope_read_quarters(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeL2Root *root, int64 key,
										SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w,
										SiftScopeEmitBucket emit, void *arg, bool *inexact);
extern bool sift_f2_scope_read_days(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeL2Root *root, int64 key,
									SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w,
									SiftScopeEmitBucket emit, void *arg, bool *inexact);

/* Emit one aggregate datum from a cube (handles F8<->numeric and INT<->float8 casts) */
extern Datum sift_f2_scope_agg_datum(const SiftAggCall *a, const SiftScopeCubeAcc *c, bool *isnull);

#endif							/* SIFT_COL_F2_AGG_SCOPE_TOPN_EXT_H */
