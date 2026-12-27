/*
 * col/f2/agg/preagg.h - Sift Aggregate answering granules from the pre-aggregates of their part (col/f2/preagg/v2.h) instead of decoding them.
 *
 * The scan of col/f2/scan/scan.c offers each granule it is about to read (SiftF2GranOffer). A granule is answered from a cube of its part when the statement is one the cubes hold (keys that are
 * dimensions, aggregates that are measures or distinct sets of the cube, tests on dimensions or that its zones decide for every row) and every row of it is known to the snapshot:
 *   A. the heap pages of its rows are all-visible and none of its rows is dead: its cells are folded into the groups;
 *   B. a few of its rows are dead (at most 5%, 64): they are taken out of the cells first, which costs those rows (not for a distinct count, a float sum, or a dead row that is the least or the
 *      greatest of its group);
 *   C. anything else (a boundary granule, a pending delete, more dead rows, a cube that left the granule out): the granule is read as it was, and only it.
 * The other granules of the part are answered from the cube the same.
 */
#ifndef SIFT_COL_F2_AGG_PREAGG_H
#define SIFT_COL_F2_AGG_PREAGG_H

#include "agg/engine.h"
#include "agg/acc.h"
#include "agg/ext.h"
#include "agg/group/fast.h"
#include "agg/vet.h"
#include "col/f2/sink/sink.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/store/scan.h"

typedef struct AggVisMap AggVisMap;
typedef struct SiftAggPreagg SiftAggPreagg;

/* The preagg misses of one scan, by slug, for sift.col_rollup_misses() */
typedef struct SiftPreaggMisses
{
	Oid			relid;
	int			n;
	struct
	{
		const char *slug;
		bool		fixable;
		int64		units;
	}			at[8];
} SiftPreaggMisses;

/* The state for one scan of the index or table into g (first: the leaf of each attribute; vet: the heap of an index, NULL for a table); NULL when the statement is not one the cubes can answer */
extern SiftAggPreagg *sift_agg_preagg_begin(const SiftAggSpec *spec, SiftAggGroup *g, const int *first, SiftAggVet *vet, AggVisMap *vis, SiftAggScanStats *stats);
struct SiftAggStarRun;
extern void sift_agg_preagg_set_star(SiftAggPreagg *pa, const struct SiftAggStarRun *star);
/* A SiftF2GranSink: true when the granule was answered and is not to be read */
struct SiftPlanSnapshot;
struct SiftScopeRouter;
extern const struct SiftPlanSnapshot *sift_agg_preagg_cover(SiftAggPreagg *pa, Relation heap, Relation base, Snapshot snap,
														   const struct SiftScopeRouter *router,
														   const SiftColPred *preds, int npreds, const uint64 **skip, int *nskip);
extern const struct SiftPlanSnapshot *sift_agg_preagg_index_cover(SiftAggPreagg *pa, Relation heap, Relation index, Snapshot snap,
														 const struct SiftScopeRouter *router,
														 const ScanKeyData *keys, int nkeys, const uint64 **skip, int *nskip);
extern void sift_agg_preagg_attach(SiftAggPreagg *pa, Relation heap, Relation base);
extern bool sift_agg_preagg_try_part(SiftAggPreagg *pa, const SiftPartDesc *part, const struct SiftColSchema *schema, bool visible);
extern bool sift_agg_preagg_try_granule(void *arg, const SiftF2GranOffer *offer);
/* The groups the cells of the granules go into from now on: a participant of a parallel run folds into the state of the morsel it takes */
extern void sift_agg_preagg_set_group(SiftAggPreagg *pa, SiftAggGroup *g);
extern void sift_agg_preagg_end(SiftAggPreagg *pa);
extern void sift_agg_preagg_finish(SiftAggPreagg *pa, const SiftAggSpec *spec, Relation index, bool elig, uint64 scanned);
/* Whether every row of the granule is known to the snapshot without a look at the row: the heap pages of a sift_col index are all-visible, the inserters of a sift_table are settled */
extern bool sift_agg_preagg_rows_known(const SiftAggVet *vet, AggVisMap *vis, const SiftF2GranOffer *o);
/* The state of the aggregate a from the measure of a cell */
extern bool sift_agg_preagg_try_meas_acc(const SiftAggCall *a, const SiftPreaggMeasure *pm, AggAcc *out);
extern void sift_agg_preagg_meas_acc(const SiftAggCall *a, const SiftPreaggMeasure *pm, AggAcc *out);

/* preagg_elem.c: the dictionaries of the part a cube's string dimensions are codes of; the one of the distinct set of a leaf, which a string set has and no other: false when the part says otherwise */
extern void sift_agg_preagg_dict_str_vec(SiftVec *v, const SiftKeyDict *dict, int64 code_key, uint32 n);

/* preagg_elem.c: shared nullflag predicate binding, zone/period-range matching, and map-key injectivity check */
struct SiftUnEmit;
struct SiftAggElemEval;
struct SiftAggPipe;

typedef enum SiftPreaggPredClass
{
	SIFT_PPRED_UNRESOLVED = 0,
	SIFT_PPRED_IMPLIED,
	SIFT_PPRED_CELL,
	SIFT_PPRED_ZONE
} SiftPreaggPredClass;

typedef struct SiftPreaggPredBind
{
	const Bitmapset *implied;
	int			nf_dim;			/* extra SIFT_PDIM_NULLFLAG dim, -1: none */
	uint8		nf_want;		/* 0: IS NULL, 1: IS NOT NULL, 2: unset, 3: contradictory */
	int		   *pred_nf_dim;	/* [npred] */
	uint8	   *pred_nf_want;	/* [npred] */
	uint8	   *pred_class;		/* [npred]: SiftPreaggPredClass */
	const SiftZone **pred_zones;	/* [npred] */
	bool	   *pred_zones_done;	/* [npred] */
	const SiftZone *range_zones;
	bool		range_zones_done;
	const SiftVariantExcSummary *exc;
	int			nexc;
} SiftPreaggPredBind;

extern bool sift_agg_preagg_map_injective(const SiftAggSpec *spec, struct SiftUnEmit *em, struct SiftAggElemEval *eev,
										  const struct SiftAggPipe *pipe, const SiftGranuleDict *dict, MemoryContext pcx,
										  uint64 *keep);

#endif							/* SIFT_COL_F2_AGG_PREAGG_H */
