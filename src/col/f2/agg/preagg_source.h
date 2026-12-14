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
	struct SiftDerivedCursor *cursor;
	uint64 att_bloom;
	const Bitmapset *inputs;
	bool live;
	SiftDerivedBase binding;
	SiftPreaggGranularity granularity;
	uint8 ndims;
	uint32 cell_size;
	uint64 derived_bytes;
	BlockNumber nblocks;
	bool guarded;
	bool scanned;
	bool rejected;
	MemoryContext dv_cx;
	const SiftDv *dv;
	uint64 dv_part_gen;
	MemoryContext cd_cx;
	const struct SiftGranuleStateSec *cd;
	uint64 cd_part_gen;
} SiftPreaggStored;

typedef struct LivePart
{
	const SiftPartDesc *desc;
	const SiftDerivedRecord *record;
	const SiftPartitionEntry *entry;
	const SiftPartTailView *tail;
	const struct SiftPendDelIndex *pending;
	uint64 version;
} LivePart;

extern const SiftDerivedRecord *sift_preagg_live_record(const SiftPreaggStored *stored, const SiftPartDesc *desc,
													   uint32 granule, SiftDeltaStats *coverage);
extern LivePart *sift_preagg_live_parts(SiftPreaggStored *stored, Relation heap, Relation base, SiftF2Store *store,
										const SiftPlanSnapshot **plan, const SiftF2GranOffer *filter, int *total,
										int *count, SiftDeltaStats *coverage);

extern List *sift_preagg_stored_indexes(Relation heap, Oid preferred);
typedef struct SiftPreaggBindLayout
{
	int ncubes;
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
} SiftPreaggBindLayout;

extern bool sift_preagg_bind_same_layout(const SiftPreaggBindLayout *layout, const SiftPreaggPart *pp);
extern void sift_preagg_bind_save_layout(SiftPreaggBindLayout *layout, const SiftPreaggPart *pp);

extern bool sift_preagg_stored_open(SiftPreaggStored *stored, Relation heap, Relation base, Oid indexoid, const List *fact_quals, int group_leaf);
extern void sift_preagg_stored_sort(List *stored, Oid preferred);
extern const SiftAggSpec *sift_preagg_stored_residual(const SiftPreaggStored *stored, const SiftAggSpec *spec);
extern Bitmapset *sift_preagg_stored_implied_preds(const SiftPreaggStored *stored, Relation base,
												 const SiftColSchema *schema, const SiftColPred *pred, int npred);
extern void sift_preagg_stored_close(SiftPreaggStored *stored);
static inline bool
sift_preagg_dv_current(const SiftDerivedRecord *record, const SiftPartDesc *desc)
{
	return !(record->link.flags & SIFT_DERIVED_UNSETTLED_DV) &&
		record->link.src_dv_gen == (desc->dv_blk == InvalidBlockNumber ? 0 : desc->dv_gen) &&
		record->link.src_ndead == desc->ndead;
}

extern const SiftDerivedRecord *sift_preagg_stored_part(const SiftPreaggStored *stored, const SiftPartDesc *desc);
extern const SiftDerivedRecord *sift_preagg_stored_granule(SiftPreaggStored *stored, const SiftF2GranOffer *o);
extern const SiftDerivedRecord *sift_preagg_elem_granule(SiftPreaggStored *stored, const SiftF2GranOffer *o);
struct SiftKeyDict;
struct SiftPreaggReads;
extern bool sift_preagg_elem_live_subtract(SiftPreaggStored *stored, const SiftDerivedRecord *record,
										   const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
										   const struct SiftKeyDict *dicts, const struct SiftPreaggReads *reads_in,
										   SiftPreaggGran *gran);

typedef bool (*SiftPreaggPartFoldFn) (void *arg, const SiftF2GranOffer *o);
extern const SiftPlanSnapshot *sift_preagg_cover_parts(Relation heap, Relation base, Snapshot snap, List *stored,
													   const uint64 **skip_out, int *nskip_out,
													   SiftPreaggPartFoldFn fold_fn, void *arg);

static inline const SiftDerivedRecord *
sift_preagg_bind_record(SiftDerivedRecord *bound, const SiftDerivedRecord *record)
{
	if (record == NULL)
		return NULL;
	*bound = *record;
	return bound;
}

static inline uint32
sift_preagg_stored_slot(const SiftDerivedRecord *record, uint32 g)
{
	return record != NULL ? g - record->granule : g;
}

extern const SiftDv *sift_preagg_part_baseline(const SiftPreaggStored *stored, const SiftDerivedRecord *record,
											 const SiftGranuleDesc *dir, uint32 ng);
extern const SiftDvGran *sift_preagg_gran_baseline(SiftPreaggStored *stored, const SiftDerivedRecord *record,
												 const SiftF2GranOffer *o);
extern const struct SiftGranuleStateSec *sift_preagg_stored_cd(SiftPreaggStored *stored, const SiftDerivedRecord *record);
extern void sift_preagg_stored_scan(SiftPreaggStored *stored);

#endif
