/*
 * src/host_pg/f1_leaf_b3.c - Flat SIFT_HOST_TRY PG C-API leaf dispatcher,
 * vtables, and SQL trampolines for Format 1 Slice B Group 3
 * (replacing f1_pg_reader.c, f1_pg_scan.c, f1_pg_store_ops.c, f1_pg_wbuf.c).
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
static bool rollup_is_done_cb(Relation index, uint64 gen, uint32 hash) { return sift_rs_b3_cb_u64(5, index, NULL, NULL, gen, hash) != 0; }
static const char *leaf_label_cb(Relation index, const SiftColDef *d) { return d->path[0] ? d->path : NameStr(TupleDescAttr(RelationGetDescr(index), d->attno - 1)->attname); }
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
static uint64 f1b3_reader_store_op(uint32 op, CpgCall *c) {
	switch (op) {
	case 2: return (uint64) (uintptr_t) ((const SiftSrcDict *) c->p[0])->get(((const SiftSrcDict *) c->p[0])->gctx, (uint32) c->u[0], c->p[1], c->p[2]);
	case 3: {
		Datum		d = DirectFunctionCall3(numeric_in, CStringGetDatum(c->p[0]), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1));
		uint32		len = VARSIZE_ANY(DatumGetPointer(d));
		return (memcpy(c->p[1], DatumGetPointer(d), len), pfree(DatumGetPointer(d)), len);
	}
	case 4: {
		Interval   *p = sift_col_lanes_interval(c->i[0], c->i[1], c->i[2]);
		memcpy(c->p[0], p, sizeof(Interval));
		return (pfree(p), 0);
	}
	case 5: return (sift_ctest_make(c->p[0], c->p[1], c->p[2], c->p[3]), 0);
	case 6: return (uint64) (int64) sift_colw_alts(c->p[0], c->p[1], c->p[2]);
	case 7: {
		Numeric		n = DatumGetNumeric((Datum) c->u[0]);
		return numeric_is_nan(n) ? 1 : !numeric_is_inf(n) ? 0 : DatumGetCString(DirectFunctionCall1(numeric_out, (Datum) c->u[0]))[0] == '-' ? 3 : 2;
	}
	case 8: return (uint64) (int64) sift_col_numeric_wide_key((int) c->i[0], (Datum) c->u[0], (SiftColRound) c->i[1], c->p[0], c->p[1]);
	case 9: return (sift_col_datum_values(c->p[0], (Datum) c->u[0], false, c->p[1]), 0);
	case 10: return (sift_col_interval_lanes(DatumGetIntervalP((Datum) c->u[0]), c->p[0], c->p[1], c->p[2]), 0);
	case 11: return (uint64) (uintptr_t) sift_col_numeric_image((Datum) c->u[0], c->p[0], c->p[1]);
	case 12: return (sift_col_shape_test(c->p[0], (Oid) c->u[0], (int) c->i[0], (Datum) c->u[1], c->p[1], c->p[2]), 0);
	case 13: return sift_col_shape_apply(c->p[0], c->p[1], c->p[2]);
	case 14: return sift_col_def_typid(c->p[0], c->p[1]);
	case 15: return (uint64) (uintptr_t) lappend(c->p[0], c->b[0] ? makeString(pnstrdup(c->p[1], (size_t) c->u[0])) : c->p[1]);
	case 16: {
		SiftColIndexMeta m = *sift_col_index_defs(c->p[0]);
		return (c->u[1] = m.heapoid, c->i[0] = m.natts, c->i[1] = m.ncols, c->p[1] = (void *) m.cols, c->p[2] = RelationGetDescr((Relation) c->p[0]), 0);
	}
	case 17: return (uint64) (uintptr_t) sift_col_att_expr(c->p[0], (int) c->i[0]);
	case 18: {
		SiftColIndexMeta *m = sift_col_index_meta(c->p[0], c->p[1]);
		c->i[0] = m->ncols, c->p[2] = (void *) m->cols;
		return (memcpy(c->p[3], &m->stats, sizeof(SiftColIndexStats)), 0);
	}
	case 19: return (sift_col_maint_tick((Oid) c->u[0], c->i[0]), 0);
	case 20: return (uint64) (int64) sift_srczone_preds(c->p[0], c->p[1], NULL, NULL, c->p[2], (int) c->i[0], c->p[3]);
	case 21: return (sift_col_unit_split(c->p[0], c->p[1]), 0);
	case 22: return sift_col_unit_bridge_may(c->p[0], c->p[1]);
	case 23: return (uint64) (int64) sift_col_unit_net_rows(c->p[0]);
	case 40: {
		Oid			relid = (Oid) c->u[0];
		char		rk = get_rel_relkind(relid);
		return c->b[0] ? ((rk == RELKIND_RELATION || rk == RELKIND_MATVIEW) && sift_f1_tbl_owns(relid))
			: (OidIsValid(sift_col_am_oid()) && get_rel_relam(relid) == sift_col_am_oid() && sift_col_index_oid_engine(relid) == SIFT_FORMAT_MAJOR && !sift_col_index_stale(relid));
	}
	case 41: return (c->b[1]) ? (sift_f1_rel_close(c->p[0]), 0) : (*(SiftF1Rel *) c->p[0] = sift_f1_rel_open((Oid) c->u[0], c->b[0]), 0);
	case 42: return (uint64) table_relation_size(c->p[0], MAIN_FORKNUM);
	case 43: return (uint64) (uintptr_t) sift_f1_found_leaf(c->p[0], c->p[1], (int) c->i[0]);
	case 44: return ((const SiftF1UnitSink *) c->p[0])->offer(((const SiftF1UnitSink *) c->p[0])->arg, c->p[1], c->p[2], c->p[3]);
	case 45: {
		SiftF1Src  *s = c->p[0];
		if (c->i[0] <= 8)
			return c->i[0] == 0 ? sift_f1_src_bridge_unit(s) : c->i[0] == 1 ? sift_f1_src_filter_key(s, c->p[1], c->p[2]) : c->i[0] == 2 ? sift_f1_src_filter_types(s, c->p[1], (uint32) c->u[0], c->p[2]) : c->i[0] == 3 ? sift_f1_src_text_pass(s) : c->i[0] == 4 ? (sift_f1_src_read_types(s, (int) c->i[1]), 0) : c->i[0] == 5 ? (sift_f1_src_read_presence(s, (int) c->i[1]), 0) : c->i[0] == 6 ? (sift_f1_src_put_num_match(s, (int) c->i[1], (uint32) c->u[0], (int) c->i[2]), 0) : c->i[0] == 7 ? (sift_f1_src_put_f8_int(s, (int) c->i[1], (int) c->i[2], c->d[0]), 0) : (sift_f1_src_fill_docs(s, c->p[1]), 0);
		switch ((int) c->i[0]) {
		case 9: return (sift_agg_vexpr_cover(s->quals, &s->in, c->p[1]), (uint64) (int64) sift_agg_vexpr_filter(s->vctx, s->quals, c->p[1], s->mask));
		case 10: return sift_f1_src_tid_narrow(s, c->p[1]);
		case 11: {
			if (!sift_f1_src_fetch_row(s, c->u[0]))
				return 0;
			for (int i = 0; i < (int) c->i[1]; i++)
				((Datum *) c->p[2])[i] = slot_getattr(s->fslot, ((const AttrNumber *) c->p[1])[i], &((bool *) c->p[3])[i]);
			return 1;
		}
		case 12:
			if (s->index_fetch)
				table_index_fetch_end(s->index_fetch);
			if (s->doc_estate)
				FreeExecutorState(s->doc_estate);
			ExecDropSingleTupleTableSlot(s->fslot), sift_f1_rel_close(&s->rels);
			sift_cache_delete_context(s->cx);
			return 0;
		case 13: return (sift_f1_src_bridge_begin(s, c->p[1]), 0);
		case 14: return (c->p[1]) ? (s->quals = sift_agg_vexpr_dup(s->cx, c->p[1]), 0) : 0;
		case 15: {
			const SiftF1Scan *scan = c->p[1];
			s->fslot = table_slot_create(s->rels.heap, NULL);
			if (!s->in.is_table)
				s->index_fetch = sift_table_index_fetch_begin(s->rels.heap);
			s->vctx = sift_vexpr_ctx_new(s->cx);
			if (scan->keep == NULL && s->tid_range)
				s->rd->select(s->src, sift_f1_src_tid_pages(s));
			return (sift_f1_src_bind_tests(s, scan), 0);
		}
		default: return 0;
		}
	}
	case 46: return (uint64) (c->b[0] ? sift_col_nan_numeric() : sift_col_key_numeric((int) c->i[0], c->i[1]));
	case 47: return (uint64) PointerGetDatum(cstring_to_text_with_len(c->p[0], (int) c->u[0]));
	case 48: return (uint64) (int64) (c->b[0] ? sift_srcfold_range(c->p[0], (int) c->i[0], (int) c->i[1], c->p[1]) : sift_srcfold_bounds(c->p[0], c->p[1]));
	case 49: {
		const SiftF1ReaderOps *rd = c->p[0];
		int			k = (int) c->i[0];
		return k == 0 ? (uint64) (uintptr_t) rd->open(c->p[1], c->p[2], c->p[3], c->p[4], c->p[5]) : k == 1 ? (rd->view_export(c->p[1], c->p[2]), 0) : k == 2 ? (rd->close(c->p[1]), 0) : k == 3 ? rd->nsb(c->p[1]) : k == 4 ? (rd->begin(c->p[1], (uint32) c->u[0], (uint32) c->u[1], c->p[2], (int) c->i[1]), 0) : k == 5 ? rd->next(c->p[1], c->p[2]) : k == 6 ? (rd->zone(c->p[1], c->p[2], (int) c->i[1], c->p[3]), 0) : k == 7 ? (uint64) (uintptr_t) rd->layout(c->p[1]) : k == 8 ? (rd->stats(c->p[1], c->p[2]), 0) : k == 9 ? (rd->pruned(c->p[1], c->p[2]), 0) : k == 10 ? (rd->split(c->p[1], c->p[2]), 0) : k == 11 ? rd->vet_needed(c->p[1], c->p[2]) : k == 12 ? (rd->read(c->p[1], c->p[2], (int) c->i[1], c->p[3]), 0) : k == 13 ? (rd->tids(c->p[1], c->p[2], c->p[3], (int) c->i[1], c->p[4]), 0) : k == 14 ? (rd->filter_types(c->p[1], c->p[2], (int) c->i[1], (uint32) c->u[0], c->p[3], c->p[4]), 0) : 0;
	}
	case 50: return equal(list_copy_head(c->p[0], list_length(c->p[0]) - 1), c->p[1]);
	case 51: {
		Jsonb	   *jb = DatumGetJsonbP((Datum) c->u[0]);
		return sift_agg_json_payload_member((const char *) jb, VARSIZE(jb), c->p[0], c->p[1], c->p[2], c->p[3]);
	}
	case 52:
		return c->b[0] ? (sift_agg_json_exception_raise((Oid) c->u[0], c->b[1], c->p[0], (uint32) c->u[1], c->p[1]), 0)
			: (uint64) (int64) sift_agg_json_exception_read((Oid) c->u[0], c->b[1], c->p[0], (uint32) c->u[1], c->p[1], c->p[2]);
	case 53: {
		F1ParScan  *s = c->p[0];
		if (c->i[0] == 0) {
			const bool	is_table = s->index == NULL;
			SiftSrcFoldArgs a = {.spec = s->spec, .stats = s->stats, .star = s->star, .emit = s->emit, .emit_arg = s->emit_arg, .host = is_table ? s->heap : s->index, .is_table = is_table, .quals = is_table ? s->quals->clauses : sift_srcfold_scankey_quals(s->index, s->keys, s->nkeys), .estate = is_table ? s->quals->estate : NULL};
			const SiftF1Scan ks = sift_f1_spec_scan(&s->key_scan, s->spec);
			s->view = c->u[0] > 0 ? c->p[1] : NULL, s->fold = sift_srcfold_new(&a, sift_mem_allocset_create(s->cx, "sift f1 parallel fold"));
			s->cube = s->star != NULL ? NULL : sift_f1_cube_begin(&(SiftSrcFoldArgs){.spec = a.spec, .stats = a.stats, .host = a.host, .is_table = is_table, .quals = a.quals, .estate = a.estate}, &ks, s->cx);
		} else if (c->i[0] == 1) {
			F1Morsel	m = {.s = s, .range = {.view = s->view, .sb_lo = (uint32) c->u[0], .sb_hi = (uint32) c->u[0] + (uint32) c->u[1]}, .cube = c->p[1] ? s->cube : NULL};
			if (!sift_srcfold_joins_none(s->fold)) {
				if (m.cube)
					sift_f1_cube_set_group(s->cube, c->p[1]);
				sift_srcfold_set_into(s->fold, c->p[1]);
				if (s->src == NULL)
					s->src = sift_srcfold_open(s->fold, open_morsel_cb, &m);
				else
					sift_f1_source_range(s->src, &m.range, m.cube);
				sift_srcfold_drain(s->fold, s->src);
			}
		} else if (c->i[0] == 2)
			sift_srcfold_unmatched(s->fold);
		else {
			if (s->src)
				s->src->close(s->src);
			sift_cache_delete_context(s->cx);
		}
		return 0;
	}
	case 54:
		if (c->i[0] == 0) {
			MemoryContext old = MemoryContextSwitchTo(c->p[2]);
			struct SiftStoreQuals *q = palloc0(sizeof(struct SiftStoreQuals));
			q->clauses = sift_srcfold_heap_quals(c->p[0], c->p[1]);
			MemoryContextSwitchTo(old);
			return (uint64) (uintptr_t) q;
		} else if (c->i[0] == 1) {
			void	  **a = c->p[0];
			bool		(*nc) (void *, const struct SiftTidBridge **) = a[9];
			SiftSrcFoldArgs fa = {.spec = a[0], .group = a[1], .stats = a[5], .star = a[6], .host = a[2], .is_table = c->b[0], .quals = a[3], .estate = a[4]};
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
			MemoryContextDelete(cx);
		} else if (c->i[0] == 2)
			return (uint64) (uintptr_t) sift_srcfold_scankey_quals(c->p[0], c->p[1], (int) c->i[1]);
		else {
			MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f1 zone arms");
			F1Open		o = {.cx = cx, .snap = c->p[4], .scan = c->p[5]};
			sift_srcfold_arms(c->p[0], c->p[1], &(SiftSrcFoldArgs){.host = c->p[3] ? c->p[3] : c->p[2], .is_table = c->p[3] == NULL, .quals = c->p[3] ? sift_srcfold_scankey_quals(c->p[3], (ScanKey) (uintptr_t) c->u[0], (int) c->i[1]) : NIL}, open_zone_cb, &o);
			MemoryContextDelete(cx);
		}
		return 0;
	case 55:
		switch ((int) c->i[0]) {
		case 0: return get_collation_isdeterministic((Oid) c->u[0]);
		case 1: return (deconstruct_array_builtin(DatumGetArrayTypeP((Datum) c->u[0]), TEXTOID, c->p[0], c->p[1], c->p[2]), 0);
		case 2: {
			const text *t = DatumGetTextPP((Datum) c->u[0]);
			return (c->p[0] = (void *) VARDATA_ANY(t), c->u[1] = VARSIZE_ANY_EXHDR(t), 0);
		}
		case 3: return (uint64) (uintptr_t) TextDatumGetCString((Datum) c->u[0]);
		case 4: return (uint64) (int64) f1_jsonb_ops.key_leaf((Oid) c->u[0], false, (AttrNumber) c->i[1], list_make1(makeString(c->p[0])));
		case 5: {
			int			key[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
			const SiftAggXDim *xdim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
			const SiftStarDim *dim[SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS];
			return (uint64) (int64) sift_agg_star_attr_pushes(c->p[0], c->p[1], xdim, dim, key, c->p[2]);
		}
		case 6: return (c->u[1] = getBaseType(exprType(c->p[0])), c->i[1] = exprTypmod(c->p[0]), 0);
		case 7: return getBaseType((Oid) c->u[0]);
		case 8: return (uint64) (unsigned char) get_typtype((Oid) c->u[0]);
		case 9: return (get_typlenbyval((Oid) c->u[0], c->p[0], c->p[1]), 0);
		case 10: return (uint64) (uintptr_t) get_attname((Oid) c->u[0], (AttrNumber) c->i[1], false);
		case 11: {
			Oid			opc = OidIsValid((Oid) c->u[0]) ? sift_default_btree_opclass((Oid) c->u[0]) : InvalidOid;
			return OidIsValid(opc) ? get_opclass_family(opc) : InvalidOid;
		}
		default: return 0;
		}
	case 56: {
		SiftF1Src  *s = c->p[0];
		return c->i[0] == 0 ? (f1_store_ops.delta->open(&s->delta, c->p[1]), 0)
			: c->i[0] == 1 ? (f1_store_ops.delta->next(&s->delta) != NULL)
			: c->i[0] == 2 ? (uint64) (uintptr_t) f1_store_ops.delta->changes(s, (uint32) c->u[0])
			: (f1_store_ops.delta->close(&s->delta), 0);
	}
	case 57: return sift_col_key_range_by(c->p[0], bound_keys_cb, c->p[1], c->p[2]);
	case 58:
		if (c->i[0] == 0) {
			Oid			opno = InvalidOid;
			Datum	   *vals = NULL;
			int			nvals = 0;
			const Var  *v = sift_col_or_consts(c->p[0], &opno, &vals, &nvals);
			return (c->u[1] = opno, c->p[1] = vals, c->i[1] = nvals, c->i[2] = v ? v->varattno : 0, c->u[2] = v ? v->vartype : InvalidOid, (uint64) (uintptr_t) v);
		}
		return c->i[0] == 1 ? (uint64) (uintptr_t) sift_f1_att_leaf(c->p[0], (int) c->i[1])
			: (uint64) (int64) sift_col_shape_op(c->p[0], get_op_opfamily_strategy((Oid) c->u[0], ((Relation) c->p[1])->rd_opfamily[(int) c->i[1]]));
	case 59:
		if (c->i[0] == 0) {
			sift_shm_register_before_exit(worker_exit_cb, ObjectIdGetDatum(MyDatabaseId)), c->u[1] = MyDatabaseId;
			if (rollup_shared == NULL)
				rollup_shared = sift_dsm_try("pg_sift_col_rollup", (Size) c->u[0], rollup_init);
			if (rollup_shared == NULL)
				ereport(LOG, (errmsg("sift: the rollup refresh worker has no queue to serve: %s", sift_dsm_why())));
			return (uint64) (uintptr_t) rollup_shared;
		} else if (c->i[0] == 1) {
			if (rollup_shared == NULL)
				rollup_shared = sift_dsm_join("pg_sift_col_rollup", (Size) c->u[0], rollup_init);
			return (uint64) (uintptr_t) rollup_shared;
		} else if (c->i[0] == 2) {
			MemoryContext cx = CurrentMemoryContext, rcx = AllocSetContextCreate(cx, "sift rollup request", ALLOCSET_SMALL_SIZES);
			char		oid[16];
			uint64		gen = 0;
			bool		ok = false, failed = false;
			snprintf(oid, sizeof(oid), "%u", (Oid) c->u[0]);
			const char *volatile name = MemoryContextStrdup(rcx, oid);
			PG_TRY();
			{
				const char *nm = name;
				SIFT_RS_CALL(NULL, sift_rs_rollup_tx_body(c->p[0], &nm, rcx, &gen, &ok, &_sift_eb));
				name = nm;
			}
			PG_CATCH();
			{
				sift_maint_worker_failed("sift_col", (Oid) c->u[0], name, rcx);
				failed = true;
			}
			PG_END_TRY();
			MemoryContextSwitchTo(cx);
			MemoryContextDelete(rcx);
			return (c->b[0] = ok, c->b[1] = failed, c->u[1] = gen, 0);
		} else if (c->i[0] == 10)
			return sift_col_pagg_hash(c->p[0]);
		else if (c->i[0] == 11)
			return (uint64) PointerGetDatum(cstring_to_text(c->p[0]));
		else if (c->i[0] == 12)
			return (sift_check_maintain((Oid) c->u[0]), 0);
		else if (c->i[0] == 13) {
			CHECK_FOR_INTERRUPTS();
			return 0;
		}
		return (sift_col_choices_say(NULL, c->p[0], SIFT_CHOICE_CAP, false), 0);
	default: return 0;
	}
}
static uint64 f1b3_scan_wbuf_op(uint32 op, CpgCall *c) {
	switch (op) {
	case 84: return (uint64) (uintptr_t) sift_col_log(c->p[0]);
	case 85: {
		const SiftColVisibility *v = c->p[0];
		return c->i[0] == 0 ? (v->sb_mask(v->arg, (uint32) c->u[0], c->p[1]), 0) : c->i[0] == 3 ? (uint64) (int64) v->filter_page(v->arg, (BlockNumber) c->u[0], c->p[1]) : c->i[0] == 4 && v->stream ? (v->stream(v->arg, c->p[1], c->p[2], c->b[0]), 0) : c->i[0] == 5 && v->counters ? (v->counters(v->arg, c->p[1]), 0) : c->i[0] == 6 ? (sift_vis_end(&((SiftColSource *) c->p[0])->vis), 0) : 0;
	}
	case 89: {
		MemoryContext old = MemoryContextSwitchTo(c->p[0]);
		void	   *r = bms_add_member((Bitmapset *) c->p[1], (int) c->i[0]);
		MemoryContextSwitchTo(old);
		return (uint64) (uintptr_t) r;
	}
	case 90: return c->i[0] == 3 ? (sift_ccodes_below(c->p[0], (uint32) c->u[0], (uint32) c->u[1]), 0) : c->i[0] == 4 ? (sift_cdict_match(c->p[0], (SiftColOp) c->i[1], c->p[1], 1, c->p[2]), 0) : c->i[0] == 8 ? (uint64) (int64) sift_cgord_str_order(c->p[0], (uint32) c->u[0], c->p[1], (uint32) c->u[1], (uint32) c->u[2]) : (sift_cseg_decode_unit_leaves(c->p[0], (uint32) c->u[0], c->p[1], c->p[2]), 0);
	case 91: return (uint64) (uintptr_t) sift_cache_create_context_in(c->p[0], c->p[1]);
	case 92: {
		Relation	heap = c->p[0];
		Oid			relid = RelationGetRelid(heap);
		if (!((uint32) c->u[0] & SIFT_COLO_NOACL) && pg_class_aclcheck(relid, GetUserId(), ACL_SELECT) != ACLCHECK_OK)
			aclcheck_error(ACLCHECK_NO_PRIV, OBJECT_TABLE, RelationGetRelationName(heap));
		if (check_enable_rls(relid, InvalidOid, true) == RLS_ENABLED)
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift_col indexes cannot be used on table \"%s\", which has row-level security", RelationGetRelationName(heap)), errhint("Run the statement as the table owner or as a role with BYPASSRLS; the normal plan applies the policies.")));
		return 0;
	}
	case 93:
#ifdef SIFT_TESTING
		if (c->i[0] == 0 && sift_test_col_read_fail > 0 && --sift_test_col_read_fail == 0)
			ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("sift test: the read of leaf %d failed", (int) c->i[1])));
		else if (c->i[0] == 1 && sift_test_col_gkept_fail)
			elog(ERROR, "kept order of the write buffer: injected failure before the order takes its new arrays"); /* check-errors: allow */
		else if (c->i[0] == 2)
			SIFT_COL_OPEN_GATE();
		else if (c->i[0] == 3) {
			SiftColSource *src = c->p[0];
			const ColUnit *cu = c->p[1];
			Buffer		buf = ReadBuffer(src->heap, (BlockNumber) c->u[0]);
			Page		page;
			ItemId		lp;
			LockBuffer(buf, BUFFER_LOCK_SHARE);
			page = BufferGetPage(buf);
			lp = (OffsetNumber) c->u[1] <= PageGetMaxOffsetNumber(page) ? PageGetItemId(page, (OffsetNumber) c->u[1]) : NULL;
			if (lp && ItemIdIsNormal(lp)) {
				HeapTupleHeader th = (HeapTupleHeader) PageGetItem(page, lp);
				elog(LOG, "sift_col paranoid: (%u,%u) %s unit sb %u gen %llu: tuple xmin %u xmax %u infomask %x ctid (%u,%u); snapshot %u:%u; page all-visible flag %d", (uint32) c->u[0], (uint32) c->u[1], cu->lane ? "lane" : "stored", cu->sb, cu->seg ? (unsigned long long) cu->seg->entry.gen : 0ULL, HeapTupleHeaderGetRawXmin(th), HeapTupleHeaderGetRawXmax(th), th->t_infomask, ItemPointerGetBlockNumber(&th->t_ctid), ItemPointerGetOffsetNumber(&th->t_ctid), src->snap->xmin, src->snap->xmax, PageIsAllVisible(page));
			} else
				elog(LOG, "sift_col paranoid: (%u,%u) %s unit sb %u gen %llu: line pointer %s; snapshot %u:%u; page all-visible flag %d", (uint32) c->u[0], (uint32) c->u[1], cu->lane ? "lane" : "stored", cu->sb, cu->seg ? (unsigned long long) cu->seg->entry.gen : 0ULL, !lp ? "past the page" : ItemIdIsDead(lp) ? "dead" : ItemIdIsRedirected(lp) ? "redirect" : "unused", src->snap->xmin, src->snap->xmax, PageIsAllVisible(page));
			UnlockReleaseBuffer(buf);
		}
