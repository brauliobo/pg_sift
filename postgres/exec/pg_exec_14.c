/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "postgres.h"
#include "postgres/pg_storage.h"
#include "core/span.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/datum.h"
#include "agg/ext.h"
#include "agg/gen/gen.h"
#include "agg/par/ffi.h"
#include "agg/ffi.h"
#include "agg/expr/pg.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/journal.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/ffi.h"
#include "col/granule/filter.h"
#include "col/f2/scan/int.h"
#include "col/pg.h"
#include "core/ffi.h"
#include "core/pg.h"
#include "core/runtime.h"
#include "postgres/ffi.h"
#include <sys/mman.h>
#include "access/detoast.h"
#include "access/relation.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_statistic.h"
#include "executor/nodeSubplan.h"
#include "storage/latch.h"
#include "tcop/pquery.h"
#include "tcop/tcopprot.h"
#include "utils/fmgroids.h"
#include "utils/formatting.h"
#include "utils/ruleutils.h"
#include "utils/timestamp.h"
#include "utils/varlena.h"
#include "agg/accumulator.h"
#include "agg/two/ffi.h"
#include "core/cachebudget.h"

static inline bool sift_preagg_record_covers_offer(const SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o) {
	const SiftPreaggRecordUnit unit = sift_preagg_record_unit(stored, record, o->desc);

	return o->gd == NULL
		? (unit == SIFT_PREAGG_UNIT_WHOLE_PART || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN)
		: (unit == SIFT_PREAGG_UNIT_PER_GRANULE || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN ||
		   sift_preagg_offer_reads_partials(stored, record, o));
}

static inline SiftAggScanSrc sift_agg_scan_src_make(const struct SiftAggSpec *spec, Relation heap, Relation index, const SiftStoreOps *ops) {
	Assert(spec != NULL && heap != NULL && ops != NULL);
	return (SiftAggScanSrc) {.spec = spec, .heap = heap, .index = index, .ops = ops};
}
static inline AggAcc group_acc_of_f64_sum(double hi, double lo, int64 n) {
	AggAcc		acc = {.n = n};

	if (sift_agg_exact_float)
		acc_set_f64(&acc, hi + lo);
	else {
		fsum_put(&acc, hi);
		if (!fsum_has_nan(&acc))
			fsum_put(&acc, lo);
	}
	return acc;
}

static inline SiftPreaggReads
sift_agg_preagg_reads_for_aggs(const SiftPreaggCubeDesc *cd, const SiftAggCall *aggs, int naggs,
							   const int *meas_idx, int nn_meas, bool has_bin, bool has_dist, bool per_fact)
{
	SiftPreaggReads reads = {.dist = has_dist ? ~UINT32_C(0) : 0,.per_fact = per_fact};

	for (int j = 0; j < naggs; j++) {
		const int	meas = meas_idx[j];
		const SiftAggCall *a = &aggs[j];

		if (meas >= 0 && meas < SIFT_PREAGG_MAX_MEAS) {
			const uint32 bit = UINT32_C(1) << meas;

			reads.meas |= bit;
			if (a->kind == SAGG_MIN || a->kind == SAGG_MAX || a->kind == SAGG_BOOL_OR || a->kind == SAGG_BOOL_AND)
				reads.minmax |= bit;
			if ((a->kind == SAGG_SUM || a->kind == SAGG_AVG) && sift_agg_class(a->arg.typid) == SAGG_C_F64)
				reads.float_sum |= bit;
		}
	}
	if (nn_meas >= 0 && nn_meas < SIFT_PREAGG_MAX_MEAS)
		reads.meas |= UINT32_C(1) << nn_meas;
	if (has_bin && cd->bin_meas > 0)
		reads.meas |= UINT32_C(1) << (cd->bin_meas - 1);
	return reads;
}
static inline bool sift_preagg_dead_baked(const SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o) {
	return stored != NULL && record != NULL &&
		((record->link.flags & SIFT_DERIVED_BATCH_DV) != 0 || sift_preagg_offer_reads_partials(stored, record, o));
}
static inline const SiftDerivedRecord * sift_preagg_stored_elem_record(SiftPreaggStored *stored, const SiftF2GranOffer *o) {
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
static inline void sift_preagg_note_elem_hit(SiftPreaggStored *stored, const SiftF2GranOffer *o, int cube, SiftAggScanStats *stats) {
	if (stored != NULL) {
		sift_preagg_stored_scan(stored);
		stats->derived_preagg_used = true;
		stats->derived_preagg_oid = RelationGetRelid(stored->index);
		stats->derived_preagg_cube = (int16) cube;
		stats->derived_preagg_cube_set = true;
	}
	if (o->gd == NULL) {
		stats->grans_preagg += o->desc->ngranules;
		if (stored != NULL)
			stats->coverage.direct += o->desc->ngranules;
		SIFT_PREAGG_RSTAT(whole_part_folds);
	}
	else {
		stats->grans_preagg++;
		if (stored != NULL)
			stats->coverage.direct++;
	}
}
static inline bool sift_preagg_cell_counts_get(const SiftPreaggCellCounts *cc, int cube, uint32 g, SiftPreaggGranCount *out) {
	if (cc == NULL || cube < 0 || (uint32) cube >= cc->hdr.ncubes || g >= cc->hdr.ngranules)
		return false;
	*out = cc->entries[(uint64) cube * cc->hdr.ngranules + g];
	return true;
}

static inline uint64
sift_preagg_inputs_att_bloom(const Bitmapset *inputs, const SiftF2Store *store)
{
	uint64		bloom = 0;

	for (int leaf = -1; (leaf = bms_next_member(inputs, leaf)) >= 0;) {
		bloom |= sift_cd_att_bit(sift_f2_delta_attnum(store, leaf));
		bloom |= sift_cd_att_bit(sift_f2_delta_attnum(store, store->att_first[store->leaf_attno[leaf]]));
	}
	return bloom;
}
static inline void sift_preagg_span_ref(SiftPreaggSpan *span) { if (span != NULL) span->refs++; }
static inline void sift_preagg_span_unref(SiftPreaggSpan *span) {
	if (span != NULL && --span->refs == 0) {
		if (span->owned != NULL)
			pfree(span->owned);
		pfree(span);
	}
}

SiftStatus sift_pg_f2store_preagg_dist_values(void *p_0, void *p_1, void *p_2, uint32 *w_0, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*w_0) = sift_preagg_dist_values((const SiftPreaggDistRef *) p_0, (const uint8 *) p_1,
														   (int64 *) p_2, w_1)));
}
SiftStatus sift_pg_f2store_preagg_sketch_merge(void *p_0, void *p_1, void *p_2, void **p_3, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(SiftPreaggSketch st = {0};
	const SiftPreaggSketchRef *rf = (const SiftPreaggSketchRef *) p_2;
				  (*b_0) = sift_preagg_sketch_merge(
					  &st, &((const PartBind *) p_0)->pp->sketches[((const PartBind *) p_0)->cube][s_1],
					  sift_preagg_dist_span_read(((const SiftPreaggGran *) p_1)->rel,
												 ((const SiftPreaggGran *) p_1)->pp, rf->off, rf->len),
					  rf->len, CurrentMemoryContext);
				  (*b_0) ? (void) (*(AggAcc *) (*p_3) = (AggAcc){.n = AGGGEN_INIT, .v0 = PointerGetDatum(st.hll)})
						 : (void) 0;
	); }
