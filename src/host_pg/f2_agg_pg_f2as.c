/*
 * host_pg/f2_agg_pg_f2as.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf dispatcher,
 * SiftStoreOps vtable, format registration, and static C callback trampolines
 * for `r3_f2as_ffi` (scan, sink, ord, store, preagg, map_dim execution).
 */
/* check-memory: allow-allocs bounded per-query/per-granule */
#include "host_pg/f2_agg_pg.h"
#include "access/genam.h"
#include "access/table.h"
#include "nodes/extensible.h"
#include "pgstat.h"
#include "storage/lmgr.h"
#include "utils/hsearch.h"
#include "agg/cost/card.h"
#include "agg/cost/cost.h"
#include "agg/cost/derived_preagg.h"
#include "agg/cost/model.h"
#include "agg/engine.h"
#include "agg/fuse/fuse.h"
#include "agg/hybrid/hybrid.h"
#include "agg/par/run.h"
#include "agg/pipe.h"
#include "agg/plan/preagg_am.h"
#include "agg/scope/route.h"
#include "agg/scope/scope.h"
#include "agg/star/run.h"
#include "agg/unnest/cells_int.h"
#include "agg/unnest/pairs.h"
#include "agg/vet.h"
#include "col/am.h"
#include "col/am/format_ops.h"
#include "col/f2/agg/bridge.h"
#include "col/f2/agg/colstat.h"
#include "col/f2/agg/format.h"
#include "col/f2/agg/map_preagg_int.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/agg/preagg_live_int.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/read.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/agg/scope/int.h"
#include "col/f2/agg/synopsis.h"
#include "col/f2/cache.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/del/delvec.h"
#include "col/f2/derived/coverage.h"
#include "col/f2/key_sig.h"
#include "col/f2/l0/slab.h"
#include "col/f2/l0/stage.h"
#include "col/f2/marks.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/plan_stream.h"
#include "col/f2/point_dir.h"
#include "col/f2/prefetch/prefetch.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "col/f2/scan/ord_int.h"
#include "col/f2/scan/ord_stream.h"
#include "col/f2/scan/par_int.h"
#include "col/f2/sink/ext_int.h"
#include "col/f2/slab_view.h"
#include "col/f2/store/ops_int.h"
#include "col/f2/store/scan_int.h"
#include "col/f2/tier/host.h"
#include "col/f2/tier/prefetch.h"
#include "col/granule/granule.h"
#include "core/bounds.h"
#include "core/cachebudget.h"
#include "core/catname.h"
#include "core/memtrack.h"
#include "core/store/ops.h"
#include "table/f2/col_delta/col_delta.h"
#include "table/f2/col_delta/dir_cov.h"
#include "table/f2/tbl.h"

#pragma GCC diagnostic ignored "-Wmissing-prototypes"

typedef struct SiftF2AsPgReq
{
	void	   *p[12];
	uint64		u64[6];
	int64		i64[4];
	double		f64[4];
	uint32		u32[6];
	int32		i32[6];
	bool		b[6];
} SiftF2AsPgReq;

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

const SiftStoreOps sift_f2_store_ops = {
	.delta = &sift_f2_delta_ops, .name = "f2", .owns_rel = sift_r3_rs_f2_owns_rel, .schema = sift_r3_rs_f2_schema,
	.stats = sift_r3_rs_f2_stats, .cached_open = sift_r3_rs_f2_cached_open, .range_prune = sift_f2_agg_range_prune,
	.card_view = sift_r3_rs_f2_card_view, .card_leaf = sift_r3_rs_f2_card_leaf, .open = sift_r3_rs_f2_open,
	.leaf_holds = sift_f2_ops_leaf_holds, .order = &sift_f2_order_ops, .preagg = &sift_f2_preagg_ops,
	.scope = &sift_f2_scope_ops, .hybrid = &sift_f2_hybrid_ops, .gpu = &sift_f2_gpu_ops,
	.zone = &sift_f2_zone_ops, .dict = &sift_f2_dict_ops, .par = &sift_f2_par_ops, .jsonb = &sift_f2_jsonb_ops
};

