#ifndef SIFT_AGG_PREAGG_SOURCE_H
#define SIFT_AGG_PREAGG_SOURCE_H
#include "agg/engine.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/storage.h"
#include "col/f2/sink/ext.h"
#include "core/f2/col_delta/col_delta.h"
typedef struct SiftPreaggVisibleParts
{
	const SiftPartDesc **clean;
	uint64	   *cd_bloom;
	int         nclean;
	int         nparts;
} SiftPreaggVisibleParts;
extern SiftPreaggVisibleParts sift_agg_preagg_visible_parts(Relation heap, Relation base, Snapshot snap,
														   const SiftPlanSnapshot **plan_p, uint64 att_bloom);
typedef struct SiftPreaggBindLayout
{
	int			ncubes;
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
} SiftPreaggBindLayout;
typedef enum SiftPreaggRecordUnit
{
	SIFT_PREAGG_UNIT_NONE = 0,
	SIFT_PREAGG_UNIT_WHOLE_PART,
	SIFT_PREAGG_UNIT_PER_GRANULE,
	SIFT_PREAGG_UNIT_SINGLE_GRAN
} SiftPreaggRecordUnit;
typedef struct SiftPreaggStored
{
	Relation	index;
	Relation	heap;
	SiftDerivedLedger ledger;
	struct SiftDerivedCursor *cursor;
	uint64		att_bloom;
	const Bitmapset *inputs;
	bool		live;
	SiftDerivedBase binding;
	SiftPreaggGranularity granularity;
	bool		has_lookup;
	uint8		ndims;
	uint32		cell_size;
	uint64		derived_bytes;
	BlockNumber nblocks;
	SiftPreaggBindLayout plan_layout;
	bool		guarded;
	bool		scanned;
	bool		rejected;
	bool		ledger_loaded;
	bool		ledger_ready;
	bool		open_noted;
	bool		attached;
	MemoryContext open_cx;
	MemoryContext dv_cx;
	const SiftDv *dv;
	uint64		dv_part_gen;
	MemoryContext cd_cx;
	const struct SiftGranuleStateSec *cd;
	uint64		cd_part_gen;
} SiftPreaggStored;
static inline const char *
sift_preagg_veto_reason(const List *veto, Oid oid)
{
	foreach_node(List, entry, veto)
	{
		if ((Oid) intVal(linitial(entry)) == oid)
			return strVal(lsecond(entry));
	}
	return NULL;
}
extern List *sift_preagg_stored_candidates(Relation heap, Oid preferred, const List *veto);
extern bool sift_preagg_stored_can_open(Relation heap, Relation base, Relation derived,
										const List *fact_quals, int group_leaf,
										SiftDerivedBase *binding, const SiftPreaggIndexSpec **spec);
extern List *sift_preagg_stored_open_shared(Relation heap, Relation base, const List *fact_quals, int group_leaf,
											const List *const *vetos, int nvetos);
extern void sift_preagg_stored_close_list(List *stored);
typedef struct SiftPreaggCovReq
{
	const SiftColPred *preds;
	int			npred;
	const int  *req_leaves;
	const bool *req_is_str;
	const bool *req_month_inv;
	int			nreq;
	int			range_leaf;
	bool		range_month_aligned;
	int			month_leaf;
	int64		cal_stride;
	bool		cal_date_source;
} SiftPreaggCovReq;
extern bool sift_preagg_stored_open(SiftPreaggStored *stored, Relation heap, Relation base, Oid indexoid, const List *fact_quals, int group_leaf);
extern void sift_preagg_stored_note_open(SiftPreaggStored *stored);
extern void sift_preagg_stored_sort(List *stored, Oid preferred, Relation heap, Relation base, const SiftPreaggCovReq *req);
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
extern const SiftDerivedRecord *sift_preagg_stored_part(SiftPreaggStored *stored, const SiftPartDesc *desc);
extern SiftPreaggPart *sift_preagg_record_open(const SiftPreaggStored *stored, Relation rel, const SiftPart *part,
											   const SiftDerivedRecord *record, const SiftF2GranOffer *o);
extern const SiftDerivedRecord *sift_preagg_elem_granule(SiftPreaggStored *stored, const SiftF2GranOffer *o);
static inline SiftPreaggRecordUnit
sift_preagg_record_unit(const SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftPartDesc *desc)
{
	if (stored == NULL || record == NULL || desc == NULL)
		return SIFT_PREAGG_UNIT_NONE;
	if (stored->granularity == SIFT_PREAGG_GRANULE || stored->has_lookup)
		return SIFT_PREAGG_UNIT_PER_GRANULE;
	if (stored->granularity != SIFT_PREAGG_PART)
		return SIFT_PREAGG_UNIT_NONE;
	if (sift_derived_is_slice(record))
		return SIFT_PREAGG_UNIT_PER_GRANULE;
	if (((record->link.flags & SIFT_DERIVED_PART_PARTIALS) || !(record->link.flags & SIFT_DERIVED_BATCH_DV)) &&
		record->granule == 0 && sift_derived_granule_span(record) == desc->ngranules)
		return desc->ngranules == 1 ? SIFT_PREAGG_UNIT_SINGLE_GRAN : SIFT_PREAGG_UNIT_WHOLE_PART;
	if (stored->ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS)
		return (record->part.ngranules == 1 && desc->ngranules == 1) ?
			SIFT_PREAGG_UNIT_SINGLE_GRAN : SIFT_PREAGG_UNIT_PER_GRANULE;
	if (record->part.ngranules == 1 && desc->ngranules == 1)
		return SIFT_PREAGG_UNIT_SINGLE_GRAN;
	if (record->part.ngranules == 1)
		return SIFT_PREAGG_UNIT_WHOLE_PART;
	if (record->part.ngranules == desc->ngranules)
		return SIFT_PREAGG_UNIT_PER_GRANULE;
	return SIFT_PREAGG_UNIT_NONE;
}
static inline bool
sift_preagg_offer_reads_partials(const SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o)
{
	if (o->gd == NULL || stored->has_lookup || !(record->link.flags & SIFT_DERIVED_PART_PARTIALS))
		return false;
	if (sift_derived_is_slice(record))
		return true;
	return sift_preagg_record_unit(stored, record, o->desc) == SIFT_PREAGG_UNIT_WHOLE_PART &&
		(stored->ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS ||
		 !sift_preagg_dv_current(record, o->desc) || (record->link.flags & SIFT_DERIVED_BATCH_CD) != 0);
}
struct SiftKeyDict;
struct SiftPreaggReads;
extern bool sift_preagg_elem_live_subtract(SiftPreaggStored *stored, const SiftDerivedRecord *record,
										   const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
										   const struct SiftKeyDict *dicts, const struct SiftPreaggReads *reads_in,
										   uint64 rel_att_bloom, const Bitmapset *rel_inputs,
										   SiftPreaggGran *gran);
struct SiftScopeRouter;
typedef bool (*SiftPreaggPartFoldFn) (void *arg, const SiftF2GranOffer *o);
extern const SiftPlanSnapshot *sift_preagg_cover_parts(Relation heap, Relation base, Snapshot snap,
													   const struct SiftScopeRouter *router, List *stored,
													   const uint64 **skip_out, int *nskip_out,
													   SiftPreaggPartFoldFn fold_fn, void *arg);
extern bool sift_preagg_gran_live_dirty(SiftPreaggStored *stored, const SiftDerivedRecord *record,
										const SiftF2GranOffer *o, uint64 att_bloom, const Bitmapset *inputs);
extern void sift_preagg_stored_scan(SiftPreaggStored *stored);
struct SiftPredSet;
#endif
