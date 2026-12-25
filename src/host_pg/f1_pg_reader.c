/*
 * src/host_pg/f1_pg_reader.c - PostgreSQL host hooks and trampolines for Format 1 reader/widescan.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "utils/numeric.h"
#include "col/col.h"
#include "col/f1/pagg.h"
#include "col/f1/reader.h"
#include "col/f1/reader_int.h"
#include "col/f1/runs.h"
#include "col/f1/src_sel.h"
#include "col/f1/src_wide.h"
#include "col/f1/src_zone.h"
#include "col/f1/wbuf.h"
#include "core/tidbridge.h"
#include "core/wide_datum.h"
#include "common/int.h"
#include "executor/instrument.h"
#include "port/pg_bitutils.h"
#include "storage/predicate.h"
#include "col/api/rel.h"
#include "col/f1/scan/gmem.h"
#include "col/f1/scan/int.h"
#include "col/like/simd.h"
#include "core/cmp.h"
#include "core/damage.h"
#include "core/f1/lane.h"
#include "core/popcount.h"
#include "catalog/pg_class_d.h"
#include "utils/float.h"
#include "agg/agg.h"
#include "agg/batch_source.h"
#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/star/run.h"
#include "agg/unnest/unnest.h"
#include "col/am/preds.h"
#include "col/arr_img.h"
#include "col/source_fold.h"
#include "col/f1/store_ops.h"
#include "col/f1/store_src.h"
#include "core/opclass.h"
#include "core/store/ops.h"
#include "table/f1/rel.h"
extern SiftStatus sift_rs_srcsel_unit(SiftSrcSel *a, const SiftColUnit *cu, uint32 *nrow, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_srcsel_read(SiftSrcSel *a, const SiftColUnit *cu, int col, SiftColVec *vec, SiftErrBuf *err);
extern SiftStatus sift_rs_srcsel_live(SiftSrcSel *a, const SiftColUnit *cu, uint64 *bits, SiftErrBuf *err);
extern SiftStatus sift_rs_srcsel_vet(SiftSrcSel *a, SiftColSource *src, const SiftColUnit *cu, uint64 *bits, SiftErrBuf *err);
extern SiftStatus sift_rs_srcsel_leaf_buf(MemoryContext cxt, SiftSrcLeafBuf *b, size_t n, SiftErrBuf *err);
extern SiftStatus sift_rs_srcsel_fill(SiftSrcSel *a, const SiftSrcLeaf *l, const SiftColVec *v, const SiftSrcBuf *buf, SiftSrcDict *dict, SiftSrcVec *vec, SiftErrBuf *err);
extern SiftStatus sift_rs_srcsel_ords(const SiftSrcSel *a, const uint32 *rows, int n, uint32 **out, SiftErrBuf *err);
extern SiftStatus sift_rs_srcsel_read_lane(SiftSrcSel *a, const SiftColUnit *cu, int col, const SiftSrcLeaf *l, const SiftSrcBuf *buf, SiftSrcDict *dict, SiftSrcVec *vec, SiftErrBuf *err);
extern SiftStatus sift_rs_srcsel_filter_types(SiftSrcSel *a, SiftColSource *cs, const SiftColUnit *cu, int col, Oid typid, bool astext, uint32 types, uint64 *bits, bool *out, SiftErrBuf *err);
extern void (*r3_a_dict_full_cb(void))(const void *, SiftSrcDict *);
static void r3_dict_full(const void *gctx, SiftSrcDict *self) {
	SiftColDict d = {.id = (uint64) (uintptr_t) self->id};
	sift_col_dict_full(gctx, &d);
	*self = (SiftSrcDict){self->id, d.n, d.off, d.bytes, d.order, d.octx};
}
SiftStatus r3_a_allocset_create(MemoryContext parent, const char *name, MemoryContext *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_mem_allocset_create(parent ? parent : CurrentMemoryContext, name));
}
double r3_a_rel_tuples(const Relation rel) {
	return rel->rd_rel->reltuples;
}
void (*r3_a_dict_full_cb(void))(const void *, SiftSrcDict *) {
	return r3_dict_full;
}
SiftStatus r3_a_srcdict_get_try(const SiftSrcDict *dict, uint32 code, uint32 *len, char *buf, const char **out, SiftErrBuf *err) {
	CF_TRY(err, *out = dict->get(dict->gctx, code, len, buf));
}
void r3_a_w128_to_decimal(int64 hi, int64 lo, int scale, char *out) {
	sift_col_w128_to_decimal(sift_col_wide_join(hi, lo), scale, out);
}
SiftStatus r3_a_text_numeric_try(const char *txt, uint8 *out, uint32 *len_out, SiftErrBuf *err) {
	CF_TRY(err,
		Datum d = DirectFunctionCall3(numeric_in, CStringGetDatum(txt), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
		uint32 len = VARSIZE_ANY(DatumGetPointer(d));
		memcpy(out, DatumGetPointer(d), len);
		pfree(DatumGetPointer(d));
		*len_out = len;
	);
}
SiftStatus r3_a_lanes_interval_try(int64 l0, int64 l1, int64 l2, uint8 *out, SiftErrBuf *err) {
	CF_TRY(err,
		Interval *p = sift_col_lanes_interval(l0, l1, l2);
		memcpy(out, p, sizeof(Interval));
		pfree(p);
	);
}
SiftStatus r3_a_ctest_make_try(const SiftColDef *def, SiftCDict *dict, const SiftColPred *p, SiftCTest *t, SiftErrBuf *err) {
	CF_TRY(err, sift_ctest_make(def, dict, p, t));
}
void r3_a_cseg_meta(const SiftColSegment *seg, const SiftColSchema **schema_out, uint32 *nsb_out) {
	*schema_out = seg->schema;
	*nsb_out = seg->nsb;
}
SiftStatus r3_a_colw_alts_try(const SiftColWTest *t, const SiftColPred **alt, int *npred, int *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_colw_alts(t, alt, npred));
}
SiftStatus r3_a_num_class_try(Datum d, int *out, SiftErrBuf *err) {
	CF_TRY(err,
		Numeric n = DatumGetNumeric(d);
		if (numeric_is_nan(n))
			*out = 1;
		else if (!numeric_is_inf(n))
			*out = 0;
		else
			*out = DatumGetCString(DirectFunctionCall1(numeric_out, d))[0] == '-' ? 3 : 2;
	);
}
SiftStatus r3_a_numeric_wide_key_try(int scale, Datum d, SiftColRound round, int64 *hi, int64 *lo, int *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_numeric_wide_key(scale, d, round, hi, lo));
}
SiftStatus r3_a_datum_values_try(const SiftColDef *def, Datum d, SiftColValue *lanes, SiftErrBuf *err) {
	CF_TRY(err, sift_col_datum_values(def, d, false, lanes));
}
SiftStatus r3_a_interval_lanes_try(Datum d, int64 *l0, int64 *l1, int64 *l2, SiftErrBuf *err) {
	CF_TRY(err, sift_col_interval_lanes(DatumGetIntervalP(d), l0, l1, l2));
}
SiftStatus r3_a_numeric_image_try(Datum d, uint32 *len, int32 *dscale, const uint8 **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_numeric_image(d, len, dscale));
}
SiftStatus r3_a_shape_test_try(const SiftColDef *def, Oid typid, int op, Datum d, MemoryContext mcxt, SiftColWTest *t, SiftErrBuf *err) {
	CF_TRY(err, sift_col_shape_test(def, typid, op, d, mcxt, t));
}
SiftStatus r3_a_shape_apply_try(const SiftColUnit *unit, const SiftColWTest *t, SiftColSel *sel, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_shape_apply(unit, t, sel));
}
bool r3_a_def_is_wide(const SiftColDef *def) {
	return sift_col_def_is_wide(def);
}
bool r3_a_def_is_image(const SiftColDef *def) {
	return sift_col_def_is_image(def);
}
int r3_a_def_value_lanes(const SiftColDef *def) {
	return sift_col_def_value_lanes(def);
}
bool r3_a_def_arrlen_head(const SiftColDef *def) {
	return sift_col_def_arrlen_head(def);
}
bool r3_a_def_arrlen_lane(const SiftColDef *def) {
	return sift_col_def_arrlen_lane(def);
}
int r3_a_def_shape(const SiftColDef *def) {
	return sift_col_def_shape(def);
}
bool r3_a_def_lane_tested(const SiftColDef *def) {
	return sift_col_def_lane_tested(def);
}
SiftStatus r3_a_unit_exact_try(const SiftColUnit *unit, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_unit_exact(unit));
}
SiftStatus r3_a_unit_net_rows_try(SiftColUnit *unit, int *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_unit_net_rows(unit));
}
bool r3_a_crun_head_info(const SiftCRun *r, uint32 *nlo, uint32 *nhi) {
	if (r->heads == 0)
		return false;
	sift_crun_head_counts(r->heads, r->n, nlo, nhi);
	return true;
}
const char *r3_a_tupdesc_attname(TupleDesc desc, int attno) {
	return NameStr(TupleDescAttr(desc, attno - 1)->attname);
}
SiftStatus r3_a_def_typid_try(TupleDesc desc, const SiftColDef *def, Oid *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_def_typid(desc, def));
}
SiftStatus r3_a_list_append_str_try(List *list, const char *s, size_t len, List **out, SiftErrBuf *err) {
	CF_TRY(err, *out = lappend(list, makeString(pnstrdup(s, len))));
}
SiftStatus r3_a_list_append_ptr_try(List *list, void *p, List **out, SiftErrBuf *err) {
	CF_TRY(err, *out = lappend(list, p));
}
SiftStatus r3_a_index_meta_copy_try(Relation index, Oid *heapoid, int *natts, int *ncols, const SiftColDef **cols, TupleDesc *tupdesc, SiftErrBuf *err) {
	CF_TRY(err,
		SiftColIndexMeta m = *sift_col_index_defs(index);
		*heapoid = m.heapoid;
		*natts = m.natts;
		*ncols = m.ncols;
		*cols = m.cols;
		*tupdesc = RelationGetDescr(index);
	);
}
SiftStatus r3_a_col_att_expr_try(Relation index, int attno, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_att_expr(index, attno));
}
uint64 r3_a_inval_counter(void) {
	return SharedInvalidMessageCounter;
}
SiftStatus r3_a_col_index_meta_try(Relation index, SiftColLeafMemo *memo, int *ncols_out, const SiftColDef **cols_out, uint8 stats_out[80], SiftErrBuf *err) {
	CF_TRY(err,
		SiftColIndexMeta *meta = sift_col_index_meta(index, memo);
		*ncols_out = meta->ncols;
		*cols_out = meta->cols;
		memcpy(stats_out, &meta->stats, sizeof(SiftColIndexStats));
	);
}
SiftStatus r3_a_col_scan_note_try(Relation index, SiftColSource *cs, SiftErrBuf *err) {
	CF_TRY(err, sift_col_scan_note(index, cs));
}
SiftStatus r3_a_col_view_export_try(const SiftColSource *cs, void *buf, SiftErrBuf *err) {
	CF_TRY(err, sift_col_view_export(cs, buf));
}
SiftStatus r3_a_col_maint_tick_try(Oid indexoid, int64 dirty_rows, SiftErrBuf *err) {
	CF_TRY(err, sift_col_maint_tick(indexoid, dirty_rows));
}
SiftStatus r3_a_srczone_preds_try(SiftSrcZoneTests *zones, MemoryContext mcxt, const SiftSrcPrune *prune, int nprune, SiftColPred *preds, int *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_srczone_preds(zones, mcxt, NULL, NULL, prune, nprune, preds));
}
SiftStatus r3_a_col_unit_split_try(SiftColSource *cs, const SiftColUnit *unit, SiftErrBuf *err) {
	CF_TRY(err, sift_col_unit_split(cs, unit));
}
SiftStatus r3_a_col_unit_bridge_may_try(const SiftColUnit *unit, const SiftTidBridge *bridge, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_col_unit_bridge_may(unit, bridge));
}
bool sift_srcsel_unit(SiftSrcSel *a, const SiftColUnit *cu, uint32 *nrow) {
	CF_RET(NULL, bool, false, sift_rs_srcsel_unit(a, cu, nrow,&_cf_o, &_sift_eb));
}
void sift_srcsel_read(SiftSrcSel *a, const SiftColUnit *cu, int col, SiftColVec *vec) { CF_CALL(NULL, sift_rs_srcsel_read(a, cu, col, vec, &_sift_eb)); }
void sift_srcsel_live(SiftSrcSel *a, const SiftColUnit *cu, uint64 *bits) { CF_CALL(NULL, sift_rs_srcsel_live(a, cu, bits, &_sift_eb)); }
bool sift_srcsel_vet_needed(const SiftColUnit *cu) {
	CF_RET(NULL, bool, false, sift_rs_srcsel_vet_needed(cu,&_cf_o, &_sift_eb));
}
void sift_srcsel_vet(SiftSrcSel *a, SiftColSource *src, const SiftColUnit *cu, uint64 *bits) { CF_CALL(NULL, sift_rs_srcsel_vet(a, src, cu, bits, &_sift_eb)); }
void sift_srcsel_leaf_buf(MemoryContext cxt, SiftSrcLeafBuf *b, size_t n) { CF_CALL(NULL, sift_rs_srcsel_leaf_buf(cxt, b, n, &_sift_eb)); }
void sift_srcsel_fill(SiftSrcSel *a, const SiftSrcLeaf *l, const SiftColVec *v, const SiftSrcBuf *buf, SiftSrcDict *dict, SiftSrcVec *vec) { CF_CALL(NULL, sift_rs_srcsel_fill(a, l, v, buf, dict, vec, &_sift_eb)); }
uint32 *sift_srcsel_ords(const SiftSrcSel *a, const uint32 *rows, int n) { CF_RET(NULL, uint32 *, NULL, sift_rs_srcsel_ords(a, rows, n,&_cf_o, &_sift_eb)); }
void sift_srcsel_read_lane(SiftSrcSel *a, const SiftColUnit *cu, int col, const SiftSrcLeaf *l, const SiftSrcBuf *buf, SiftSrcDict *dict, SiftSrcVec *vec) { CF_CALL(NULL, sift_rs_srcsel_read_lane(a, cu, col, l, buf, dict, vec, &_sift_eb)); }
bool sift_srcsel_filter_types(SiftSrcSel *a, SiftColSource *cs, const SiftColUnit *cu, int col, Oid typid, bool astext, uint32 types, uint64 *bits) {
	CF_RET(NULL, bool, false, sift_rs_srcsel_filter_types(a, cs, cu, col, typid, astext, types, bits,&_cf_o, &_sift_eb));
}
SiftColSel *sift_colw_sel_copy(const SiftColUnit *unit, const SiftColSel *base) { CF_RET(NULL, SiftColSel *, NULL, sift_rs_colw_sel_copy(unit, base,&_cf_o, &_sift_eb)); }
void sift_col_read_lanes(const SiftColUnit *unit, int col, const SiftColSel *sel, SiftColVec *vecs) { CF_CALL(NULL, sift_rs_col_read_lanes(unit, col, sel, vecs, &_sift_eb)); }
void sift_colw_test(const SiftColDef *def, Oid typid, int op, int nvals, const Datum *vals, const bool *isnull, MemoryContext mcxt, SiftColWTest *t) { CF_CALL(NULL, sift_rs_colw_test(def, typid, op, nvals, vals, isnull, mcxt, t, &_sift_eb)); }
void sift_colw_ovf_rows(const SiftColUnit *unit, int col, const SiftColSel *sel, uint64 *out) { CF_CALL(NULL, sift_rs_colw_ovf_rows(unit, col, sel, out, &_sift_eb)); }
extern SiftStatus sift_rs_f1_unit_agg(const SiftColUnit *unit, int col, const SiftColDef *def, SiftSrcUnitAgg *agg, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_unit_hist(const SiftColUnit *unit, int col, const SiftColDef *def, MemoryContext mcxt, const int *col_of_leaf, const int *leaf_of_col, const SiftSrcRollupNeed *need, SiftSrcDict *hdict, SiftSrcHist *h, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_unit_rollup(const SiftColUnit *unit, int list, MemoryContext mcxt, const int *col_of_leaf, const int *leaf_of_col, const SiftSrcRollupNeed *need, SiftSrcDict *rdict, SiftSrcRollup *r, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_unit_presence(const SiftColUnit *unit, int col, MemoryContext mcxt, SiftSrcPresence *p, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_seg_hist(const SiftColUnit *unit, int col, const int *leaf_of_col, SiftSrcHist *h, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_src_def_leaf(const SiftColDef *cols, int i, TupleDesc desc, SiftSrcLeaf *l, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_layout(Relation index, SiftSrcLayout **out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_stats(Relation index, SiftSrcStats *st, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_scope_stats(Relation index, SiftSrcStats *st, bool *out, SiftErrBuf *err);
extern const SiftSrcLayout *sift_rs_f1_idx_source_layout(const void *impl);
extern void sift_rs_f1_idx_pruned(void *impl, SiftAggGranCounts *out);
extern const void *sift_rs_f1_idx_unit_seg(void *impl, const SiftSrcUnit *unit);
extern SiftStatus sift_rs_f1_idx_begin(void *impl, uint32 sb_lo, uint32 sb_hi, const SiftSrcPrune *prune, int nprune, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_next(void *impl, SiftSrcUnit *unit, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_live(void *impl, const SiftSrcUnit *unit, uint64 *bits, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_vet(void *impl, const SiftSrcUnit *unit, uint64 *bits, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_vet_needed(void *impl, const SiftSrcUnit *unit, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_tids(void *impl, const SiftSrcUnit *unit, const uint32 *rows, int n, ItemPointerData *tids, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_read(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcVec *vec, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_dict_match(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *lut, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_filter_text(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, bool negate, uint64 *bits, bool *left, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_filter_types(void *impl, const SiftSrcUnit *unit, int leaf, uint32 types, uint64 *bits, bool *known, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_unit_rows(void *impl, const SiftSrcUnit *unit, int *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_zone(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcZone *z, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_unit_head(void *impl, const SiftSrcUnit *unit, int leaf, bool desc, uint32 want, SiftCHeadEnt *out_ent, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_unit_agg(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcUnitAgg *agg, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_unit_hist(void *impl, const SiftSrcUnit *unit, int dim, const SiftSrcRollupNeed *need, SiftSrcHist *h, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_unit_rollup(void *impl, const SiftSrcUnit *unit, int list, const SiftSrcRollupNeed *need, SiftSrcRollup *out_r, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_split(void *impl, const SiftSrcUnit *unit, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_unit_except(void *impl, const SiftSrcUnit *unit, int leaf, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_unit_keeps_except(void *impl, const SiftSrcUnit *unit, int leaf, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_unit_presence(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcPresence *p, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_unit_hll(void *impl, const SiftSrcUnit *unit, int leaf, const uint8 **blob, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_unit_bridge(void *impl, const SiftSrcUnit *unit, const SiftTidBridge *bridge, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_seg_count(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *rows, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_seg_elem_count(void *impl, const SiftSrcUnit *unit, const SiftColPred *p, uint64 *rows, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_seg_range_count(void *impl, const SiftSrcUnit *unit, int leaf, const SiftColRange *range, MemoryContext cx, uint64 *rows, Bitmapset **read, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_idx_seg_hist(void *impl, const SiftSrcUnit *unit, int dim, SiftSrcHist *h, bool *out, SiftErrBuf *err);
extern void (*r3_a_dict_full_cb(void))(const void *, SiftSrcDict *);
int sift_f1_unit_rows(SiftColUnit *unit) {
	CF_RET(NULL, int, -1, sift_rs_f1_unit_rows(unit,&_cf_o, &_sift_eb));
}
bool sift_f1_unit_head(const SiftColUnit *unit, int col, bool desc, uint32 want, SiftCHeadEnt *out) {
	CF_RET(NULL, bool, false, sift_rs_f1_unit_head(unit, col, desc, want, out,&_cf_o, &_sift_eb));
}
bool sift_f1_unit_agg(const SiftColUnit *unit, int col, const SiftColDef *def, SiftSrcUnitAgg *agg) {
	CF_RET(NULL, bool, false, sift_rs_f1_unit_agg(unit, col, def, agg,&_cf_o, &_sift_eb));
}
bool sift_f1_unit_hist(const SiftColUnit *unit, int col, const SiftColDef *def, MemoryContext mcxt, const int *col_of_leaf, const int *leaf_of_col, const SiftSrcRollupNeed *need, SiftSrcDict *hdict, SiftSrcHist *h) {
	CF_RET(NULL, bool, false, sift_rs_f1_unit_hist(unit, col, def, mcxt, col_of_leaf, leaf_of_col, need, hdict, h,&_cf_o, &_sift_eb));
}
bool sift_f1_unit_rollup(const SiftColUnit *unit, int list, MemoryContext mcxt, const int *col_of_leaf, const int *leaf_of_col, const SiftSrcRollupNeed *need, SiftSrcDict *rdict, SiftSrcRollup *r) {
	CF_RET(NULL, bool, false, sift_rs_f1_unit_rollup(unit, list, mcxt, col_of_leaf, leaf_of_col, need, rdict, r,&_cf_o, &_sift_eb));
}
bool sift_f1_unit_presence(const SiftColUnit *unit, int col, MemoryContext mcxt, SiftSrcPresence *p) {
	CF_RET(NULL, bool, false, sift_rs_f1_unit_presence(unit, col, mcxt, p,&_cf_o, &_sift_eb));
}
bool sift_f1_seg_hist(const SiftColUnit *unit, int col, const int *leaf_of_col, SiftSrcHist *h) {
	CF_RET(NULL, bool, false, sift_rs_f1_seg_hist(unit, col, leaf_of_col, h,&_cf_o, &_sift_eb));
}
void sift_src_def_leaf(const SiftColDef *cols, int i, TupleDesc desc, SiftSrcLeaf *l) { CF_CALL(NULL, sift_rs_src_def_leaf(cols, i, desc, l, &_sift_eb)); }
SiftSrcLayout *sift_f1_idx_layout(Relation index) { CF_RET(index, SiftSrcLayout *, NULL, sift_rs_f1_idx_layout(index,&_cf_o, &_sift_eb)); }
void sift_f1_idx_stats(Relation index, SiftSrcStats *st) { CF_CALL(index, sift_rs_f1_idx_stats(index, st, &_sift_eb)); }
bool sift_f1_idx_scope_stats(Relation index, SiftSrcStats *st) {
	CF_RET(index, bool, false, sift_rs_f1_idx_scope_stats(index, st,&_cf_o, &_sift_eb));
}
static void *idx_open(Relation heap, Relation index, Snapshot snapshot, MemoryContext mcxt, const void *view) {
	return sift_f1_idx_open_keys(heap, index, snapshot, mcxt, view, NULL);
}
static void idx_view_export(void *impl, void *buf) { CF_CALL(NULL, sift_rs_f1_idx_view_export(impl, buf, &_sift_eb)); }
static void idx_close(void *impl) { CF_CALL(NULL, sift_rs_f1_idx_close(impl, &_sift_eb)); }
static void idx_begin(void *impl, uint32 sb_lo, uint32 sb_hi, const SiftSrcPrune *prune, int nprune) { CF_CALL(NULL, sift_rs_f1_idx_begin(impl, sb_lo, sb_hi, prune, nprune, &_sift_eb)); }
static bool idx_next(void *impl, SiftSrcUnit *unit) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_next(impl, unit,&_cf_o, &_sift_eb));
}
static void idx_zone(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcZone *z) { CF_CALL(NULL, sift_rs_f1_idx_zone(impl, unit, leaf, z, &_sift_eb)); }
static void idx_live(void *impl, const SiftSrcUnit *unit, uint64 *bits) { CF_CALL(NULL, sift_rs_f1_idx_live(impl, unit, bits, &_sift_eb)); }
static bool idx_vet_needed(void *impl, const SiftSrcUnit *unit) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_vet_needed(impl, unit,&_cf_o, &_sift_eb));
}
static void idx_vet(void *impl, const SiftSrcUnit *unit, uint64 *bits) { CF_CALL(NULL, sift_rs_f1_idx_vet(impl, unit, bits, &_sift_eb)); }
static bool idx_filter_types(void *impl, const SiftSrcUnit *unit, int leaf, uint32 types, uint64 *bits, bool *known) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_filter_types(impl, unit, leaf, types, bits, known,&_cf_o, &_sift_eb));
}
static void idx_read(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcVec *vec) { CF_CALL(NULL, sift_rs_f1_idx_read(impl, unit, leaf, vec, &_sift_eb)); }
static bool idx_dict_match(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *lut) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_dict_match(impl, unit, leaf, op, c, lut,&_cf_o, &_sift_eb));
}
static bool idx_filter_text(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, bool negate, uint64 *bits, bool *left) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_filter_text(impl, unit, leaf, op, c, negate, bits, left,&_cf_o, &_sift_eb));
}
static void idx_tids(void *impl, const SiftSrcUnit *unit, const uint32 *rows, int n, ItemPointerData *tids) { CF_CALL(NULL, sift_rs_f1_idx_tids(impl, unit, rows, n, tids, &_sift_eb)); }
static bool idx_unit_head(void *impl, const SiftSrcUnit *unit, int leaf, bool desc, uint32 want, SiftCHeadEnt *out) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_unit_head(impl, unit, leaf, desc, want, out,&_cf_o, &_sift_eb));
}
static int idx_unit_rows(void *impl, const SiftSrcUnit *unit) {
	CF_RET(NULL, int, -1, sift_rs_f1_idx_unit_rows(impl, unit,&_cf_o, &_sift_eb));
}
static bool idx_unit_agg(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcUnitAgg *agg) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_unit_agg(impl, unit, leaf, agg,&_cf_o, &_sift_eb));
}
static bool idx_unit_hist(void *impl, const SiftSrcUnit *unit, int dim, const SiftSrcRollupNeed *need, SiftSrcHist *h) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_unit_hist(impl, unit, dim, need, h,&_cf_o, &_sift_eb));
}
static bool idx_unit_rollup(void *impl, const SiftSrcUnit *unit, int list, const SiftSrcRollupNeed *need, SiftSrcRollup *out) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_unit_rollup(impl, unit, list, need, out,&_cf_o, &_sift_eb));
}
static bool idx_unit_presence(void *impl, const SiftSrcUnit *unit, int leaf, SiftSrcPresence *p) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_unit_presence(impl, unit, leaf, p,&_cf_o, &_sift_eb));
}
static void idx_split(void *impl, const SiftSrcUnit *unit) { CF_CALL(NULL, sift_rs_f1_idx_split(impl, unit, &_sift_eb)); }
static bool idx_unit_except(void *impl, const SiftSrcUnit *unit, int leaf) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_unit_except(impl, unit, leaf,&_cf_o, &_sift_eb));
}
static bool idx_unit_keeps_except(void *impl, const SiftSrcUnit *unit, int leaf) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_unit_keeps_except(impl, unit, leaf,&_cf_o, &_sift_eb));
}
static bool idx_unit_hll(void *impl, const SiftSrcUnit *unit, int leaf, const uint8 **blob) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_unit_hll(impl, unit, leaf, blob,&_cf_o, &_sift_eb));
}
static bool idx_unit_bridge(void *impl, const SiftSrcUnit *unit, const SiftTidBridge *bridge) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_unit_bridge(impl, unit, bridge,&_cf_o, &_sift_eb));
}
static bool idx_seg_count(void *impl, const SiftSrcUnit *unit, int leaf, SiftColOp op, const SiftColValue *c, uint64 *rows) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_seg_count(impl, unit, leaf, op, c, rows,&_cf_o, &_sift_eb));
}
static bool idx_seg_elem_count(void *impl, const SiftSrcUnit *unit, const SiftColPred *p, uint64 *rows) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_seg_elem_count(impl, unit, p, rows,&_cf_o, &_sift_eb));
}
static bool idx_seg_range_count(void *impl, const SiftSrcUnit *unit, int leaf, const SiftColRange *range, MemoryContext cx, uint64 *rows, Bitmapset **read) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_seg_range_count(impl, unit, leaf, range, cx, rows, read,&_cf_o, &_sift_eb));
}
static bool idx_seg_hist(void *impl, const SiftSrcUnit *unit, int dim, SiftSrcHist *h) {
	CF_RET(NULL, bool, false, sift_rs_f1_idx_seg_hist(impl, unit, dim, h,&_cf_o, &_sift_eb));
}
const SiftF1ReaderOps sift_f1_idx_reader = {
	.layout = sift_f1_idx_layout, .stats = sift_f1_idx_stats, .preagg = sift_f1_idx_preagg, .key_leaf = sift_f1_idx_key_leaf, .open = idx_open, .view_size = sift_rs_f1_idx_view_size, .view_export = idx_view_export, .close = idx_close, .pruned = sift_rs_f1_idx_pruned, .source_layout = sift_rs_f1_idx_source_layout, .nsb = sift_rs_f1_idx_nsb, .select = sift_rs_f1_idx_select, .begin = idx_begin, .elems = sift_rs_f1_idx_elems, .next = idx_next, .zone = idx_zone, .live = idx_live, .vet_needed = idx_vet_needed, .vet = idx_vet, .filter_types = idx_filter_types, .read = idx_read, .dict_match = idx_dict_match, .filter_text = idx_filter_text, .tids = idx_tids, .unit_head = idx_unit_head, .unit_rows = idx_unit_rows, .unit_agg = idx_unit_agg, .unit_hist = idx_unit_hist, .unit_rollup = idx_unit_rollup, .unit_presence = idx_unit_presence, .unit_seg = sift_rs_f1_idx_unit_seg, .seg_count = idx_seg_count, .seg_elem_count = idx_seg_elem_count, .seg_range_count = idx_seg_range_count, .super = sift_rs_f1_idx_super, .split = idx_split, .unit_except = idx_unit_except, .unit_keeps_except = idx_unit_keeps_except, .seg_hist = idx_seg_hist, .unit_hll = idx_unit_hll, .unit_bridge = idx_unit_bridge};
void *sift_f1_idx_open_keys(Relation heap, Relation index, Snapshot snapshot, MemoryContext mcxt, const void *view, const SiftKeyRange *keys) {
	CF_RET(index, void *, NULL, sift_rs_f1_idx_open_keys(heap, index, snapshot, mcxt, view, keys,&_cf_o, &_sift_eb));
}
extern SiftStatus sift_rs_unit_pages_allvisible(ColUnit *cu, bool *out, SiftErrBuf *err);
bool scan_view_load(SiftColSource *s, Relation h, const void *v, const SiftKeyRange *k) {
	CF_RET(NULL, bool, false, sift_rs_scan_view_load(s, h, v, k,&_cf_o, &_sift_eb));
}
void col_dv_open(SiftColSource *s) { SIFT_RS_CALL(NULL, sift_rs_col_dv_open(s, &_sift_eb)); }
ItemPointerData *sift_col_wbuf_lookup(SiftColSource *s, const SiftColPred *p, MemoryContext mcxt, uint32 *n) { CF_RET(NULL, ItemPointerData *, NULL, sift_rs_col_wbuf_lookup(s, p, mcxt, n,&_cf_o, &_sift_eb)); }
void sift_scope_columns(Relation i, const char *kn, int *k, int *a) { SIFT_RS_CALL(NULL, sift_rs_scope_columns(i, kn, k, a, &_sift_eb)); }
int64 *sift_scope_groups(Relation h, Relation i, int o, SiftKeyMap *km, Snapshot sn, const int64 *k, uint32 nk, uint32 *n) { CF_RET(NULL, int64 *, NULL, sift_rs_scope_groups(h, i, o, km, sn, k, nk, n,&_cf_o, &_sift_eb)); }
int64 *sift_scope_members(Relation h, Relation i, const char *kn, SiftKeyMap *km, Snapshot sn, const int64 *k, int nk, uint32 *n) { CF_RET(NULL, int64 *, NULL, sift_rs_scope_members(h, i, kn, km, sn, k, nk, n,&_cf_o, &_sift_eb)); }
SiftScopePair *sift_scope_key_pairs(Relation h, Relation i, const char *kn, SiftKeyMap *km, Snapshot sn, const int64 *k, int nk, uint32 *n) { CF_RET(NULL, SiftScopePair *, NULL, sift_rs_scope_key_pairs(h, i, kn, km, sn, k, nk, n,&_cf_o, &_sift_eb)); }
void segments_pin(SiftColSource *s, uint32 f) { SIFT_RS_CALL(NULL, sift_rs_segments_pin(s, f, &_sift_eb)); }
void col_hf_open(SiftColSource *s) { SIFT_RS_CALL(NULL, sift_rs_col_hf_open(s, &_sift_eb)); }
bool unit_pages_allvisible(ColUnit *cu) {
	CF_RET(NULL, bool, false, sift_rs_unit_pages_allvisible(cu,&_cf_o, &_sift_eb));
}
bool sift_col_unit_exact(const SiftColUnit *u) {
	CF_RET(NULL, bool, false, sift_rs_col_unit_allvisible(u, &_cf_o, &_sift_eb));
}
void sift_col_read(const SiftColUnit *u, int c, const SiftColSel *s, SiftColVec *v) { SIFT_RS_CALL(NULL, sift_rs_col_read(u, c, s, v, &_sift_eb)); }
bool sift_col_unit_dict_match(const SiftColUnit *u, int c, SiftColOp op, const SiftColValue *v, uint64 *lut) {
	CF_RET(NULL, bool, false, sift_rs_col_unit_dict_match(u, c, op, v, lut,&_cf_o, &_sift_eb));
}
bool sift_col_unit_filter_inline_text(const SiftColUnit *u, int c, SiftColOp op, const SiftColValue *v, bool neg, uint64 *bits) {
	CF_RET(NULL, bool, false, sift_rs_col_unit_filter_inline_text(u, c, op, v, neg, bits,&_cf_o, &_sift_eb));
}
void sift_col_read_text(const SiftColUnit *u, int c, const SiftColSel *s, SiftColVec *v) { SIFT_RS_CALL(NULL, sift_rs_col_read_text(u, c, s, v, &_sift_eb)); }
bool sift_col_leaf_windowed(const SiftColUnit *u, int c) {
	CF_RET(NULL, bool, false, sift_rs_col_leaf_windowed(u, c,&_cf_o, &_sift_eb));
}
void sift_col_read_rows(const SiftColUnit *u, int c, uint32 lo, uint32 m, SiftColVec *v, MemoryContext cx) { SIFT_RS_CALL(NULL, sift_rs_col_read_rows(u, c, lo, m, v, cx, &_sift_eb)); }
uint32 sift_col_lane_n(const SiftColUnit *u, int c) {
	CF_RET(NULL, uint32, 0, sift_rs_col_lane_n(u, c,&_cf_o, &_sift_eb));
}
void sift_col_row_tids(const SiftColUnit *u, const uint32 *o, uint32 n, ItemPointerData *t) { SIFT_RS_CALL(NULL, sift_rs_col_row_tids(u, o, n, t, &_sift_eb)); }
void sift_col_tids(const SiftColUnit *u, const SiftColSel *s, ItemPointerData *t) { SIFT_RS_CALL(NULL, sift_rs_col_tids(u, s, t, &_sift_eb)); }
SiftColUnitIndex *sift_col_unit_index(const SiftColUnit *u) { CF_RET(NULL, SiftColUnitIndex *, NULL, sift_rs_col_unit_index(u,&_cf_o, &_sift_eb)); }
uint32 sift_col_unit_index_find(const SiftColUnitIndex *ix, uint32 sb, SiftKey k) {
	CF_RET(NULL, uint32, PG_UINT32_MAX, sift_rs_col_unit_index_find(ix, sb, k,&_cf_o, &_sift_eb));
}
bool sift_col_filter(const SiftColUnit *u, const SiftColPred *p, int n, SiftColSel *s) {
	CF_RET(NULL, bool, false, sift_rs_col_filter(u, p, n, s,&_cf_o, &_sift_eb));
}
bool sift_col_filter_points(const SiftColUnit *u, const SiftColPred *p, int n, SiftColSel *s, bool *used) {
	CF_RET(NULL, bool, false, sift_rs_col_filter_points(u, p, n, s, used,&_cf_o, &_sift_eb));
}
bool sift_col_filter_group(const SiftColUnit *u, const SiftColGroupPred *gp, SiftColSel *s) {
	CF_RET(NULL, bool, false, sift_rs_col_filter_group(u, gp, s,&_cf_o, &_sift_eb));
}
bool sift_col_vet(const SiftColUnit *u, SiftColSel *s) {
	CF_RET(NULL, bool, false, sift_rs_col_vet(u, s,&_cf_o, &_sift_eb));
}
void sift_col_check_access(Relation h, uint32 f) { SIFT_RS_CALL(NULL, sift_rs_col_check_access(h, f, &_sift_eb)); }
SiftColSource *sift_col_open_table(Relation rel, const SiftColSchema *sc, SiftDirSnapshot *d, const SiftColSchema *const *l, const SiftColVisibility *v, uint32 hs, MemoryContext mc) { CF_RET(NULL, SiftColSource *, NULL, sift_rs_col_open_table(rel, sc, d, l, v, hs, mc,&_cf_o, &_sift_eb)); }
SiftColSource *sift_col_open(Relation h, Relation i, Snapshot sn, MemoryContext mc, uint32 f, const void *v, const SiftKeyRange *k) { CF_RET(NULL, SiftColSource *, NULL, sift_rs_col_open(h, i, sn, mc, f, v, k,&_cf_o, &_sift_eb)); }
void sift_col_close(SiftColSource *s) { SIFT_RS_CALL(NULL, sift_rs_col_close(s, &_sift_eb)); }
bool sift_col_current(SiftColSource *s) {
	CF_RET(NULL, bool, false, sift_rs_col_current(s,&_cf_o, &_sift_eb));
}
bool sift_col_rescan(SiftColSource *s) {
	CF_RET(NULL, bool, false, sift_rs_col_rescan(s,&_cf_o, &_sift_eb));
}
void sift_col_add_batches(SiftColSource *s, SiftColBatch *const *b, int n) { SIFT_RS_CALL(NULL, sift_rs_col_add_batches(s, b, n, &_sift_eb)); }
void sift_col_begin_zones(SiftColSource *s, const SiftColPred *p, int np, const SiftColPrune *z, int nz, uint32 lo, uint32 hi) { SIFT_RS_CALL(NULL, sift_rs_col_begin_zones(s, p, np, z, nz, lo, hi, &_sift_eb)); }
void sift_col_begin(SiftColSource *s, const SiftColPred *p, int np, uint32 lo, uint32 hi) { sift_col_begin_zones(s, p, np, NULL, 0, lo, hi); }
bool sift_col_next(SiftColSource *s, SiftColUnit *u) {
	CF_RET(NULL, bool, false, sift_rs_col_next(s, u,&_cf_o, &_sift_eb));
}
void sift_col_sel_all(const SiftColUnit *u, SiftColSel *sel) { SIFT_RS_CALL(NULL, sift_rs_col_sel_all(u, sel, &_sift_eb)); }
SiftStatus
r3_c_cunit_find_rows_try(const SiftCUnitView *v, uint32 sb, const uint64 *tids, uint32 n, uint32 *rows, uint32 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_cunit_find_rows(v, sb, tids, n, rows));
}
SiftStatus
r3_c_invariant_fail_try(const char *msg, SiftErrBuf *err) {
	CF_TRY(err, SIFT_INVARIANT(false, "%s", msg));
}
SiftStatus
r3_c_dir_copy_try(const void *dir, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_dir_copy((const SiftDirSnapshot *) dir));
}
SiftStatus
r3_c_dir_read_try(void *index, bool scope, const SiftKeyRange *keys, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = keys == NULL ? sift_col_dir_read((Relation) index, scope) : sift_col_dir_read_range((Relation) index, scope, keys));
}
SiftStatus
r3_c_dir_read_segs_try(void *index, void **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_dir_read_segs((Relation) index));
}
SiftStatus
r3_c_dir_pin_try(void *index, int *out, SiftErrBuf *err) {
	CF_TRY(err, *out = (int) sift_dir_pin((Relation) index));
}
SiftStatus
r3_c_tomb_deleted_offsets_try(void *index, void *log, void *snap, uint32 blk, int max, uint64 *gone, void *memo, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_tomb_deleted_offsets((Relation) index, (SiftTombLog *) log, (Snapshot) snap, blk, max, gone, (SiftTombMemo *) memo));
}
SiftStatus
r3_c_cseg_dirty_try(void *seg, uint32 u, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_cseg_dirty((SiftColSegment *) seg, u));
}
extern SiftStatus sift_rs_f1_source_range(SiftAggSource *base, const SiftF1Range *range, const SiftF1UnitSink *cube, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_member_value_leaf(const SiftSrcLayout *lay, int att, const List *path, int *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_member_doc(const SiftF1Member *m, Datum doc, MemoryContext cx, void *data, uint32 n, uint64 *raises, bool *has_raises, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_member_raise(const SiftF1Member *m, Datum doc, MemoryContext cx, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_strview(MemoryContext cx, SiftStrView *sv, const SiftSrcDict *dict, uint32 code, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_par_begin(const struct SiftAggSpec *spec, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals, Snapshot snap, struct SiftAggScanStats *stats, struct SiftAggStarRun *star, const void *emit, void *emit_arg, void **out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_par_plan(Relation heap, Relation index, Snapshot snap, MemoryContext cx, SiftParPlan *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_par_plan_cb(struct SiftAggScan *scan, SiftParPlan *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_par_morsel_begin(struct SiftAggScan *scan, const uint64 *view, uint32 nview, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_par_morsel(struct SiftAggScan *scan, struct SiftAggGroup *into, uint32 first, uint32 n, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_par_zones(struct SiftAggScan *scan, const SiftParPlan *plan, AttrNumber attno, SiftUnitZone *out, bool *ok_out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_par_unmatched(struct SiftAggScan *scan, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_par_end(struct SiftAggScan *scan, SiftErrBuf *err);
extern bool sift_rs_f1_zone_quals_keys(const struct SiftStoreQuals *q, ScanKey *keys, int *nkeys);
extern void sift_rs_f1_zone_bind_quals(Relation heap, struct SiftStoreQuals *q, ExprContext *econtext);
extern SiftStatus sift_rs_f1_zone_compile_quals(Relation heap, List *indexqual, List *jsonqual, MemoryContext cx, struct SiftStoreQuals **out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_key_scan(Relation index, ScanKey keys, int nkeys, const struct SiftAggSpec *spec, SiftF1Scan *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_star_prunes(Relation index, const SiftAggStarRun *star, SiftF1Scan *scan, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_zone_scan_table(const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation rel, const struct SiftStoreQuals *quals, Snapshot snap, int nskip, struct SiftAggScanStats *stats, struct SiftAggStarRun *star, const void *next_chunk, void *chunk_arg, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_zone_scan_run(const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation index, ScanKey keys, int nkeys, Snapshot snap, int nskip, const struct SiftScopeRouter *router, struct SiftAggScanStats *stats, struct SiftAggStarRun *star, const void *next_chunk, void *chunk_arg, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_zone_scan_arms(struct SiftAggFuseCohort *cohort, const struct SiftAggScanArm *arms, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_att_typid(const SiftSrcLayout *lay, int att, Oid *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_src_fetch(SiftAggSource *base, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_open_reader(SiftF1Src *s, const SiftF1Range *range, void **out, SiftErrBuf *err);
extern SiftStatus sift_rs_f1_source_open(MemoryContext parent, Snapshot snap, const SiftAggInput *in, const SiftAggVexpr *quals, const SiftF1Scan *scan, SiftAggSource **out, SiftErrBuf *err);
SiftStatus r3_a_f1_owns_rel_try(Oid relid, bool is_table, bool *out, SiftErrBuf *err) {
	CF_TRY(err,
		char rk = get_rel_relkind(relid);
		*out = is_table ? ((rk == RELKIND_RELATION || rk == RELKIND_MATVIEW) && sift_f1_tbl_owns(relid)) : (OidIsValid(sift_col_am_oid()) && get_rel_relam(relid) == sift_col_am_oid() && sift_col_index_oid_engine(relid) == SIFT_FORMAT_MAJOR && !sift_col_index_stale(relid));
	);
}
SiftStatus r3_a_f1_rel_open_try(Oid relid, bool is_table, SiftF1Rel *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_f1_rel_open(relid, is_table));
}
SiftStatus r3_a_f1_rel_close_try(const SiftF1Rel *r, SiftErrBuf *err) {
	CF_TRY(err, sift_f1_rel_close(r));
}
SiftStatus r3_a_table_relation_size_try(Relation heap, uint64 *out, SiftErrBuf *err) {
	CF_TRY(err, *out = (uint64) table_relation_size(heap, MAIN_FORKNUM));
}
SiftStatus r3_a_f1_found_leaf_try(Relation rel, const SiftSrcLayout *lay, int attno, const SiftSrcLeaf **out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_f1_found_leaf(rel, lay, attno));
}
SiftStatus r3_a_cube_offer_try(const SiftF1UnitSink *cube, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = cube->offer(cube->arg, rd, src, unit));
}
SiftStatus r3_a_src_bridge_unit_try(SiftF1Src *s, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_f1_src_bridge_unit(s));
}
SiftStatus r3_a_src_filter_key_try(SiftF1Src *s, const SiftF1TypeTest *t, uint64 *bits, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_f1_src_filter_key(s, t, bits));
}
SiftStatus r3_a_src_filter_types_try(SiftF1Src *s, const SiftSrcLeaf *l, uint32 types, uint64 *bits, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_f1_src_filter_types(s, l, types, bits));
}
SiftStatus r3_a_src_text_pass_try(SiftF1Src *s, bool *out, SiftErrBuf *err) {
	CF_TRY(err, *out = sift_f1_src_text_pass(s));
}
SiftStatus r3_a_src_read_types_try(SiftF1Src *s, int i, SiftErrBuf *err) {
	CF_TRY(err, sift_f1_src_read_types(s, i));
}
SiftStatus r3_a_src_read_presence_try(SiftF1Src *s, int i, SiftErrBuf *err) {
	CF_TRY(err, sift_f1_src_read_presence(s, i));
}
SiftStatus r3_a_src_put_num_match_try(SiftF1Src *s, int i, uint32 r, int n, SiftErrBuf *err) {
	CF_TRY(err, sift_f1_src_put_num_match(s, i, r, n));
}
SiftStatus r3_a_src_put_f8_int_try(SiftF1Src *s, int i, int n, double f, SiftErrBuf *err) {
	CF_TRY(err, sift_f1_src_put_f8_int(s, i, n, f));
}
SiftStatus r3_a_numeric_datum_try(int scale, int64 val, bool is_nan, Datum *out, SiftErrBuf *err) {
	CF_TRY(err, *out = is_nan ? sift_col_nan_numeric() : sift_col_key_numeric(scale, val));
}
SiftStatus r3_a_cstring_to_text_datum_try(const char *p, uint32 len, Datum *out, SiftErrBuf *err) {
	CF_TRY(err, *out = PointerGetDatum(cstring_to_text_with_len(p, len)));
}
Datum r3_a_f4_datum(double f) {
	return sift_f4_datum(f);
}
Datum r3_a_f8_datum(double f) {
	return Float8GetDatum(f);
}
void r3_a_agg_in_vec_fill(SiftF1Src *s, int i, uint16 n) {
	s->vec[i] = sift_agg_in_vec(&s->in.col[i], s->data[i], s->valid[i], s->has_nan[i] ? s->nan[i] : NULL, n, s->typlen[i], s->typbyval[i]);
}
SiftStatus r3_a_src_fill_docs_try(SiftF1Src *s, const SiftAggBatch *out, SiftErrBuf *err) {
	CF_TRY(err, sift_f1_src_fill_docs(s, out));
}
SiftStatus r3_a_vexpr_filter_try(SiftF1Src *s, SiftAggBatch *out, int *kept, SiftErrBuf *err) {
	CF_TRY(err,
		sift_agg_vexpr_cover(s->quals, &s->in, out);
		*kept = sift_agg_vexpr_filter(s->vctx, s->quals, out, s->mask);
	);
}
SiftStatus r3_a_src_tid_narrow_try(SiftF1Src *s, SiftAggBatch *out, bool *ok, SiftErrBuf *err) {
	CF_TRY(err, *ok = sift_f1_src_tid_narrow(s, out));
}
SiftStatus r3_a_src_fetch_row_try(SiftF1Src *s, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull, bool *ok, SiftErrBuf *err) {
	CF_TRY(err,
		if (!sift_f1_src_fetch_row(s, tag)) {
			*ok = false;
		} else {
			for (int i = 0; i < n; i++)
				values[i] = slot_getattr(s->fslot, attnos[i], &isnull[i]);
			*ok = true;
		}
	);
}
SiftStatus r3_a_f1_close_pg_try(SiftF1Src *s, SiftErrBuf *err) {
	CF_TRY(err,
		if (s->index_fetch != NULL)
			table_index_fetch_end(s->index_fetch);
		if (s->doc_estate != NULL)
			FreeExecutorState(s->doc_estate);
		ExecDropSingleTupleTableSlot(s->fslot);
		sift_f1_rel_close(&s->rels);
		MemoryContextDelete(s->cx);
	);
}
SiftStatus r3_a_src_open_pre_try(SiftF1Src *s, const struct SiftTidBridge *bridge, SiftErrBuf *err) {
	CF_TRY(err, sift_f1_src_bridge_begin(s, bridge));
}
SiftStatus r3_a_src_open_mid_try(SiftF1Src *s, const SiftAggVexpr *quals, SiftErrBuf *err) {
	CF_TRY(err, if (quals != NULL) s->quals = sift_agg_vexpr_dup(s->cx, quals));
}
SiftStatus r3_a_src_open_post_try(SiftF1Src *s, const SiftF1Scan *scan, SiftErrBuf *err) {
	CF_TRY(err,
		s->fslot = table_slot_create(s->rels.heap, NULL);
		if (!s->in.is_table)
			s->index_fetch = sift_table_index_fetch_begin(s->rels.heap);
		s->vctx = sift_vexpr_ctx_new(s->cx);
		if (scan->keep == NULL && s->tid_range)
			s->rd->select(s->src, sift_f1_src_tid_pages(s));
		sift_f1_src_bind_tests(s, scan);
	);
}
void r3_a_f1_open_estate(const EState *estate, MemoryContext *cx_out, Snapshot *snap_out) {
	*cx_out = estate->es_query_cxt;
	*snap_out = estate->es_snapshot;
}
void sift_f1_source_range(SiftAggSource *base, const SiftF1Range *range, const SiftF1UnitSink *cube) { CF_CALL(NULL, sift_rs_f1_source_range(base, range, cube, &_sift_eb)); }
int sift_f1_member_value_leaf(const SiftSrcLayout *lay, int att, const List *path) {
	CF_RET(NULL, int, -1, sift_rs_f1_member_value_leaf(lay, att, path,&_cf_o, &_sift_eb));
}
bool sift_f1_member_doc(const SiftF1Member *m, Datum doc, MemoryContext cx, void *data, uint32 n, uint64 *raises, bool *has_raises) {
	CF_RET(NULL, bool, false, sift_rs_f1_member_doc(m, doc, cx, data, n, raises, has_raises,&_cf_o, &_sift_eb));
}
void sift_f1_member_raise(const SiftF1Member *m, Datum doc, MemoryContext cx) { CF_CALL(NULL, sift_rs_f1_member_raise(m, doc, cx, &_sift_eb)); }
void sift_f1_par_plan(Relation heap, Relation index, Snapshot snap, MemoryContext cx, SiftParPlan *out) { CF_CALL(index, sift_rs_f1_par_plan(heap, index, snap, cx, out, &_sift_eb)); }
SiftF1Scan sift_f1_key_scan(Relation index, ScanKey keys, int nkeys, const struct SiftAggSpec *spec) {
	SiftF1Scan r;
	SIFT_RS_CALL(index, sift_rs_f1_key_scan(index, keys, nkeys, spec, &r, &_sift_eb));
	return r;
}
void sift_f1_star_prunes(Relation index, const SiftAggStarRun *star, SiftF1Scan *scan) { CF_CALL(index, sift_rs_f1_star_prunes(index, star, scan, &_sift_eb)); }
Oid sift_f1_att_typid(const SiftSrcLayout *lay, int att) {
	CF_RET(NULL, Oid, InvalidOid, sift_rs_f1_att_typid(lay, att,&_cf_o, &_sift_eb));
}
bool sift_f1_src_fetch(SiftAggSource *base, uint64 tag, const AttrNumber *attnos, int n, Datum *values, bool *isnull) {
	CF_RET(NULL, bool, false, sift_rs_f1_src_fetch(base, tag, attnos, n, values, isnull,&_cf_o, &_sift_eb));
}
void *sift_f1_open_reader(SiftF1Src *s, const SiftF1Range *range) { CF_RET(NULL, void *, NULL, sift_rs_f1_open_reader(s, range,&_cf_o, &_sift_eb)); }
SiftAggSource *sift_f1_source_open(MemoryContext parent, Snapshot snap, const SiftAggInput *in, const SiftAggVexpr *quals, const SiftF1Scan *scan) {
	SiftAggSource *r = NULL;
	SiftErrCtx ctx;
	sift_errctx_push(&ctx, in->indexoid);
	SIFT_RS_CALL(NULL, sift_rs_f1_source_open(parent, snap, in, quals, scan, &r, &_sift_eb));
	sift_errctx_pop(&ctx);
	return r;
}
static struct SiftAggScan *par_begin_tramp(const struct SiftAggSpec *spec, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals, Snapshot snap, struct SiftAggScanStats *stats, struct SiftAggStarRun *star, struct SiftAggRows *rows, void (*emit)(void *, const SiftBatchSel *, SiftVec *const *, SiftVec *const *), void *emit_arg) { CF_RET(index, void *, NULL, sift_rs_f1_par_begin(spec, heap, index, keys, nkeys, quals, snap, stats, star, (const void *) emit, emit_arg,&_cf_o, &_sift_eb)); }
static void par_plan_tramp(struct SiftAggScan *scan, const struct SiftScopeRouter *router, SiftParPlan *out) { CF_CALL(NULL, sift_rs_f1_par_plan_cb(scan, out, &_sift_eb)); }
static void par_morsel_begin_tramp(struct SiftAggScan *scan, const uint64 *view, uint32 nview) { CF_CALL(NULL, sift_rs_f1_par_morsel_begin(scan, view, nview, &_sift_eb)); }
static void par_morsel_tramp(struct SiftAggScan *scan, struct SiftAggGroup *into, const SiftParPartHdr *ref, uint32 first, uint32 n) { CF_CALL(NULL, sift_rs_f1_par_morsel(scan, into, first, n, &_sift_eb)); }
static void par_unmatched_tramp(struct SiftAggScan *scan) { CF_CALL(NULL, sift_rs_f1_par_unmatched(scan, &_sift_eb)); }
static void par_end_tramp(struct SiftAggScan *scan) { CF_CALL(NULL, sift_rs_f1_par_end(scan, &_sift_eb)); }
static bool par_zones_tramp(struct SiftAggScan *scan, const SiftParPlan *plan, AttrNumber attno, SiftUnitZone *out) {
	CF_RET(NULL, bool, false, sift_rs_f1_par_zones(scan, plan, attno, out,&_cf_o, &_sift_eb));
}
static struct SiftStoreQuals *zone_compile_tramp(Relation heap, List *indexqual, List *jsonqual, MemoryContext cx) { CF_RET(heap, struct SiftStoreQuals *, NULL, sift_rs_f1_zone_compile_quals(heap, indexqual, jsonqual, cx,&_cf_o, &_sift_eb)); }
static void zone_scan_table_tramp(const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation rel, const struct SiftStoreQuals *quals, Snapshot snap, const uint64 *skip, int nskip, struct SiftAggScanStats *stats, struct SiftAggStarRun *star, bool (*next_chunk)(void *, const struct SiftTidBridge **), void *chunk_arg) { CF_CALL(rel, sift_rs_f1_zone_scan_table(spec, g, rel, quals, snap, nskip, stats, star, (const void *) next_chunk, chunk_arg, &_sift_eb)); }
static void zone_scan_run_tramp(const struct SiftAggSpec *spec, struct SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const uint64 *skip, int nskip, const struct SiftScopeRouter *router, struct SiftAggScanStats *stats, struct SiftAggStarRun *star, bool (*next_chunk)(void *, const struct SiftTidBridge **), void *chunk_arg) { CF_CALL(index, sift_rs_f1_zone_scan_run(spec, g, index, keys, nkeys, snap, nskip, router, stats, star, (const void *) next_chunk, chunk_arg, &_sift_eb)); }
static void zone_scan_arms_tramp(struct SiftAggFuseCohort *cohort, const struct SiftAggScanArm *arms, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap) { CF_CALL(index, sift_rs_f1_zone_scan_arms(cohort, arms, heap, index, keys, nkeys, snap, &_sift_eb)); }
const SiftStoreParOps sift_f1_par_ops = {.begin = par_begin_tramp, .plan = par_plan_tramp, .morsel_begin = par_morsel_begin_tramp, .morsel = par_morsel_tramp, .unmatched = par_unmatched_tramp, .end = par_end_tramp, .zones = par_zones_tramp};
const SiftZoneOps sift_f1_zone_ops = {.batch_cols = SIFT_VEXPR_MAX_REGS, .in_keys_max = SIFT_CPOINT_MAX_KEYS, .table_star = true, .table_text = true, .compile_quals = zone_compile_tramp, .bind_quals = sift_rs_f1_zone_bind_quals, .quals_keys = sift_rs_f1_zone_quals_keys, .scan_table = zone_scan_table_tramp, .scan_run = zone_scan_run_tramp, .scan_arms = zone_scan_arms_tramp};
