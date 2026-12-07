/*
 * col/f2/agg/two_scope/int.h - shared state between plan, collect, and emit of two-level scope summary execution.
 */
#ifndef SIFT_COL_F2_AGG_TWO_SCOPE_INT_H
#define SIFT_COL_F2_AGG_TWO_SCOPE_INT_H

#include "postgres.h"

#include "access/tupdesc.h"
#include "nodes/execnodes.h"
#include "utils/rel.h"

#include "agg/star/star.h"
#include "agg/two/hash.h"
#include "agg/unnest/cells_two.h"
#include "col/am/preds.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/two_scope.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/list_meas.h"

#define TWO_SCOPE_MAX_DIM_FILTERS	16

typedef struct DaySpan
{
	int64		lo;				/* inclusive DateADT, PG_INT64_MIN = -inf */
	int64		hi;				/* inclusive DateADT, PG_INT64_MAX = +inf */
} DaySpan;

typedef struct DimFilter
{
	int			dim;
	int			pred_idx;
	bool		is_str;
	int64		str_code;
	bool		str_missing;
	int64	   *set_codes;
	bool	   *set_missing;
	int			nset;
} DimFilter;

typedef struct KeySlotBind
{
	int			dim;			/* scope dim ordinal for STWO_KEY_ATTR, else -1 */
	bool		is_str;
} KeySlotBind;

typedef struct AggSlotPlan
{
	uint8		bin_mask;
	int8		enum_idx;
	bool		need_bins;
	bool		is_dist_ent;
} AggSlotPlan;

typedef struct TwoEmitGroup
{
	bool		has_period;
	uint32		period_row;
	bool		has_month;
	int32		month_bucket;
	bool		has_dim_keys;
	int64		dim_keys[SIFT_SCOPE_DIMS_CAP];
	uint64		cnt;
	SiftScopeLeafAgg avg_leaf;
	SiftScopeLeafAgg cnt_leaf;
	SiftScopeLeafAgg enum_leaf[SIFT_SCOPE_LIST_ENUM_MAX];
	bool		has_bins;
	SiftScopeGroupBins avg_bins;
	bool		has_minmax;
	int64		min_bits;
	int64		max_bits;
	bool		has_eids;
	uint32	   *eids;
	uint32		neids;
} TwoEmitGroup;

typedef struct TwoScopePlan
{
	const SiftAggSpec *outer_spec;
	const SiftTwoExtPlan *ext;
	const SiftAggSpec *inner_spec;
	const SiftF2Store *store;
	Relation	index;
	int			ord;
	int			excl_col;
	int			rdim_idx;
	const SiftStarDim *rdim;
	const SiftStarDim *scope_dim;
	const SiftScopeListMeasure *lm;
	SiftScopeListMeasures list_copy;
	SiftF2ScopeCfg cfg;
	uint32		measures;
	uint32		list_need_mask;
	uint32		dim_mask;
	uint32		used_enum_mask;
	bool		need_bins;
	bool		need_minmax;
	bool		need_dist_ent;
	bool		has_month_key;
	int			val_ecol;
	const SiftColPred *preds;
	int			npred;
	DimFilter	dflt[TWO_SCOPE_MAX_DIM_FILTERS];
	int			ndflt;
	DaySpan		base_spans[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int			n_base_spans;
	KeySlotBind kbind[SIFT_AGG_MAX_KEYS];
	KeySlotBind skbind[SIFT_STAR_MAX_KEYS];
	AggSlotPlan aplan[SIFT_TWO_CELLS_MAX_AGGS];
} TwoScopePlan;

extern int	two_scope_merge_day_spans(DaySpan *sp, int n);
extern int	two_scope_intersect_day_spans(const DaySpan *a, int na, const DaySpan *b, int nb, DaySpan *out);
extern bool two_scope_rdim_bounds_of(const SiftStarDim *dim, uint32 r, int64 *lo_out, int64 *hi_out);
extern void two_scope_prepare_dim_filters(TwoScopePlan *tp, const SiftF2Scope *sc);
extern bool two_scope_collect_span_cube(const TwoScopePlan *tp, SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key,
										const SiftScopeQueryNeeds *q, const DaySpan *spans, int nspans,
										bool has_period, uint32 period_row, bool has_month, int32 month_bucket,
										TwoEmitGroup **out_io, uint32 *nout_io, uint32 *cap_io);
extern bool two_scope_collect_months_for_spans(const TwoScopePlan *tp, SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key,
											   const SiftScopeQueryNeeds *q, const DaySpan *spans, int nspans,
											   bool has_period, uint32 period_row,
											   TwoEmitGroup **out_io, uint32 *nout_io, uint32 *cap_io);
extern void two_scope_emit_groups(const TwoScopePlan *tp, const SiftF2Scope *sc, SiftAggGroup *outer_group,
								  struct TwoHash *spine_hash, TupleDesc arm_desc, const TwoEmitGroup *groups, uint32 ngroups);

#endif							/* SIFT_COL_F2_AGG_TWO_SCOPE_INT_H */