void
sift_f2_agg_format_init(void)
{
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
static void f2as_store_unit_cb(void *a, SiftPlanStream *st, const SiftPartitionEntry *e, const SiftPartTailView *tv, uint64 v pg_attribute_unused(), const SiftPartDesc *d) { sift_r3_rs_cb_dispatch(2, a, st, (void *) (uintptr_t) e, (void *) (uintptr_t) tv, (uint64) (uintptr_t) d); }
static void f2as_ord_release_cb(void *a) { sift_r3_rs_cb_dispatch(3, a, NULL, NULL, NULL, 0); }
static void f2as_pin_slot_cb(void *a) { sift_r3_rs_cb_dispatch(4, a, NULL, NULL, NULL, 0); }
static void f2as_table_par_done(void *a) { sift_r3_rs_cb_dispatch(5, a, NULL, NULL, NULL, 0); }
static void f2as_sort_put_key_cb(F2Scan *s, uint64 k) { sift_r3_rs_cb_dispatch(6, s, NULL, NULL, NULL, k); }
static int f2as_key_leaf_cb(const void *idx, int att, const char *k, int len) { return sift_f2_key_leaf(sift_f2_rel((Relation) idx), att, k, len); }
static int f2as_ord_row_qcmp(const void *a, const void *b, void *arg) { return ord_row_cmp(arg, a, b); }
static bool
f2as_vm_trusted_cb(void *arg)
{
	F2AggCtx   *c = arg;
	pg_read_barrier();
	c->vm_untrusted |= !IsMVCCSnapshot(c->snap) || sift_vis_f2_manifest_now(c->index) != c->plan->manifest_version;
	return !c->vm_untrusted;
}
static bool
f2as_arms_part_offer_cb(void *arg, const SiftPartDesc *d, bool clean pg_attribute_unused(), bool *tu)
{
	AggScan    *lead = *(AggScan **) arg;
	*tu = false;
	lead->visible_part = sift_agg_vis_part_visible(&lead->vis, &lead->vet, d) ? d : NULL;
	return false;
}

/* ---- Primary SIFT_HOST_TRY PG leaf dispatcher ---- */
SiftStatus
sift_f2as_pg_op(uint32 op, SiftF2AsPgReq *r, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		if (op == 0)
		{
			MemoryContext cx = r->p[0] ? r->p[0] : CurrentMemoryContext;
			if (r->i32[0] == 0)
				r->p[1] = MemoryContextSwitchTo(r->p[0]);
			else if (r->i32[0] == 1)
				r->p[2] = r->i32[1] == 0 ? sift_mem_allocset_create(cx, r->p[1]) : r->i32[1] == 1 ? sift_mem_allocset_exact_create(cx, r->p[1]) : AllocSetContextCreateInternal(cx, r->p[1], ALLOCSET_SMALL_SIZES);
			else if (r->i32[0] == 2)
				r->p[1] = r->b[0] ? MemoryContextAllocZero(cx, (Size) r->u64[0]) : MemoryContextAlloc(cx, (Size) r->u64[0]);
			else if (r->i32[0] == 3)
				r->p[1] = MemoryContextAllocAligned(cx, (Size) r->u64[0], (Size) r->u64[1], (int) r->u32[0]);
			else if (r->i32[0] == 4)
				r->p[1] = repalloc(r->p[0], (Size) r->u64[0]);
			else if (r->i32[0] == 5)
			{
				Size		d = 0;
				for (MemoryContext c = CurrentMemoryContext->firstchild; c != (MemoryContext) *(void **) r->p[0]; c = c->nextchild)
					d += MemoryContextMemAllocated(c, false);
				*(void **) r->p[0] = CurrentMemoryContext->firstchild;
				r->u64[0] = (uint64) d;
			}
			else if (r->i32[0] == 6)
				sift_cache_delete_context(r->p[0]);
			else if (r->i32[0] == 7)
				MemoryContextRegisterResetCallback(r->p[0], r->p[1]);
			else if (r->i32[0] == 8)
				r->p[1] = r->p[0] ? MemoryContextStrdup(r->p[0], r->p[2]) : pstrdup(r->p[2]);
			else if (r->i32[0] == 9)
				r->p[0] = CurrentMemoryContext;
		}
		else if (op == 1)
		{
			MemoryContext old = r->p[3] ? MemoryContextSwitchTo(r->p[3]) : CurrentMemoryContext;
			r->p[0] = r->i32[0] == 0 ? (void *) lappend(r->p[0], r->p[1]) : r->i32[0] == 1 ? (void *) lappend_int(r->p[0], r->i32[1]) : r->i32[0] == 2 ? (void *) bms_add_member(r->p[0], r->i32[1]) : r->i32[0] == 3 ? (void *) bms_copy(r->p[0]) : (void *) bms_make_singleton(r->i32[1]);
			if (r->p[3])
				MemoryContextSwitchTo(old);
		}
		else if (op == 2)
		{
			if (r->i32[0] == 0)
				r->p[0] = r->i32[2] == 0 ? relation_open(r->u32[0], (LOCKMODE) r->i32[1]) : r->i32[2] == 1 ? index_open(r->u32[0], (LOCKMODE) r->i32[1]) : table_open(r->u32[0], (LOCKMODE) r->i32[1]);
			else if (r->i32[0] == 1)
				(r->i32[2] == 0 ? relation_close : r->i32[2] == 1 ? index_close : table_close)(r->p[0], (LOCKMODE) r->i32[1]);
			else if (r->i32[0] == 2)
				UnlockRelationOid(r->u32[0], AccessShareLock);
			else if (r->i32[0] == 3)
			{
				Relation	rel = r->p[0];
				r->p[1] = RelationGetDescr(rel);
				r->p[2] = RelationGetIndexPredicate(rel);
				r->p[3] = (void *) RelationGetRelationName(rel);
				r->p[4] = rel->rd_options;
				r->p[5] = rel->rd_index ? rel->rd_index->indkey.values : NULL;
				r->u32[0] = RelationGetRelid(rel);
				r->u32[1] = rel->rd_index ? rel->rd_index->indrelid : InvalidOid;
				r->u32[2] = (uint32) rel->rd_rel->relpages;
				r->u32[3] = (uint32) rel->rd_rel->relallvisible;
				r->i32[1] = (int32) rel->rd_rel->relkind;
				r->u64[0] = r->b[0] ? (uint64) RelationGetNumberOfBlocks(rel) : 0;
			}
			else if (r->i32[0] == 4)
			{
				r->p[0] = (void *) f2as_ord_sink_cb;
				r->p[1] = (void *) f2as_arms_sink_cb;
				r->p[2] = (void *) sift_f2_agg_sink;
				r->p[3] = (void *) sift_agg_preagg_try_granule;
				r->p[4] = (void *) sift_f2_agg_part_dict_offer;
				r->p[5] = (void *) f2as_hybrid_sink_cb;
				r->p[6] = (void *) f2as_store_unit_cb;
				r->p[7] = (void *) f2as_ord_release_cb;
				r->p[8] = (void *) f2as_pin_slot_cb;
				r->p[9] = (void *) f2as_table_par_done;
				r->p[10] = (void *) f2as_key_leaf_cb;
				r->p[11] = (void *) f2as_sort_put_key_cb;
			}
			else if (r->i32[0] == 5)
			{
				r->p[0] = (void *) f2as_vm_trusted_cb;
				r->p[1] = (void *) f2as_arms_part_offer_cb;
				r->p[2] = (void *) f2as_ord_row_qcmp;
			}
			else if (r->i32[0] == 6)
				pgstat_count_index_scan((Relation) r->p[0]);
		}
		else if (op == 3)
		{
			if (r->i32[0] == 0)
				r->p[1] = (void *) sift_f2_rel(r->p[0]);
			else if (r->i32[0] == 1)
				r->p[1] = (void *) (r->b[0] ? sift_col_rel_private(r->p[0], r->p[2]) : sift_col_rel(r->p[0]));
			else if (r->i32[0] == 2)
				r->p[1] = sift_f2_store_open(r->p[0]);
			else if (r->i32[0] == 3)
				r->p[1] = (void *) sift_f2_store_from_oid(r->u32[0]);
			else if (r->i32[0] == 4)
				r->p[1] = (void *) sift_col_plan_rel(r->p[0]);
			else if (r->i32[0] == 5)
				*(SiftF2Rel *) r->p[1] = sift_f2_store_rel(r->p[0]);
			else if (r->i32[0] == 6)
				r->u64[0] = sift_f2_key_trusted_gen(r->p[0], sift_f2_spec_key_sig(&((const SiftF2Store *) r->p[1])->spec));
			else if (r->i32[0] == 7)
				r->b[0] = sift_col_amcanreturn(r->p[0], r->i32[1]);
			else if (r->i32[0] == 8)
				r->i32[1] = sift_col_index_oid_engine(r->u32[0]);
			else if (r->i32[0] == 9)
				r->b[0] = sift_tbl_f2_paths_ready(r->p[0], r->p[1]);
			else if (r->i32[0] == 10)
				r->u32[0] = sift_rel_must_exist(r->u32[0]);
		}
		else if (op == 4)
		{
			MemoryContext cx = r->p[2] ? r->p[2] : CurrentMemoryContext;
			if (r->i32[0] == 0)
				sift_stage_flush(r->p[0]);
			else if (r->i32[0] == 1)
				r->p[1] = sift_stage_dead(r->p[0], r->p[2], &r->i32[1]);
			else if (r->i32[0] == 2)
				r->b[0] = sift_stage_has_pending(r->p[0]);
			else if (r->i32[0] == 3)
				r->u64[0] = (uint64) sift_stage_rows(r->p[0]);
			else if (r->i32[0] == 4)
				r->p[1] = (void *) sift_f2_staged_index(r->p[0], r->i32[1]);
			else if (r->i32[0] == 5)
				r->p[3] = (void *) (r->i32[1] == 0 ? sift_plan_cache_get(r->p[0], cx) : r->i32[1] == 1 ? sift_plan_cache_get_plan(r->p[0]) : sift_plan_hydrated_get(r->p[0], cx));
			else if (r->i32[0] == 6)
				sift_plan_ensure_hydrated(r->p[0], r->p[1], cx);
			else if (r->i32[0] == 7)
				r->p[3] = (void *) sift_plan_hydrate_tails(r->p[0], r->p[1], cx);
			else if (r->i32[0] == 8)
				r->f64[0] = sift_plan_tail_stats(r->p[0], r->p[1], cx).addr_frac;
			else if (r->i32[0] == 9)
				r->b[0] = sift_plan_cache_open_cached(r->p[0]);
			else if (r->i32[0] == 10)
				r->p[3] = (void *) (r->b[0] ? sift_f2_slab_view(r->p[0], r->p[1], r->p[4], cx) : sift_f2_parallel_view(r->p[0], r->p[1], cx));
			else if (r->i32[0] == 11)
				r->u64[0] = r->b[0] ? sift_f2_manifest_meta(r->p[0]).manifest_version : sift_vis_f2_manifest_now(r->p[0]);
			else if (r->i32[0] == 12)
				r->b[0] = sift_col_plan_synopsis_stats(r->p[0], &r->u64[0]);
			else if (r->i32[0] == 13)
			{
				static HTAB *stats_ht_s;
				static uint64 epoch_s;
				uint64		mp;
				MemoryContext mcx = sift_col_plan_memo(&mp);
				r->p[0] = mcx;
				r->p[1] = mcx ? sift_col_plan_memo_htab(&stats_ht_s, &epoch_s, mcx, mp, "sift planning store stats", sizeof(SiftPlanRelKey), (Size) r->u64[0]) : NULL;
			}
			else if (r->i32[0] == 14)
				r->p[1] = sift_col_plan_memo_find_rel(r->p[0], r->u32[0], r->b[0], &r->u64[0], &r->u32[1]);
			else if (r->i32[0] == 15)
			{
				SiftPlanRelKey mk = sift_col_plan_rel_key(r->u32[0], r->b[0]);
				r->p[1] = hash_search(r->p[0], &mk, HASH_ENTER, NULL);
				*(SiftPlanRelKey *) r->p[2] = mk;
			}
		}
		else if (op == 5)
		{
			if (r->i32[0] == 0)
				r->p[3] = r->b[0] ? sift_tbl_f2_pending_index_head(r->p[0], r->u64[0], r->u32[0], r->p[1]) : sift_f2_pending_index_head(r->p[0], r->u64[0], r->u32[0], r->p[1], r->p[2]);
			else if (r->i32[0] == 1)
				r->p[1] = sift_pdel_idx_build(r->p[0], r->i32[1]);
			else if (r->i32[0] == 2)
				sift_pdel_idx_release(r->p[0], r->p[1]);
			else if (r->i32[0] == 3)
				r->p[2] = (void *) sift_pdel_lookup((bool (*) (void *, uint64)) r->p[0], r->p[1]);
			else if (r->i32[0] == 4)
			{
				SiftF2PartPin *p = r->b[0] ? sift_f2_scan_pin(r->p[0], r->p[1], r->u32[0]) : sift_f2_pin_open(r->p[0], r->p[2] ? r->p[2] : sift_f2_store_open(r->p[0]), r->p[1], r->u32[0]);
				r->p[3] = r->b[1] && p ? sift_f2_pin_hold(p) : p;
			}
			else if (r->i32[0] == 5)
				sift_f2_pin_unhold(r->p[0]);
			else if (r->i32[0] == 6)
				(sift_f2_pin_slot_attach(r->p[0], r->p[1], r->p[2]), ((SiftF2PartPin *) r->p[0])->ext_holds++);
			else if (r->i32[0] == 7)
				r->p[2] = (void *) (r->i32[1] == 0 ? (const void *) sift_f2_pin_dv(r->p[0], r->p[1]) : r->i32[1] == 1 ? (const void *) sift_f2_pin_dv_granule(r->p[0], r->p[1], r->u32[0]) : r->i32[1] == 2 ? (const void *) sift_f2_pin_tidx(r->p[0], r->p[1]) : r->i32[1] == 4 ? (const void *) sift_f2_pin_daymask(r->p[0], r->p[1]) : r->i32[1] == 5 ? (const void *) sift_f2_pin_point(r->p[0], r->p[1]) : r->i32[1] == 6 ? (const void *) sift_f2_pin_exc(r->p[0], r->p[1], &r->i32[2]) : (const void *) sift_f2_pin_zones(r->p[0], r->p[1], (int) r->u32[0]));
			else if (r->i32[0] == 8)
				r->p[3] = r->b[0] ? (void *) sift_f2_view_part_open(r->p[0], r->p[2], r->p[1], r->u32[0]) : (void *) sift_part_open_desc(r->p[0], r->p[1], r->u32[0]);
			else if (r->i32[0] == 9)
				r->p[2] = (void *) sift_part_granule_dir(r->p[0], r->p[1]);
			else if (r->i32[0] == 10)
				r->p[3] = sift_part_read_tids(r->p[0], r->p[1], r->p[2], r->u32[0]);
			else if (r->i32[0] == 11)
				r->b[0] = sift_part_tail_read_ver(r->p[0], r->p[1], r->u64[0], r->p[2]);
			else if (r->i32[0] == 12)
				r->p[3] = (void *) sift_part_key_marks(r->p[0], r->p[1], r->p[2]);
			else if (r->i32[0] == 13)
			{
				const SiftPartDict *pd = sift_part_dict_load(r->p[0], r->p[1], r->i32[1], SIFT_DICT_KIND_STR);
				if (pd != NULL)
					*(SiftGranuleDict *) r->p[2] = (SiftGranuleDict) {.n = pd->n, .off = pd->off, .bytes = pd->bytes, .part = true};
			}
			else if (r->i32[0] == 14)
				r->u32[0] = sift_part_l0_head(r->p[0], r->p[1]);
			else if (r->i32[0] == 15)
				r->p[2] = sift_part_read_tstride(r->p[0], r->p[1], r->u32[0], &r->i32[1]);
			else if (r->i32[0] == 16)
				r->b[0] = sift_part_inserts_visible(r->p[0], r->p[1], r->p[2]);
			else if (r->i32[0] == 17)
			{
				SiftChainStamp cs = sift_l0_slab_stamp(r->p[0], r->u64[0], r->u32[0]);
				r->u64[1] = cs.count;
				r->u64[2] = cs.pages;
			}
			else if (r->i32[0] == 18)
				r->b[0] = sift_l0_slab_read_cols(r->p[0], r->u64[0], r->u32[0], r->p[1], r->p[2], r->p[3], r->p[4]);
			else if (r->i32[0] == 19)
				r->b[0] = sift_f2_slab_desc_read(r->p[0], r->p[1], r->p[2], r->u32[0], r->p[3], CurrentMemoryContext);
		}
		else if (op == 6)
		{
			if (r->i32[0] == 0)
				r->p[5] = sift_cdi_snapshot_map((SiftDeltaPart) {r->p[0], r->p[1], r->p[2], r->u64[0], r->p[3], r->p[4], NULL});
			else if (r->i32[0] == 1)
				sift_cdi_remap_tids(r->p[0], r->p[1], r->i32[1]);
			else if (r->i32[0] == 2)
				sift_cdi_patch_granule(r->p[0], r->i32[1], r->p[1], r->p[2], r->p[3], r->i32[2], r->p[4], NULL, NULL);
			else if (r->i32[0] == 3)
				sift_cdi_map_patch(r->p[0], r->p[1], r->u32[0], r->p[2], NULL, r->i32[1], r->p[3]);
			else if (r->i32[0] == 4)
				sift_cdi_walk_group(r->p[0], (SiftCdGroupCellFn) r->p[1], r->p[2]);
			else if (r->i32[0] == 5)
			{
				SiftColDeltaPatchIter it;
				sift_col_delta_patches_all(&it, r->p[0]);
				for (const SiftColDeltaPatch *p; (p = sift_col_delta_patch_next(&it)) != NULL;)
					if (p->row_ordinal == (uint16) r->u32[0] && sift_preagg_elem_patch_matches_group(r->p[1], r->p[2], p))
						sift_cdi_walk_group(p, (SiftCdGroupCellFn) r->p[3], r->p[4]);
			}
			else if (r->i32[0] == 6)
				r->u64[1] = sift_col_delta_part_att_bloom(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->u64[0], r->b[0]);
			else if (r->i32[0] == 7)
				sift_col_delta_scan_set_view(r->p[0], r->p[1]);
			else if (r->i32[0] == 8)
				r->p[3] = sift_dv_read(r->p[0], r->p[1], r->u32[0], r->p[2]);
			else if (r->i32[0] == 9)
				sift_dv_conflict_out(r->p[0], r->p[1], r->p[2]);
			else if (r->i32[0] == 10)
				r->u32[0] = sift_dv_visible_rows(r->p[0], r->p[1], r->p[2], (uint16) r->u32[1]);
			else if (r->i32[0] == 11)
				sift_dv_refresh_desc(r->p[0], r->p[1]);
			else if (r->i32[0] == 12)
				r->i32[1] = sift_dv_mask64(r->p[0], r->p[1], r->p[2]);
		}
		else if (op == 7)
		{
			if (r->i32[0] == 0)
			{
				SiftLazyGranule *lg = r->p[3];
				(r->p[2] ? sift_lazy_granule_open_desc(r->p[0], r->p[1], r->u32[0], r->p[2], lg) : sift_lazy_granule_open(r->p[0], r->p[1], r->u32[0], lg));
				*(SiftGranuleView *) r->p[4] = sift_granule_open_part(r->p[0], r->p[1], lg->rec, lg->gd.data_len, &lg->gd);
			}
			else if (r->i32[0] == 1)
				sift_lazy_granule_load(r->p[0], r->p[1], r->p[2], r->i32[1]);
			else if (r->i32[0] == 2)
			{
				uint16		row = (uint16) r->u32[0];
				if (r->i32[1] == 0)
					sift_granule_tids(r->p[0], r->p[1]);
				else if (r->i32[1] == 1)
					sift_granule_tids_head(r->p[0], r->i32[3], r->p[1]);
				else if (r->i32[1] == 2)
					sift_granule_tags(r->p[0], r->i32[2], r->p[1]);
				else if (r->i32[1] == 3)
					sift_granule_ints(r->p[0], r->i32[2], r->p[1], r->p[2]);
				else if (r->i32[1] == 4)
					sift_granule_f8(r->p[0], r->i32[2], r->p[1], r->p[2]);
				else if (r->i32[1] == 5)
					sift_granule_strs(r->p[0], r->i32[2], r->p[1]);
				else if (r->i32[1] == 10)
					sift_granule_point_strs(r->p[0], r->i32[2], &row, 1, r->p[1]);
				else if (r->i32[1] == 11)
					sift_granule_point_ints(r->p[0], r->i32[2], &row, 1, r->p[1], r->p[2]);
				else
				{
					SiftChunk	ck;
					sift_chunk_open_col(r->p[0], r->i32[2], &ck);
					r->i32[3] = ck.nrows;
					sift_chunk_close(&ck);
				}
			}
			else if (r->i32[0] == 3)
				r->b[0] = r->p[1] ? sift_granule_str_codes_runs(r->p[0], r->i32[1], r->p[1], r->i32[2], r->p[2], r->p[3], r->p[4]) : sift_granule_str_codes(r->p[0], r->i32[1], r->p[2], r->p[3], r->p[4]);
			else if (r->i32[0] == 4)
			{
				MemoryContext old = MemoryContextSwitchTo(r->p[1]);
				r->p[2] = (void *) sift_granule_exc_payload(r->p[0], r->i32[1], r->i32[2], &r->u32[0]);
				MemoryContextSwitchTo(old);
			}
			else if (r->i32[0] == 5)
				r->b[0] = sift_granule_array_layout_valid(r->p[0], r->i32[1], r->p[1], r->p[2]);
			else if (r->i32[0] == 6)
			{
				MemoryContext old = r->p[1] ? MemoryContextSwitchTo(r->p[1]) : CurrentMemoryContext;
				(r->b[0] ? sift_vec_cursor_open_key_present(r->p[0], r->i32[1], r->p[2]) : sift_vec_cursor_open(r->p[0], r->i32[1], (SiftVecType) r->u32[0], r->p[2]));
				if (r->p[1])
					MemoryContextSwitchTo(old);
			}
			else if (r->i32[0] == 7)
			{
				const SiftVariantExcStream *exc = NULL;
				sift_vec_cursor_decode(r->p[0], r->u32[0], (uint16) r->u32[1], r->p[1], &exc);
				r->p[2] = exc ? (void *) exc->exc_mask : NULL;
				r->b[0] = exc != NULL;
			}
			else if (r->i32[0] == 8)
			{
				SiftMaskState ms = sift_vec_cursor_key_present(r->p[0], (uint16) r->u32[0], (uint16) r->u32[1], r->p[1]);
				if (ms != SIFT_MASK_BITS)
					memset(r->p[1], ms == SIFT_MASK_ALL_ONE ? 0xff : 0, SIFT_VEC_WORDS * sizeof(uint64));
			}
			else if (r->i32[0] == 9)
				sift_vec_cursor_close(r->p[0]);
		}
		else if (op == 8)
		{
			if (r->i32[0] == 0)
				r->p[1] = sift_rowbuf_new(r->p[0]);
			else if (r->i32[0] == 1)
				sift_rowbuf_sort(r->p[0], r->p[1]);
			else if (r->i32[0] == 2)
				*(ColView *) r->p[1] = sift_f2_rowbuf_view(r->p[0], r->i32[1]);
			else if (r->i32[0] == 3)
				*(SiftCell *) r->p[1] = sift_rowbuf_cell(r->p[0], r->i32[1], r->i32[2]);
			else if (r->i32[0] == 4)
				r->u64[0] = sift_f2_prefetch_cols(r->p[0], r->p[1], r->p[2], r->p[3], r->i32[1], r->p[4], r->b[0]);
			else if (r->i32[0] == 5)
				r->b[0] = sift_point_dir_cands(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->i32[1], CurrentMemoryContext, r->p[5]);
			else if (r->i32[0] == 6)
				r->p[2] = sift_tier_host_pf_open(r->p[0], r->p[1]);
			else if (r->i32[0] == 7)
				sift_tier_pf_enqueue(r->p[0], r->p[1], r->i32[1]);
			else if (r->i32[0] == 8)
				sift_tier_pf_advance(r->p[0], r->u64[0]);
			else if (r->i32[0] == 9)
				sift_tier_pf_close(r->p[0]);
			else if (r->i32[0] == 10)
				r->i32[1] = sift_f2_granule_spans(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->p[5], r->p[6] ? r->p[6] : CurrentMemoryContext);
			else if (r->i32[0] == 11)
				r->u64[1] = (uint64) sift_f2_stream_parts(r->p[0], r->p[1], (Size) r->u64[0], (SiftPlanEmit) r->p[2], r->p[3], (void (*) (void *, SiftPlanStream *, const SiftPartitionEntry *, const SiftPartTailView *, uint64, const SiftPartDesc *)) r->p[4], r->p[5]);
			else if (r->i32[0] == 12)
				sift_f2_stream_ref(r->p[0], r->p[1]);
			else if (r->i32[0] == 13)
				sift_par_part_ref_set_entry(r->p[0], r->p[1], r->p[2], r->u64[0]);
			else if (r->i32[0] == 14)
				r->u32[0] = sift_par_cdview_append(r->p[0], r->p[1]);
			else if (r->i32[0] == 15)
				(r->b[0] ? initStringInfo((StringInfo) r->p[0]) : appendBinaryStringInfo((StringInfo) r->p[0], r->p[1], r->i32[1]));
		}
		else if (op == 9)
		{
			if (r->i32[0] == 0)
				r->p[3] = sift_index_beginscan(r->p[0], r->p[1], r->p[2], r->i32[1]);
			else if (r->i32[0] == 1)
				index_rescan(r->p[0], r->p[1], r->i32[1], NULL, 0);
			else if (r->i32[0] == 2)
				index_endscan(r->p[0]);
			else if (r->i32[0] == 3)
				sift_f2_scan_morsel_begin(r->p[0], (SiftF2Sink) r->p[1], r->p[2], r->p[3], r->i32[1], r->p[4]);
			else if (r->i32[0] == 4)
				sift_f2_par_plan_build(r->p[0], r->p[1]);
			else if (r->i32[0] == 5)
				sift_f2_par_plan_stream(r->p[0], (Size) r->u64[0], (SiftPlanEmit) r->p[1], r->p[2]);
			else if (r->i32[0] == 6)
				r->p[1] = sift_f2_store_scan_open(r->p[0]);
			else if (r->i32[0] == 7)
				sift_f2_store_scan_sink(r->p[0], (SiftF2Sink) r->p[1], r->p[2]);
			else if (r->i32[0] == 8)
				sift_f2_store_scan_close(r->p[0]);
			else if (r->i32[0] == 9)
				r->p[1] = sift_f2_store_scan_next_run(r->p[0], r->b[0]);
			else if (r->i32[0] == 10)
				r->b[0] = sift_f2_store_part_next(r->p[0], r->p[1]);
			else if (r->i32[0] == 11)
				sift_f2_store_scan_morsel_begin(r->p[0], r->p[1]);
			else if (r->i32[0] == 12)
				sift_f2_store_morsel_stream(r->p[0], (bool (*) (void *, uint64)) r->p[1], r->p[2]);
		}
		else if (op == 10)
		{
			if (r->i32[0] == 0)
				sift_agg_vet_begin(r->p[0], r->p[1], r->p[2], r->p[3]);
			else if (r->i32[0] == 1)
				sift_agg_vet_end(r->p[0]);
			else if (r->i32[0] == 2)
			{
				SiftBatchSel bs = {0};
				const int	w = (r->i32[1] + 63) / 64;
				memcpy(bs.mask, r->p[2], (size_t) w * sizeof(uint64));
				r->u32[0] = sift_agg_vet_mask(r->p[0], r->p[1], 0, (SiftVetWhy) r->i32[2], r->i32[1], &bs);
				memcpy(r->p[2], bs.mask, (size_t) w * sizeof(uint64));
			}
			else if (r->i32[0] == 3)
				r->b[0] = sift_agg_vet_fetch(r->p[0], r->u64[0]);
			else if (r->i32[0] == 4)
				r->b[0] = sift_agg_vet_f2_row(r->p[0], r->p[1], r->p[2], r->p[3], r->u64[0]);
			else if (r->i32[0] == 5)
				sift_agg_vis_open(r->p[0], r->p[1], r->p[2]);
			else if (r->i32[0] == 6)
				sift_agg_vis_fence(r->p[0], r->p[1], r->p[2], r->u64[0]);
			else if (r->i32[0] == 7)
				sift_agg_vis_free(r->p[0]);
			else if (r->i32[0] == 8)
				sift_agg_vis_part(r->p[0], r->p[1]);
			else if (r->i32[0] == 9)
				r->b[0] = sift_agg_vis_part_all_visible(r->p[0], r->p[1], r->p[2]);
			else if (r->i32[0] == 10)
				r->b[0] = sift_vis_f2_current(r->p[0]);
			else if (r->i32[0] == 11)
				sift_tbl_f2_vis_begin(r->p[0], r->p[1], r->p[2]);
			else if (r->i32[0] == 12)
				r->b[0] = sift_f2_deletes_heard(r->p[0], r->p[1], r->p[2]);
		}
		else if (op == 11)
		{
			if (r->i32[0] == 0)
				sift_f2_agg_scan_setup(r->p[0], r->p[1], r->p[2], r->p[3]);
			else if (r->i32[0] == 1)
				sift_f2_agg_scan_end(r->p[0]);
			else if (r->i32[0] == 2)
				r->p[1] = (void *) sift_f2_agg_dict_leaves(r->p[0]);
			else if (r->i32[0] == 3)
				sift_f2_agg_ext_preds(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->p[5]);
			else if (r->i32[0] == 4)
				r->p[4] = (void *) sift_f2_agg_zone_tests(r->p[0], r->p[1], r->p[2], &r->i32[1], r->p[3]);
			else if (r->i32[0] == 5)
				sift_f2_agg_batch_begin(r->p[0], r->p[1]);
			else if (r->i32[0] == 6)
				r->b[0] = sift_f2_agg_batch_visible(r->p[0], r->p[1]);
			else if (r->i32[0] == 7)
				r->u32[0] = sift_f2_agg_vet_slice(r->p[0], r->p[1], r->p[2], r->p[3], (SiftVetWhy) r->i32[1], r->i32[2], r->i32[3]);
			else if (r->i32[0] == 8)
				sift_f2_agg_fold_slice(r->p[0], r->p[1], r->p[2], r->p[3], r->u64[0], r->i32[1], r->i32[2]);
			else if (r->i32[0] == 9)
				(sift_f2_agg_ensure_col_leaves(r->p[0], r->i32[1], r->p[4], false), sift_f2_agg_fill_one_col(r->p[0], r->i32[1], r->p[1], r->p[2], NULL, r->u64[0], r->i32[2], r->i32[3], r->p[4], (uint16) r->u32[0], r->p[5]));
			else if (r->i32[0] == 10)
			{
				AggScan    *s = r->p[0];
				if (sift_f2_agg_fold_prepare(s, r->p[1], NULL, r->p[2], r->u64[0], r->i32[1], r->i32[2]))
				{
					sift_f2_agg_refuse_nans(s);
					sift_f2_agg_derive_columns(s);
					sift_f2_agg_bin_keys(s, &s->bs);
					s->stats->rows += s->bs.n_active;
					(s->pipe ? sift_agg_pipe_run(s->pipe, s->fact, &s->bs) : sift_agg_group_update(s->group, &s->bs, s->keyvec, s->argvec));
				}
			}
			else if (r->i32[0] == 11)
				sift_f2_agg_configure_scan(r->p[0], r->p[1], r->p[2], r->p[3], r->i32[1], r->p[4], (SiftF2PartSink) r->p[5]);
			else if (r->i32[0] == 12)
				sift_f2_agg_flush_grans(r->p[0]);
			else if (r->i32[0] == 13)
				r->p[3] = (r->b[0] ? sift_f2_agg_source_open : sift_f2_agg_index_open)(r->p[0], r->p[1], r->p[2], r->b[1]);
			else if (r->i32[0] == 14)
				sift_agg_star_scan_end(r->p[0], r->p[1]);
			else if (r->i32[0] == 15)
				r->p[4] = sift_agg_preagg_begin(r->p[0], r->p[1], r->p[2], NULL, NULL, r->p[3]);
			else if (r->i32[0] == 16)
				sift_agg_preagg_end(r->p[0]);
			else if (r->i32[0] == 17)
				sift_agg_preagg_set_star(r->p[0], r->p[1]);
			else if (r->i32[0] == 18)
				sift_agg_preagg_attach(r->p[0], r->p[1], r->p[2]);
			else if (r->i32[0] == 19)
				r->p[7] = (void *) sift_agg_preagg_cover(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->p[5], r->i32[1], r->p[6], &r->i32[2]);
			else if (r->i32[0] == 20)
				*(SiftPreaggVisibleParts *) r->p[4] = sift_agg_preagg_visible_parts(r->p[0], r->p[1], r->p[2], r->p[3], 0);
			else if (r->i32[0] == 21)
				r->i32[1] = (int32) sift_preagg_record_unit(r->p[0], sift_preagg_stored_part(r->p[0], r->p[1]), r->p[1]);
			else if (r->i32[0] == 22)
				sift_agg_preagg_dict_str_vec(r->p[0], r->p[1], r->i64[0], r->u32[0]);
			else if (r->i32[0] == 23)
				sift_preagg_stored_note_open(r->p[0]);
		}
		else if (op == 12)
		{
			if (r->i32[0] == 0)
				r->p[7] = sift_agg_par_begin(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->p[5], r->p[6], NULL, NULL);
			else if (r->i32[0] == 1)
				sift_agg_par_end(r->p[0]);
			else if (r->i32[0] == 2)
				r->p[1] = sift_agg_par_window(r->p[0]);
			else if (r->i32[0] == 3)
				sift_agg_fuse_dispatch(r->p[0], &(SiftAggFuseOps) {.arm_mask = f2as_arms_mask_cb, .consume = f2as_arms_consume_cb}, r->p[1], r->p[2], (uint16) r->u32[0]);
			else if (r->i32[0] == 4)
				sift_clause_eval(r->p[0], r->p[1], r->i32[1], NULL, r->p[2]);
			else if (r->i32[0] == 5)
				r->p[1] = (void *) sift_agg_scope_router(r->p[0]);
			else if (r->i32[0] == 6)
				r->p[4] = (void *) sift_f2_scope_member_router(r->p[0], r->p[1], r->p[2], r->i32[1], r->p[3]);
			else if (r->i32[0] == 7)
			{
				const Path *path = r->p[4];
				const Cost	normal = path->total_cost, emit = Max(path->total_cost - path->startup_cost, 0.0);
				SiftAggSpec *spec = r->p[2];
				r->f64[1] = sift_agg_preagg_base_scan_rows(r->p[0], r->p[1], r->u32[0], spec, r->p[3]);
				r->f64[0] = sift_agg_preagg_choose(r->p[0], r->p[1], r->u32[0], spec, r->f64[0], r->f64[1], normal, emit);
				r->f64[2] = path->startup_cost;
				r->f64[3] = emit;
				if ((r->b[0] = OidIsValid(spec->derived_preagg)))
				{
					double		oc = Min(sift_agg_open_cost(r->p[0], r->p[1], spec, r->u32[0], spec->is_table), path->startup_cost);
					memcpy(&r->u64[0], &oc, 8);
				}
			}
			else if (r->i32[0] == 8)
				sift_f2_unnest_open(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], r->p[5], r->i32[1], r->p[6], r->p[7], r->p[8]);
			else if (r->i32[0] == 9)
				sift_f2_unnest_close(r->p[0]);
			else if (r->i32[0] == 10)
				sift_f2_unnest_batch(r->p[0], r->p[1]);
			else if (r->i32[0] == 11)
				r->b[0] = sift_derived_list_mvcc_ok(r->p[0], r->p[1]);
			else if (r->i32[0] == 12)
				sift_derived_list_unlock(r->p[0]);
			else if (r->i32[0] == 13)
				r->b[0] = sift_agg_map_month_start_of_cell(r->p[0], r->p[1], r->p[2], &r->i32[1], &r->b[1]);
			else if (r->i32[0] == 14)
				r->b[0] = sift_agg_rdim_shift_interval(r->p[0], r->i32[1], r->u32[0], r->p[1]);
			else if (r->i32[0] == 15)
				r->b[0] = sift_agg_shift_date(r->i32[1], r->p[0], &r->i32[2]);
			else if (r->i32[0] == 16)
				r->p[5] = sift_agg_map_dim_open_rcol_expr(r->p[0], r->p[1], r->p[2], r->p[3], r->p[4], &r->i32[1], r->p[6], r->p[7], r->i32[2], r->i32[3], &r->b[0]);
			else if (r->i32[0] == 17)
			{
				if (r->i32[1] == 0)
					r->p[4] = sift_agg_pgexpr_open(r->p[0], r->p[1], sift_agg_pgexpr_renumber(r->p[2], SIFT_AGG_PGX_RELID, 0, r->p[3]), r->i32[2], r->p[5]);
				else if (r->i32[1] == 1)
					r->b[0] = sift_agg_pgexpr_vars(r->p[0], SIFT_AGG_PGX_RELID, 0, r->p[1]);
				else if (r->i32[1] == 2)
					sift_agg_pgexpr_eval(r->p[0], r->p[1], r->p[2]);
				else if (r->i32[1] == 3)
					sift_agg_pgexpr_item(r->p[0], r->p[1], r->p[2]);
				else if (r->i32[1] == 4)
				{
					SiftVec		ev[SIFT_AGG_XELEM_COLS] = {0};
					ev[0] = *(const SiftVec *) r->p[1];
					sift_agg_elem_eval(r->p[0], ev, 0, r->u32[0], NULL, r->p[2]);
				}
				else if (r->i32[1] == 5)
					sift_un_emit_pg_pairs(r->p[0], r->i32[2]);
				else if (r->i32[1] == 6)
					sift_un_emit_arith_pairs(r->p[0], r->i32[2], r->u32[0]);
				else if (r->i32[1] == 7)
					r->p[1] = sift_f2_pred_sets_new(CurrentMemoryContext, r->i32[2]);
				else if (r->i32[1] == 8)
					sift_mem_init(r->p[0], "sift lookup validation", CurrentMemoryContext, true, SIFT_BUDGET_WORK_MEM, 1, 1);
				else if (r->i32[1] == 9)
					sift_mem_end(r->p[0]);
			}
		}
	}
	SIFT_HOST_CATCH();
	return st;
}