SiftStatus sift_pg_f2store_preagg_cond_lookup(void *p_0, void **p_1, void **p_2, uint64 *u_0, uint32 w_1, uint32 w_2, uint32 w_3, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = ((*p_2) = (void *) sift_preagg_cond_lookup(
										((const PartBind *) p_0)->cond, (uint16) ((const PartBind *) p_0)->cube,
										w_1, w_2, (uint16) w_3)) != NULL,
						  (*b_0) ? ((*u_0) = ((const SiftPreaggCondEntry *) (*p_2))->row_count,
									*(SiftPreaggMeasure *) (*p_1) = ((const SiftPreaggCondEntry *) (*p_2))->meas)
								 : (SiftPreaggMeasure){0}));
}
SiftStatus sift_pg_f2store_preagg_cond_parse_expr(void *p_0, void *p_1, void *p_2, void **p_3, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftPreaggCondPred pr;
		int si = sift_preagg_cond_parse_expr(
					 (const List *) list_nth(((const SiftAggPreagg *) p_0)->spec->filter, s_1 - 1),
					 ((const SiftF2GranOffer *) p_1)->schema, ((const SiftAggPreagg *) p_0)->first,
					 ((const SiftF2GranOffer *) p_1)->phys, &pr)
					 ? sift_preagg_cond_find_stream(((const PartBind *) p_2)->cond_streams,
													((const PartBind *) p_2)->ncond_streams, &pr, s_2, (*b_0))
					 : -1;
		(*b_0) = si >= 0,
		si >= 0 ? (void) (*(AggBind *) (*p_3) = (AggBind){.src = ASRC_COND_STREAM, .idx = si, .leaf = s_2})
				: (void) 0;
	); }
SiftStatus sift_pg_f2store_agg_correction_view(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, uint32 w_1, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftGranuleView gv = sift_agg_correction_view((const SiftF2GranOffer *) p_1, (const bool *) p_3);
		(*b_0) = sift_preagg_v2_repatch((const SiftPreaggCubeDesc *) p_0, (SiftPreaggGran *) p_2, &gv, s_1, (const uint16 *) p_4, (const int64 *) p_5, (const bool *) p_6, (uint16) w_1);
	); }
SiftStatus sift_pg_f2store_group_acc_of_f64_sum(void **p_0, int64 i_0, double f_0, double f_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(AggAcc *) (*p_0) = group_acc_of_f64_sum(f_0, f_1, i_0))); }
SiftStatus sift_pg_f2store_preagg_span_unref(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_span_unref((SiftPreaggSpan *) p_0)); }
SiftStatus sift_pg_f2store_preagg_span_ref(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_span_ref((SiftPreaggSpan *) p_0)); }
SiftStatus sift_pg_f2store_preagg_note_elem_hit(void *p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_note_elem_hit((SiftPreaggStored *) p_0, (const SiftF2GranOffer *) p_1, s_1,
											(SiftAggScanStats *) p_2));
}
SiftStatus sift_pg_f2store_preagg_cell_counts_get(void *p_0, void *p_1, uint32 w_1, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_cell_counts_get((const SiftPreaggCellCounts *) p_0, s_1, w_1,
															   (SiftPreaggGranCount *) p_1)));
}
SiftStatus sift_pg_f2store_preagg_record_covers_offer(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_record_covers_offer((const SiftPreaggStored *) p_0,
																   (const SiftDerivedRecord *) p_1,
																   (const SiftF2GranOffer *) p_2)));
}
SiftStatus sift_pg_f2store_preagg_gran_wire_len(void *p_0, void *p_1, uint64 *u_0, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*u_0) = sift_preagg_gran_wire_len((Relation) p_0, (const SiftPreaggPart *) p_1, s_1, w_1)));
}
SiftStatus sift_pg_f2store_preagg_gran_live_dirty(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*b_0) = sift_preagg_gran_live_dirty((SiftPreaggStored *) p_0, (const SiftDerivedRecord *) p_1,
													 (const SiftF2GranOffer *) p_2, u_0, (const Bitmapset *) p_3)));
}
SiftStatus sift_pg_f2store_preagg_cell_counts_read(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_cell_counts_read((Relation) (*p_0), (const SiftPart *) p_1))); }
SiftStatus sift_pg_f2store_preagg_stored_implied_preds(void **p_0, void *p_1, void *p_2, void *p_3, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_stored_implied_preds((const SiftPreaggStored *) (*p_0),
																	(Relation) p_1, (const SiftColSchema *) p_2,
																	(const SiftColPred *) p_3, s_1)));
}
SiftStatus sift_pg_f2store_preagg_stored_sort(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_stored_sort((List *) p_0, (Oid) w_1, (Relation) p_1, (Relation) p_2,
										  (const SiftPreaggCovReq *) p_3));
}
SiftStatus sift_pg_f2store_preagg_dead_baked(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*b_0) = sift_preagg_dead_baked((const SiftPreaggStored *) p_0, (const SiftDerivedRecord *) p_1,
												(const SiftF2GranOffer *) p_2)));
}
SiftStatus sift_pg_f2store_preagg_gran_read_view(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_preagg_gran_read_view((Relation) p_0, (const SiftPreaggPart *) p_1, s_1, w_1, (SiftPreaggGran *) p_2));
}
SiftStatus sift_pg_f2store_preagg_gran_read_projected(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_preagg_gran_read_projected((Relation) p_0, (const SiftPreaggPart *) p_1, s_1, w_1,
												  (const SiftPreaggReadSpec *) p_2, (SiftPreaggGran *) p_3));
}
SiftStatus sift_pg_f2store_preagg_gran_exceeds_budget(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_gran_exceeds_budget((Relation) p_0, (const SiftPreaggPart *) p_1,
																   s_1, w_1, (const SiftPreaggReadSpec *) p_2)));
}
SiftStatus sift_pg_f2store_preagg_cube_skipped_grans(void *p_0, void *p_1, uint32 *w_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = sift_preagg_cube_skipped_grans((Relation) p_0, (const SiftPreaggPart *) p_1, s_1))); }
SiftStatus sift_pg_f2store_preagg_stored_open(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, int32 s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_stored_open((SiftPreaggStored *) p_0, (Relation) p_1, (Relation) p_2,
														   (Oid) w_1, (List *) p_3, s_1)));
}
SiftStatus sift_pg_f2store_preagg_record_open(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_record_open(
							  (const SiftPreaggStored *) (*p_0), (Relation) p_1, (const SiftPart *) p_2,
							  (const SiftDerivedRecord *) p_3, (const SiftF2GranOffer *) p_4)));
}
SiftStatus sift_pg_f2store_preagg_stored_elem_record(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_stored_elem_record((SiftPreaggStored *) (*p_0), (const SiftF2GranOffer *) p_1))); }
SiftStatus sift_pg_f2store_preagg_cover_parts(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_7, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = (void *) sift_preagg_cover_parts(
					(Relation) (*p_0), (Relation) p_1, (Snapshot) p_2, (const struct SiftScopeRouter *) p_3,
					(List *) p_4, (const uint64 **) p_5, (int *) p_6, sift_agg_map_preagg_try_granule, p_7)));
}
SiftStatus sift_pg_f2store_preagg_stored_candidates(void **p_0, void *p_1, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_stored_candidates((Relation) (*p_0), (Oid) w_1, (List *) p_1))); }
SiftStatus sift_pg_f2store_preagg_veto_reason(void **p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_veto_reason((List *) (*p_0), (Oid) w_1))); }
SiftStatus sift_pg_f2store_preagg_plan_is_month_only(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_plan_is_month_only((const SiftPreaggIndexSpec *) p_0))); }
SiftStatus sift_pg_f2store_preagg_inputs_att_bloom(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = sift_preagg_inputs_att_bloom((const Bitmapset *) p_0, (const SiftF2Store *) p_1))); }
SiftStatus sift_pg_f2store_agg_preagg_reads_for_aggs(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_7, void *p_8, uint64 u_0, int32 s_1, int32 s_2, bool *b_0, bool b_1, bool b_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(SiftPreaggReads rd =
					  sift_agg_preagg_reads_for_aggs((const SiftPreaggCubeDesc *) p_3, (const SiftAggCall *) p_5,
													 s_1, (const int *) p_6, s_2, (*b_0), b_1, b_2);
				  (*b_0) = sift_preagg_elem_live_subtract(
					  (SiftPreaggStored *) p_0, (const SiftDerivedRecord *) p_1, (const SiftF2GranOffer *) p_2,
					  (const SiftPreaggCubeDesc *) p_3, (const SiftKeyDict *) p_4, &rd, u_0,
					  (const Bitmapset *) p_7, (SiftPreaggGran *) p_8);
	); }
