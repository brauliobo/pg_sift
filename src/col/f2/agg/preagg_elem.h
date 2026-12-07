/*
 * col/f2/agg/preagg_elem.h - shared helpers for Format 2 element/list pre-aggregate execution
 * (per-cell dimension predicate filtering, month-bucket period/date matching, and OR-of-ANDs vqual evaluation).
 */
#ifndef SIFT_COL_F2_AGG_PREAGG_ELEM_H
#define SIFT_COL_F2_AGG_PREAGG_ELEM_H

#include "col/f2/f2.h"
#include "col/f2/agg/preagg.h"

typedef enum SiftPreaggDistSrc
{
	DIST_SRC_DIM = 0,
	DIST_SRC_ZONE_CONST,
	DIST_SRC_LIST
} SiftPreaggDistSrc;

#define SIFT_PREAGG_VQUAL_MAX_SPANS 32

typedef struct SiftPreaggVqual
{
	bool		always_true;
	Oid			vartype;
	int			attno;
	int			leaf;
	int			nspans;
	int64		lo[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int64		hi[SIFT_PREAGG_VQUAL_MAX_SPANS];
} SiftPreaggVqual;

struct SiftAggElemEval;
struct SiftPredSet;
struct SiftStarDim;
struct SiftTwoCellsPlan;

/* preagg_elem.c: predicate binding & per-cell evaluation on cube dimensions (including SIFT_PDIM_MONTH) */
extern bool sift_agg_preagg_pred_on_dim(const SiftColDef *d, const SiftColPred *p, SiftPreaggDimKind kind);
extern ZoneVerdict sift_agg_preagg_month_pred_verdict(const SiftColPred *p, int32 month_id);
extern bool sift_agg_preagg_dim_passes(const SiftPreaggCubeDesc *cd, const SiftKeyDict *dicts,
									   const SiftPreaggGroupHdr *grp, int d,
									   const SiftColPred *p, struct SiftPredSet *ps);
extern bool sift_agg_preagg_preds_pass_dims(const SiftF2GranOffer *o, MemoryContext pcx,
											const SiftColPred *preds, int npred,
											struct SiftPredSet *psets, const int *pred_dim,
											const SiftPreaggCubeDesc *cd, SiftPreaggPredBind *pb);
extern bool sift_agg_preagg_cell_preds_pass(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
											const SiftKeyDict *dicts, const SiftPreaggGroupHdr *grp,
											const int *pred_dim, struct SiftPredSet *psets);

/* preagg_elem.c: month-bucket period range matching and DateADT timezone/month helpers */
extern bool sift_agg_preagg_range_match_month(const SiftF2GranOffer *o, MemoryContext pcx,
											  const struct SiftStarDim *dim, int range_leaf,
											  const SiftPreaggCubeDesc *cd, int month_dim,
											  SiftPreaggPredBind *pb, bool distinct_pay,
											  const int *rpay, int nkeys, bool *use_month_cells,
											  uint32 **match_rows, uint32 *match_cap, uint32 *nmatch);
extern bool sift_agg_preagg_month_cell_matches(const struct SiftStarDim *dim, int32 month_id,
											   bool distinct_pay, const int *rpay, int nkeys,
											   uint32 *match_rows, uint32 *nmatch);
extern bool sift_agg_preagg_date_tz_safe(void);
extern int32 sift_agg_preagg_month_start_date(int32 month_id, bool *ok);

/* preagg_pred.c: OR-of-ANDs date/time vqual compilation, implication proof, and zone/month verdicts */
extern SiftPreaggVqual *sift_agg_preagg_vqual_compile(const SiftAggSpec *spec, const SiftF2GranOffer *o);
extern bool sift_agg_preagg_vqual_implied(const SiftPreaggVqual *vq, const struct SiftStarDim *dim, int range_leaf);
extern ZoneVerdict sift_agg_preagg_vqual_zone(const SiftPreaggVqual *vq, const SiftZone *z, uint16 nrows, bool exc);
extern ZoneVerdict sift_agg_preagg_vqual_month(const SiftPreaggVqual *vq, int32 month_id);

/* agg/unnest/cells.c: F2-aware unnest cell plan checks supporting vqual and date_trunc('month', event_date) */
extern bool sift_agg_elem_cells_ok_f2(const SiftAggSpec *spec, const struct SiftAggElemEval *ee, uint64 *dims,
									  bool allow_vqual, bool allow_month);
extern bool sift_agg_two_cells_plan_f2(const SiftAggSpec *outer, const List *outer_inputs, const SiftAggSpec *inner,
									   const List *sub_tlist, const List *inner_tlist, int id_attno,
									   bool allow_vqual, bool allow_month, int *month_key_idx_out,
									   struct SiftTwoCellsPlan *out);

#endif							/* SIFT_COL_F2_AGG_PREAGG_ELEM_H */
