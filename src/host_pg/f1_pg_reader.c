/*
 * src/host_pg/f1_pg_reader.c - PostgreSQL leaves and
 * vtables, and SQL trampolines for Format 1 readers, scans, rollups, and write buffers.
 */
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/col_f1_rs.h"
#include "core/sift_rs_ffi.h"
#include "catalog/pg_operator_d.h"
#include "storage/predicate.h"
#include "utils/relfilenumbermap.h"
#include "utils/rls.h"
#include "utils/tuplesort.h"
#include "agg/star/run.h"
#include "col/am/preds.h"
#include "col/f1/reader_int.h"
#include "col/f1/scan/int.h"
#include "col/f1/store_src.h"
#include "col/f1/wbuf/int.h"
#include "col/source_fold.h"
#include "core/maint/maint.h"
#include "core/opclass.h"
#include "core/shm/budget.h"
#include "core/shm/dsmreg.h"
#include "core/waits.h"
int64		sift_col_hf_taken, sift_col_hf_asked, sift_col_segments_opened;
bool		sift_col_wbuf_ref = true, sift_col_wbuf_key_range = true;
#ifdef SIFT_TESTING
bool		sift_test_no_heapfree = false, sift_test_hf_ignore_tombs = false, sift_test_hf_ignore_stamp = false, sift_test_col_paranoid = false, sift_test_col_open_all = false, sift_test_col_gkept_fail = false;
int			sift_test_col_read_fail = 0, sift_test_col_jitter_us = 0, sift_test_col_open_gate = 0, sift_test_col_rollup_panic = 0, sift_test_col_refresh_sleep_ms = 0, sift_cwbuf_fail_grow = 0, sift_test_wbuf_key_leaf = -2;
int64		sift_col_vet_offsets = 0;
uint64		sift_col_mem_encodes = 0, sift_col_gkept_stat[4];
void sift_col_jitter(void) {
	if (sift_test_col_jitter_us > 0)
		pg_usleep(pg_prng_uint64_range(&pg_global_prng_state, 0, sift_test_col_jitter_us));
}
#endif
#define ARENA_NAME "sift_col_wbuf_arena_4"
#define ARENA_SLOTS 256
typedef struct F1ParScan {
	const struct SiftAggSpec *spec;
	Relation	heap, index;
	ScanKey		keys;
	int			nkeys;
	const struct SiftStoreQuals *quals;
	Snapshot	snap;
	struct SiftAggScanStats *stats;
	struct SiftAggStarRun *star;
	void		(*emit) (void *, const SiftBatchSel *, SiftVec *const *, SiftVec *const *);
	void	   *emit_arg;
	MemoryContext cx;
	const void *view;
	SiftSrcFold *fold;
	SiftAggSource *src;
	SiftF1Scan	key_scan;
	SiftF1UnitSink *cube;
} F1ParScan;
typedef struct F1Morsel {
	const F1ParScan *s;
	SiftF1Range range;
	const SiftF1UnitSink *cube;
} F1Morsel;
typedef struct F1Open {
	MemoryContext cx;
	Snapshot	snap;
	const SiftF1Scan *scan;
	const SiftF1UnitSink *cube;
} F1Open;
typedef struct B3ArenaHead {
	slock_t		mutex;
	ConditionVariable rebuilt;
} B3ArenaHead;
typedef struct PieceArg {
	const ItemPointerData *tid;
	uint16		flags;
	const char *payload;
	Size		len;
	const WbufKey *key;
	bool		spans;
} PieceArg;
typedef struct B3RefFetchEnv {
	MemoryContext tmp, old, rowcxt;
	Relation	heap;
	SiftColRel *rel;
	IndexInfo  *info;
	EState	   *estate;
	ExprContext *ec;
	TupleTableSlot *slot;
	IndexFetchTableData *fetch;
	BlockNumber nblocks;
} B3RefFetchEnv;
extern uint64 sift_rs_b3_cb_u64(uint32 id, void *p0, void *p1, void *p2, uint64 a, uint64 b);
extern void sift_rs_b3_cb_void(uint32 id, void *p0, void *p1, void *p2, uint64 a, uint64 b);
extern uint64 r3_b_lookup_cache_oldest(void *ctx);
extern bool r3_b_lookup_cache_evict(void *ctx);
extern uint64 r3_b_sets_cache_oldest(void *ctx);
extern bool r3_b_sets_cache_evict(void *ctx);
extern void r3_b_arena_rebuild_release_cb(void);
extern SiftStatus sift_rs_rollup_tx_body(const void *req, const char **name_slot, void *rcx, uint64 *gen_out, bool *ok_out, SiftErrBuf *eb);
extern SiftStatus sift_rs_f1_next(SiftAggSource *, SiftAggBatch *, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_f1_open(EState *, const SiftAggInput *, const SiftAggVexpr *, bool, SiftAggSource **, SiftErrBuf *);
extern SiftStatus sift_rs_f1_source_open(MemoryContext, Snapshot, const SiftAggInput *, const SiftAggVexpr *, const SiftF1Scan *, SiftAggSource **, SiftErrBuf *);
extern SiftStatus sift_rs_b3_rollup_counters_sql(FunctionCallInfo fcinfo, Datum *out, SiftErrBuf *eb);
extern SiftStatus sift_rs_b3_rollup_queue_sql(FunctionCallInfo fcinfo, SiftErrBuf *eb);
extern SiftStatus sift_rs_b3_arena_status_sql(FunctionCallInfo fcinfo, Datum *out, SiftErrBuf *eb);
extern void sift_b3_f1_granules(SiftAggSource *, SiftAggGranCounts *);
extern void sift_b3_f1_close(SiftAggSource *);
extern bool sift_b3_f1_owns_rel(Oid, bool), sift_b3_f1_schema(Oid, bool, SiftStoreSchema *), sift_b3_f1_stats(Oid, bool, SiftStoreStats *), sift_b3_f1_leaf_holds(Oid, bool, int, int), sift_f1_src_fetch(SiftAggSource *, uint64, const AttrNumber *, int, Datum *, bool *);
static void *rollup_shared;
static bool arena_failed_pg = false;
static SiftRing written_ring;
static void r3_dict_full(const void *gctx, SiftSrcDict *self) {
	SiftColDict d = {.id = (uint64) (uintptr_t) self->id};
	sift_col_dict_full(gctx, &d);
	*self = (SiftSrcDict){.id = self->id, .n = d.n, .off = d.off, .bytes = d.bytes, .order = d.order, .octx = d.octx};
}
static uint64 gkept_cb_oldest(void *ctx pg_attribute_unused()) { return sift_rs_gkept_oldest(); }
static bool gkept_cb_evict(void *ctx pg_attribute_unused()) {
	bool		evicted = false;
	MemoryContext cx = sift_rs_gkept_evict_pick(&evicted);
	if (cx != NULL)
		sift_cache_delete_context(cx);
	return evicted;
}
static const SiftCacheKind r3_gkept_kind = {.name = "col_wbuf_orders", .oldest = gkept_cb_oldest, .evict_one = gkept_cb_evict};
static const SiftCacheKind wbuf_lookup_kind = {.name = "col_wbuf_lookup", .oldest = r3_b_lookup_cache_oldest, .evict_one = r3_b_lookup_cache_evict};
static const SiftCacheKind wbuf_sets_kind = {.name = "col_wbuf_batches", .oldest = r3_b_sets_cache_oldest, .evict_one = r3_b_sets_cache_evict};
static const SiftColDvUnit *dv_unit_cb(SiftColDv *base, const SiftColSegment *seg, uint32 u) { return (const SiftColDvUnit *) (uintptr_t) sift_rs_b3_cb_u64(2, base, (void *) seg, NULL, u, 0); }
static void vis_sb_mask(void *arg, uint32 sb, uint64 *pm) { sift_vis_sb_mask(arg, sb, pm); }
static int vis_filter_page(void *arg, BlockNumber blk, uint64 *om) { return sift_vis_filter_page(arg, blk, om); }
static void vis_stream(void *arg, BlockNumber (*next) (void *), void *nextarg, bool whole) { next ? sift_vis_stream_begin(arg, next, nextarg, whole) : sift_vis_stream_end(arg); }
static void vis_counters(void *arg, int64 *hp) { *hp = ((SiftVis *) arg)->heap_pages, ((SiftVis *) arg)->heap_pages = 0; }
static SiftAggSource *open_morsel_cb(void *arg, const SiftAggInput *in, const SiftAggVexpr *quals, const struct SiftAggBq *texts) {
	const F1Morsel *m = arg;
	SiftF1Scan	scan = m->s->key_scan;
	scan.range = &m->range, scan.texts = texts, scan.cube = m->cube, scan = sift_f1_spec_scan(&scan, m->s->spec);
	return sift_f1_source_open(m->s->cx, m->s->snap, in, quals, &scan);
}
static SiftAggSource *open_zone_cb(void *arg, const SiftAggInput *in, const SiftAggVexpr *quals, const struct SiftAggBq *texts) {
	const F1Open *o = arg;
	SiftF1Scan	scan = o->scan ? *o->scan : (SiftF1Scan){0};
	scan.cube = o->cube, scan.texts = texts;
	return sift_f1_source_open(o->cx, o->snap, in, quals, &scan);
}
static bool bound_keys_cb(int leaf, const void *arg, int64 *lo, int64 *hi, bool *null) { return sift_rs_b3_cb_u64(3, (void *) arg, lo, hi, (uint64) (int64) leaf, (uint64) (uintptr_t) null) != 0; }
static void rollup_init(SIFT_DSM_INIT_ARGS) {
	sift_rs_b3_cb_void(10, ptr, NULL, NULL, 0, 0);
	SpinLockInit((slock_t *) ptr);
}
static void worker_exit_cb(int code, Datum arg) { sift_rs_b3_cb_void(4, NULL, NULL, NULL, (uint64) code, (uint64) DatumGetObjectId(arg)); }
static void or_ovf_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page e, void *arg) { sift_rs_b3_cb_void(6, d, arg, NULL, 0, 0); }
static void set_ref_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page e, void *arg) { sift_rs_b3_cb_void(7, d, arg, NULL, 0, 0); }
static void fill_piece_cb(Page cp, Page np, Page hp, void *arg) {
	PieceArg   *a = arg;
	wbuf_put_piece(cp, a->tid, a->flags, a->payload, a->len, a->key);
	if (a->spans)
		SiftLaneHead(cp)->flags |= SIFT_WBUFPAGE_SPANS;
}
static bool has_rows_cb(Relation index, const SiftSegEntry *entry) { return sift_rs_b3_cb_u64(8, index, (void *) entry, NULL, 1, 0) != 0; }
static bool quarter_unit_cb(Relation index, const SiftSegEntry *entry) { return sift_rs_b3_cb_u64(8, index, (void *) entry, NULL, 0, 0) != 0; }
static void arena_init_cb(SIFT_DSM_INIT_ARGS) {
	sift_rs_b3_cb_void(9, ptr, NULL, NULL, sift_limit(arena_slots, ARENA_SLOTS), 0);
	SpinLockInit(&((B3ArenaHead *) ptr)->mutex);
	ConditionVariableInit(&((B3ArenaHead *) ptr)->rebuilt);
}
static void seg_init_cb(SIFT_DSM_INIT_ARGS) {}
static void arena_exit_cb(int code, Datum arg) { r3_b_arena_rebuild_release_cb(); }
SiftAggSource *sift_f1_source_open(MemoryContext parent, Snapshot snap, const SiftAggInput *in, const SiftAggVexpr *quals, const SiftF1Scan *scan) {
	SiftAggSource *r = NULL;
	SiftErrCtx	ctx;
	sift_errctx_push(&ctx, in->indexoid);
	SIFT_RS_CALL(NULL, sift_rs_f1_source_open(parent, snap, in, quals, scan, &r, &_sift_eb));
	return (sift_errctx_pop(&ctx), r);
}
static bool f1_next_tramp(SiftAggSource *base, SiftAggBatch *out) {
	SiftErrCtx	ctx;
	bool		got = false;
	sift_errctx_push(&ctx, ((SiftF1Src *) base)->in.indexoid);
	SIFT_RS_CALL(NULL, sift_rs_f1_next(base, out, &got, &_sift_eb));
	return (sift_errctx_pop(&ctx), got);
}
static SiftAggSource *f1_open_tramp(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted) {
	SiftAggSource *r = NULL;
	SiftErrCtx	ctx;
	sift_errctx_push(&ctx, in->indexoid);
	SIFT_RS_CALL(NULL, sift_rs_f1_open(estate, in, quals, sorted, &r, &_sift_eb));
	return (sift_errctx_pop(&ctx), r);
}
static const SiftStoreOps f1_store_ops = {.delta = &sift_f1_delta_ops, .name = "f1", .owns_rel = sift_b3_f1_owns_rel, .schema = sift_b3_f1_schema, .stats = sift_b3_f1_stats, .card_view = sift_f1_card_view, .card_leaf = sift_f1_card_leaf, .open = f1_open_tramp, .leaf_holds = sift_b3_f1_leaf_holds, .zone = &sift_f1_zone_ops, .dict = &sift_f1_dict_ops, .par = &sift_f1_par_ops, .order = &f1_order_ops, .preagg = &f1_preagg_ops, .jsonb = &f1_jsonb_ops, .hybrid = &f1_hybrid_ops, .conn = &sift_f1_conn_ops, .scope = &sift_f1_scope_ops};
SiftStatus sift_pg_f1_dict_get(void *dict, uint64 code, void *len, void *buf, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) ((const SiftSrcDict *) dict)->get(((const SiftSrcDict *) dict)->gctx, (uint32) code, len, buf)); }
SiftStatus sift_pg_f1_numeric_input(void *txt, void *ptr, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Datum		d = DirectFunctionCall3(numeric_in, CStringGetDatum(txt), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
	uint32		len = VARSIZE_ANY(DatumGetPointer(d));
	*out_result = (memcpy(ptr, DatumGetPointer(d), len), pfree(DatumGetPointer(d)), len));
}
SiftStatus sift_pg_f1_col_lanes_interval(int64 l0, int64 l1, int64 l2, void *ptr, SiftErrBuf *err) {
	CF_TRY(err, Interval   *p = sift_col_lanes_interval(l0, l1, l2);
	memcpy(ptr, p, sizeof(Interval));
	pfree(p));
}
SiftStatus sift_pg_f1_ctest_make(void *def, void *dict, void *ptr, void *ptr2, SiftErrBuf *err) { CF_TRY(err, sift_ctest_make(def, dict, ptr, ptr2)); }
SiftStatus sift_pg_f1_colw_alts(void *ptr, void *alt, void *npred, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (int64) sift_colw_alts(ptr, alt, npred)); }
SiftStatus sift_pg_f1_datum_get_numeric(uint64 value, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Numeric		n = DatumGetNumeric((Datum) value);
	*out_result = numeric_is_nan(n) ? 1 : !numeric_is_inf(n) ? 0 : DatumGetCString(DirectFunctionCall1(numeric_out, (Datum) value))[0] == '-' ? 3 : 2);
}
SiftStatus sift_pg_f1_col_numeric_wide_key(int64 scale, uint64 value, int64 round, void *hi, void *lo, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (int64) sift_col_numeric_wide_key((int) scale, (Datum) value, (SiftColRound) round, hi, lo)); }
SiftStatus sift_pg_f1_col_datum_values(void *def, uint64 value, void *lanes, SiftErrBuf *err) { CF_TRY(err, sift_col_datum_values(def, (Datum) value, false, lanes)); }
void sift_pg_f1_col_interval_lanes(uint64 value, void *l0, void *l1, void *l2) { sift_col_interval_lanes(DatumGetIntervalP((Datum) value), l0, l1, l2); }
SiftStatus sift_pg_f1_col_numeric_image(uint64 value, void *len, void *dscale, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_col_numeric_image((Datum) value, len, dscale)); }
SiftStatus sift_pg_f1_col_shape_test(void *def, uint64 typid, int64 op, uint64 value, void *mcxt, void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_col_shape_test(def, (Oid) typid, (int) op, (Datum) value, mcxt, ptr)); }
SiftStatus sift_pg_f1_col_shape_apply(void *unit, void *ptr, void *sel, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_col_shape_apply(unit, ptr, sel)); }
void sift_pg_f1_col_def_typid(void *desc, void *def, uint64 *out_result) { *out_result = sift_col_def_typid(desc, def); }
SiftStatus sift_pg_f1_lappend(void *list, bool flag, void *ptr, uint64 len, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) lappend(list, flag ? makeString(pnstrdup(ptr, (size_t) len)) : ptr)); }
SiftStatus sift_pg_f1_col_index_defs(void *ptr, uint64 *out_value, int64 *out_num, int64 *out_num2, void **out_ptr2, void **out_ptr3, SiftErrBuf *err) {
	CF_TRY(err, SiftColIndexMeta m = *sift_col_index_defs(ptr);
	*out_value = m.heapoid, *out_num = m.natts, *out_num2 = m.ncols, *out_ptr2 = (void *) m.cols, *out_ptr3 = RelationGetDescr((Relation) ptr));
}
SiftStatus sift_pg_f1_col_att_expr(void *ptr, int64 attno, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_col_att_expr(ptr, (int) attno)); }
SiftStatus sift_pg_f1_col_index_meta(void *ptr, void *memo, void *stats_out, int64 *out_num, void **out_ptr2, SiftErrBuf *err) {
	CF_TRY(err, SiftColIndexMeta *m = sift_col_index_meta(ptr, memo);
	*out_num = m->ncols, *out_ptr2 = (void *) m->cols;
	memcpy(stats_out, &m->stats, sizeof(SiftColIndexStats)));
}
SiftStatus sift_pg_f1_col_maint_tick(uint64 indexoid, int64 dirty_rows, SiftErrBuf *err) { CF_TRY(err, sift_col_maint_tick((Oid) indexoid, dirty_rows)); }
SiftStatus sift_pg_f1_srczone_preds(void *zones, void *mcxt, void *prune, int64 nprune, void *preds, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (int64) sift_srczone_preds(zones, mcxt, NULL, NULL, prune, (int) nprune, preds)); }
SiftStatus sift_pg_f1_col_unit_split(void *cs, void *unit, SiftErrBuf *err) { CF_TRY(err, sift_col_unit_split(cs, unit)); }
void sift_pg_f1_col_unit_bridge_may(void *unit, void *bridge, uint64 *out_result) { *out_result = sift_col_unit_bridge_may(unit, bridge); }
SiftStatus sift_pg_f1_col_unit_net_rows(void *unit, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (uint64) (int64) sift_col_unit_net_rows(unit));
}
SiftStatus sift_pg_f1_get_rel_relkind(uint64 value, bool is_table, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Oid			relid = (Oid) value;
	char		rk = get_rel_relkind(relid);
	*out_result = is_table ? ((rk == RELKIND_RELATION || rk == RELKIND_MATVIEW) && sift_f1_tbl_owns(relid))
	: (OidIsValid(sift_col_am_oid()) && get_rel_relam(relid) == sift_col_am_oid() && sift_col_index_oid_engine(relid) == SIFT_FORMAT_MAJOR && !sift_col_index_stale(relid)));
}
SiftStatus sift_pg_f1_f1_rel_close(bool flag, void *ptr, uint64 relid, bool is_table, uint64 *out_result, void **out_ptr, SiftErrBuf *err) {
	CF_TRY(err, *out_ptr = ptr;
	*out_result = (flag) ? (sift_f1_rel_close(*out_ptr), 0) : (*(SiftF1Rel *) *out_ptr = sift_f1_rel_open((Oid) relid, is_table), 0));
}
SiftStatus sift_pg_f1_table_relation_size(void *heap, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) table_relation_size(heap, MAIN_FORKNUM)); }
SiftStatus sift_pg_f1_f1_found_leaf(void *rel, void *lay, int64 attno, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_f1_found_leaf(rel, lay, (int) attno)); }
SiftStatus sift_pg_f1_offer(void *cube, void *rd, void *src, void *unit, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = ((const SiftF1UnitSink *) cube)->offer(((const SiftF1UnitSink *) cube)->arg, rd, src, unit)); }
SiftStatus sift_pg_f1_f1_src_bridge_unit(void *ptr, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	*out_result = sift_f1_src_bridge_unit(s));
}
SiftStatus sift_pg_f1_f1_src_filter_key(void *ptr, void *ptr2, void *bits, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	*out_result = sift_f1_src_filter_key(s, ptr2, bits));
}
SiftStatus sift_pg_f1_f1_src_filter_types(void *ptr, void *ptr2, uint64 types, void *bits, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	*out_result = sift_f1_src_filter_types(s, ptr2, (uint32) types, bits));
}
SiftStatus sift_pg_f1_f1_src_text_pass(void *ptr, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	*out_result = sift_f1_src_text_pass(s));
}
SiftStatus sift_pg_f1_f1_src_read_types(void *ptr, int64 num, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	sift_f1_src_read_types(s, (int) num));
}
SiftStatus sift_pg_f1_f1_src_read_presence(void *ptr, int64 num, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	sift_f1_src_read_presence(s, (int) num));
}
SiftStatus sift_pg_f1_f1_src_put_num_match(void *ptr, int64 num, uint64 value, int64 num2, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	sift_f1_src_put_num_match(s, (int) num, (uint32) value, (int) num2));
}
SiftStatus sift_pg_f1_f1_src_put_f8_int(void *ptr, int64 num, int64 num2, double value, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	sift_f1_src_put_f8_int(s, (int) num, (int) num2, value));
}
SiftStatus sift_pg_f1_f1_src_fill_docs(void *ptr, void *ptr2, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	sift_f1_src_fill_docs(s, ptr2));
}
SiftStatus sift_pg_f1_agg_vexpr_cover(void *ptr, void *ptr2, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	*out_result = (sift_agg_vexpr_cover(s->quals, &s->in, ptr2), (uint64) (int64) sift_agg_vexpr_filter(s->vctx, s->quals, ptr2, s->mask)));
}
SiftStatus sift_pg_f1_f1_src_tid_narrow(void *ptr, void *ptr2, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	*out_result = sift_f1_src_tid_narrow(s, ptr2));
}
SiftStatus sift_pg_f1_f1_src_fetch_row(void *ptr, uint64 tag, int64 num, void *values, void *attnos, void *isnull, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	{
		if (!sift_f1_src_fetch_row(s, tag))
		{ *out_result = 0; goto done; }
		for (int i = 0; i < (int) num; i++)
		((Datum *) values)[i] = slot_getattr(s->fslot, ((const AttrNumber *) attnos)[i], &((bool *) isnull)[i]);
		{ *out_result = 1; goto done; }
	}
	done: );
}
SiftStatus sift_pg_f1_source_close(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	if (s->index_fetch)
	table_index_fetch_end(s->index_fetch);
	if (s->doc_estate)
	FreeExecutorState(s->doc_estate);
	ExecDropSingleTupleTableSlot(s->fslot), sift_f1_rel_close(&s->rels);
	sift_cache_delete_context(s->cx));
}
SiftStatus sift_pg_f1_f1_src_bridge_begin(void *ptr, void *bridge, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	sift_f1_src_bridge_begin(s, bridge));
}
SiftStatus sift_pg_f1_agg_vexpr_dup(void *ptr, void *ptr2, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	*out_result = (ptr2) ? (s->quals = sift_agg_vexpr_dup(s->cx, ptr2), 0) : 0);
}
SiftStatus sift_pg_f1_source_bind(void *ptr, void *ptr2, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	{
		const SiftF1Scan *scan = ptr2;
		s->fslot = table_slot_create(s->rels.heap, NULL);
		if (!s->in.is_table)
		s->index_fetch = sift_table_index_fetch_begin(s->rels.heap);
		s->vctx = sift_vexpr_ctx_new(s->cx);
		if (scan->keep == NULL && s->tid_range)
		s->rd->select(s->src, sift_f1_src_tid_pages(s));
		{ sift_f1_src_bind_tests(s, scan); goto done; }
	}
	done: );
}
SiftStatus sift_pg_f1_col_nan_numeric(bool is_nan, int64 scale, int64 num, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (is_nan ? sift_col_nan_numeric() : sift_col_key_numeric((int) scale, num))); }
SiftStatus sift_pg_f1_cstring_to_text_with_len(void *ptr, uint64 len, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) PointerGetDatum(cstring_to_text_with_len(ptr, (int) len))); }
SiftStatus sift_pg_f1_srcfold_range(bool flag, void *quals, int64 set, int64 idx, void *bound, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (int64) (flag ? sift_srcfold_range(quals, (int) set, (int) idx, bound) : sift_srcfold_bounds(quals, bound))); }
SiftStatus sift_pg_f1_reader_open(void *ptr, void *heap, void *ptr2, void *snap, void *cx, void *view, void **out_result, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	*out_result = (void *) rd->open(heap, ptr2, snap, cx, view));
}
SiftStatus sift_pg_f1_reader_view_export(void *ptr, void *src, void *buf, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	rd->view_export(src, buf));
}
SiftStatus sift_pg_f1_reader_close(void *ptr, void *src, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	rd->close(src));
}
SiftStatus sift_pg_f1_reader_nsb(void *ptr, void *src, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	*out_result = rd->nsb(src));
}
SiftStatus sift_pg_f1_reader_begin(void *ptr, void *src, uint64 sb_lo, uint64 sb_hi, void *prune, int64 nprune, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	rd->begin(src, (uint32) sb_lo, (uint32) sb_hi, prune, (int) nprune));
}
SiftStatus sift_pg_f1_reader_next(void *ptr, void *src, void *unit, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	*out_result = rd->next(src, unit));
}
SiftStatus sift_pg_f1_reader_zone(void *ptr, void *src, void *unit, int64 leaf, void *ptr2, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	rd->zone(src, unit, (int) leaf, ptr2));
}
SiftStatus sift_pg_f1_reader_layout(void *ptr, void *rel, void **out_result, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	*out_result = (void *) rd->layout(rel));
}
SiftStatus sift_pg_f1_reader_stats(void *ptr, void *rel, void *st_out, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	rd->stats(rel, st_out));
}
SiftStatus sift_pg_f1_reader_pruned(void *ptr, void *src, void *ptr2, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	rd->pruned(src, ptr2));
}
SiftStatus sift_pg_f1_reader_split(void *ptr, void *src, void *unit, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	rd->split(src, unit));
}
SiftStatus sift_pg_f1_reader_vet_needed(void *ptr, void *src, void *unit, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	*out_result = rd->vet_needed(src, unit));
}
SiftStatus sift_pg_f1_reader_read(void *ptr, void *src, void *unit, int64 leaf, void *vec, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	rd->read(src, unit, (int) leaf, vec));
}
SiftStatus sift_pg_f1_reader_tids(void *ptr, void *src, void *unit, void *ords, int64 num, void *ptr2, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	rd->tids(src, unit, ords, (int) num, ptr2));
}
SiftStatus sift_pg_f1_reader_filter_types(void *ptr, void *src, void *unit, int64 leaf, uint64 types, void *bits, void *known, SiftErrBuf *err) {
	CF_TRY(err, const SiftF1ReaderOps *rd = ptr;
	rd->filter_types(src, unit, (int) leaf, (uint32) types, bits, known));
}
SiftStatus sift_pg_f1_equal(void *path, void *lpath, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = equal(list_copy_head(path, list_length(path) - 1), lpath)); }
SiftStatus sift_pg_f1_datum_get_jsonb_p(uint64 doc, void *path, void *cx, void *pay, void *plen, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Jsonb	   *jb = DatumGetJsonbP((Datum) doc);
	*out_result = sift_agg_json_payload_member((const char *) jb, VARSIZE(jb), path, cx, pay, plen));
}
SiftStatus sift_pg_f1_agg_json_exception_raise(bool flag, uint64 typid, bool jsonb_cast, void *pay, uint64 plen, void *cx, void *ptr, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = flag ? (sift_agg_json_exception_raise((Oid) typid, jsonb_cast, pay, (uint32) plen, cx), 0)
	: (uint64) (int64) sift_agg_json_exception_read((Oid) typid, jsonb_cast, pay, (uint32) plen, cx, ptr));
}
SiftStatus sift_pg_f1_fold_begin(void *ptr, uint64 nview, void *ptr2, SiftErrBuf *err) {
	CF_TRY(err, F1ParScan  *s = ptr;
	{
		const bool	is_table = s->index == NULL;
		SiftSrcFoldArgs a = {.spec = s->spec, .stats = s->stats, .star = s->star, .emit = s->emit, .emit_arg = s->emit_arg, .host = is_table ? s->heap : s->index, .is_table = is_table, .quals = is_table ? s->quals->clauses : sift_srcfold_scankey_quals(s->index, s->keys, s->nkeys), .estate = is_table ? s->quals->estate : NULL};
		const SiftF1Scan ks = sift_f1_spec_scan(&s->key_scan, s->spec);
		s->view = nview > 0 ? ptr2 : NULL, s->fold = sift_srcfold_new(&a, sift_mem_allocset_create(s->cx, "sift f1 parallel fold"));
		s->cube = s->star != NULL ? NULL : sift_f1_cube_begin(&(SiftSrcFoldArgs){.spec = a.spec, .stats = a.stats, .host = a.host, .is_table = is_table, .quals = a.quals, .estate = a.estate}, &ks, s->cx);
	});
}
SiftStatus sift_pg_f1_fold_range(void *ptr, uint64 first, uint64 value, void *into, SiftErrBuf *err) {
	CF_TRY(err, F1ParScan  *s = ptr;
	{
		F1Morsel	m = {.s = s, .range = {.view = s->view, .sb_lo = (uint32) first, .sb_hi = (uint32) first + (uint32) value}, .cube = into ? s->cube : NULL};
		if (!sift_srcfold_joins_none(s->fold)) {
			if (m.cube)
			sift_f1_cube_set_group(s->cube, into);
			sift_srcfold_set_into(s->fold, into);
			if (s->src == NULL)
			s->src = sift_srcfold_open(s->fold, open_morsel_cb, &m);
			else
			sift_f1_source_range(s->src, &m.range, m.cube);
			sift_srcfold_drain(s->fold, s->src);
		}
	});
}
SiftStatus sift_pg_f1_fold_unmatched(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, F1ParScan  *s = ptr;
	sift_srcfold_unmatched(s->fold));
}
SiftStatus sift_pg_f1_fold_close(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, F1ParScan  *s = ptr;
	{
		if (s->src)
		s->src->close(s->src);
		sift_cache_delete_context(s->cx);
	});
}
SiftStatus sift_pg_f1_parallel_open(void *cx, void *heap, void *indexqual, void **out_result, SiftErrBuf *err) {
	CF_TRY(err, MemoryContext old = MemoryContextSwitchTo(cx);
	struct SiftStoreQuals *q = palloc0(sizeof(struct SiftStoreQuals));
	q->clauses = sift_srcfold_heap_quals(heap, indexqual);
	MemoryContextSwitchTo(old);
	*out_result = (void *) q);
}
SiftStatus sift_pg_f1_parallel_context(void *args, bool flag, SiftErrBuf *err) {
	CF_TRY(err, void	  **a = args;
	bool		(*nc) (void *, const struct SiftTidBridge **) = a[9];
	SiftSrcFoldArgs fa = {.spec = a[0], .group = a[1], .stats = a[5], .star = a[6], .host = a[2], .is_table = flag, .quals = a[3], .estate = a[4]};
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 zone scan");
	SiftF1Scan	scan = sift_f1_spec_scan(a[8], a[0]);
	F1Open		o = {.cx = cx, .snap = a[7], .scan = &scan, .cube = nc == NULL ? sift_f1_range_count_begin(&fa, &scan, cx, sift_f1_dict_count_begin(&fa, &scan, cx, sift_f1_ktab_begin(&fa, cx, sift_f1_cube_begin(&fa, &scan, cx)))) : NULL};
	SiftSrcFold *f = sift_srcfold_new(&fa, sift_mem_allocset_create(cx, "sift f1 zone fold"));
	const struct SiftTidBridge *bridge = NULL;
	if (nc == NULL)
	sift_srcfold_run(f, open_zone_cb, &o);
	while (nc != NULL && nc(a[10], &bridge)) {
		sift_srcfold_count_chunk(a[5], bridge);
		scan.bridge = bridge;
		sift_srcfold_run(f, open_zone_cb, &o);
	}
	sift_srcfold_finish(f);
	MemoryContextDelete(cx));
}
SiftStatus sift_pg_f1_parallel_quals(void *ptr, void *keys, int64 nkeys, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_srcfold_scankey_quals(ptr, keys, (int) nkeys)); }
SiftStatus sift_pg_f1_parallel_scan(void *ptr, void *ptr2, void *cohort, void *ptr3, void *ptr4, void *heap, uint64 keys, int64 nkeys, SiftErrBuf *err) {
	CF_TRY(err, MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 zone arms");
	F1Open		o = {.cx = cx, .snap = ptr, .scan = ptr2};
	sift_srcfold_arms(cohort, ptr3, &(SiftSrcFoldArgs){.host = ptr4 ? ptr4 : heap, .is_table = ptr4 == NULL, .quals = ptr4 ? sift_srcfold_scankey_quals(ptr4, (ScanKey) (uintptr_t) keys, (int) nkeys) : NIL}, open_zone_cb, &o);
	MemoryContextDelete(cx));
}
SiftStatus sift_pg_f1_get_collation_isdeterministic(uint64 collid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = get_collation_isdeterministic((Oid) collid)); }
SiftStatus sift_pg_f1_deconstruct_array_builtin(uint64 arg, void *vals, void *nulls, void *ptr, SiftErrBuf *err) { CF_TRY(err, deconstruct_array_builtin(DatumGetArrayTypeP((Datum) arg), TEXTOID, vals, nulls, ptr)); }
SiftStatus sift_pg_f1_datum_get_text_pp(uint64 value, void **out_ptr, uint64 *out_value2, SiftErrBuf *err) {
	CF_TRY(err, const text *t = DatumGetTextPP((Datum) value);
	*out_ptr = (void *) VARDATA_ANY(t), *out_value2 = VARSIZE_ANY_EXHDR(t));
}
SiftStatus sift_pg_f1_text_datum_get_cstring(uint64 value, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) TextDatumGetCString((Datum) value)); }
SiftStatus sift_pg_f1_key_leaf(uint64 indexoid, int64 attno, void *name, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (int64) f1_jsonb_ops.key_leaf((Oid) indexoid, false, (AttrNumber) attno, list_make1(makeString(name)))); }
SiftStatus sift_pg_f1_agg_star_attr_pushes(void *star, void *att, void *push, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, int			key[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const SiftAggXDim *xdim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const SiftStarDim *dim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	*out_result = (uint64) (int64) sift_agg_star_attr_pushes(star, att, xdim, dim, key, push));
}
SiftStatus sift_pg_f1_expr_type_info(void *ptr, uint64 *out_value, int64 *out_num, SiftErrBuf *err) { CF_TRY(err, *out_value = getBaseType(exprType(ptr)), *out_num = exprTypmod(ptr)); }
SiftStatus sift_pg_f1_get_base_type(uint64 typid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = getBaseType((Oid) typid)); }
SiftStatus sift_pg_f1_get_typtype(uint64 typid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (unsigned char) get_typtype((Oid) typid)); }
SiftStatus sift_pg_f1_get_typlenbyval(uint64 typid, void *typlen, void *typbyval, SiftErrBuf *err) { CF_TRY(err, get_typlenbyval((Oid) typid, typlen, typbyval)); }
SiftStatus sift_pg_f1_get_attname(uint64 relid, int64 attno, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) get_attname((Oid) relid, (AttrNumber) attno, false)); }
SiftStatus sift_pg_f1_default_btree_opclass(uint64 typid, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Oid			opc = OidIsValid((Oid) typid) ? sift_default_btree_opclass((Oid) typid) : InvalidOid;
	*out_result = OidIsValid(opc) ? get_opclass_family(opc) : InvalidOid);
}
SiftStatus sift_pg_f1_delta_open(void *ptr, void *range, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	f1_store_ops.delta->open(&s->delta, range));
}
SiftStatus sift_pg_f1_delta_next(void *ptr, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	*out_result = (f1_store_ops.delta->next(&s->delta) != NULL));
}
SiftStatus sift_pg_f1_delta_changes(void *ptr, uint64 sb, void **out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	*out_result = (void *) f1_store_ops.delta->changes(s, (uint32) sb));
}
SiftStatus sift_pg_f1_delta_close(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	f1_store_ops.delta->close(&s->delta));
}
SiftStatus sift_pg_f1_reader_col_key_range_by(void *ptr, void *ptr2, void *keys_out, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_col_key_range_by(ptr, bound_keys_cb, ptr2, keys_out)); }
SiftStatus sift_pg_f1_col_or_consts(void *ptr, uint64 *out_result, uint64 *out_value, void **out_ptr2, int64 *out_num, int64 *out_num2, uint64 *out_value2, SiftErrBuf *err) {
	CF_TRY(err, Oid			opno = InvalidOid;
	Datum	   *vals = NULL;
	int			nvals = 0;
	const Var  *v = sift_col_or_consts(ptr, &opno, &vals, &nvals);
	*out_result = (*out_value = opno, *out_ptr2 = vals, *out_num = nvals, *out_num2 = v ? v->varattno : 0, *out_value2 = v ? v->vartype : InvalidOid, (uint64) (uintptr_t) v));
}
SiftStatus sift_pg_f1_f1_att_leaf(void *lay, int64 col, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_f1_att_leaf(lay, (int) col)); }
SiftStatus sift_pg_f1_col_shape_op(void *def, uint64 opno, void *ptr, int64 col, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (int64) sift_col_shape_op(def, get_op_opfamily_strategy((Oid) opno, ((Relation) ptr)->rd_opfamily[(int) col]))); }
SiftStatus sift_pg_f1_rollup_register(uint64 size_of, void **out_result, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, sift_shm_register_before_exit(worker_exit_cb, ObjectIdGetDatum(MyDatabaseId)), *out_value = MyDatabaseId;
	if (rollup_shared == NULL)
	rollup_shared = sift_dsm_try("pg_sift_col_rollup", (Size) size_of, rollup_init);
	if (rollup_shared == NULL)
	ereport(LOG, (errmsg("sift: the rollup refresh worker has no queue to serve: %s", sift_dsm_why())));
	*out_result = (void *) rollup_shared);
}
SiftStatus sift_pg_f1_dsm_join(uint64 size_of, void **out_result, SiftErrBuf *err) {
	CF_TRY(err, if (rollup_shared == NULL)
	rollup_shared = sift_dsm_join("pg_sift_col_rollup", (Size) size_of, rollup_init);
	*out_result = (void *) rollup_shared);
}
SiftStatus sift_pg_f1_rollup_transaction(uint64 value, void *ptr, uint64 *out_result, bool *out_flag, bool *out_flag2, uint64 *out_value2, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		MemoryContext cx = CurrentMemoryContext, rcx = AllocSetContextCreate(cx, "sift rollup request", ALLOCSET_SMALL_SIZES);
		char		oid[16];
		uint64		gen = 0;
		bool		ok = false, failed = false;
		snprintf(oid, sizeof(oid), "%u", (Oid) value);
		const char *volatile name = MemoryContextStrdup(rcx, oid);
		PG_TRY();
		{
			const char *nm = name;
			SIFT_RS_CALL(NULL, sift_rs_rollup_tx_body(ptr, &nm, rcx, &gen, &ok, &_sift_eb));
			name = nm;
		}
		PG_CATCH();
		{
			sift_maint_worker_failed("sift_col", (Oid) value, name, rcx);
			failed = true;
		}
		PG_END_TRY();
		MemoryContextSwitchTo(cx);
		MemoryContextDelete(rcx);
		*out_result = (*out_flag = ok, *out_flag2 = failed, *out_value2 = gen, 0);
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_col_choices_say(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_col_choices_say(NULL, ptr, SIFT_CHOICE_CAP, false)); }
SiftStatus sift_pg_f1_col_pagg_hash(void *ptr, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_col_pagg_hash(ptr)); }
SiftStatus sift_pg_f1_cstring_to_text(void *ptr, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) PointerGetDatum(cstring_to_text(ptr))); }
SiftStatus sift_pg_f1_check_maintain(uint64 relid, SiftErrBuf *err) { CF_TRY(err, sift_check_maintain((Oid) relid)); }
SiftStatus sift_pg_f1_reader_check_for_interrupts(SiftErrBuf *err) { CF_TRY(err, CHECK_FOR_INTERRUPTS()); }
SiftStatus sift_pg_f1_col_log(void *src, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_col_log(src)); }
SiftStatus sift_pg_f1_sb_mask(void *vis, uint64 sb, void *mask, SiftErrBuf *err) {
	CF_TRY(err, const SiftColVisibility *v = vis;
	v->sb_mask(v->arg, (uint32) sb, mask));
}
SiftStatus sift_pg_f1_filter_page(void *ptr, uint64 blk, void *om, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, const SiftColVisibility *v = ptr;
	*out_result = (uint64) (int64) v->filter_page(v->arg, (BlockNumber) blk, om));
}
SiftStatus sift_pg_f1_stream(void *ptr, void *next, void *nextarg, bool whole, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, const SiftColVisibility *v = ptr;
	*out_result = v->stream ? (v->stream(v->arg, next, nextarg, whole), 0) : 0);
}
SiftStatus sift_pg_f1_counters(void *ptr, void *hp, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, const SiftColVisibility *v = ptr;
	*out_result = v->counters ? (v->counters(v->arg, hp), 0) : 0);
}
SiftStatus sift_pg_f1_vis_end(void *src_p, SiftErrBuf *err) { CF_TRY(err, sift_vis_end(&((SiftColSource *) src_p)->vis)); }
SiftStatus sift_pg_f1_bitmap_insert(void *cx, void *ptr, int64 num, void **out_result, SiftErrBuf *err) {
	CF_TRY(err, MemoryContext old = MemoryContextSwitchTo(cx);
	void	   *r = bms_add_member((Bitmapset *) ptr, (int) num);
	MemoryContextSwitchTo(old);
	*out_result = (void *) r);
}
SiftStatus sift_pg_f1_ccodes_below(void *codes, uint64 value, uint64 limit, SiftErrBuf *err) { CF_TRY(err, sift_ccodes_below(codes, (uint32) value, (uint32) limit)); }
SiftStatus sift_pg_f1_cdict_match(void *ptr, int64 op, void *c_val, void *lut, SiftErrBuf *err) { CF_TRY(err, sift_cdict_match(ptr, (SiftColOp) op, c_val, 1, lut)); }
SiftStatus sift_pg_f1_cgord_str_order(void *ptr, uint64 alen, void *ptr2, uint64 blen, uint64 collid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (int64) sift_cgord_str_order(ptr, (uint32) alen, ptr2, (uint32) blen, (uint32) collid)); }
SiftStatus sift_pg_f1_cseg_decode_unit_leaves(void *seg, uint64 value, void *want, void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_cseg_decode_unit_leaves(seg, (uint32) value, want, ptr)); }
SiftStatus sift_pg_f1_cache_create_context_in(void *parent, void *name, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_cache_create_context_in(parent, name)); }
SiftStatus sift_pg_f1_pg_class_aclcheck(void *ptr, uint64 flags, SiftErrBuf *err) {
	CF_TRY(err, Relation	heap = ptr;
	Oid			relid = RelationGetRelid(heap);
	if (!((uint32) flags & SIFT_COLO_NOACL) && pg_class_aclcheck(relid, GetUserId(), ACL_SELECT) != ACLCHECK_OK)
	aclcheck_error(ACLCHECK_NO_PRIV, OBJECT_TABLE, RelationGetRelationName(heap));
	if (check_enable_rls(relid, InvalidOid, true) == RLS_ENABLED)
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col indexes cannot be used on table \"%s\", which has row-level security", RelationGetRelationName(heap)), errhint("Run the statement as the table owner or as a role with BYPASSRLS; the normal plan applies the policies."))));
}
SiftStatus sift_pg_f1_test_read_fail(int64 col, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		if (sift_test_col_read_fail > 0 && --sift_test_col_read_fail == 0)
		ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("sift test: the read of leaf %d failed", (int) col)));
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_test_order_fail(SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		if (sift_test_col_gkept_fail)
		elog(ERROR, "kept order of the write buffer: injected failure before the order takes its new arrays"); /* check-errors: allow */
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_open_gate(SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		SIFT_COL_OPEN_GATE();
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_paranoid_read(void *ptr, void *ptr2, uint64 blk, uint64 off, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef SIFT_TESTING
		{
			SiftColSource *src = ptr;
			const ColUnit *cu = ptr2;
			Buffer		buf = ReadBuffer(src->heap, (BlockNumber) blk);
			Page		page;
			ItemId		lp;
			LockBuffer(buf, BUFFER_LOCK_SHARE);
			page = BufferGetPage(buf);
			lp = (OffsetNumber) off <= PageGetMaxOffsetNumber(page) ? PageGetItemId(page, (OffsetNumber) off) : NULL;
			if (lp && ItemIdIsNormal(lp)) {
				HeapTupleHeader th = (HeapTupleHeader) PageGetItem(page, lp);
				elog(LOG, "sift_col paranoid: (%u,%u) %s unit sb %u gen %llu: tuple xmin %u xmax %u infomask %x ctid (%u,%u); snapshot %u:%u; page all-visible flag %d", (uint32) blk, (uint32) off, cu->lane ? "lane" : "stored", cu->sb, cu->seg ? (unsigned long long) cu->seg->entry.gen : 0ULL, HeapTupleHeaderGetRawXmin(th), HeapTupleHeaderGetRawXmax(th), th->t_infomask, ItemPointerGetBlockNumber(&th->t_ctid), ItemPointerGetOffsetNumber(&th->t_ctid), src->snap->xmin, src->snap->xmax, PageIsAllVisible(page));
			} else
			elog(LOG, "sift_col paranoid: (%u,%u) %s unit sb %u gen %llu: line pointer %s; snapshot %u:%u; page all-visible flag %d", (uint32) blk, (uint32) off, cu->lane ? "lane" : "stored", cu->sb, cu->seg ? (unsigned long long) cu->seg->entry.gen : 0ULL, !lp ? "past the page" : ItemIdIsDead(lp) ? "dead" : ItemIdIsRedirected(lp) ? "redirect" : "unused", src->snap->xmin, src->snap->xmax, PageIsAllVisible(page));
			UnlockReleaseBuffer(buf);
		}
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_memory_context_alloc_aligned(void *ptr, void *ptr2, void *store, uint64 value, void *ptr3, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftColSource *src = MemoryContextAllocAligned(ptr, sizeof(SiftColSource), 128, 0);
	*out_result = (memset(src, 0, offsetof(SiftColSource, tests)), (src->heap = ptr2, src->index = store, src->mcxt = ptr, src->flags = (uint32) value, src->schema = ptr3, src->arena = AllocSetContextCreate(ptr, "sift_col arena", ALLOCSET_START_SMALL_SIZES), src->scan = AllocSetContextCreate(ptr, "sift_col scan", ALLOCSET_START_SMALL_SIZES), (uint64) (uintptr_t) src)));
}
SiftStatus sift_pg_f1_predicate_lock_relation(void *heap, void *snapshot, SiftErrBuf *err) { CF_TRY(err, PredicateLockRelation(heap, snapshot)); }
SiftStatus sift_pg_f1_lane_layout_error(bool flag, void *src, uint64 value, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, if (flag)
	sift_lane_layout_error(src, "column definitions");
	*out_result = sift_dir_layout_differs(src, (uint32) value));
}
SiftStatus sift_pg_f1_scope_relation_index(int64 hop, void *heap, void *idx, void *spec, uint64 *out_result, void **out_ptr, int64 *out_num, int64 *out_num2, SiftErrBuf *err) {
	CF_TRY(err, Relation	rel = NULL;
	AttrNumber	a = 0, b = 0;
	Oid			bt = hop == 0 ? sift_scope_relation_index(heap, idx, spec, &rel, &a, &b) : sift_scope_hop_index(heap, idx, spec, (int) hop, &rel, &a, &b);
	*out_result = (*out_ptr = rel, *out_num = a, *out_num2 = b, bt));
}
SiftStatus sift_pg_f1_keymap_transient(void *ps, int64 num, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_keymap_transient(ps, (AttrNumber) num)); }
SiftStatus sift_pg_f1_reader_keymap_release(bool flag, void *ps, SiftErrBuf *err) { CF_TRY(err, flag ? sift_keymap_release(ps) : sift_keymap_hold(ps)); }
SiftStatus sift_pg_f1_scope_specs(void *ptr, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_scope_specs(ptr)); }
SiftStatus sift_pg_f1_register_snapshot(void *snapshot, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) RegisterSnapshot(snapshot)); }
SiftStatus sift_pg_f1_quarantine_net(void *ptr, uint64 meta_flags, SiftErrBuf *err) { CF_TRY(err, sift_quarantine_net(ptr, (uint32) meta_flags)); }
SiftStatus sift_pg_f1_cache_create_context(void *name, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_cache_create_context(name)); }
SiftStatus sift_pg_f1_reader_search_sys_cache_exists1(uint64 db, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = SearchSysCacheExists1(DATABASEOID, ObjectIdGetDatum((Oid) db))); }
SiftStatus sift_pg_f1_invariant(const char *msg, SiftErrBuf *err) { CF_TRY(err, SIFT_INVARIANT(false, "%s", msg)); }
SiftStatus sift_pg_f1_corrupt(const char *msg, SiftErrBuf *err) { CF_TRY(err, corrupt("%s", msg)); }
SiftStatus sift_pg_f1_damage_data(const char *msg, Relation index, SiftErrBuf *err) { CF_TRY(err, SIFT_DAMAGE_DATA(index, errmsg("%s", msg))); }
SiftStatus sift_pg_f1_damage_relation(const char *msg, Relation index, const char *hint, SiftErrBuf *err) { CF_TRY(err, SIFT_DAMAGE_INDEX(index, errmsg("%s", msg), errhint("%s", hint))); }
SiftStatus sift_pg_f1_buffer_relation(void *ptr, void *hint_out, uint64 *out_result, void **out_ptr2, void **out_hint_out, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		*out_hint_out = hint_out;
		const SiftColRel *r = sift_col_rel(ptr); /* check-memory: allow no lock or catalog read before last use */
		*out_result = (*out_ptr2 = (void *) r->schema, *(SiftCWbufHint *) *out_hint_out = r->f1->hint, 0);
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_cache_invalidate_relcache_by_relid(uint64 value, SiftErrBuf *err) {
	CF_TRY(err, Oid			heapoid = (Oid) value;
	SharedInvalidationMessage msg = {.rc = {.id = SHAREDINVALRELCACHE_ID, .dbId = MyDatabaseId, .relId = heapoid}};
	CacheInvalidateRelcacheByRelid(heapoid), SendSharedInvalidMessages(&msg, 1));
}
SiftStatus sift_pg_f1_lane_update(void *ptr, void *ptr2, SiftErrBuf *err) { CF_TRY(err, sift_dir_update(ptr, &(SiftDirChange){.fn = or_ovf_cb, .arg = ptr2, .extra = InvalidBuffer})); }
SiftStatus sift_pg_f1_lane_publish(void *ptr, void *ptr2, SiftErrBuf *err) { CF_TRY(err, sift_dir_update(ptr, &(SiftDirChange){.fn = set_ref_cb, .arg = ptr2, .extra = InvalidBuffer})); }
SiftStatus sift_pg_f1_lane_lock_tail(void *ptr, uint64 seg_gen, void *tails, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, int			lane = 0;
	Buffer		buf = sift_lane_lock_tail(ptr, seg_gen, tails, SIFT_LANES, &lane);
	*out_result = (*out_num = lane, (uint64) (int64) buf));
}
SiftStatus sift_pg_f1_page_edit_begin(int64 cur_buf, uint64 hs, bool flag, void *ptr, void *ptr2, void *payloads, void *ptr3, void *ptr4, int64 num, bool has_keys, void *ptr5, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, SiftPageEdit ed;
	Buffer		buf = (Buffer) cur_buf;
	sift_page_edit_begin(&ed, buf, SIFT_PAGE_DATA_OFFSET + (Size) hs);
	if (flag) {
		const ItemPointerData *tids = ptr;
		const uint16 *flags = ptr2;
		const char *const *pays = payloads;
		const Size *lens = ptr3;
		const WbufKey *keys = ptr4;
		for (int i = 0; i < (int) num; i++)
		wbuf_put_piece(ed.page, &tids[i], flags[i], pays[i], lens[i], has_keys ? &keys[i] : NULL);
	} else {
		PieceArg   *pa = ptr;
		wbuf_put_piece(ed.page, pa->tid, pa->flags, pa->payload, pa->len, pa->key);
	}
	sift_page_edit_end(ptr5, &ed, 1), *out_value = BufferGetBlockNumber(buf);
	UnlockReleaseBuffer(buf));
}
SiftStatus sift_pg_f1_lane_grow(void *ptr, uint64 hr, uint64 value, int64 lane, int64 cur_buf, uint64 hs, uint64 limit, bool place, void *pa, uint64 *out_result, bool *out_flag, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		bool		crossed = false;
		Buffer		cur = sift_lane_grow(ptr, hr, (BlockNumber) value, (int) lane, (Buffer) cur_buf, (Size) hs, (uint32) limit, place ? fill_piece_cb : NULL, pa, &crossed);
#ifdef SIFT_TESTING
		if (sift_cwbuf_fail_grow > 0 && --sift_cwbuf_fail_grow == 0)
		elog(ERROR, "sift_col write buffer: injected failure after a page link"); /* check-errors: allow */
#endif
		*out_result = (*out_flag = crossed, (uint64) (int64) cur);
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_lane_seal(void *ptr, bool force, uint64 hs, uint64 format, uint64 limit, bool quarter, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_lane_seal(ptr, force, (Size) hs, (uint16) format, SIFT_SEG_ROOTS_NOW, (uint32) limit, quarter ? quarter_unit_cb : has_rows_cb)); }
SiftStatus sift_pg_f1_lane_rotate(void *ptr, uint64 hs, uint64 format, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_lane_rotate(ptr, (Size) hs, (uint16) format, SIFT_SEG_ROOTS_NOW)); }
SiftStatus sift_pg_f1_lane_read_locked(void *ptr, uint64 blk, uint64 seg_gen, void *page_copy, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Buffer		buf = sift_lane_read_locked(ptr, (BlockNumber) blk, SIFT_BUF_LOCK_SHARE);
	sift_store_check_page(ptr, buf, SIFT_PT_WBUFDATA, seg_gen);
	memcpy(page_copy, BufferGetPage(buf), BLCKSZ), *out_value = PageGetLSN(BufferGetPage(buf));
	UnlockReleaseBuffer(buf));
}
SiftStatus sift_pg_f1_fetch_begin(void *ptr, void *env, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Relation	index = ptr;
	B3RefFetchEnv *e = env;
	*e = (B3RefFetchEnv){.tmp = AllocSetContextCreate(CurrentMemoryContext, "sift col write buffer refs", ALLOCSET_DEFAULT_SIZES)};
	*out_result = (e->old = MemoryContextSwitchTo(e->tmp), e->rowcxt = sift_mem_allocset_create(e->tmp, "sift col write buffer ref row"), e->heap = table_open(index->rd_index->indrelid, AccessShareLock), e->rel = sift_col_rel_private(index, e->tmp), e->info = BuildIndexInfo(index), e->estate = CreateExecutorState(), e->ec = GetPerTupleExprContext(e->estate), e->slot = table_slot_create(e->heap, NULL), e->fetch = sift_table_index_fetch_begin(e->heap), e->nblocks = RelationGetNumberOfBlocks(e->heap), (uint64) (uintptr_t) e->rel->schema));
}
SiftStatus sift_pg_f1_fetch_tuple(void *env, void *ptr, uint64 value, void *row, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, B3RefFetchEnv *e = env;
	ItemPointerData t = *(const ItemPointerData *) ptr;
	TransactionId xmin = (TransactionId) value;
	bool		again = false, dead = false;
	int			what = 1;
	if (ItemPointerGetBlockNumber(&t) < e->nblocks && table_index_fetch_tuple(e->fetch, &t, SnapshotAny, e->slot, &again, &dead)) {
		bool		root = ItemPointerGetOffsetNumber(&t) == ItemPointerGetOffsetNumber((const ItemPointerData *) ptr);
		bool		sf;
		HeapTupleHeader th = ExecFetchSlotHeapTuple(e->slot, false, &sf)->t_data;
		what = !root ? 0 : HeapTupleHeaderXminFrozen(th) ? (GlobalVisCheckRemovableXid(e->heap, xmin) ? 0 : 2) : (TransactionIdEquals(HeapTupleHeaderGetRawXmin(th), xmin) ? 0 : 1);
	}
	if (what == 0) {
		Datum		values[INDEX_MAX_KEYS];
		bool		isnull[INDEX_MAX_KEYS];
		e->ec->ecxt_scantuple = e->slot, FormIndexDatum(e->info, e->slot, e->estate, values, isnull), sift_col_make_row(e->rel, ptr, values, isnull, row, e->rowcxt);
	}
	*out_result = (uint64) (int64) what);
}
SiftStatus sift_pg_f1_fetch_reset(void *env, SiftErrBuf *err) {
	CF_TRY(err, ResetPerTupleExprContext(((B3RefFetchEnv *) env)->estate);
	MemoryContextReset(((B3RefFetchEnv *) env)->rowcxt));
}
SiftStatus sift_pg_f1_fetch_end(void *env, SiftErrBuf *err) {
	CF_TRY(err, B3RefFetchEnv *e = env;
	table_index_fetch_end(e->fetch), ExecDropSingleTupleTableSlot(e->slot), FreeExecutorState(e->estate), table_close(e->heap, AccessShareLock);
	MemoryContextSwitchTo(e->old);
	sift_cache_delete_context(e->tmp));
}
SiftStatus sift_pg_f1_tuplesort_begin_datum(int64 budget_kb, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, (int) budget_kb, NULL, TUPLESORT_RANDOMACCESS)); }
SiftStatus sift_pg_f1_sort_datum_put(uint64 len, void *rec, void *ts, SiftErrBuf *err) {
	CF_TRY(err, bytea	   *d = palloc(VARHDRSZ + (Size) len);
	SET_VARSIZE(d, VARHDRSZ + (Size) len), memcpy(VARDATA(d), rec, (Size) len), tuplesort_putdatum(ts, PointerGetDatum(d), false), pfree(d));
}
SiftStatus sift_pg_f1_tuplesort_performsort(void *ts, SiftErrBuf *err) { CF_TRY(err, tuplesort_performsort(ts)); }
SiftStatus sift_pg_f1_tuplesort_getdatum(void *ts, uint64 *out_result, void **out_ptr, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Datum		d;
	bool		isnull;
	if (tuplesort_getdatum(ts, true, true, &d, &isnull, NULL)) {
		bytea *rec = (bytea *) DatumGetPointer(d);
	Size		l = VARSIZE_ANY_EXHDR(rec);
	uint8	   *copy = palloc(Max(l, 1));
	*out_result = (memcpy(copy, VARDATA_ANY(rec), l), pfree(rec), (*out_ptr = copy, *out_value = l, 1));
	});
}
SiftStatus sift_pg_f1_tuplesort_rescan(void *ts, SiftErrBuf *err) { CF_TRY(err, tuplesort_rescan(ts)); }
SiftStatus sift_pg_f1_tuplesort_end(void *ts, SiftErrBuf *err) { CF_TRY(err, tuplesort_end(ts)); }
SiftStatus sift_pg_f1_cbatch_create(void *cx, void *schema, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_cbatch_create(cx, schema)); }
SiftStatus sift_pg_f1_cbatch_reset(void *ptr, uint64 sb, SiftErrBuf *err) { CF_TRY(err, sift_cbatch_reset(ptr, (uint32) sb)); }
SiftStatus sift_pg_f1_cbatch_add(void *ptr, void *row, SiftErrBuf *err) { CF_TRY(err, sift_cbatch_add(ptr, row)); }
SiftStatus sift_pg_f1_cbatch_mark_dead(void *ptr, void *keys, int64 num, SiftErrBuf *err) { CF_TRY(err, sift_cbatch_mark_dead(ptr, keys, (int) num)); }
SiftStatus sift_pg_f1_cache_commit(uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_cache_commit()); }
SiftStatus sift_pg_f1_generation_context_create(void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) GenerationContextCreate(CurrentMemoryContext, "sift col write buffer records", 8192, 65536, 1048576)); }
SiftStatus sift_pg_f1_test_gate(SiftErrBuf *err) { CF_TRY(err, SIFT_TEST_GATE(sift_test_rebuild_gate, 11)); }
SiftStatus sift_pg_f1_check_pending_slots(void *idx, void *records, uint64 length, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
#ifdef USE_ASSERT_CHECKING
		{
			Relation	heap = relation_open(((Relation) idx)->rd_index->indrelid, AccessShareLock);
			Buffer		buf = InvalidBuffer;
			for (const char *cur = records, *end = cur + (Size) length; cur < end;) {
				ItemPointerData tid;
				uint32		len;
				memcpy(&tid, cur, sizeof(tid)), memcpy(&len, cur + sizeof(tid), sizeof(len));
				len &= ~(0x80000000u | 0x40000000u);
				if (!BufferIsValid(buf) || BufferGetBlockNumber(buf) != ItemPointerGetBlockNumber(&tid)) {
					if (BufferIsValid(buf))
					UnlockReleaseBuffer(buf);
					buf = ReadBuffer(heap, ItemPointerGetBlockNumber(&tid));
					LockBuffer(buf, BUFFER_LOCK_SHARE);
				}
				Assert(ItemIdIsUsed(PageGetItemId(BufferGetPage(buf), ItemPointerGetOffsetNumber(&tid))));
				cur += sizeof(ItemPointerData) + sizeof(uint32) + len;
			}
			if (BufferIsValid(buf))
			UnlockReleaseBuffer(buf);
			relation_close(heap, NoLock);
		}
#endif
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_relid_by_number(uint64 spc, uint64 relnum, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = RelidByRelfilenumber((Oid) spc, (RelFileNumber) relnum)); }
SiftStatus sift_pg_f1_arena_open(uint64 size_of, void **out_result, SiftErrBuf *err) {
	CF_TRY(err, void	   *a = arena_failed_pg ? NULL : sift_dsm_try(ARENA_NAME, (Size) size_of, arena_init_cb);
	if (!arena_failed_pg && !a) {
		char		why[200];
		arena_failed_pg = true;
		strlcpy(why, sift_dsm_why(), sizeof(why));
		if (sift_shm_first(ARENA_NAME, why))
		ereport(LOG, (errmsg("sift: the references of the write buffers are not shared with other backends: %s", why)));
	}
	*out_result = (void *) a);
}
SiftStatus sift_pg_f1_arena_segment(int64 idx, uint64 value, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, char		name[48];
	*out_result = (snprintf(name, sizeof(name), "%s_seg%d", ARENA_NAME, (int) idx), (uint64) (uintptr_t) sift_dsm_try(name, (Size) value, seg_init_cb)));
}
SiftStatus sift_pg_f1_arena_sleep(void *ptr, SiftErrBuf *err) { CF_TRY(err, ConditionVariableSleep(&((B3ArenaHead *) ptr)->rebuilt, sift_wait_event(SIFT_WAIT_ARENA))); }
SiftStatus sift_pg_f1_arena_relation(uint64 indexoid, uint64 relnum, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, HeapTuple	tup = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) indexoid));
	Form_pg_class cls = HeapTupleIsValid(tup) ? (Form_pg_class) GETSTRUCT(tup) : NULL;
	bool		open = cls && cls->relpersistence != RELPERSISTENCE_TEMP && cls->relfilenode == (RelFileNumber) relnum;
	Relation	index;
	if (HeapTupleIsValid(tup))
	ReleaseSysCache(tup);
	*out_result = (!open || !(index = try_relation_open((Oid) indexoid, AccessShareLock))) ? 0 : (index->rd_locator.relNumber != (RelFileNumber) relnum) ? (relation_close(index, AccessShareLock), 0) : (uint64) (uintptr_t) index);
}
SiftStatus sift_pg_f1_arena_try_open(uint64 indexoid, SiftErrBuf *err) {
	CF_TRY(err, Relation	index = try_relation_open((Oid) indexoid, RowExclusiveLock);
	if (index != NULL) {
		Oid			heapoid = index->rd_index->indrelid;
		if (ConditionalLockRelationOid(heapoid, RowExclusiveLock)) {
			sift_col_maint_after_seal(index);
			UnlockRelationOid(heapoid, RowExclusiveLock);
		}
		relation_close(index, RowExclusiveLock);
	});
}
SiftStatus sift_pg_f1_arena_failure(SiftErrBuf *err) {
	CF_TRY(err, char		why[200];
	strlcpy(why, sift_dsm_why(), sizeof(why));
	if (sift_shm_first(ARENA_NAME "_seg", why))
	ereport(LOG, (errmsg("sift: the pool of the write buffer references takes no more memory: %s", why))));
}
void sift_pg_f1_reltuples(void *rel, double *out_value) { *out_value = ((const Relation) rel)->rd_rel->reltuples; }
void sift_pg_f1_a_dict_full_cb(void **out_result) { *out_result = (void *) r3_dict_full; }
void sift_pg_f1_reader_attname(void *desc, int64 attno, void **out_result) { *out_result = (void *) NameStr(TupleDescAttr((TupleDesc) desc, (int) attno - 1)->attname); }
void sift_pg_f1_a_inval_counter(uint64 *out_result) { *out_result = SharedInvalidMessageCounter; }
void sift_pg_f1_agg_in_vec(void *ptr, int64 num, uint64 value) {
	SiftF1Src  *s = ptr;
	int			i = (int) num;
	s->vec[i] = sift_agg_in_vec(&s->in.col[i], s->data[i], s->valid[i], s->has_nan[i] ? s->nan[i] : NULL, (uint16) value, s->typlen[i], s->typbyval[i]);
}
void sift_pg_f1_es_snapshot(void *estate, void **out_ptr, void **out_ptr2) { *out_ptr = ((const EState *) estate)->es_query_cxt, *out_ptr2 = ((const EState *) estate)->es_snapshot; }
void sift_pg_f1_str_val(void *path, void **out_result) { *out_result = (void *) strVal(llast(path)); }
void sift_pg_f1_constvalue(void *c_ptr, uint64 *out_result) { *out_result = (uint64) ((const Const *) c_ptr)->constvalue; }
void sift_pg_f1_a_f1_idx_reader_ptr(void **out_result) { *out_result = (void *) (&sift_f1_idx_reader); }
void sift_pg_f1_a_f1_tbl_reader_ptr(void **out_result) { *out_result = (void *) (&sift_f1_tbl_reader); }
void sift_pg_f1_reader_col_rel(void *ptr, int64 attno, uint64 *out_result) { *out_result = (uint64) (int64) sift_col_rel(ptr)->first[(AttrNumber) attno]; }
void sift_pg_f1_ecxt_estate(void *ptr, void *econtext) {
	((struct SiftStoreQuals *) ptr)->estate = ((ExprContext *) econtext)->ecxt_estate;
}
void sift_pg_f1_estate(void *ptr2, uint64 *out_result, void **out_ptr, void **out_ptr3) {
	*out_ptr = ((const struct SiftStoreQuals *) ptr2)->clauses, *out_ptr3 = ((const struct SiftStoreQuals *) ptr2)->estate;
	*out_result = 0;
}
void sift_pg_f1_varattno(void *ptr, uint64 *out_result) { *out_result = ptr && IsA(ptr, Var) ? (uint64) (int64) ((const Var *) ptr)->varattno : 0; }
void sift_pg_f1_base(void *ptr) { ((SiftF1Src *) ptr)->base = (SiftAggSource){.next = f1_next_tramp, .fetch = sift_f1_src_fetch, .close = sift_b3_f1_close, .granules = sift_b3_f1_granules, .raise = sift_f1_src_raise}; }
void sift_pg_f1_store_ops_register(void) { sift_store_ops_register(&f1_store_ops); }
void sift_pg_f1_col_jitter(void) {
	SIFT_COL_JITTER();
}
void sift_pg_f1_bits_count(void *bits, uint64 nw, uint64 *out_result) { *out_result = sift_colk->bits_count(bits, (uint32) nw); }
void sift_pg_f1_bits_to_idx(void *bits, uint64 nw, uint64 base, void *idx, uint64 *out_result) { *out_result = sift_colk->bits_to_idx(bits, (uint32) nw, (uint32) base, idx); }
void sift_pg_f1_bits_to_flags(void *nulls, uint64 value, void *dst) { sift_colk->bits_to_flags(nulls, (uint32) value, dst); }
void sift_pg_f1_get_memory_chunk_context(void *ptr, void **out_result) { *out_result = (void *) GetMemoryChunkContext(ptr); }
void sift_pg_f1_reader_rd_locator(void *loc, void *src, uint64 *out_result, void **out_loc) {
	*out_loc = loc;
	*out_result = (*(RelFileLocator *) *out_loc = ((const SiftColSource *) src)->index->rd_locator, 0);
}
void sift_pg_f1_reader_parent(void *cx, void **out_result) { *out_result = (void *) ((MemoryContext) cx)->parent; }
void sift_pg_f1_sr_ahead(void *seg, void *ptr) { sift_sr_ahead(&((SiftColSegment *) seg)->sr, sift_rs_cursor_ahead, ptr, sift_cseg_units_len(seg)); }
void sift_pg_f1_register_kept(void) { sift_cache_register(&r3_gkept_kind); }
void sift_pg_f1_register_lookup(void) { sift_cache_register(&wbuf_lookup_kind); }
void sift_pg_f1_register_sets(void) { sift_cache_register(&wbuf_sets_kind); }
void sift_pg_f1_isolation_flags(uint64 *out_result, bool *out_no_heapfree, bool *out_ignore_tombs, bool *out_ignore_stamp, bool *out_open_all) {
#ifdef SIFT_TESTING
	*out_no_heapfree = sift_test_no_heapfree, *out_ignore_tombs = sift_test_hf_ignore_tombs, *out_ignore_stamp = sift_test_hf_ignore_stamp, *out_open_all = sift_test_col_open_all;
#endif
	*out_result = IsolationIsSerializable();
}
void sift_pg_f1_c_dvec_open_try(void **out_result) { *out_result = (void *) dv_unit_cb; }
void sift_pg_f1_vis(void *src_ptr) { ((SiftColSource *) src_ptr)->visibility = (SiftColVisibility){vis_sb_mask, vis_filter_page, vis_counters, &((SiftColSource *) src_ptr)->vis, vis_stream}; }
void sift_pg_f1_dv_oldest(void *src, uint32 *out_result) { *out_result = ((const SiftTombLog *) src)->dv_oldest; }
void sift_pg_f1_reader_xmin(void *src, uint64 *out_result, int64 *out_num) { *out_result = (*out_num = ((const Snapshot) src)->snapshot_type, ((const Snapshot) src)->xmin); }
void sift_pg_f1_cgord_free_cap(bool is_str, uint64 *out_result) { *out_result = SIFT_CGORD_FREE_CAP(is_str); }
void sift_pg_f1_cgord_mem_cap(bool non_c_str, uint64 rows, uint64 *out_result) { *out_result = SIFT_CGORD_MEM_CAP(non_c_str, rows); }
void sift_pg_f1_rollup_shared_ptr(void **out_result) { *out_result = (void *) rollup_shared; }
void sift_pg_f1_rollup_test_flags(void *ptr, uint64 *out_result, int64 *out_panic_flag, int64 *out_sleep_ms) {
#ifdef SIFT_TESTING
	*out_panic_flag = sift_test_col_rollup_panic, *out_sleep_ms = sift_test_col_refresh_sleep_ms;
#endif
	*out_result = 0;
}
void sift_pg_f1_write_buffer_limit(void *ptr, uint64 *out_result) { *out_result = (uint64) sift_col_options(ptr)->write_buffer_limit; }
void sift_pg_f1_write_buffer_key(void *ptr, uint64 *out_result) {
#ifdef SIFT_TESTING
	if (sift_test_wbuf_key_leaf != -2)
	{ *out_result = (uint64) (int64) sift_test_wbuf_key_leaf; return; }
#endif
	const SiftColRel *r = sift_col_rel(ptr);
	/* check-memory: allow no lock or catalog read before last use */
	*out_result = (uint64) (int64) (!sift_col_wbuf_key_range || r->nscope > 0 ? -1 : sift_col_int_cut_leaf(r));
}
void sift_pg_f1_relation_locator(void *loc, void *ptr, uint64 *out_result, void **out_loc) {
	*out_loc = loc;
	*out_result = (*(RelFileLocator *) *out_loc = ((Relation) ptr)->rd_locator, 0);
}
void sift_pg_f1_reltablespace(void *ptr, uint64 *out_result) { *out_result = ((Relation) ptr)->rd_rel->reltablespace; }
void sift_pg_f1_relation_needs_wal(void *ptr, uint64 *out_result) { *out_result = RelationNeedsWAL(((Relation) ptr)); }
void sift_pg_f1_relation_uses_local_buffers(void *ptr, uint64 *out_result) { *out_result = RelationUsesLocalBuffers(((Relation) ptr)); }
void sift_pg_f1_set_buffer_hint(void *ptr, void *ptr2) { sift_col_rel(ptr)->f1->hint = *(const SiftCWbufHint *) ptr2; }
void sift_pg_f1_lane_room(int64 buf, uint64 *out_result) { *out_result = SiftLaneRoom(BufferGetPage((Buffer) buf)); }
void sift_pg_f1_page_get_lsn(void *page, uint64 *out_result) { *out_result = PageGetLSN((Page) page); }
void sift_pg_f1_reader_shm_register_before_exit(void) { sift_shm_register_before_exit(arena_exit_cb, 0); }
void sift_pg_f1_ring_slot(uint64 *out_result) { *out_result = SIFT_RING_SLOT(written_ring, 4); }
void sift_pg_f1_is_orclause(void *ptr, uint64 *out_result) { *out_result = ptr && is_orclause(ptr); }
void sift_pg_f1_args(void *ptr, void **out_result) { *out_result = (void *) ((const BoolExpr *) ptr)->args; }
SiftStatus sift_pg_f1_buffer_schema(void *index, void **schema, SiftErrBuf *err) { CF_TRY(err, *schema = (void *) sift_col_rel(index)->schema); }
void sift_pg_f1_collate_is_c(uint64 collid, uint64 *out_result) { *out_result = sift_collate_is_c((Oid) collid); }

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_rollup_worker);
Datum sift_test_col_rollup_worker(PG_FUNCTION_ARGS) { PG_RETURN_BOOL(sift_worker_register(SIFT_WK_COL_ROLLUP, sift_worker_subject_db(), (Datum) 0)); }
#endif
PG_FUNCTION_INFO_V1(sift_col_rollup_refresh);
Datum sift_col_rollup_refresh(PG_FUNCTION_ARGS) {
	int			n = 0;
	CF_CALL(NULL, sift_rs_col_rollup_refresh(PG_GETARG_OID(0), &n, &_sift_eb));
	PG_RETURN_INT32(n);
}
PG_FUNCTION_INFO_V1(sift_col_rollup_counters);
Datum sift_col_rollup_counters(PG_FUNCTION_ARGS) {
	Datum		out = (Datum) 0;
	SIFT_RS_CALL(NULL, sift_rs_b3_rollup_counters_sql(fcinfo, &out, &_sift_eb));
	return out;
}
PG_FUNCTION_INFO_V1(sift_col_rollup_queue);
Datum sift_col_rollup_queue(PG_FUNCTION_ARGS) {
	SIFT_RS_CALL(NULL, sift_rs_b3_rollup_queue_sql(fcinfo, &_sift_eb));
	return (Datum) 0;
}
PG_FUNCTION_INFO_V1(sift_col_arena_status);
Datum sift_col_arena_status(PG_FUNCTION_ARGS) {
	Datum		out = (Datum) 0;
	SIFT_RS_CALL(NULL, sift_rs_b3_arena_status_sql(fcinfo, &out, &_sift_eb));
	return out;
}
