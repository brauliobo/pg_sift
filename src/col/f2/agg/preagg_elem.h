/*
 * col/f2/agg/preagg_elem.h - shared helpers for Format 2 element/list pre-aggregate execution
 * (per-cell dimension predicate filtering, month-bucket period/date matching, and OR-of-ANDs vqual evaluation).
 */
#ifndef SIFT_COL_F2_AGG_PREAGG_ELEM_H
#define SIFT_COL_F2_AGG_PREAGG_ELEM_H

#include "agg/star/star.h"
#include "col/f2/f2.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_lattice.h"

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
	return sift_preagg_is_month_dim((SiftPreaggDimKind) kind);
}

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

/* preagg_elem.c: month-bucket period range matching and DateADT timezone/month helpers */
extern bool sift_agg_preagg_range_month_aligned(const struct SiftStarDim *dim);

extern bool sift_agg_preagg_map_vqual_bind(SiftPreaggElemBind *eb, const SiftAggSpec *spec, const SiftF2GranOffer *o,
										  const struct SiftStarDim *rdim, int range_leaf, int npred,
										  const List *vqual_exact, MemoryContext pcx);
extern ZoneVerdict sift_agg_preagg_vqual_absence(const SiftPreaggVqual *vq, const SiftF2GranOffer *o);

#endif							/* SIFT_COL_F2_AGG_PREAGG_ELEM_H */
