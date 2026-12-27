/* check-memory: allow-allocs generic PG host leaf primitives follow caller MemoryContext */
#include "table/f2/ffi.h"
#include "postgres/pg_storage.h"
#include "access/genam.h"
#include "access/table.h"
#include "nodes/extensible.h"
#include "pgstat.h"
#include "storage/lmgr.h"
#include "utils/hsearch.h"
#include "agg/ext.h"
#include "agg/engine.h"
#include "agg/accumulator.h"
#include "agg/par/ffi.h"
#include "agg/expr/pg.h"
#include "agg/star/ffi.h"
#include "agg/two/ffi.h"
#include "agg/ffi.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/journal.h"
#include "col/f2/meta.h"
#include "col/granule/filter.h"
#include "col/f2/scan/int.h"
#include "col/f2/f2.h"
#include "col/f2/ffi.h"
#include "col/f2/part/ffi.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/tier/ffi.h"
#include "col/granule/granule.h"
#include "core/cachebudget.h"
#include "core/runtime.h"
#include "core/store/ops.h"
#include "col/ffi.h"

/*
 * host_pg/f2_agg_pg_f2as.c - Thin SIFT_HOST_TRY-guarded PG C-API leaves,
 * SiftStoreOps vtable, format registration, and static C callback trampolines
 * for `r3_f2as_ffi` (scan, sink, ord, store, preagg, map_dim execution).
 */
/* check-memory: allow-allocs bounded per-query/per-granule */

extern const struct {
	void (*sift_vec_cursor_open)(const SiftGranuleView *v, int col, SiftVecType vtype, SiftGranVecCursor *cur);
	void (*sift_vec_cursor_decode)(SiftGranVecCursor *cur, uint32 row_off, uint16 nrows, SiftVec *dst, const SiftVariantExcStream **exc_out);
	bool (*sift_granule_array_layout_valid)(const SiftGranuleView *v, int col, SiftArrayLayout *out, uint64 *doc_valid);
	void (*sift_granule_tids_head)(const SiftGranuleView *v, int w, uint64 *out);
	void (*sift_lazy_granule_open)(Relation rel, const SiftPart *part, uint32 g, SiftLazyGranule *lg);
} sift_fn_tbl_24_tramps;
#define sift_vec_cursor_open (sift_fn_tbl_24_tramps.sift_vec_cursor_open)
#define sift_vec_cursor_decode (sift_fn_tbl_24_tramps.sift_vec_cursor_decode)
#define sift_granule_array_layout_valid (sift_fn_tbl_24_tramps.sift_granule_array_layout_valid)
#define sift_granule_tids_head (sift_fn_tbl_24_tramps.sift_granule_tids_head)
#define sift_lazy_granule_open (sift_fn_tbl_24_tramps.sift_lazy_granule_open)

extern const struct {
	void (*sift_f2_agg_derive_columns)(AggScan *s);
	void (*sift_f2_agg_bin_keys)(AggScan *s, const SiftBatchSel *bs);
	uint16 (*sift_f2_agg_vet_slice)(AggScan *s, const SiftPartDesc *part, const uint64 *live, const uint64 *tid, SiftVetWhy why, int off, int n);
	bool (*sift_f2_agg_batch_visible)(const AggScan *s, const SiftF2Batch *b);
	void (*sift_f2_agg_fold_slice)(AggScan *s, const ColView *views, const float4 *score, const uint64 *tid, uint64 part_gen, int off, int n);
} sift_fn_tbl_23_scan;
#define sift_f2_agg_derive_columns (sift_fn_tbl_23_scan.sift_f2_agg_derive_columns)
#define sift_f2_agg_bin_keys (sift_fn_tbl_23_scan.sift_f2_agg_bin_keys)
#define sift_f2_agg_vet_slice (sift_fn_tbl_23_scan.sift_f2_agg_vet_slice)
#define sift_f2_agg_batch_visible (sift_fn_tbl_23_scan.sift_f2_agg_batch_visible)
#define sift_f2_agg_fold_slice (sift_fn_tbl_23_scan.sift_f2_agg_fold_slice)

extern bool sift_r3_rs_f2_owns_rel(Oid relid, bool is_table);
extern bool sift_r3_rs_f2_schema(Oid relid, bool is_table, SiftStoreSchema *out);
extern bool sift_r3_rs_f2_stats(Oid relid, bool is_table, SiftStoreStats *out);
extern bool sift_r3_rs_f2_cached_open(Oid relid);
extern int	sift_r3_rs_f2_card_leaf(Oid relid, int col);
extern const SiftCardStatsView *sift_r3_rs_f2_card_view(Oid relid, bool is_table);
extern SiftAggSource *sift_r3_rs_f2_open(EState *es, const SiftAggInput *in, const SiftAggVexpr *q, bool s);
extern SiftStatus sift_r3_rs_ord_sink(void *arg, const SiftF2Batch *b, SiftErrBuf *err);
extern SiftStatus sift_r3_rs_arms_mask(void *ctx, int arm, const uint64 *live, uint64 *out, uint16 *r, SiftErrBuf *err);
extern SiftStatus sift_r3_rs_arms_consume(void *ctx, int arm, const uint64 *mask, uint16 na, SiftErrBuf *err);
extern SiftStatus sift_r3_rs_arms_sink(void *arg, const SiftF2Batch *b, SiftErrBuf *err);
extern void sift_r3_rs_cb_dispatch(uint32 id, void *a, void *b, void *c, void *d, uint64 u);

extern const SiftStoreOps sift_f2_store_ops;
void sift_f2_agg_format_init(void) {
	sift_store_ops_register(&sift_f2_store_ops);
	RegisterCustomScanMethods(&sift_agg_scope_plan_methods);
}

void
sift_f2as_pg_phase(int which)
{
#ifdef SIFT_TESTING
	static const SiftResourceId ids[] = {
		sift_resource_id(col_scan_schedule, agg_scan_plan_stream_visits, count),
		sift_resource_id(col_scan_schedule, agg_scan_morsel_stream_visits, count),
		sift_resource_id(table_delta_coverage, agg_morsel_set_cdview_visits, count),
		sift_resource_id(col_scan_schedule, agg_scan_plan_visits, count),
		sift_resource_id(col_scan_schedule, agg_scan_morsel_begin_visits, count),
		sift_resource_id(col_journal_lookup_mvcc, mvcc_check_cached_visits, count),
		sift_resource_id(col_scan_ordered, ord_cur_sort_visits, count),
		sift_resource_id(col_scan_ordered, order_inputs_visits, count),
		sift_resource_id(col_scan_ordered, sort_begin_visits, count),
		sift_resource_id(col_scan_ordered, sort_row_visits, count),
		sift_resource_id(agg_projection_merge, open_stream_visits, count),
		sift_resource_id(agg_projection_merge, open_streams_visits, count),
		sift_resource_id(col_scan_schedule, add_part_units_visits, count),
		sift_resource_id(col_scan_schedule, f2_store_par_plan_visits, count),
	};
	if (which >= 0 && which < (int) lengthof(ids))
		sift_phase_visit(ids[which]);
#else
	(void) which;
#endif
}

/* ---- Static C callback trampolines ---- */
static void f2as_ord_sink_cb(void *a, const SiftF2Batch *b) { SIFT_RS_CALL(NULL, sift_r3_rs_ord_sink(a, b, &_sift_eb)); }
static void f2as_arms_consume_cb(void *c, int arm, const uint64 *m, uint16 na) { SIFT_RS_CALL(NULL, sift_r3_rs_arms_consume(c, arm, m, na, &_sift_eb)); }
static void f2as_arms_sink_cb(void *a, const SiftF2Batch *b) { SIFT_RS_CALL(NULL, sift_r3_rs_arms_sink(a, b, &_sift_eb)); }
static uint16
f2as_arms_mask_cb(void *c, int arm, const uint64 *l, uint64 *o)
{
	uint16		r = 0;
	SIFT_RS_CALL(NULL, sift_r3_rs_arms_mask(c, arm, l, o, &r, &_sift_eb));
	return r;
}
static void f2as_hybrid_sink_cb(void *a, const SiftF2Batch *b) { sift_r3_rs_cb_dispatch(1, a, (void *) (uintptr_t) b, NULL, NULL, 0); }
static void f2as_store_unit_cb(void *a, SiftPlanStream *st, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 v pg_attribute_unused(), const SiftPartDesc *d) {
	sift_r3_rs_cb_dispatch(2, a, st, (void *) (uintptr_t) e, (void *) (uintptr_t) tv, (uint64) (uintptr_t) d);
}
static void f2as_ord_release_cb(void *a) { sift_r3_rs_cb_dispatch(3, a, NULL, NULL, NULL, 0); }
static void f2as_pin_slot_cb(void *a) { sift_r3_rs_cb_dispatch(4, a, NULL, NULL, NULL, 0); }
static void f2as_table_par_done(void *a) { sift_r3_rs_cb_dispatch(5, a, NULL, NULL, NULL, 0); }
static void f2as_sort_put_key_cb(F2Scan *s, uint64 k) { sift_r3_rs_cb_dispatch(6, s, NULL, NULL, NULL, k); }
static int f2as_key_leaf_cb(const void *idx, int att, const char *k, int len) { return sift_f2_key_leaf(sift_f2_rel((Relation) idx), att, k, len); }
static int f2as_ord_row_qcmp(const void *a, const void *b, void *arg) { return ord_row_cmp(arg, a, b); }
static bool f2as_vm_trusted_cb(void *arg) {
	F2AggCtx   *c = arg;
	pg_read_barrier();
	c->vm_untrusted |= !IsMVCCSnapshot(c->snap) || sift_vis_f2_manifest_now(c->index) != c->plan->manifest_version;
	return !c->vm_untrusted;
}
static bool f2as_arms_part_offer_cb(void *arg, const SiftPartDesc *d, bool clean pg_attribute_unused(), bool *tu) {
	AggScan    *lead = *(AggScan **) arg;
	*tu = false;
	lead->visible_part = sift_agg_vis_part_visible(&lead->vis, &lead->vet, d) ? d : NULL;
	return false;
}

