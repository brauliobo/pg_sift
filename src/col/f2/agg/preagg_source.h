#ifndef SIFT_AGG_PREAGG_SOURCE_H
#define SIFT_AGG_PREAGG_SOURCE_H

#include "agg/engine.h"
#include "col/f2/cache.h"
#include "col/f2/preagg/am.h"
#include "col/f2/sink/sink.h"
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

typedef struct LivePart
{
	const SiftPartDesc *desc;
	const SiftDerivedRecord *record;
	const SiftPartitionEntry *entry;
	const SiftPartTailView *tail;
	const struct SiftPendDelIndex *pending;
	uint64 version;
} LivePart;

extern const SiftDerivedRecord *sift_preagg_live_record(SiftPreaggStored *stored, const SiftPartDesc *desc,
													   uint32 granule, SiftDeltaStats *coverage);
extern LivePart *sift_preagg_live_parts(SiftPreaggStored *stored, Relation heap, Relation base, SiftF2Store *store,
										const SiftPlanSnapshot **plan, const SiftF2GranOffer *filter, int *total,
										int *count, SiftDeltaStats *coverage);

static inline List *
sift_preagg_veto_append(List *veto, Oid oid, const char *reason)
{
	return lappend(veto, list_make2(makeInteger((int) oid),
									makeString(pstrdup(reason ? reason : ""))));
}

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

static inline bool
sift_preagg_stored_oid_allowed(Oid oid, const List *veto)
{
	return sift_preagg_veto_reason(veto, oid) == NULL;
}

extern List *sift_preagg_stored_candidates(Relation heap, Oid preferred, const List *veto);
extern bool sift_preagg_stored_can_open(Relation heap, Relation base, Relation derived,
										const List *fact_quals, int group_leaf,
										SiftDerivedBase *binding, const SiftPreaggIndexSpec **spec);
extern List *sift_preagg_stored_open_shared(Relation heap, Relation base, const List *fact_quals, int group_leaf,
											const List *const *vetos, int nvetos);
extern void sift_preagg_stored_close_list(List *stored);

extern bool sift_preagg_bind_same_layout(const SiftPreaggBindLayout *layout, const SiftPreaggPart *pp);
extern void sift_preagg_bind_save_layout(SiftPreaggBindLayout *layout, const SiftPreaggPart *pp);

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
extern bool sift_preagg_stored_ensure_ledger(SiftPreaggStored *stored);
extern void sift_preagg_stored_sort(List *stored, Oid preferred, Relation heap, Relation base, const SiftPreaggCovReq *req);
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


typedef enum SiftPreaggFallbackReason
{
	SIFT_PREAGG_FB_NONE = 0,
	SIFT_PREAGG_FB_PENDING_DELETE,
	SIFT_PREAGG_FB_COL_DELTA_PENDING_DELETE,
	SIFT_PREAGG_FB_COL_DELTA_UNAPPLIED,
	SIFT_PREAGG_FB_PART_NOT_STORED,
	SIFT_PREAGG_FB_RECORD_UNCOVERED,
	SIFT_PREAGG_FB_GRANULE_NOT_STORED,
	SIFT_PREAGG_FB_COL_DELTA_MISMATCH,
	SIFT_PREAGG_FB_DV_MISMATCH,
	SIFT_PREAGG_FB_DV_UNSETTLED,
	SIFT_PREAGG_FB_PART_BIND_FAILED,
	SIFT_PREAGG_FB_PREDS_UNANSWERABLE,
	SIFT_PREAGG_FB_EMPTY_CELLS,
	SIFT_PREAGG_FB_LIVE_PREPARE_FAILED,
	SIFT_PREAGG_FB_FOLD_FAILED,
	SIFT_PREAGG_FB_PER_ROW_VIS,
	SIFT_PREAGG_FB_GRANULE_NOT_VISIBLE,
	SIFT_PREAGG_FB_PART_MULTI_GRANULE,
	SIFT_PREAGG_FB_OPEN_FAILED,
	SIFT_PREAGG_FB_QUALS_UNUSABLE
} SiftPreaggFallbackReason;

