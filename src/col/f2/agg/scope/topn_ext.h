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

typedef struct SiftScopeFetchDim
{
	int			leaf_pos;
	Datum	   *vals;
	bool	   *nulls;
} SiftScopeFetchDim;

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
	SiftScopeFetchDim *dims;
} SiftScopeFetch;

/* Each of the rows in [start, n) fetched by its unique key, filling output columns only for rows >= out_start; false: *why */
extern bool sift_f2_scope_topk_fetch(SiftScopeFetch *f, const SiftF2ScopeCell *cells, int start, int out_start, int n,
									 Datum **vals, bool **nulls, uint64 *fetches, const char **why);
/* Post-ring dimension enrichment for Scope Top-K (topn_fetch.c): validates inner-join eligibility over [0, n) and enriches output columns over [out_start, n) */
extern bool sift_f2_scope_topk_enrich(CustomScanState *css, const ScopeSpec *sp, Relation rel, const SiftF2ScopeCell *cells,
									  const int *leaves, int nleaves, int out_start, int n, const SiftScopeFetch *f,
									  Datum **vals, bool **nulls, const char **why);
/* Full Scope Top-K execution (topn_fetch.c) */
extern bool sift_f2_scope_topk_run(CustomScanState *css, const ScopeSpec *sp, const SiftAggSpec *scan_spec,
								   Relation rel, SiftF2Scope *sc, SiftKeyMap *km, ExprState *limit_expr, ExprState *offset_expr,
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
extern void sift_f2_scope_merge_minmax(int64 *minp, int64 *maxp, int64 smin, int64 smax, bool flt, bool first);
extern int	sift_f2_scope_build_slot_groups(const ScopeSpec *sp, int *slot_grp, int *grp_rep);
extern bool sift_f2_scope_select_dim(const SiftScopeCubeAcc *cube, int use_rollup, uint32 dim_mask,
									 const SiftScopeDim **sd_out, uint32 *nk_out,
									 uint8 *rdims_out, int dim_slot[SIFT_SCOPE_DIMS_CAP]);
extern bool sift_f2_scope_dim_setup(const ScopeSpec *sp, const SiftScopeDimExt *ext, const SiftScopeCubeAcc *cube,
									const SiftScopeDim **sd_out, uint32 *nk_out, int *dim_slot, bool *has_dist_out);
struct ScopeAggAcc;
extern void sift_f2_scope_map_dim_acc(const ScopeSpec *sp, const SiftF2Scope *sc, const SiftScopeDimExec *dx,
									  const SiftScopeDimExt *ext, SiftScopeShape shape,
									  const int64 *keys, const int *dim_slot, uint64 cnt, const SiftScopeGroupM *gm,
									  const SiftScopeGroupExt *ge, const SiftScopeGroupBins *gb, int attno,
									  struct ScopeAggAcc *aggs, bool *has_rows, bool *inexact);
extern bool sift_f2_scope_can_ent_month_dist(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeMonthWindow *w,
											 ScopeTimeGrain grain, int32 bucket, const SiftScopeCubeAcc *cube,
											 int32 *mo_lo, int32 *mo_hi, const int64 **ids_out, uint32 *nent_out);
extern void sift_f2_scope_read_ent_cube(SiftF2Scope *sc, const ScopeSpec *sp, int64 id,
										int32 mo_lo, int32 mo_hi, SiftScopeSpan span,
										const SiftScopeCubeAcc *cube, SiftScopeCubeAcc *ec);
extern const SiftScopeDim *sift_f2_scope_ent_dim_view(const ScopeSpec *sp, const SiftScopeCubeAcc *ec);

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
