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
typedef void (*SiftScopeEmit)(void *arg, Datum key, int32 month, const SiftScopeCubeAcc *cube);

extern SiftScopeMerge *sift_scope_merge_begin(const ScopeSpec *spec);
extern void sift_scope_merge_add(SiftScopeMerge *merge, Datum key, int32 month, const ScopeSpec *spec, int dset_filter_meas, const SiftScopeCubeAcc *cube);
extern int	sift_scope_merge_dset1_meas(const SiftScopeMerge *merge);
extern void sift_scope_merge_emit(SiftScopeMerge *merge, SiftScopeEmit emit, void *arg);
extern void sift_scope_merge_emit_counted(SiftScopeMerge *merge, SiftScopeEmit emit, void *arg, int64 *nkeys_out);
extern void sift_scope_merge_free(SiftScopeMerge *merge);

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

/* Quarter bucket helpers (rolled up from 3 monthly slices) */
extern int32 sift_scope_quarter_of(int32 month_id);
extern int64 sift_scope_quarter_end(int32 quarter_id);
/* The value of the time bucket a row of the summary is in: its start as a date or a timestamp, an infinity for the bucket of the infinite rows */
extern bool sift_f2_scope_bucket_months(ScopeTimeGrain grain, int32 bucket, int32 *lo, int32 *hi);
extern Datum sift_f2_scope_bucket_datum(const ScopeSpec *sp, ScopeTimeGrain grain, int32 bucket);
/* A bucket of a date leaf that starts at 294277-01-01 or later holds dates that are no timestamp: date_trunc raises on them, and so the bucket has no label */
extern bool sift_f2_scope_bucket_ok(const ScopeSpec *sp, ScopeTimeGrain grain, int32 bucket);
/* True when date::timestamptz stays in the same UTC bucket as the stored DATE across the entire bucket in session_timezone */
extern bool sift_f2_scope_date_utc_bucket_safe(ScopeTimeGrain grain, int32 bucket);

extern bool sift_f2_scope_month_window(ExprContext *ec, const ScopeSpec *spec, ExprState *const *lo, const Oid *lo_type,
									   ExprState *const *hi, const Oid *hi_type, SiftScopeMonthWindow *w);
extern void sift_f2_scope_apply_period_shift(List *scopes, ScopeSpec *spec0, int period);

/* What names the keys of a run (keys.c): the expression of the statement (NULL: none; array: of an array type, key_type its element), the child of the relations joined to the key (NULL: none) */
typedef struct SiftScopeKeyArgs
{
	ExprState  *key;
	Oid			key_type;
	bool		array;
	PlanState  *rel;
	SiftKeyMap *km;
	ExprContext *ec;
	int			n_group_cols;	/* key_rels: number of group columns after col 1 (0: none) */
} SiftScopeKeyArgs;

/* The next row of a child the node reads before the summary (the keys, a dimension): in the query's context, where the child keeps what it opens for every rescan */
extern TupleTableSlot *sift_f2_scope_child_next(PlanState *child);
/* The keys of the run, sorted, each once, palloc'd, and how many; false: the joined relations give more than SIFT_SCOPE_KEY_REL_MAX_KEYS */
extern bool sift_f2_scope_key_list(const SiftScopeKeyArgs *a, int64 **keys, uint32 *nkeys,
								   Datum ***group_vals_out, bool ***group_nulls_out);

typedef struct SiftScopeKrGroup
{
	Datum	   *vals;
	bool	   *nulls;
	int64	   *keys;
	uint32		nkeys;
} SiftScopeKrGroup;

extern void sift_f2_scope_group_kr(const ScopeSpec *sp, const int64 *keys, uint32 nkeys,
								   Datum *const *kr_vals, bool *const *kr_nulls,
								   SiftScopeKrGroup **groups_out, uint32 *ngroups_out);

#define SIFT_SCOPE_DIM_JOIN_MAX_KEYS 4096
#define SIFT_SCOPE_KEY_REL_MAX_KEYS 65536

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

extern void sift_f2_scope_dim_sets_prepare(CustomScanState *css, const ScopeSpec *sp, const SiftF2Scope *sc, SiftScopeDimExec *dx);
extern void sift_f2_scope_dim_set_init_preds(const SiftColPred *pr, const SiftF2Scope *sc, bool is_str, SiftScopeDimSet *out);
extern bool sift_f2_scope_dim_set_match(const SiftScopeDimSet *set, bool neg, SiftScopeDimKind kind, int64 v, bool *inexact);

typedef void (*SiftScopeEmitRow) (void *arg, Datum *vals, bool *nulls);

extern bool sift_f2_scope_dim_prepare(CustomScanState *css, const ScopeSpec *sp, SiftF2Scope *sc, SiftScopeDimExec *dx);
extern void sift_f2_scope_dim_emit(const ScopeSpec *sp, SiftF2Scope *sc, const SiftScopeDimExec *dx, const SiftScopeCubeAcc *cube,
								   Datum key, int32 month, SiftScopeEmitRow emit, void *arg, bool *inexact);