#include "postgres/ffi.h"

static inline SiftPlanRelKey sift_col_plan_rel_key(Oid relid, bool is_table) {
	SiftPlanRelKey key = {0};

	key.relid = relid;
	key.is_table = is_table;
	return key;
}
static inline SiftColDeltaAnchor sift_col_delta_anchor_none(void) {
	return (SiftColDeltaAnchor) {
		.magic = SIFT_COL_DELTA_ANCHOR_MAGIC,.version = SIFT_COL_DELTA_ANCHOR_VER,.delta_head_blkno = InvalidBlockNumber,
	};
}

static inline void sift_f2_agg_batch_begin(AggScan *s, const SiftF2Batch *b) {
	s->cur_batch = b;
	s->batch_gen++;
	s->map_lay_views = NULL;
	s->map_lay_n = 0;
	sift_f2_agg_batch_prove_filters(s, b);
}

static inline HTAB *
sift_col_plan_memo_htab(HTAB **table, uint64 *epoch, MemoryContext cx, uint64 plan,
						const char *name, Size keysize, Size entrysize)
{
	if (*epoch != plan) {
		HASHCTL		ctl = {.keysize = keysize, .entrysize = entrysize, .hcxt = cx};

		*table = hash_create(name, 16, &ctl, HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
		*epoch = plan;
	}
	return *table;
}
static inline void * sift_col_plan_memo_find_rel(HTAB *ht, Oid relid, bool is_table, uint64 *inval, CommandId *cid) {
	SiftPlanRelKey key = sift_col_plan_rel_key(relid, is_table);

	*inval = SharedInvalidMessageCounter;
	*cid = GetCurrentCommandId(false);
	return hash_search(ht, &key, HASH_FIND, NULL);
}
static inline void sift_par_part_ref_set_entry(SiftParPartRef *ref, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 manifest_ver) {
	ref->part_id = e->part_id;
	memcpy(ref->key_lo, e->key_lo, SIFT_BOUND_BYTES);
	ref->l0_slab_blk = e->l0_slab_blk;
	ref->pend_del_blk = e->pend_del_blk;
	ref->entry_flags = tv != NULL
		? ((e->flags & ~SIFT_PARTENTRY_HAS_COL_DELTA) | (tv->has_col_delta ? SIFT_PARTENTRY_HAS_COL_DELTA : 0))
		: e->flags;
	ref->manifest_gen = e->manifest_gen;
	ref->manifest_ver = manifest_ver;
	ref->manifest_blk = e->manifest_blk;
	ref->l0_head = tv != NULL ? tv->l0_head : e->l0_slab_blk;
	ref->pd_head = tv != NULL ? tv->pd_head : e->pend_del_blk;
	ref->col_delta = tv != NULL ? tv->col_delta : sift_col_delta_anchor_none();
}
static inline BlockNumber sift_part_l0_head(Relation rel, const SiftPartitionEntry *e) {
	SiftPartTailView tv;

	if (!sift_partentry_is_tail_backed(e))
		return e->l0_slab_blk;
	sift_part_tail_read(rel, e, &tv);
	return tv.l0_head;
}
SiftStatus sift_pg_f2scan_memory_context_switch_to(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = MemoryContextSwitchTo(p_0)); }
SiftStatus sift_pg_f2scan_mem_allocset_create(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = p_0 ? p_0 : CurrentMemoryContext;
		(*p_2) = sift_mem_allocset_create(cx, p_1);
	); }
SiftStatus sift_pg_f2scan_mem_allocset_exact_create(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = p_0 ? p_0 : CurrentMemoryContext;
		(*p_2) = sift_mem_allocset_exact_create(cx, p_1);
	); }
SiftStatus sift_pg_f2scan_alloc_set_context_create_internal(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = p_0 ? p_0 : CurrentMemoryContext;
		(*p_2) = AllocSetContextCreateInternal(cx, p_1, ALLOCSET_SMALL_SIZES);
	); }
SiftStatus sift_pg_f2scan_memory_context_alloc_zero(void *p_0, void **p_1, bool b_0, uint64 u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = p_0 ? p_0 : CurrentMemoryContext;
		(*p_1) = b_0 ? MemoryContextAllocZero(cx, (Size) u64_0) : MemoryContextAlloc(cx, (Size) u64_0);
	); }
SiftStatus sift_pg_f2scan_memory_context_alloc_aligned(void *p_0, void **p_1, uint32 u32_0, uint64 u64_0, uint64 u64_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = p_0 ? p_0 : CurrentMemoryContext;
		(*p_1) = MemoryContextAllocAligned(cx, (Size) u64_0, (Size) u64_1, (int) u32_0);
	); }
SiftStatus sift_pg_f2scan_repalloc(void *p_0, void **p_1, uint64 u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = repalloc(p_0, (Size) u64_0)); }
SiftStatus sift_pg_f2scan_memory_context_mem_allocated(void **p_0, uint64 *u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Size		d = 0;
		for (MemoryContext c = CurrentMemoryContext->firstchild; c != (MemoryContext) *(void **) (*p_0); c = c->nextchild)
			d += MemoryContextMemAllocated(c, false);
		*(void **) (*p_0) = CurrentMemoryContext->firstchild;
		(*u64_0) = (uint64) d;
	); }
SiftStatus sift_pg_f2scan_cache_delete_context(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cache_delete_context(p_0)); }
SiftStatus sift_pg_f2scan_memory_context_register_reset_callback(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(MemoryContextRegisterResetCallback(p_0, p_1)); }
SiftStatus sift_pg_f2scan_memory_context_strdup(void *p_0, void **p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = p_0 ? MemoryContextStrdup(p_0, p_2) : pstrdup(p_2)); }
SiftStatus sift_pg_f2scan_current_memory_context(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = CurrentMemoryContext); }
SiftStatus sift_pg_f2scan_memory_context_switch_to_1_0(void **p_0, void *p_1, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = p_3 ? MemoryContextSwitchTo(p_3) : CurrentMemoryContext;
		(*p_0) = (void *) lappend((*p_0), p_1);
		if (p_3)
			MemoryContextSwitchTo(old);
	); }
SiftStatus sift_pg_f2scan_memory_context_switch_to_1_1(void **p_0, void *p_3, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = p_3 ? MemoryContextSwitchTo(p_3) : CurrentMemoryContext;
		(*p_0) = (void *) lappend_int((*p_0), i32_1);
		if (p_3)
			MemoryContextSwitchTo(old);
	); }
SiftStatus sift_pg_f2scan_memory_context_switch_to_1_2(void **p_0, void *p_3, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = p_3 ? MemoryContextSwitchTo(p_3) : CurrentMemoryContext;
		(*p_0) = (void *) bms_add_member((*p_0), i32_1);
		if (p_3)
			MemoryContextSwitchTo(old);
	); }
SiftStatus sift_pg_f2scan_memory_context_switch_to_1_3(void **p_0, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = p_3 ? MemoryContextSwitchTo(p_3) : CurrentMemoryContext;
		(*p_0) = (void *) bms_copy((*p_0));
		if (p_3)
			MemoryContextSwitchTo(old);
	); }
SiftStatus sift_pg_f2scan_memory_context_switch_to_1_4(void **p_0, void *p_3, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = p_3 ? MemoryContextSwitchTo(p_3) : CurrentMemoryContext;
		(*p_0) = (void *) bms_make_singleton(i32_1);
		if (p_3)
			MemoryContextSwitchTo(old);
	); }
