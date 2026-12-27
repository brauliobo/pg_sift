#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "access/reloptions.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_statistic.h"
#include "executor/spi.h"
#include "utils/tuplesort.h"
#include "utils/varlena.h"
#include "col/am/ffi.h"
#include "col/f1/ffi.h"
#include "col/f1/order/bound.h"
#include "col/f1/seg/int.h"
#include "core/cachebudget.h"
#include "core/hash.h"
#include "core/maint/maint.h"
#include "core/spill_gate.h"

SiftStatus
sift_pg_f1_segment_error(void *ptr, int64 fmt, SiftErrBuf *err)
{
	CF_TRY(err,
		   ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						   errmsg("index \"%s\" has a segment of column format 1.%d, this build reads 1.%d to 1.%d",
								  RelationGetRelationName((Relation) ptr), (int) fmt, SIFT_COL_FORMAT_MIN_READ,
								  SIFT_COL_FORMAT_MAX_READ),
						   errhint((int) fmt > SIFT_COL_FORMAT_MAX_READ
									   ? "Use a newer pg_sift, or REINDEX."
									   : "REINDEX; segments of a pre-release column format are not read."))));
}
SiftStatus sift_pg_f1_dir_copy(void *dir, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_dir_copy(dir)); }
SiftStatus sift_pg_f1_call_tid_cb(void *fn_ptr, void *arg, uint64 tid, SiftErrBuf *err) { CF_TRY(err, ((void (*)(void *, SiftKey)) fn_ptr)(arg, tid)); }
SiftStatus sift_pg_f1_call_freeze_cb(void *fn_ptr, void *arg, uint64 xmin, uint64 cmin, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = ((SiftColFreezeFn) fn_ptr)(arg, (uint32) xmin, (uint32) cmin)); }
SiftStatus sift_pg_f1_key_to_tid(uint64 key, void *fn_ptr, void *arg, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, ItemPointerData tid;
	*out_result = (sift_key_to_tid(key, &tid), ((SiftCsegDead) fn_ptr)(&tid, arg)));
}
SiftStatus sift_pg_f1_call_found_cb(void *fn_ptr, uint64 value, void *rows, void *at, uint64 nl, void *arg, SiftErrBuf *err) { CF_TRY(err, ((SiftCsegFoundFn) fn_ptr)((uint32) value, rows, at, (uint32) nl, arg)); }
void sift_pg_f1_attname(void *ptr, int64 attno, void **out_result) { *out_result = (void *) NameStr(TupleDescAttr(RelationGetDescr((Relation) ptr), (int) attno - 1)->attname); }
void sift_pg_f1_attno(void *ptr, void *ptr2, uint64 *out_result) { *out_result = (uint64) (int64) (((const SiftColDef *) ptr)->path[0] != '\0' ? 0 : ((Relation) ptr2)->rd_index->indkey.values[((const SiftColDef *) ptr)->attno - 1]); }
void sift_pg_f1_atttypid(void *ptr, int64 attno, uint64 *out_result) { *out_result = TupleDescAttr(RelationGetDescr((Relation) ptr), (int) attno - 1)->atttypid; }
void sift_pg_f1_index_options(void *ptr, uint64 *out_result, bool *out_flag, bool *out_flag2, bool *out_flag3, bool *out_flag4, int64 *out_num) {
	Relation	idx = ptr;
	*out_flag = sift_col_options_key_order_auto(idx), *out_flag2 = sift_col_options_key_cut_auto(idx);
	*out_flag3 = sift_col_options(idx)->dict_lookup == SIFT_COL_DICT_AUTO;
	*out_result = (*out_flag4 = sift_col_row_key_on(idx), *out_num = sift_col_options(idx)->array_lengths, sift_scope_specs(idx) != NULL);
}
void sift_pg_f1_index_attribute(void *ptr, int64 position, uint64 *out_result, int64 *out_position, int64 *out_num, bool *out_flag, void **out_ptr, uint64 *out_value, int64 *out_num2, int64 *out_num3) {
	*out_ptr = ptr;
	*out_position = position;
	Relation	idx = *out_ptr;
	Form_pg_attribute a = TupleDescAttr(RelationGetDescr(idx), (int) *out_position);
	*out_result =
		(*out_position = idx->rd_index->indkey.values[*out_position], *out_num = a->attlen, *out_flag = a->attbyval,
		 *out_ptr = (void *) NameStr(a->attname), *out_value = idx->rd_index->indrelid,
		 *out_num2 = idx->rd_index->indnatts, *out_num3 = IndexRelationGetNumberOfKeyAttributes(idx), a->atttypid);
}
void
sift_pg_f1_scope_time_leaf(void *ptr, int64 scope, uint64 *out_result, int64 *out_num)
{
	*out_result = (*out_num = ((const SiftColRel *) ptr)->scope_leaf[scope],
				   (uint64) (int64) sift_scope_time_leaf(((const SiftColRel *) ptr)->schema->cols,
														 ((const SiftColRel *) ptr)->schema->ncols));
}
void sift_pg_f1_xmin(void *snap, uint64 *out_result) { *out_result = ((Snapshot) snap)->xmin; }
void
sift_pg_f1_meta_floor_get(void *ptr, void *meta, int64 scope, void **out_result)
{
	*out_result = (void *) memcpy(ptr, &((const SiftMetaPageData *) meta)->scope_floor[scope * SIFT_SCOPE_JOURNALS],
								  SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp));
}
void sift_pg_f1_meta_floor_set(void *meta, int64 scope, void *stamp) {
	SiftMetaPageData *m = meta;
	if (memcmp(&m->scope_floor[scope * SIFT_SCOPE_JOURNALS], stamp, SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp)) != 0)
	m->scope_paid[scope] = 0;
	memcpy(&m->scope_floor[scope * SIFT_SCOPE_JOURNALS], stamp, SIFT_SCOPE_JOURNALS * sizeof(SiftConnStamp));
}
void sift_pg_f1_zone_range(void *mn, void *mx, uint64 value, int64 lo, int64 hi, void *ptr) {
	sift_colk->zone_range(mn, mx, (uint32) value, lo, hi, ptr);
}
void sift_pg_f1_zone_notnull(void *nnull, void *nvals, uint64 value, void *keep) {
	sift_colk->zone_notnull(nnull, nvals, (uint32) value, keep);
}
void sift_pg_f1_zone_set(void *set, uint64 value, void *fold, void *keep) {
	sift_colk->zone_set(set, (uint32) value, fold, keep);
}
void sift_pg_f1_rd_locator(void *seg, uint64 *out_result, uint64 *out_value) { *out_result = (*out_value = ((const SiftColSegment *) seg)->index->rd_locator.relNumber, ((const SiftColSegment *) seg)->index->rd_locator.dbOid); }
void sift_pg_f1_unit(void *ptr, uint64 value, void **out_result) {
	const SiftColSegment *seg = ptr;
	const SiftColDvUnit *dv = seg->dv ? seg->dv->unit(seg->dv, seg, (uint32) value) : NULL;
	*out_result = (void *) (dv ? dv->bits : NULL);
}
void sift_pg_f1_pg_prng_seed(void *state, uint64 seed) { pg_prng_seed((pg_prng_state *) state, seed); }
void sift_pg_f1_pg_prng_uint64_range(void *state, uint64 lo, uint64 hi, uint64 *out_result) { *out_result = pg_prng_uint64_range((pg_prng_state *) state, lo, hi); }