SiftStatus sift_pg_f2store_derived_bound(void **p_0, void *p_1, void *p_2, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftDerivedBase bd = sift_derived_bound((Relation) (*p_0), (Relation) p_1, (Relation) p_2);
		(*w_0) = (uint32) sift_preagg_index_granularity((Relation) p_1), (*p_0) = bd.rel ? (void *) sift_preagg_index_prepare((Relation) (*p_0), (Relation) p_1, &bd, false) : NULL;
	); }
SiftStatus sift_pg_f2store_derived_plan_base_oid(void *p_0, uint32 *w_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = sift_derived_plan_base_oid((Relation) p_0, (Oid) w_1))); }
SiftStatus sift_pg_f2store_derived_list_gran_ok(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_derived_list_gran_ok((const SiftDerivedListPart *) p_0,
															 (const SiftPreaggPredBind *) p_1,
															 (const SiftF2GranOffer *) p_2)));
}
SiftStatus sift_pg_f2store_derived_list_granule_current(void *p_0, void *p_1, void *p_2, void *p_3, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_derived_list_granule_current(
							  (SiftDerivedListBindCtx *) p_0, (SiftDerivedListPart *) p_1,
							  (const SiftF2GranOffer *) p_2, (const SiftDerivedRecord *) p_3)));
}
SiftStatus sift_pg_f2store_derived_list_bind_part(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_derived_list_bind_part(
							  (SiftDerivedListBindCtx *) (*p_0), (const SiftF2GranOffer *) p_1, (Relation) p_2,
							  (const SiftPart *) p_3, (SiftPreaggStored *) p_4, (const SiftDerivedRecord *) p_5)));
}
SiftStatus sift_pg_f2store_agg_preagg_rows_known(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_preagg_rows_known((SiftAggVet *) p_0, (AggVisMap *) p_1,
															  (const SiftF2GranOffer *) p_2)));
}
SiftStatus sift_pg_f2store_agg_preagg_vqual_absence(void *p_0, void *p_1, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = (uint32) sift_agg_preagg_vqual_absence((const SiftPreaggVqual *) p_0,
																		  (const SiftF2GranOffer *) p_1)));
}
SiftStatus sift_pg_f2store_agg_preagg_map_vqual_bind(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_preagg_map_vqual_bind(
							  (SiftPreaggElemBind *) p_0, (const SiftAggSpec *) p_1, (const SiftF2GranOffer *) p_2,
							  (const SiftStarDim *) p_3, s_1, s_2, (List *) p_4, (MemoryContext) p_5)));
}
SiftStatus sift_pg_f2store_agg_preagg_map_injective(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_preagg_map_injective((const SiftAggSpec *) p_0, (SiftUnEmit *) p_1,
																 (SiftAggElemEval *) p_2, (const SiftAggPipe *) p_3,
																 (const SiftGranuleDict *) p_4, (MemoryContext) p_5,
																 (uint64 *) p_6)));
}
SiftStatus sift_pg_f2store_agg_derived_preagg_catalog_def(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_derived_preagg_catalog_def((Relation) (*p_0), (Relation) p_1,
																				(Relation) p_2)));
}
SiftStatus sift_pg_f2store_agg_spec_range_days(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, bool *b_0, double *f_0, double *f_1, double *f_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*b_0) = sift_agg_spec_range_days((PlannerInfo *) p_0, (RelOptInfo *) p_1, (Relation) p_2,
												  (Relation) p_3, (const SiftAggSpec *) p_4, f_0, f_1, f_2)));
}
SiftStatus sift_pg_f2store_i64_sort_unique(void *p_0, uint64 *u_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = sift_i64_sort_unique((int64 *) p_0, w_1))); }
SiftStatus sift_pg_f2store_agg_group_merge_cells(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_group_merge_cells((SiftAggGroup *) p_0, NULL, (const AggAcc *) p_1, 1)); }
SiftStatus sift_pg_f2store_agg_group_update_cells(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_group_update_cells((SiftAggGroup *) p_0, (const SiftBatchSel *) p_1,
											  (SiftVec *const *) p_2, (SiftVec *const *) p_3,
											  (const AggAcc *) p_4));
}
SiftStatus sift_pg_f2store_agg_group_update_cells_prov(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, uint64 u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_agg_group_update_cells_prov((SiftAggGroup *) p_0, (const SiftBatchSel *) p_1,
												   (SiftVec *const *) p_2, (SiftVec *const *) p_3,
												   (const AggAcc *) p_4, u_0, (const uint8 *) p_5));
}
SiftStatus sift_pg_f2store_agg_group_merge_dist(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_group_merge_dist((SiftAggGroup *) p_0, s_1, (SiftVec *const *) p_1, (SiftVec *) p_2,
											(uint16) w_1));
}
SiftStatus sift_pg_f2store_agg_group_update_dist_cells_prov(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_agg_group_update_dist_cells_prov((SiftAggGroup *) p_0, s_1, (const SiftBatchSel *) p_1,
														(SiftVec *const *) p_2, (SiftVec *const *) p_3, u_0));
}
SiftStatus sift_pg_f2store_agg_group_update_dist_batch(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, bool b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_agg_group_update_dist_batch((SiftAggGroup *) p_0, (const int *) p_1, s_1,
												   (const SiftBatchSel *) p_2, (SiftVec *const *) p_3,
												   (SiftVec *const *) p_4, b_0));
}
SiftStatus sift_pg_f2store_agg_preagg_merge_cells(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_merge_cells((SiftAggPreagg *) p_0, (const PartBind *) p_1,
											  (const SiftPreaggGran *) p_2, (const int *) p_3, s_1,
											  (const AggAcc *) p_4));
}
SiftStatus sift_pg_f2store_agg_preagg_cells_to(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_cells_to((SiftAggGroup *) p_0, NULL, (const PartBind *) p_1,
										   (SiftVec *const *) p_2, (const AggAcc *) p_3, (uint16) w_1));
}
SiftStatus sift_pg_f2store_agg_clause_bind(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_clause_bind(CurrentMemoryContext, (const List *) p_0,
														(const SiftAggSpec *) p_1, (SiftClause *) p_2)));
}
SiftStatus sift_pg_f2store_agg_elem_eval(void *p_0, void *p_1, void *p_2, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_elem_eval((SiftAggElemEval *) p_0, (const SiftVec *) p_1, 0, w_1, NULL, (uint64 *) p_2)); }
SiftStatus sift_pg_f2store_agg_elem_eval_open(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_elem_eval_open(CurrentMemoryContext, (List *) (*p_0)))); }
SiftStatus sift_pg_f2store_agg_elem_cells_ok_f2(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*b_0) = sift_agg_elem_cells_ok_f2((const SiftAggSpec *) p_0, (const SiftAggElemEval *) p_1,
												   (uint64 *) p_2, true, true)));
}
SiftStatus sift_pg_f2store_agg_elem_eval_where_mask(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*b_0) = sift_agg_elem_eval_where_mask((const SiftAggElemEval *) p_0, s_1,
													   (bool (*)(const SiftPred *, const void *, uint8 *)) p_1,
													   (const SiftPreaggCubeDesc *) p_2, (uint8 *) p_3)));
}
SiftStatus sift_pg_f2store_agg_elem_eval_where_eq_str(void *p_0, void **p_1, uint32 *w_1, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_elem_eval_where_eq_str((const SiftAggElemEval *) p_0, s_1,
																   (const char **) p_1, w_1)));
}
SiftStatus sift_pg_f2store_un_emit_derive_pairs(void *p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_emit_derive_pairs((const SiftUnEmit *) p_0, w_1)); }
SiftStatus sift_pg_f2store_un_emit_pg_pairs(void *p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_emit_pg_pairs((const SiftUnEmit *) p_0, s_1)); }
SiftStatus sift_pg_f2store_un_emit_arith_pairs(void *p_0, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_emit_arith_pairs((const SiftUnEmit *) p_0, s_1, w_1)); }
SiftStatus sift_pg_f2store_agg_pgexpr_derive(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pgexpr_derive((SiftAggPgExpr *) p_0, (const SiftVec *const *) p_1,
										 (const SiftBatchSel *) p_2, (SiftVxOut *) p_3));
}
SiftStatus sift_pg_f2store_agg_pgexpr_vars(void *p_0, void **p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_pgexpr_vars((const Expr *) p_0, SIFT_AGG_PGX_RELID, 0, (List **) p_1))); }
SiftStatus sift_pg_f2store_agg_pgexpr_of(void **p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_pgexpr_of(CurrentMemoryContext, (const SiftAggSpec *) (*p_0),
													  (const SiftAggDerive *) p_1, (const SiftAggPgItem *) p_2,
													  (const SiftAggPgIn *) p_3)));
}
SiftStatus sift_pg_f2store_agg_month_invariant_derive(void *p_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_month_invariant_derive((const SiftAggSpec *) p_0, s_1))); }
SiftStatus sift_pg_f2store_agg_month_expr_jexpr(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*b_0) = sift_agg_month_expr_jexpr((const SiftAggSpec *) p_0, s_1, s_2, true, (SiftMonthUnit *) p_1,
												   (int *) p_2, (int *) p_3, (Interval *) p_4)));
}
SiftStatus sift_pg_f2store_agg_month_expr_derive(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*b_0) = sift_agg_month_expr_derive((const SiftAggSpec *) p_0, s_1, s_2, (SiftMonthUnit *) p_1,
													&(SiftAggCol){0}, (int *) p_2, (Interval *) p_3)));
}
SiftStatus sift_pg_f2store_star_push(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((const SiftStarDim *) p_0)->shape.null_safe == 0 &&
								   sift_star_push((const SiftStarDim *) p_0, 0).kind == SSP_EXACT &&
								   sift_star_push((const SiftStarDim *) p_0, 0).nkeys >
									   (uint32) sift_limit(point_values, SIFT_POINT_MAX_VALUES)));
}
SiftStatus sift_pg_f2store_agg_star_one_pass(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_star_one_pass((const SiftAggStarRun *) p_0))); }
SiftStatus sift_pg_f2store_star_cursor_init(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftStarProbe pr = {.n = (uint16) w_1, .active = (const uint64 *) p_1};
		SiftStarCursor cur;
		uint16		fi[SIFT_VEC_LEN];
		uint32		mr[SIFT_VEC_LEN], nm;
		for (int k = 0; k < s_1; k++)
			pr.key[k] = &((const SiftVec *) p_2)[k];
		sift_star_cursor_init((const SiftStarDim *) p_0, &cur);
		while ((nm = sift_star_expand((const SiftStarDim *) p_0, &pr, NULL, &cur, fi, mr, SIFT_VEC_LEN)) > 0)
			((void (*) (void *, uint32, const uint16 *, const uint32 *)) p_3)(p_4, nm, fi, mr);
		sift_star_cursor_free(&cur);
	); }