SiftStatus
sift_pg_f2scan_relation_open(void **p_0, uint32 u32_0, int32 i32_1, int32 i32_2, SiftErrBuf *err)
{
	SIFT_LEAF_TRY((*p_0) = i32_2 == 0	? relation_open(u32_0, (LOCKMODE) i32_1)
						   : i32_2 == 1 ? index_open(u32_0, (LOCKMODE) i32_1)
										: table_open(u32_0, (LOCKMODE) i32_1));
}
SiftStatus sift_pg_f2scan_i32(void *p_0, int32 i32_1, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY((i32_2 == 0 ? relation_close : i32_2 == 1 ? index_close : table_close)(p_0, (LOCKMODE) i32_1)); }
SiftStatus sift_pg_f2scan_unlock_relation_oid(uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY(UnlockRelationOid(u32_0, AccessShareLock)); }
SiftStatus sift_pg_f2scan_relation_get_descr(void *p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, bool b_0, uint32 *u32_0, uint32 *u32_1, uint32 *u32_2, uint32 *u32_3, uint64 *u64_0, int32 *i32_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Relation	rel = p_0;
		(*p_1) = RelationGetDescr(rel);
		(*p_2) = RelationGetIndexPredicate(rel);
		(*p_3) = (void *) RelationGetRelationName(rel);
		(*p_4) = rel->rd_options;
		(*p_5) = rel->rd_index ? rel->rd_index->indkey.values : NULL;
		(*u32_0) = RelationGetRelid(rel);
		(*u32_1) = rel->rd_index ? rel->rd_index->indrelid : InvalidOid;
		(*u32_2) = (uint32) rel->rd_rel->relpages;
		(*u32_3) = (uint32) rel->rd_rel->relallvisible;
		(*i32_1) = (int32) rel->rd_rel->relkind;
		(*u64_0) = b_0 ? (uint64) RelationGetNumberOfBlocks(rel) : 0;
	); }
SiftStatus sift_pg_f2scan_agg_preagg_try_granule(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, void **p_10, void **p_11, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*p_0) = (void *) f2as_ord_sink_cb;
		(*p_1) = (void *) f2as_arms_sink_cb;
		(*p_2) = (void *) sift_f2_agg_sink;
		(*p_3) = (void *) sift_agg_preagg_try_granule;
		(*p_4) = (void *) sift_f2_agg_part_dict_offer;
		(*p_5) = (void *) f2as_hybrid_sink_cb;
		(*p_6) = (void *) f2as_store_unit_cb;
		(*p_7) = (void *) f2as_ord_release_cb;
		(*p_8) = (void *) f2as_pin_slot_cb;
		(*p_9) = (void *) f2as_table_par_done;
		(*p_10) = (void *) f2as_key_leaf_cb;
		(*p_11) = (void *) f2as_sort_put_key_cb;
	); }
SiftStatus sift_pg_f2scan_value(void **p_0, void **p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*p_0) = (void *) f2as_vm_trusted_cb;
		(*p_1) = (void *) f2as_arms_part_offer_cb;
		(*p_2) = (void *) f2as_ord_row_qcmp;
	); }
SiftStatus sift_pg_f2scan_pgstat_count_index_scan(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(pgstat_count_index_scan((Relation) p_0)); }
SiftStatus sift_pg_f2scan_f2_rel(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = (void *) sift_f2_rel(p_0)); }
SiftStatus
sift_pg_f2scan_col_rel_private(void *p_0, void **p_1, void *p_2, bool b_0, SiftErrBuf *err)
{
	if (!b_0)
	{
		*p_1 = (void *) sift_col_rel(p_0);
		return SIFT_STATUS_OK;
	}
	SIFT_LEAF_TRY((*p_1) = (void *) sift_col_rel_private(p_0, p_2));
}
SiftStatus sift_pg_f2scan_f2_store_open(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = sift_f2_store_open(p_0)); }
SiftStatus sift_pg_f2scan_f2_store_from_oid(void **p_1, uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = (void *) sift_f2_store_from_oid(u32_0)); }
SiftStatus sift_pg_f2scan_col_plan_rel(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = (void *) sift_col_plan_rel(p_0)); }
SiftStatus sift_pg_f2scan_f2_store_rel(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(*(SiftF2Rel *) (*p_1) = sift_f2_store_rel(p_0)); }
SiftStatus sift_pg_f2scan_f2_key_trusted_gen(void *p_0, void *p_1, uint64 *u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u64_0) = sift_f2_key_trusted_gen(p_0, sift_f2_spec_key_sig(&((const SiftF2Store *) p_1)->spec))); }
SiftStatus sift_pg_f2scan_col_amcanreturn(void *p_0, bool *b_0, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_col_amcanreturn(p_0, i32_1)); }
SiftStatus sift_pg_f2scan_col_index_oid_engine(uint32 u32_0, int32 *i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*i32_1) = sift_col_index_oid_engine(u32_0)); }
SiftStatus sift_pg_f2scan_tbl_f2_paths_ready(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_tbl_f2_paths_ready(p_0, p_1)); }
SiftStatus sift_pg_f2scan_rel_must_exist(uint32 *u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u32_0) = sift_rel_must_exist((*u32_0))); }
SiftStatus sift_pg_f2scan_stage_flush(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_stage_flush(p_0)); }
SiftStatus sift_pg_f2scan_stage_dead(void *p_0, void **p_1, void *p_2, int32 *i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = sift_stage_dead(p_0, p_2, i32_1)); }
SiftStatus sift_pg_f2scan_stage_has_pending(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_stage_has_pending(p_0)); }
SiftStatus sift_pg_f2scan_stage_rows(void *p_0, uint64 *u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u64_0) = (uint64) sift_stage_rows(p_0)); }
SiftStatus sift_pg_f2scan_f2_staged_index(void *p_0, void **p_1, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = (void *) sift_f2_staged_index(p_0, i32_1)); }
SiftStatus sift_pg_f2scan_plan_cache_get(void *p_0, void *p_2, void **p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = p_2 ? p_2 : CurrentMemoryContext;
		(*p_3) = (void *) (sift_plan_cache_get(p_0, cx));
	); }
SiftStatus sift_pg_f2scan_plan_cache_get_plan(void *p_0, void **p_3, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_3) = (void *) (sift_plan_cache_get_plan(p_0))); }
SiftStatus sift_pg_f2scan_plan_hydrated_get(void *p_0, void *p_2, void **p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = p_2 ? p_2 : CurrentMemoryContext;
		(*p_3) = (void *) (sift_plan_hydrated_get(p_0, cx));
	); }
SiftStatus sift_pg_f2scan_plan_ensure_hydrated(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = p_2 ? p_2 : CurrentMemoryContext;
		sift_plan_ensure_hydrated(p_0, p_1, cx);
	); }
SiftStatus sift_pg_f2scan_plan_hydrate_tails(void *p_0, void *p_1, void *p_2, void **p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = p_2 ? p_2 : CurrentMemoryContext;
		(*p_3) = (void *) sift_plan_hydrate_tails(p_0, p_1, cx);
	); }
SiftStatus sift_pg_f2scan_plan_tail_stats(void *p_0, void *p_1, void *p_2, double *f64_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = p_2 ? p_2 : CurrentMemoryContext;
		(*f64_0) = sift_plan_tail_stats(p_0, p_1, cx).addr_frac;
	); }
SiftStatus sift_pg_f2scan_plan_cache_open_cached(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_plan_cache_open_cached(p_0)); }
SiftStatus sift_pg_f2scan_f2_slab_view(void *p_0, void *p_1, void *p_2, void **p_3, void *p_4, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext cx = p_2 ? p_2 : CurrentMemoryContext;
		(*p_3) = (void *) (b_0 ? sift_f2_slab_view(p_0, p_1, p_4, cx) : sift_f2_parallel_view(p_0, p_1, cx));
	); }
SiftStatus sift_pg_f2scan_f2_manifest_meta(void *p_0, bool b_0, uint64 *u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u64_0) = b_0 ? sift_f2_manifest_meta(p_0).manifest_version : sift_vis_f2_manifest_now(p_0)); }
SiftStatus sift_pg_f2scan_col_plan_synopsis_stats(void *p_0, bool *b_0, uint64 *u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_col_plan_synopsis_stats(p_0, u64_0)); }
SiftStatus sift_pg_f2scan_col_plan_memo(void **p_0, void **p_1, uint64 u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
			static HTAB *stats_ht_s;
			static uint64 epoch_s;
			uint64		mp;
			MemoryContext mcx = sift_col_plan_memo(&mp);
			(*p_0) = mcx;
			(*p_1) = mcx ? sift_col_plan_memo_htab(&stats_ht_s, &epoch_s, mcx, mp, "sift planning store stats", sizeof(SiftPlanRelKey), (Size) u64_0) : NULL;
		}
	); }
SiftStatus sift_pg_f2scan_col_plan_memo_find_rel(void *p_0, void **p_1, bool b_0, uint32 u32_0, uint32 *u32_1, uint64 *u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = sift_col_plan_memo_find_rel(p_0, u32_0, b_0, u64_0, u32_1)); }
SiftStatus sift_pg_f2scan_col_plan_rel_key(void *p_0, void **p_1, void **p_2, bool b_0, uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		{
			SiftPlanRelKey mk = sift_col_plan_rel_key(u32_0, b_0);
			(*p_1) = hash_search(p_0, &mk, HASH_ENTER, NULL);
			*(SiftPlanRelKey *) (*p_2) = mk;
		}
	); }