extern const char *sift_preagg_fallback_slug(SiftPreaggFallbackReason reason);
extern const SiftDerivedRecord *sift_preagg_stored_part(SiftPreaggStored *stored, const SiftPartDesc *desc);
extern uint16 sift_preagg_record_section(const SiftPreaggStored *stored, const SiftDerivedRecord *record,
										 const SiftF2GranOffer *o);
extern SiftPreaggPart *sift_preagg_record_open(const SiftPreaggStored *stored, Relation rel, const SiftPart *part,
											   const SiftDerivedRecord *record, const SiftF2GranOffer *o);
extern const SiftDerivedRecord *sift_preagg_stored_granule_why(SiftPreaggStored *stored, const SiftF2GranOffer *o, SiftPreaggFallbackReason *why);
extern const SiftDerivedRecord *sift_preagg_stored_granule(SiftPreaggStored *stored, const SiftF2GranOffer *o);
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

/*
 * Per-granule partials beside a whole-part root answer an offered granule when the record carries
 * per-granule partials and granule state matching the offer: either deletions moved past the
 * stored root or the record carries per-granule col_delta state.
 */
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

static inline bool
sift_preagg_dead_baked(const SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o)
{
	return stored != NULL && record != NULL &&
		((record->link.flags & SIFT_DERIVED_BATCH_DV) != 0 || sift_preagg_offer_reads_partials(stored, record, o));
}

static inline bool
sift_preagg_record_covers_offer(const SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o)
{
	const SiftPreaggRecordUnit unit = sift_preagg_record_unit(stored, record, o->desc);

	return o->gd == NULL
		? (unit == SIFT_PREAGG_UNIT_WHOLE_PART || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN)
		: (unit == SIFT_PREAGG_UNIT_PER_GRANULE || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN ||
		   sift_preagg_offer_reads_partials(stored, record, o));
}

static inline const SiftDerivedRecord *
sift_preagg_stored_elem_record(SiftPreaggStored *stored, const SiftF2GranOffer *o)
{
	const SiftDerivedRecord *record;

	if (stored == NULL || stored->rejected)
		return NULL;
	if (o->gd != NULL)
		return sift_preagg_elem_granule(stored, o);
	if (stored->granularity != SIFT_PREAGG_PART)
		return NULL;
	if (o->patch != NULL && (o->patch->attnum_bloom & stored->att_bloom) != 0)
		return NULL;
	record = sift_preagg_stored_part(stored, o->desc);
	return sift_preagg_record_covers_offer(stored, record, o) ? record : NULL;
}

static inline bool
sift_preagg_try_stored_elem(bool bound, bool usable, SiftPreaggStored *cached_stored, List *stored_list,
							uint64 *arm_rej_mask, const SiftF2GranOffer *o,
							bool (*bind_fn) (void *, const SiftF2GranOffer *, SiftPreaggStored *, const SiftDerivedRecord *, bool *),
							void *arg)
{
	const bool	fast_tried = bound && usable && cached_stored != NULL;
	int			idx = 0;

	if (fast_tried)
	{
		const SiftDerivedRecord *rec = sift_preagg_stored_elem_record(cached_stored, o);

		if (rec != NULL && bind_fn(arg, o, cached_stored, rec, NULL))
			return true;
	}
	foreach_ptr(SiftPreaggStored, stored, stored_list)
	{
		const SiftDerivedRecord *rec;
		bool		incompat = false;
		const bool	arm_rej = arm_rej_mask != NULL && idx < 64 && ((*arm_rej_mask >> idx) & 1);

		idx++;
		if (arm_rej || (fast_tried && stored == cached_stored))
			continue;
		rec = sift_preagg_stored_elem_record(stored, o);
		if (rec == NULL)
			continue;
		if (bind_fn(arg, o, stored, rec, &incompat))
			return true;
		if (incompat)
		{
			if (arm_rej_mask != NULL)
			{
				if (idx - 1 < 64)
					*arm_rej_mask |= UINT64CONST(1) << (idx - 1);
			}
			else
				stored->rejected = true;
		}
	}
	return false;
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
extern void sift_preagg_probe_first_granule(Relation heap, Relation base, Snapshot snap,
											void (*probe_fn) (void *, const SiftF2GranOffer *), void *arg);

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
	return record != NULL ? sift_derived_payload_slot(record, g) : g;
}