SiftStatus sift_pg_f2store_agg_scan_src_make(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(UnRun *u = (UnRun *) p_0; const SiftAggScanSrc fact = sift_agg_scan_src_make(
												(const SiftAggSpec *) p_1, u->vet.heap, u->table ? NULL : u->host,
												sift_store_ops_require(RelationGetRelid(u->host), u->table));
				  sift_agg_two_classify_mapping_dim((SiftTwoExtPlan *) p_2, w_1),
				  ((SiftTwoExtPlan *) p_2)->dead_lookup.dim_states = sift_agg_star_dim_states(u->star),
				  sift_two_bind_dead_lookup_plan(&u->x->dim[s_1], sift_agg_star_dim_ps(u->star, s_1), &fact,
												 &((SiftTwoExtPlan *) p_2)->dead_lookup, CurrentMemoryContext);
	); }
SiftStatus sift_pg_f2store_agg_star_dim_try(void **p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_star_dim_try((const SiftAggStarRun *) (*p_0), s_1))); }
SiftStatus sift_pg_f2store_agg_time_bound_of(void **p_0, int64 *i_0, int64 *i_1, int64 *i_2, int64 *i_3, uint64 *u_0, uint32 *w_0, int32 *s_0, bool *b_0, bool *b_1, bool *b_2, bool *b_3, bool *b_4, bool *b_5, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftTimeBound tb = {0};
		*b_0 = sift_agg_time_bound_of(*p_0, SIFT_AGG_BQ_RELID, NULL, &tb);
		if (*b_0) {
			*i_0 = tb.lo;
			*i_1 = tb.hi;
			*i_2 = tb.safe_lo;
			*i_3 = tb.safe_hi;
			*w_0 = tb.vartype;
			*s_0 = tb.attno;
			*b_1 = tb.exact;
			*b_2 = tb.empty;
			*b_3 = tb.has_lo;
			*b_4 = tb.has_hi;
			*b_5 = tb.may_raise;
			*u_0 = tb.safe_allow_inf;
			*p_0 = NULL;
		}
	); }