SiftStatus sift_pg_f2scan_tbl_f2_pending_index_head(void *p_0, void *p_1, void *p_2, void **p_3, bool b_0, uint32 u32_0, uint64 u64_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*p_3) = b_0 ? sift_tbl_f2_pending_index_head(p_0, u64_0, u32_0, p_1)
							   : sift_f2_pending_index_head(p_0, u64_0, u32_0, p_1, p_2));
}
SiftStatus sift_pg_f2scan_pdel_idx_build(void *p_0, void **p_1, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = sift_pdel_idx_build(p_0, i32_1)); }
SiftStatus sift_pg_f2scan_pdel_idx_release(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_pdel_idx_release(p_0, p_1)); }
SiftStatus sift_pg_f2scan_pdel_lookup(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = (void *) sift_pdel_lookup((bool (*) (void *, uint64)) p_0, p_1)); }
SiftStatus sift_pg_f2scan_f2_scan_pin(void *p_0, void *p_1, void *p_2, void **p_3, bool b_0, bool b_1, uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftF2PartPin *p = b_0 ? sift_f2_scan_pin(p_0, p_1, u32_0) : sift_f2_pin_open(p_0, p_2 ? p_2 : sift_f2_store_open(p_0), p_1, u32_0);
		(*p_3) = b_1 && p ? sift_f2_pin_hold(p) : p;
	); }
SiftStatus sift_pg_f2scan_f2_pin_unhold(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_pin_unhold(p_0)); }
SiftStatus sift_pg_f2scan_f2_pin_slot_attach(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_pin_slot_attach(p_0, p_1, p_2), ((SiftF2PartPin *) p_0)->ext_holds++); }
SiftStatus sift_pg_f2scan_f2_pin_dv(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = (void *) ((const void *) sift_f2_pin_dv(p_0, p_1))); }
SiftStatus sift_pg_f2scan_f2_pin_dv_granule(void *p_0, void *p_1, void **p_2, uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = (void *) ((const void *) sift_f2_pin_dv_granule(p_0, p_1, u32_0))); }
SiftStatus sift_pg_f2scan_f2_pin_tidx(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = (void *) ((const void *) sift_f2_pin_tidx(p_0, p_1))); }
SiftStatus sift_pg_f2scan_f2_pin_daymask(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = (void *) ((const void *) sift_f2_pin_daymask(p_0, p_1))); }
SiftStatus sift_pg_f2scan_f2_pin_point(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = (void *) ((const void *) sift_f2_pin_point(p_0, p_1))); }
SiftStatus sift_pg_f2scan_f2_pin_exc(void *p_0, void *p_1, void **p_2, int32 *i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = (void *) ((const void *) sift_f2_pin_exc(p_0, p_1, i32_2))); }
SiftStatus sift_pg_f2scan_f2_pin_zones(void *p_0, void *p_1, void **p_2, uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = (void *) ((const void *) sift_f2_pin_zones(p_0, p_1, (int) u32_0))); }
SiftStatus sift_pg_f2scan_f2_view_part_open(void *p_0, void *p_1, void *p_2, void **p_3, bool b_0, uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_3) = b_0 ? (void *) sift_f2_view_part_open(p_0, p_2, p_1, u32_0)
							   : (void *) sift_part_open_desc(p_0, p_1, u32_0));
}
SiftStatus sift_pg_f2scan_part_granule_dir(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = (void *) sift_part_granule_dir(p_0, p_1)); }
SiftStatus sift_pg_f2scan_part_read_tids(void *p_0, void *p_1, void *p_2, void **p_3, uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_3) = sift_part_read_tids(p_0, p_1, p_2, u32_0)); }
SiftStatus sift_pg_f2scan_part_tail_read_ver(void *p_0, void *p_1, void *p_2, bool *b_0, uint64 u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_part_tail_read_ver(p_0, p_1, u64_0, p_2)); }
SiftStatus sift_pg_f2scan_part_key_marks(void *p_0, void *p_1, void *p_2, void **p_3, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_3) = (void *) sift_part_key_marks(p_0, p_1, p_2)); }
SiftStatus sift_pg_f2scan_part_dict_load(void *p_0, void *p_1, void **p_2, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftPartDict *pd = sift_part_dict_load(p_0, p_1, i32_1, SIFT_DICT_KIND_STR);
		if (pd != NULL)
			*(SiftGranuleDict *) (*p_2) = (SiftGranuleDict) {.n = pd->n, .off = pd->off, .bytes = pd->bytes, .part = true};
	); }
SiftStatus sift_pg_f2scan_part_l0_head(void *p_0, void *p_1, uint32 *u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u32_0) = sift_part_l0_head(p_0, p_1)); }
SiftStatus sift_pg_f2scan_part_read_tstride(void *p_0, void *p_1, void **p_2, uint32 u32_0, int32 *i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = sift_part_read_tstride(p_0, p_1, u32_0, i32_1)); }
SiftStatus sift_pg_f2scan_part_inserts_visible(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_part_inserts_visible(p_0, p_1, p_2)); }
SiftStatus sift_pg_f2scan_l0_slab_stamp(void *p_0, uint32 u32_0, uint64 u64_0, uint64 *u64_1, uint64 *u64_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftChainStamp cs = sift_l0_slab_stamp(p_0, u64_0, u32_0);
		(*u64_1) = cs.count;
		(*u64_2) = cs.pages;
	); }
SiftStatus sift_pg_f2scan_l0_slab_read_cols(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, bool *b_0, uint32 u32_0, uint64 u64_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*b_0) = sift_l0_slab_read_cols(p_0, u64_0, u32_0, p_1, p_2, p_3, p_4));
}
SiftStatus sift_pg_f2scan_f2_slab_desc_read(void *p_0, void *p_1, void *p_2, void *p_3, bool *b_0, uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_f2_slab_desc_read(p_0, p_1, p_2, u32_0, p_3, CurrentMemoryContext)); }
SiftStatus sift_pg_f2scan_cdi_snapshot_map(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void **p_5, uint64 u64_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*p_5) = sift_cdi_snapshot_map((SiftDeltaPart){p_0, p_1, p_2, u64_0, p_3, p_4, NULL}));
}
SiftStatus sift_pg_f2scan_cdi_remap_tids(void *p_0, void *p_1, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cdi_remap_tids(p_0, p_1, i32_1)); }
SiftStatus sift_pg_f2scan_cdi_patch_granule(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 i32_1, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cdi_patch_granule(p_0, i32_1, p_1, p_2, p_3, i32_2, p_4, NULL, NULL)); }
SiftStatus sift_pg_f2scan_cdi_map_patch(void *p_0, void *p_1, void *p_2, void *p_3, uint32 u32_0, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cdi_map_patch(p_0, p_1, u32_0, p_2, NULL, i32_1, p_3)); }
SiftStatus sift_pg_f2scan_cdi_walk_group(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_cdi_walk_group(p_0, (SiftCdGroupCellFn) p_1, p_2)); }
SiftStatus sift_pg_f2scan_col_delta_patches_all(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftColDeltaPatchIter it;
		sift_col_delta_patches_all(&it, p_0);
		for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
			if (p->row_ordinal == (uint16) u32_0 && sift_preagg_elem_patch_matches_group(p_1, p_2, p))
				sift_cdi_walk_group(p, (SiftCdGroupCellFn) p_3, p_4);
	); }
SiftStatus sift_pg_f2scan_col_delta_part_att_bloom(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, bool b_0, uint64 u64_0, uint64 *u64_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*u64_1) = sift_col_delta_part_att_bloom(p_0, p_1, p_2, p_3, p_4, u64_0, *u64_1));
}
SiftStatus sift_pg_f2scan_col_delta_scan_set_view(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_col_delta_scan_set_view(p_0, p_1)); }
SiftStatus sift_pg_f2scan_dv_read(void *p_0, void *p_1, void *p_2, void **p_3, uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_3) = sift_dv_read(p_0, p_1, u32_0, p_2)); }
SiftStatus sift_pg_f2scan_dv_conflict_out(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_dv_conflict_out(p_0, p_1, p_2)); }
SiftStatus sift_pg_f2scan_dv_visible_rows(void *p_0, void *p_1, void *p_2, uint32 *u32_0, uint32 u32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u32_0) = sift_dv_visible_rows(p_0, p_1, p_2, (uint16) u32_1)); }
SiftStatus sift_pg_f2scan_dv_refresh_desc(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_dv_refresh_desc(p_0, p_1)); }
SiftStatus sift_pg_f2scan_dv_mask64(void *p_0, void *p_1, void *p_2, int32 *i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*i32_1) = sift_dv_mask64(p_0, p_1, p_2)); }
SiftStatus sift_pg_f2scan_lazy_granule_open_desc(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftLazyGranule *lg = p_3;
		(p_2 ? sift_lazy_granule_open_desc(p_0, p_1, u32_0, p_2, lg) : sift_lazy_granule_open(p_0, p_1, u32_0, lg));
		*(SiftGranuleView *) (*p_4) = sift_granule_open_part(p_0, p_1, lg->rec, lg->gd.data_len, &lg->gd);
	); }
