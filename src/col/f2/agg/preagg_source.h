#ifndef SIFT_AGG_PREAGG_SOURCE_H
#define SIFT_AGG_PREAGG_SOURCE_H

#include "agg/engine.h"
#include "col/f2/cache.h"
#include "col/f2/preagg/am.h"
#include "col/f2/sink/sink.h"

typedef struct SiftPreaggVisibleParts
{
	const SiftPartDesc **clean;
	int         nclean;
	int         nparts;
} SiftPreaggVisibleParts;

extern SiftPreaggVisibleParts sift_agg_preagg_visible_parts(Relation heap, Relation base, Snapshot snap,
														   const SiftPlanSnapshot **plan_p, uint64 att_bloom);

typedef struct SiftPreaggStored
{
	Relation index;
	SiftDerivedLedger ledger;
	uint64 att_bloom;
	SiftPreaggGranularity granularity;
	bool guarded;
	bool scanned;
	MemoryContext dv_cx;
	const SiftDv *dv;
	uint64 dv_part_gen;
} SiftPreaggStored;

extern List *sift_preagg_stored_indexes(Relation heap, Oid preferred);
typedef struct SiftPreaggBindLayout
{
	int ncubes;
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
} SiftPreaggBindLayout;

extern bool sift_preagg_bind_same_layout(const SiftPreaggBindLayout *layout, const SiftPreaggPart *pp);
extern void sift_preagg_bind_save_layout(SiftPreaggBindLayout *layout, const SiftPreaggPart *pp);

extern bool sift_preagg_stored_open(SiftPreaggStored *stored, Relation heap, Relation base, Oid indexoid, const List *fact_quals);
extern const SiftAggSpec *sift_preagg_stored_residual(const SiftPreaggStored *stored, const SiftAggSpec *spec);
extern Bitmapset *sift_preagg_stored_implied_preds(const SiftPreaggStored *stored, Relation base,
												 const SiftColSchema *schema, const SiftColPred *pred, int npred);
extern void sift_preagg_stored_close(SiftPreaggStored *stored);
extern const SiftDerivedRecord *sift_preagg_stored_part(const SiftPreaggStored *stored, const SiftPartDesc *desc);
extern const SiftDerivedRecord *sift_preagg_stored_granule(SiftPreaggStored *stored, const SiftF2GranOffer *o);

static inline uint32
sift_preagg_stored_slot(const SiftDerivedRecord *record, uint32 g)
{
	return record != NULL && (record->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) ? 0 : g;
}

extern void sift_preagg_stored_scan(SiftPreaggStored *stored);

#endif