extern const SiftDv *sift_preagg_part_baseline(const SiftPreaggStored *stored, const SiftDerivedRecord *record,
											 const SiftGranuleDesc *dir, uint32 ng);
extern const SiftDvGran *sift_preagg_gran_baseline(SiftPreaggStored *stored, const SiftDerivedRecord *record,
												 const SiftF2GranOffer *o);
extern bool sift_preagg_cd_matches_offer(SiftPreaggStored *stored, const SiftDerivedRecord *record,
										 const SiftF2GranOffer *o, uint64 att_bloom, const Bitmapset *inputs,
										 bool *has_applied_out);
extern bool sift_preagg_gran_live_dirty(SiftPreaggStored *stored, const SiftDerivedRecord *record,
										const SiftF2GranOffer *o, uint64 att_bloom, const Bitmapset *inputs);
extern const struct SiftGranuleStateSec *sift_preagg_stored_cd(SiftPreaggStored *stored, const SiftDerivedRecord *record);
extern void sift_preagg_stored_scan(SiftPreaggStored *stored);

static inline void
sift_preagg_note_elem_hit(SiftPreaggStored *stored, const SiftF2GranOffer *o, int cube, SiftAggScanStats *stats)
{
	if (stored != NULL)
	{
		sift_preagg_stored_scan(stored);
		stats->derived_preagg_used = true;
		stats->derived_preagg_oid = RelationGetRelid(stored->index);
		stats->derived_preagg_cube = (int16) cube;
		stats->derived_preagg_cube_set = true;
	}
	if (o->gd == NULL)
	{
		stats->grans_preagg += o->desc->ngranules;
		if (stored != NULL)
			stats->coverage.direct += o->desc->ngranules;
		SIFT_PREAGG_RSTAT(whole_part_folds);
	}
	else
	{
		stats->grans_preagg++;
		if (stored != NULL)
			stats->coverage.direct++;
	}
}

extern bool sift_preagg_cube_has_cal_leaf(const SiftPreaggCubeDesc *cd, int leaf, int64 target_stride, bool date_source);

struct SiftPredSet;
typedef bool (*SiftPreaggCubeFilterFn) (const SiftPreaggCubeDesc *cd, void *arg);

typedef struct SiftPreaggPlanPredQuery
{
	const SiftPreaggBindLayout *layout;
	const SiftF2GranOffer *offer;		/* NULL for static open-time check */
	const SiftColSchema *schema;		/* required when offer == NULL */
	const SiftColPred *preds;
	int			npred;
	const Bitmapset *implied;			/* optional precomputed implied bitmap */
	struct SiftPredSet *psets;			/* optional precompiled IN sets [npred] */
	int			want_kind;				/* -1 = any, else SIFT_PCUBE_* mask match */
	bool		reject_all_uncovered_without_zones;
	SiftPreaggCubeFilterFn cube_ok;		/* optional calendar check callback */
	void	   *cube_arg;
} SiftPreaggPlanPredQuery;

extern bool sift_preagg_cube_covers_preds(const SiftPreaggCubeDesc *cd, const SiftF2GranOffer *o,
										  const SiftColSchema *schema, const SiftColPred *preds, int npred,
										  const Bitmapset *implied, struct SiftPredSet *psets,
										  int *uncovered_out, bool *decided_ok_out);
extern bool sift_preagg_plan_layout_preds_ok(const SiftPreaggPlanPredQuery *q);

#endif
