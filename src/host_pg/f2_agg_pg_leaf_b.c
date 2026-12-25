/*
 * host_pg/f2_agg_pg_leaf_b.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf
 * dispatcher and external C trampolines for F2E, Preagg, Map, Stats, and Scan.
 */
/* check-memory: allow-allocs leaf primitives follow caller MemoryContext */
#include "host_pg/f2_agg_pg.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/datum.h"
#include "agg/cost/card.h"
#include "agg/gen/gen.h"
#include "agg/par/pinrun.h"
#include "agg/par/run.h"
#include "agg/pg_exec.h"
#include "agg/plan/index_advice.h"
#include "agg/qual/qual.h"
#include "agg/qual/time_bounds.h"
#include "agg/source_rel.h"
#include "agg/test_gucs.h"
#include "agg/unnest/cells_int.h"
#include "col/f2/agg/card_int.h"
#include "col/f2/agg/map_preagg_contract.h"
#include "col/f2/agg/map_preagg_int.h"
#include "col/f2/agg/map_preagg_month_day.h"
#include "col/f2/agg/preagg_cost_hdr.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/pin_win.h"
#include "col/f2/point_dir.h"
#include "col/f2/preagg/cd_stamp.h"
#include "col/f2/preagg/distinct.h"
#include "col/f2/preagg/sketch.h"
#include "col/f2/scan/int.h"
#include "col/f2/sink/ext_int.h"
#include "col/f2/slab_view.h"
#include "col/f2/view.h"
#include "col/granule/part/range_zone.h"
#include "col/shred/pg.h"
#include "core/horizon.h"
#include "core/shm/dsmreg.h"
#include "core/shm/struct_epoch.h"
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
typedef struct F2AggLeafArgs
{
	void	   *p[10];
	uint64		u[8];
	int64		i[4];
	uint32		w[6];
	int32		s[4];
	double		f[4];
	bool		b[6];
} F2AggLeafArgs;
extern SiftStatus sift_rs_map_preagg_try_granule(SiftAggMapPreagg *m, const SiftF2GranOffer *o, bool *out, SiftErrBuf *err);
extern SiftStatus sift_rs_map_dim_open_rcol_expr(SiftAggMapPreagg *m, Expr *e, List *vars, uint8 *src_kind, int *pay, int *nin_out, bool *uses_elem0, SiftAggPgExpr ***cache_slot, int ncache, int idx, bool *owned_out, SiftAggPgExpr **out, SiftErrBuf *err);
extern SiftStatus sift_rs_map_month_day_pair(PlannerInfo *root, RelOptInfo *rel, Relation heap, Relation base, const SiftAggSpec *spec, List *indexes, double rows, List **veto_io, double *cover_share_out, Oid *out, SiftErrBuf *err);
extern SiftStatus sift_rs_agg_scan_run_ext(const SiftAggSpec *, SiftAggGroup *, Relation, Relation, ScanKey, int, Snapshot, const uint64 *, int, const SiftScopeRouter *, SiftAggScanStats *, SiftAggStarRun *, SiftAggChunkFn, void *, SiftErrBuf *);
extern SiftStatus sift_rs_agg_scan_begin(const SiftAggSpec *, Relation, Relation, ScanKey, int, const SiftStoreQuals *, Snapshot, SiftAggScanStats *, SiftAggStarRun *, SiftAggRows *, SiftAggBatchFn, void *, SiftAggScan **, SiftErrBuf *);
extern SiftStatus sift_rs_agg_scan_morsel(SiftAggScan *, SiftAggGroup *, const SiftParPartHdr *, uint32, uint32, SiftErrBuf *);
extern SiftStatus sift_rs_agg_scan_end(SiftAggScan *, SiftErrBuf *);
extern SiftStatus sift_rs_agg_source_par_plan(EState *, const SiftAggInput *, SiftParPlan *, SiftErrBuf *);
extern void sift_pg_pp_note_stat_impl(int which);
extern bool sift_f2_agg_eval_const_or_runtime(const SiftAggSpec *spec, const Node *r, Datum *out, bool *isnull);
extern uint64 sift_rs_f2_gf_load_cols(void *ctx, uint32 g, const int *cols, int ncols);
extern bool sift_rs_f2_gf_load_whole(void *ctx, uint32 g, bool dense, uint64 *bytes);
extern bool sift_rs_f2_gf_eval(void *ctx, uint32 g, int slot, uint32 nrows, uint64 *active, uint32 *nactive);
extern uint32 sift_rs_f2_gf_chunk_len(void *ctx, uint32 g, int col);
extern bool sift_rs_f2_gf_runnable(void *ctx, uint32 g, int slot);
#define F2B_BOOL_TRAMP(rel, call) do { bool _ok = false; SIFT_RS_CALL((rel), (call)); return _ok; } while (0)
#define F2B_PTR_TRAMP(ty, rel, call) do { ty _r = NULL; SIFT_RS_CALL((rel), (call)); return _r; } while (0)
#define F2B_OID_TRAMP(rel, call) do { Oid _o = InvalidOid; SIFT_RS_CALL((rel), (call)); return _o; } while (0)
static SiftCacheKind leaf_b_colstat_cache;
static Size leaf_b_card_shm_bytes;
static void leaf_b_card_shm_init(SIFT_DSM_INIT_ARGS) { memset(ptr, 0, leaf_b_card_shm_bytes); }
typedef struct GranuleFilter
{
	Relation	rel;
	F2Scan	   *s;
	SiftLazyGranule *lg;
	const SiftGranuleView *v;
	const PartPreds *pp;
	const bool *exceptions;
	bool	   *decided;
	instr_time	t0;
} GranuleFilter;
static double
gf_now_ns(void *ctx)
{
	instr_time	t;
	INSTR_TIME_SET_CURRENT(t);
	INSTR_TIME_SUBTRACT(t, ((GranuleFilter *) ctx)->t0);
	return (double) INSTR_TIME_GET_NANOSEC(t);
}
const SiftLfOps sift_f2_granule_filter_ops = {sift_rs_f2_gf_load_cols, sift_rs_f2_gf_load_whole, sift_rs_f2_gf_eval, gf_now_ns, sift_rs_f2_gf_chunk_len, sift_rs_f2_gf_runnable};
uint32
sift_f2_filter_chunks(Relation rel, F2Scan *s, uint32 g, SiftLazyGranule *lg, const SiftGranuleView *v, const PartPreds *pp, const bool *exceptions, bool *decided, uint64 *active)
{
	GranuleFilter gf = {.rel = rel, .s = s, .lg = lg, .v = v, .pp = pp, .exceptions = exceptions, .decided = decided};
	INSTR_TIME_SET_CURRENT(gf.t0);
	return (s->lf.ctx = &gf, sift_lf_granule(&s->lf, g, lg->gd.nrows, active).n_active);
}
typedef struct MapOnlyGranule
{
	uint64		part_gen;
	uint32		g;
} MapOnlyGranule;
typedef struct PPWalkCtx
{
	void		(*mark_cov) (void *, size_t, int);
	void		(*add_rel) (void *, size_t, Oid);
	void	   *state;
	size_t		level;
	bool		record_covered;
} PPWalkCtx;
typedef struct LateJexprMutCtx
{
	int			(*slot_raising) (const void *, int);
	Expr	   *(*make_expr) (const void *, int);
	const void *arg;
	const int  *rslot;
} LateJexprMutCtx;
static bool leaf_b_skip_other_gran(void *arg, const SiftF2GranOffer *o) { return !o->desc || o->desc->part_gen != ((const MapOnlyGranule *) arg)->part_gen || o->g != ((const MapOnlyGranule *) arg)->g; }
static bool leaf_b_reads_attno_walk(Node *n, void *attno) { return n && ((IsA(n, Var) && ((const Var *) n)->varattno == *(const int *) attno) || expression_tree_walker(n, leaf_b_reads_attno_walk, attno)); }
static void leaf_b_pp_walk_q(const Query *q, PPWalkCtx *c);
static bool
leaf_b_pp_walk_sub(Node *n, void *arg)
{
	if (!n)
		return false;
	sift_pg_pp_note_stat_impl(1);
	if (IsA(n, SubLink))
		return (((const SubLink *) n)->subselect && IsA(((const SubLink *) n)->subselect, Query) ? leaf_b_pp_walk_q((const Query *) ((const SubLink *) n)->subselect, arg) : (void) 0, expression_tree_walker(((const SubLink *) n)->testexpr, leaf_b_pp_walk_sub, arg));
	return IsA(n, Query) ? (leaf_b_pp_walk_q((const Query *) n, arg), false) : expression_tree_walker(n, leaf_b_pp_walk_sub, arg);
}
static void
leaf_b_pp_walk_q(const Query *q, PPWalkCtx *c)
{
	if (!q)
		return;
	check_stack_depth();
	c->record_covered ? c->mark_cov(c->state, (size_t) q, list_length(q->rtable)) : (void) 0;
	foreach_node(RangeTblEntry, rte, q->rtable)
		sift_pg_pp_note_stat_impl(1), (rte->rtekind == RTE_RELATION && OidIsValid(rte->relid)) ? c->add_rel(c->state, c->level, rte->relid) : (rte->rtekind == RTE_SUBQUERY && rte->subquery) ? leaf_b_pp_walk_q(rte->subquery, c) : (void) 0;
	foreach_node(CommonTableExpr, cte, q->cteList)
		sift_pg_pp_note_stat_impl(1), (cte->ctequery && IsA(cte->ctequery, Query)) ? leaf_b_pp_walk_q((const Query *) cte->ctequery, c) : (void) 0;
	q->hasSubLinks ? (void) query_tree_walker(unconstify(Query *, q), leaf_b_pp_walk_sub, c, QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES | QTW_IGNORE_JOINALIASES) : (void) 0;
}
static Node *
leaf_b_late_jexpr_mut(Node *n, const LateJexprMutCtx *ctx)
{
	if (!n)
		return NULL;
	if (IsA(n, Var))
	{
		int			k = ctx->slot_raising(ctx->arg, ctx->rslot[((const Var *) n)->varattno - 1]);
		Expr	   *re = k >= 0 ? ctx->make_expr(ctx->arg, k) : NULL;
		return re ? (Node *) re : copyObject(n);
	}
	return expression_tree_mutator(n, leaf_b_late_jexpr_mut, (void *) ctx);
}
static void
leaf_b_bin_key(const SiftAggBin *bin, bool truncated, bool out_date, SiftVec *v, int64 *out)
{
	SiftDateBin b = sift_agg_datebin(bin);
	SiftBatchSel bs = {.n_raw = v->len, .n_active = v->len, .all_active = true};
	uint32		err_row;
	b.date_source &= !truncated, b.out_date = out_date;
	for (uint16 r = 0; r < v->len; r++)
		bs.mask[r >> 6] |= UINT64CONST(1) << (r & 63);
	sift_datebin_raise(sift_datebin_batch(&b, &bs, v, out, &err_row)), v->data = out;
}
static void
leaf_b_vis_stats(uint32 op, F2AggLeafArgs *a)
{
	uint32		w = a->w[0];
	if (op == 100)
	{
		AggVisMap  *m = (AggVisMap *) a->p[0];
		SiftAggVet *v = (SiftAggVet *) a->p[0];
		if (w == 7 || w == 8)
		{
			uint64		ver = 0;
			bool		hv = false;
			(w == 7 ? (sift_col_ops((Relation) a->p[1])->deletes_heard && sift_col_ops((Relation) a->p[1])->deletes_heard((Relation) a->p[1], v->heap, v->snap)) : sift_f2_deletes_heard_ver((Relation) a->p[1], v->heap, v->snap, &ver, &hv)) ? (void) (v->heard_xmin = sift_vis_snap_xmin(v->snap)) : (void) 0;
			w == 8 ? (void) (a->u[0] = hv ? ver : sift_vis_f2_manifest_now((Relation) a->p[1])) : (void) 0;
		}
		else if (w == 12)
		{
			if (!m->built)
			{
				MemoryContext old = MemoryContextSwitchTo(m->cx);
				sift_vm_dirty_build(&m->dirty, (Relation) a->p[1]);
				MemoryContextSwitchTo(old);
				m->built = true;
			}
			a->b[0] = !sift_vm_dirty_overlaps(&m->dirty, (BlockNumber) a->w[1], (BlockNumber) a->w[2]);
		}
		else if (w == 13)
			BufferIsValid(m->vmbuf) ? (ReleaseBuffer(m->vmbuf), m->vmbuf = InvalidBuffer) : 0, m->built ? (sift_vm_dirty_free(&m->dirty), (void) (m->built = false)) : (void) 0;
		else
			w == 0 ? (void) (*m = (AggVisMap) {.cx = (MemoryContext) a->p[1], .vmbuf = InvalidBuffer}) :
				w == 1 ? (m->fenced = true, m->mvcc = IsMVCCSnapshot((Snapshot) a->p[2]), sift_vis_f2_begin(&m->guard, (Relation) a->p[1], a->u[0])) :
				w == 2 ? (void) (*a = (F2AggLeafArgs) {.p = {v->heap, v->snap, CurrentMemoryContext}}) :
				w == 3 ? (void) (m->sparse = a->b[0]) :
				w == 4 ? (void) (a->b[0] = a->p[1] && sift_vis_part_inserts_settled((const SiftPartDesc *) a->p[1], v->heard_xmin)) :
				w == 5 ? (void) (a->b[0] = (m->fenced && (!a->p[1] || m->guard.part_gen != ((const SiftPartDesc *) a->p[1])->part_gen)) ? (sift_vis_f2_desc(&m->guard, (const SiftPartDesc *) a->p[1]), true) : false) :
				w == 6 ? (void) (a->b[0] = m->fenced && m->mvcc && sift_vis_f2_current(&m->guard)) :
				w == 9 ? (void) (a->b[0] = IsMVCCSnapshot(v->snap) && VM_ALL_VISIBLE(v->heap, (BlockNumber) a->w[1], &v->vmbuf) && sift_vis_f2_current((SiftVisF2Guard *) a->p[1])) :
				w == 10 ? (void) (a->b[0] = sift_agg_vet_fetch(v, a->u[0])) :
				w == 11 ? (void) (a->b[0] = (visibilitymap_get_status((Relation) a->p[1], (BlockNumber) a->w[1], &m->vmbuf) & VISIBILITYMAP_ALL_VISIBLE) != 0) :
				(void) (*a = (F2AggLeafArgs) {.b = {m->sparse, m->guard.remapped, m->fenced, m->mvcc}});
	}
	else if (op == 101)
	{
		if (w == 5)
		{
			const SiftColMetaPageData m = a->s[0] == 0 ? sift_col_meta_read_tail_inline((Relation) a->p[0], (SiftPartitionEntry **) &a->p[1], &a->s[1], (char *) a->p[2], (Size) a->u[0], (Size *) &a->u[1]) : a->s[0] == 1 ? sift_col_meta_read_tail((Relation) a->p[0], (char *) a->p[2], (Size) a->u[0], (Size *) &a->u[1]) : sift_col_meta_read_inline((Relation) a->p[0], (SiftPartitionEntry **) &a->p[1], &a->s[1]);
			a->u[2] = m.common.compat_flags, a->u[3] = m.manifest_version, a->u[4] = m.total_rows, a->u[5] = m.total_dead, a->u[6] = m.total_bytes, a->w[0] = m.common.format_minor, a->w[1] = m.nscopes, a->w[2] = m.npartitions;
		}
		else if (w == 8)
		{
			F2CardView *fv = (F2CardView *) a->p[0];
			SiftCardStatsView *v = &fv->view;
			a->b[0] ? (void) (*a = (F2AggLeafArgs) {.p = {v, (void *) v->cols, (void *) v->parts, (void *) v->sample, fv->joints, fv->col_loaded, (void *) fv->col_zones, &fv->shm_key}, .u = {v->total_live_rows, v->total_granules, v->total_bytes, fv->represented_rows}, .w = {v->ncols, v->nparts, v->nfiles, v->n_sample, fv->nchosen, fv->granules}, .s = {(int32) fv->stride, (int32) v->n_joints}, .b = {fv->all_parts}}) :
				(fv->is_table = a->b[1], fv->all_parts = a->b[2], fv->needs_chosen = a->w[4] > 0, fv->has_shm_key = a->b[3], fv->shm_key = a->b[3] ? *(const CardShmKey *) a->p[1] : fv->shm_key, fv->nchosen = a->w[4], fv->granules = a->w[5], fv->stride = (uint32) a->s[0], fv->live = v->total_live_rows = a->u[0], fv->represented_rows = a->u[3], v->total_granules = a->u[1], v->total_bytes = a->u[2], v->ncols = a->w[1], v->nparts = a->w[2], v->nfiles = a->w[3], v->n_sample = (uint32) a->s[2], v->has_l0 = a->b[4], v->n_joints = (uint32) a->s[1], (void) (v->joints = v->n_joints > 0 ? fv->joints : v->joints));
		}
		else if (w == 10)
		{
			Relation	rel = (Relation) a->p[0];
			SiftStructRead rd;
			SiftPartitionEntry *ents = NULL;
			int			nents = 0;
			SiftColMetaPageData m = {0};
			SiftPlanSnapshot *lp = palloc0(sizeof(SiftPlanSnapshot));
			SiftPlanPartList *pl = palloc0(sizeof(SiftPlanPartList));
			bool		have = false;
			sift_struct_read_begin(rel, &rd);
			PG_TRY();
			{
				m = sift_col_meta_read_inline(rel, &ents, &nents);
				(m.nscopes == 0 && m.npartitions == 1 && nents == 1 && ents && m.total_rows > m.total_dead && ents[0].nparts >= 4) ? (pl->part_id = ents[0].part_id, pl->manifest_gen = ents[0].manifest_gen, pl->parts = sift_manifest_read_parts(rel, &ents[0], &pl->nparts), (void) (have = pl->nparts >= 4)) : (void) 0;
			}
			PG_FINALLY();
			{
				sift_struct_read_end(&rd);
			}
			PG_END_TRY();
			have ? (void) (*lp = (SiftPlanSnapshot) {.locator = rel->rd_locator, .manifest_version = m.manifest_version, .total_rows = m.total_rows, .total_dead = m.total_dead, .total_bytes = m.total_bytes, .npartitions = 1, .partitions = ents, .partlists = pl, .cx = (MemoryContext) a->p[1]}) : (void) 0;
			a->p[0] = have ? lp : NULL;
		}
		else if (w == 12)
		{
			Relation	rel = (Relation) a->p[0];
			SiftManifestPublish pub = sift_manifest_publish_lock(rel, LW_EXCLUSIVE);
			volatile Buffer buf = InvalidBuffer;
			SiftXlog	xbuf = {0};
			uint32		holdoff = InterruptHoldoffCount;
			PG_TRY();
			{
				buf = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
				const SiftColMetaPageData *cur = SIFT_COL_META(BufferGetPage(buf));
				if (cur->manifest_version == a->u[0] && cur->common.format_minor >= SIFT_F2_FMT_2_4 && sift_col_meta_base_size(cur) + (Size) a->u[1] <= SIFT_PAGE_PAYLOAD)
				{
					xbuf = sift_xlog_start(rel);
					sift_col_meta_tail_apply(sift_xlog_register(&xbuf, buf, 0), SIFT_F25_COL_SYNOPSIS, SIFT_META_TAIL_SYNOPSIS_MASK, (uint8 *) a->p[1], (Size) a->u[1], (Size) a->u[2], (Size) a->u[3]), buf = InvalidBuffer, sift_xlog_done(&xbuf), sift_meta_memo_inval(rel);
				}
				else
					UnlockReleaseBuffer(buf), buf = InvalidBuffer;
			}
			PG_CATCH();
			{
				sift_xlog_catch_release(&xbuf, holdoff, buf), pub.lock ? sift_manifest_publish_unlock(pub) : (void) 0;
				PG_RE_THROW();
			}
			PG_END_TRY();
			pub.lock ? sift_manifest_publish_unlock(pub) : (void) 0;
		}
		else if (w == 14)
		{
			uint32		tp = 0;
			uint64		fg = 0;
			BlockNumber fb = InvalidBlockNumber;
			for (int i = 0; i < ((const SiftPlanSnapshot *) a->p[0])->npartitions; i++)
				sift_plan_part_anchor(&((const SiftPlanSnapshot *) a->p[0])->partlists[i], &fg, &fb, &tp);
			*a = (F2AggLeafArgs) {.u = {fg}, .w = {fb, tp}};
		}
		else
			w == 0 ? (void) (a->b[0] = sift_cache_room((Size) a->u[0])) :
				w == 1 ? (leaf_b_colstat_cache = (SiftCacheKind) {"part column totals", (uint64 (*) (void *)) a->p[0], (bool (*) (void *)) a->p[1], NULL}, sift_cache_register(&leaf_b_colstat_cache)) :
				w == 2 ? (void) (a->b[0] = sift_cache_commit()) :
				w == 3 ? sift_agg_acc_combine(group_acc_op(&((const SiftAggSpec *) a->p[0])->agg[a->s[0]]), sift_agg_nan_op(&((const SiftAggSpec *) a->p[0])->agg[a->s[0]]), &((SiftAggGroup *) a->p[1])->set[0].plain[a->s[0]], (const AggAcc *) a->p[2]) :
				w == 4 ? (void) (*a = (F2AggLeafArgs) {.p = {(void *) ((const SiftF2Batch *) a->p[0])->live, a->s[0] >= 0 ? (void *) ((const SiftF2Batch *) a->p[0])->views[a->s[0]].i : NULL, a->s[0] >= 0 ? (void *) ((const SiftF2Batch *) a->p[0])->views[a->s[0]].isnull : NULL}, .u = {((const SiftF2Batch *) a->p[0])->part ? ((const SiftF2Batch *) a->p[0])->part->part_gen : 0}, .s = {((const SiftF2Batch *) a->p[0])->n}, .b = {((const SiftF2Batch *) a->p[0])->part != NULL}}) :
				w == 6 ? (void) (*a = (F2AggLeafArgs) {.p = {(void *) ((const SiftPlanSnapshot *) a->p[0])->partitions, (void *) ((const SiftPlanSnapshot *) a->p[0])->partlists}, .u = {((const SiftPlanSnapshot *) a->p[0])->manifest_version, ((const SiftPlanSnapshot *) a->p[0])->total_rows, ((const SiftPlanSnapshot *) a->p[0])->total_dead, ((const SiftPlanSnapshot *) a->p[0])->total_bytes}, .s = {((const SiftPlanSnapshot *) a->p[0])->npartitions}, .b = {((const SiftPlanSnapshot *) a->p[0])->slabs_in_memory}}) :
				w == 7 ? (void) (a->p[0] = sift_f2_card_view_alloc(a->w[1], a->w[2], a->w[3], (MemoryContext) a->p[1], RelationGetRelid((Relation) a->p[0]))) :
				w == 9 ? (void) (a->b[0] = sift_f24_ext_write_allowed() && !RecoveryInProgress() && !sift_am_is_derived(sift_derived_kind(((Relation) a->p[0])->rd_rel->relam))) :
				w == 11 ? (void) (a->p[0] = sift_f2_card_build_full((Relation) a->p[0], a->b[0], (const SiftPlanSnapshot *) a->p[1], (MemoryContext) a->p[2], &a->w[0])) :
				w == 13 ? (leaf_b_card_shm_bytes = (Size) a->u[0], a->b[0] = false, (void) (a->p[0] = (RecoveryInProgress() || RelationUsesLocalBuffers((Relation) a->p[0])) ? NULL : sift_dsm_attach("pg_sift_f2_card_2", leaf_b_card_shm_bytes, leaf_b_card_shm_init, &a->b[0], "the Format 2.0 planner card summaries", "sift.shared_cache_kb", false))) :
				w == 15 ? (a->b[0] ? (void) (*a = (F2AggLeafArgs) {.w = {((const CardRel *) a->p[0])->schema_hash}, .s = {((const CardRel *) a->p[0])->ncols}, .b = {((const CardRel *) a->p[0])->timed}}) : a->b[1] ? (void) (a->s[1] = -1, a->p[0] = (void *) ((const IndexOptInfo *) a->p[1])->indexkeys, a->s[2] = ((const IndexOptInfo *) a->p[1])->ncolumns) : (a->s[0] = sift_agg_card_leaf((const IndexOptInfo *) a->p[1], a->s[0]), (void) (a->p[0] = a->p[2] ? (void *) sift_card_col((const SiftCardStatsView *) a->p[2], a->w[1]) : NULL))) :
				(void) (a->p[0] = a->s[0] == 0 ? (void *) sift_plan_cache_get((Relation) a->p[0], (MemoryContext) a->p[1]) : (void *) sift_f2_slab_view((Relation) a->p[0], (SiftF2Store *) a->p[1], (const SiftPlanSnapshot *) a->p[2], (MemoryContext) a->p[3]));
	}
}
static void
leaf_b_part_preagg(uint32 op, F2AggLeafArgs *a)
{
	uint32		w = a->w[0];
	if (op == 102)
	{
		if (w == 2)
		{
			MemoryContext old = a->p[2] ? MemoryContextSwitchTo((MemoryContext) a->p[2]) : CurrentMemoryContext;
			a->p[0] = sift_part_read_section((Relation) a->p[0], (const SiftPart *) a->p[1], (uint16) a->w[1], &a->u[0]), a->p[2] ? (void) MemoryContextSwitchTo(old) : (void) 0;
		}
		else if (w == 7)
		{
			const SiftRangeZone *rz = sift_f2_pin_range_zone((Relation) a->p[0], (SiftF2PartPin *) a->p[1], a->w[1], a->s[0], (Oid) a->w[2]);
			*a = rz ? (F2AggLeafArgs) {.i = {rz->min[0], rz->min[1], rz->max[0], rz->max[1]}, .w = {rz->nvalues}, .b = {true}} : (F2AggLeafArgs) {0};
		}
		else if (w == 8)
		{
			SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_scan_pin((Relation) a->p[0], (const SiftPartDesc *) a->p[1], a->w[1]));
			int			nexc = 0;
			*a = (F2AggLeafArgs) {.p = {pin, (void *) pin->part, (void *) pin->gdir, (void *) (a->b[0] ? sift_f2_pin_exc((Relation) a->p[0], pin, &nexc) : NULL)}, .s = {nexc}, .b = {pin->col_map != NULL}};
		}
		else if (w == 12)
		{
			SiftLazyGranule lg;
			sift_lazy_granule_open_desc((Relation) a->p[0], (const SiftPart *) a->p[1], a->w[1], (const SiftGranuleDesc *) a->p[2], &lg), *a = (F2AggLeafArgs) {.p = {lg.rec, (void *) sift_granule_open_part((Relation) a->p[0], (const SiftPart *) a->p[1], lg.rec, lg.gd.data_len, &lg.gd).hdr}};
		}
		else if (w == 18 && a->s[0] == 2)
		{
			const SiftPartitionEntry e = sift_par_part_entry((const SiftParPartRef *) a->p[1]);
			const SiftPartTailView tv = sift_par_part_tail_view((const SiftParPartRef *) a->p[1]);
			((SiftDeltaReader *) a->p[4])->snapshot = (Snapshot) a->p[5], sift_xid_cache_init((SiftXidCache *) a->p[3], (Snapshot) a->p[5]), sift_f2_delta_ops.open((SiftDeltaReader *) a->p[4], &(SiftDeltaPart) {(Relation) a->p[0], &e, &tv, ((const SiftParPartRef *) a->p[1])->manifest_ver, (const SiftPart *) a->p[2], (SiftXidCache *) a->p[3], NULL});
		}
		else
			w == 0 ? (void) (a->p[0] = (void *) sift_part_section((const SiftPart *) a->p[0], (uint16) a->w[1])) :
				w == 1 ? sift_part_read_section_bytes((Relation) a->p[0], (const SiftPart *) a->p[1], (const SiftSecDirEntry *) a->p[2], a->u[0], a->u[1], a->p[3]) :
				w == 3 ? (void) (a->p[0] = (void *) sift_part_granule_dir((Relation) a->p[0], (const SiftPart *) a->p[1])) :
				w == 4 ? (void) (a->p[0] = (void *) sift_part_open_desc((Relation) a->p[0], (const SiftPartDesc *) a->p[1], a->b[0] ? sift_derived_part_id((Relation) a->p[0]) : a->w[1])) :
				w == 5 ? (void) (a->p[0] = (void *) sift_part_dict_load((Relation) a->p[0], (const SiftPart *) a->p[1], a->s[0], (SiftDictKind) a->w[1])) :
				w == 6 ? (void) (a->p[0] = (void *) sift_f2_pin_zones((Relation) a->p[0], (SiftF2PartPin *) a->p[1], a->s[0])) :
				w == 9 ? sift_f2_pin_unhold((SiftF2PartPin *) a->p[0]) :
				w == 10 ? (void) (a->b[0] = sift_f2_exc_has((const SiftVariantExcSummary *) a->p[0], a->s[0], a->w[1], a->s[1])) :
				w == 11 ? (void) (a->u[0] = sift_l0_slab_rows((Relation) a->p[0], (int32) a->s[0], (BlockNumber) a->w[1])) :
				w == 13 ? (void) (a->u[0] = sift_lazy_granule_load((Relation) a->p[0], (SiftLazyGranule *) a->p[1], a->p[2] ? (const int *) a->p[2] : &a->s[0], a->s[1])) :
				w == 14 ? (sift_granule_tids((const SiftGranuleView *) a->p[0], (uint64 *) a->p[1]), sift_cdi_map_remap_tids((const SiftColDeltaPartMap *) a->p[2], a->w[1], (uint64 *) a->p[1], a->s[0]), (void) (a->b[0] = a->p[3] && sift_dv_mask64((const SiftDvGran *) a->p[3], (Snapshot) a->p[4], (uint64 *) a->p[5]) > 0)) :
				w == 15 ? (sift_granule_strs((const SiftGranuleView *) a->p[0], a->s[0], (SiftStrCell *) a->p[1]), sift_granule_tags((const SiftGranuleView *) a->p[0], a->s[0], (uint8 *) a->p[2])) :
				w == 16 ? (void) (a->b[0] = sift_pdel_idx_has((const SiftPendDelIndex *) a->p[0], a->u[0])) :
				w == 17 ? (a->s[0] == 0 ? (void) (a->p[0] = (void *) sift_f2_decode_keyp((const SiftGranuleView *) a->p[0], a->s[1], a->s[2])) : a->s[0] == 1 ? (void) (*(ColView *) a->p[3] = sift_f2_decode_view((const SiftColDef *) a->p[0], (const SiftGranuleView *) a->p[1], a->s[1], a->s[2], a->b[0], (const uint16 *) a->p[2], a->s[3])) : sift_f2_decode_payloads((const SiftGranuleView *) a->p[0], a->s[1], (ColView *) a->p[1])) :
				w == 18 ? (a->s[0] == 0 ? sift_col_delta_patches_of((SiftColDeltaPatchIter *) a->p[0], (const SiftColDeltaGranMap *) a->p[1], (int16) a->s[1]) : a->s[0] == 1 ? (void) (a->p[0] = (void *) sift_col_delta_patch_next((SiftColDeltaPatchIter *) a->p[0])) : a->s[0] == 3 ? (void) (a->p[0] = (void *) sift_f2_delta_ops.next((SiftDeltaReader *) a->p[0])) : sift_f2_delta_ops.close((SiftDeltaReader *) a->p[0])) :
				(void) (a->p[0] = (void *) sift_f2_view_part_open((Relation) a->p[0], (const SiftF2Store *) a->p[1], (const SiftPartDesc *) a->p[2], a->s[0]));
	}
	else if (op == 103)
	{
		if (w == 4 && a->s[0] == 3)
		{
			SiftPreaggSketch st = {0};
			const SiftPreaggSketchRef *rf = (const SiftPreaggSketchRef *) a->p[2];
			a->b[0] = sift_preagg_sketch_merge(&st, &((const PartBind *) a->p[0])->pp->sketches[((const PartBind *) a->p[0])->cube][a->s[1]], sift_preagg_dist_span_read(((const SiftPreaggGran *) a->p[1])->rel, ((const SiftPreaggGran *) a->p[1])->pp, rf->off, rf->len), rf->len, CurrentMemoryContext);
			a->b[0] ? (void) (*(AggAcc *) a->p[3] = (AggAcc) {.n = AGGGEN_INIT, .v0 = PointerGetDatum(st.hll)}) : (void) 0;
		}
		else if (w == 4 && a->s[0] == 5)
		{
			SiftPreaggCondPred pr;
			int			si = sift_preagg_cond_parse_expr((const List *) list_nth(((const SiftAggPreagg *) a->p[0])->spec->filter, a->s[1] - 1), ((const SiftF2GranOffer *) a->p[1])->schema, ((const SiftAggPreagg *) a->p[0])->first, ((const SiftF2GranOffer *) a->p[1])->phys, &pr) ? sift_preagg_cond_find_stream(((const PartBind *) a->p[2])->cond_streams, ((const PartBind *) a->p[2])->ncond_streams, &pr, a->s[2], a->b[0]) : -1;
			a->b[0] = si >= 0, si >= 0 ? (void) (*(AggBind *) a->p[3] = (AggBind) {.src = ASRC_COND_STREAM, .idx = si, .leaf = a->s[2]}) : (void) 0;
		}
		else if (w == 4 && a->s[0] == 6)
		{
			SiftGranuleView gv = sift_agg_correction_view((const SiftF2GranOffer *) a->p[1], (const bool *) a->p[3]);
			a->b[0] = sift_preagg_v2_repatch((const SiftPreaggCubeDesc *) a->p[0], (SiftPreaggGran *) a->p[2], &gv, a->s[1], (const uint16 *) a->p[4], (const int64 *) a->p[5], (const bool *) a->p[6], (uint16) a->w[1]);
		}
		else if (w == 5 && a->s[0] == 23)
		{
			SiftPreaggReads rd = sift_agg_preagg_reads_for_aggs((const SiftPreaggCubeDesc *) a->p[3], (const SiftAggCall *) a->p[5], a->s[1], (const int *) a->p[6], a->s[2], a->b[0], a->b[1], a->b[2]);
			a->b[0] = sift_preagg_elem_live_subtract((SiftPreaggStored *) a->p[0], (const SiftDerivedRecord *) a->p[1], (const SiftF2GranOffer *) a->p[2], (const SiftPreaggCubeDesc *) a->p[3], (const SiftKeyDict *) a->p[4], &rd, a->u[0], (const Bitmapset *) a->p[7], (SiftPreaggGran *) a->p[8]);
		}
		else if (w == 5 && a->s[0] == 24)
		{
			SiftDerivedBase bd = sift_derived_bound((Relation) a->p[0], (Relation) a->p[1], (Relation) a->p[2]);
			a->w[0] = (uint32) sift_preagg_index_granularity((Relation) a->p[1]), a->p[0] = bd.rel ? (void *) sift_preagg_index_prepare((Relation) a->p[0], (Relation) a->p[1], &bd, false) : NULL;
		}
		else if (w == 0)
			*a = (F2AggLeafArgs) {.u = {sizeof(SiftDerivedLinkHeader), sizeof(SiftPreaggFamilyMeta), ((const SiftColMetaPageData *) a->p[1])->derived_link_gen}, .w = {((const SiftColMetaPageData *) a->p[1])->derived_link_blk, ((const SiftColMetaPageData *) a->p[1])->nderived_links}};
		else if (w == 1)
			a->s[0] == 0 ? (memcpy(a->p[1], &((const SiftPreaggCostSynopsis *) a->p[0])->hdr.link_hdr, sizeof(SiftDerivedLinkHeader)), a->w[0] = ((const SiftPreaggCostSynopsis *) a->p[0])->hdr.flags, a->w[1] = ((const SiftPreaggCostSynopsis *) a->p[0])->hdr.ncubes, (void) (a->u[0] = ((const SiftPreaggCostSynopsis *) a->p[0])->hdr.sample_part_bytes)) :
				a->s[0] == 1 ? (a->u[0] = ((const SiftPreaggCostSynopsis *) a->p[0])->cube[a->w[1]].cube_bytes, a->u[1] = ((const SiftPreaggCostSynopsis *) a->p[0])->cube[a->w[1]].cube_cells, a->w[0] = ((const SiftPreaggCostSynopsis *) a->p[0])->cube[a->w[1]].soa_blocks, (void) (a->w[2] = ((const SiftPreaggCostSynopsis *) a->p[0])->cube[a->w[1]].lead_keys)) :
				sift_preagg_cost_synopsis_to_family_meta((const SiftPreaggCostSynopsis *) a->p[0], (SiftPreaggFamilyMeta *) a->p[1]);
		else if (w == 2)
			a->s[0] == 0 ? sift_derived_ledger_read((Relation) a->p[0], (const SiftColMetaPageData *) a->p[1], (SiftDerivedLedger *) a->p[2], a->b[0]) :
				a->s[0] == 1 ? (void) (a->b[0] = sift_derived_meta_has_dir((const SiftColMetaPageData *) a->p[1])) :
				a->s[0] == 2 ? sift_derived_dir_read((Relation) a->p[0], (const SiftColMetaPageData *) a->p[1], (SiftDerivedLedger *) a->p[2], a->b[0], (SiftDerivedRecord *) a->p[3]) :
				a->s[0] == 3 ? (void) (a->p[0] = (void *) sift_derived_record((const SiftDerivedLedger *) a->p[2], a->u[0])) :
				a->s[0] == 4 ? (void) (a->p[0] = (void *) sift_derived_get((const SiftDerivedLedger *) a->p[2], a->s[1], (SiftDerivedRecord *) a->p[3])) :
				a->s[0] == 5 ? (void) (a->p[0] = (void *) sift_derived_cursor_find(sift_derived_cursor_open((Relation) a->p[0], (const SiftColMetaPageData *) a->p[1], (SiftDerivedLedger *) a->p[2]), (const SiftDerivedLedger *) a->p[2], a->u[0], a->w[1], a->b[0])) :
				a->s[0] == 6 ? (void) (a->b[0] = sift_horizon_read_guard((Relation) a->p[0])) :
				sift_horizon_read_unguard((Relation) a->p[0], a->b[0]);
		else if (w == 3)
			a->s[0] == 0 ? (void) (a->p[0] = (void *) sift_preagg_summary_open((Relation) a->p[0], (const SiftPart *) a->p[1])) :
				a->s[0] == 1 ? (void) (*(SiftPreaggCubeStats *) a->p[1] = sift_preagg_part_cube_stats((const SiftPreaggPart *) a->p[0], a->s[1])) :
				a->s[0] == 2 ? (void) (*a = (F2AggLeafArgs) {.w = {sift_preagg_sample_soa_cube((Relation) a->p[0], (const SiftPreaggPart *) a->p[1], a->s[1], a->f[0]).blocks, sift_preagg_sample_soa_cube((Relation) a->p[0], (const SiftPreaggPart *) a->p[1], a->s[1], a->f[0]).lead_keys}, .f = {sift_preagg_sample_soa_cube((Relation) a->p[0], (const SiftPreaggPart *) a->p[1], a->s[1], a->f[0]).cells}}) :
				a->s[0] == 3 ? (void) (a->b[0] = sift_preagg_family_meta_read((Relation) a->p[0], (const SiftPart *) a->p[1], (SiftPreaggFamilyMeta *) a->p[2])) :
				a->s[0] == 4 ? sift_preagg_family_meta_scale((SiftPreaggFamilyMeta *) a->p[0], a->f[0]) :
				a->s[0] == 5 ? sift_preagg_family_meta_accum((SiftPreaggFamilyMeta *) a->p[0], (const SiftPreaggFamilyMeta *) a->p[1]) :
				(void) (a->f[0] = sift_derived_part_share((const SiftDerivedRecord *) a->p[0]));
		else if (w == 4)
			a->s[0] == 0 ? (void) (a->p[0] = (void *) sift_preagg_gran_dist_read(((const SiftPreaggGran *) a->p[0])->rel, (const SiftPreaggGran *) a->p[0], (const SiftPreaggDistRef *) a->p[1])) :
				a->s[0] == 1 ? sift_preagg_gran_dist_batch_read(((const SiftPreaggGran *) a->p[0])->rel, (const SiftPreaggGran *) a->p[0], (const SiftPreaggDistRef **) a->p[1], a->s[1], (const uint8 **) a->p[2]) :
				a->s[0] == 2 ? (void) (a->w[0] = sift_preagg_dist_values((const SiftPreaggDistRef *) a->p[0], (const uint8 *) a->p[1], (int64 *) a->p[2], a->w[1])) :
				a->s[0] == 4 ? (void) (a->b[0] = (a->p[2] = (void *) sift_preagg_cond_lookup(((const PartBind *) a->p[0])->cond, (uint16) ((const PartBind *) a->p[0])->cube, a->w[1], a->w[2], (uint16) a->w[3])) != NULL, a->b[0] ? (a->u[0] = ((const SiftPreaggCondEntry *) a->p[2])->row_count, *(SiftPreaggMeasure *) a->p[1] = ((const SiftPreaggCondEntry *) a->p[2])->meas) : (SiftPreaggMeasure) {0}) :
				(void) (*(AggAcc *) a->p[0] = group_acc_of_f64_sum(a->f[0], a->f[1], a->i[0]));
		else if (w == 5)
			a->s[0] == 0 ? sift_preagg_span_unref((SiftPreaggSpan *) a->p[0]) :
				a->s[0] == 1 ? sift_preagg_span_ref((SiftPreaggSpan *) a->p[0]) :
				a->s[0] == 2 ? sift_preagg_note_elem_hit((SiftPreaggStored *) a->p[0], (const SiftF2GranOffer *) a->p[1], a->s[1], (SiftAggScanStats *) a->p[2]) :
				a->s[0] == 3 ? (void) (a->b[0] = sift_preagg_cell_counts_get((const SiftPreaggCellCounts *) a->p[0], a->s[1], a->w[1], (SiftPreaggGranCount *) a->p[1])) :
				a->s[0] == 4 ? (void) (a->b[0] = sift_preagg_record_covers_offer((const SiftPreaggStored *) a->p[0], (const SiftDerivedRecord *) a->p[1], (const SiftF2GranOffer *) a->p[2])) :
				a->s[0] == 5 ? (void) (a->u[0] = sift_preagg_gran_wire_len((Relation) a->p[0], (const SiftPreaggPart *) a->p[1], a->s[1], a->w[1])) :
				a->s[0] == 6 ? (void) (a->b[0] = sift_preagg_gran_live_dirty((SiftPreaggStored *) a->p[0], (const SiftDerivedRecord *) a->p[1], (const SiftF2GranOffer *) a->p[2], a->u[0], (const Bitmapset *) a->p[3])) :
				a->s[0] == 7 ? (void) (a->p[0] = sift_preagg_cell_counts_read((Relation) a->p[0], (const SiftPart *) a->p[1])) :
				a->s[0] == 8 ? (void) (a->p[0] = sift_preagg_stored_implied_preds((const SiftPreaggStored *) a->p[0], (Relation) a->p[1], (const SiftColSchema *) a->p[2], (const SiftColPred *) a->p[3], a->s[1])) :
				a->s[0] == 9 ? sift_preagg_stored_sort((List *) a->p[0], (Oid) a->w[1], (Relation) a->p[1], (Relation) a->p[2], (const SiftPreaggCovReq *) a->p[3]) :
				a->s[0] == 10 ? (void) (a->b[0] = sift_preagg_dead_baked((const SiftPreaggStored *) a->p[0], (const SiftDerivedRecord *) a->p[1], (const SiftF2GranOffer *) a->p[2])) :
				a->s[0] == 11 ? sift_preagg_gran_read_view((Relation) a->p[0], (const SiftPreaggPart *) a->p[1], a->s[1], a->w[1], (SiftPreaggGran *) a->p[2]) :
				a->s[0] == 12 ? sift_preagg_gran_read_projected((Relation) a->p[0], (const SiftPreaggPart *) a->p[1], a->s[1], a->w[1], (const SiftPreaggReadSpec *) a->p[2], (SiftPreaggGran *) a->p[3]) :
				a->s[0] == 13 ? (void) (a->b[0] = sift_preagg_gran_exceeds_budget((Relation) a->p[0], (const SiftPreaggPart *) a->p[1], a->s[1], a->w[1], (const SiftPreaggReadSpec *) a->p[2])) :
				a->s[0] == 14 ? (void) (a->w[0] = sift_preagg_cube_skipped_grans((Relation) a->p[0], (const SiftPreaggPart *) a->p[1], a->s[1])) :
				a->s[0] == 15 ? (void) (a->b[0] = sift_preagg_stored_open((SiftPreaggStored *) a->p[0], (Relation) a->p[1], (Relation) a->p[2], (Oid) a->w[1], (List *) a->p[3], a->s[1])) :
				a->s[0] == 16 ? (void) (a->p[0] = (void *) sift_preagg_record_open((const SiftPreaggStored *) a->p[0], (Relation) a->p[1], (const SiftPart *) a->p[2], (const SiftDerivedRecord *) a->p[3], (const SiftF2GranOffer *) a->p[4])) :
				a->s[0] == 17 ? (void) (a->p[0] = (void *) sift_preagg_stored_elem_record((SiftPreaggStored *) a->p[0], (const SiftF2GranOffer *) a->p[1])) :
				a->s[0] == 18 ? (void) (a->p[0] = (void *) sift_preagg_cover_parts((Relation) a->p[0], (Relation) a->p[1], (Snapshot) a->p[2], (const struct SiftScopeRouter *) a->p[3], (List *) a->p[4], (const uint64 **) a->p[5], (int *) a->p[6], sift_agg_map_preagg_try_granule, a->p[7])) :
				a->s[0] == 19 ? (void) (a->p[0] = sift_preagg_stored_candidates((Relation) a->p[0], (Oid) a->w[1], (List *) a->p[1])) :
				a->s[0] == 20 ? (void) (a->p[0] = (void *) sift_preagg_veto_reason((List *) a->p[0], (Oid) a->w[1])) :
				a->s[0] == 21 ? (void) (a->b[0] = sift_preagg_plan_is_month_only((const SiftPreaggIndexSpec *) a->p[0])) :
				a->s[0] == 22 ? (void) (a->u[0] = sift_preagg_inputs_att_bloom((const Bitmapset *) a->p[0], (const SiftF2Store *) a->p[1])) :
				(void) (a->w[0] = sift_derived_plan_base_oid((Relation) a->p[0], (Oid) a->w[1]));
		else
			a->s[0] == 0 ? (void) (a->b[0] = sift_derived_list_gran_ok((const SiftDerivedListPart *) a->p[0], (const SiftPreaggPredBind *) a->p[1], (const SiftF2GranOffer *) a->p[2])) :
				a->s[0] == 1 ? (void) (a->b[0] = sift_derived_list_granule_current((SiftDerivedListBindCtx *) a->p[0], (SiftDerivedListPart *) a->p[1], (const SiftF2GranOffer *) a->p[2], (const SiftDerivedRecord *) a->p[3])) :
				a->s[0] == 2 ? (void) (a->p[0] = sift_derived_list_bind_part((SiftDerivedListBindCtx *) a->p[0], (const SiftF2GranOffer *) a->p[1], (Relation) a->p[2], (const SiftPart *) a->p[3], (SiftPreaggStored *) a->p[4], (const SiftDerivedRecord *) a->p[5])) :
				a->s[0] == 3 ? (void) (a->b[0] = sift_agg_preagg_rows_known((SiftAggVet *) a->p[0], (AggVisMap *) a->p[1], (const SiftF2GranOffer *) a->p[2])) :
				a->s[0] == 4 ? (void) (a->w[0] = (uint32) sift_agg_preagg_vqual_absence((const SiftPreaggVqual *) a->p[0], (const SiftF2GranOffer *) a->p[1])) :
				a->s[0] == 5 ? (void) (a->b[0] = sift_agg_preagg_map_vqual_bind((SiftPreaggElemBind *) a->p[0], (const SiftAggSpec *) a->p[1], (const SiftF2GranOffer *) a->p[2], (const SiftStarDim *) a->p[3], a->s[1], a->s[2], (List *) a->p[4], (MemoryContext) a->p[5])) :
				a->s[0] == 6 ? (void) (a->b[0] = sift_agg_preagg_map_injective((const SiftAggSpec *) a->p[0], (SiftUnEmit *) a->p[1], (SiftAggElemEval *) a->p[2], (const SiftAggPipe *) a->p[3], (const SiftGranuleDict *) a->p[4], (MemoryContext) a->p[5], (uint64 *) a->p[6])) :
				a->s[0] == 7 ? (void) (a->p[0] = (void *) sift_agg_derived_preagg_catalog_def((Relation) a->p[0], (Relation) a->p[1], (Relation) a->p[2])) :
				a->s[0] == 8 ? (void) (a->b[0] = sift_agg_spec_range_days((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1], (Relation) a->p[2], (Relation) a->p[3], (const SiftAggSpec *) a->p[4], &a->f[0], &a->f[1], &a->f[2])) :
				(void) (a->u[0] = sift_i64_sort_unique((int64 *) a->p[0], a->w[1]));
	}
}
static void
leaf_b_agg_scan(uint32 op, F2AggLeafArgs *a)
{
	uint32		w = a->w[0];
	if (op == 104)
	{
		if (w == 3 && a->s[0] == 3)
		{
			SiftStarProbe pr = {.n = (uint16) a->w[1], .active = (const uint64 *) a->p[1]};
			SiftStarCursor cur;
			uint16		fi[SIFT_VEC_LEN];
			uint32		mr[SIFT_VEC_LEN], nm;
			for (int k = 0; k < a->s[1]; k++)
				pr.key[k] = &((const SiftVec *) a->p[2])[k];
			sift_star_cursor_init((const SiftStarDim *) a->p[0], &cur);
			while ((nm = sift_star_expand((const SiftStarDim *) a->p[0], &pr, NULL, &cur, fi, mr, SIFT_VEC_LEN)) > 0)
				((void (*) (void *, uint32, const uint16 *, const uint32 *)) a->p[3])(a->p[4], nm, fi, mr);
			sift_star_cursor_free(&cur);
		}
		else if (w == 3 && a->s[0] == 5)
		{
			UnRun	   *u = (UnRun *) a->p[0];
			const SiftAggScanSrc fact = sift_agg_scan_src_make((const SiftAggSpec *) a->p[1], u->vet.heap, u->table ? NULL : u->host, sift_store_ops_require(RelationGetRelid(u->host), u->table));
			sift_agg_two_classify_mapping_dim((SiftTwoExtPlan *) a->p[2], a->w[1]), ((SiftTwoExtPlan *) a->p[2])->dead_lookup.dim_states = sift_agg_star_dim_states(u->star), sift_two_bind_dead_lookup_plan(&u->x->dim[a->s[1]], sift_agg_star_dim_ps(u->star, a->s[1]), &fact, &((SiftTwoExtPlan *) a->p[2])->dead_lookup, CurrentMemoryContext);
		}
		else if (w == 4 && a->s[0] == 0)
		{
			SiftTimeBound tb = {0};
			a->b[0] = sift_agg_time_bound_of((const Node *) a->p[0], SIFT_AGG_BQ_RELID, NULL, &tb);
			a->b[0] ? (void) (*a = (F2AggLeafArgs) {.i = {tb.lo, tb.hi, tb.safe_lo, tb.safe_hi}, .w = {tb.vartype}, .s = {tb.attno}, .b = {true, tb.exact, tb.empty, tb.has_lo, tb.has_hi, tb.may_raise}, .u = {tb.safe_allow_inf ? 1 : 0}}) : (void) 0;
		}
		else if (w == 4 && a->s[0] == 7)
		{
			UnRun	   *u = (UnRun *) a->p[0];
			SiftF2PullSpec sp = u->ps;
			MapOnlyGranule only = {.part_gen = ((const SiftF2GranOffer *) a->p[1])->desc->part_gen, .g = ((const SiftF2GranOffer *) a->p[1])->g};
			SiftF2Pull *sub;
			const SiftF2ExtBatch *b;
			sp.pred = a->p[2] ? (const SiftColPred *) a->p[2] : sp.pred, sp.zones = NULL, sp.nzones = 0, sp.gran_sink = leaf_b_skip_other_gran, sp.gran_arg = &only, sp.gran_flush = NULL, sp.gran_bail = NULL, sp.skip_gens = NULL, sp.nskip_gens = 0, sp.skip_slabs = true, sub = sift_f2_pull_begin(u->host, ((const SiftF2GranOffer *) a->p[1])->snap, &sp);
			while ((b = sift_f2_pull_next(sub)) != NULL)
			{
				CHECK_FOR_INTERRUPTS();
				sift_f2_unnest_batch(u, b);
			}
			sift_f2_pull_end(sub);
		}
		else if (w == 0)
			a->s[0] == 0 ? sift_agg_group_merge_cells((SiftAggGroup *) a->p[0], NULL, (const AggAcc *) a->p[1], 1) :
				a->s[0] == 1 ? sift_agg_group_update_cells((SiftAggGroup *) a->p[0], (const SiftBatchSel *) a->p[1], (SiftVec *const *) a->p[2], (SiftVec *const *) a->p[3], (const AggAcc *) a->p[4]) :
				a->s[0] == 2 ? sift_agg_group_update_cells_prov((SiftAggGroup *) a->p[0], (const SiftBatchSel *) a->p[1], (SiftVec *const *) a->p[2], (SiftVec *const *) a->p[3], (const AggAcc *) a->p[4], a->u[0], (const uint8 *) a->p[5]) :
				a->s[0] == 3 ? sift_agg_group_merge_dist((SiftAggGroup *) a->p[0], a->s[1], (SiftVec *const *) a->p[1], (SiftVec *) a->p[2], (uint16) a->w[1]) :
				a->s[0] == 4 ? sift_agg_group_update_dist_cells_prov((SiftAggGroup *) a->p[0], a->s[1], (const SiftBatchSel *) a->p[1], (SiftVec *const *) a->p[2], (SiftVec *const *) a->p[3], a->u[0]) :
				a->s[0] == 5 ? sift_agg_group_update_dist_batch((SiftAggGroup *) a->p[0], (const int *) a->p[1], a->s[1], (const SiftBatchSel *) a->p[2], (SiftVec *const *) a->p[3], (SiftVec *const *) a->p[4], a->b[0]) :
				a->s[0] == 6 ? sift_agg_preagg_merge_cells((SiftAggPreagg *) a->p[0], (const PartBind *) a->p[1], (const SiftPreaggGran *) a->p[2], (const int *) a->p[3], a->s[1], (const AggAcc *) a->p[4]) :
				sift_agg_preagg_cells_to((SiftAggGroup *) a->p[0], NULL, (const PartBind *) a->p[1], (SiftVec *const *) a->p[2], (const AggAcc *) a->p[3], (uint16) a->w[1]);
		else if (w == 1)
			a->s[0] == 0 ? (void) (a->b[0] = sift_agg_clause_bind(CurrentMemoryContext, (const List *) a->p[0], (const SiftAggSpec *) a->p[1], (SiftClause *) a->p[2])) :
				a->s[0] == 1 ? sift_agg_elem_eval((SiftAggElemEval *) a->p[0], (const SiftVec *) a->p[1], 0, a->w[1], NULL, (uint64 *) a->p[2]) :
				a->s[0] == 2 ? (void) (a->p[0] = sift_agg_elem_eval_open(CurrentMemoryContext, (List *) a->p[0])) :
				a->s[0] == 3 ? (void) (a->b[0] = sift_agg_elem_cells_ok_f2((const SiftAggSpec *) a->p[0], (const SiftAggElemEval *) a->p[1], (uint64 *) a->p[2], true, true)) :
				a->s[0] == 4 ? (void) (a->b[0] = sift_agg_elem_eval_where_mask((const SiftAggElemEval *) a->p[0], a->s[1], (bool (*) (const SiftPred *, const void *, uint8 *)) a->p[1], (const SiftPreaggCubeDesc *) a->p[2], (uint8 *) a->p[3])) :
				(void) (a->b[0] = sift_agg_elem_eval_where_eq_str((const SiftAggElemEval *) a->p[0], a->s[1], (const char **) &a->p[1], &a->w[1]));
		else if (w == 2)
			a->s[0] == 0 ? sift_un_emit_derive_pairs((const SiftUnEmit *) a->p[0], a->w[1]) :
				a->s[0] == 1 ? sift_un_emit_pg_pairs((const SiftUnEmit *) a->p[0], a->s[1]) :
				a->s[0] == 2 ? sift_un_emit_arith_pairs((const SiftUnEmit *) a->p[0], a->s[1], a->w[1]) :
				a->s[0] == 3 ? sift_agg_pgexpr_derive((SiftAggPgExpr *) a->p[0], (const SiftVec *const *) a->p[1], (const SiftBatchSel *) a->p[2], (SiftVxOut *) a->p[3]) :
				a->s[0] == 4 ? (void) (a->b[0] = sift_agg_pgexpr_vars((const Expr *) a->p[0], SIFT_AGG_PGX_RELID, 0, (List **) &a->p[1])) :
				a->s[0] == 5 ? (void) (a->p[0] = sift_agg_pgexpr_of(CurrentMemoryContext, (const SiftAggSpec *) a->p[0], (const SiftAggDerive *) a->p[1], (const SiftAggPgItem *) a->p[2], (const SiftAggPgIn *) a->p[3])) :
				a->s[0] == 6 ? (void) (a->b[0] = sift_agg_month_invariant_derive((const SiftAggSpec *) a->p[0], a->s[1])) :
				a->s[0] == 7 ? (void) (a->b[0] = sift_agg_month_expr_jexpr((const SiftAggSpec *) a->p[0], a->s[1], a->s[2], true, (SiftMonthUnit *) a->p[1], (int *) a->p[2], (int *) a->p[3], (Interval *) a->p[4])) :
				(void) (a->b[0] = sift_agg_month_expr_derive((const SiftAggSpec *) a->p[0], a->s[1], a->s[2], (SiftMonthUnit *) a->p[1], &(SiftAggCol) {0}, (int *) a->p[2], (Interval *) a->p[3]));
		else if (w == 3)
			a->s[0] == 0 ? (void) (a->b[0] = ((const SiftStarDim *) a->p[0])->shape.null_safe == 0 && sift_star_push((const SiftStarDim *) a->p[0], 0).kind == SSP_EXACT && sift_star_push((const SiftStarDim *) a->p[0], 0).nkeys > (uint32) sift_limit(point_values, SIFT_POINT_MAX_VALUES)) :
				a->s[0] == 1 ? (void) (a->b[0] = sift_agg_star_one_pass((const SiftAggStarRun *) a->p[0])) :
				(void) (a->p[0] = (void *) sift_agg_star_dim_try((const SiftAggStarRun *) a->p[0], a->s[1]));
		else if (w == 4)
			a->s[0] == 1 ? (void) (a->u[0] = (uint64) sift_agg_preagg_scope_cell_mult(&((const PartBind *) a->p[0])->scope, (const SiftPreaggCubeDesc *) a->p[1], ((const PartBind *) a->p[0])->dict, (const SiftPreaggGroupHdr *) a->p[2])) :
				a->s[0] == 2 ? (void) (a->b[0] = sift_agg_preagg_scope_scale_cell(&((const PartBind *) a->p[0])->scope, ((const SiftAggPreagg *) a->p[1])->spec, (AggAcc *) a->p[2], a->w[1])) :
				a->s[0] == 3 ? (void) (((AggAcc *) a->p[2])->n = ((const SiftPreaggMeasure *) a->p[1])->count_nonnull, a->b[0] = ((const SiftPreaggMeasure *) a->p[1])->count_nonnull == 0 || (sift_agg_linear_fits(&((const PartBind *) a->p[0])->agg[a->s[1]].lin, ((const SiftPreaggMeasure *) a->p[1])->u.i.min_i, ((const SiftPreaggMeasure *) a->p[1])->u.i.max_i) && sift_agg_linear_sum(&((const PartBind *) a->p[0])->agg[a->s[1]].lin, (SiftI128) {(uint64) ((const SiftPreaggMeasure *) a->p[1])->u.i.sum_lo, ((const SiftPreaggMeasure *) a->p[1])->u.i.sum_hi}, (int64) ((const SiftPreaggMeasure *) a->p[1])->count_nonnull, (SiftI128 *) &a->u[0]) && (acc_set_i128((AggAcc *) a->p[2], *(SiftI128 *) &a->u[0]), true))) :
				a->s[0] == 4 ? leaf_b_bin_key(sift_agg_key_bin(((SiftAggPreagg *) a->p[0])->spec, a->s[1]), sift_preagg_trunc_stride(((const PartBind *) a->p[1])->pp->cube[((const PartBind *) a->p[1])->cube].dim_kind[((const PartBind *) a->p[1])->key_dim[a->s[1]]]) != 0, ((SiftAggPreagg *) a->p[0])->spec->key[a->s[1]].typid == DATEOID, (SiftVec *) a->p[2], ((SiftAggPreagg *) a->p[0])->bin_out[a->s[1]]) :
				a->s[0] == 9 ? sift_agg_preagg_meas_acc(&((const SiftAggSpec *) a->p[0])->agg[a->s[1]], sift_pag_measure((const SiftPreaggCubeDesc *) a->p[1], (const SiftPreaggGroupHdr *) a->p[2], a->s[2]), (AggAcc *) a->p[3]) :
				(void) (a->p[0] = sift_agg_member_path((const SiftAggSpec *) a->p[0], a->s[1]));
		else
			a->b[0] = a->p[0] == (void *) sift_f2_unnest_scope_sink;
	}
	else if (op == 105)
	{
		if (w == 0)
			a->s[0] == 0 ? (void) (*a = (F2AggLeafArgs) {.p = {(void *) ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->bridge, ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->bridge_skipped, ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->bridge_parts_skipped, (void *) ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->preloaded, ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->cx, ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->preds, (void *) ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->ext_preds, (void *) ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->zones, (void *) ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->psets, &((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->rowwin}, .u = {((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->tid_lo, ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->tid_hi}, .s = {((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->n_ext_preds, ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->nzones, ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->npreds, ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->sink_leaves ? ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->nsink_leaves : 0}, .b = {((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->tid_range, ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->ext_recheck}}) :
				a->s[0] == 1 ? (void) (*a = (F2AggLeafArgs) {.p = {(void *) ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->preds, (void *) ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->ret_leaf, (void *) ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->sink_leaves, (void *) ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->sink_dict, ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->grans ? &((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->grans->bytes_decoded : NULL}, .s = {((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->npreds, ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->nret, ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->nsink_leaves}, .b = {((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->sink != NULL}}) :
				a->s[0] == 2 ? (void) (((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->bscores = (float4 *) a->p[1]) :
				a->s[0] == 3 ? (void) (F2_GRANS(((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0])), pruned_search)) :
				a->s[0] == 4 ? (a->b[1] ? (void) (F2_GRANS(((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0])), scanned)) : (((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->grans ? (((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->grans->bytes_compressed += a->u[0], ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->grans->bridge_rows += a->s[1]) : 0, a->s[1] > 0 ? (void) (F2_GRANS(((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0])), scanned)) : (void) (F2_GRANS(((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0])), pruned_search)))) :
				a->s[0] == 5 ? (((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->ext_preds = (const SiftColPred *) a->p[1], ((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->n_ext_preds = a->s[1], (void) (((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->bridge_parts_skipped = (uint64 *) a->p[2])) :
				a->s[0] == 6 ? (void) (((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->ext_recheck = true) :
				a->s[0] == 7 ? (void) (((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->heap_decide = true) :
				a->s[0] == 8 ? (((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->zones = (const SiftColPrune *) a->p[1], (void) (((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->nzones = a->s[1])) :
				(((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->dyn_preds = (const SiftDynPred *) a->p[1], (void) (((F2Scan *) (a->b[0] ? ((IndexScanDesc) a->p[0])->opaque : a->p[0]))->ndyn_preds = a->s[1]));
		else if (w == 1)
			a->s[0] == 0 ? (void) (*a = (F2AggLeafArgs) {.p = {((GranuleFilter *) a->p[0])->rel, ((GranuleFilter *) a->p[0])->s, ((GranuleFilter *) a->p[0])->lg, (void *) ((GranuleFilter *) a->p[0])->v, (void *) ((GranuleFilter *) a->p[0])->pp, (void *) ((GranuleFilter *) a->p[0])->exceptions, ((GranuleFilter *) a->p[0])->decided, ((GranuleFilter *) a->p[0])->lg->rec, (void *) ((GranuleFilter *) a->p[0])->lg->loaded, ((GranuleFilter *) a->p[0])->s->cf_ok}, .u = {((GranuleFilter *) a->p[0])->lg->base, ((GranuleFilter *) a->p[0])->lg->prefix_len}, .s = {((GranuleFilter *) a->p[0])->s->lf.af.n}}) :
				a->s[0] == 1 ? (void) (((GranuleFilter *) a->p[0])->s->grans ? (((GranuleFilter *) a->p[0])->s->grans->bytes_compressed += a->u[0]) : 0) :
				a->s[0] == 2 ? (void) (a->w[0] = (uint32) sift_granule_filter_compressed_live_ex(((GranuleFilter *) a->p[0])->v, &((GranuleFilter *) a->p[0])->pp->cf[a->s[1]], (const uint64 *) a->p[1], (uint64 *) a->p[2], (uint64 *) a->p[3], &a->b[0])) :
				(void) (F2_STAT(compressed));
		else
			a->s[0] == 0 ? (void) (a->s[1] = ((const SiftLazyGranule *) a->p[0])->gd.nrows) :
				a->s[0] == 1 ? (void) (a->b[0] = (((const SiftGranuleHeader *) a->p[0])->chunks[a->s[1] + 1].flags & SIFT_CHUNK_HAS_OVERFLOW) != 0) :
				a->s[0] == 2 ? (void) (a->p[0] = a->p[0] ? (void *) ((const SiftPreaggPredBind *) a->p[0])->pred_class : NULL) :
				a->s[0] == 3 ? (void) (a->p[0] = (a->p[0] && ((const SiftPreaggElemBind *) a->p[0])->vq && !((const SiftPreaggElemBind *) a->p[0])->vq->always_true && !((const SiftPreaggElemBind *) a->p[0])->vq_implied) ? (void *) ((const SiftPreaggElemBind *) a->p[0])->vq : NULL) :
				a->s[0] == 4 ? (void) (a->b[0] = ((const SiftF2GranOffer *) a->p[0])->gd && (((const SiftF2GranOffer *) a->p[0])->desc->ext_flags & SIFT_PART_EXT_PREAGG) && (((const SiftF2GranOffer *) a->p[0])->gd->flags & SIFT_GDESC_HAS_PREAGG) && !(((const SiftF2GranOffer *) a->p[0])->rel->rd_rel->relkind == RELKIND_INDEX && sift_f2_rel(((const SiftF2GranOffer *) a->p[0])->rel)->spec.preagg_decl == NULL)) :
				(void) (a->b[0] = ((bool (*) (const SiftPreaggCubeDesc *, void *)) a->p[0])((const SiftPreaggCubeDesc *) a->p[1], a->p[2]));
	}
	else if (op == 106)
	{
		if (w == 0)
		{
			SiftAggPreagg *pa = (SiftAggPreagg *) a->p[0];
			PartBind   *pb = (PartBind *) a->p[1];
			if (a->s[0] == 3)
			{
				const int	j = a->s[1];
				const SiftAggSpec *sp = pa ? pa->spec : (const SiftAggSpec *) a->p[2];
				const SiftAggCall *ac = (sp && j >= 0 && j < sp->naggs) ? &sp->agg[j] : NULL;
				const AggBind *ab = (pb && pb->agg && j >= 0) ? &pb->agg[j] : NULL;
				*a = (F2AggLeafArgs) {.p = {(void *) ac, ab ? (void *) ab->member : NULL}, .w = {ac ? (uint32) ac->kind : 0, ab ? (uint32) ab->src : 0, ac ? ac->arg.typid : 0, ac ? (uint32) sift_agg_class(ac->arg.typid) : 0, ab ? (uint32) ab->dist_kind : 0}, .s = {ac ? ac->fclause : 0, ac ? ac->arg.jleaf : 0, ac ? ac->arg.derive : 0, ab ? ab->idx : 0}, .u = {(pa && ac) ? (uint64) pa->agg_leaf[j] : 0, ac ? (uint64) ac->arg.scale : 0, ac ? (uint64) ac->arg.jmember : 0}, .b = {ab && ab->linear}};
			}
			else if (a->s[0] == 5)
				pb->has_cond_stream |= a->b[0], a->b[1] ? (pb->agg[a->s[1]] = (AggBind) {.src = ASRC_RESIDUAL, .idx = __builtin_ctzll(a->u[0]), .leaf = -1}, 0) : 0, a->b[2] ? (pb->eval_fclause_mask |= a->u[0]) : 0, a->b[3] ? (pb->residual_fclause_mask |= a->u[0]) : 0, pb->agg_cell_mode[a->s[1]] = (uint8) a->w[1];
			else
				a->s[0] == 0 ? (void) (*a = (F2AggLeafArgs) {.p = {(void *) pa->spec, pa->group, pa->fc, (void *) pa->star, pb && pb->pp ? (void *) &pb->pp->cube[pb->cube] : NULL, pa->kb, &pa->dvec, pa->ddata, pa->scratch, (void *) pa->key_type}, .s = {pa->spec->naggs, pa->spec->nkeys, pa->spec->ext ? pa->spec->ext->ndims : 0, (int32) pa->fold_cap}, .b = {pa->spec->ext != NULL, pb && pb->has_dist}}) :
					a->s[0] == 1 ? (void) (*a = (F2AggLeafArgs) {.p = {pb->key_dim, pb->key_scale, pb->dict, pb->dist_dict, pb->pred_dim, pb->qual_dim, (void *) pb->quals, pb->fcol_dim, pb->agg_cell_mode, (void *) pb->exc}, .u = {pb->eval_fclause_mask, pb->residual_fclause_mask, (uint64) (uintptr_t) (pb->pp ? &pb->pp->cube[pb->cube] : NULL)}, .w = {(uint32) pb->scope.mode, (uint32) pb->reads.minmax, (uint32) pb->scope.scope_dim}, .s = {pb->nquals, pb->nexc, pb->nqual_leaves, pb->map_dim}, .b = {pb->cond_streams && pb->ncond_streams > 0, pb->pp && pb->pp->wire_layout == SIFT_PAG_WIRE_SOA, pb->has_cond_stream}}) :
					a->s[0] == 2 ? (void) (*a = (F2AggLeafArgs) {.p = {&pa->kb->n, pa->kb->vec, pa->kb->vp, pa->kb->data, pa->kb->valid, pa->kb->any_null, pa->fold_cells, pa->fold_acc, pa->bin_out, (void *) pa->first}, .u = {(uint64) (uintptr_t) pa->key_leaf, (uint64) (uintptr_t) pa->agg_leaf}}) :
					a->s[0] == 4 ? (pa->fold_cells = (int *) a->p[2], pa->fold_acc = (AggAcc *) a->p[3], (void) (pa->fold_cap = a->w[1])) :
					a->s[0] == 6 ? (void) (pb->map_dim = a->s[1]) :
					a->s[0] == 7 ? (void) (pb->agg[a->s[1]].member = (const char *) a->p[2]) :
					a->s[0] == 8 ? (void) (*a = (F2AggLeafArgs) {.p = {pb->star_key_dim[a->s[1]], (void *) &pa->spec->ext->dim[a->s[1]]}, .w = {(uint32) pa->spec->ext->dim[a->s[1]].mode}, .s = {pa->spec->ext->dim[a->s[1]].nkeys}}) :
					(void) (*a = (F2AggLeafArgs) {.p = {(void *) (pa ? pa->spec : (const SiftAggSpec *) a->p[2])->fcol, (void *) (pa ? pa->spec : (const SiftAggSpec *) a->p[2])->filter}, .u = {sizeof(SiftClause)}, .s = {(pa ? pa->spec : (const SiftAggSpec *) a->p[2])->nfcols, (pa ? pa->spec : (const SiftAggSpec *) a->p[2])->nfilters, sift_agg_spec_nvec(pa ? pa->spec : (const SiftAggSpec *) a->p[2]), sift_agg_spec_fvec(pa ? pa->spec : (const SiftAggSpec *) a->p[2])}, .b = {(pa ? pa->spec : (const SiftAggSpec *) a->p[2])->scope_weights != NULL}});
		}
		else if (w == 1)
			a->s[0] == 2 ? (void) (*a = a->b[0] ? (F2AggLeafArgs) {.p = {a->p[0], (void *) ((const SiftPred *) a->p[0])->s.bytes}, .i = {((const SiftPred *) a->p[0])->i}, .w = {(uint32) ((const SiftPred *) a->p[0])->op, (uint32) ((const SiftPred *) a->p[0])->kind, ((const SiftPred *) a->p[0])->set.n, ((const SiftPred *) a->p[0])->s.len}, .s = {0, ((const SiftPred *) a->p[0])->group, ((const SiftPred *) a->p[0])->vec}, .f = {((const SiftPred *) a->p[0])->f}, .b = {((const SiftPred *) a->p[0])->empty_array, ((const SiftPred *) a->p[0])->set.empty, ((const SiftPred *) a->p[0])->set.has_nan}} : a->s[2] >= 0 ? (F2AggLeafArgs) {.p = {(void *) &((const SiftClause *) a->p[0])[a->s[1]].pred[a->s[2]], (void *) ((const SiftClause *) a->p[0])[a->s[1]].pred[a->s[2]].s.bytes}, .i = {((const SiftClause *) a->p[0])[a->s[1]].pred[a->s[2]].i}, .w = {(uint32) ((const SiftClause *) a->p[0])[a->s[1]].pred[a->s[2]].op, (uint32) ((const SiftClause *) a->p[0])[a->s[1]].pred[a->s[2]].kind, ((const SiftClause *) a->p[0])[a->s[1]].pred[a->s[2]].set.n, ((const SiftClause *) a->p[0])[a->s[1]].pred[a->s[2]].s.len}, .s = {((const SiftClause *) a->p[0])[a->s[1]].npred, ((const SiftClause *) a->p[0])[a->s[1]].pred[a->s[2]].group, ((const SiftClause *) a->p[0])[a->s[1]].pred[a->s[2]].vec}, .f = {((const SiftClause *) a->p[0])[a->s[1]].pred[a->s[2]].f}, .b = {((const SiftClause *) a->p[0])[a->s[1]].pred[a->s[2]].empty_array, ((const SiftClause *) a->p[0])[a->s[1]].pred[a->s[2]].set.empty, ((const SiftClause *) a->p[0])[a->s[1]].pred[a->s[2]].set.has_nan}} : (F2AggLeafArgs) {.s = {((const SiftClause *) a->p[0])[a->s[1]].npred}}) :
				a->s[0] == 3 ? (memset(a->p[1], 0, sizeof(SiftColValue)), a->b[0] ? (void) (((SiftColValue *) a->p[1])->v.i = ((const SiftPred *) a->p[0])->set.values[a->w[1]].i) : (void) (((SiftColValue *) a->p[1])->v.f = ((const SiftPred *) a->p[0])->set.values[a->w[1]].f)) :
				a->s[0] == 4 ? (void) (*a = (F2AggLeafArgs) {.b = {sift_col_def_is_wide((const SiftColDef *) a->p[0]), sift_col_def_has_path((const SiftColDef *) a->p[0])}}) :
				(void) (*a = (F2AggLeafArgs) {.p = {(void *) ((const SiftColSchema *) a->p[0])->cols}, .s = {((const SiftColSchema *) a->p[0])->ncols}});
		else if (w == 2)
			a->s[0] == 0 ? (void) (*a = (F2AggLeafArgs) {.p = {((SiftF2Pull *) a->p[0])->poison, &((SiftF2Pull *) a->p[0])->gv, (void *) ((SiftF2Pull *) a->p[0])->gm}, .w = {((SiftF2Pull *) a->p[0])->n, (uint32) ((SiftF2Pull *) a->p[0])->spec.group[a->s[1]].image}, .s = {((SiftF2Pull *) a->p[0])->spec.group[a->s[1]].leaf}}) :
				(void) (((SiftF2Pull *) a->p[0])->grp[a->s[1]] = (PullGroup) {.doc_valid = (uint64 *) a->p[1], .lay = {.n_parents = a->w[1], .n_elems = a->w[2], .block_elem_off = (uint32 *) a->p[2], .lengths = (uint32 *) a->p[3], .offsets = (uint32 *) a->p[4]}, .has_layout = true, .every_elem = true, .n_elems = a->w[2], .child_data = {a->p[5]}, .child_valid = {(uint64 *) a->p[6]}, .child_type = {(SiftVecType) a->w[3]}});
		else if (w == 3)
			a->s[0] == 0 ? (void) (*a = (F2AggLeafArgs) {.p = {(void *) ((TwoPreaggCtx *) a->p[0])->u->ps.pred, ((TwoPreaggCtx *) a->p[0])->pb.eb.pred_dim, ((TwoPreaggCtx *) a->p[0])->pb.dict, ((TwoPreaggCtx *) a->p[0])->star_in, ((TwoPreaggCtx *) a->p[0])->gcx, &((TwoPreaggCtx *) a->p[0])->validation_mem}, .s = {((TwoPreaggCtx *) a->p[0])->u->ps.npred}}) :
				a->s[0] == 1 ? (void) (((TwoPreaggCtx *) a->p[0])->star_in = (TwoStarIn *) a->p[1]) :
				a->s[0] == 2 ? (void) (*a = (F2AggLeafArgs) {.p = {(void *) ((TwoPreaggCtx *) a->p[0])->star_in[a->s[1]].src, (void *) ((TwoPreaggCtx *) a->p[0])->star_in[a->s[1]].vals}, .w = {((TwoPreaggCtx *) a->p[0])->star_in[a->s[1]].n}, .s = {((TwoPreaggCtx *) a->p[0])->star_in[a->s[1]].nsrc}}) :
				(void) (((TwoPreaggCtx *) a->p[0])->star_in[a->s[1]] = (TwoStarIn) {.src = (const SiftColValue *) a->p[1], .nsrc = a->s[2], .vals = (int64 *) a->p[2], .n = (uint16) a->w[1]});
		else
			a->s[0] == 0 ? (void) (*a = (F2AggLeafArgs) {.p = {((const SiftPreaggGran *) a->p[0])->cells, (void *) ((const SiftPreaggGran *) a->p[0])->soa}, .w = {((const SiftPreaggGran *) a->p[0])->ncells, ((const SiftPreaggGran *) a->p[0])->granule}, .b = {((const SiftPreaggGran *) a->p[0])->pruned_all}}) :
				a->s[0] == 1 ? (void) (*a = (F2AggLeafArgs) {.p = {((const SiftF2GranOffer *) a->p[0])->rel, (void *) ((const SiftF2GranOffer *) a->p[0])->part, (void *) ((const SiftF2GranOffer *) a->p[0])->gd, (void *) ((const SiftF2GranOffer *) a->p[0])->patch, (void *) ((const SiftF2GranOffer *) a->p[0])->patch_attno, (void *) ((const SiftF2GranOffer *) a->p[0])->schema}, .u = {((const SiftF2GranOffer *) a->p[0])->patch ? ((const SiftF2GranOffer *) a->p[0])->patch->attnum_bloom : 0}, .w = {((const SiftF2GranOffer *) a->p[0])->g, ((const SiftF2GranOffer *) a->p[0])->gd ? ((const SiftF2GranOffer *) a->p[0])->gd->nrows : 0, ((const SiftF2GranOffer *) a->p[0])->part ? ((const SiftF2GranOffer *) a->p[0])->part->hdr.ncols : 0}}) :
				a->s[0] == 2 ? (a->b[0] ? (void) (unconstify(SiftPart *, ((const SiftF2GranOffer *) a->p[0])->part)->zone_cache = (void **) a->p[1]) : a->b[1] ? (void) (unconstify(SiftPart *, ((const SiftF2GranOffer *) a->p[0])->part)->zone_cache[a->s[1]] = a->p[1]) : (void) (*a = (F2AggLeafArgs) {.p = {unconstify(SiftPart *, ((const SiftF2GranOffer *) a->p[0])->part), ((const SiftF2GranOffer *) a->p[0])->part->zone_cache, (((const SiftF2GranOffer *) a->p[0])->part->zone_cache && a->s[1] >= 0 && (uint32) a->s[1] < ((const SiftF2GranOffer *) a->p[0])->part->hdr.ncols) ? ((const SiftF2GranOffer *) a->p[0])->part->zone_cache[a->s[1]] : NULL}, .w = {((const SiftF2GranOffer *) a->p[0])->part->hdr.ncols, ((const SiftF2GranOffer *) a->p[0])->part->hdr.ngranules}})) :
				a->s[0] == 3 ? (void) (a->s[1] = sift_f2_offer_leaf((const SiftF2GranOffer *) a->p[0], a->s[1])) :
				(void) (*a = (F2AggLeafArgs) {.p = {((const AggScan *) a->p[0])->scan, ((const AggScan *) a->p[0])->host, ((const AggScan *) a->p[0])->scan ? ((const AggScan *) a->p[0])->scan->xs_snapshot : NULL}});
	}
}
static void
leaf_b_pp_scan(uint32 op, F2AggLeafArgs *a)
{
	uint32		w = a->w[0];
	int			sub = a->s[0];
	if (op == 107)
	{
		if (w == 0)
			sub == 1 ? (void) (a->b[0] = CheckForSerializableConflictOutNeeded((Relation) a->p[0], (Snapshot) a->p[1])) :
				sub == 4 ? (void) (a->p[0] = (void *) sift_agg_key_bin((const SiftAggSpec *) a->p[0], (int) a->u[0])) :
				sub == 6 ? (void) (*(SiftGranuleView *) a->p[2] = sift_agg_correction_view((const SiftF2GranOffer *) a->p[0], (const bool *) a->p[1])) :
				sub == 8 ? (void) (a->p[0] = sift_preagg_part_open_section((Relation) a->p[0], (const SiftPart *) a->p[1], (uint16) a->u[0])) :
				sub == 9 ? (void) (a->p[0] = sift_preagg_cond_open((Relation) a->p[0], (const SiftPart *) a->p[1])) :
				sub == 12 ? (void) (a->p[0] = (void *) sift_preagg_cd_read((Relation) a->p[0], (const SiftDerivedRecord *) a->p[1], (const SiftPart *) a->p[2])) :
				sub == 13 ? (void) (*(SiftPreaggCdDigest *) a->p[3] = sift_preagg_cd_granule_digest(a->p[0], a->u[0], (const Bitmapset *) a->p[1], (const SiftF2Store *) a->p[2])) :
				sub == 14 ? (void) (a->p[0] = (void *) sift_preagg_packed_dv(a->p[0], a->p[1], a->p[2], (uint32) a->u[0], a->u[1], (const SiftGranuleDesc *) a->p[3])) :
				sub == 16 ? (void) (a->b[0] = sift_f2_deletes_heard((Relation) a->p[0], (Relation) a->p[1], (Snapshot) a->p[2])) :
				sub == 17 ? sift_stage_flush((Relation) a->p[0]) :
				sub == 18 ? sift_agg_note_preagg_used((Oid) a->u[0]) :
				sub == 20 ? (void) (a->p[0] = sift_derived_cursor_open((Relation) a->p[0], (const SiftColMetaPageData *) a->p[1], (SiftDerivedLedger *) a->p[2])) :
				sub == 24 ? (void) (a->b[0] = sift_agg_qual_plan_optional((const SiftAggSpec *) a->p[0], (Relation) a->p[1], (List **) a->p[2], (List **) a->p[3], &a->s[1])) :
				sub == 31 ? (a->p[4] = (void *) sift_f2_pin_dv_granule((Relation) a->p[0], (SiftF2PartPin *) a->p[1], (uint32) a->u[0]), (void) (a->b[0] = a->p[2] && (a->u[1] || sift_pdel_idx_may_hit_granule((const SiftPendDelIndex *) a->p[2], &sift_f2_pin_tidx((Relation) a->p[0], (SiftF2PartPin *) a->p[1])[(uint32) a->u[0]])))) :
				sub == 32 ? (a->p[4] = ((SiftDeltaReader *) a->p[0])->source, ((SiftDeltaReader *) a->p[0])->source = NULL, sift_f2_delta_ops.open((SiftDeltaReader *) a->p[0], &(SiftDeltaPart) {(Relation) a->p[1], (const SiftPartitionEntry *) a->p[2], (const SiftPartTailView *) a->p[3], a->u[0], (const SiftPart *) (uintptr_t) a->u[1], a->p[4], NULL})) :
				sub == 33 ? (void) (a->p[0] = (void *) sift_f2_delta_ops.changes(((SiftDeltaReader *) a->p[0])->source, (uint32) a->u[0])) :
				sub == 35 ? (void) (a->p[0] = sift_preagg_cd_prior_granule((Relation) a->p[1], (const SiftPartitionEntry *) (uintptr_t) ((const uint64 *) a->p[3])[6], (const SiftPartTailView *) (uintptr_t) a->u[0], ((const uint64 *) a->p[3])[3], ((const uint64 *) a->p[3])[4], (uint32) (a->u[1] >> 32), (uint32) a->u[1], (Snapshot) (uintptr_t) ((const uint64 *) a->p[3])[5], ((SiftPreaggStored *) a->p[2])->att_bloom, ((SiftPreaggStored *) a->p[2])->inputs, ((SiftPreaggStored *) a->p[2])->binding.store, (SiftPreaggCdDigest) {.delta_cut = ((const uint64 *) a->p[3])[2], .h0 = ((const uint64 *) a->p[3])[0], .h1 = ((const uint64 *) a->p[3])[1]})) :
				sub == 36 ? (void) (sift_agg_qual_scankeys(NULL, (List *) a->p[2], (Relation) a->p[0], (List *) a->p[1], 0, (ScanKey *) a->p[3], &a->s[1], (IndexRuntimeKeyInfo **) &a->p[4], &a->s[2])) :
				sub == 40 ? sift_dvd_horizon_open((SiftDvHorizon *) a->p[0]) :
				sub == 43 ? (void) (a->b[0] = sift_preagg_v2_subtract((const SiftPreaggCubeDesc *) a->p[0], (SiftPreaggGran *) a->p[1], (const SiftGranuleView *) a->p[2], (const uint16 *) a->p[3], (int) a->u[0], (const SiftPreaggReads *) (uintptr_t) a->u[1])) :
				sub == 44 ? sift_preagg_gran_read((Relation) a->p[0], (const SiftPreaggPart *) a->p[1], (int) (a->u[1] >> 32), (uint32) a->u[1], (SiftPreaggGran *) a->p[3]) :
				sub == 45 ? (void) (*(SiftDerivedBase *) a->p[3] = sift_derived_base_of((Relation) a->p[0], (Relation) a->p[1], (Relation) a->p[2], (SiftF2Store *) (uintptr_t) a->u[0])) :
				sub == 46 ? (void) (*(SiftDerivedBase *) a->p[3] = sift_derived_bound((Relation) a->p[0], (Relation) a->p[1], (Relation) a->p[2])) :
				sub == 47 ? (void) (a->p[0] = (void *) sift_preagg_index_prepare((Relation) a->p[0], (Relation) a->p[1], (const SiftDerivedBase *) a->p[2], false)) :
				sub == 48 ? (void) (*(SiftDerivedLinkHeader *) a->p[3] = sift_derived_identity((const SiftDerivedBase *) a->p[0], (Relation) a->p[1])) :
				sub == 50 ? (void) (a->w[0] = (uint32) sift_preagg_index_granularity((Relation) a->p[0])) :
				sub == 51 ? sift_derived_note_unusable((Relation) a->p[0], (const SiftDerivedBase *) a->p[1], (const SiftDerivedLinkHeader *) a->p[2], "sift_preagg") :
				sub == 52 ? (void) (a->b[0] = sift_rel_unique_bound((PlannerInfo *) a->p[0], (RelOptInfo *) a->p[1])) :
				sub == 53 ? (void) (*(SiftDerivedBase *) a->p[2] = sift_derived_bind((Relation) a->p[0], (Relation) a->p[1])) :
				sub == 54 ? sift_derived_base_close((SiftDerivedBase *) a->p[0], (Relation) a->p[1]) :
				sub == 55 ? (void) (a->p[0] = sift_preagg_veto_append((List *) a->p[0], (Oid) a->w[1], (const char *) a->p[1])) :
				sub == 56 ? (void) (a->b[0] = sift_preagg_stored_oid_allowed((Oid) a->w[1], (const List *) a->p[0])) :
				sub == 57 ? (void) (a->p[0] = (void *) sift_agg_index_advice((Relation) a->p[0], (const SiftAggSpec *) a->p[1])) :
				sub == 58 ? (void) (a->p[0] = (void *) sift_agg_cells_vqual_dict_var((const Node *) a->p[0])) :
				(void) (a->s[1] = sift_agg_cells_vqual_absent_leaf((const Node *) a->p[0]));
		else if (w == 1)
			sub == 0 ? (void) (*a = (F2AggLeafArgs) {.p = {((PlannerInfo *) a->p[0])->glob, ((PlannerInfo *) a->p[0])->glob ? GetMemoryChunkContext(((PlannerInfo *) a->p[0])->glob) : NULL, ((PlannerInfo *) a->p[0])->parent_root, ((PlannerInfo *) a->p[0])->parse, a->p[1] ? ((RelOptInfo *) a->p[1])->indexlist : NIL}, .w = {(a->p[1] && ((PlannerInfo *) a->p[0])->simple_rte_array) ? planner_rt_fetch(((RelOptInfo *) a->p[1])->relid, (PlannerInfo *) a->p[0])->relid : InvalidOid, ((PlannerInfo *) a->p[0])->parse ? sift_agg_limit_of(((PlannerInfo *) a->p[0])->parse) : 0}, .s = {((PlannerInfo *) a->p[0])->parse ? list_length(((PlannerInfo *) a->p[0])->parse->rtable) : 0}, .f = {a->p[1] ? ((RelOptInfo *) a->p[1])->rows : 0.0, a->p[1] ? ((RelOptInfo *) a->p[1])->tuples : 0.0}, .b = {a->p[1] && bms_equal(((PlannerInfo *) a->p[0])->all_baserels, ((RelOptInfo *) a->p[1])->reloptkind == RELOPT_OTHER_MEMBER_REL ? ((RelOptInfo *) a->p[1])->top_parent_relids : ((RelOptInfo *) a->p[1])->relids), a->p[1] && extract_actual_clauses(((RelOptInfo *) a->p[1])->baserestrictinfo, true) != NIL}}) :
				sub == 1 ? (void) (*a = (F2AggLeafArgs) {.p = {((const IndexOptInfo *) a->p[2])->indexkeys}, .w = {((const IndexOptInfo *) a->p[2])->indexoid, ((const IndexOptInfo *) a->p[2])->relam, (((const IndexOptInfo *) a->p[2])->hypothetical ? 1u : 0u) | (((const IndexOptInfo *) a->p[2])->indpred != NIL ? 2u : 0u) | (((const IndexOptInfo *) a->p[2])->predOK ? 4u : 0u)}, .s = {((const IndexOptInfo *) a->p[2])->ncolumns}}) :
				sub == 2 ? (void) (((PlannerInfo *) a->p[0])->glob->relationOids = list_append_unique_oid(((PlannerInfo *) a->p[0])->glob->relationOids, (Oid) a->w[1])) :
				sub == 3 ? sift_agg_arm_candidate_priced(a->p[1] ? "sift_proj" : "sift_preagg", a->p[2], a->f[0], a->p[1] ? sift_agg_normal_cost((RelOptInfo *) a->p[1], -1) : a->f[1]) :
				sub == 4 ? sift_agg_arm_candidate_refused(a->p[1] ? "sift_proj" : "sift_preagg", a->p[2], (AggRefusal) (uintptr_t) a->p[3], (const char *) a->p[4], a->f[0] != 0.0) :
				(void) (a->f[0] = sift_agg_table_prune((PlannerInfo *) a->p[0], ((RelOptInfo *) a->p[1])->relid, ((RelOptInfo *) a->p[1])->baserestrictinfo, sift_agg_table_lead((Oid) a->w[1])));
		else if (w == 2)
		{
			if (sub == 1)
			{
				SiftDerivedPredicate *pr = (SiftDerivedPredicate *) a->p[0];
				const SiftCell *cells = (const SiftCell *) a->p[2];
				const int  *atts = (const int *) a->p[3], *leaves = (const int *) a->p[4];
				ExecClearTuple(pr->slot), ResetExprContext(pr->context);
				for (int i = 0; i < a->s[1]; i++)
					pr->slot->tts_isnull[atts[i] - 1] = cells[i].isnull, pr->slot->tts_values[atts[i] - 1] = cells[i].isnull ? (Datum) 0 : sift_derived_scalar_datum(((const SiftDerivedBase *) a->p[1])->store, TupleDescAttr(pr->slot->tts_tupleDescriptor, atts[i] - 1), leaves[i], cells[i], pr->context->ecxt_per_tuple_memory);
				ExecStoreVirtualTuple(pr->slot), a->b[0] = ExecQual(pr->qual, pr->context);
			}
			else
				sub == 0 ? (void) (*(SiftDerivedPredicate *) a->p[2] = sift_derived_predicate_begin((Relation) a->p[0], (List *) a->p[1])) : leaf_b_pp_walk_q((const Query *) a->p[0], &(PPWalkCtx) {(void (*) (void *, size_t, int)) a->p[2], (void (*) (void *, size_t, Oid)) a->p[3], a->p[1], (size_t) a->u[0], a->b[0]});
		}
	}
	else if (op == 108)
	{
		if (w == 0)
			sub == 0 ? (void) (a->b[0] = (((const AggCol *) a->p[1])->jmember > 0 || !((const AggCol *) a->p[1])->jsonb_cast) && (a->s[1] = ((const AggCol *) a->p[1])->jmember > 0 ? sift_agg_member_vatt(((const AggCol *) a->p[1])->jmember, ((const AggCol *) a->p[1])->jsonb_cast) : sift_agg_jvatt_base(false, ((const AggCol *) a->p[1])->jint, ((const AggCol *) a->p[1])->typid) + ((const AggCol *) a->p[1])->leaf, leaf_b_reads_attno_walk((Node *) ((const AggScan *) a->p[0])->spec->vqual, &a->s[1]))) :
				sub == 1 ? sift_agg_bq_filter((SiftAggBq *) a->p[0], (SiftBatchSel *) a->p[1]) :
				sub == 2 ? sift_agg_derived_eval((SiftAggDerived *) a->p[0], (SiftBatchSel *) a->p[1]) :
				sub == 3 ? sift_agg_refuse_nan((const SiftVec *) a->p[0], (const SiftBatchSel *) a->p[1]) :
				sub == 4 ? ((const SiftF2Batch *) a->p[0])->load_leaves(((const SiftF2Batch *) a->p[0])->load_ctx, (const int *) a->p[1], a->s[1], (const uint64 *) a->p[2], ((const SiftF2Batch *) a->p[0])->n) :
				sub == 5 ? ((const SiftF2Batch *) a->p[0])->load_elems(((const SiftF2Batch *) a->p[0])->load_ctx, a->s[1], (const uint16 *) a->p[1], (int) (uintptr_t) a->p[2]) :
				sub == 6 ? (void) (a->b[0] = ((const SiftF2Batch *) a->p[0])->leaf_zone(((const SiftF2Batch *) a->p[0])->load_ctx, a->s[1], (SiftZone *) a->p[1], (uint32 *) a->p[2])) :
				sub == 7 ? (void) (a->b[0] = sift_shred_held_int((const char *) a->p[0], a->w[1], &a->i[0])) :
				sub == 8 ? (void) (sift_array_layout_from_lengths((const int64 *) a->p[0], (const bool *) a->p[1], a->w[1], (SiftArrayLayout *) a->p[2])) :
				sub == 9 ? (void) (a->p[0] = sift_agg_pipe_filter_raising((SiftAggPipe *) a->p[0], (int (*) (void *, int)) a->p[2], a->p[1])) :
				sub == 10 ? sift_agg_pipe_run_gated((SiftAggPipe *) a->p[0], (SiftVec **) a->p[1], (SiftBatchSel *) a->p[2], (const SiftAggPipeGate *) a->p[3]) :
				sub == 11 ? (void) (a->u[0] = sift_star_probe((const SiftStarDim *) a->p[0], (const SiftStarProbe *) a->p[1], (uint32 *) a->p[2])) :
				sub == 12 ? (a->b[0] ? (void) (a->s[1] = ((int (*) (const void *, int)) a->p[1])(a->p[3], a->s[1])) : (void) (a->p[0] = leaf_b_late_jexpr_mut((Node *) a->p[0], &(LateJexprMutCtx) {(int (*) (const void *, int)) a->p[1], (Expr *(*) (const void *, int)) a->p[2], a->p[3], (const int *) a->p[4]}))) :
				sub == 13 ? sift_agg_pipe_eval_expr((SiftAggPipe *) a->p[0], (SiftAggPipeBatch *) a->p[1], (Expr *) a->p[2]) :
				sub == 14 ? (void) (sift_agg_json_float_int_raise((Oid) a->w[1], a->f[0])) :
				(void) (a->p[0] = (void *) sift_agg_member_numeric_match((const SiftAggSpec *) a->p[0], a->s[1]));
		else if (w == 1)
			sub == 0 ? (void) (a->p[0] = sift_agg_pgexpr_bind(CurrentMemoryContext, (const SiftAggSpec *) a->p[0], (const SiftAggDerive *) a->p[1], (const SiftVec *(*) (void *, const SiftAggInCol *)) a->p[2], a->p[3], (const SiftVec **) a->p[4])) :
				sub == 1 ? (void) (*(SiftDateBin *) a->p[1] = sift_agg_datebin((const SiftAggBin *) a->p[0])) :
				sub == 2 ? sift_datebin_raise((SiftDateBinStatus) a->s[1]) :
				sub == 3 ? (a->p[0] = sift_agg_pipe_new(CurrentMemoryContext, (const SiftAggSpec *) a->p[0], (SiftAggGroup *) a->p[2], (SiftAggRows *) a->p[3], a->s[1], (const SiftVecType *) a->p[1]), sift_agg_star_attach((SiftAggStarRun *) a->p[4], (SiftAggPipe *) a->p[0])) :
				sub == 4 ? sift_agg_preagg_finish((SiftAggPreagg *) a->p[1], (const SiftAggSpec *) a->p[0], (Relation) a->p[2], a->s[1] != 0, a->u[0]) :
				sub == 5 ? (void) (a->p[0] = a->s[1] == 0 ? (void *) sift_agg_preagg_try_granule : (void *) sift_f2_agg_sink) :
				sub == 6 ? (void) (a->p[0] = sift_agg_bq_open(CurrentMemoryContext, (const List *) a->p[0], (const SiftAggInput *) a->p[1], (const SiftVec *(*) (void *, const SiftAggInCol *)) a->p[2], a->p[3], (const SiftAggExec *) a->p[4], a->b[0])) :
				sub == 7 ? (void) (a->p[0] = sift_agg_bq_open_uncast(CurrentMemoryContext, (const List *) a->p[0], (const SiftAggInput *) a->p[1], (const SiftVec *(*) (void *, const SiftAggInCol *)) a->p[2], a->p[3], (const SiftAggExec *) a->p[4], a->b[0])) :
				sub == 8 ? (void) (a->u[0] = (uint64) sift_agg_tid_mask((SiftAggVet *) a->p[0], a->u[0], a->u[1], (const uint64 *) a->p[1], a->s[1], a->s[2], (SiftBatchSel *) a->p[2])) :
				sub == 9 ? (void) (a->b[0] = sift_agg_star_joins_none((const SiftAggStarRun *) a->p[0])) :
				sub == 10 ? (void) (a->b[0] = sift_agg_preagg_star_ok((const SiftAggSpec *) a->p[0])) :
				sub == 11 ? (void) (a->b[0] = sift_agg_pgexpr_sourceless((const SiftAggSpec *) a->p[0], (const SiftAggDerive *) a->p[1])) :
				sub == 12 ? (void) (a->b[0] = sift_agg_preagg_try_part((SiftAggPreagg *) a->p[0], (const SiftPartDesc *) a->p[1], (const SiftColSchema *) a->p[2], a->b[0])) :
				sub == 13 ? (void) (a->b[0] = ((SiftAggChunkFn) a->p[0])(a->p[1], (const SiftTidBridge **) a->p[2]), a->u[0] = a->b[0] ? (*(const SiftTidBridge **) a->p[2])->ntids : 0) :
				sub == 14 ? sift_agg_derive_batch((SiftAggGroup *) a->p[0], (SiftAggDerived *) a->p[1], a->s[1], (SiftBatchSel *) a->p[2], (SiftVec **) a->p[3]) :
				sub == 15 ? sift_agg_vet_end((SiftAggVet *) a->p[0]) :
				sub == 16 ? sift_agg_group_update((SiftAggGroup *) a->p[0], (SiftBatchSel *) a->p[1], (SiftVec **) a->p[2], (SiftVec **) a->p[3]) :
				sub == 17 ? sift_agg_pipe_run((SiftAggPipe *) a->p[0], (SiftVec **) a->p[1], (SiftBatchSel *) a->p[2]) :
				sub == 18 ? ((SiftAggBatchFn) a->p[0])(a->p[1], (SiftBatchSel *) a->p[2], (SiftVec **) a->p[3], (SiftVec **) a->p[4]) :
				sub == 19 ? sift_agg_star_scan_end((SiftAggStarRun *) a->p[0], (SiftAggPipe *) a->p[1]) :
				sub == 20 ? sift_agg_test_wait() :
				sub == 21 ? sift_agg_preagg_attach((SiftAggPreagg *) a->p[0], (Relation) a->p[1], (Relation) a->p[2]) :
				sub == 22 ? sift_agg_preagg_set_group((SiftAggPreagg *) a->p[0], (SiftAggGroup *) a->p[1]) :
				sub == 23 ? sift_agg_par_end((struct SiftAggParScan *) a->p[0]) :
				sub == 24 ? sift_agg_pinrun_end((struct SiftAggPinRun *) a->p[0]) :
				sub == 25 ? sift_pin_win_drain((SiftPinWin *) a->p[0], (uint64 *) a->p[1], (uint64 *) a->p[2], (uint64 *) a->p[3]) :
				sub == 26 ? index_rescan((IndexScanDesc) a->p[0], (ScanKey) a->p[1], a->s[1], NULL, 0) :
				sub == 27 ? sift_f2_scan_sink((IndexScanDesc) a->p[0], sift_f2_agg_sink, a->p[1], (const int *) a->p[2], a->s[1]) :
				sub == 28 ? sift_f2_scan_morsel((IndexScanDesc) a->p[0], (const SiftParPartRef *) a->p[1], (uint32) a->u[0], (uint32) a->s[1]) :
				sub == 29 ? sift_vx_affine_check((const SiftAggSpec *) a->p[0], (const SiftVec *) a->p[1], (SiftBatchSel *) a->p[2]) :
				sub == 30 ? (a->p[0] = sift_agg_preagg_begin((const SiftAggSpec *) a->p[0], (SiftAggGroup *) a->p[1], (const int *) a->p[2], (SiftAggVet *) a->p[3], (AggVisMap *) a->p[4], (SiftAggScanStats *) a->p[5]), (a->p[0] && a->p[6]) ? sift_agg_preagg_set_star((SiftAggPreagg *) a->p[0], (SiftAggStarRun *) a->p[6]) : (void) 0) :
				sub == 31 ? (void) (a->p[0] = (void *) sift_agg_preagg_index_cover((SiftAggPreagg *) a->p[0], (Relation) a->p[1], (Relation) a->p[2], (Snapshot) a->p[3], (const SiftScopeRouter *) a->p[4], (ScanKey) a->p[5], a->s[1], (const uint64 **) a->p[6], (int *) a->p[7])) :
				sub == 32 ? (void) (a->p[0] = sift_agg_par_begin((const SiftAggSpec *) a->p[0], (SiftAggGroup *) a->p[1], (SiftAggRows *) a->p[2], (SiftAggScanStats *) a->p[3], (const int *) a->p[4], (Relation) a->p[5], (Snapshot) a->p[6], (bool (*) (void *, const SiftPartDesc *)) a->p[7], a->p[8])) :
				sub == 33 ? (void) (a->p[0] = sift_agg_pin_begin((const SiftAggSpec *) a->p[0], (SiftAggGroup *) a->p[1], (SiftAggScanStats *) a->p[3], (const int *) a->p[4], (Relation) a->p[5], (Snapshot) a->p[6], (bool (*) (void *, const SiftPartDesc *)) a->p[7], a->p[8], (SiftAggPipe *) a->p[2], (const SiftAggPinCol *) a->p[9], a->s[1])) :
				sub == 34 ? (void) (a->p[0] = sift_pin_win_json((Relation) a->p[5], (Snapshot) a->p[6], (const int *) a->p[9], a->s[1], (const SiftColDef *) a->p[0], (bool (*) (void *, const SiftPartDesc *)) a->p[7], a->p[8])) :
				sub == 35 ? (void) (a->p[0] = sift_agg_par_window((struct SiftAggParScan *) a->p[0])) :
				(void) (a->p[0] = sift_agg_pinrun_window((struct SiftAggPinRun *) a->p[0]));
		else if (w == 2)
		{
			if (sub == 0)
			{
				(!RecoveryInProgress() && sift_stage_has_pending((Relation) a->p[2])) ? sift_stage_flush((Relation) a->p[2]) : (void) 0, sift_meta_plan_cache_begin();
				PG_TRY();
				{
					a->p[4] = (void *) sift_plan_hydrated_get((Relation) a->p[2], CurrentMemoryContext), sift_agg_vis_fence(&((AggScan *) a->p[0])->vis, (Relation) a->p[2], (Snapshot) a->p[3], sift_agg_vis_ask_index_ver(&((AggScan *) a->p[0])->vet, (Relation) a->p[2])), a->p[5] = sift_index_beginscan((Relation) a->p[1], (Relation) a->p[2], (Snapshot) a->p[3], a->s[1]);
				}
				PG_FINALLY();
				{
					sift_meta_plan_cache_end();
				}
				PG_END_TRY();
			}
			else if (sub == 2)
			{
				Oid			opno = InvalidOid;
				const Var  *v = sift_col_or_consts((const Node *) a->p[0], &opno, (Datum **) &a->p[1], &a->s[1]);
				*a = (v && a->s[1] > 0) ? (F2AggLeafArgs) {.p = {a->p[0], a->p[1]}, .w = {opno, v->vartype, (uint32) v->varattno}, .s = {0, a->s[1]}, .b = {true}} : (F2AggLeafArgs) {0};
			}
			else if (sub == 23)
			{
				ItemPointerData tid;
				sift_f2_tid_set(&tid, a->u[0]), a->b[0] = table_tuple_fetch_row_version((Relation) a->p[0], &tid, (Snapshot) a->p[1], (TupleTableSlot *) a->p[2]);
			}
			else
				sub == 1 ? (void) (a->b[0] = sift_col_key_preds(&(ScanKeyData) {.sk_flags = a->s[1], .sk_attno = (AttrNumber) a->s[2], .sk_strategy = a->s[3], .sk_subtype = (Oid) a->w[1], .sk_collation = (Oid) a->w[2], .sk_argument = (Datum) a->u[0]}, 1, &(ColKeys) {.defs = ((const SiftColSchema *) a->p[0])->cols, .ndefs = ((const SiftColSchema *) a->p[0])->ncols, .first = (const int *) a->p[1], .idesc = (TupleDesc) a->p[2]}, (SiftColPred *) a->p[3])) :
					sub == 3 ? (void) (a->b[0] = sift_agg_ranges_of(CurrentMemoryContext, (const Node *) a->p[0], SIFT_AGG_BQ_RELID, (ParamListInfo) a->p[1], (SiftAggInput *) a->p[2], (SiftAggRangeSet *) a->p[3]) && ((SiftAggRangeSet *) a->p[3])->nranges > 0) :
					sub == 4 ? (void) (a->s[1] = sift_agg_star_attr_pushes((const SiftAggStarRun *) a->p[0], (int *) a->p[1], (const SiftAggXDim **) a->p[2], (const SiftStarDim **) a->p[3], (int *) a->p[4], (SiftStarPush *) a->p[5])) :
					sub == 6 ? (void) (a->b[0] = sift_f2_agg_eval_const_or_runtime((const SiftAggSpec *) a->p[0], (const Node *) a->p[1], (Datum *) &a->u[0], &a->b[1])) :
					sub == 7 ? (void) (a->p[0] = (void *) sift_f2_store_part_phys((const SiftF2Store *) a->p[1], ((const SiftF2Store *) a->p[1])->host->build_col_map((const SiftF2Store *) a->p[1], (Relation) a->p[0], (SiftPart *) a->p[2], CurrentMemoryContext), CurrentMemoryContext)) :
					sub == 8 ? (void) (a->p[0] = (void *) sift_plan_cache_get_plan((Relation) a->p[0])) :
					sub == 9 ? (void) (a->b[0] = sift_plan_tail_stats((Relation) a->p[0], (const SiftPlanSnapshot **) a->p[1], (MemoryContext) a->p[2]).has_l0) :
					sub == 10 ? (void) (a->b[0] = sift_plan_card_built((const SiftPlanSnapshot *) a->p[0], a->w[1])) :
					sub == 11 ? (void) (a->p[0] = (void *) sift_plan_card_get((const SiftPlanSnapshot *) a->p[0])) :
					sub == 12 ? sift_plan_card_put((const SiftPlanSnapshot *) a->p[0], (SiftCardStatsView *) a->p[1], (MemoryContext) a->p[2], a->w[1], (const SiftPlanCardPart *) a->p[3], a->s[1]) :
					sub == 13 ? sift_part_set_read_page((SiftPart *) a->p[0], MemoryContextAllocZero((MemoryContext) a->p[1], sizeof(SiftPartReadPage)), 0) :
					sub == 14 ? (void) (a->p[0] = sift_f2_store_scan_open((const SiftStoreScanOpts *) a->p[0])) :
					sub == 15 ? (void) (a->p[0] = sift_f2_store_scan_next_run((SiftStoreScan *) a->p[0], a->b[0])) :
					sub == 16 ? (void) (a->b[0] = sift_f2_store_part_next((SiftStorePart *) a->p[0], (SiftF2Batch *) a->p[1])) :
					sub == 17 ? sift_f2_store_scan_morsel_begin((SiftStoreScan *) a->p[0], (const uint64 *) a->p[1]) :
					sub == 18 ? sift_f2_store_scan_morsel((SiftStoreScan *) a->p[0], (const SiftParPartRef *) a->p[1], a->w[1], a->w[2], (SiftF2Sink) a->p[2], a->p[3]) :
					sub == 19 ? sift_f2_store_scan_close((SiftStoreScan *) a->p[0]) :
					sub == 20 ? (void) sift_struct_epoch_hold((Relation) a->p[0], ((EState *) a->p[2])->es_query_cxt) :
					sub == 21 ? (void) (a->u[0] = (uint64) sift_agg_vexpr_filter((SiftVexprCtx *) a->p[0], (const SiftAggVexpr *) a->p[1], (const SiftAggBatch *) a->p[2], (uint64 *) a->p[3])) :
					sub == 22 ? (void) (*a = (F2AggLeafArgs) {.p = {((EState *) a->p[0])->es_query_cxt, ((EState *) a->p[0])->es_snapshot, ((EState *) a->p[0])->es_param_list_info}}) :
					sub == 24 ? sift_tourn_run((SiftTournament *) a->p[0], (const SiftTournOps *) a->p[1], a->p[2]) :
					sub == 25 ? (void) (a->b[0] = sift_part_has_col_delta((Relation) a->p[0], (const SiftPartitionEntry *) a->p[1])) :
					sub == 26 ? sift_part_tail_read((Relation) a->p[0], (const SiftPartitionEntry *) a->p[1], (SiftPartTailView *) a->p[2]) :
					sub == 27 ? sift_tourn_page_frontier((SiftTournament *) a->p[0], a->w[1]) :
					sub == 28 ? (void) (a->b[0] = sift_tourn_push((SiftTournament *) a->p[0], (SiftTournKind) a->s[1], a->w[1], a->w[2], a->w[3], (const SiftTournBound *) a->p[1], (const SiftTournBound *) a->p[2])) :
					sub == 29 ? (void) (a->b[0] = sift_tourn_offer((SiftTournament *) a->p[0], (const SiftTopNWinRow *) a->p[1])) :
					sift_agg_input_bind((SiftAggInput *) a->p[0], (EState *) a->p[1]);
		}
	}
}
SiftStatus
sift_f2agg_leaf_b(uint32 op, F2AggLeafArgs *a, SiftErrBuf *err)
{
	SiftStatus	st;
	SIFT_HOST_TRY(err, st)
	{
		op <= 101 ? leaf_b_vis_stats(op, a) : op <= 103 ? leaf_b_part_preagg(op, a) : op <= 106 ? leaf_b_agg_scan(op, a) : leaf_b_pp_scan(op, a);
	}
	SIFT_HOST_CATCH();
	return st;
}
/* ---- Irreducible external C entrypoints (F2E / Map / Prim / Scan) ---- */
void
sift_f2_sink_verdict(const F2Scan *s, Verdict v, uint64 *live, uint64 *maybe, int r)
{
	if (v == V_MAYBE && !s->sink_maybe)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("a qual of the aggregate cannot be decided on the stored values"), errhint("Run the statement with sift.enable_agg = off: the heap decides such a qual.")));
	live[r >> 6] |= (uint64) (v == V_YES) << (r & 63), maybe[r >> 6] |= (uint64) (v == V_MAYBE) << (r & 63);
}
void sift_agg_preagg_meas_acc(const SiftAggCall *a, const SiftPreaggMeasure *pm, AggAcc *out) { !sift_agg_preagg_try_meas_acc(a, pm, out) ? float_overflow_error() : (void) 0; }
Oid sift_agg_map_month_day_pair(PlannerInfo *rt, RelOptInfo *rl, Relation h, Relation b, const SiftAggSpec *sp, List *ix, double rows, List **v, double *cs) { F2B_OID_TRAMP(NULL, sift_rs_map_month_day_pair(rt, rl, h, b, sp, ix, rows, v, cs, &_o, &_sift_eb)); }
bool sift_agg_map_preagg_try_granule(void *a, const SiftF2GranOffer *o) { F2B_BOOL_TRAMP(NULL, sift_rs_map_preagg_try_granule((SiftAggMapPreagg *) a, o, &_ok, &_sift_eb)); }
SiftAggPgExpr *sift_agg_map_dim_open_rcol_expr(SiftAggMapPreagg *m, Expr *e, List *v, uint8 *sk, int *pay, int *nin, bool *ue, SiftAggPgExpr ***cs, int nc, int i, bool *ow) { F2B_PTR_TRAMP(SiftAggPgExpr *, NULL, sift_rs_map_dim_open_rcol_expr(m, e, v, sk, pay, nin, ue, cs, nc, i, ow, &_r, &_sift_eb)); }
void sift_r3_raw_note_source_view_visit(void) { sift_phase_visit(sift_resource_id(col_lookup_raw_copy, source_view_visits, count)); }
bool sift_f2e_pg_pdel_idx_has(const void *px, uint64 tid) { return sift_pdel_idx_has((const SiftPendDelIndex *) px, tid); }
bool sift_f2e_pg_part_read_sec(void *rel, const void *part, const void *zs, uint64 off, uint64 len, void *dst, SiftErrBuf *err) { F2AGG_TRY_RET(err, bool, false, (sift_part_read_section_bytes((Relation) rel, (const SiftPart *) part, (const SiftSecDirEntry *) zs, off, len, dst), true)); }
void *
sift_f2e_pg_read_sec_in_cx(Relation rel, const SiftPart *part, uint16 tag, MemoryContext cx, uint64 *len_out, SiftErrBuf *err)
{
	F2AggLeafArgs a = {.p = {rel, (void *) part, cx}, .w = {2, tag}};
	SiftStatus	st = sift_f2agg_leaf_b(102, &a, err);
	return (*len_out = st == SIFT_STATUS_OK ? a.u[0] : 0), st == SIFT_STATUS_OK ? a.p[0] : NULL;
}
SiftGranuleView
sift_agg_correction_view(const SiftF2GranOffer *o, const bool *want)
{
	char	   *rec = MemoryContextAllocHuge(CurrentMemoryContext, o->gd->data_len);
	return (sift_phase_visit(sift_resource_id(col_preagg_overlay, correction_view_visits, count)), sift_part_read_granule_into(o->rel, o->part, o->g, want, o->gd, rec), sift_granule_open_part(o->rel, o->part, rec, o->gd->data_len, o->gd));
}
bool sift_agg_preagg_rows_known(const SiftAggVet *vet, AggVisMap *vis, const SiftF2GranOffer *o) { return o->vis != SIFT_GVIS_HEAP ? o->vis == SIFT_GVIS_SETTLED : (sift_agg_vis_part_settled(vet, o->desc) || sift_agg_vis_range_all_visible(vis, vet->heap, o->desc, o->gd->tid_min, o->gd->tid_max, 4096)); }
const Node *
sift_f2_agg_strip_relabel_node(const Node *e)
{
	while (e && IsA(e, RelabelType))
		e = (const Node *) ((const RelabelType *) e)->arg;
	return e;
}
bool
sift_f2_agg_eval_const_or_runtime(const SiftAggSpec *spec, const Node *r, Datum *out, bool *isnull)
{
	PlanState  *ps = spec->exec ? spec->exec->ps : NULL;
	if (IsA(r, Const))
		return (*isnull = ((const Const *) r)->constisnull, *out = ((const Const *) r)->constvalue, true);
	if (ps && !contain_var_clause((Node *) r) && !contain_volatile_functions((Node *) r) && !contain_subplans((Node *) r))
	{
		int16		len;
		bool		byval;
		return (*out = ExecEvalExprSwitchContext(ExecInitExpr((Expr *) r, ps), GetPerTupleExprContext(ps->state), isnull), get_typlenbyval(exprType(r), &len, &byval), *out = *isnull ? (Datum) 0 : datumCopy(*out, byval, len), true);
	}
	return false;
}
void sift_agg_scan_run_ext(const SiftAggSpec *sp, SiftAggGroup *g, Relation h, Relation idx, ScanKey k, int nk, Snapshot sn, const uint64 *sk, int nsk, const SiftScopeRouter *rt, SiftAggScanStats *st, SiftAggStarRun *star, SiftAggChunkFn nc, void *ca) { SIFT_RS_CALL(NULL, sift_rs_agg_scan_run_ext(sp, g, h, idx, k, nk, sn, sk, nsk, rt, st, star, nc, ca, &_sift_eb)); }
SiftAggScan *sift_agg_scan_begin(const SiftAggSpec *sp, Relation h, Relation idx, ScanKey k, int nk, const SiftStoreQuals *q, Snapshot sn, SiftAggScanStats *st, SiftAggStarRun *star, SiftAggRows *r, SiftAggBatchFn em, void *ea) { F2B_PTR_TRAMP(SiftAggScan *, NULL, sift_rs_agg_scan_begin(sp, h, idx, k, nk, q, sn, st, star, r, em, ea, &_r, &_sift_eb)); }
void sift_agg_scan_morsel(SiftAggScan *s, SiftAggGroup *into, const SiftParPartHdr *h, uint32 f, uint32 n) { SIFT_RS_CALL(NULL, sift_rs_agg_scan_morsel(s, into, h, f, n, &_sift_eb)); }
void sift_agg_scan_unmatched(SiftAggScan *s) { sift_agg_pipe_finish(s->pipe); }
void sift_agg_scan_end(SiftAggScan *s) { SIFT_RS_CALL(NULL, sift_rs_agg_scan_end(s, &_sift_eb)); }
void sift_f2_agg_source_par_plan(EState *es, const SiftAggInput *in, SiftParPlan *o) { SIFT_RS_CALL(NULL, sift_rs_agg_source_par_plan(es, in, o, &_sift_eb)); }
