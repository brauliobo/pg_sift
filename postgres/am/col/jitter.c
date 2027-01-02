#include "table/f1/ffi.h"
#include "access/reloptions.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_statistic.h"
#include "executor/spi.h"
#include "storage/predicate.h"
#include "utils/relfilenumbermap.h"
#include "utils/rls.h"
#include "utils/tuplesort.h"
#include "utils/varlena.h"
#include "agg/star/ffi.h"
#include "col/ffi.h"
#include "col/f1/ffi.h"
#include "col/f1/portable.h"
#include "core/cachebudget.h"
#include "core/cpu.h"
#include "core/ffi.h"
#include "core/runtime.h"
#include "core/pg.h"
#include "core/span.h"
#include "core/store/ops.h"
#include "postgres/callbacks/am.h"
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
extern uint64 sift_rs_f1_wbuf_lookup_cache_oldest(void *ctx);
extern bool sift_rs_f1_wbuf_lookup_cache_evict(void *ctx);
extern uint64 sift_rs_f1_wbuf_sets_cache_oldest(void *ctx);
extern bool sift_rs_f1_wbuf_sets_cache_evict(void *ctx);
extern void sift_rs_f1_arena_rebuild_release_cb(void);
extern SiftStatus sift_rs_rollup_tx_body(const void *req, const char **name_slot, void *rcx, uint64 *gen_out, bool *ok_out, SiftErrBuf *eb);
extern SiftStatus sift_rs_f1_next(SiftAggSource *, SiftAggBatch *, bool *, SiftErrBuf *);
extern SiftStatus sift_rs_f1_open(EState *, const SiftAggInput *, const SiftAggVexpr *, bool, SiftAggSource **, SiftErrBuf *);
extern SiftStatus sift_rs_f1_source_open(MemoryContext, Snapshot, const SiftAggInput *, const SiftAggVexpr *, const SiftF1Scan *, SiftAggSource **, SiftErrBuf *);
extern void sift_b3_f1_granules(SiftAggSource *, SiftAggGranCounts *);
extern void sift_b3_f1_close(SiftAggSource *);
extern bool sift_b3_f1_owns_rel(Oid, bool), sift_b3_f1_schema(Oid, bool, SiftStoreSchema *),
	sift_b3_f1_stats(Oid, bool, SiftStoreStats *), sift_b3_f1_leaf_holds(Oid, bool, int, int),
	sift_f1_src_fetch(SiftAggSource *, uint64, const AttrNumber *, int, Datum *, bool *);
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
static const SiftCacheKind wbuf_lookup_kind = {.name = "col_wbuf_lookup", .oldest = sift_rs_f1_wbuf_lookup_cache_oldest, .evict_one = sift_rs_f1_wbuf_lookup_cache_evict};
static const SiftCacheKind wbuf_sets_kind = {.name = "col_wbuf_batches", .oldest = sift_rs_f1_wbuf_sets_cache_oldest, .evict_one = sift_rs_f1_wbuf_sets_cache_evict};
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
static void rollup_init(SIFT_DSM_INIT_ARGS) {
	sift_rs_b3_cb_void(10, ptr, NULL, NULL, 0, 0);
	SpinLockInit((slock_t *) ptr);
}
static void worker_exit_cb(int code, Datum arg) { sift_rs_b3_cb_void(4, NULL, NULL, NULL, (uint64) code, (uint64) DatumGetObjectId(arg)); }
static void or_ovf_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page e, void *arg) { sift_rs_b3_cb_void(6, d, arg, NULL, 0, 0); }
static void set_ref_cb(SiftMetaPageData *m, SiftDirectoryData *d, Page e, void *arg) { sift_rs_b3_cb_void(7, d, arg, NULL, 0, 0); }
static void fill_piece_cb(Page cp, Page np, Page hp, void *arg) {
	wbuf_put_piece(cp, arg, 1);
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
static void arena_exit_cb(int code, Datum arg) { sift_rs_f1_arena_rebuild_release_cb(); }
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
static const SiftStoreOps f1_store_ops = {.delta = &sift_f1_delta_ops,
										  .name = "f1",
										  .owns_rel = sift_b3_f1_owns_rel,
										  .schema = sift_b3_f1_schema,
										  .stats = sift_b3_f1_stats,
										  .card_view = sift_f1_card_view,
										  .card_leaf = sift_f1_card_leaf,
										  .open = f1_open_tramp,
										  .leaf_holds = sift_b3_f1_leaf_holds,
										  .zone = &sift_f1_zone_ops,
										  .dict = &sift_f1_dict_ops,
										  .par = &sift_f1_par_ops,
										  .order = &f1_order_ops,
										  .preagg = &f1_preagg_ops,
										  .jsonb = &f1_jsonb_ops,
										  .hybrid = &f1_hybrid_ops,
										  .conn = &sift_f1_conn_ops,
										  .scope = &sift_f1_scope_ops};
SiftStatus sift_pg_f1_dict_get(void *dict, uint64 code, void *len, void *buf, void **out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (void *) ((const SiftSrcDict *) dict)
								  ->get(((const SiftSrcDict *) dict)->gctx, (uint32) code, len, buf));
}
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
SiftStatus sift_pg_f1_colw_alts(void *ptr, void *alt, void *npred, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (int64) sift_colw_alts(ptr, alt, npred)); }
SiftStatus sift_pg_f1_datum_get_numeric(uint64 value, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Numeric		n = DatumGetNumeric((Datum) value);
	*out_result = numeric_is_nan(n) ? 1 : !numeric_is_inf(n) ? 0 : DatumGetCString(DirectFunctionCall1(numeric_out, (Datum) value))[0] == '-' ? 3 : 2);
}
SiftStatus sift_pg_f1_col_numeric_wide_key(int64 scale, uint64 value, int64 round, void *hi, void *lo, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (uint64) (int64) sift_col_numeric_wide_key((int) scale, (Datum) value,
																		 (SiftColRound) round, hi, lo));
}
SiftStatus sift_pg_f1_col_datum_values(void *def, uint64 value, void *lanes, SiftErrBuf *err) { CF_TRY(err, sift_col_datum_values(def, (Datum) value, false, lanes)); }
void sift_pg_f1_col_interval_lanes(uint64 value, void *l0, void *l1, void *l2) { sift_col_interval_lanes(DatumGetIntervalP((Datum) value), l0, l1, l2); }
SiftStatus sift_pg_f1_col_numeric_image(uint64 value, void *len, void *dscale, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_col_numeric_image((Datum) value, len, dscale)); }
SiftStatus sift_pg_f1_col_shape_test(void *def, uint64 typid, int64 op, uint64 value, void *mcxt, void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_col_shape_test(def, (Oid) typid, (int) op, (Datum) value, mcxt, ptr)); }
SiftStatus sift_pg_f1_col_shape_apply(void *unit, void *ptr, void *sel, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_col_shape_apply(unit, ptr, sel)); }
void sift_pg_f1_col_def_typid(void *desc, void *def, uint64 *out_result) { *out_result = sift_col_def_typid(desc, def); }
SiftStatus sift_pg_f1_lappend(void *list, bool flag, void *ptr, uint64 len, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) lappend(list, flag ? makeString(pnstrdup(ptr, (size_t) len)) : ptr)); }
SiftStatus sift_pg_f1_col_index_meta(void *ptr, void *memo, void *stats_out, int64 *out_num, void **out_ptr2, SiftErrBuf *err) {
	CF_TRY(err, SiftColIndexMeta *m = sift_col_index_meta(ptr, memo);
	*out_num = m->ncols, *out_ptr2 = (void *) m->cols;
	memcpy(stats_out, &m->stats, sizeof(SiftColIndexStats)));
}
SiftStatus sift_pg_f1_get_rel_relkind(uint64 value, bool is_table, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, Oid			relid = (Oid) value;
	char		rk = get_rel_relkind(relid);
	*out_result = is_table ? ((rk == RELKIND_RELATION || rk == RELKIND_MATVIEW) && sift_f1_tbl_owns(relid))
	: (OidIsValid(sift_col_am_oid()) && get_rel_relam(relid) == sift_col_am_oid() && sift_col_index_oid_engine(relid) == SIFT_FORMAT_MAJOR && !sift_col_index_stale(relid)));
}
SiftStatus sift_pg_f1_table_relation_size(void *heap, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) table_relation_size(heap, MAIN_FORKNUM)); }
SiftStatus sift_pg_f1_agg_vexpr_cover(void *ptr, void *ptr2, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	*out_result = (sift_agg_vexpr_cover(s->quals, &s->in, ptr2), (uint64) (int64) sift_agg_vexpr_filter(s->vctx, s->quals, ptr2, s->mask)));
}
SiftStatus sift_pg_f1_f1_src_fetch_row(void *ptr, uint64 tag, int64 num, void *values, void *attnos, void *isnull, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftF1Src  *s = ptr;
	{
		if (!sift_f1_src_fetch_row(s, tag)) {
			*out_result = 0;
			goto done;
		}
		for (int i = 0; i < (int) num; i++)
		((Datum *) values)[i] = slot_getattr(s->fslot, ((const AttrNumber *) attnos)[i], &((bool *) isnull)[i]);
		{
			*out_result = 1;
			goto done;
		}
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
		{
			sift_f1_src_bind_tests(s, scan);
			goto done;
		}
	}
	done: );
}
SiftStatus sift_pg_f1_col_nan_numeric(bool is_nan, int64 scale, int64 num, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (is_nan ? sift_col_nan_numeric() : sift_col_key_numeric((int) scale, num))); }
SiftStatus sift_pg_f1_srcfold_range(bool flag, void *quals, int64 set, int64 idx, void *bound, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (uint64) (int64) (flag ? sift_srcfold_range(quals, (int) set, (int) idx, bound)
													 : sift_srcfold_bounds(quals, bound)));
}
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
		SiftSrcFoldArgs a = {.spec = s->spec,
							 .stats = s->stats,
							 .star = s->star,
							 .emit = s->emit,
							 .emit_arg = s->emit_arg,
							 .host = is_table ? s->heap : s->index,
							 .is_table = is_table,
							 .quals = is_table ? s->quals->clauses
											   : sift_srcfold_scankey_quals(s->index, s->keys, s->nkeys),
							 .estate = is_table ? s->quals->estate : NULL};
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
	F1Open		o = {.cx = cx, .snap = a[7], .scan = &scan, .cube = nc == NULL ? sift_f1_sinks_begin(&fa, &scan, cx) : NULL};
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
SiftStatus sift_pg_f1_parallel_scan(void *ptr, void *ptr2, void *cohort, void *ptr3, void *ptr4, void *heap, void *keys, int64 nkeys, SiftErrBuf *err) {
	CF_TRY(err, MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 zone arms");
	F1Open		o = {.cx = cx, .snap = ptr, .scan = ptr2};
	sift_srcfold_arms(cohort, ptr3, &(SiftSrcFoldArgs){.host = ptr4 ? ptr4 : heap, .is_table = ptr4 == NULL, .quals = ptr4 ? sift_srcfold_scankey_quals(ptr4, (ScanKey) (uintptr_t) keys, (int) nkeys) : NIL}, open_zone_cb, &o);
	MemoryContextDelete(cx));
}
SiftStatus sift_pg_f1_get_collation_isdeterministic(uint64 collid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = get_collation_isdeterministic((Oid) collid)); }
SiftStatus sift_pg_f1_datum_get_text_pp(uint64 value, void **out_ptr, uint64 *out_value2, SiftErrBuf *err) {
	CF_TRY(err, const text *t = DatumGetTextPP((Datum) value);
	*out_ptr = (void *) VARDATA_ANY(t), *out_value2 = VARSIZE_ANY_EXHDR(t));
}
SiftStatus sift_pg_f1_text_datum_get_cstring(uint64 value, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) TextDatumGetCString((Datum) value)); }
SiftStatus sift_pg_f1_key_leaf(uint64 indexoid, int64 attno, void *name, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (uint64) (int64) f1_jsonb_ops.key_leaf((Oid) indexoid, false, (AttrNumber) attno,
																	 list_make1(makeString(name))));
}
SiftStatus sift_pg_f1_agg_star_attr_pushes(void *star, void *att, void *push, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, int			key[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const SiftAggXDim *xdim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	const SiftStarDim *dim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
	*out_result = (uint64) (int64) sift_agg_star_attr_pushes(star, att, xdim, dim, key, push));
}
SiftStatus sift_pg_f1_expr_type_info(void *ptr, uint64 *out_value, int64 *out_num, SiftErrBuf *err) { CF_TRY(err, *out_value = getBaseType(exprType(ptr)), *out_num = exprTypmod(ptr)); }
SiftStatus sift_pg_f1_get_typtype(uint64 typid, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) (unsigned char) get_typtype((Oid) typid)); }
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
SiftStatus sift_pg_f1_col_or_consts(void *ptr, uint64 *out_result, uint64 *out_value, void **out_ptr2, int64 *out_num, int64 *out_num2, uint64 *out_value2, SiftErrBuf *err) {
	CF_TRY(err, Oid			opno = InvalidOid;
	Datum	   *vals = NULL;
	int			nvals = 0;
	const Var  *v = sift_col_or_consts(ptr, &opno, &vals, &nvals);
	*out_result = (*out_value = opno, *out_ptr2 = vals, *out_num = nvals, *out_num2 = v ? v->varattno : 0, *out_value2 = v ? v->vartype : InvalidOid, (uint64) (uintptr_t) v));
}
SiftStatus sift_pg_f1_col_shape_strategy(void *def, uint64 opno, void *ptr, int64 col, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (uint64) (int64) sift_col_shape_op(
					def, get_op_opfamily_strategy((Oid) opno, ((Relation) ptr)->rd_opfamily[(int) col])));
}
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
	SIFT_LEAF_TRY(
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
	
	);
}
SiftStatus sift_pg_f1_cstring_to_text(void *ptr, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) PointerGetDatum(cstring_to_text(ptr))); }
SiftStatus sift_pg_f1_check_maintain(uint64 relid, SiftErrBuf *err) { CF_TRY(err, sift_check_maintain((Oid) relid)); }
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
SiftStatus sift_pg_f1_vis_end(void *vis, SiftErrBuf *err) { CF_TRY(err, sift_vis_end(vis)); }
SiftStatus sift_pg_f1_bitmap_insert(void *cx, void *ptr, int64 num, void **out_result, SiftErrBuf *err) {
	CF_TRY(err, MemoryContext old = MemoryContextSwitchTo(cx);
	void	   *r = bms_add_member((Bitmapset *) ptr, (int) num);
	MemoryContextSwitchTo(old);
	*out_result = (void *) r);
}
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
	SIFT_TEST_LEAF_TRY(
		if (sift_test_col_read_fail > 0 && --sift_test_col_read_fail == 0)
		ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("sift test: the read of leaf %d failed", (int) col)));
	);
}
SiftStatus sift_pg_f1_test_order_fail(SiftErrBuf *err) {
	SIFT_TEST_LEAF_TRY(
		if (sift_test_col_gkept_fail)
		elog(ERROR, "kept order of the write buffer: injected failure before the order takes its new arrays"); /* check-errors: allow */
	);
}
SiftStatus sift_pg_f1_open_gate(SiftErrBuf *err) {
	SIFT_TEST_LEAF_TRY(SIFT_COL_OPEN_GATE());
}
SiftStatus sift_pg_f1_paranoid_read(void *heap, void *snap_p, const char *unit, uint64 blk, uint64 off, SiftErrBuf *err) {
	SIFT_TEST_LEAF_TRY(
		{
			Snapshot	snap = snap_p;
			Buffer		buf = ReadBuffer(heap, (BlockNumber) blk);
			Page		page;
			ItemId		lp;
			LockBuffer(buf, BUFFER_LOCK_SHARE);
			page = BufferGetPage(buf);
			lp = (OffsetNumber) off <= PageGetMaxOffsetNumber(page) ? PageGetItemId(page, (OffsetNumber) off) : NULL;
			if (lp && ItemIdIsNormal(lp)) {
				HeapTupleHeader th = (HeapTupleHeader) PageGetItem(page, lp);
				elog(LOG,
					 "sift_col paranoid: (%u,%u) %s: tuple xmin %u xmax %u infomask %x ctid "
					 "(%u,%u); snapshot %u:%u; page all-visible flag %d",
					 (uint32) blk, (uint32) off, unit, HeapTupleHeaderGetRawXmin(th),
					 HeapTupleHeaderGetRawXmax(th), th->t_infomask, ItemPointerGetBlockNumber(&th->t_ctid),
					 ItemPointerGetOffsetNumber(&th->t_ctid), snap->xmin, snap->xmax,
					 PageIsAllVisible(page));
			} else
				elog(LOG,
					 "sift_col paranoid: (%u,%u) %s: line pointer %s; snapshot %u:%u; page "
					 "all-visible flag %d",
					 (uint32) blk, (uint32) off, unit,
					 !lp					  ? "past the page"
					 : ItemIdIsDead(lp)		  ? "dead"
					 : ItemIdIsRedirected(lp) ? "redirect"
											  : "unused",
					 snap->xmin, snap->xmax, PageIsAllVisible(page));
			UnlockReleaseBuffer(buf);
		}
	);
}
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
SiftStatus sift_pg_f1_scope_specs(void *ptr, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_scope_specs(ptr)); }
SiftStatus sift_pg_f1_quarantine_net(void *ptr, uint64 meta_flags, SiftErrBuf *err) { CF_TRY(err, sift_quarantine_net(ptr, (uint32) meta_flags)); }
SiftStatus sift_pg_f1_cache_create_context(void *name, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_cache_create_context(name)); }
SiftStatus sift_pg_f1_reader_search_sys_cache_exists1(uint64 db, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = SearchSysCacheExists1(DATABASEOID, ObjectIdGetDatum((Oid) db))); }
SiftStatus sift_pg_f1_invariant(const char *msg, SiftErrBuf *err) { CF_TRY(err, SIFT_INVARIANT(false, "%s", msg)); }
SiftStatus sift_pg_f1_corrupt(const char *msg, SiftErrBuf *err) { CF_TRY(err, corrupt("%s", msg)); }
SiftStatus sift_pg_f1_damage_data(const char *msg, Relation index, SiftErrBuf *err) { CF_TRY(err, SIFT_DAMAGE_DATA(index, errmsg("%s", msg))); }
SiftStatus sift_pg_f1_damage_relation(const char *msg, Relation index, const char *hint, SiftErrBuf *err) { CF_TRY(err, SIFT_DAMAGE_INDEX(index, errmsg("%s", msg), errhint("%s", hint))); }
SiftStatus sift_pg_f1_buffer_relation(void *ptr, void *hint_out, uint64 *out_result, void **out_ptr2, void **out_hint_out, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		*out_hint_out = hint_out;
		const SiftColRel *r = sift_col_rel(ptr);
		*out_result = (*out_ptr2 = (void *) r->schema, *(SiftCWbufHint *) *out_hint_out = r->f1->hint, 0);
	
	);
}
SiftStatus sift_pg_f1_cache_invalidate_relcache_by_relid(uint64 value, SiftErrBuf *err) {
	CF_TRY(err, Oid			heapoid = (Oid) value;
	SharedInvalidationMessage msg = {.rc = {.id = SHAREDINVALRELCACHE_ID, .dbId = MyDatabaseId, .relId = heapoid}};
	CacheInvalidateRelcacheByRelid(heapoid), SendSharedInvalidMessages(&msg, 1));
}
SiftStatus sift_pg_f1_lane_update(void *ptr, void *ptr2, SiftErrBuf *err) { CF_TRY(err, sift_dir_update(ptr, &(SiftDirChange){.fn = or_ovf_cb, .arg = ptr2, .extra = InvalidBuffer})); }
SiftStatus sift_pg_f1_lane_publish(void *ptr, void *ptr2, SiftErrBuf *err) { CF_TRY(err, sift_dir_update(ptr, &(SiftDirChange){.fn = set_ref_cb, .arg = ptr2, .extra = InvalidBuffer})); }
SiftStatus sift_pg_f1_page_edit_begin(Relation index, Buffer buf, Size hs, const void *pieces, Size count, BlockNumber *tail, SiftErrBuf *err) {
	CF_TRY(err, SiftPageEdit ed;
	sift_page_edit_begin(&ed, buf, SIFT_PAGE_DATA_OFFSET + hs);
	wbuf_put_piece(ed.page, pieces, count);
	sift_page_edit_end(index, &ed, 1), *tail = BufferGetBlockNumber(buf);
	UnlockReleaseBuffer(buf));
}
SiftStatus sift_pg_f1_lane_grow(void *ptr, uint64 hr, uint64 value, int64 lane, int64 cur_buf, uint64 hs, uint64 limit, bool place, const void *pa, uint64 *out_result, bool *out_flag, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		bool		crossed = false;
		Buffer		cur = sift_lane_grow(ptr, hr, (BlockNumber) value, (int) lane, (Buffer) cur_buf, (Size) hs, (uint32) limit, place ? fill_piece_cb : NULL, (void *) pa, &crossed);
#ifdef SIFT_TESTING
		if (sift_cwbuf_fail_grow > 0 && --sift_cwbuf_fail_grow == 0)
		elog(ERROR, "sift_col write buffer: injected failure after a page link"); /* check-errors: allow */
#endif
		*out_result = (*out_flag = crossed, (uint64) (int64) cur);
	}
	SIFT_HOST_CATCH();
	return status;
}
SiftStatus sift_pg_f1_lane_seal(void *ptr, bool force, uint64 hs, uint64 format, uint64 limit, bool quarter, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = sift_lane_seal(ptr, force, (Size) hs, (uint16) format, SIFT_SEG_ROOTS_NOW,
											 (uint32) limit, quarter ? quarter_unit_cb : has_rows_cb));
}
SiftStatus sift_pg_f1_lane_rotate(void *ptr, uint64 hs, uint64 format, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = sift_lane_rotate(ptr, (Size) hs, (uint16) format, SIFT_SEG_ROOTS_NOW)); }
SiftStatus sift_pg_f1_lane_read_locked(void *ptr, uint64 blk, uint64 seg_gen, void *page_copy, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Buffer		buf = sift_lane_read_locked(ptr, (BlockNumber) blk, SIFT_BUF_LOCK_SHARE);
	sift_store_check_page(ptr, buf, SIFT_PT_WBUFDATA, seg_gen);
	memcpy(page_copy, BufferGetPage(buf), BLCKSZ), *out_value = PageGetLSN(BufferGetPage(buf));
	UnlockReleaseBuffer(buf));
}
SiftStatus sift_pg_f1_fetch_begin(Relation index, B3RefFetchEnv **env, const SiftColSchema **schema, SiftErrBuf *err) {
	CF_TRY(err, MemoryContext tmp = AllocSetContextCreate(CurrentMemoryContext, "sift col write buffer refs", ALLOCSET_DEFAULT_SIZES);
	B3RefFetchEnv *e = MemoryContextAllocZero(tmp, sizeof(*e));
	e->tmp = tmp, e->old = MemoryContextSwitchTo(tmp);
	*env = e;
	*schema = (e->rowcxt = sift_mem_allocset_create(e->tmp, "sift col write buffer ref row"),
				e->heap = table_open(index->rd_index->indrelid, AccessShareLock),
				e->rel = sift_col_rel_private(index, e->tmp), e->info = BuildIndexInfo(index),
				e->estate = CreateExecutorState(), e->ec = GetPerTupleExprContext(e->estate),
				e->slot = table_slot_create(e->heap, NULL), e->fetch = sift_table_index_fetch_begin(e->heap),
				e->nblocks = RelationGetNumberOfBlocks(e->heap), e->rel->schema));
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
		what = !root						   ? 0
			   : HeapTupleHeaderXminFrozen(th) ? (GlobalVisCheckRemovableXid(e->heap, xmin) ? 0 : 2)
											   : (TransactionIdEquals(HeapTupleHeaderGetRawXmin(th), xmin) ? 0 : 1);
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
SiftStatus sift_pg_f1_tuplesort_begin_datum(int64 budget_kb, void **out_result, SiftErrBuf *err)
{
	CF_TRY(err, *out_result = (void *) tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false,
															 (int) budget_kb, NULL, TUPLESORT_RANDOMACCESS));
}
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
void sift_pg_f1_a_dict_full_cb(void **out_result) { *out_result = (void *) r3_dict_full; }
void sift_pg_f1_base(void *ptr) { ((SiftF1Src *) ptr)->base = (SiftAggSource){.next = f1_next_tramp, .fetch = sift_f1_src_fetch, .close = sift_b3_f1_close, .granules = sift_b3_f1_granules, .raise = sift_f1_src_raise}; }
void sift_pg_f1_store_ops_register(void) { sift_store_ops_register(&f1_store_ops); }
void sift_pg_f1_register_kept(void) { sift_cache_register(&r3_gkept_kind); }
void sift_pg_f1_register_lookup(void) { sift_cache_register(&wbuf_lookup_kind); }
void sift_pg_f1_register_sets(void) { sift_cache_register(&wbuf_sets_kind); }
void sift_pg_f1_isolation_flags(uint64 *out_result, bool *out_no_heapfree, bool *out_ignore_tombs, bool *out_ignore_stamp, bool *out_open_all) {
#ifdef SIFT_TESTING
	*out_no_heapfree = sift_test_no_heapfree, *out_ignore_tombs = sift_test_hf_ignore_tombs, *out_ignore_stamp = sift_test_hf_ignore_stamp, *out_open_all = sift_test_col_open_all;
#endif
	*out_result = IsolationIsSerializable();
}
void sift_pg_f1_vis(void *vis, void *visibility) { *(SiftColVisibility *) visibility = (SiftColVisibility){vis_sb_mask, vis_filter_page, vis_counters, vis, vis_stream}; }
void sift_pg_f1_rollup_shared_ptr(void **out_result) { *out_result = (void *) rollup_shared; }
void sift_pg_f1_rollup_test_flags(void *ptr, uint64 *out_result, int64 *out_panic_flag, int64 *out_sleep_ms) {
#ifdef SIFT_TESTING
	*out_panic_flag = sift_test_col_rollup_panic, *out_sleep_ms = sift_test_col_refresh_sleep_ms;
#endif
	*out_result = 0;
}
void sift_pg_f1_write_buffer_key(void *ptr, uint64 *out_result) {
#ifdef SIFT_TESTING
	if (sift_test_wbuf_key_leaf != -2) {
		*out_result = (uint64) (int64) sift_test_wbuf_key_leaf;
		return;
	}
#endif
	*out_result = (uint64) (int64) (!sift_col_wbuf_key_range || sift_col_rel(ptr)->nscope > 0
										? -1 : sift_col_int_cut_leaf(sift_col_rel(ptr)));
}
void sift_pg_f1_reader_shm_register_before_exit(void) { sift_shm_register_before_exit(arena_exit_cb, 0); }
void sift_pg_f1_ring_slot(uint64 *out_result) { *out_result = SIFT_RING_SLOT(written_ring, 4); }
#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_col_rollup_worker);
Datum sift_test_col_rollup_worker(PG_FUNCTION_ARGS) { PG_RETURN_BOOL(sift_worker_register(SIFT_WK_COL_ROLLUP, sift_worker_subject_db(), (Datum) 0)); }
int64 sift_test_cut_probes = 0;
bool sift_test_col_loose_inputs = false, sift_test_col_merge_eager = false;
int sift_test_scope_sample_blocks = 0;
uint64 sift_col_gdead_stat[3], sift_test_seg_flip_at = UINT64_MAX;
uint8 sift_test_seg_flip_mask;
int64 sift_col_gorder_decoded, sift_col_gorder_answered;
#endif
extern const struct {
	uint64 (*sift_member_hash)(Oid typid, Datum d);
	SiftKeyMap * (*sift_keymap_open)(Relation rel, AttrNumber att, bool write);
	Oid (*sift_keymap_collation)(const SiftKeyMap *m);
	Oid (*sift_keymap_typid)(const SiftKeyMap *m);
	void (*sift_keymap_collect_begin)(SiftKeyMap *m);
	uint32 * (*sift_keymap_collect_end)(SiftKeyMap *m, bool keep_codes);
	bool (*sift_keymap_code)(SiftKeyMap *m, Datum d, int64 *code);
	Datum (*sift_keymap_datum)(SiftKeyMap *m, int64 code);
} sift_fn_tbl_3_keymap;
#define sift_member_hash (sift_fn_tbl_3_keymap.sift_member_hash)
#define sift_keymap_open (sift_fn_tbl_3_keymap.sift_keymap_open)
#define sift_keymap_collation (sift_fn_tbl_3_keymap.sift_keymap_collation)
#define sift_keymap_typid (sift_fn_tbl_3_keymap.sift_keymap_typid)
#define sift_keymap_collect_begin (sift_fn_tbl_3_keymap.sift_keymap_collect_begin)
#define sift_keymap_collect_end (sift_fn_tbl_3_keymap.sift_keymap_collect_end)
#define sift_keymap_code (sift_fn_tbl_3_keymap.sift_keymap_code)
#define sift_keymap_datum (sift_fn_tbl_3_keymap.sift_keymap_datum)
int64 sift_col_probe_dead;
bool (*sift_gprobe_ok) (SiftColSegment *, GOrdLeaf *, int) = NULL;
void *(*sift_gprobe_open) (SiftColSegment *, GOrdLeaf *, int) = NULL;
void (*sift_gprobe_close) (void *) = NULL;
bool (*sift_gprobe_key) (void *, uint64, int64 *) = NULL;
typedef struct SiftScopeFillHead { SiftColFill hook; SiftColFill *conn; int nconn; void *state; } SiftScopeFillHead;
typedef struct ScopeSrcC { Relation rel; Oid btree; AttrNumber a, b; SiftKeyMap *km, *kma; } ScopeSrcC;
extern int sift_rs_scope_hook_journals(const SiftScopeFillHead *f, int scope);
extern SiftConnStamp sift_rs_scope_hook_stamp(const SiftScopeFillHead *f, int scope, int journal);
extern void sift_rs_b1_cb_void(uint32 id, void *a, void *b, uint32 u0, uint32 u1, uint32 u2);
extern uint64 sift_rs_b1_cb_u64(uint32 id, const void *a, const void *b, int64 i0, uint64 u0, void *c);
static bool option_holds(Datum options, const char *name, const char *value) {
	ListCell *lc;
	foreach(lc, untransformRelOptions(options)) {
		DefElem *d = lfirst(lc);
		if (strcmp(d->defname, name) == 0) return value != NULL && strcmp(defGetString(d), value) == 0;
	}
	return value == NULL;
}
static void write_options(Relation index, List *defs, bool reset, bool validate) {
	Relation pgclass = table_open(RelationRelationId, RowExclusiveLock);
	HeapTuple tuple, newtuple; ItemPointerData otid;
	Datum old, newopts, values[Natts_pg_class] = {0};
	bool isnull, nulls[Natts_pg_class] = {false}, repl[Natts_pg_class] = {false}; List *todo = NIL;
	sift_catalog_write_guard("an index option"); CommandCounterIncrement();
	tuple = SearchSysCache1(RELOID, ObjectIdGetDatum(RelationGetRelid(index)));
	SIFT_INVARIANT(HeapTupleIsValid(tuple), "sift_col: no pg_class row for index %u", RelationGetRelid(index));
	otid = tuple->t_self; LockTuple(pgclass, &otid, InplaceUpdateTupleLock);
	old = SysCacheGetAttr(RELOID, tuple, Anum_pg_class_reloptions, &isnull);
	foreach_node(DefElem, def, defs)
		if (!option_holds(isnull ? (Datum) 0 : old, def->defname, reset ? NULL : defGetString(def))) todo = lappend(todo, def);
	if (todo != NIL) {
		newopts = transformRelOptions(isnull ? (Datum) 0 : old, todo, NULL, NULL, false, reset);
		if (validate) (void) index_reloptions(index->rd_indam->amoptions, newopts, true);
		values[Anum_pg_class_reloptions - 1] = newopts, nulls[Anum_pg_class_reloptions - 1] = newopts == (Datum) 0, repl[Anum_pg_class_reloptions - 1] = true;
		newtuple = heap_modify_tuple(tuple, RelationGetDescr(pgclass), values, nulls, repl);
		sift_cat_update(pgclass, newtuple), heap_freetuple(newtuple);
	}
	UnlockTuple(pgclass, &otid, InplaceUpdateTupleLock); ReleaseSysCache(tuple), table_close(pgclass, RowExclusiveLock);
	if (todo != NIL) { CommandCounterIncrement(); sift_maint_options_written(index); }
}
static void r3_hook_batch(SiftColFill *h, SiftColBatch *v) { ((SiftScopeFillHead *) h)->conn->batch(((SiftScopeFillHead *) h)->conn, v); }
static SiftConnStamp r3_hook_stamp(const SiftColFill *h, int i) { return ((const SiftScopeFillHead *) h)->conn->stamp(((const SiftScopeFillHead *) h)->conn, i); }
static int r3_hook_scope_journals(const SiftColFill *h, int s) { return sift_rs_scope_hook_journals((const SiftScopeFillHead *) h, s); }
static SiftConnStamp r3_hook_scope_stamp(const SiftColFill *h, int s, int j) { return sift_rs_scope_hook_stamp((const SiftScopeFillHead *) h, s, j); }
static void r3_hook_end(SiftColFill *h) { sift_rs_b1_cb_void(0, h, ((SiftScopeFillHead *) h)->conn, 0, 0, 0); }
static void r3_lower_dir_fn(SiftMetaPageData *m, SiftDirectoryData *d, Page e pg_attribute_unused(), void *a) { sift_rs_scope_floor_lower_cb(m, d, (const SiftScopeStamps *) a); }
static void r3_put_dir_fn(SiftMetaPageData *m, SiftDirectoryData *d pg_attribute_unused(), Page e pg_attribute_unused(), void *a) { sift_rs_scope_floor_put_cb(m, (const SiftScopeStamps *) a); }
static uint64 r3_unit_spare_oldest(void *x pg_attribute_unused()) { return sift_rs_unit_spare_oldest(); }
static bool r3_unit_spare_evict_one(void *x pg_attribute_unused()) { return sift_rs_unit_spare_evict_one(); }
static const SiftCacheKind r3_unit_spare_kind = {.name = "col_unit_spare", .oldest = r3_unit_spare_oldest, .evict_one = r3_unit_spare_evict_one};
static uint64 r3_dead_oldest(void *x pg_attribute_unused()) { return sift_rs_dead_oldest(); }
static bool r3_dead_evict_one(void *x pg_attribute_unused()) { return sift_rs_dead_evict_one(); }
static void r3_dead_evict_all(void *x pg_attribute_unused()) { sift_rs_dead_evict_all(); }
static const SiftCacheKind r3_dead_kind = {.name = "col_dead_cxt", .oldest = r3_dead_oldest, .evict_one = r3_dead_evict_one, .evict_all = r3_dead_evict_all};
static void r3_unit_view_fill(void *s, uint32 u, uint32 o, uint32 l) { sift_rs_b1_cb_void(3, s, NULL, u, o, l); }
static SiftCDict *r3_dict_load(SiftColSegment *s, int c, MemoryContext mc) { return (SiftCDict *) (uintptr_t) sift_rs_b1_cb_u64(0, s, mc, c, 0, NULL); }
static int64 r3_look_find(const SiftCDictLook *l, const char *s, uint32 n) { return (int64) sift_rs_b1_cb_u64(1, l, s, 0, n, NULL); }
static uint32 r3_look_match(const SiftCDictLook *l, SiftColOp op, const SiftColValue *c, int nv, uint64 *lut) { return (uint32) sift_rs_b1_cb_u64(2, l, c, (int64) op, (uint64) (uint32) nv, lut); }
static uint32 r3_look_match_blocks(const SiftCDictLook *l, SiftColOp op, const SiftColValue *c, int nv, uint64 *lut) { return (uint32) sift_rs_b1_cb_u64(3, l, c, (int64) op, (uint64) (uint32) nv, lut); }
static const char *r3_look_str(const SiftCDictLook *l, uint32 c, uint32 *n) { return (const char *) (uintptr_t) sift_rs_b1_cb_u64(4, l, NULL, 0, c, n); }
static const char *r3_lazy_get(const void *g, uint32 c, uint32 *n, char *b) { return (const char *) (uintptr_t) sift_rs_b1_cb_u64(5, g, b, 0, c, n); }
static bool r3_probe_ok(SiftColSegment *s, GOrdLeaf *g, int c) { return sift_rs_b1_cb_u64(6, s, g, c, 0, NULL) != 0; }
static void *r3_probe_open(SiftColSegment *s, GOrdLeaf *g, int c) { return (void *) (uintptr_t) sift_rs_b1_cb_u64(7, s, g, c, 0, NULL); }
static void r3_probe_close(void *h) { sift_rs_b1_cb_void(4, h, NULL, 0, 0, 0); }
static bool r3_probe_key(void *h, uint64 a, int64 *k) { return sift_rs_b1_cb_u64(8, h, NULL, 0, a, k) != 0; }
void __attribute__((noreturn)) sift_f1b1_seg_corrupt_raise(Relation rel, uint64 gen, const char *msg) { SIFT_DAMAGE_INDEX(rel, errmsg("sift index \"%s\" segment %llu is corrupted", RelationGetRelationName(rel), ULL(gen)), errdetail("%s", msg)); pg_unreachable(); }
SiftStatus sift_pg_f1_table_relation_estimate_size(void *ptr, bool flag2, uint64 *out_result, bool *out_flag, double *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation heap = ptr; BlockNumber pages = 0; double tuples = 0, allvis = 0;
		*out_flag = heap->rd_rel->reltuples < 0 || heap->rd_rel->relpages == 0;
		if (!*out_flag || flag2) table_relation_estimate_size(heap, NULL, &pages, &tuples, &allvis);
		*out_result = (*out_value = tuples, RelationGetNumberOfBlocks(heap)));
}
SiftStatus sift_pg_f1_col_set_option(void *ptr, void *name, void *value, SiftErrBuf *err) { CF_TRY(err, sift_col_set_option(ptr, name, value)); }
SiftStatus sift_pg_f1_keycols_error(void *ptr, void *ptr2, SiftErrBuf *err) {
	CF_TRY(err, ereport(NOTICE, (errmsg("sift_col index \"%s\": the rewrite chooses again from the data: %s", RelationGetRelationName((Relation) ptr), (const char *) ptr2),
		errdetail("Rows appended since the build change what the defaults choose; an option you wrote is never changed."),
		errhint("ALTER INDEX %s SET (point_tid_columns = 'off') keeps a choice off; the other options do the same.", sift_col_index_ref((Relation) ptr)))));
}
void sift_pg_f1_cube_group_limit(uint64 *out_result) { *out_result = (uint64) sift_limit(cube_groups, SIFT_PAGG_DEF_GROUPS); }
SiftStatus sift_pg_f1_mem_rebase(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_mem_rebase(ptr)); }
SiftStatus sift_pg_f1_sw_begin(void *wt, uint64 seg_gen, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_sw_begin(wt, seg_gen)); }
SiftStatus sift_pg_f1_sw_write_file(void *sw, void *file, uint64 len, SiftErrBuf *err) { CF_TRY(err, sift_sw_write_file(sw, file, len)); }
SiftStatus sift_pg_f1_live_write(void *wt, uint64 seg_gen, uint64 nsb_span, uint64 rows, uint64 *out_result, uint64 *out_nsb_span, SiftErrBuf *err) {
	CF_TRY(err, *out_nsb_span = nsb_span; BlockNumber f = 0; uint32 np = 0; sift_live_write(wt, seg_gen, (uint32) *out_nsb_span, rows, &f, &np); *out_result = (*out_nsb_span = np, f));
}
SiftStatus sift_pg_f1_wt_write_seghdr(void *wt, void *hdr, void *ext, uint64 value, void *extra, uint64 extralen, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, *out_result = sift_wt_write_seghdr(wt, hdr, ext, (uint32) value, extra, (uint32) extralen));
}
SiftStatus sift_pg_f1_scope_info(void *ptr, void *mcxt, uint64 *out_result, int64 *out_num, void **out_ptr2, void **out_ptr3, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation index = ptr; SiftScopeSpecs *sp;
		*out_result = (!sift_col_is_index(index) || (sp = sift_scope_specs(index)) == NULL) ? 0
			: (*out_num = sp->n, *out_ptr2 = sp, *out_ptr3 = (void *) sift_col_rel_private(index, mcxt), *out_value = index->rd_index->indrelid, 1));
}
SiftStatus sift_pg_f1_scope_relation(void *ptr, void *specs, int64 num, void *src0, int64 num2, void *rel_p, void *heap, void *mcxt, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, *out_num = num; Relation index = ptr; const SiftScopeSpec *sp = ((SiftScopeSpecs *) specs)->s[*out_num]; ScopeSrcC *src = src0;
		if (num2 == 0) {
			const SiftColRel *r = rel_p; src->btree = sift_scope_relation_index(heap, index, sp, &src->rel, &src->a, &src->b);
			MemoryContext old = MemoryContextSwitchTo(mcxt); src->km = sift_keymap_open(src->rel, src->b, true), src->kma = sift_keymap_transient(src->rel, src->a); MemoryContextSwitchTo(old);
			*out_result = (*out_num = r->first[r->schema->cols[r->scope_leaf[*out_num]].attno], sp->joined ? 3 : 1);
		} else { src->btree = sift_scope_hop_index(heap, index, sp, (int) num2, &src->rel, &src->a, &src->b); *out_result = 0; });
}
SiftStatus sift_pg_f1_scope_config(void *ptr, void *nj_out, uint64 *out_result, SiftErrBuf *err) {
	CF_TRY(err, SiftScopeSpecs *sp = sift_scope_specs(ptr); for (int i = 0; i < sp->n; i++) ((int *) nj_out)[i] = sift_scope_njournals(sp->s[i]); *out_result = (uint64) sp->n);
}
SiftStatus sift_pg_f1_scope_count(void *ptr, void *heap, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, SiftScopeSpecs *sp; *out_result = (*out_num = (sift_col_is_index(ptr) && (sp = sift_scope_specs(ptr)) != NULL) ? sp->n : 0, RelationGetNumberOfBlocks((Relation) heap)));
}
SiftStatus sift_pg_f1_scope_attribute(void *ptr, void *heap, int64 scope, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, AttrNumber att = get_attnum(RelationGetRelid((Relation) heap), sift_scope_specs(ptr)->s[scope]->fk); *out_result = (*out_num = att, get_atttype(RelationGetRelid((Relation) heap), att)));
}
SiftStatus sift_pg_f1_scope_journal(void *ptr, int64 scope, uint64 value, uint64 value2, double ratio, double se, int64 num, uint64 run_blocks, uint64 nblocks, uint64 *out_value, uint64 *out_value2, SiftErrBuf *err) {
	CF_TRY(err, *out_value = value; *out_value2 = value2; const SiftScopeSpec *sp = sift_scope_specs(ptr)->s[scope]; double sigmas = 0, rows = 0;
		memcpy(&sigmas, out_value, sizeof(sigmas)), memcpy(&rows, out_value2, sizeof(rows));
		if (ratio - sigmas * se > sp->max_multiplicity) {
			uint64 scaled = (uint64) (rows / ((double) num * (uint32) run_blocks) * (uint32) nblocks);
			sift_scope_refuse(sp->key_name, sp->max_multiplicity, (uint64) (ratio * scaled), scaled, true, 0, 0);
		});
}
SiftStatus sift_pg_f1_scope_limit_error(uint64 max_entries, void *ptr, SiftErrBuf *err) {
	CF_TRY(err, ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("the rows of a batch expand to more than %u scope entries", (uint32) max_entries), errdetail("Each row has an entry for every scope key of its member."), errhint("Declare the scope with fewer keys for each member, or build the index on partitions of the table.")));
	ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col index \"%s\" has a scope, which sift.col_format_minor %d cannot write", RelationGetRelationName((Relation) ptr), sift_col_format_minor), errdetail("A scope needs the units cut by key, written at sift.col_format_minor %d or more, and a release before 5.0 cannot read it.", SIFT_COL_FORMAT_PRESENCE), errhint("Build it at the normal setting, or build the index without the scope, which an older library reads."))));
}
SiftStatus sift_pg_f1_scope_index_error(void *ptr, SiftErrBuf *err) {
	CF_TRY(err, ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col index \"%s\" has a scope, which sift.col_format_minor %d cannot write", RelationGetRelationName((Relation) ptr), sift_col_format_minor), errdetail("A scope needs the units cut by key, written at sift.col_format_minor %d or more, and a release before 5.0 cannot read it.", SIFT_COL_FORMAT_PRESENCE), errhint("Build it at the normal setting, or build the index without the scope, which an older library reads."))));
}
SiftStatus sift_pg_f1_keymap_collect_begin(void *ptr, SiftErrBuf *err) { CF_TRY(err, sift_keymap_collect_begin(ptr)); }
SiftStatus sift_pg_f1_keymap_collect_end(void *ptr, SiftErrBuf *err) { CF_TRY(err, (void) sift_keymap_collect_end(ptr, false)); }
SiftStatus sift_pg_f1_keymap_code(void *km, uint64 datum, uint64 *out_result, int64 *out_num, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) sift_keymap_code(km, (Datum) datum, out_num)); }
void sift_pg_f1_keymap_typid(void *km, uint64 *out_result) { *out_result = sift_keymap_typid(km); }
void sift_pg_f1_keymap_collation(void *pr, uint64 *out_result) { *out_result = sift_keymap_collation(pr); }
SiftStatus sift_pg_f1_keymap_datum(void *ptr, int64 num, uint64 *out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (uint64) sift_keymap_datum(ptr, num)); }
SiftStatus sift_pg_f1_lower_directory(void *ptr, void *mine, SiftErrBuf *err) { CF_TRY(err, sift_dir_update(ptr, &(SiftDirChange){.fn = r3_lower_dir_fn, .arg = mine, .extra = InvalidBuffer})); }
SiftStatus sift_pg_f1_put_directory(void *ptr, void *fs, SiftErrBuf *err) { CF_TRY(err, sift_dir_update(ptr, &(SiftDirChange){.fn = r3_put_dir_fn, .arg = fs, .extra = InvalidBuffer})); }
SiftStatus sift_pg_f1_keymap_type(uint64 typid, uint64 datum, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, *out_result = (!sift_keymap_type((Oid) typid)) ? 0 : (*out_num = (int64) sift_member_hash((Oid) typid, (Datum) datum), 1));
}
SiftStatus sift_pg_f1_col_is_index(void *ptr, void *mcxt, uint64 *out_result, void **out_ptr2, void **out_ptr3, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation index = ptr; const SiftColRel *rel = sift_col_is_index(index) ? sift_col_rel(index) : NULL;
		*out_result = (!rel || !rel->f1 || rel->f1->nconn == 0) ? 0
			: (*out_ptr2 = (void *) sift_col_rel_private(index, mcxt), *out_ptr3 = sift_conn_specs(index), *out_value = index->rd_index->indrelid, (uint64) ((const SiftColRel *) *out_ptr2)->f1->nconn));
}
SiftStatus sift_pg_f1_conn_index_column(void *ptr, void *ptr2, void *rel_p, void *specs, int64 num, uint64 *out_result, void **out_ptr3, int64 *out_num2, int64 *out_num, int64 *out_num3, double *out_value, SiftErrBuf *err) {
	CF_TRY(err, *out_num = num; Relation heap = ptr, index = ptr2, parent = NULL; const SiftColRel *r = rel_p; const SiftConnSpec *s = ((SiftConnSpecs *) specs)->c[*out_num];
		int a = sift_conn_index_column(index, get_attnum(RelationGetRelid(heap), s->fk)); Oid pidx = sift_conn_route_serving(heap, index, s, &parent);
		*out_ptr3 = parent, *out_num2 = r->f1->conn_found[*out_num], *out_num = r->first[a];
		if (OidIsValid(pidx)) *out_num3 = get_attnum(RelationGetRelid(parent), s->parent_key), *out_value = sift_conn_rows_of(parent);
		*out_result = pidx);
}
SiftStatus sift_pg_f1_conn_route_serving(void *ptr, void *heap, void *specs, int64 num, void *snap, uint64 *out_result, void **out_ptr2, void **out_ptr3, uint64 *out_value, uint64 *out_value2, double *out_value3, SiftErrBuf *err) {
	SiftStatus status; SIFT_HOST_TRY(err, status) {
		Relation index = ptr, parent = NULL; Oid pidx = sift_conn_route_serving(heap, index, ((SiftConnSpecs *) specs)->c[num], &parent);
		*out_ptr2 = parent, *out_ptr3 = NULL; *out_result = 0;
		if (OidIsValid(pidx)) {
			Relation pi = index_open(pidx, AccessShareLock); SiftConnStamp now = {0}; bool v;
#ifdef SIFT_TESTING
			sift_col_test_inval(index);
#endif
			*out_ptr3 = pi; v = sift_conn_take(parent, pi, snap, &now) == SIFT_CONN_OK;
			*out_result = (*out_value = now.lineage, *out_value2 = v ? sift_conn_horizon(pi) : 0, *out_value3 = Max(pi->rd_rel->reltuples, 1), v);
		}
	} SIFT_HOST_CATCH(); return status;
}
SiftStatus sift_pg_f1_damage_index(const void *ptr, void *detail, SiftErrBuf *err) {
	CF_TRY(err, const SiftColSegment *seg = ptr;
		SIFT_DAMAGE_INDEX(seg->index, errmsg("sift index \"%s\" segment %llu is corrupted", RelationGetRelationName(seg->index), ULL(seg->entry.gen)), errdetail("%s", (const char *) detail),
			errhint("A VACUUM of pg_sift 4.2.1 to 4.3.5 could damage the liveness pages of a segment of more than 65,152 superblocks: SELECT * FROM sift.col_repair('%s') restores them, REINDEX rebuilds the index.", RelationGetRelationName(seg->index))));
}
SiftStatus sift_pg_f1_seg_mark_dirty(void *ptr, SiftErrBuf *err) { CF_TRY(err, SiftColSegment *seg = ptr; sift_seg_mark_dirty(seg->index, &seg->entry)); }
SiftStatus sift_pg_f1_unit_cache_create(void **out_result, SiftErrBuf *err) { CF_TRY(err, MemoryContext cx = sift_cache_create_context("sift cache unit buffers"); sift_cache_register(&r3_unit_spare_kind); *out_result = (void *) cx); }
SiftStatus sift_pg_f1_dead_cache_create(void **out_result, SiftErrBuf *err) { CF_TRY(err, MemoryContext cx = sift_cache_create_context("sift cache dead rows"); sift_cache_register(&r3_dead_kind); *out_result = (void *) cx); }
SiftStatus sift_pg_f1_cseg_dict_cached(void *seg, int64 col, void **out_result, SiftErrBuf *err) { CF_TRY(err, *out_result = (void *) sift_cseg_dict_cached(seg, (int) col, r3_dict_load)); }
SiftStatus sift_pg_f1_relation_get(uint64 hrel, int64 hatt, uint64 *out_result, void **out_ptr, bool *out_flag, int64 *out_num, bool *out_flag2, uint64 *out_value, SiftErrBuf *err) {
	CF_TRY(err, Relation rel = sift_relation_get((Oid) hrel); *out_ptr = RelationIsValid(rel) ? rel : NULL; *out_result = 0;
		if (RelationIsValid(rel)) {
			*out_flag = rel->rd_rel->relkind == RELKIND_RELATION && rel->rd_rel->relam == HEAP_TABLE_AM_OID, *out_num = RelationGetDescr(rel)->natts;
			if (hatt >= 1 && hatt <= *out_num) { Form_pg_attribute a = TupleDescAttr(RelationGetDescr(rel), (int) hatt - 1); *out_flag2 = !a->attisdropped, *out_value = a->atttypid; }
			*out_result = RelationGetNumberOfBlocks(rel);
		});
}
SiftStatus sift_pg_f1_read_buffer(void *ptr, uint64 value, uint64 blk, int64 att, bool wide, bool two, uint64 *out_result, int64 *out_num, SiftErrBuf *err) {
	CF_TRY(err, Relation rel = ptr; OffsetNumber off = (OffsetNumber) value; Buffer b = ReadBuffer(rel, (BlockNumber) blk); bool ok = false;
		LockBuffer(b, BUFFER_LOCK_SHARE); Page page = BufferGetPage(b);
		if (!PageIsNew(page) && !PageIsEmpty(page)) {
			OffsetNumber maxoff = PageGetMaxOffsetNumber(page);
			for (int hop = 0; hop < 2 && off >= FirstOffsetNumber && off <= maxoff; hop++) {
				ItemId lp = PageGetItemId(page, off);
				if (ItemIdIsRedirected(lp)) { off = ItemIdGetRedirect(lp); continue; }
				if (ItemIdIsNormal(lp) && ItemIdGetLength(lp) >= SizeofHeapTupleHeader) {
					HeapTupleData tup = {.t_data = (HeapTupleHeader) PageGetItem(page, lp), .t_len = ItemIdGetLength(lp)}; bool isnull;
					Datum v = heap_getattr(&tup, (AttrNumber) att, RelationGetDescr(rel), &isnull);
					if (!isnull) { *out_num = wide ? DatumGetInt64(v) : two ? (int64) DatumGetInt16(v) : (int64) DatumGetInt32(v); ok = true; }
				}
				break;
			}
		}
		UnlockReleaseBuffer(b); *out_result = ok);
}
void sift_pg_f1_hook(void *head) { ((SiftScopeFillHead *) head)->hook = (SiftColFill){.batch = r3_hook_batch, .stamp = r3_hook_stamp, .scope_journals = r3_hook_scope_journals, .scope_stamp = r3_hook_scope_stamp, .end = r3_hook_end}; }
void sift_pg_f1_fill_u(void *ptr, void *seg, uint64 value) { ((SiftCUnitView *) ptr)->fill = r3_unit_view_fill; ((SiftCUnitView *) ptr)->fill_seg = seg; ((SiftCUnitView *) ptr)->fill_u = (uint32) value; }
void sift_pg_f1_look(void *ptr, int64 kind) { ((DictLook *) ptr)->look = (SiftCDictLook){kind <= 1 ? r3_look_find : NULL, kind == 0 || kind == 2 ? r3_look_match : kind == 1 ? r3_look_match_blocks : NULL, r3_look_str}; }
void sift_pg_f1_dict_count(void *view, void *ptr, uint64 *out_result, void **out_view) { *out_view = view; *(SiftColDict *) *out_view = (SiftColDict){.n = ((DictLook *) ptr)->n, .get = r3_lazy_get, .gctx = ptr}; *out_result = 0; }
void sift_col_set_option(Relation index, const char *name, const char *value) { write_options(index, list_make1(makeDefElem((char *) name, value ? (Node *) makeString(pstrdup(value)) : NULL, -1)), value == NULL, true); }
void sift_col_set_options(Relation index, List *defs) { write_options(index, defs, false, false); }
void sift_cseg_probe_init(void) { sift_gprobe_ok = r3_probe_ok; sift_gprobe_open = r3_probe_open; sift_gprobe_close = r3_probe_close; sift_gprobe_key = r3_probe_key; }