SiftStatus sift_pg_f2store_agg_preagg_scope_cell_mult(void *p_0, void *p_1, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = (uint64) sift_agg_preagg_scope_cell_mult(
							  &((const PartBind *) p_0)->scope, (const SiftPreaggCubeDesc *) p_1,
							  ((const PartBind *) p_0)->dict, (const SiftPreaggGroupHdr *) p_2)));
}
SiftStatus sift_pg_f2store_agg_preagg_scope_scale_cell(void *p_0, void *p_1, void *p_2, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_preagg_scope_scale_cell(&((const PartBind *) p_0)->scope,
																	((const SiftAggPreagg *) p_1)->spec,
																	(AggAcc *) p_2, w_1)));
}
SiftStatus sift_pg_f2store_agg_linear_fits(void *p_0, void *p_1, void *p_2, uint64 *u_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) (((AggAcc *) p_2)->n = ((const SiftPreaggMeasure *) p_1)->count_nonnull,
				(*b_0) = ((const SiftPreaggMeasure *) p_1)->count_nonnull == 0 ||
						 (sift_agg_linear_fits(&((const PartBind *) p_0)->agg[s_1].lin,
											   ((const SiftPreaggMeasure *) p_1)->u.i.min_i,
											   ((const SiftPreaggMeasure *) p_1)->u.i.max_i) &&
						  sift_agg_linear_sum(&((const PartBind *) p_0)->agg[s_1].lin,
											  (SiftI128){(uint64) ((const SiftPreaggMeasure *) p_1)->u.i.sum_lo,
														 ((const SiftPreaggMeasure *) p_1)->u.i.sum_hi},
											  (int64) ((const SiftPreaggMeasure *) p_1)->count_nonnull,
											  (SiftI128 *) u_0) &&
						  (acc_set_i128((AggAcc *) p_2, *(SiftI128 *) u_0), true))));
}
SiftStatus sift_pg_f2store_agg_preagg_meas_acc(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_meas_acc(
		&((const SiftAggSpec *) p_0)->agg[s_1],
		sift_pag_measure((const SiftPreaggCubeDesc *) p_1, (const SiftPreaggGroupHdr *) p_2, s_2), (AggAcc *) p_3));
}
SiftStatus sift_pg_f2store_agg_member_path(void **p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_member_path((const SiftAggSpec *) (*p_0), s_1))); }
SiftStatus sift_pg_f2store_value(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = p_0 == (void *) sift_f2_unnest_scope_sink); }
SiftStatus
sift_pg_f2store_opaque(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6,
					   void **p_7, void **p_8, void **p_9, uint64 *u_0, uint64 *u_1, int32 *s_0, int32 *s_1,
					   int32 *s_2, int32 *s_3, bool *b_0, bool *b_1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		F2Scan *scan = *b_0 ? ((IndexScanDesc) *p_0)->opaque : *p_0;
		*p_0 = (void *) scan->bridge;
		*p_1 = scan->bridge_skipped;
		*p_2 = scan->bridge_parts_skipped;
		*p_3 = (void *) scan->preloaded;
		*p_4 = scan->cx;
		*p_5 = scan->preds;
		*p_6 = (void *) scan->ext_preds;
		*p_7 = (void *) scan->zones;
		*p_8 = (void *) scan->psets;
		*p_9 = &scan->rowwin;
		*u_0 = scan->tid_lo;
		*u_1 = scan->tid_hi;
		*s_0 = scan->n_ext_preds;
		*s_1 = scan->nzones;
		*s_2 = scan->npreds;
		*s_3 = scan->sink_leaves
							  ? scan->nsink_leaves
							  : 0;
		*b_0 = scan->tid_range;
		*b_1 = scan->ext_recheck;
	); }