SiftStatus sift_pg_f2scan_lazy_granule_load(void *p_0, void *p_1, void *p_2, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_lazy_granule_load(p_0, p_1, p_2, i32_1)); }
SiftStatus sift_pg_f2scan_granule_tids(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_granule_tids(p_0, p_1)); }
SiftStatus sift_pg_f2scan_granule_tids_head(void *p_0, void *p_1, int32 i32_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_granule_tids_head(p_0, i32_3, p_1)); }
SiftStatus sift_pg_f2scan_granule_tags(void *p_0, void *p_1, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_granule_tags(p_0, i32_2, p_1)); }
SiftStatus sift_pg_f2scan_granule_ints(void *p_0, void *p_1, void *p_2, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_granule_ints(p_0, i32_2, p_1, p_2)); }
SiftStatus sift_pg_f2scan_granule_f8(void *p_0, void *p_1, void *p_2, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_granule_f8(p_0, i32_2, p_1, p_2)); }
SiftStatus sift_pg_f2scan_granule_strs(void *p_0, void *p_1, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_granule_strs(p_0, i32_2, p_1)); }
SiftStatus sift_pg_f2scan_granule_point_strs(void *p_0, void *p_1, uint32 u32_0, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		uint16		row = (uint16) u32_0;
		sift_granule_point_strs(p_0, i32_2, &row, 1, p_1);
	); }
SiftStatus sift_pg_f2scan_granule_point_ints(void *p_0, void *p_1, void *p_2, uint32 u32_0, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		uint16		row = (uint16) u32_0;
		sift_granule_point_ints(p_0, i32_2, &row, 1, p_1, p_2);
	); }
SiftStatus sift_pg_f2scan_chunk_open_col(void *p_0, int32 i32_2, int32 *i32_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftChunk	ck;
		sift_chunk_open_col(p_0, i32_2, &ck);
		(*i32_3) = ck.nrows;
		sift_chunk_close(&ck);
	); }
SiftStatus sift_pg_f2scan_granule_str_codes_runs(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, bool *b_0, int32 i32_1, int32 i32_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*b_0) = p_1 ? sift_granule_str_codes_runs(p_0, i32_1, p_1, i32_2, p_2, p_3, p_4)
							   : sift_granule_str_codes(p_0, i32_1, p_2, p_3, p_4));
}
SiftStatus sift_pg_f2scan_granule_exc_payload(void *p_0, void *p_1, void **p_2, uint32 *u32_0, int32 i32_1, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = MemoryContextSwitchTo(p_1);
		(*p_2) = (void *) sift_granule_exc_payload(p_0, i32_1, i32_2, u32_0);
		MemoryContextSwitchTo(old);
	); }
SiftStatus sift_pg_f2scan_granule_array_layout_valid(void *p_0, void *p_1, void *p_2, bool *b_0, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_granule_array_layout_valid(p_0, i32_1, p_1, p_2)); }
SiftStatus sift_pg_f2scan_vec_cursor_open_key_present(void *p_0, void *p_1, void *p_2, bool b_0, uint32 u32_0, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = p_1 ? MemoryContextSwitchTo(p_1) : CurrentMemoryContext;
		(b_0 ? sift_vec_cursor_open_key_present(p_0, i32_1, p_2) : sift_vec_cursor_open(p_0, i32_1, (SiftVecType) u32_0, p_2));
		if (p_1)
			MemoryContextSwitchTo(old);
	); }
SiftStatus sift_pg_f2scan_vec_cursor_decode(void *p_0, void *p_1, void **p_2, bool *b_0, uint32 u32_0, uint32 u32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftVariantExcStream *exc = NULL;
		sift_vec_cursor_decode(p_0, u32_0, (uint16) u32_1, p_1, &exc);
		(*p_2) = exc ? (void *) exc->exc_mask : NULL;
		(*b_0) = exc != NULL;
	); }
SiftStatus sift_pg_f2scan_vec_cursor_key_present(void *p_0, void *p_1, uint32 u32_0, uint32 u32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftMaskState ms = sift_vec_cursor_key_present(p_0, (uint16) u32_0, (uint16) u32_1, p_1);
		if (ms != SIFT_MASK_BITS)
			memset(p_1, ms == SIFT_MASK_ALL_ONE ? 0xff : 0, SIFT_VEC_WORDS * sizeof(uint64));
	); }
SiftStatus sift_pg_f2scan_vec_cursor_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_vec_cursor_close(p_0)); }
SiftStatus sift_pg_f2scan_rowbuf_new(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = sift_rowbuf_new(p_0)); }
SiftStatus sift_pg_f2scan_rowbuf_sort(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_rowbuf_sort(p_0, p_1)); }
SiftStatus sift_pg_f2scan_f2_rowbuf_view(void *p_0, void **p_1, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(*(ColView *) (*p_1) = sift_f2_rowbuf_view(p_0, i32_1)); }
SiftStatus sift_pg_f2scan_rowbuf_cell(void *p_0, void **p_1, int32 i32_1, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(*(SiftCell *) (*p_1) = sift_rowbuf_cell(p_0, i32_1, i32_2)); }
SiftStatus sift_pg_f2scan_f2_prefetch_cols(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, bool b_0, uint64 *u64_0, int32 i32_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*u64_0) = sift_f2_prefetch_cols(p_0, p_1, p_2, p_3, i32_1, p_4, b_0));
}
SiftStatus sift_pg_f2scan_point_dir_cands(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, bool *b_0, int32 i32_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*b_0) = sift_point_dir_cands(p_0, p_1, p_2, p_3, p_4, i32_1, CurrentMemoryContext, p_5));
}
SiftStatus sift_pg_f2scan_tier_host_pf_open(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_2) = sift_tier_host_pf_open(p_0, p_1)); }
SiftStatus sift_pg_f2scan_tier_pf_enqueue(void *p_0, void *p_1, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tier_pf_enqueue(p_0, p_1, i32_1)); }
SiftStatus sift_pg_f2scan_tier_pf_advance(void *p_0, uint64 u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tier_pf_advance(p_0, u64_0)); }
SiftStatus sift_pg_f2scan_tier_pf_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tier_pf_close(p_0)); }
SiftStatus sift_pg_f2scan_f2_granule_spans(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, int32 *i32_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*i32_1) = sift_f2_granule_spans(p_0, p_1, p_2, p_3, p_4, p_5, p_6 ? p_6 : CurrentMemoryContext));
}
SiftStatus sift_pg_f2scan_f2_stream_parts(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, uint64 u64_0, uint64 *u64_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*u64_1) = (uint64) sift_f2_stream_parts(
					  p_0, p_1, (Size) u64_0, (SiftPlanEmit) p_2, p_3,
					  (void (*)(void *, SiftPlanStream *, const SiftPartitionEntry *, const SiftPartTailView *,
								uint64, const SiftPartDesc *)) p_4,
					  p_5));
}
SiftStatus sift_pg_f2scan_f2_stream_ref(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_stream_ref(p_0, p_1)); }
SiftStatus sift_pg_f2scan_par_part_ref_set_entry(void *p_0, void *p_1, void *p_2, uint64 u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_par_part_ref_set_entry(p_0, p_1, p_2, u64_0)); }
SiftStatus sift_pg_f2scan_par_cdview_append(void *p_0, void *p_1, uint32 *u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*u32_0) = sift_par_cdview_append(p_0, p_1)); }
SiftStatus sift_pg_f2scan_init_string_info(void *p_0, void *p_1, bool b_0, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(b_0 ? initStringInfo((StringInfo) p_0) : appendBinaryStringInfo((StringInfo) p_0, p_1, i32_1)); }
SiftStatus sift_pg_f2scan_index_beginscan(void *p_0, void *p_1, void *p_2, void **p_3, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_3) = sift_index_beginscan(p_0, p_1, p_2, i32_1)); }
SiftStatus sift_pg_f2scan_index_rescan(void *p_0, void *p_1, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(index_rescan(p_0, p_1, i32_1, NULL, 0)); }
SiftStatus sift_pg_f2scan_index_endscan(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(index_endscan(p_0)); }
SiftStatus sift_pg_f2scan_f2_scan_morsel_begin(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_scan_morsel_begin(p_0, (SiftF2Sink) p_1, p_2, p_3, i32_1, p_4)); }
SiftStatus sift_pg_f2scan_f2_par_plan_build(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_par_plan_build(p_0, p_1)); }
SiftStatus sift_pg_f2scan_f2_par_plan_stream(void *p_0, void *p_1, void *p_2, uint64 u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_par_plan_stream(p_0, (Size) u64_0, (SiftPlanEmit) p_1, p_2)); }
SiftStatus sift_pg_f2scan_f2_store_scan_open(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = sift_f2_store_scan_open(p_0)); }
SiftStatus sift_pg_f2scan_f2_store_scan_sink(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_store_scan_sink(p_0, (SiftF2Sink) p_1, p_2)); }
SiftStatus sift_pg_f2scan_f2_store_scan_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_store_scan_close(p_0)); }
SiftStatus sift_pg_f2scan_f2_store_scan_next_run(void *p_0, void **p_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = sift_f2_store_scan_next_run(p_0, b_0)); }
SiftStatus sift_pg_f2scan_f2_store_part_next(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_f2_store_part_next(p_0, p_1)); }
SiftStatus sift_pg_f2scan_f2_store_scan_morsel_begin(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_store_scan_morsel_begin(p_0, p_1)); }
SiftStatus sift_pg_f2scan_f2_store_morsel_stream(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_store_morsel_stream(p_0, (bool (*) (void *, uint64)) p_1, p_2)); }
SiftStatus sift_pg_f2scan_agg_vet_begin(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_vet_begin(p_0, p_1, p_2, p_3)); }
SiftStatus sift_pg_f2scan_agg_vet_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_vet_end(p_0)); }
SiftStatus sift_pg_f2scan_agg_vet_mask(void *p_0, void *p_1, void *p_2, uint32 *u32_0, int32 i32_1, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftBatchSel bs = {0};
		const int	w = (i32_1 + 63) / 64;
		memcpy(bs.mask, p_2, (size_t) w * sizeof(uint64));
		(*u32_0) = sift_agg_vet_mask(p_0, p_1, 0, (SiftVetWhy) i32_2, i32_1, &bs);
		memcpy(p_2, bs.mask, (size_t) w * sizeof(uint64));
	); }