#endif
		return 0;
	case 95:
		switch ((int) c->i[0]) {
		case 0: {
			SiftColSource *src = MemoryContextAllocAligned(c->p[3], sizeof(SiftColSource), 128, 0);
			return (memset(src, 0, offsetof(SiftColSource, tests)), (src->heap = c->p[0], src->index = c->p[1], src->mcxt = c->p[3], src->flags = (uint32) c->u[0], src->schema = c->p[2], src->arena = AllocSetContextCreate(c->p[3], "sift_col arena", ALLOCSET_START_SMALL_SIZES), src->scan = AllocSetContextCreate(c->p[3], "sift_col scan", ALLOCSET_START_SMALL_SIZES), (uint64) (uintptr_t) src));
		}
		case 1: return (PredicateLockRelation(c->p[0], c->p[1]), 0);
		case 4:
			if (c->b[0])
				sift_lane_layout_error(c->p[0], "column definitions");
			return sift_dir_layout_differs(c->p[0], (uint32) c->u[0]);
		case 6: {
			Relation	rel = NULL;
			AttrNumber	a = 0, b = 0;
			Oid			bt = c->i[1] == 0 ? sift_scope_relation_index(c->p[0], c->p[1], c->p[2], &rel, &a, &b) : sift_scope_hop_index(c->p[0], c->p[1], c->p[2], (int) c->i[1], &rel, &a, &b);
			return (c->p[3] = rel, c->i[2] = a, c->i[3] = b, bt);
		}
		case 7: return (uint64) (uintptr_t) sift_keymap_transient(c->p[0], (AttrNumber) c->i[1]);
		case 8: return (c->b[0] ? sift_keymap_release(c->p[0]) : sift_keymap_hold(c->p[0]), 0);
		case 9: return (uint64) (uintptr_t) sift_scope_specs(c->p[0]);
		case 10: return (uint64) (uintptr_t) RegisterSnapshot(c->p[0]);
		case 11: return (sift_quarantine_net(c->p[0], (uint32) c->u[0]), 0);
		case 12: return (uint64) (uintptr_t) sift_cache_create_context(c->p[0]);
		case 13: return SearchSysCacheExists1(DATABASEOID, ObjectIdGetDatum((Oid) c->u[0]));
		case 14:
			if (c->i[1] == 0)
				SIFT_INVARIANT(false, "%s", (const char *) c->p[0]);
			else if (c->i[1] == 1)
				corrupt("%s", (const char *) c->p[0]);
			else if (c->i[1] == 2)
				SIFT_DAMAGE_DATA(c->p[1], errmsg("%s", (const char *) c->p[0]));
			else
				SIFT_DAMAGE_INDEX(c->p[1], errmsg("%s", (const char *) c->p[0]), errhint("%s", (const char *) c->p[2]));
			return 0;
		default: return 0;
		}
	case 120: {
		const SiftColRel *r = sift_col_rel(c->p[0]); /* check-memory: allow no lock or catalog read before last use */
		return (c->p[1] = (void *) r->schema, *(SiftCWbufHint *) c->p[2] = r->f1->hint, 0);
	}
	case 121: {
		Oid			heapoid = (Oid) c->u[0];
		SharedInvalidationMessage msg = {.rc = {.id = SHAREDINVALRELCACHE_ID, .dbId = MyDatabaseId, .relId = heapoid}};
		return (CacheInvalidateRelcacheByRelid(heapoid), SendSharedInvalidMessages(&msg, 1), 0);
	}
	case 122: return (sift_dir_update(c->p[0], &(SiftDirChange){.fn = c->i[0] == 0 ? or_ovf_cb : set_ref_cb, .arg = c->p[1], .extra = InvalidBuffer}), 0);
	case 123:
		switch ((int) c->i[0]) {
		case 1: {
			int			lane = 0;
			Buffer		buf = sift_lane_lock_tail(c->p[0], c->u[0], c->p[1], SIFT_LANES, &lane);
			return (c->i[1] = lane, (uint64) (int64) buf);
		}
		case 2: {
			SiftPageEdit ed;
			Buffer		buf = (Buffer) c->i[1];
			sift_page_edit_begin(&ed, buf, SIFT_PAGE_DATA_OFFSET + (Size) c->u[0]);
			if (c->b[0]) {
				const ItemPointerData *tids = c->p[1];
				const uint16 *flags = c->p[2];
				const char *const *pays = c->p[3];
				const Size *lens = c->p[4];
				const WbufKey *keys = c->p[5];
				for (int i = 0; i < (int) c->i[2]; i++)
					wbuf_put_piece(ed.page, &tids[i], flags[i], pays[i], lens[i], c->b[1] ? &keys[i] : NULL);
			} else {
				PieceArg   *pa = c->p[1];
				wbuf_put_piece(ed.page, pa->tid, pa->flags, pa->payload, pa->len, pa->key);
			}
			sift_page_edit_end(c->p[0], &ed, 1), c->u[1] = BufferGetBlockNumber(buf);
			UnlockReleaseBuffer(buf);
			return 0;
		}
		case 3: {
			bool		crossed = false;
			Buffer		cur = sift_lane_grow(c->p[0], c->u[0], (BlockNumber) c->u[1], (int) c->i[1], (Buffer) c->i[2], (Size) c->u[2], (uint32) c->u[3], c->b[0] ? fill_piece_cb : NULL, c->p[1], &crossed);
#ifdef SIFT_TESTING
			if (sift_cwbuf_fail_grow > 0 && --sift_cwbuf_fail_grow == 0)
				elog(ERROR, "sift_col write buffer: injected failure after a page link"); /* check-errors: allow */
#endif
			return (c->b[1] = crossed, (uint64) (int64) cur);
		}
		case 10: return sift_lane_seal(c->p[0], c->b[0], (Size) c->u[0], (uint16) c->u[1], SIFT_SEG_ROOTS_NOW, (uint32) c->u[2], c->b[1] ? quarter_unit_cb : has_rows_cb);
		case 11: return sift_lane_rotate(c->p[0], (Size) c->u[0], (uint16) c->u[1], SIFT_SEG_ROOTS_NOW);
		case 13: {
			Buffer		buf = sift_lane_read_locked(c->p[0], (BlockNumber) c->u[0], SIFT_BUF_LOCK_SHARE);
			sift_store_check_page(c->p[0], buf, SIFT_PT_WBUFDATA, c->u[1]);
			memcpy(c->p[1], BufferGetPage(buf), BLCKSZ), c->u[2] = PageGetLSN(BufferGetPage(buf));
			UnlockReleaseBuffer(buf);
			return 0;
		}
		default: return 0;
		}
	case 124:
		if (c->i[0] == 0) {
			Relation	index = c->p[0];
			B3RefFetchEnv *e = c->p[1];
			*e = (B3RefFetchEnv){.tmp = AllocSetContextCreate(CurrentMemoryContext, "sift col write buffer refs", ALLOCSET_DEFAULT_SIZES)};
			return (e->old = MemoryContextSwitchTo(e->tmp), e->rowcxt = sift_mem_allocset_create(e->tmp, "sift col write buffer ref row"), e->heap = table_open(index->rd_index->indrelid, AccessShareLock), e->rel = sift_col_rel_private(index, e->tmp), e->info = BuildIndexInfo(index), e->estate = CreateExecutorState(), e->ec = GetPerTupleExprContext(e->estate), e->slot = table_slot_create(e->heap, NULL), e->fetch = sift_table_index_fetch_begin(e->heap), e->nblocks = RelationGetNumberOfBlocks(e->heap), (uint64) (uintptr_t) e->rel->schema);
		} else if (c->i[0] == 1) {
			B3RefFetchEnv *e = c->p[0];
			ItemPointerData t = *(const ItemPointerData *) c->p[1];
			TransactionId xmin = (TransactionId) c->u[0];
			bool		again = false, dead = false;
			int			what = 1;
			if (ItemPointerGetBlockNumber(&t) < e->nblocks && table_index_fetch_tuple(e->fetch, &t, SnapshotAny, e->slot, &again, &dead)) {
				bool		root = ItemPointerGetOffsetNumber(&t) == ItemPointerGetOffsetNumber((const ItemPointerData *) c->p[1]);
				bool		sf;
				HeapTupleHeader th = ExecFetchSlotHeapTuple(e->slot, false, &sf)->t_data;
				what = !root ? 0 : HeapTupleHeaderXminFrozen(th) ? (GlobalVisCheckRemovableXid(e->heap, xmin) ? 0 : 2) : (TransactionIdEquals(HeapTupleHeaderGetRawXmin(th), xmin) ? 0 : 1);
			}
			if (what == 0) {
				Datum		values[INDEX_MAX_KEYS];
				bool		isnull[INDEX_MAX_KEYS];
				e->ec->ecxt_scantuple = e->slot, FormIndexDatum(e->info, e->slot, e->estate, values, isnull), sift_col_make_row(e->rel, c->p[1], values, isnull, c->p[2], e->rowcxt);
			}
			return (uint64) (int64) what;
		} else if (c->i[0] == 2) {
			ResetPerTupleExprContext(((B3RefFetchEnv *) c->p[0])->estate);
			MemoryContextReset(((B3RefFetchEnv *) c->p[0])->rowcxt);
			return 0;
		} else {
			B3RefFetchEnv *e = c->p[0];
			table_index_fetch_end(e->fetch), ExecDropSingleTupleTableSlot(e->slot), FreeExecutorState(e->estate), table_close(e->heap, AccessShareLock);
			MemoryContextSwitchTo(e->old);
			sift_cache_delete_context(e->tmp);
			return 0;
		}
	case 125:
		switch ((int) c->i[0]) {
		case 0: return (uint64) (uintptr_t) tuplesort_begin_datum(BYTEAOID, ByteaLessOperator, InvalidOid, false, (int) c->i[1], NULL, TUPLESORT_RANDOMACCESS);
		case 1: {
			bytea	   *d = palloc(VARHDRSZ + (Size) c->u[0]);
			return (SET_VARSIZE(d, VARHDRSZ + (Size) c->u[0]), memcpy(VARDATA(d), c->p[1], (Size) c->u[0]), tuplesort_putdatum(c->p[0], PointerGetDatum(d), false), pfree(d), 0);
		}
		case 2: return (tuplesort_performsort(c->p[0]), 0);
		case 3: {
			Datum		d;
			bool		isnull;
			if (!tuplesort_getdatum(c->p[0], true, true, &d, &isnull, NULL))
				return 0;
			bytea	   *rec = (bytea *) DatumGetPointer(d);
			Size		l = VARSIZE_ANY_EXHDR(rec);
			uint8	   *copy = palloc(Max(l, 1));
			return (memcpy(copy, VARDATA_ANY(rec), l), pfree(rec), (c->p[1] = copy, c->u[1] = l, 1));
		}
		case 4: return (tuplesort_rescan(c->p[0]), 0);
		case 5: return (tuplesort_end(c->p[0]), 0);
		default: return 0;
		}
	case 126:
		switch ((int) c->i[0]) {
		case 0: case 1: case 2: case 3: case 5: case 7: return c->i[0] == 0 ? (uint64) (uintptr_t) sift_cbatch_create(c->p[0], c->p[1]) : c->i[0] == 1 ? (sift_cbatch_reset(c->p[0], (uint32) c->u[0]), 0) : c->i[0] == 2 ? (sift_cbatch_add(c->p[0], c->p[1]), 0) : c->i[0] == 3 ? (sift_cbatch_mark_dead(c->p[0], c->p[1], (int) c->i[1]), 0) : c->i[0] == 5 ? sift_cache_commit() : (uint64) (uintptr_t) GenerationContextCreate(CurrentMemoryContext, "sift col write buffer records", 8192, 65536, 1048576);
		case 8:
			SIFT_TEST_GATE(sift_test_rebuild_gate, 11);
			return 0;
		case 9:
#ifdef USE_ASSERT_CHECKING
		{
			Relation	heap = relation_open(((Relation) c->p[0])->rd_index->indrelid, AccessShareLock);
			Buffer		buf = InvalidBuffer;
			for (const char *cur = c->p[1], *end = cur + (Size) c->u[0]; cur < end;) {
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
			return 0;
		default: return 0;
		}
	case 127:
		switch ((int) c->i[0]) {
		case 0: return RelidByRelfilenumber((Oid) c->u[0], (RelFileNumber) c->u[1]);
		case 2: {
			void	   *a = arena_failed_pg ? NULL : sift_dsm_try(ARENA_NAME, (Size) c->u[0], arena_init_cb);
			if (!arena_failed_pg && !a) {
				char		why[200];
				arena_failed_pg = true;
				strlcpy(why, sift_dsm_why(), sizeof(why));
				if (sift_shm_first(ARENA_NAME, why))
					ereport(LOG, (errmsg("sift: the references of the write buffers are not shared with other backends: %s", why)));
			}
			return (uint64) (uintptr_t) a;
		}
		case 3: {
			char		name[48];
			return (snprintf(name, sizeof(name), "%s_seg%d", ARENA_NAME, (int) c->i[1]), (uint64) (uintptr_t) sift_dsm_try(name, (Size) c->u[0], seg_init_cb));
		}
		case 4: return (ConditionVariableSleep(&((B3ArenaHead *) c->p[0])->rebuilt, sift_wait_event(SIFT_WAIT_ARENA)), 0);
		case 5: {
			HeapTuple	tup = SearchSysCache1(RELOID, ObjectIdGetDatum((Oid) c->u[0]));
			Form_pg_class cls = HeapTupleIsValid(tup) ? (Form_pg_class) GETSTRUCT(tup) : NULL;
			bool		open = cls && cls->relpersistence != RELPERSISTENCE_TEMP && cls->relfilenode == (RelFileNumber) c->u[1];
			Relation	index;
			if (HeapTupleIsValid(tup))
				ReleaseSysCache(tup);
			return (!open || !(index = try_relation_open((Oid) c->u[0], AccessShareLock))) ? 0 : (index->rd_locator.relNumber != (RelFileNumber) c->u[1]) ? (relation_close(index, AccessShareLock), 0) : (uint64) (uintptr_t) index;
		}
		case 6: {
			Relation	index = try_relation_open((Oid) c->u[0], RowExclusiveLock);
			if (index != NULL) {
				Oid			heapoid = index->rd_index->indrelid;
				if (ConditionalLockRelationOid(heapoid, RowExclusiveLock)) {
					sift_col_maint_after_seal(index);
					UnlockRelationOid(heapoid, RowExclusiveLock);
				}
				relation_close(index, RowExclusiveLock);
			}
			return 0;
		}
		case 7: {
			char		why[200];
			strlcpy(why, sift_dsm_why(), sizeof(why));
			if (sift_shm_first(ARENA_NAME "_seg", why))
				ereport(LOG, (errmsg("sift: the pool of the write buffer references takes no more memory: %s", why)));
			return 0;
		}
		default: return 0;
		}
	default: return 0;
	}
}
SiftStatus sift_f1b3_op(uint32 op, CpgCall *c, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		c->u[0] = op < 80 ? f1b3_reader_store_op(op, c) : f1b3_scan_wbuf_op(op, c);
	}
	SIFT_HOST_CATCH();
	return st;
}
uint64 sift_f1b3_q(uint32 op, CpgCall *c) {
	switch (op) {
	case 1: return (c->d[0] = ((const Relation) c->p[0])->rd_rel->reltuples, 0);
	case 2: return (uint64) (uintptr_t) r3_dict_full;
	case 4: return (uint64) (uintptr_t) NameStr(TupleDescAttr((TupleDesc) c->p[0], (int) c->i[0] - 1)->attname);
	case 5: return SharedInvalidMessageCounter;
	case 6: {
		SiftF1Src  *s = c->p[0];
		int			i = (int) c->i[0];
		s->vec[i] = sift_agg_in_vec(&s->in.col[i], s->data[i], s->valid[i], s->has_nan[i] ? s->nan[i] : NULL, (uint16) c->u[0], s->typlen[i], s->typbyval[i]);
		return 0;
	}
	case 7: return (c->p[1] = ((const EState *) c->p[0])->es_query_cxt, c->p[2] = ((const EState *) c->p[0])->es_snapshot, 0);
	case 8: return (uint64) (uintptr_t) strVal(llast(c->p[0]));
	case 9: return (uint64) ((const Const *) c->p[0])->constvalue;
	case 10: return (uint64) (uintptr_t) (c->i[0] == 0 ? &sift_f1_idx_reader : &sift_f1_tbl_reader);
	case 12: return (uint64) (int64) sift_col_rel(c->p[0])->first[(AttrNumber) c->i[0]];
	case 13:
		if (c->i[0] == 0)
			((struct SiftStoreQuals *) c->p[0])->estate = ((ExprContext *) c->p[1])->ecxt_estate;
		else
			c->p[1] = ((const struct SiftStoreQuals *) c->p[0])->clauses, c->p[2] = ((const struct SiftStoreQuals *) c->p[0])->estate;
		return 0;
	case 14: return c->p[0] && IsA(c->p[0], Var) ? (uint64) (int64) ((const Var *) c->p[0])->varattno : 0;
	case 15: return (((SiftF1Src *) c->p[0])->base = (SiftAggSource){.next = f1_next_tramp, .fetch = sift_f1_src_fetch, .close = sift_b3_f1_close, .granules = sift_b3_f1_granules, .raise = sift_f1_src_raise}, 0);
	case 16: return (sift_store_ops_register(&f1_store_ops), 0);
	case 17:
		switch ((int) c->i[0]) {
		case 3:
			SIFT_COL_JITTER();
			return 0;
		case 7: return sift_colk->bits_count(c->p[0], (uint32) c->u[0]);
		case 8: return sift_colk->bits_to_idx(c->p[0], (uint32) c->u[0], (uint32) c->u[1], c->p[1]);
		case 9: return (sift_colk->bits_to_flags(c->p[0], (uint32) c->u[0], c->p[1]), 0);
		case 10: return (uint64) (uintptr_t) GetMemoryChunkContext(c->p[0]);
		case 12: return (*(RelFileLocator *) c->p[1] = ((const SiftColSource *) c->p[0])->index->rd_locator, 0);
		case 14: return (uint64) (uintptr_t) ((MemoryContext) c->p[0])->parent;
		case 15: return (sift_sr_ahead(&((SiftColSegment *) c->p[0])->sr, sift_rs_cursor_ahead, c->p[1], sift_cseg_units_len(c->p[0])), 0);
		case 16: return (sift_cache_register(c->i[1] == 0 ? &r3_gkept_kind : c->i[1] == 1 ? &wbuf_lookup_kind : &wbuf_sets_kind), 0);
		case 18:
#ifdef SIFT_TESTING
			c->b[0] = sift_test_no_heapfree, c->b[1] = sift_test_hf_ignore_tombs, c->b[2] = sift_test_hf_ignore_stamp, c->b[3] = sift_test_col_open_all;
#endif
			return IsolationIsSerializable();
		case 20: return (uint64) (uintptr_t) dv_unit_cb;
		case 21: return (((SiftColSource *) c->p[0])->visibility = (SiftColVisibility){vis_sb_mask, vis_filter_page, vis_counters, &((SiftColSource *) c->p[0])->vis, vis_stream}, 0);
		case 22: return (uint64) (uintptr_t) ((const SiftTombLog *) c->p[0])->dv_oldest;
		case 23: return (c->i[1] = ((const Snapshot) c->p[0])->snapshot_type, ((const Snapshot) c->p[0])->xmin);
		case 24: return SIFT_CGORD_FREE_CAP(c->b[0]);
		case 25: return SIFT_CGORD_MEM_CAP(c->b[0], c->u[0]);
		default: return 0;
		}
	case 18:
		switch ((int) c->i[0]) {
		case 2: return (uint64) (uintptr_t) rollup_shared;
		case 3: return (uint64) (uintptr_t) rollup_is_done_cb;
		case 4: return (uint64) (uintptr_t) leaf_label_cb;
		case 7:
#ifdef SIFT_TESTING
			c->i[1] = sift_test_col_rollup_panic, c->i[2] = sift_test_col_refresh_sleep_ms;
#endif
			return 0;
		case 8: return (uint64) sift_col_options(c->p[0])->write_buffer_limit;
		case 9: {
#ifdef SIFT_TESTING
			if (sift_test_wbuf_key_leaf != -2)
				return (uint64) (int64) sift_test_wbuf_key_leaf;
#endif
			const SiftColRel *r = sift_col_rel(c->p[0]); /* check-memory: allow no lock or catalog read before last use */
			return (uint64) (int64) (!sift_col_wbuf_key_range || r->nscope > 0 ? -1 : sift_col_int_cut_leaf(r));
		}
		case 10: return (*(RelFileLocator *) c->p[1] = ((Relation) c->p[0])->rd_locator, 0);
		case 11: return ((Relation) c->p[0])->rd_rel->reltablespace;
		case 12: return RelationNeedsWAL(((Relation) c->p[0]));
		case 13: return RelationUsesLocalBuffers(((Relation) c->p[0]));
		case 14: return (sift_col_rel(c->p[0])->f1->hint = *(const SiftCWbufHint *) c->p[1], 0);
		case 15: return SiftLaneRoom(BufferGetPage((Buffer) c->i[1]));
		case 16: return PageGetLSN((Page) c->p[0]);
		case 20: return (sift_shm_register_before_exit(arena_exit_cb, 0), 0);
		case 21: return SIFT_RING_SLOT(written_ring, 4);
		case 24: return c->p[0] && is_orclause(c->p[0]);
		case 25: return (uint64) (uintptr_t) ((const BoolExpr *) c->p[0])->args;
		case 26: return (uint64) (uintptr_t) sift_col_rel(c->p[0]);
		case 28: return sift_collate_is_c((Oid) c->u[0]);
		case 30: return (ConditionVariableCancelSleep(), 0);
		default: return 0;
		}
	default: return 0;
	}
}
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