SiftStatus sift_pg_f2store_opaque_105_0(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, int32 *s_0, int32 *s_1, int32 *s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = (void *) ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->preds;
		void *result_p1 = (void *) ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->ret_leaf;
		void *result_p2 = (void *) ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->sink_leaves;
		void *result_p3 = (void *) ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->sink_dict;
		void *result_p4 =
			((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->grans
				? &((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->grans->bytes_decoded
				: NULL;
		int32 result_s0 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->npreds;
		int32 result_s1 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->nret;
		int32 result_s2 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->nsink_leaves;
		bool result_b0 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->sink != NULL;
		(*b_0) = result_b0;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(*p_3) = result_p3;
		(*p_4) = result_p4;
		(*s_0) = result_s0;
		(*s_1) = result_s1;
		(*s_2) = result_s2;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_opaque_105_0_2(void *p_0, void *p_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->bscores = (float4 *) p_1)); }
SiftStatus sift_pg_f2store_f2_grans(void *p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (F2_GRANS(((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0)), pruned_search))); }
SiftStatus sift_pg_f2store_f2_grans_105_0(void *p_0, uint64 u_0, int32 s_1, bool b_0, bool b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		b_1 ? (void) (F2_GRANS(((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0)), scanned))
			: (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->grans
				   ? (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->grans->bytes_compressed += u_0,
					  ((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->grans->bridge_rows += s_1)
				   : 0,
			   s_1 > 0
				   ? (void) (F2_GRANS(((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0)), scanned))
				   : (void) (F2_GRANS(((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0)), pruned_search))));
}
SiftStatus sift_pg_f2store_opaque_105_0_3(void *p_0, void *p_1, void *p_2, int32 s_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->ext_preds = (const SiftColPred *) p_1,
		((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->n_ext_preds = s_1,
		(void) (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->bridge_parts_skipped = (uint64 *) p_2));
}
SiftStatus sift_pg_f2store_opaque_105_0_4(void *p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->ext_recheck = true)); }
SiftStatus sift_pg_f2store_opaque_105_0_5(void *p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->heap_decide = true)); }
SiftStatus sift_pg_f2store_opaque_105_0_6(void *p_0, void *p_1, int32 s_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->zones = (const SiftColPrune *) p_1,
				  (void) (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->nzones = s_1));
}
SiftStatus sift_pg_f2store_opaque_105_0_7(void *p_0, void *p_1, int32 s_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->dyn_preds = (const SiftDynPred *) p_1,
				  (void) (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->ndyn_preds = s_1));
}
SiftStatus sift_pg_f2store_f2_stat(SiftErrBuf *err) { SIFT_LEAF_TRY((void) (F2_STAT(compressed))); }
SiftStatus sift_pg_f2store_sift_lazy_granule(void *p_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_1) = ((const SiftLazyGranule *) p_0)->gd.nrows)); }
SiftStatus sift_pg_f2store_chunks(void *p_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = (((const SiftGranuleHeader *) p_0)->chunks[s_1 + 1].flags & SIFT_CHUNK_HAS_OVERFLOW) != 0)); }
SiftStatus sift_pg_f2store_pred_class(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (*p_0) ? (void *) ((const SiftPreaggPredBind *) (*p_0))->pred_class : NULL)); }
SiftStatus sift_pg_f2store_always_true(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = ((*p_0) && ((const SiftPreaggElemBind *) (*p_0))->vq &&
									!((const SiftPreaggElemBind *) (*p_0))->vq->always_true &&
									!((const SiftPreaggElemBind *) (*p_0))->vq_implied)
									   ? (void *) ((const SiftPreaggElemBind *) (*p_0))->vq
									   : NULL));
}
SiftStatus sift_pg_f2store_f2_rel(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((const SiftF2GranOffer *) p_0)->gd &&
								   (((const SiftF2GranOffer *) p_0)->desc->ext_flags & SIFT_PART_EXT_PREAGG) &&
								   (((const SiftF2GranOffer *) p_0)->gd->flags & SIFT_GDESC_HAS_PREAGG) &&
								   !(((const SiftF2GranOffer *) p_0)->rel->rd_rel->relkind == RELKIND_INDEX &&
									 sift_f2_rel(((const SiftF2GranOffer *) p_0)->rel)->spec.preagg_decl == NULL)));
}

/* check-memory: allow-allocs planner/explain/sort allocations follow statement metadata */
typedef struct CGpuAccSlot {
	int64 n;
	uint64 v0;
	int64 v1;
} CGpuAccSlot;
static void (*gpu_dsm_cb)(void *, size_t) = NULL;
static void gpu_dsm_init_tramp(SIFT_DSM_INIT_ARGS) { (void)(gpu_dsm_cb ? (gpu_dsm_cb(ptr, 0), 0) : 0); }
static char * sift_gpu_stage(SiftGpuShm *shm, int slot) { return (char *)shm + TYPEALIGN(64, sizeof(SiftGpuShm)) + (Size)slot * SIFT_GPU_STAGE_BYTES; }
SiftStatus sift_gpu_pg_format(Relation rel, bool table, SiftStoreSchema *schema, bool *supported, const SiftGpuOps **gpu, double *rows, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftStoreOps *ops = sift_store_ops_for_oid(RelationGetRelid(rel), table);
		SiftStoreStats stats;
		*supported = ops && ops->gpu && ops->schema(RelationGetRelid(rel), table, schema) &&
					 ops->stats(RelationGetRelid(rel), table, &stats);
		if (*supported) {
			*gpu = ops->gpu;
			*rows = stats.live_rows;
		}
	); }

SiftStatus sift_gpu_pg_strategy(uint64 op, uint64 family, int64 *strategy, int64 *negated, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*strategy = get_op_opfamily_strategy(op, family);
		*negated = get_op_opfamily_strategy(get_negator(op), family);
	); }

SiftStatus sift_gpu_pg_order(uint64 op, uint64 collation, bool *valid, bool *binary, int64 *strategy, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Oid family, type;
		SiftCmpStrategy cmp = 0;
		*valid = get_ordering_op_properties(op, &family, &type, &cmp);
		*binary = OidIsValid(collation) && sift_collate_is_c(collation);
		*strategy = cmp;
	); }

SiftStatus sift_gpu_pg_plan(const SiftGpuQuery *q, MemoryContext ctx, SiftGpuPlan **plan, SiftErrBuf *err) { SIFT_LEAF_TRY(*plan = q->ops->plan(q, ctx)); }
SiftStatus sift_gpu_pg_free(SiftGpuPlan *plan, SiftErrBuf *err) { SIFT_LEAF_TRY(plan->ops->free(plan)); }
SiftStatus sift_gpu_pg_keys(SiftGpuPlan *plan, SiftVkKey *keys, SiftErrBuf *err) { SIFT_LEAF_TRY(plan->ops->keys(plan, keys)); }
SiftStatus sift_gpu_pg_load(SiftGpuPlan *plan, uint64 start, uint64 max_group, uint64 limit, const uint8 *resident, bool *ok, uint64 *end, const char **reason, SiftErrBuf *err) { SIFT_LEAF_TRY(
		uint32 next = start;
		*ok = plan->ops->load(plan, start, max_group, limit, resident, &next, reason);
		*end = next;
	); }