SiftStatus sift_pg_f2scan_agg_vet_fetch(void *p_0, bool *b_0, uint64 u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_agg_vet_fetch(p_0, u64_0)); }
SiftStatus sift_pg_f2scan_agg_vet_f2_row(void *p_0, void *p_1, void *p_2, void *p_3, bool *b_0, uint64 u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_agg_vet_f2_row(p_0, p_1, p_2, p_3, u64_0)); }
SiftStatus sift_pg_f2scan_agg_vis_open(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_vis_open(p_0, p_1, p_2)); }
SiftStatus sift_pg_f2scan_agg_vis_fence(void *p_0, void *p_1, void *p_2, uint64 u64_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_vis_fence(p_0, p_1, p_2, u64_0)); }
SiftStatus sift_pg_f2scan_agg_vis_free(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_vis_free(p_0)); }
SiftStatus sift_pg_f2scan_agg_vis_part(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_vis_part(p_0, p_1)); }
SiftStatus sift_pg_f2scan_agg_vis_part_all_visible(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_agg_vis_part_all_visible(p_0, p_1, p_2)); }
SiftStatus sift_pg_f2scan_vis_f2_current(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_vis_f2_current(p_0)); }
SiftStatus sift_pg_f2scan_tbl_f2_vis_begin(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tbl_f2_vis_begin(p_0, p_1, p_2)); }
SiftStatus sift_pg_f2scan_f2_deletes_heard(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_f2_deletes_heard(p_0, p_1, p_2)); }
SiftStatus sift_pg_f2scan_f2_agg_scan_setup(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_agg_scan_setup(p_0, p_1, p_2, p_3)); }
SiftStatus sift_pg_f2scan_f2_agg_scan_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_agg_scan_end(p_0)); }
SiftStatus sift_pg_f2scan_f2_agg_dict_leaves(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = (void *) sift_f2_agg_dict_leaves(p_0)); }
SiftStatus sift_pg_f2scan_f2_agg_ext_preds(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_agg_ext_preds(p_0, p_1, p_2, p_3, p_4, p_5)); }
SiftStatus sift_pg_f2scan_f2_agg_zone_tests(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, int32 *i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_4) = (void *) sift_f2_agg_zone_tests(p_0, p_1, p_2, i32_1, p_3)); }
SiftStatus sift_pg_f2scan_f2_agg_batch_begin(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_agg_batch_begin(p_0, p_1)); }
SiftStatus sift_pg_f2scan_f2_agg_batch_visible(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_f2_agg_batch_visible(p_0, p_1)); }
SiftStatus sift_pg_f2scan_f2_agg_vet_batch(void *p_0, void *p_1, void *p_2, void *p_3, uint32 *u32_0, int32 i32_1, int32 i32_2, int32 i32_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*u32_0) = sift_f2_agg_vet_slice(p_0, p_1, p_2, p_3, (SiftVetWhy) i32_1, i32_2, i32_3));
}
SiftStatus sift_pg_f2scan_f2_agg_fold_batch(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u64_0, int32 i32_1, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_agg_fold_slice(p_0, p_1, p_2, p_3, u64_0, i32_1, i32_2)); }
SiftStatus sift_pg_f2scan_f2_agg_ensure_col_leaves(void *p_0, void *p_1, void *p_2, void *p_4, void *p_5, uint32 u32_0, uint64 u64_0, int32 i32_1, int32 i32_2, int32 i32_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_f2_agg_ensure_col_leaves(p_0, i32_1, p_4, false),
		sift_f2_agg_fill_one_col(p_0, i32_1, p_1, p_2, NULL, u64_0, i32_2, i32_3, p_4, (uint16) u32_0, p_5));
}
SiftStatus sift_pg_f2scan_f2_agg_fold_prepare(void *p_0, void *p_1, void *p_2, uint64 u64_0, int32 i32_1, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AggScan    *s = p_0;
		if (sift_f2_agg_fold_prepare(s, p_1, NULL, p_2, u64_0, i32_1, i32_2)) {
			sift_f2_agg_refuse_nans(s);
			sift_f2_agg_derive_columns(s);
			sift_f2_agg_bin_keys(s, &s->bs);
			s->stats->rows += s->bs.n_active;
			(s->pipe ? sift_agg_pipe_run(s->pipe, s->fact, &s->bs) : sift_agg_group_update(s->group, &s->bs, s->keyvec, s->argvec));
		}
	); }
SiftStatus sift_pg_f2scan_f2_agg_configure_scan(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, int32 i32_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_f2_agg_configure_scan(p_0, p_1, p_2, p_3, i32_1, p_4, (SiftF2PartSink) p_5));
}
SiftStatus sift_pg_f2scan_f2_agg_flush_grans(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_agg_flush_grans(p_0)); }
SiftStatus sift_pg_f2scan_value_11_13(void *p_0, void *p_1, void *p_2, void **p_3, bool b_0, bool b_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_3) = (b_0 ? sift_f2_agg_source_open : sift_f2_agg_index_open)(p_0, p_1, p_2, b_1)); }
SiftStatus sift_pg_f2scan_agg_star_scan_end(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_star_scan_end(p_0, p_1)); }
SiftStatus sift_pg_f2scan_agg_preagg_begin(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_4) = sift_agg_preagg_begin(p_0, p_1, p_2, NULL, NULL, p_3)); }
SiftStatus sift_pg_f2scan_agg_preagg_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_end(p_0)); }
SiftStatus sift_pg_f2scan_agg_preagg_set_star(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_set_star(p_0, p_1)); }
SiftStatus sift_pg_f2scan_agg_preagg_attach(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_attach(p_0, p_1, p_2)); }
SiftStatus sift_pg_f2scan_agg_preagg_cover(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void **p_7, int32 i32_1, int32 *i32_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*p_7) = (void *) sift_agg_preagg_cover(p_0, p_1, p_2, p_3, p_4, p_5, i32_1, p_6, i32_2));
}
SiftStatus sift_pg_f2scan_agg_preagg_visible_parts(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, SiftErrBuf *err) { SIFT_LEAF_TRY(*(SiftPreaggVisibleParts *) (*p_4) = sift_agg_preagg_visible_parts(p_0, p_1, p_2, p_3, 0)); }
SiftStatus sift_pg_f2scan_preagg_record_unit(void *p_0, void *p_1, int32 *i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*i32_1) = (int32) sift_preagg_record_unit(p_0, sift_preagg_stored_part(p_0, p_1), p_1)); }
SiftStatus sift_pg_f2scan_agg_preagg_dict_str_vec(void *p_0, void *p_1, uint32 u32_0, int64 i64_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_dict_str_vec(p_0, p_1, i64_0, u32_0)); }
SiftStatus sift_pg_f2scan_preagg_stored_note_open(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_stored_note_open(p_0)); }
SiftStatus sift_pg_f2scan_agg_par_begin(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void **p_7, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_7) = sift_agg_par_begin(p_0, p_1, p_2, p_3, p_4, p_5, p_6, NULL, NULL)); }
SiftStatus sift_pg_f2scan_agg_par_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_par_end(p_0)); }
SiftStatus sift_pg_f2scan_agg_par_window(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = sift_agg_par_window(p_0)); }
SiftStatus sift_pg_f2scan_agg_fuse_dispatch(void *p_0, void *p_1, void *p_2, uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_fuse_dispatch(
		p_0, &(SiftAggFuseOps){.arm_mask = f2as_arms_mask_cb, .consume = f2as_arms_consume_cb}, p_1, p_2,
		(uint16) u32_0));
}
SiftStatus sift_pg_f2scan_clause_eval(void *p_0, void *p_1, void *p_2, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_clause_eval(p_0, p_1, i32_1, NULL, p_2)); }
SiftStatus sift_pg_f2scan_agg_scope_router(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = (void *) sift_agg_scope_router(p_0)); }
SiftStatus sift_pg_f2scan_f2_scope_member_router(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_4) = (void *) sift_f2_scope_member_router(p_0, p_1, p_2, i32_1, p_3)); }
SiftStatus sift_pg_f2scan_agg_preagg_base_scan_rows(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, bool *b_0, uint32 u32_0, uint64 *u64_0, double *f64_0, double *f64_1, double *f64_2, double *f64_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const Path *path = p_4;
		const Cost	normal = path->total_cost, emit = Max(path->total_cost - path->startup_cost, 0.0);
		SiftAggSpec *spec = p_2;
		(*f64_1) = sift_agg_preagg_base_scan_rows(p_0, p_1, u32_0, spec, p_3);
		(*f64_0) = sift_agg_preagg_choose(p_0, p_1, u32_0, spec, (*f64_0), (*f64_1), normal, emit);
		(*f64_2) = path->startup_cost;
		(*f64_3) = emit;
		if (((*b_0) = OidIsValid(spec->derived_preagg))) {
			double		oc = Min(sift_agg_open_cost(p_0, p_1, spec, u32_0, spec->is_table), path->startup_cost);
			memcpy(u64_0, &oc, 8);
		}
	); }
