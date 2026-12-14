/*
 * col/f2/agg/totals.h - Sift Aggregate consumption of SEC_AGG_TOTALS (0x0216) for whole-part and whole-granule SUM/AVG/COUNT/MIN/MAX.
 */
#ifndef SIFT_COL_F2_AGG_TOTALS_H
#define SIFT_COL_F2_AGG_TOTALS_H

#include "agg/engine.h"
#include "agg/stats.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/sink/sink.h"

typedef struct SiftAggTotals SiftAggTotals;

/* Create a SEC_AGG_TOTALS consumer for an eligible ungrouped aggregate spec; NULL otherwise */
extern SiftAggTotals *sift_agg_totals_begin(const SiftAggSpec *spec, SiftAggGroup *g, const int *first,
											SiftAggVet *vet, AggVisMap *vis, SiftAggScanStats *stats);
/* Update destination group (for parallel morsel scans) */
extern void sift_agg_totals_set_group(SiftAggTotals *t, SiftAggGroup *g);
/* Try answering a clean granule from SEC_AGG_TOTALS + SEC_ZONES before payload prefetch */
extern bool sift_agg_totals_try_granule(SiftAggTotals *t, const SiftF2GranOffer *o);
extern void sift_agg_totals_end(SiftAggTotals *t);

#endif							/* SIFT_COL_F2_AGG_TOTALS_H */
