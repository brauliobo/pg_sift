/*
 * col/f2/agg/preagg_elem.h - shared helpers for Format 2 element/list pre-aggregate execution
 * (per-cell dimension predicate filtering, month-bucket period/date matching, and OR-of-ANDs vqual evaluation).
 */
#ifndef SIFT_COL_F2_AGG_PREAGG_ELEM_H
#define SIFT_COL_F2_AGG_PREAGG_ELEM_H

#include "agg/star/star.h"
#include "col/f2/f2.h"
#include "col/f2/agg/preagg.h"

#define SIFT_PREAGG_VQUAL_MAX_SPANS 32

typedef struct SiftPreaggFilterDim
{
	const struct SiftStarDim *dim;
	int			raw_leaf;
} SiftPreaggFilterDim;

typedef struct SiftPreaggDictPred
{
	Node	   *expr;
	AttrNumber	attno;
	Oid			vartype;
	int32		typmod;
	Oid			collid;
	int			col;
} SiftPreaggDictPred;

typedef struct SiftPreaggDictMask
{
	const SiftGranuleDict *dict;
	uint32		n;
	bool		null_pass;
	uint64	   *bits;
} SiftPreaggDictMask;

typedef struct SiftPreaggVqual
{
	bool		always_true;
	bool		key_absent;
	Oid			vartype;
	int			attno;
	int			leaf;
	List	   *absent_zones;
	SiftColPred excl[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int			nexcl;
	SiftPreaggDictPred dpred[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int			ndpred;
	int			nspans;
	int64		lo[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int64		hi[SIFT_PREAGG_VQUAL_MAX_SPANS];
} SiftPreaggVqual;

struct SiftPredSet;

typedef struct SiftPreaggElemBind
{
	int		   *pred_dim;
	int			excl_dim[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int			dpred_dim[SIFT_PREAGG_VQUAL_MAX_SPANS];
	SiftPreaggDictMask *dpred_masks;
	struct SiftPredSet *excl_psets;
	SiftPreaggVqual *vq;
	bool		vq_implied;
	const SiftZone *vq_zones;
	bool		vq_zones_done;
	int			vq_month_dim;
	int			range_month_dim;
	bool		range_day_only;
	int			month_key_dim;
	int64		cal_stride;
	Oid			cal_typid;
	bool		cal_date_source;
	const SiftZone *month_zones;
	bool		month_zones_done;
	const SiftPreaggFilterDim *fdims;
	int			nfdims;
	int			fdim_cube[SIFT_STAR_MAX_DIMS];
} SiftPreaggElemBind;

static inline bool
sift_agg_preagg_month_dim(uint8 kind)
{
	return kind == SIFT_PDIM_MONTH || kind == SIFT_PDIM_DATE_MONTH;
}

static inline bool
sift_agg_preagg_date_day_dim(uint8 kind)
{
	return kind == SIFT_PDIM_INT64 || kind == SIFT_PDIM_DATE_DAY;
}

static inline bool
sift_agg_preagg_any_month_dim(uint8 kind)
{
	return kind == SIFT_PDIM_MONTH ||
		kind == SIFT_PDIM_DATE_MONTH ||
		kind == SIFT_PDIM_TS_MONTH;
}

static inline bool
sift_agg_preagg_day_is_month_start(int64 day)
{
	return day >= SIFT_PAG_MONTH_DAY_MIN && day <= SIFT_PAG_MONTH_DAY_MAX &&
		(int64) sift_pag_month_first_day(sift_pag_date_month((int32) day)) == day;
}

static inline bool
sift_agg_preagg_day_is_month_end(int64 day)
{
	return day >= SIFT_PAG_MONTH_DAY_MIN && day <= SIFT_PAG_MONTH_DAY_MAX &&
		(int64) sift_pag_month_first_day(sift_pag_date_month((int32) day) + 1) - 1 == day;
}

static inline int32
sift_agg_preagg_cell_day(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int dim)
{
	const int64 key = grp->keys[dim];

	if (cd->dim_kind[dim] == SIFT_PDIM_INT64)
		return (int32) key;
	if (!sift_ts_finite(key))
		return key < 0 ? PG_INT32_MIN : PG_INT32_MAX;
	return (int32) sift_pag_floor_div(key, SIFT_PAG_DAY_US);
}

extern int32 sift_agg_preagg_cell_month(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int dim);
extern bool sift_agg_preagg_cal_value(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int dim,
									  int64 stride, Oid typid, bool date_source, bool check_tz, int64 *out);

struct SiftPredSet;
struct SiftStarDim;

typedef enum SiftPreaggPredPass
{
	SIFT_PPASS_NONE = 0,
	SIFT_PPASS_FULL,
	SIFT_PPASS_PARTIAL_MONTH
} SiftPreaggPredPass;

typedef struct SiftPreaggDateSpan
{
	int32		lo;
	int32		hi;
} SiftPreaggDateSpan;

typedef struct SiftPreaggMonthDaySplit
{
	bool		has_interior;
	int32		first_month;
	int32		last_month;
	int32		interior_lo;
	int32		interior_hi;
	int			nboundary;
	SiftPreaggDateSpan boundary[2];
} SiftPreaggMonthDaySplit;

typedef struct SiftPreaggMonthPlan
{
	bool		partial;
	bool		any_boundary;
	int			month_dim;
	int			date_leaf;
	int			nmonths;
	int32	   *months;
} SiftPreaggMonthPlan;

extern bool sift_agg_preagg_split_month_day(int32 lo, int32 hi, SiftPreaggMonthDaySplit *out);
extern bool sift_agg_preagg_find_date_span(const SiftColPred *preds, int npred,
										   const SiftColSchema *schema,
										   int *lo_idx_out, int *hi_idx_out,
										   int *date_leaf_out,
										   SiftPreaggMonthDaySplit *split_out);
extern bool sift_agg_preagg_cube_is_month_for_leaf(const SiftPreaggCubeDesc *cd, int date_leaf);
extern bool sift_agg_preagg_cube_is_day_for_leaf(const SiftPreaggCubeDesc *cd, int date_leaf);
extern int64 sift_agg_preagg_full_month_days(int64 lo, int64 hi);
extern bool sift_agg_preagg_cube_has_month_dim(const SiftPreaggCubeDesc *cd);
extern bool sift_agg_preagg_date_bounds_month_viable(const struct SiftStarDim *rdim,
													 int range_leaf,
													 const SiftColPred *preds, int npred,
													 int date_leaf, bool allow_partial,
													 bool *decided);
extern bool sift_agg_preagg_date_span_to_dim(SiftPreaggDimKind kind,
											 int64 dlo, int64 dhi,
											 int64 *lo_out, int64 *hi_out);

/* preagg_elem.c: predicate binding & per-cell evaluation on cube dimensions (including SIFT_PDIM_MONTH) */
extern bool sift_agg_preagg_pred_on_dim(const SiftColDef *d, const SiftColPred *p, SiftPreaggDimKind kind);
extern bool sift_agg_preagg_pred_partial_month_dim(const SiftColDef *d, const SiftColPred *p, SiftPreaggDimKind kind);
extern ZoneVerdict sift_agg_preagg_month_pred_verdict(const SiftColPred *p, int32 month_id);
extern bool sift_agg_preagg_dim_passes(const SiftPreaggCubeDesc *cd, const SiftKeyDict *dicts,
									   const SiftPreaggGroupHdr *grp, int d,
									   const SiftColPred *p, struct SiftPredSet *ps);
extern bool sift_agg_preagg_preds_pass_dims(const SiftF2GranOffer *o, MemoryContext pcx,
											const SiftColPred *preds, int npred,
											struct SiftPredSet *psets, const int *pred_dim,
											const SiftPreaggCubeDesc *cd, SiftPreaggPredBind *pb);
extern SiftPreaggPredPass sift_agg_preagg_preds_pass_or_partial(const SiftF2GranOffer *o, MemoryContext pcx,
																const SiftColPred *preds, int npred,
																struct SiftPredSet *psets, const int *pred_dim,
																const SiftPreaggCubeDesc *cd, SiftPreaggPredBind *pb,
																bool allow_partial, int *month_dim_out, int *date_leaf_out);
extern bool sift_agg_preagg_preds_unusable_in_part(const SiftF2GranOffer *o, MemoryContext pcx,
												   const SiftColPred *preds, int npred,
												   struct SiftPredSet *psets, const int *pred_dim,
												   const SiftPreaggCubeDesc *cd, SiftPreaggPredBind *pb);
extern bool sift_agg_preagg_preds_unusable_in_part_ex(const SiftF2GranOffer *o, MemoryContext pcx,
													  const SiftColPred *preds, int npred,
													  struct SiftPredSet *psets, const int *pred_dim,
													  const SiftPreaggCubeDesc *cd, SiftPreaggPredBind *pb,
													  bool allow_partial);
extern bool sift_agg_preagg_load_range_zone(const SiftF2GranOffer *o, MemoryContext pcx, int phys, SiftPreaggPredBind *pb,
											SiftZone *part_z, const SiftZone **z_out, bool *empty_out);
extern bool sift_agg_preagg_range_rows_distinct_ok(const struct SiftStarDim *dim, const int *rpay, int nkeys,
												   const uint32 *rows, uint32 nmatch);
extern bool sift_agg_preagg_partial_months(const SiftF2GranOffer *o, MemoryContext pcx,
										   const SiftPreaggCubeDesc *cd, const SiftColPred *preds, int npred,
										   const int *pred_dim, const struct SiftStarDim *rdim, int range_leaf,
										   bool distinct_pay, const int *rpay, int nkeys,
										   SiftPreaggPredBind *pb, const SiftPreaggElemBind *eb,
										   int month_dim, int date_leaf,
										   uint32 **match_rows, uint32 *match_cap,
										   SiftPreaggMonthPlan *out);
extern bool sift_agg_preagg_cell_preds_pass(const SiftF2GranOffer *o, const SiftColPred *preds, int npred,
											const SiftPreaggCubeDesc *cd, const SiftKeyDict *dicts,
											const SiftPreaggGroupHdr *grp, const int *pred_dim,
											struct SiftPredSet *psets);

/* preagg_elem.c: month-bucket period range matching and DateADT timezone/month helpers */
extern bool sift_agg_preagg_range_month_aligned(const struct SiftStarDim *dim);
extern bool sift_agg_preagg_range_match_month(const SiftF2GranOffer *o, MemoryContext pcx,
											  const struct SiftStarDim *dim, int range_leaf,
											  const SiftPreaggCubeDesc *cd, int month_dim,
											  SiftPreaggPredBind *pb, bool distinct_pay,
											  const int *rpay, int nkeys, bool *use_month_cells,
											  uint32 **match_rows, uint32 *match_cap, uint32 *nmatch);
extern bool sift_agg_preagg_month_cell_matches(const struct SiftStarDim *dim, int32 month_id,
											   bool distinct_pay, const int *rpay, int nkeys,
											   uint32 *match_rows, uint32 *nmatch);
extern bool sift_agg_preagg_cell_range_matches(const struct SiftStarDim *dim, const SiftPreaggCubeDesc *cd,
											   const SiftPreaggGroupHdr *grp, int range_dim,
											   bool distinct_pay, const int *rpay, int nkeys,
											   uint32 *match_rows, uint32 *nmatch);
extern void sift_agg_preagg_range_set_period_row(const struct SiftStarDim *dim, uint32 row, const int *rpay,
												 int nkeys, SiftVec *rvec, uint64 **rvalid, uint32 pos);
extern int32 sift_agg_preagg_month_start_date(int32 month_id, bool *ok);
extern int32 sift_agg_preagg_cal_start_date(int32 d0, int64 stride, bool *ok);

/* preagg_pred.c: OR-of-ANDs date/time vqual compilation, implication proof, and zone/month verdicts */
extern SiftPreaggVqual *sift_agg_preagg_vqual_compile(const SiftAggSpec *spec, const SiftF2GranOffer *o);
extern bool sift_agg_preagg_map_vqual_bind(SiftPreaggElemBind *eb, const SiftAggSpec *spec, const SiftF2GranOffer *o,
										  const struct SiftStarDim *rdim, int range_leaf, int npred,
										  const List *vqual_exact, MemoryContext pcx);
extern ZoneVerdict sift_agg_preagg_vqual_absence(const SiftPreaggVqual *vq, const SiftF2GranOffer *o);
extern bool sift_agg_preagg_vqual_implied(const SiftPreaggVqual *vq, const struct SiftStarDim *dim, int range_leaf);
extern ZoneVerdict sift_agg_preagg_vqual_zone(const SiftPreaggVqual *vq, const SiftZone *z, uint16 nrows, bool exc);
extern ZoneVerdict sift_agg_preagg_vqual_month(const SiftPreaggVqual *vq, int32 month_id);
extern void sift_agg_preagg_dpred_eval_mask(const SiftPreaggDictPred *dp, const SiftGranuleDict *dict,
											SiftPreaggDictMask *mask, MemoryContext pcx);

/* preagg_dist.c: shared part/granule/cell binding for map_preagg.c and two_preagg.c */
extern bool sift_agg_preagg_elem_bind_init(SiftPreaggElemBind *eb, const SiftAggSpec *spec, const SiftF2GranOffer *o,
										   const struct SiftStarDim *rdim, int range_leaf, int npred);
extern bool sift_agg_preagg_star_dim_has(const struct SiftStarDim *dim, int64 key);
extern bool sift_agg_preagg_add_filter_dim(const struct SiftStarDim *dim, int raw_leaf,
										   SiftPreaggFilterDim *fdims, int *nfdims);
extern bool sift_agg_preagg_dim_keys_ok(const struct SiftStarDim *dim, const int *fslots, int slot);
extern bool sift_agg_preagg_dim_filter_ok(const struct SiftStarDim *dim, const int *fslots, int slot,
										  int raw_leaf, const SiftColPred *preds, int npred,
										  bool allow_eq, SiftPreaggFilterDim *fdims, int *nfdims);
extern bool sift_agg_preagg_elem_bind_fdims(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
											const SiftPreaggFilterDim *fdims, int nfdims,
											SiftPreaggElemBind *eb);
extern void sift_agg_preagg_elem_bind_cube(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
										   const SiftColPred *preds, int npred, const SiftPreaggPredBind *pbind,
										   int range_leaf, int month_leaf, SiftPreaggElemBind *eb, int *score_io);
extern bool sift_agg_preagg_elem_cal_ok(const SiftF2GranOffer *o, MemoryContext pcx, int month_leaf,
										const SiftPreaggPredBind *pbind, SiftPreaggElemBind *eb,
										bool *has_const_month, int64 *const_month);
extern bool sift_agg_preagg_elem_post_vis_ok(const SiftF2GranOffer *o, MemoryContext pcx, const SiftPreaggCubeDesc *cd,
											 const struct SiftStarDim *rdim, int range_leaf, int month_leaf,
											 bool distinct_pay, const int *rpay, int nkeys,
											 const SiftPreaggPredBind *pbind, SiftPreaggElemBind *eb,
											 bool *use_vq_cells, bool *use_month_cells,
											 bool *has_const_month, int64 *const_month, bool *pruned,
											 uint32 **match_rows, uint32 *match_cap, uint32 *nmatch);
extern bool sift_agg_preagg_elem_cell_passes(const SiftF2GranOffer *o, const SiftColPred *preds, int npred,
											 const SiftPreaggCubeDesc *cd, const SiftKeyDict *dicts,
											 const SiftPreaggGroupHdr *grp, const SiftPreaggPredBind *pbind,
											 const SiftPreaggElemBind *eb, struct SiftPredSet *psets,
											 int key_dim, bool is_per_fact, bool use_vq_cells);
extern bool sift_agg_preagg_elem_verify_cells(const SiftF2GranOffer *o, const SiftColPred *preds, int npred,
											  const SiftPreaggCubeDesc *cd, const SiftKeyDict *dicts,
											  const SiftPreaggGran *gran, const SiftPreaggPredBind *pbind,
											  const SiftPreaggElemBind *eb, struct SiftPredSet *psets,
											  int key_dim, bool is_per_fact, bool use_vq_cells, bool check_month_tz);
extern void sift_agg_preagg_dist_dvals_grow(MemoryContext cx, int64 **dvals, uint32 *cap, uint32 need);
extern void sift_agg_preagg_month_vec_put(void *data, uint64 *valid, bool i32, const SiftPreaggCubeDesc *cd,
										  const SiftPreaggElemBind *eb, bool has_const, int64 const_month,
										  const SiftPreaggGroupHdr *grp, uint32 n);
extern void sift_agg_preagg_pred_bind_alloc(SiftPreaggPredBind *pbind, int npred, bool zones);

struct SiftAggElemEval;
extern bool sift_agg_preagg_mapped_masks_pass(const int *cdim, uint64 notnull_mask, uint64 null_mask,
											  const SiftPreaggGroupHdr *grp);
extern bool sift_agg_preagg_elem_where_passes(const SiftPreaggGroupHdr *grp, const int *cdim,
											  const SiftKeyDict *dict, const SiftVec *ev,
											  struct SiftAggElemEval *eev, uint64 eev_cols);

#endif							/* SIFT_COL_F2_AGG_PREAGG_ELEM_H */