SiftStatus sift_pg_f2scan_f2_unnest_open(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_7, void *p_8, int32 i32_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(sift_f2_unnest_open(p_0, p_1, p_2, p_3, p_4, p_5, i32_1, p_6, p_7, p_8));
}
SiftStatus sift_pg_f2scan_f2_unnest_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_unnest_close(p_0)); }
SiftStatus sift_pg_f2scan_f2_unnest_batch(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_unnest_batch(p_0, p_1)); }
SiftStatus sift_pg_f2scan_derived_list_mvcc_ok(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_derived_list_mvcc_ok(p_0, p_1)); }
SiftStatus sift_pg_f2scan_derived_list_unlock(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_list_unlock(p_0)); }
SiftStatus sift_pg_f2scan_agg_map_month_start_of_cell(void *p_0, void *p_1, void *p_2, bool *b_0, bool *b_1, int32 *i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_agg_map_month_start_of_cell(p_0, p_1, p_2, i32_1, b_1)); }
SiftStatus sift_pg_f2scan_agg_rdim_shift_interval(void *p_0, void *p_1, bool *b_0, uint32 u32_0, int32 i32_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_agg_rdim_shift_interval(p_0, i32_1, u32_0, p_1)); }
SiftStatus sift_pg_f2scan_agg_shift_date(void *p_0, bool *b_0, int32 i32_1, int32 *i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_agg_shift_date(i32_1, p_0, i32_2)); }
SiftStatus sift_pg_f2scan_agg_map_dim_open_rcol_expr(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void **p_5, void *p_6, void *p_7, bool *b_0, int32 *i32_1, int32 i32_2, int32 i32_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*p_5) =
					  sift_agg_map_dim_open_rcol_expr(p_0, p_1, p_2, p_3, p_4, i32_1, p_6, p_7, i32_2, i32_3, b_0));
}
SiftStatus sift_pg_f2scan_agg_pgexpr_open(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, void *p_5, int32 i32_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY((*p_4) = sift_agg_pgexpr_open(p_0, p_1, sift_agg_pgexpr_renumber(p_2, SIFT_AGG_PGX_RELID, 0, p_3),
												i32_2, p_5));
}
SiftStatus sift_pg_f2scan_agg_pgexpr_vars(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = sift_agg_pgexpr_vars(p_0, SIFT_AGG_PGX_RELID, 0, p_1)); }
SiftStatus sift_pg_f2scan_agg_pgexpr_eval(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pgexpr_eval(p_0, p_1, p_2)); }
SiftStatus sift_pg_f2scan_agg_pgexpr_item(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pgexpr_item(p_0, p_1, p_2)); }
SiftStatus sift_pg_f2scan_agg_elem_eval(void *p_0, void *p_1, void *p_2, uint32 u32_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftVec		ev[SIFT_AGG_XELEM_COLS] = {0};
		ev[0] = *(const SiftVec *) p_1;
		sift_agg_elem_eval(p_0, ev, 0, u32_0, NULL, p_2);
	); }
SiftStatus sift_pg_f2scan_un_emit_pg_pairs(void *p_0, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_emit_pg_pairs(p_0, i32_2)); }
SiftStatus sift_pg_f2scan_un_emit_arith_pairs(void *p_0, uint32 u32_0, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_emit_arith_pairs(p_0, i32_2, u32_0)); }
SiftStatus sift_pg_f2scan_f2_pred_sets_new(void **p_1, int32 i32_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_1) = sift_f2_pred_sets_new(CurrentMemoryContext, i32_2)); }
SiftStatus sift_pg_f2scan_mem_init(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_mem_init(p_0, "sift lookup validation", CurrentMemoryContext, true, SIFT_BUDGET_WORK_MEM, 1, 1)); }
SiftStatus sift_pg_f2scan_mem_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_mem_end(p_0)); }

SiftStatus f2e_stream_begin(MemoryContext caller, MemoryContext *stream, MemoryContext *part, bool *recovery, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*stream = AllocSetContextCreate(caller, "sift plan stream", ALLOCSET_SMALL_SIZES);
		*part = AllocSetContextCreate(*stream, "sift plan part", ALLOCSET_SMALL_SIZES);
		*recovery = RecoveryInProgress();
	); }

SiftStatus f2e_stream_emit(SiftPlanEmit emit, void *arg, const SiftParPlan *plan, SiftErrBuf *err) { SIFT_LEAF_TRY(emit(arg, plan)); }
SiftStatus f2e_stream_match(SiftPlanPartMatch match, const SiftPartitionEntry *entry, void *arg, bool *matched, SiftErrBuf *err) { SIFT_LEAF_TRY(*matched = match(entry, arg)); }
SiftStatus f2e_stream_visit(SiftPlanVisit visit, void *arg, SiftPlanStream *stream, const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 version, const SiftPartDesc *desc, SiftErrBuf *err) {
	SIFT_LEAF_TRY(visit(arg, stream, entry, tail, version, desc));
}
SiftStatus f2e_stream_delta(Relation rel, const SiftPartTailView *tail, uint32 part_id, uint64 version, char **data, uint32 *length, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftPartTailView tv = *tail;
		SiftColDeltaDiskReader dr = {.rel = rel, .part_id = part_id, .snap_manifest_ver = version};
		SiftColDeltaPageReader rdr = sift_col_delta_disk_reader(&dr);
		BlockNumber *dblks = NULL;
		int ndir = 0;
		if (!sift_cddir_chain_entries_cov(&tv.col_delta, &rdr, &tv.cd_entries, &tv.cd_cov,
										  &tv.ncd_cov, &tv.cd_cov_complete, &dblks, &ndir) &&
			tv.cd_entries)
		{
			StringInfoData cb;
			tv.ncd_entries = tv.col_delta.npages;
			initStringInfo(&cb);
			sift_par_cdview_append(&cb, &tv);
			if (cb.len > 0) {
				*data = cb.data;
				*length = cb.len;
			}
			else
				pfree(cb.data);
		}
		if (dblks)
			pfree(dblks);
		if (tv.cd_entries)
			pfree(tv.cd_entries);
		if (tv.cd_cov)
			pfree(tv.cd_cov);
	); }

void
f2e_stream_note(const SiftPartTailView *tail, bool matched)
{
	sift_phase_visit(sift_resource_id(col_scan_schedule, stream_partition_visits, count));
#ifdef SIFT_TESTING
	if (matched)
		sift_f2_note_plan_tail_hydration(tail);
#endif
}
typedef struct PreparedScan {
	Relation irel;
	Snapshot snap;
	F2Scan *scan_s;
	SiftF2Rel *f;
	const struct SiftScopeRouter *router;
	SiftF2KeySet *keys;
	SiftF2TimeWin *time;
	bool possible;
	bool union_keys;
	bool survey;
	bool recovery;
	int npreds;
	uint64 heard_xmin;
} PreparedScan;