SiftStatus sift_gpu_pg_tab_key(SiftGpuPlan *plan, uint64 first, uint64 last, SiftVkTabKey *key, SiftErrBuf *err) { SIFT_LEAF_TRY(plan->ops->tab_key(plan, first, last, key)); }
SiftStatus sift_gpu_pg_unload(SiftGpuPlan *plan, SiftErrBuf *err) { SIFT_LEAF_TRY(plan->ops->unload(plan)); }
SiftStatus sift_gpu_pg_locate(SiftGpuPlan *plan, uint64 index, uint64 *pid, uint64 *generation, uint64 *group, SiftErrBuf *err) { SIFT_LEAF_TRY(
		uint32 id = 0, g = 0;
		plan->ops->locate(plan, index, &id, generation, &g);
		*pid = id;
		*group = g;
	); }

SiftStatus sift_gpu_pg_units(const SiftGpuQuery *q, const SiftGpuPlan *plan, MemoryContext ctx, SiftGpuUnits **units, const char **reason, SiftErrBuf *err) { SIFT_LEAF_TRY(*units = sift_gpu_units(q, plan, ctx, reason)); }

SiftStatus
sift_gpu_pg_fold(const SiftGpuQuery *q, const SiftGpuPlan *plan, const SiftGpuUnits *units,
				 const SiftGpuUnit *unit, const int64 *keys, const CGpuAccSlot *accs, uint64 nulls,
				 uint32 count, uint32 row, const SiftGpuEmit *emit, MemoryContext ctx, TupleDesc desc,
				 SiftAggGroup **group, bool interrupts, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftAggGroup *g = *group;
		SiftAggAccIn in[SIFT_VK_MAXAGGS];
		SiftAggStrIn str[SIFT_VK_MAXKEYS];
		if (!g)
			g = sift_agg_group_new(q->spec, ctx, desc);
		for (uint32 i = 0; i < count; i++)
			in[i] = (SiftAggAccIn){.n = accs[i].n, .v0 = accs[i].v0, .v1 = accs[i].v1};
		sift_agg_group_fold_rec(
			g, keys, sift_gpu_key_strings(q, plan, units, unit, row, emit->key_slot, keys, nulls, str), nulls,
			in);
		if (interrupts)
			CHECK_FOR_INTERRUPTS();
		*group = g;
	); }

SiftStatus sift_gpu_pg_group_new(const SiftAggSpec *spec, MemoryContext ctx, TupleDesc desc, SiftAggGroup **group, SiftErrBuf *err) { SIFT_LEAF_TRY(*group = sift_agg_group_new(spec, ctx, desc)); }
SiftStatus sift_gpu_pg_group_free(SiftAggGroup *group, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_group_free(group)); }
SiftStatus sift_gpu_pg_warn(const char *message, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ereport(WARNING, (errmsg("sift.gpu: %s; the scan runs on the CPU", message)));
	); }

SiftStatus sift_gpu_pg_error(const char *message, uint64 code, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ereport(ERROR, (errcode(code == 2	? ERRCODE_DIVISION_BY_ZERO
								: code == 3 ? ERRCODE_DATETIME_VALUE_OUT_OF_RANGE
											: ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE),
						errmsg("%s", message)));
	); }

SiftStatus sift_gpu_pg_log(const char *message, SiftErrBuf *err) { SIFT_LEAF_TRY(ereport(LOG, (errmsg("sift: GPU worker: %s", message)))); }
SiftStatus sift_gpu_pg_attach(void *init, void **shm, SiftErrBuf *err) { SIFT_LEAF_TRY(
		gpu_dsm_cb = (void (*)(void *, size_t))init;
		*shm = sift_dsm_try(SIFT_GPU_SHM_NAME, SIFT_GPU_SHM_BYTES, gpu_dsm_init_tramp);
	); }

SiftStatus sift_gpu_pg_find(void **shm, SiftErrBuf *err) { SIFT_LEAF_TRY(*shm = sift_dsm_find(SIFT_GPU_SHM_NAME, NULL)); }
SiftStatus sift_gpu_pg_register(const void *extra, uint64 bytes, bool *started, SiftErrBuf *err) { SIFT_LEAF_TRY(
		BackgroundWorker bw = {.bgw_flags = BGWORKER_SHMEM_ACCESS,
							   .bgw_start_time = BgWorkerStart_ConsistentState,
							   .bgw_restart_time = BGW_NEVER_RESTART,
							   .bgw_notify_pid = MyProcPid,
							   .bgw_library_name = "pg_sift",
							   .bgw_function_name = "sift_gpu_worker_main",
							   .bgw_name = "sift gpu worker",
							   .bgw_type = "sift gpu"};
		BackgroundWorkerHandle *h;
		pid_t pid;
		memcpy(bw.bgw_extra, extra, bytes);
		sift_bgw_stamp_build(&bw);
		*started = RegisterDynamicBackgroundWorker(&bw, &h) &&
				   WaitForBackgroundWorkerStartup(h, &pid) == BGWH_STARTED;
	); }

SiftStatus sift_gpu_pg_reset(void) {
	ResetLatch(MyLatch);
	return SIFT_STATUS_OK;
}
SiftStatus sift_gpu_pg_wait(int64 timeout, SiftErrBuf *err) { SIFT_LEAF_TRY((void)WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, timeout, PG_WAIT_EXTENSION)); }
SiftStatus sift_gpu_pg_wait_reset(int64 timeout, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void)WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, timeout, PG_WAIT_EXTENSION);
		ResetLatch(MyLatch);
	); }

SiftStatus sift_gpu_pg_now(int64 *now) {
	*now = GetCurrentTimestamp();
	return SIFT_STATUS_OK;
}
SiftStatus sift_gpu_pg_cancelled(int64 die_only, bool *cancelled) {
	*cancelled = ProcDiePending || (!die_only && QueryCancelPending);
	return SIFT_STATUS_OK;
}