typedef void (*SiftScopeAddRowFn) (void *arg, const SiftScopeCubeAcc *c, int64 key, int32 month);

#define DIST_FALLBACK_MAX_MEMBERS	512

/* run_member.c: filtered COUNT(DISTINCT member) Tier 2 fallback & perset=entity (by_member) reader */
extern SiftScopeSpan sift_f2_scope_window_span(const SiftScopeMonthWindow *w);
extern bool sift_f2_scope_has_agg_kind(const ScopeSpec *sp, bool distinct);
extern bool sift_f2_scope_is_scalar(const ScopeSpec *sp);
extern bool sift_f2_scope_col_check(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeMonthWindow *w,
									ScopeTimeGrain grain, int32 month, const SiftAggCall *a,
									const SiftScopeCubeAcc *c, int dset1_meas, uint64 *dval_out, bool *is_dist);
extern bool sift_f2_scope_dist_check(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeMonthWindow *w,
									 ScopeTimeGrain grain, int32 month, const SiftAggCall *a,
									 const SiftScopeCubeAcc *c, int dset1_meas, uint64 *val_out);
extern bool sift_f2_scope_read_member(SiftF2Scope *sc, const ScopeSpec *sp, ScopeTimeGrain grain,
									  const SiftScopeMonthWindow *w, int64 key,
									  SiftScopeAddRowFn add_row, void *add_arg,
									  SiftScopeCubeAcc *rollup_out, bool *has_rollup,
									  uint64 *keys_read, bool *inexact, const char **fallback);
extern bool sift_f2_scope_read_months(SiftF2Scope *sc, const ScopeSpec *sp, ScopeTimeGrain grain, bool merging,
									  const SiftScopeL2Root *root, int64 key, SiftScopeQueryNeeds q,
									  const SiftScopeMonthWindow *w, SiftScopeAddRowFn add_row, void *add_arg,
									  uint64 *keys_read, bool *inexact, const char **fallback);
extern bool sift_f2_scope_read_merged(SiftF2Scope *sc, const ScopeSpec *sp, const int64 *keys, uint32 nkeys,
									  const SiftScopeQueryNeeds *q, const SiftScopeMonthWindow *w,
									  SiftScopeAddRowFn add_row, void *add_arg, uint64 *keys_read,
									  int64 *merged_keys, bool *inexact);
extern SiftScopeSpan sift_f2_scope_union_window_spans(const SiftScopeMonthWindow *wins, int np);
extern SiftF2Scope *sift_f2_scope_open_summary(Relation rel, const ScopeSpec *sp, SiftKeyMap *km, Snapshot snap,
											   SiftScopeSpan span, const int64 *keys, uint32 nkeys);
extern void sift_f2_scope_init_bound_exprs(PlanState *ps, const List *exprs, int n, int *at, ExprState ***out, Oid **types);

/* run_map_each.c: CROSS JOIN LATERAL jsonb_each(map) O(1) emission over complete map slots */
extern void sift_f2_scope_map_each_emit(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeMonthWindow *w,
										ScopeTimeGrain grain, int d1m, Datum key, int32 month,
										const SiftScopeCubeAcc *c, const Datum *kr_vals, const bool *kr_nulls,
										int64 merged_keys, Datum member_key_datum, TupleDesc tdesc,
										SiftScopeEmitRow emit, void *arg, bool *inexact);
extern bool sift_f2_scope_fill_common_col(const ScopeSpec *sp, ScopeTimeGrain grain, Datum key, int32 month,
										  Datum member_key_datum, int ci, Datum *v);
extern void sift_f2_scope_bin_band_emit(const ScopeSpec *sp, ScopeTimeGrain grain, Datum key, int32 month,
										const SiftScopeCubeAcc *c, const Datum *kr_vals, const bool *kr_nulls,
										Datum member_key_datum, SiftScopeEmitRow emit, void *arg, bool *inexact);
extern bool sift_f2_scope_bin_band_emit_leaf(const ScopeSpec *sp, ScopeTimeGrain grain, Datum key, int32 month,
											 const SiftScopeLeafAgg *l, int map_slot_rep, const Datum *kr_vals,
											 const bool *kr_nulls, Datum member_key_datum, SiftScopeEmitRow emit, void *arg);

extern PGDLLIMPORT const CustomScanMethods sift_agg_scope_plan_methods;

/* cover.c: Top-N window reach check and live member coverage proofs */
extern bool sift_f2_scope_meta_topk_in_reach(const SiftScopeMeta *meta, const int64 *keys, int nkeys, int64 hi, int want);
extern bool sift_f2_scope_members_covered(Oid base_oid, Oid summary_oid, int ord, int64 key, const int64 *vals, int nvals);
extern bool sift_f2_scope_verify_member_cover(CustomScanState *css, const ScopeSpec *sp, Relation base, const SiftF2Scope *sc,
											  SiftKeyMap *km, Snapshot snap, ExprState *member_cover, Oid member_cover_type,
											  const int64 *keys, uint32 nkeys, const char **fallback);

#endif							/* SIFT_COL_F2_AGG_SCOPE_INT_H */