SiftStatus f2e_parallel_prepare(IndexScanDesc scan, PreparedScan *prepared, SiftErrBuf *err) { SIFT_LEAF_TRY(
		F2Scan *s = scan->opaque;
		Relation rel = scan->indexRelation;
		Snapshot snap = scan->xs_snapshot ? scan->xs_snapshot : GetActiveSnapshot();
		if (!s->prepared)
			sift_f2_scan_prepare(scan, s);
		if (s->possible && !s->compiled)
			compile_preds(s, sift_col_rel(rel)->schema);
		prepared->irel = rel;
		prepared->snap = snap;
		prepared->scan_s = s;
		prepared->f = sift_f2_rel(rel);
		prepared->router = s->router;
		prepared->keys = &s->keys;
		prepared->time = &s->time;
		prepared->possible = s->possible;
		prepared->union_keys = s->union_keys != NULL;
		prepared->survey = s->survey;
		prepared->recovery = RecoveryInProgress();
		prepared->npreds = s->npreds;
		prepared->heard_xmin = sift_f2_deletes_heard(rel, scan->heapRelation, snap)
								   ? U64FromFullTransactionId(sift_vis_snap_xmin(snap))
								   : 0;
	); }

SiftStatus
f2e_parallel_spans(Relation rel, F2Scan *scan, const SiftF2Rel *metadata, const SiftPartDesc *desc,
				   uint32 part_id, int *count, uint32 **items, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		SiftF2Spans sp;
		*count = sift_f2_granule_spans(rel, sift_part_open_desc(rel, desc, part_id), metadata,
									   &scan->keys, &scan->keyplan, &sp, CurrentMemoryContext);
		if (*count > 0) {
			Size size = *count * sizeof(sp.items[0]);
			*items = memcpy(palloc(size), sp.items, size);
		}
		sift_f2_spans_release(&sp);
	); }

SiftStatus f2e_parallel_units(Relation rel, F2Scan *scan, Snapshot snapshot, const uint64 *staged, int n, F2UnitFn collect, void *arg, uint64 magic, StringInfo *shared, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftPlanSnapshot *plan = sift_f2_scan_plan_get(rel, scan);
		StringInfo sh = makeStringInfo();
		uint64 hdr[2] = {magic, (uint64) n};
		sift_plan_ensure_hydrated(rel, &plan, scan->cx);
		appendBinaryStringInfo(sh, (const char *) hdr, sizeof(hdr));
		if (n > 0)
			appendBinaryStringInfo(sh, (const char *) staged, n * sizeof(uint64));
		walk_units(rel, scan, plan, snapshot, staged, n, false, collect, arg);
		*shared = sh;
	); }

SiftStatus f2e_parallel_wanted(Relation rel, F2Scan *scan, const SiftPartitionEntry *entry, const SiftPartTailView *tail, const SiftPartDesc *desc, bool *wanted, SiftErrBuf *err) { SIFT_LEAF_TRY(
		*wanted = desc ? sift_f2_part_wanted(scan, tail, desc)
					   : sift_f2_slab_wanted(rel, scan, entry, tail);
	); }

SiftStatus f2e_parallel_append(StringInfo shared, const SiftPartTailView *tail, uint32 *offset, SiftErrBuf *err) { SIFT_LEAF_TRY(*offset = sift_par_cdview_append(shared, tail)); }
SiftStatus f2e_parallel_finish(StringInfo shared, char **data, uint32 *words, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_sb_pad8(shared);
		*data = shared->data;
		*words = shared->len / sizeof(uint64);
		pfree(shared);
	); }

SiftStatus
f2e_morsel_init(IndexScanDesc scan, SiftF2Sink sink, void *arg, const int *leaves, int n,
				void *morsel, MemoryContextCallbackFunction drop_cb, bool *recheck,
				MemoryContext *part_cx, PartCx **part, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		F2Scan *s = scan->opaque;
		MemoryContext old = MemoryContextSwitchTo(s->cx);
		sift_standby_recycled_attach();
		s->sink = sink;
		s->sink_arg = arg;
		s->sink_leaves = leaves;
		s->nsink_leaves = n;
		sift_f2_scan_prepare(scan, s);
		*recheck = s->recheck_all;
		if (!*recheck) {
			MemoryContextCallback *cb;
			if (!s->compiled)
				compile_preds(s, sift_col_rel(scan->indexRelation)->schema);
			cb = palloc0(sizeof(*cb));
			cb->func = drop_cb;
			cb->arg = morsel;
			MemoryContextRegisterResetCallback(s->cx, cb);
			s->morsel = morsel;
			*part_cx = sift_mem_allocset_exact_create(s->cx, "sift f2 morsel part");
			*part = palloc0(sizeof(PartCx));
		}
		MemoryContextSwitchTo(old);
	); }

void f2e_morsel_get(IndexScanDesc scan, void **morsel) {
	F2Scan *s = scan->opaque;
	*morsel = s->morsel;
}
void f2e_morsel_detach(SiftF2PartPin *pin, SiftF2PinSlot *slot) {
	sift_f2_pin_slot_detach(slot);
	pin->ext_holds--;
}
SiftStatus f2e_morsel_delta(SiftParCdViewRead read, void *arg, MemoryContext cx, uint32 offset, void **data, SiftErrBuf *err) { SIFT_LEAF_TRY(*data = read(arg, offset, cx)); }
typedef struct MorselContext {
	MemoryContext previous;
	SiftErrCtx error;
	SiftScanCacheStats *cache;
	Snapshot snap;
	const SiftColSchema *schema;
} MorselContext;

static void morsel_begin(IndexScanDesc scan, MorselContext *ctx) {
	F2Scan *s = scan->opaque;
	ctx->schema = sift_col_rel(scan->indexRelation)->schema;
	ctx->snap = scan->xs_snapshot ? scan->xs_snapshot : GetActiveSnapshot();
	ctx->previous = MemoryContextSwitchTo(s->cx);
	ctx->cache = s->grans ? sift_cache_stats_push(&s->grans->cache) : NULL;
}
#define MORSEL_TRY(scan, err)                                                                      \
	SiftStatus status;                                                                             \
	SIFT_HOST_TRY(err, status)                                                                     \
	{                                                                                              \
		F2Scan *s = scan->opaque;                                                                  \
		Relation rel = scan->indexRelation;                                                        \
		MorselContext ctx;                                                                         \
		morsel_begin(scan, &ctx);                                                                  \
		PG_TRY();                                                                                  \
		{                                                                                          \
			sift_errctx_push(&ctx.error, RelationGetRelid(rel));

#define MORSEL_END()                                                                               \
	sift_errctx_pop(&ctx.error);                                                                   \
	}                                                                                              \
	PG_FINALLY();                                                                                  \
	{                                                                                              \
		if (s->grans)                                                                              \
			sift_cache_stats_pop(ctx.cache);                                                       \
		MemoryContextSwitchTo(ctx.previous);                                                       \
	}                                                                                              \
	PG_END_TRY();                                                                                  \
	}                                                                                              \
	SIFT_HOST_CATCH();                                                                             \
	return status

SiftStatus f2e_morsel_pending(IndexScanDesc scan, uint64 part_id, BlockNumber head, const SiftPendDelIndex *staged, SiftPendDelIndex **pending, SiftErrBuf *err) {
	MORSEL_TRY(scan, err)
	{
		*pending = sift_f2_pending_index_head(rel, part_id, head, ctx.snap, staged);
	}
	MORSEL_END();
}
SiftStatus f2e_morsel_slab(IndexScanDesc scan, const SiftPartitionEntry *entry, const SiftPendDelIndex *pending, BlockNumber head, SiftErrBuf *err) {
	MORSEL_TRY(scan, err)
	{
		scan_slab(rel, s, sift_f2_rel(rel), ctx.schema, entry, head, pending, ctx.snap);
	}
	MORSEL_END();
}

SiftStatus
f2e_morsel_open(IndexScanDesc scan, const SiftPartDesc *desc, SiftF2PinSlot *slot, MemoryContext cx,
				const SiftPartitionEntry *entry, const SiftPartTailView *tail, PartCx *part,
				uint32 part_id, uint64 version, SiftF2PartPin **held, bool *opened, SiftErrBuf *err)
{
	MORSEL_TRY(scan, err)
	{
		sift_f2_pin_slot_attach(sift_f2_scan_pin(rel, desc, part_id), slot, held);
		(*held)->ext_holds++;
		s->part = desc;
		s->tids_unneeded = false;
		s->cands = NULL;
		F2_STAT(parts_read);
		MemoryContextSwitchTo(cx);
		*opened = part_open(rel, s, ctx.schema, entry, tail, version, *held, ctx.snap,
							PG_UINT32_MAX, part);
		MemoryContextSwitchTo(s->cx);
	}
	MORSEL_END();
}
SiftStatus f2e_morsel_span(IndexScanDesc scan, SiftF2PartPin *pin, const PartCx *part, const SiftPendDelIndex *pending, uint32 first, uint32 count, bool opened, SiftErrBuf *err) {
	MORSEL_TRY(scan, err)
	{
		if (opened)
			scan_span(rel, s, ctx.schema, pin, &part->pp, first, first + count, pending, ctx.snap);
		else if (s->grans)
			s->grans->pruned_dict += count;
	}
	MORSEL_END();
}