SiftStatus
sift_gpu_pg_idle(SiftGpuShm *shm, uint64 mask)
{
	const Size pg = sysconf(_SC_PAGESIZE);
	for (int i = 0; i < SIFT_GPU_SLOTS; i++)
		if ((mask >> i) & 1)
			(void)madvise((void *)TYPEALIGN(pg, sift_gpu_stage(shm, i)), SIFT_GPU_STAGE_BYTES - pg,
						  MADV_DONTNEED);
	sift_mem_trim_os();
	return SIFT_STATUS_OK;
}
SiftStatus sift_gpu_pg_pid(uint64 *pid) {
	*pid = MyProcPid;
	return SIFT_STATUS_OK;
}
SiftStatus sift_gpu_pg_worker(void *extra, uint64 bytes, uint64 *pid, int64 *number, MemoryContext *ctx, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_bgw_check_build();
		memcpy(extra, MyBgworkerEntry->bgw_extra, bytes);
		pqsignal(SIGTERM, die);
		BackgroundWorkerUnblockSignals();
		*pid = MyProcPid;
		*number = MyProcNumber;
		*ctx = CurrentMemoryContext;
	); }

SiftStatus sift_gpu_pg_on_exit(void *fn, void *arg, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_shm_register_before_exit((pg_on_exit_callback)fn, PointerGetDatum(arg))); }
SiftStatus sift_gpu_pg_serve(MemoryContext ctx, void *callback, void *arg, SiftErrBuf *error, char **message, bool *failed) {
	MemoryContext old = MemoryContextSwitchTo(ctx);
	SiftStatus (*fn)(void *, SiftErrBuf *) = (SiftStatus (*)(void *, SiftErrBuf *))callback;
	SIFT_PG_TRY_QUIET();
	{
		*failed = fn(arg, error) != SIFT_STATUS_OK;
	}
	SIFT_PG_CATCH_QUIET();
	{
		MemoryContextSwitchTo(ctx);
		*message = CopyErrorData()->message;
		FlushErrorState();
		*failed = true;
	}
	SIFT_PG_END_TRY_QUIET();
	MemoryContextSwitchTo(old);
	return SIFT_STATUS_OK;
}
SiftStatus sift_gpu_pg_exit(int64 code) {
	proc_exit(code);
	return SIFT_STATUS_OK;
}
SiftStatus sift_gpu_pg_release(MemoryContext old, MemoryContext ctx, bool trim, SiftErrBuf *err) { SIFT_LEAF_TRY(
		if (old)
			MemoryContextSwitchTo(old);
		if (trim)
			sift_mem_release_os(MemoryContextMemAllocated(ctx, true));
		MemoryContextDelete(ctx);
	); }

SiftStatus sift_gpu_pg_own(MemoryContext ctx, void *ptr, void *release, SiftErrBuf *err) { SIFT_LEAF_TRY((void)sift_rs_own(ctx, ptr, (void (*)(void *))release)); }
SiftStatus sift_gpu_pg_topn(const SiftAggTopNSpec *spec, int64 *keys, int64 *att, bool *ties, bool *desc, bool *nulls, uint64 *type, uint64 *rows) {
	*keys = spec->nkeys;
	*att = spec->key[0].attno;
	*ties = spec->with_ties;
	*desc = spec->order[0].desc;
	*nulls = spec->order[0].nulls_first;
	*type = spec->key[0].typid;
	*rows = spec->rows;
	return SIFT_STATUS_OK;
}
SiftStatus sift_gpu_pg_predicate(const Node *node, bool *valid, const Var **var, int64 *att, uint64 *value, bool *any, uint64 *op, uint64 *collation, uint64 *type, uint64 *constant) {
	bool array = IsA(node, ScalarArrayOpExpr);
	const List *args = array ? ((const ScalarArrayOpExpr *)node)->args : ((const OpExpr *)node)->args;
	*valid = list_length(args) == 2 && IsA(linitial(args), Var) && IsA(lsecond(args), Const) &&
			 !((const Const *)lsecond(args))->constisnull;
	if (*valid) {
		const Var *v = linitial(args);
		const Const *k = lsecond(args);
		*var = v;
		*att = v->varattno;
		*value = k->constvalue;
		*any = array && ((const ScalarArrayOpExpr *)node)->useOr;
		*op = array ? ((const ScalarArrayOpExpr *)node)->opno : ((const OpExpr *)node)->opno;
		*collation = array ? InvalidOid : ((const OpExpr *)node)->inputcollid;
		*type = v->vartype;
		*constant = k->consttype;
	}
	return SIFT_STATUS_OK;
}
SiftStatus sift_gpu_pg_null_test(const NullTest *test, bool *valid, Expr **var, int64 *att, uint64 *type, bool *is_null) {
	*valid = IsA(test->arg, Var);
	if (*valid) {
		*var = test->arg;
		*att = ((const Var *)test->arg)->varattno;
		*type = ((const Var *)test->arg)->vartype;
		*is_null = test->nulltesttype == IS_NULL;
	}
	return SIFT_STATUS_OK;
}
SiftStatus sift_gpu_pg_elements(uint64 value, uint64 *type, Datum **elems, bool **nulls, int64 *count, SiftErrBuf *err) { SIFT_LEAF_TRY(
		ArrayType *arr = DatumGetArrayTypeP(value);
		int n = 0;
		*type = ARR_ELEMTYPE(arr);
		sift_agg_array_elems(arr, elems, nulls, &n);
		*count = n;
	); }

SiftStatus sift_gpu_pg_family(Relation rel, int64 index, uint64 *family) {
	*family = rel->rd_opfamily[index - 1];
	return SIFT_STATUS_OK;
}
SiftStatus sift_gpu_pg_tag(const Node *node, int64 *tag) {
	*tag = IsA(node, ScalarArrayOpExpr) ? 1 : IsA(node, OpExpr) ? 2 : IsA(node, NullTest) ? 3 : 0;
	return SIFT_STATUS_OK;
}
uint32 sift_gpu_pg_cursor(const EState *es, int eflags) {
	bool pv = PortalIsValid(ActivePortal);
	return (agg_eflags_rescannable(eflags) ? 1U : 0U) |
		   (es && agg_eflags_rescannable(es->es_top_eflags) ? 2U : 0U) | (pv ? 4U : 0U) |
		   (pv && (!es || (ActivePortal->queryDesc && ActivePortal->queryDesc->estate == es)) ? 8U : 0U) |
		   (pv && ActivePortal->commandTag == CMDTAG_DECLARE_CURSOR ? 16U : 0U) |
		   (pv && ActivePortal->name && ActivePortal->name[0] ? 32U : 0U) |
		   (pv && (ActivePortal->cursorOptions &
				   (CURSOR_OPT_SCROLL | CURSOR_OPT_HOLD | CURSOR_OPT_FAST_PLAN | CURSOR_OPT_BINARY))
				? 64U
				: 0U);
}
