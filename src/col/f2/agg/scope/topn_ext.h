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
	int			fk_leaf_pos[SCOPE_DIM_JOINS_MAX];
	Datum	   *fk_vals[SCOPE_DIM_JOINS_MAX];
	bool	   *fk_nulls[SCOPE_DIM_JOINS_MAX];
} SiftScopeFetch;

/* Each of the n rows fetched by its unique key, the one the ring names when its order values are the cells': its columns of the heap into vals and nulls; false: *why */
extern bool sift_f2_scope_topk_fetch(SiftScopeFetch *f, const SiftF2ScopeCell *cells, int n, Datum **vals, bool **nulls, uint64 *fetches, const char **why);
/* Post-ring dimension enrichment for Scope Top-K (topn_fetch.c): probes each dimension's unique index for the <= limit winning rows */
extern bool sift_f2_scope_topk_enrich(CustomScanState *css, const ScopeSpec *sp, Relation rel, const SiftF2ScopeCell *cells,
									  const int *leaves, int nleaves, int n, const SiftScopeFetch *f,
									  Datum **vals, bool **nulls, const char **why);
/* Full Scope Top-K execution (topn_fetch.c) */
extern bool sift_f2_scope_topk_run(CustomScanState *css, const ScopeSpec *sp, const SiftAggSpec *scan_spec,
								   Relation rel, SiftF2Scope *sc, SiftKeyMap *km, ExprState *limit_expr,
								   const SiftScopeMonthWindow *w, const int64 *keys, uint32 nkeys,
								   Datum ***vals_out, bool ***nulls_out, int *nrows_out, int *cap_out,
								   uint64 *heap_fetches, const char **fallback);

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

typedef struct SiftScopeDimExt
{
	bool		use_ext;
	bool		active_filter;
	int64	   *active_fks[SCOPE_DIM_JOINS_MAX];
	int			n_active_fks[SCOPE_DIM_JOINS_MAX];
	int			n_out[SCOPE_DIM_JOINS_MAX];
	Oid			out_types[SCOPE_DIM_GROUPS_MAX];
	Oid			out_colls[SCOPE_DIM_GROUPS_MAX];
	int16		out_typlens[SCOPE_DIM_GROUPS_MAX];
	bool		out_typbyvals[SCOPE_DIM_GROUPS_MAX];
	FmgrInfo   *out_eq[SCOPE_DIM_GROUPS_MAX];
	FmgrInfo   *out_hash[SCOPE_DIM_GROUPS_MAX];
	Datum		null_vals[SCOPE_DIM_GROUPS_MAX];
	bool		null_nulls[SCOPE_DIM_GROUPS_MAX];
	uint32		pk_mask[SCOPE_DIM_JOINS_MAX];
	int64	   *pk_keys[SCOPE_DIM_JOINS_MAX];
	uint8	   *pk_used[SCOPE_DIM_JOINS_MAX];
	Datum	   *pk_vals[SCOPE_DIM_JOINS_MAX];
	bool	   *pk_nulls[SCOPE_DIM_JOINS_MAX];
	int64	   *fclause_code;			/* per-agg resolved dict code or int64 value for SCOPE_FCLAUSE_DIM_* */
	bool	   *fclause_missing;		/* per-agg dict string not found in canonical dict */
	int			njoin_flt[SCOPE_DIM_JOINS_MAX];
	int64	  **join_flt_keys[SCOPE_DIM_JOINS_MAX];
	int		   *join_flt_nkeys[SCOPE_DIM_JOINS_MAX];
	bool	   *join_flt_null[SCOPE_DIM_JOINS_MAX];
	Datum	   *cur_kr_vals;
	bool	   *cur_kr_nulls;
	const SiftScopeMonthWindow *w_cur;
	ExprState  *derived_state[SCOPE_DIM_GROUPS_MAX];
	TupleTableSlot *derived_slot[SCOPE_DIM_GROUPS_MAX];
	ExprContext *derived_ectx[SCOPE_DIM_GROUPS_MAX];
	Oid			derived_in_type[SCOPE_DIM_GROUPS_MAX];
} SiftScopeDimExt;

extern bool sift_f2_scope_ext_cell_matches(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExec *dx,
										   const int64 *keys, const int *dim_slot, bool *inexact);
extern bool sift_f2_scope_ext_filter_matches(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExec *dx,
											 const SiftScopeDimExt *ext, int j, int fc,
											 const int64 *keys, const int *dim_slot, bool *inexact);
extern bool sift_f2_scope_ext_bin_ok(const SiftScopeCubeAcc *cube, int attno);
extern uint64 sift_f2_scope_ext_bin_cnt(SiftScopeShape shape, const SiftScopeGroupBins *bins, const SiftScopeGroupM *gm,
										int attno, uint64 cnt, int fclause, bool allow_null);
extern Datum sift_f2_scope_ext_dim_group_datum(const ScopeSpec *sp, const SiftF2Scope *sc, int slot, int64 gkey, bool *isnull);
extern bool sift_f2_scope_resolve_dim_out(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExt *ext,
										 const int64 *keys, const int *dim_slot, Datum *rvals, bool *rnulls, bool *inexact);
extern bool sift_f2_scope_ext_pk_lookup(const SiftScopeDimExt *ext, int join_idx, int64 pk, int attr_idx, Datum *val_out, bool *null_out);
extern void sift_f2_scope_map_dim_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx,
									   const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
									   Datum key, int32 bucket, ScopeTimeGrain grain,
									   SiftScopeEmitRow emit, void *arg, bool *inexact);

extern bool sift_f2_scope_dim_ext_needed(CustomScanState *css, const ScopeSpec *sp);
extern int	sift_f2_scope_dim_ext_prepare(CustomScanState *css, const ScopeSpec *sp, SiftF2Scope *sc,
										  SiftScopeDimExec *dx, SiftScopeDimExt *ext, bool retry_active);
extern bool sift_f2_scope_collect_active_fks(const ScopeSpec *sp, const SiftScopeCubeAcc *cubes, int ncubes, SiftScopeDimExt *ext);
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
extern bool sift_f2_scope_window_month_cube(SiftF2Scope *sc, int64 key, SiftScopeQueryNeeds q,
											const SiftScopeMonthWindow *w, int32 month, SiftScopeCubeAcc *out, bool *inexact);
extern bool sift_f2_scope_read_cube(SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key,
									SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w,
									SiftScopeCubeAcc *out, bool *inexact);

/* Emit one aggregate datum from a cube (handles F8<->numeric and INT<->float8 casts) */
extern Datum sift_f2_scope_agg_datum(const SiftAggCall *a, const SiftScopeCubeAcc *c, bool *isnull);

#endif							/* SIFT_COL_F2_AGG_SCOPE_TOPN_EXT_H */
