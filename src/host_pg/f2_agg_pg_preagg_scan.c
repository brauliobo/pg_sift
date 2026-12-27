/*
 * host_pg/f2_agg_pg_preagg_scan.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf
 * dispatcher and external C trampolines for F2E, Preagg, Map, Stats, and Scan.
 */
/* check-memory: allow-allocs leaf primitives follow caller MemoryContext */
#include "host_pg/f2_agg_pg.h"
#include "core/sift_rs_ffi.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "utils/datum.h"
#include "agg/cost/ffi.h"
#include "agg/gen/gen.h"
#include "agg/par/ffi.h"
#include "agg/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/unnest/ffi.h"
#include "col/f2/agg/card_int.h"
#include "col/f2/agg/two_preagg_int.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/preagg/storage.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/agg/scan_int.h"
#include "col/f2/derived/ffi.h"
#include "col/f2/ffi.h"
#include "col/f2/scan/int.h"
#include "col/granule/part/int.h"
#include "col/shred/ffi.h"
#include "core/ffi.h"
#include "core/shm/ffi.h"
#pragma GCC diagnostic ignored "-Wmissing-prototypes"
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
#include "host_pg/f2_typed_leaves.h"
SiftStatus sift_pg_f2store_agg_vis_map(void *p_0, void *p_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		(void) (*m = (AggVisMap) {.cx = (MemoryContext) p_1, .vmbuf = InvalidBuffer});
	);
}
SiftStatus sift_pg_f2store_vis_f2_begin(void *p_0, void *p_1, void *p_2, uint64 u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		(m->fenced = true, m->mvcc = IsMVCCSnapshot((Snapshot) p_2), sift_vis_f2_begin(&m->guard, (Relation) p_1, u_0));
	);
}
SiftStatus sift_pg_f2store_heap(void **p_0, void **p_1, void **p_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggVet *v = (SiftAggVet *) (*p_0);
		(void) (({ void * result_p0 = v->heap; void * result_p1 = v->snap; void * result_p2 = CurrentMemoryContext; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (void) 0; }));
	);
}
SiftStatus sift_pg_f2store_sparse(void *p_0, bool b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		(void) (m->sparse = b_0);
	);
}
SiftStatus sift_pg_f2store_vis_part_inserts_settled(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggVet *v = (SiftAggVet *) p_0;
		(void) ((*b_0) = p_1 && sift_vis_part_inserts_settled((const SiftPartDesc *) p_1, v->heard_xmin));
	);
}
SiftStatus sift_pg_f2store_vis_f2_desc(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		(void) ((*b_0) = (m->fenced && (!p_1 || m->guard.part_gen != ((const SiftPartDesc *) p_1)->part_gen)) ? (sift_vis_f2_desc(&m->guard, (const SiftPartDesc *) p_1), true) : false);
	);
}
SiftStatus sift_pg_f2store_vis_f2_current(void *p_0, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		(void) ((*b_0) = m->fenced && m->mvcc && sift_vis_f2_current(&m->guard));
	);
}
SiftStatus sift_pg_f2store_col_ops(void *p_0, void *p_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggVet *v = (SiftAggVet *) p_0;
		{

			((sift_col_ops((Relation) p_1)->deletes_heard && sift_col_ops((Relation) p_1)->deletes_heard((Relation) p_1, v->heap, v->snap))) ? (void) (v->heard_xmin = sift_vis_snap_xmin(v->snap)) : (void) 0;
			(void) 0;
		}
	);
}
SiftStatus sift_pg_f2store_f2_deletes_heard_ver(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggVet *v = (SiftAggVet *) p_0;
		{
			uint64		ver = 0;
			bool		hv = false;
			(sift_f2_deletes_heard_ver((Relation) p_1, v->heap, v->snap, &ver, &hv)) ? (void) (v->heard_xmin = sift_vis_snap_xmin(v->snap)) : (void) 0;
			(void) ((*u_0) = hv ? ver : sift_vis_f2_manifest_now((Relation) p_1));
		}
	);
}
SiftStatus sift_pg_f2store_vis_f2_current_100_9(void *p_0, void *p_1, uint32 w_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggVet *v = (SiftAggVet *) p_0;
		(void) ((*b_0) = IsMVCCSnapshot(v->snap) && VM_ALL_VISIBLE(v->heap, (BlockNumber) w_1, &v->vmbuf) && sift_vis_f2_current((SiftVisF2Guard *) p_1));
	);
}
SiftStatus sift_pg_f2store_agg_vet_fetch(void *p_0, uint64 u_0, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggVet *v = (SiftAggVet *) p_0;
		(void) ((*b_0) = sift_agg_vet_fetch(v, u_0));
	);
}
SiftStatus sift_pg_f2store_visibilitymap_get_status(void *p_0, void *p_1, uint32 w_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		(void) ((*b_0) = (visibilitymap_get_status((Relation) p_1, (BlockNumber) w_1, &m->vmbuf) & VISIBILITYMAP_ALL_VISIBLE) != 0);
	);
}
SiftStatus sift_pg_f2store_vm_dirty_build(void *p_0, void *p_1, uint32 w_1, uint32 w_2, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		{
			if (!m->built)
			{
				MemoryContext old = MemoryContextSwitchTo(m->cx);
				sift_vm_dirty_build(&m->dirty, (Relation) p_1);
				MemoryContextSwitchTo(old);
				m->built = true;
			}
			(*b_0) = !sift_vm_dirty_overlaps(&m->dirty, (BlockNumber) w_1, (BlockNumber) w_2);
		}
	);
}
SiftStatus sift_pg_f2store_vm_dirty_free(void *p_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		BufferIsValid(m->vmbuf) ? (ReleaseBuffer(m->vmbuf), m->vmbuf = InvalidBuffer) : 0, m->built ? (sift_vm_dirty_free(&m->dirty), (void) (m->built = false)) : (void) 0;
	);
}
SiftStatus sift_pg_f2store_sparse_100_14(void **p_0, bool *b_0, bool *b_1, bool *b_2, bool *b_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) (*p_0);

		(void) (({ bool result_b0 = m->sparse; bool result_b1 = m->guard.remapped; bool result_b2 = m->fenced; bool result_b3 = m->mvcc; (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*b_3) = result_b3; (*p_0) = 0; (void) 0; }));
	);
}
SiftStatus sift_pg_f2store_cache_room(uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_cache_room((Size) u_0))); }
SiftStatus sift_pg_f2store_cache_register(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(leaf_b_colstat_cache = (SiftCacheKind) {"part column totals", (uint64 (*) (void *)) p_0, (bool (*) (void *)) p_1, NULL}, sift_cache_register(&leaf_b_colstat_cache)); }
SiftStatus sift_pg_f2store_cache_commit(bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_cache_commit())); }
SiftStatus sift_pg_f2store_agg_acc_combine(void *p_0, void *p_1, void *p_2, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_acc_combine(group_acc_op(&((const SiftAggSpec *) p_0)->agg[s_0]), sift_agg_nan_op(&((const SiftAggSpec *) p_0)->agg[s_0]), &((SiftAggGroup *) p_1)->set[0].plain[s_0], (const AggAcc *) p_2)); }
SiftStatus sift_pg_f2store_live(void **p_0, void **p_1, void **p_2, uint64 *u_0, int32 *s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = (void *) ((const SiftF2Batch *) (*p_0))->live; void * result_p1 = (*s_0) >= 0 ? (void *) ((const SiftF2Batch *) (*p_0))->views[(*s_0)].i : NULL; void * result_p2 = (*s_0) >= 0 ? (void *) ((const SiftF2Batch *) (*p_0))->views[(*s_0)].isnull : NULL; uint64 result_u0 = ((const SiftF2Batch *) (*p_0))->part ? ((const SiftF2Batch *) (*p_0))->part->part_gen : 0; int32 result_s0 = ((const SiftF2Batch *) (*p_0))->n; bool result_b0 = ((const SiftF2Batch *) (*p_0))->part != NULL; (*b_0) = result_b0; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*s_0) = result_s0; (*u_0) = result_u0; (void) 0; }))); }
SiftStatus sift_pg_f2store_col_meta_read_tail_inline(void *p_0, void **p_1, void *p_2, uint64 u_0, uint64 *u_1, uint64 *u_2, uint64 *u_3, uint64 *u_4, uint64 *u_5, uint64 *u_6, uint32 *w_0, uint32 *w_1, uint32 *w_2, int32 *s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const SiftColMetaPageData m = sift_col_meta_read_tail_inline((Relation) p_0, (SiftPartitionEntry **) p_1, s_1, (char *) p_2, (Size) u_0, (Size *) u_1);
		(*u_2) = m.common.compat_flags, (*u_3) = m.manifest_version, (*u_4) = m.total_rows, (*u_5) = m.total_dead, (*u_6) = m.total_bytes, (*w_0) = m.common.format_minor, (*w_1) = m.nscopes, (*w_2) = m.npartitions;
	);
}
SiftStatus sift_pg_f2store_col_meta_read_tail(void *p_0, void *p_2, uint64 u_0, uint64 *u_1, uint64 *u_2, uint64 *u_3, uint64 *u_4, uint64 *u_5, uint64 *u_6, uint32 *w_0, uint32 *w_1, uint32 *w_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const SiftColMetaPageData m = sift_col_meta_read_tail((Relation) p_0, (char *) p_2, (Size) u_0, (Size *) u_1);
		(*u_2) = m.common.compat_flags, (*u_3) = m.manifest_version, (*u_4) = m.total_rows, (*u_5) = m.total_dead, (*u_6) = m.total_bytes, (*w_0) = m.common.format_minor, (*w_1) = m.nscopes, (*w_2) = m.npartitions;
	);
}
SiftStatus sift_pg_f2store_col_meta_read_inline(void *p_0, void **p_1, uint64 *u_2, uint64 *u_3, uint64 *u_4, uint64 *u_5, uint64 *u_6, uint32 *w_0, uint32 *w_1, uint32 *w_2, int32 *s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const SiftColMetaPageData m = sift_col_meta_read_inline((Relation) p_0, (SiftPartitionEntry **) p_1, s_1);
		(*u_2) = m.common.compat_flags, (*u_3) = m.manifest_version, (*u_4) = m.total_rows, (*u_5) = m.total_dead, (*u_6) = m.total_bytes, (*w_0) = m.common.format_minor, (*w_1) = m.nscopes, (*w_2) = m.npartitions;
	);
}
SiftStatus sift_pg_f2store_partitions(void **p_0, void **p_1, uint64 *u_0, uint64 *u_1, uint64 *u_2, uint64 *u_3, int32 *s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = (void *) ((const SiftPlanSnapshot *) (*p_0))->partitions; void * result_p1 = (void *) ((const SiftPlanSnapshot *) (*p_0))->partlists; uint64 result_u0 = ((const SiftPlanSnapshot *) (*p_0))->manifest_version; uint64 result_u1 = ((const SiftPlanSnapshot *) (*p_0))->total_rows; uint64 result_u2 = ((const SiftPlanSnapshot *) (*p_0))->total_dead; uint64 result_u3 = ((const SiftPlanSnapshot *) (*p_0))->total_bytes; int32 result_s0 = ((const SiftPlanSnapshot *) (*p_0))->npartitions; bool result_b0 = ((const SiftPlanSnapshot *) (*p_0))->slabs_in_memory; (*b_0) = result_b0; (*p_0) = result_p0; (*p_1) = result_p1; (*s_0) = result_s0; (*u_0) = result_u0; (*u_1) = result_u1; (*u_2) = result_u2; (*u_3) = result_u3; (void) 0; }))); }
SiftStatus sift_pg_f2store_f2_card_view_alloc(void **p_0, void *p_1, uint32 w_1, uint32 w_2, uint32 w_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_f2_card_view_alloc(w_1, w_2, w_3, (MemoryContext) p_1, RelationGetRelid((Relation) (*p_0))))); }
SiftStatus sift_pg_f2store_view(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, uint64 *u_0, uint64 *u_1, uint64 *u_2, uint64 *u_3, uint32 *w_0, uint32 *w_1, uint32 *w_2, uint32 *w_3, uint32 *w_4, uint32 *w_5, int32 *s_0, int32 *s_1, int32 *s_2, bool *b_0, bool *b_1, bool *b_2, bool *b_3, bool *b_4, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		F2CardView *fv = (F2CardView *) (*p_0);
		SiftCardStatsView *v = &fv->view;
		(*b_0) ? (void) (({ void * result_p0 = v; void * result_p1 = (void *) v->cols; void * result_p2 = (void *) v->parts; void * result_p3 = (void *) v->sample; void * result_p4 = fv->joints; void * result_p5 = fv->col_loaded; void * result_p6 = (void *) fv->col_zones; void * result_p7 = &fv->shm_key; uint64 result_u0 = v->total_live_rows; uint64 result_u1 = v->total_granules; uint64 result_u2 = v->total_bytes; uint64 result_u3 = fv->represented_rows; uint32 result_w0 = v->ncols; uint32 result_w1 = v->nparts; uint32 result_w2 = v->nfiles; uint32 result_w3 = v->n_sample; uint32 result_w4 = fv->nchosen; uint32 result_w5 = fv->granules; int32 result_s0 = (int32) fv->stride; int32 result_s1 = (int32) v->n_joints; bool result_b0 = fv->all_parts; (*b_0) = result_b0; (*b_1) = 0; (*b_2) = 0; (*b_3) = 0; (*b_4) = 0; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*p_6) = result_p6; (*p_7) = result_p7; (*s_0) = result_s0; (*s_1) = result_s1; (*s_2) = 0; (*u_0) = result_u0; (*u_1) = result_u1; (*u_2) = result_u2; (*u_3) = result_u3; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (*w_3) = result_w3; (*w_4) = result_w4; (*w_5) = result_w5; (void) 0; })) :
			(fv->is_table = (*b_1), fv->all_parts = (*b_2), fv->needs_chosen = (*w_4) > 0, fv->has_shm_key = (*b_3), fv->shm_key = (*b_3) ? *(const CardShmKey *) (*p_1) : fv->shm_key, fv->nchosen = (*w_4), fv->granules = (*w_5), fv->stride = (uint32) (*s_0), fv->live = v->total_live_rows = (*u_0), fv->represented_rows = (*u_3), v->total_granules = (*u_1), v->total_bytes = (*u_2), v->ncols = (*w_1), v->nparts = (*w_2), v->nfiles = (*w_3), v->n_sample = (uint32) (*s_2), v->has_l0 = (*b_4), v->n_joints = (uint32) (*s_1), (void) (v->joints = v->n_joints > 0 ? fv->joints : v->joints));
	);
}
SiftStatus sift_pg_f2store_f24_ext_write_allowed(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f24_ext_write_allowed() && !RecoveryInProgress() && !sift_am_is_derived(sift_derived_kind(((Relation) p_0)->rd_rel->relam)))); }
SiftStatus sift_pg_f2store_struct_read_begin(void **p_0, void *p_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Relation	rel = (Relation) (*p_0);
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
		have ? (void) (*lp = (SiftPlanSnapshot) {.locator = rel->rd_locator, .manifest_version = m.manifest_version, .total_rows = m.total_rows, .total_dead = m.total_dead, .total_bytes = m.total_bytes, .npartitions = 1, .partitions = ents, .partlists = pl, .cx = (MemoryContext) p_1}) : (void) 0;
		(*p_0) = have ? lp : NULL;
	);
}
SiftStatus sift_pg_f2store_f2_card_build_full(void **p_0, void *p_1, void *p_2, uint32 *w_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_f2_card_build_full((Relation) (*p_0), b_0, (const SiftPlanSnapshot *) p_1, (MemoryContext) p_2, w_0))); }
SiftStatus sift_pg_f2store_manifest_publish_lock(void *p_0, void *p_1, uint64 u_0, uint64 u_1, uint64 u_2, uint64 u_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Relation	rel = (Relation) p_0;
		SiftManifestPublish pub = sift_manifest_publish_lock(rel, LW_EXCLUSIVE);
		volatile Buffer buf = InvalidBuffer;
		SiftXlog   *xbuf = palloc0(sizeof(*xbuf));
		uint32		holdoff = InterruptHoldoffCount;
		PG_TRY();
		{
			buf = sift_col_meta_lock(rel, SIFT_BUF_LOCK_EXCLUSIVE);
			const SiftColMetaPageData *cur = SIFT_COL_META(BufferGetPage(buf));
			if (cur->manifest_version == u_0 && cur->common.format_minor >= SIFT_F2_FMT_2_4 && sift_col_meta_base_size(cur) + (Size) u_1 <= SIFT_PAGE_PAYLOAD)
			{
				*xbuf = sift_xlog_start(rel);
				sift_col_meta_tail_apply(sift_xlog_register(xbuf, buf, 0), SIFT_F25_COL_SYNOPSIS, SIFT_META_TAIL_SYNOPSIS_MASK, (uint8 *) p_1, (Size) u_1, (Size) u_2, (Size) u_3), buf = InvalidBuffer, sift_xlog_done(xbuf), sift_meta_memo_inval(rel);
			}
			else
				UnlockReleaseBuffer(buf), buf = InvalidBuffer;
		}
		PG_CATCH();
		{
			sift_xlog_catch_release(xbuf, holdoff, buf), pub.lock ? sift_manifest_publish_unlock(pub) : (void) 0;
			pfree(xbuf);
			PG_RE_THROW();
		}
		PG_END_TRY();
		pfree(xbuf);
		pub.lock ? sift_manifest_publish_unlock(pub) : (void) 0;
	);
}
SiftStatus sift_pg_f2store_dsm_attach(void **p_0, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(leaf_b_card_shm_bytes = (Size) u_0, (*b_0) = false, (void) ((*p_0) = (RecoveryInProgress() || RelationUsesLocalBuffers((Relation) (*p_0))) ? NULL : sift_dsm_attach("pg_sift_f2_card_2", leaf_b_card_shm_bytes, leaf_b_card_shm_init, b_0, "the Format 2.0 planner card summaries", "sift.shared_cache_kb", false))); }
SiftStatus sift_pg_f2store_plan_part_anchor(void **p_0, uint64 *u_0, uint32 *w_0, uint32 *w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		uint32		tp = 0;
		uint64		fg = 0;
		BlockNumber fb = InvalidBlockNumber;
		for (int i = 0; i < ((const SiftPlanSnapshot *) (*p_0))->npartitions; i++)
			sift_plan_part_anchor(&((const SiftPlanSnapshot *) (*p_0))->partlists[i], &fg, &fb, &tp);
		({ uint64 result_u0 = fg; uint32 result_w0 = fb; uint32 result_w1 = tp; (*p_0) = 0; (*u_0) = result_u0; (*w_0) = result_w0; (*w_1) = result_w1; (void) 0; });
	);
}
SiftStatus sift_pg_f2store_agg_card_leaf(void **p_0, void **p_1, void **p_2, uint32 *w_0, uint32 *w_1, int32 *s_0, int32 *s_1, int32 *s_2, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) ? (void) (({ uint32 result_w0 = ((const CardRel *) (*p_0))->schema_hash; int32 result_s0 = ((const CardRel *) (*p_0))->ncols; bool result_b0 = ((const CardRel *) (*p_0))->timed; (*b_0) = result_b0; (*b_1) = 0; (*p_0) = 0; (*p_1) = 0; (*p_2) = 0; (*s_0) = result_s0; (*s_1) = 0; (*s_2) = 0; (*w_0) = result_w0; (*w_1) = 0; (void) 0; })) : (*b_1) ? (void) ((*s_1) = -1, (*p_0) = (void *) ((const IndexOptInfo *) (*p_1))->indexkeys, (*s_2) = ((const IndexOptInfo *) (*p_1))->ncolumns) : ((*s_0) = sift_agg_card_leaf((const IndexOptInfo *) (*p_1), (*s_0)), (void) ((*p_0) = (*p_2) ? (void *) sift_card_col((const SiftCardStatsView *) (*p_2), (*w_1)) : NULL))); }
SiftStatus sift_pg_f2store_plan_cache_get(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_plan_cache_get((Relation) (*p_0), (MemoryContext) p_1))); }
SiftStatus sift_pg_f2store_f2_slab_view(void **p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_slab_view((Relation) (*p_0), (SiftF2Store *) p_1, (const SiftPlanSnapshot *) p_2, (MemoryContext) p_3))); }
SiftStatus sift_pg_f2store_part_section(void **p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_part_section((const SiftPart *) (*p_0), (uint16) w_1))); }
SiftStatus sift_pg_f2store_part_read_section_bytes(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_part_read_section_bytes((Relation) p_0, (const SiftPart *) p_1, (const SiftSecDirEntry *) p_2, u_0, u_1, p_3)); }
SiftStatus sift_pg_f2store_part_read_section(void **p_0, void *p_1, void *p_2, uint64 *u_0, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		MemoryContext old = p_2 ? MemoryContextSwitchTo((MemoryContext) p_2) : CurrentMemoryContext;
		(*p_0) = sift_part_read_section((Relation) (*p_0), (const SiftPart *) p_1, (uint16) w_1, u_0), p_2 ? (void) MemoryContextSwitchTo(old) : (void) 0;
	);
}
SiftStatus sift_pg_f2store_part_granule_dir(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_part_granule_dir((Relation) (*p_0), (const SiftPart *) p_1))); }
SiftStatus sift_pg_f2store_part_open_desc(void **p_0, void *p_1, uint32 w_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_part_open_desc((Relation) (*p_0), (const SiftPartDesc *) p_1, b_0 ? sift_derived_part_id((Relation) (*p_0)) : w_1))); }
SiftStatus sift_pg_f2store_part_dict_load(void **p_0, void *p_1, uint32 w_1, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_part_dict_load((Relation) (*p_0), (const SiftPart *) p_1, s_0, (SiftDictKind) w_1))); }
SiftStatus sift_pg_f2store_f2_pin_zones(void **p_0, void *p_1, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_pin_zones((Relation) (*p_0), (SiftF2PartPin *) p_1, s_0))); }
SiftStatus sift_pg_f2store_f2_pin_range_zone(void **p_0, void **p_1, int64 *i_0, int64 *i_1, int64 *i_2, int64 *i_3, uint32 *w_0, uint32 *w_1, uint32 *w_2, int32 *s_0, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const SiftRangeZone *rz = sift_f2_pin_range_zone((Relation) (*p_0), (SiftF2PartPin *) (*p_1), (*w_1), (*s_0), (Oid) (*w_2));
		rz ? ({ int64 result_i0 = rz->min[0]; int64 result_i1 = rz->min[1]; int64 result_i2 = rz->max[0]; int64 result_i3 = rz->max[1]; uint32 result_w0 = rz->nvalues; bool result_b0 = true; (*b_0) = result_b0; (*i_0) = result_i0; (*i_1) = result_i1; (*i_2) = result_i2; (*i_3) = result_i3; (*p_0) = 0; (*p_1) = 0; (*s_0) = 0; (*w_0) = result_w0; (*w_1) = 0; (*w_2) = 0; (void) 0; }) : ({ (*b_0) = 0; (*i_0) = 0; (*i_1) = 0; (*i_2) = 0; (*i_3) = 0; (*p_0) = 0; (*p_1) = 0; (*s_0) = 0; (*w_0) = 0; (*w_1) = 0; (*w_2) = 0; (void) 0; });
	);
}
SiftStatus sift_pg_f2store_f2_pin_hold(void **p_0, void **p_1, void **p_2, void **p_3, uint32 *w_1, int32 *s_0, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_scan_pin((Relation) (*p_0), (const SiftPartDesc *) (*p_1), (*w_1)));
		int			nexc = 0;
		({ void * result_p0 = pin; void * result_p1 = (void *) pin->part; void * result_p2 = (void *) pin->gdir; void * result_p3 = (void *) ((*b_0) ? sift_f2_pin_exc((Relation) (*p_0), pin, &nexc) : NULL); int32 result_s0 = nexc; bool result_b0 = pin->col_map != NULL; (*b_0) = result_b0; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*s_0) = result_s0; (*w_1) = 0; (void) 0; });
	);
}
SiftStatus sift_pg_f2store_f2_pin_unhold(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_pin_unhold((SiftF2PartPin *) p_0)); }
SiftStatus sift_pg_f2store_f2_exc_has(void *p_0, uint32 w_1, int32 s_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2_exc_has((const SiftVariantExcSummary *) p_0, s_0, w_1, s_1))); }
SiftStatus sift_pg_f2store_l0_slab_rows(void *p_0, uint64 *u_0, uint32 w_1, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = sift_l0_slab_rows((Relation) p_0, (int32) s_0, (BlockNumber) w_1))); }
SiftStatus sift_pg_f2store_lazy_granule_open_desc(void **p_0, void **p_1, void **p_2, uint32 *w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftLazyGranule lg;
		sift_lazy_granule_open_desc((Relation) (*p_0), (const SiftPart *) (*p_1), (*w_1), (const SiftGranuleDesc *) (*p_2), &lg), ({ void * result_p0 = lg.rec; void * result_p1 = (void *) sift_granule_open_part((Relation) (*p_0), (const SiftPart *) (*p_1), lg.rec, lg.gd.data_len, &lg.gd).hdr; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = 0; (*w_1) = 0; (void) 0; });
	);
}
SiftStatus sift_pg_f2store_lazy_granule_load(void *p_0, void *p_1, void *p_2, uint64 *u_0, int32 *s_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = sift_lazy_granule_load((Relation) p_0, (SiftLazyGranule *) p_1, p_2 ? (const int *) p_2 : s_0, s_1))); }
SiftStatus sift_pg_f2store_granule_tids(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, uint32 w_1, int32 s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_granule_tids((const SiftGranuleView *) p_0, (uint64 *) p_1), sift_cdi_map_remap_tids((const SiftColDeltaPartMap *) p_2, w_1, (uint64 *) p_1, s_0), (void) ((*b_0) = p_3 && sift_dv_mask64((const SiftDvGran *) p_3, (Snapshot) p_4, (uint64 *) p_5) > 0)); }
SiftStatus sift_pg_f2store_granule_strs(void *p_0, void *p_1, void *p_2, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_granule_strs((const SiftGranuleView *) p_0, s_0, (SiftStrCell *) p_1), sift_granule_tags((const SiftGranuleView *) p_0, s_0, (uint8 *) p_2)); }
SiftStatus sift_pg_f2store_pdel_idx_has(void *p_0, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_pdel_idx_has((const SiftPendDelIndex *) p_0, u_0))); }
SiftStatus sift_pg_f2store_f2_decode_keyp(void **p_0, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_decode_keyp((const SiftGranuleView *) (*p_0), s_1, s_2))); }
SiftStatus sift_pg_f2store_f2_decode_view(void *p_0, void *p_1, void *p_2, void **p_3, int32 s_1, int32 s_2, int32 s_3, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(ColView *) (*p_3) = sift_f2_decode_view((const SiftColDef *) p_0, (const SiftGranuleView *) p_1, s_1, s_2, b_0, (const uint16 *) p_2, s_3))); }
SiftStatus sift_pg_f2store_f2_decode_payloads(void *p_0, void *p_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_decode_payloads((const SiftGranuleView *) p_0, s_1, (ColView *) p_1)); }
SiftStatus sift_pg_f2store_col_delta_patches_of(void *p_0, void *p_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_col_delta_patches_of((SiftColDeltaPatchIter *) p_0, (const SiftColDeltaGranMap *) p_1, (int16) s_1)); }
SiftStatus sift_pg_f2store_col_delta_patch_next(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_col_delta_patch_next((SiftColDeltaPatchIter *) (*p_0)))); }
SiftStatus sift_pg_f2store_par_part_entry(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const SiftPartitionEntry e = sift_par_part_entry((const SiftParPartRef *) p_1);
		const SiftPartTailView tv = sift_par_part_tail_view((const SiftParPartRef *) p_1);
		((SiftDeltaReader *) p_4)->snapshot = (Snapshot) p_5, sift_xid_cache_init((SiftXidCache *) p_3, (Snapshot) p_5), sift_f2_delta_ops.open((SiftDeltaReader *) p_4, &(SiftDeltaPart) {(Relation) p_0, &e, &tv, ((const SiftParPartRef *) p_1)->manifest_ver, (const SiftPart *) p_2, (SiftXidCache *) p_3, NULL});
	);
}
SiftStatus sift_pg_f2store_next(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_delta_ops.next((SiftDeltaReader *) (*p_0)))); }
SiftStatus sift_pg_f2store_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_delta_ops.close((SiftDeltaReader *) p_0)); }
SiftStatus sift_pg_f2store_f2_view_part_open(void **p_0, void *p_1, void *p_2, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_view_part_open((Relation) (*p_0), (const SiftF2Store *) p_1, (const SiftPartDesc *) p_2, s_0))); }
SiftStatus sift_pg_f2store_derived_link_gen(void **p_1, uint64 *u_0, uint64 *u_1, uint64 *u_2, uint32 *w_0, uint32 *w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(({ uint64 result_u0 = sizeof(SiftDerivedLinkHeader); uint64 result_u1 = sizeof(SiftPreaggFamilyMeta); uint64 result_u2 = ((const SiftColMetaPageData *) (*p_1))->derived_link_gen; uint32 result_w0 = ((const SiftColMetaPageData *) (*p_1))->derived_link_blk; uint32 result_w1 = ((const SiftColMetaPageData *) (*p_1))->nderived_links; (*p_1) = 0; (*u_0) = result_u0; (*u_1) = result_u1; (*u_2) = result_u2; (*w_0) = result_w0; (*w_1) = result_w1; (void) 0; })); }
SiftStatus sift_pg_f2store_hdr(void *p_0, void *p_1, uint64 *u_0, uint32 *w_0, uint32 *w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(memcpy(p_1, &((const SiftPreaggCostSynopsis *) p_0)->hdr.link_hdr, sizeof(SiftDerivedLinkHeader)), (*w_0) = ((const SiftPreaggCostSynopsis *) p_0)->hdr.flags, (*w_1) = ((const SiftPreaggCostSynopsis *) p_0)->hdr.ncubes, (void) ((*u_0) = ((const SiftPreaggCostSynopsis *) p_0)->hdr.sample_part_bytes)); }
SiftStatus sift_pg_f2store_cube(void *p_0, uint64 *u_0, uint64 *u_1, uint32 *w_0, uint32 w_1, uint32 *w_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = ((const SiftPreaggCostSynopsis *) p_0)->cube[w_1].cube_bytes, (*u_1) = ((const SiftPreaggCostSynopsis *) p_0)->cube[w_1].cube_cells, (*w_0) = ((const SiftPreaggCostSynopsis *) p_0)->cube[w_1].soa_blocks, (void) ((*w_2) = ((const SiftPreaggCostSynopsis *) p_0)->cube[w_1].lead_keys)); }
SiftStatus sift_pg_f2store_preagg_cost_synopsis_to_family_meta(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_cost_synopsis_to_family_meta((const SiftPreaggCostSynopsis *) p_0, (SiftPreaggFamilyMeta *) p_1)); }
SiftStatus sift_pg_f2store_derived_ledger_read(void *p_0, void *p_1, void *p_2, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_ledger_read((Relation) p_0, (const SiftColMetaPageData *) p_1, (SiftDerivedLedger *) p_2, b_0)); }
SiftStatus sift_pg_f2store_derived_meta_has_dir(void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_derived_meta_has_dir((const SiftColMetaPageData *) p_1))); }
SiftStatus sift_pg_f2store_derived_dir_read(void *p_0, void *p_1, void *p_2, void *p_3, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_dir_read((Relation) p_0, (const SiftColMetaPageData *) p_1, (SiftDerivedLedger *) p_2, b_0, (SiftDerivedRecord *) p_3)); }
SiftStatus sift_pg_f2store_derived_record(void **p_0, void *p_2, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_derived_record((const SiftDerivedLedger *) p_2, u_0))); }
SiftStatus sift_pg_f2store_derived_get(void **p_0, void *p_2, void *p_3, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_derived_get((const SiftDerivedLedger *) p_2, s_1, (SiftDerivedRecord *) p_3))); }
SiftStatus sift_pg_f2store_derived_cursor_find(void **p_0, void *p_1, void *p_2, uint64 u_0, uint32 w_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_derived_cursor_find(sift_derived_cursor_open((Relation) (*p_0), (const SiftColMetaPageData *) p_1, (SiftDerivedLedger *) p_2), (const SiftDerivedLedger *) p_2, u_0, w_1, b_0))); }
SiftStatus sift_pg_f2store_horizon_read_guard(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_horizon_read_guard((Relation) p_0))); }
SiftStatus sift_pg_f2store_horizon_read_unguard(void *p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_horizon_read_unguard((Relation) p_0, b_0)); }
SiftStatus sift_pg_f2store_preagg_summary_open(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_summary_open((Relation) (*p_0), (const SiftPart *) p_1))); }
SiftStatus sift_pg_f2store_preagg_part_cube_stats(void *p_0, void **p_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftPreaggCubeStats *) (*p_1) = sift_preagg_part_cube_stats((const SiftPreaggPart *) p_0, s_1))); }
SiftStatus sift_pg_f2store_preagg_sample_soa_cube(void **p_0, void **p_1, uint32 *w_0, uint32 *w_1, int32 *s_1, double *f_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		const SiftPreaggSoaSample sm = sift_preagg_sample_soa_cube((Relation) (*p_0), (const SiftPreaggPart *) (*p_1), (*s_1), (*f_0));

		({ uint32 result_w0 = sm.blocks; uint32 result_w1 = sm.lead_keys; double result_f0 = sm.cells; (*f_0) = result_f0; (*p_0) = 0; (*p_1) = 0; (*s_1) = 0; (*w_0) = result_w0; (*w_1) = result_w1; (void) 0; });
	);
}
SiftStatus sift_pg_f2store_preagg_family_meta_read(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_family_meta_read((Relation) p_0, (const SiftPart *) p_1, (SiftPreaggFamilyMeta *) p_2))); }
SiftStatus sift_pg_f2store_preagg_family_meta_scale(void *p_0, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_family_meta_scale((SiftPreaggFamilyMeta *) p_0, f_0)); }
SiftStatus sift_pg_f2store_preagg_family_meta_accum(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_family_meta_accum((SiftPreaggFamilyMeta *) p_0, (const SiftPreaggFamilyMeta *) p_1)); }
SiftStatus sift_pg_f2store_derived_part_share(void *p_0, double *f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*f_0) = sift_derived_part_share((const SiftDerivedRecord *) p_0))); }
SiftStatus sift_pg_f2store_preagg_gran_dist_read(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_gran_dist_read(((const SiftPreaggGran *) (*p_0))->rel, (const SiftPreaggGran *) (*p_0), (const SiftPreaggDistRef *) p_1))); }
SiftStatus sift_pg_f2store_preagg_gran_dist_batch_read(void *p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_gran_dist_batch_read(((const SiftPreaggGran *) p_0)->rel, (const SiftPreaggGran *) p_0, (const SiftPreaggDistRef **) p_1, s_1, (const uint8 **) p_2)); }
SiftStatus sift_pg_f2store_preagg_dist_values(void *p_0, void *p_1, void *p_2, uint32 *w_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = sift_preagg_dist_values((const SiftPreaggDistRef *) p_0, (const uint8 *) p_1, (int64 *) p_2, w_1))); }
SiftStatus sift_pg_f2store_preagg_sketch_merge(void *p_0, void *p_1, void *p_2, void **p_3, int32 s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftPreaggSketch st = {0};
		const SiftPreaggSketchRef *rf = (const SiftPreaggSketchRef *) p_2;
		(*b_0) = sift_preagg_sketch_merge(&st, &((const PartBind *) p_0)->pp->sketches[((const PartBind *) p_0)->cube][s_1], sift_preagg_dist_span_read(((const SiftPreaggGran *) p_1)->rel, ((const SiftPreaggGran *) p_1)->pp, rf->off, rf->len), rf->len, CurrentMemoryContext);
		(*b_0) ? (void) (*(AggAcc *) (*p_3) = (AggAcc) {.n = AGGGEN_INIT, .v0 = PointerGetDatum(st.hll)}) : (void) 0;
	);
}
SiftStatus sift_pg_f2store_preagg_cond_lookup(void *p_0, void **p_1, void **p_2, uint64 *u_0, uint32 w_1, uint32 w_2, uint32 w_3, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((*p_2) = (void *) sift_preagg_cond_lookup(((const PartBind *) p_0)->cond, (uint16) ((const PartBind *) p_0)->cube, w_1, w_2, (uint16) w_3)) != NULL, (*b_0) ? ((*u_0) = ((const SiftPreaggCondEntry *) (*p_2))->row_count, *(SiftPreaggMeasure *) (*p_1) = ((const SiftPreaggCondEntry *) (*p_2))->meas) : (SiftPreaggMeasure) {0})); }
SiftStatus sift_pg_f2store_preagg_cond_parse_expr(void *p_0, void *p_1, void *p_2, void **p_3, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftPreaggCondPred pr;
		int			si = sift_preagg_cond_parse_expr((const List *) list_nth(((const SiftAggPreagg *) p_0)->spec->filter, s_1 - 1), ((const SiftF2GranOffer *) p_1)->schema, ((const SiftAggPreagg *) p_0)->first, ((const SiftF2GranOffer *) p_1)->phys, &pr) ? sift_preagg_cond_find_stream(((const PartBind *) p_2)->cond_streams, ((const PartBind *) p_2)->ncond_streams, &pr, s_2, (*b_0)) : -1;
		(*b_0) = si >= 0, si >= 0 ? (void) (*(AggBind *) (*p_3) = (AggBind) {.src = ASRC_COND_STREAM, .idx = si, .leaf = s_2}) : (void) 0;
	);
}
SiftStatus sift_pg_f2store_agg_correction_view(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, uint32 w_1, int32 s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftGranuleView gv = sift_agg_correction_view((const SiftF2GranOffer *) p_1, (const bool *) p_3);
		(*b_0) = sift_preagg_v2_repatch((const SiftPreaggCubeDesc *) p_0, (SiftPreaggGran *) p_2, &gv, s_1, (const uint16 *) p_4, (const int64 *) p_5, (const bool *) p_6, (uint16) w_1);
	);
}
SiftStatus sift_pg_f2store_group_acc_of_f64_sum(void **p_0, int64 i_0, double f_0, double f_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(AggAcc *) (*p_0) = group_acc_of_f64_sum(f_0, f_1, i_0))); }
SiftStatus sift_pg_f2store_preagg_span_unref(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_span_unref((SiftPreaggSpan *) p_0)); }
SiftStatus sift_pg_f2store_preagg_span_ref(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_span_ref((SiftPreaggSpan *) p_0)); }
SiftStatus sift_pg_f2store_preagg_note_elem_hit(void *p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_note_elem_hit((SiftPreaggStored *) p_0, (const SiftF2GranOffer *) p_1, s_1, (SiftAggScanStats *) p_2)); }
SiftStatus sift_pg_f2store_preagg_cell_counts_get(void *p_0, void *p_1, uint32 w_1, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_cell_counts_get((const SiftPreaggCellCounts *) p_0, s_1, w_1, (SiftPreaggGranCount *) p_1))); }
SiftStatus sift_pg_f2store_preagg_record_covers_offer(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_record_covers_offer((const SiftPreaggStored *) p_0, (const SiftDerivedRecord *) p_1, (const SiftF2GranOffer *) p_2))); }
SiftStatus sift_pg_f2store_preagg_gran_wire_len(void *p_0, void *p_1, uint64 *u_0, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = sift_preagg_gran_wire_len((Relation) p_0, (const SiftPreaggPart *) p_1, s_1, w_1))); }
SiftStatus sift_pg_f2store_preagg_gran_live_dirty(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_gran_live_dirty((SiftPreaggStored *) p_0, (const SiftDerivedRecord *) p_1, (const SiftF2GranOffer *) p_2, u_0, (const Bitmapset *) p_3))); }
SiftStatus sift_pg_f2store_preagg_cell_counts_read(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_cell_counts_read((Relation) (*p_0), (const SiftPart *) p_1))); }
SiftStatus sift_pg_f2store_preagg_stored_implied_preds(void **p_0, void *p_1, void *p_2, void *p_3, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_stored_implied_preds((const SiftPreaggStored *) (*p_0), (Relation) p_1, (const SiftColSchema *) p_2, (const SiftColPred *) p_3, s_1))); }
SiftStatus sift_pg_f2store_preagg_stored_sort(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_stored_sort((List *) p_0, (Oid) w_1, (Relation) p_1, (Relation) p_2, (const SiftPreaggCovReq *) p_3)); }
SiftStatus sift_pg_f2store_preagg_dead_baked(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_dead_baked((const SiftPreaggStored *) p_0, (const SiftDerivedRecord *) p_1, (const SiftF2GranOffer *) p_2))); }
SiftStatus sift_pg_f2store_preagg_gran_read_view(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_gran_read_view((Relation) p_0, (const SiftPreaggPart *) p_1, s_1, w_1, (SiftPreaggGran *) p_2)); }
SiftStatus sift_pg_f2store_preagg_gran_read_projected(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_gran_read_projected((Relation) p_0, (const SiftPreaggPart *) p_1, s_1, w_1, (const SiftPreaggReadSpec *) p_2, (SiftPreaggGran *) p_3)); }
SiftStatus sift_pg_f2store_preagg_gran_exceeds_budget(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_gran_exceeds_budget((Relation) p_0, (const SiftPreaggPart *) p_1, s_1, w_1, (const SiftPreaggReadSpec *) p_2))); }
SiftStatus sift_pg_f2store_preagg_cube_skipped_grans(void *p_0, void *p_1, uint32 *w_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = sift_preagg_cube_skipped_grans((Relation) p_0, (const SiftPreaggPart *) p_1, s_1))); }
SiftStatus sift_pg_f2store_preagg_stored_open(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_stored_open((SiftPreaggStored *) p_0, (Relation) p_1, (Relation) p_2, (Oid) w_1, (List *) p_3, s_1))); }
SiftStatus sift_pg_f2store_preagg_record_open(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_record_open((const SiftPreaggStored *) (*p_0), (Relation) p_1, (const SiftPart *) p_2, (const SiftDerivedRecord *) p_3, (const SiftF2GranOffer *) p_4))); }
SiftStatus sift_pg_f2store_preagg_stored_elem_record(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_stored_elem_record((SiftPreaggStored *) (*p_0), (const SiftF2GranOffer *) p_1))); }
SiftStatus sift_pg_f2store_preagg_cover_parts(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_7, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_cover_parts((Relation) (*p_0), (Relation) p_1, (Snapshot) p_2, (const struct SiftScopeRouter *) p_3, (List *) p_4, (const uint64 **) p_5, (int *) p_6, sift_agg_map_preagg_try_granule, p_7))); }
SiftStatus sift_pg_f2store_preagg_stored_candidates(void **p_0, void *p_1, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_stored_candidates((Relation) (*p_0), (Oid) w_1, (List *) p_1))); }
SiftStatus sift_pg_f2store_preagg_veto_reason(void **p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_veto_reason((List *) (*p_0), (Oid) w_1))); }
SiftStatus sift_pg_f2store_preagg_plan_is_month_only(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_plan_is_month_only((const SiftPreaggIndexSpec *) p_0))); }
SiftStatus sift_pg_f2store_preagg_inputs_att_bloom(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = sift_preagg_inputs_att_bloom((const Bitmapset *) p_0, (const SiftF2Store *) p_1))); }
SiftStatus sift_pg_f2store_agg_preagg_reads_for_aggs(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_7, void *p_8, uint64 u_0, int32 s_1, int32 s_2, bool *b_0, bool b_1, bool b_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftPreaggReads rd = sift_agg_preagg_reads_for_aggs((const SiftPreaggCubeDesc *) p_3, (const SiftAggCall *) p_5, s_1, (const int *) p_6, s_2, (*b_0), b_1, b_2);
		(*b_0) = sift_preagg_elem_live_subtract((SiftPreaggStored *) p_0, (const SiftDerivedRecord *) p_1, (const SiftF2GranOffer *) p_2, (const SiftPreaggCubeDesc *) p_3, (const SiftKeyDict *) p_4, &rd, u_0, (const Bitmapset *) p_7, (SiftPreaggGran *) p_8);
	);
}
SiftStatus sift_pg_f2store_derived_bound(void **p_0, void *p_1, void *p_2, uint32 *w_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftDerivedBase bd = sift_derived_bound((Relation) (*p_0), (Relation) p_1, (Relation) p_2);
		(*w_0) = (uint32) sift_preagg_index_granularity((Relation) p_1), (*p_0) = bd.rel ? (void *) sift_preagg_index_prepare((Relation) (*p_0), (Relation) p_1, &bd, false) : NULL;
	);
}
SiftStatus sift_pg_f2store_derived_plan_base_oid(void *p_0, uint32 *w_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = sift_derived_plan_base_oid((Relation) p_0, (Oid) w_1))); }
SiftStatus sift_pg_f2store_derived_list_gran_ok(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_derived_list_gran_ok((const SiftDerivedListPart *) p_0, (const SiftPreaggPredBind *) p_1, (const SiftF2GranOffer *) p_2))); }
SiftStatus sift_pg_f2store_derived_list_granule_current(void *p_0, void *p_1, void *p_2, void *p_3, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_derived_list_granule_current((SiftDerivedListBindCtx *) p_0, (SiftDerivedListPart *) p_1, (const SiftF2GranOffer *) p_2, (const SiftDerivedRecord *) p_3))); }
SiftStatus sift_pg_f2store_derived_list_bind_part(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_derived_list_bind_part((SiftDerivedListBindCtx *) (*p_0), (const SiftF2GranOffer *) p_1, (Relation) p_2, (const SiftPart *) p_3, (SiftPreaggStored *) p_4, (const SiftDerivedRecord *) p_5))); }
SiftStatus sift_pg_f2store_agg_preagg_rows_known(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_preagg_rows_known((SiftAggVet *) p_0, (AggVisMap *) p_1, (const SiftF2GranOffer *) p_2))); }
SiftStatus sift_pg_f2store_agg_preagg_vqual_absence(void *p_0, void *p_1, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = (uint32) sift_agg_preagg_vqual_absence((const SiftPreaggVqual *) p_0, (const SiftF2GranOffer *) p_1))); }
SiftStatus sift_pg_f2store_agg_preagg_map_vqual_bind(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_preagg_map_vqual_bind((SiftPreaggElemBind *) p_0, (const SiftAggSpec *) p_1, (const SiftF2GranOffer *) p_2, (const SiftStarDim *) p_3, s_1, s_2, (List *) p_4, (MemoryContext) p_5))); }
SiftStatus sift_pg_f2store_agg_preagg_map_injective(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_preagg_map_injective((const SiftAggSpec *) p_0, (SiftUnEmit *) p_1, (SiftAggElemEval *) p_2, (const SiftAggPipe *) p_3, (const SiftGranuleDict *) p_4, (MemoryContext) p_5, (uint64 *) p_6))); }
SiftStatus sift_pg_f2store_agg_derived_preagg_catalog_def(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_derived_preagg_catalog_def((Relation) (*p_0), (Relation) p_1, (Relation) p_2))); }
SiftStatus sift_pg_f2store_agg_spec_range_days(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, bool *b_0, double *f_0, double *f_1, double *f_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_spec_range_days((PlannerInfo *) p_0, (RelOptInfo *) p_1, (Relation) p_2, (Relation) p_3, (const SiftAggSpec *) p_4, f_0, f_1, f_2))); }
SiftStatus sift_pg_f2store_i64_sort_unique(void *p_0, uint64 *u_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = sift_i64_sort_unique((int64 *) p_0, w_1))); }
SiftStatus sift_pg_f2store_agg_group_merge_cells(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_group_merge_cells((SiftAggGroup *) p_0, NULL, (const AggAcc *) p_1, 1)); }
SiftStatus sift_pg_f2store_agg_group_update_cells(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_group_update_cells((SiftAggGroup *) p_0, (const SiftBatchSel *) p_1, (SiftVec *const *) p_2, (SiftVec *const *) p_3, (const AggAcc *) p_4)); }
SiftStatus sift_pg_f2store_agg_group_update_cells_prov(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_group_update_cells_prov((SiftAggGroup *) p_0, (const SiftBatchSel *) p_1, (SiftVec *const *) p_2, (SiftVec *const *) p_3, (const AggAcc *) p_4, u_0, (const uint8 *) p_5)); }
SiftStatus sift_pg_f2store_agg_group_merge_dist(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_group_merge_dist((SiftAggGroup *) p_0, s_1, (SiftVec *const *) p_1, (SiftVec *) p_2, (uint16) w_1)); }
SiftStatus sift_pg_f2store_agg_group_update_dist_cells_prov(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_group_update_dist_cells_prov((SiftAggGroup *) p_0, s_1, (const SiftBatchSel *) p_1, (SiftVec *const *) p_2, (SiftVec *const *) p_3, u_0)); }
SiftStatus sift_pg_f2store_agg_group_update_dist_batch(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_group_update_dist_batch((SiftAggGroup *) p_0, (const int *) p_1, s_1, (const SiftBatchSel *) p_2, (SiftVec *const *) p_3, (SiftVec *const *) p_4, b_0)); }
SiftStatus sift_pg_f2store_agg_preagg_merge_cells(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_merge_cells((SiftAggPreagg *) p_0, (const PartBind *) p_1, (const SiftPreaggGran *) p_2, (const int *) p_3, s_1, (const AggAcc *) p_4)); }
SiftStatus sift_pg_f2store_agg_preagg_cells_to(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_cells_to((SiftAggGroup *) p_0, NULL, (const PartBind *) p_1, (SiftVec *const *) p_2, (const AggAcc *) p_3, (uint16) w_1)); }
SiftStatus sift_pg_f2store_agg_clause_bind(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_clause_bind(CurrentMemoryContext, (const List *) p_0, (const SiftAggSpec *) p_1, (SiftClause *) p_2))); }
SiftStatus sift_pg_f2store_agg_elem_eval(void *p_0, void *p_1, void *p_2, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_elem_eval((SiftAggElemEval *) p_0, (const SiftVec *) p_1, 0, w_1, NULL, (uint64 *) p_2)); }
SiftStatus sift_pg_f2store_agg_elem_eval_open(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_elem_eval_open(CurrentMemoryContext, (List *) (*p_0)))); }
SiftStatus sift_pg_f2store_agg_elem_cells_ok_f2(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_elem_cells_ok_f2((const SiftAggSpec *) p_0, (const SiftAggElemEval *) p_1, (uint64 *) p_2, true, true))); }
SiftStatus sift_pg_f2store_agg_elem_eval_where_mask(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_elem_eval_where_mask((const SiftAggElemEval *) p_0, s_1, (bool (*) (const SiftPred *, const void *, uint8 *)) p_1, (const SiftPreaggCubeDesc *) p_2, (uint8 *) p_3))); }
SiftStatus sift_pg_f2store_agg_elem_eval_where_eq_str(void *p_0, void **p_1, uint32 *w_1, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_elem_eval_where_eq_str((const SiftAggElemEval *) p_0, s_1, (const char **) p_1, w_1))); }
SiftStatus sift_pg_f2store_un_emit_derive_pairs(void *p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_emit_derive_pairs((const SiftUnEmit *) p_0, w_1)); }
SiftStatus sift_pg_f2store_un_emit_pg_pairs(void *p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_emit_pg_pairs((const SiftUnEmit *) p_0, s_1)); }
SiftStatus sift_pg_f2store_un_emit_arith_pairs(void *p_0, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_un_emit_arith_pairs((const SiftUnEmit *) p_0, s_1, w_1)); }
SiftStatus sift_pg_f2store_agg_pgexpr_derive(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pgexpr_derive((SiftAggPgExpr *) p_0, (const SiftVec *const *) p_1, (const SiftBatchSel *) p_2, (SiftVxOut *) p_3)); }
SiftStatus sift_pg_f2store_agg_pgexpr_vars(void *p_0, void **p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_pgexpr_vars((const Expr *) p_0, SIFT_AGG_PGX_RELID, 0, (List **) p_1))); }
SiftStatus sift_pg_f2store_agg_pgexpr_of(void **p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_pgexpr_of(CurrentMemoryContext, (const SiftAggSpec *) (*p_0), (const SiftAggDerive *) p_1, (const SiftAggPgItem *) p_2, (const SiftAggPgIn *) p_3))); }
SiftStatus sift_pg_f2store_agg_month_invariant_derive(void *p_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_month_invariant_derive((const SiftAggSpec *) p_0, s_1))); }
SiftStatus sift_pg_f2store_agg_month_expr_jexpr(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_month_expr_jexpr((const SiftAggSpec *) p_0, s_1, s_2, true, (SiftMonthUnit *) p_1, (int *) p_2, (int *) p_3, (Interval *) p_4))); }
SiftStatus sift_pg_f2store_agg_month_expr_derive(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, int32 s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_month_expr_derive((const SiftAggSpec *) p_0, s_1, s_2, (SiftMonthUnit *) p_1, &(SiftAggCol) {0}, (int *) p_2, (Interval *) p_3))); }
SiftStatus sift_pg_f2store_star_push(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((const SiftStarDim *) p_0)->shape.null_safe == 0 && sift_star_push((const SiftStarDim *) p_0, 0).kind == SSP_EXACT && sift_star_push((const SiftStarDim *) p_0, 0).nkeys > (uint32) sift_limit(point_values, SIFT_POINT_MAX_VALUES))); }
SiftStatus sift_pg_f2store_agg_star_one_pass(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_star_one_pass((const SiftAggStarRun *) p_0))); }
SiftStatus sift_pg_f2store_star_cursor_init(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, uint32 w_1, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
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
	);
}
SiftStatus sift_pg_f2store_agg_scan_src_make(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		UnRun	   *u = (UnRun *) p_0;
		const SiftAggScanSrc fact = sift_agg_scan_src_make((const SiftAggSpec *) p_1, u->vet.heap, u->table ? NULL : u->host, sift_store_ops_require(RelationGetRelid(u->host), u->table));
		sift_agg_two_classify_mapping_dim((SiftTwoExtPlan *) p_2, w_1), ((SiftTwoExtPlan *) p_2)->dead_lookup.dim_states = sift_agg_star_dim_states(u->star), sift_two_bind_dead_lookup_plan(&u->x->dim[s_1], sift_agg_star_dim_ps(u->star, s_1), &fact, &((SiftTwoExtPlan *) p_2)->dead_lookup, CurrentMemoryContext);
	);
}
SiftStatus sift_pg_f2store_agg_star_dim_try(void **p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_star_dim_try((const SiftAggStarRun *) (*p_0), s_1))); }
SiftStatus sift_pg_f2store_agg_time_bound_of(void **p_0, int64 *i_0, int64 *i_1, int64 *i_2, int64 *i_3, uint64 *u_0, uint32 *w_0, int32 *s_0, bool *b_0, bool *b_1, bool *b_2, bool *b_3, bool *b_4, bool *b_5, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftTimeBound tb = {0};
		(*b_0) = sift_agg_time_bound_of((const Node *) (*p_0), SIFT_AGG_BQ_RELID, NULL, &tb);
		(*b_0) ? (void) (({ int64 result_i0 = tb.lo; int64 result_i1 = tb.hi; int64 result_i2 = tb.safe_lo; int64 result_i3 = tb.safe_hi; uint32 result_w0 = tb.vartype; int32 result_s0 = tb.attno; bool result_b0 = true; bool result_b1 = tb.exact; bool result_b2 = tb.empty; bool result_b3 = tb.has_lo; bool result_b4 = tb.has_hi; bool result_b5 = tb.may_raise; uint64 result_u0 = tb.safe_allow_inf ? 1 : 0; (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*b_3) = result_b3; (*b_4) = result_b4; (*b_5) = result_b5; (*i_0) = result_i0; (*i_1) = result_i1; (*i_2) = result_i2; (*i_3) = result_i3; (*p_0) = 0; (*s_0) = result_s0; (*u_0) = result_u0; (*w_0) = result_w0; (void) 0; })) : (void) 0;
	);
}
SiftStatus sift_pg_f2store_agg_preagg_scope_cell_mult(void *p_0, void *p_1, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = (uint64) sift_agg_preagg_scope_cell_mult(&((const PartBind *) p_0)->scope, (const SiftPreaggCubeDesc *) p_1, ((const PartBind *) p_0)->dict, (const SiftPreaggGroupHdr *) p_2))); }
SiftStatus sift_pg_f2store_agg_preagg_scope_scale_cell(void *p_0, void *p_1, void *p_2, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_preagg_scope_scale_cell(&((const PartBind *) p_0)->scope, ((const SiftAggPreagg *) p_1)->spec, (AggAcc *) p_2, w_1))); }
SiftStatus sift_pg_f2store_agg_linear_fits(void *p_0, void *p_1, void *p_2, uint64 *u_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((AggAcc *) p_2)->n = ((const SiftPreaggMeasure *) p_1)->count_nonnull, (*b_0) = ((const SiftPreaggMeasure *) p_1)->count_nonnull == 0 || (sift_agg_linear_fits(&((const PartBind *) p_0)->agg[s_1].lin, ((const SiftPreaggMeasure *) p_1)->u.i.min_i, ((const SiftPreaggMeasure *) p_1)->u.i.max_i) && sift_agg_linear_sum(&((const PartBind *) p_0)->agg[s_1].lin, (SiftI128) {(uint64) ((const SiftPreaggMeasure *) p_1)->u.i.sum_lo, ((const SiftPreaggMeasure *) p_1)->u.i.sum_hi}, (int64) ((const SiftPreaggMeasure *) p_1)->count_nonnull, (SiftI128 *) u_0) && (acc_set_i128((AggAcc *) p_2, *(SiftI128 *) u_0), true)))); }
SiftStatus sift_pg_f2store_agg_key_bin(void *p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(leaf_b_bin_key(sift_agg_key_bin(((SiftAggPreagg *) p_0)->spec, s_1), sift_preagg_trunc_stride(((const PartBind *) p_1)->pp->cube[((const PartBind *) p_1)->cube].dim_kind[((const PartBind *) p_1)->key_dim[s_1]]) != 0, ((SiftAggPreagg *) p_0)->spec->key[s_1].typid == DATEOID, (SiftVec *) p_2, ((SiftAggPreagg *) p_0)->bin_out[s_1])); }
SiftStatus sift_pg_f2store_f2_pull_begin(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		UnRun	   *u = (UnRun *) p_0;
		SiftF2PullSpec sp = u->ps;
		MapOnlyGranule only = {.part_gen = ((const SiftF2GranOffer *) p_1)->desc->part_gen, .g = ((const SiftF2GranOffer *) p_1)->g};
		SiftF2Pull *sub;
		const SiftF2ExtBatch *b;
		sp.pred = p_2 ? (const SiftColPred *) p_2 : sp.pred, sp.zones = NULL, sp.nzones = 0, sp.gran_sink = leaf_b_skip_other_gran, sp.gran_arg = &only, sp.gran_flush = NULL, sp.gran_bail = NULL, sp.skip_gens = NULL, sp.nskip_gens = 0, sp.skip_slabs = true, sub = sift_f2_pull_begin(u->host, ((const SiftF2GranOffer *) p_1)->snap, &sp);
		while ((b = sift_f2_pull_next(sub)) != NULL)
		{
			CHECK_FOR_INTERRUPTS();
			sift_f2_unnest_batch(u, b);
		}
		sift_f2_pull_end(sub);
	);
}
SiftStatus sift_pg_f2store_agg_preagg_meas_acc(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_meas_acc(&((const SiftAggSpec *) p_0)->agg[s_1], sift_pag_measure((const SiftPreaggCubeDesc *) p_1, (const SiftPreaggGroupHdr *) p_2, s_2), (AggAcc *) p_3)); }
SiftStatus sift_pg_f2store_agg_member_path(void **p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_member_path((const SiftAggSpec *) (*p_0), s_1))); }
SiftStatus sift_pg_f2store_value(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) = p_0 == (void *) sift_f2_unnest_scope_sink); }
SiftStatus sift_pg_f2store_opaque(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, uint64 *u_0, uint64 *u_1, int32 *s_0, int32 *s_1, int32 *s_2, int32 *s_3, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = (void *) ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->bridge; void * result_p1 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->bridge_skipped; void * result_p2 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->bridge_parts_skipped; void * result_p3 = (void *) ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->preloaded; void * result_p4 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->cx; void * result_p5 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->preds; void * result_p6 = (void *) ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->ext_preds; void * result_p7 = (void *) ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->zones; void * result_p8 = (void *) ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->psets; void * result_p9 = &((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->rowwin; uint64 result_u0 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->tid_lo; uint64 result_u1 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->tid_hi; int32 result_s0 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->n_ext_preds; int32 result_s1 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->nzones; int32 result_s2 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->npreds; int32 result_s3 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->sink_leaves ? ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->nsink_leaves : 0; bool result_b0 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->tid_range; bool result_b1 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->ext_recheck; (*b_0) = result_b0; (*b_1) = result_b1; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*p_6) = result_p6; (*p_7) = result_p7; (*p_8) = result_p8; (*p_9) = result_p9; (*s_0) = result_s0; (*s_1) = result_s1; (*s_2) = result_s2; (*s_3) = result_s3; (*u_0) = result_u0; (*u_1) = result_u1; (void) 0; }))); }
SiftStatus sift_pg_f2store_opaque_105_0(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, int32 *s_0, int32 *s_1, int32 *s_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = (void *) ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->preds; void * result_p1 = (void *) ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->ret_leaf; void * result_p2 = (void *) ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->sink_leaves; void * result_p3 = (void *) ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->sink_dict; void * result_p4 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->grans ? &((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->grans->bytes_decoded : NULL; int32 result_s0 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->npreds; int32 result_s1 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->nret; int32 result_s2 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->nsink_leaves; bool result_b0 = ((F2Scan *) ((*b_0) ? ((IndexScanDesc) (*p_0))->opaque : (*p_0)))->sink != NULL; (*b_0) = result_b0; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*s_0) = result_s0; (*s_1) = result_s1; (*s_2) = result_s2; (void) 0; }))); }
SiftStatus sift_pg_f2store_opaque_105_0_2(void *p_0, void *p_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->bscores = (float4 *) p_1)); }
SiftStatus sift_pg_f2store_f2_grans(void *p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (F2_GRANS(((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0)), pruned_search))); }
SiftStatus sift_pg_f2store_f2_grans_105_0(void *p_0, uint64 u_0, int32 s_1, bool b_0, bool b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(b_1 ? (void) (F2_GRANS(((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0)), scanned)) : (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->grans ? (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->grans->bytes_compressed += u_0, ((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->grans->bridge_rows += s_1) : 0, s_1 > 0 ? (void) (F2_GRANS(((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0)), scanned)) : (void) (F2_GRANS(((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0)), pruned_search)))); }
SiftStatus sift_pg_f2store_opaque_105_0_3(void *p_0, void *p_1, void *p_2, int32 s_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->ext_preds = (const SiftColPred *) p_1, ((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->n_ext_preds = s_1, (void) (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->bridge_parts_skipped = (uint64 *) p_2)); }
SiftStatus sift_pg_f2store_opaque_105_0_4(void *p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->ext_recheck = true)); }
SiftStatus sift_pg_f2store_opaque_105_0_5(void *p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->heap_decide = true)); }
SiftStatus sift_pg_f2store_opaque_105_0_6(void *p_0, void *p_1, int32 s_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->zones = (const SiftColPrune *) p_1, (void) (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->nzones = s_1)); }
SiftStatus sift_pg_f2store_opaque_105_0_7(void *p_0, void *p_1, int32 s_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->dyn_preds = (const SiftDynPred *) p_1, (void) (((F2Scan *) (b_0 ? ((IndexScanDesc) p_0)->opaque : p_0))->ndyn_preds = s_1)); }
SiftStatus sift_pg_f2store_rel(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, uint64 *u_0, uint64 *u_1, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = ((GranuleFilter *) (*p_0))->rel; void * result_p1 = ((GranuleFilter *) (*p_0))->s; void * result_p2 = ((GranuleFilter *) (*p_0))->lg; void * result_p3 = (void *) ((GranuleFilter *) (*p_0))->v; void * result_p4 = (void *) ((GranuleFilter *) (*p_0))->pp; void * result_p5 = (void *) ((GranuleFilter *) (*p_0))->exceptions; void * result_p6 = ((GranuleFilter *) (*p_0))->decided; void * result_p7 = ((GranuleFilter *) (*p_0))->lg->rec; void * result_p8 = (void *) ((GranuleFilter *) (*p_0))->lg->loaded; void * result_p9 = ((GranuleFilter *) (*p_0))->s->cf_ok; uint64 result_u0 = ((GranuleFilter *) (*p_0))->lg->base; uint64 result_u1 = ((GranuleFilter *) (*p_0))->lg->prefix_len; int32 result_s0 = ((GranuleFilter *) (*p_0))->s->lf.af.n; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*p_6) = result_p6; (*p_7) = result_p7; (*p_8) = result_p8; (*p_9) = result_p9; (*s_0) = result_s0; (*u_0) = result_u0; (*u_1) = result_u1; (void) 0; }))); }
SiftStatus sift_pg_f2store_grans(void *p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((GranuleFilter *) p_0)->s->grans ? (((GranuleFilter *) p_0)->s->grans->bytes_compressed += u_0) : 0)); }
SiftStatus sift_pg_f2store_granule_filter_compressed_live_ex(void *p_0, void *p_1, void *p_2, void *p_3, uint32 *w_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = (uint32) sift_granule_filter_compressed_live_ex(((GranuleFilter *) p_0)->v, &((GranuleFilter *) p_0)->pp->cf[s_1], (const uint64 *) p_1, (uint64 *) p_2, (uint64 *) p_3, b_0))); }
SiftStatus sift_pg_f2store_f2_stat(SiftErrBuf *err) { SIFT_LEAF_TRY((void) (F2_STAT(compressed))); }
SiftStatus sift_pg_f2store_sift_lazy_granule(void *p_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_1) = ((const SiftLazyGranule *) p_0)->gd.nrows)); }
SiftStatus sift_pg_f2store_chunks(void *p_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = (((const SiftGranuleHeader *) p_0)->chunks[s_1 + 1].flags & SIFT_CHUNK_HAS_OVERFLOW) != 0)); }
SiftStatus sift_pg_f2store_pred_class(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (*p_0) ? (void *) ((const SiftPreaggPredBind *) (*p_0))->pred_class : NULL)); }
SiftStatus sift_pg_f2store_always_true(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = ((*p_0) && ((const SiftPreaggElemBind *) (*p_0))->vq && !((const SiftPreaggElemBind *) (*p_0))->vq->always_true && !((const SiftPreaggElemBind *) (*p_0))->vq_implied) ? (void *) ((const SiftPreaggElemBind *) (*p_0))->vq : NULL)); }
SiftStatus sift_pg_f2store_f2_rel(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((const SiftF2GranOffer *) p_0)->gd && (((const SiftF2GranOffer *) p_0)->desc->ext_flags & SIFT_PART_EXT_PREAGG) && (((const SiftF2GranOffer *) p_0)->gd->flags & SIFT_GDESC_HAS_PREAGG) && !(((const SiftF2GranOffer *) p_0)->rel->rd_rel->relkind == RELKIND_INDEX && sift_f2_rel(((const SiftF2GranOffer *) p_0)->rel)->spec.preagg_decl == NULL))); }
SiftStatus sift_pg_f2store_sift_preagg_cube_desc(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((bool (*) (const SiftPreaggCubeDesc *, void *)) p_0)((const SiftPreaggCubeDesc *) p_1, p_2))); }
SiftStatus sift_pg_f2store_spec(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, int32 *s_0, int32 *s_1, int32 *s_2, int32 *s_3, bool *b_0, bool *b_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);
		PartBind   *pb = (PartBind *) (*p_1);
		(void) (({ void * result_p0 = (void *) pa->spec; void * result_p1 = pa->group; void * result_p2 = pa->fc; void * result_p3 = (void *) pa->star; void * result_p4 = pb && pb->pp ? (void *) &pb->pp->cube[pb->cube] : NULL; void * result_p5 = pa->kb; void * result_p6 = &pa->dvec; void * result_p7 = pa->ddata; void * result_p8 = pa->scratch; void * result_p9 = (void *) pa->key_type; int32 result_s0 = pa->spec->naggs; int32 result_s1 = pa->spec->nkeys; int32 result_s2 = pa->spec->ext ? pa->spec->ext->ndims : 0; int32 result_s3 = (int32) pa->fold_cap; bool result_b0 = pa->spec->ext != NULL; bool result_b1 = pb && pb->has_dist; (*b_0) = result_b0; (*b_1) = result_b1; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*p_6) = result_p6; (*p_7) = result_p7; (*p_8) = result_p8; (*p_9) = result_p9; (*s_0) = result_s0; (*s_1) = result_s1; (*s_2) = result_s2; (*s_3) = result_s3; (void) 0; }));
	);
}
SiftStatus sift_pg_f2store_key_dim(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, uint64 *u_0, uint64 *u_1, uint64 *u_2, uint32 *w_0, uint32 *w_1, uint32 *w_2, int32 *s_0, int32 *s_1, int32 *s_2, int32 *s_3, bool *b_0, bool *b_1, bool *b_2, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		PartBind   *pb = (PartBind *) (*p_1);
		(void) (({ void * result_p0 = pb->key_dim; void * result_p1 = pb->key_scale; void * result_p2 = pb->dict; void * result_p3 = pb->dist_dict; void * result_p4 = pb->pred_dim; void * result_p5 = pb->qual_dim; void * result_p6 = (void *) pb->quals; void * result_p7 = pb->fcol_dim; void * result_p8 = pb->agg_cell_mode; void * result_p9 = (void *) pb->exc; uint64 result_u0 = pb->eval_fclause_mask; uint64 result_u1 = pb->residual_fclause_mask; uint64 result_u2 = (uint64) (uintptr_t) (pb->pp ? &pb->pp->cube[pb->cube] : NULL); uint32 result_w0 = (uint32) pb->scope.mode; uint32 result_w1 = (uint32) pb->reads.minmax; uint32 result_w2 = (uint32) pb->scope.scope_dim; int32 result_s0 = pb->nquals; int32 result_s1 = pb->nexc; int32 result_s2 = pb->nqual_leaves; int32 result_s3 = pb->map_dim; bool result_b0 = pb->cond_streams && pb->ncond_streams > 0; bool result_b1 = pb->pp && pb->pp->wire_layout == SIFT_PAG_WIRE_SOA; bool result_b2 = pb->has_cond_stream; (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*p_6) = result_p6; (*p_7) = result_p7; (*p_8) = result_p8; (*p_9) = result_p9; (*s_0) = result_s0; (*s_1) = result_s1; (*s_2) = result_s2; (*s_3) = result_s3; (*u_0) = result_u0; (*u_1) = result_u1; (*u_2) = result_u2; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (void) 0; }));
	);
}
SiftStatus sift_pg_f2store_vec(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, uint64 *u_0, uint64 *u_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);

		(void) (({ void * result_p0 = &pa->kb->n; void * result_p1 = pa->kb->vec; void * result_p2 = pa->kb->vp; void * result_p3 = pa->kb->data; void * result_p4 = pa->kb->valid; void * result_p5 = pa->kb->any_null; void * result_p6 = pa->fold_cells; void * result_p7 = pa->fold_acc; void * result_p8 = pa->bin_out; void * result_p9 = (void *) pa->first; uint64 result_u0 = (uint64) (uintptr_t) pa->key_leaf; uint64 result_u1 = (uint64) (uintptr_t) pa->agg_leaf; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*p_6) = result_p6; (*p_7) = result_p7; (*p_8) = result_p8; (*p_9) = result_p9; (*u_0) = result_u0; (*u_1) = result_u1; (void) 0; }));
	);
}
SiftStatus sift_pg_f2store_agg_class(void **p_0, void **p_1, void **p_2, uint64 *u_0, uint64 *u_1, uint64 *u_2, uint32 *w_0, uint32 *w_1, uint32 *w_2, uint32 *w_3, uint32 *w_4, int32 *s_0, int32 *s_1, int32 *s_2, int32 *s_3, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);
		PartBind   *pb = (PartBind *) (*p_1);
		{
			const int	j = (*s_1);
			const SiftAggSpec *sp = pa ? pa->spec : (const SiftAggSpec *) (*p_2);
			const SiftAggCall *ac = (sp && j >= 0 && j < sp->naggs) ? &sp->agg[j] : NULL;
			const AggBind *ab = (pb && pb->agg && j >= 0) ? &pb->agg[j] : NULL;
			({ void * result_p0 = (void *) ac; void * result_p1 = ab ? (void *) ab->member : NULL; uint32 result_w0 = ac ? (uint32) ac->kind : 0; uint32 result_w1 = ab ? (uint32) ab->src : 0; uint32 result_w2 = ac ? ac->arg.typid : 0; uint32 result_w3 = ac ? (uint32) sift_agg_class(ac->arg.typid) : 0; uint32 result_w4 = ab ? (uint32) ab->dist_kind : 0; int32 result_s0 = ac ? ac->fclause : 0; int32 result_s1 = ac ? ac->arg.jleaf : 0; int32 result_s2 = ac ? ac->arg.derive : 0; int32 result_s3 = ab ? ab->idx : 0; uint64 result_u0 = (pa && ac) ? (uint64) pa->agg_leaf[j] : 0; uint64 result_u1 = ac ? (uint64) ac->arg.scale : 0; uint64 result_u2 = ac ? (uint64) ac->arg.jmember : 0; bool result_b0 = ab && ab->linear; (*b_0) = result_b0; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = 0; (*s_0) = result_s0; (*s_1) = result_s1; (*s_2) = result_s2; (*s_3) = result_s3; (*u_0) = result_u0; (*u_1) = result_u1; (*u_2) = result_u2; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (*w_3) = result_w3; (*w_4) = result_w4; (void) 0; });
		}
	);
}
SiftStatus sift_pg_f2store_fold_cells(void *p_0, void *p_2, void *p_3, uint32 w_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggPreagg *pa = (SiftAggPreagg *) p_0;

		(pa->fold_cells = (int *) p_2, pa->fold_acc = (AggAcc *) p_3, (void) (pa->fold_cap = w_1));
	);
}
SiftStatus sift_pg_f2store_builtin_ctzll(void *p_1, uint64 u_0, uint32 w_1, int32 s_1, bool b_0, bool b_1, bool b_2, bool b_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		PartBind   *pb = (PartBind *) p_1;
		pb->has_cond_stream |= b_0, b_1 ? (pb->agg[s_1] = (AggBind) {.src = ASRC_RESIDUAL, .idx = __builtin_ctzll(u_0), .leaf = -1}, 0) : 0, b_2 ? (pb->eval_fclause_mask |= u_0) : 0, b_3 ? (pb->residual_fclause_mask |= u_0) : 0, pb->agg_cell_mode[s_1] = (uint8) w_1;
	);
}
SiftStatus sift_pg_f2store_map_dim(void *p_1, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		PartBind   *pb = (PartBind *) p_1;
		(void) (pb->map_dim = s_1);
	);
}
SiftStatus sift_pg_f2store_agg(void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		PartBind   *pb = (PartBind *) p_1;
		(void) (pb->agg[s_1].member = (const char *) p_2);
	);
}
SiftStatus sift_pg_f2store_star_key_dim(void **p_0, void **p_1, uint32 *w_0, int32 *s_0, int32 *s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);
		PartBind   *pb = (PartBind *) (*p_1);
		(void) (({ void * result_p0 = pb->star_key_dim[(*s_1)]; void * result_p1 = (void *) &pa->spec->ext->dim[(*s_1)]; uint32 result_w0 = (uint32) pa->spec->ext->dim[(*s_1)].mode; int32 result_s0 = pa->spec->ext->dim[(*s_1)].nkeys; (*p_0) = result_p0; (*p_1) = result_p1; (*s_0) = result_s0; (*s_1) = 0; (*w_0) = result_w0; (void) 0; }));
	);
}
SiftStatus sift_pg_f2store_agg_spec_nvec(void **p_0, void **p_1, void **p_2, uint64 *u_0, int32 *s_0, int32 *s_1, int32 *s_2, int32 *s_3, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftAggPreagg *pa = (SiftAggPreagg *) (*p_0);

		(void) (({ void * result_p0 = (void *) (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->fcol; void * result_p1 = (void *) (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->filter; uint64 result_u0 = sizeof(SiftClause); int32 result_s0 = (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->nfcols; int32 result_s1 = (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->nfilters; int32 result_s2 = sift_agg_spec_nvec(pa ? pa->spec : (const SiftAggSpec *) (*p_2)); int32 result_s3 = sift_agg_spec_fvec(pa ? pa->spec : (const SiftAggSpec *) (*p_2)); bool result_b0 = (pa ? pa->spec : (const SiftAggSpec *) (*p_2))->scope_weights != NULL; (*b_0) = result_b0; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = 0; (*s_0) = result_s0; (*s_1) = result_s1; (*s_2) = result_s2; (*s_3) = result_s3; (*u_0) = result_u0; (void) 0; }));
	);
}
SiftStatus sift_pg_f2store_kind(void **p_0, void **p_1, int64 *i_0, uint32 *w_0, uint32 *w_1, uint32 *w_2, uint32 *w_3, int32 *s_0, int32 *s_1, int32 *s_2, bool *b_0, bool *b_1, bool *b_2, double *f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) ? ({ void * result_p0 = (*p_0); void * result_p1 = (void *) ((const SiftPred *) (*p_0))->s.bytes; int64 result_i0 = ((const SiftPred *) (*p_0))->i; uint32 result_w0 = (uint32) ((const SiftPred *) (*p_0))->op; uint32 result_w1 = (uint32) ((const SiftPred *) (*p_0))->kind; uint32 result_w2 = ((const SiftPred *) (*p_0))->set.n; uint32 result_w3 = ((const SiftPred *) (*p_0))->s.len; int32 result_s0 = 0; int32 result_s1 = ((const SiftPred *) (*p_0))->group; int32 result_s2 = ((const SiftPred *) (*p_0))->vec; double result_f0 = ((const SiftPred *) (*p_0))->f; bool result_b0 = ((const SiftPred *) (*p_0))->empty_array; bool result_b1 = ((const SiftPred *) (*p_0))->set.empty; bool result_b2 = ((const SiftPred *) (*p_0))->set.has_nan; (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*f_0) = result_f0; (*i_0) = result_i0; (*p_0) = result_p0; (*p_1) = result_p1; (*s_0) = result_s0; (*s_1) = result_s1; (*s_2) = result_s2; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (*w_3) = result_w3; (void) 0; }) : (*s_2) >= 0 ? ({ void * result_p0 = (void *) &((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)]; void * result_p1 = (void *) ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].s.bytes; int64 result_i0 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].i; uint32 result_w0 = (uint32) ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].op; uint32 result_w1 = (uint32) ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].kind; uint32 result_w2 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].set.n; uint32 result_w3 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].s.len; int32 result_s0 = ((const SiftClause *) (*p_0))[(*s_1)].npred; int32 result_s1 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].group; int32 result_s2 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].vec; double result_f0 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].f; bool result_b0 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].empty_array; bool result_b1 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].set.empty; bool result_b2 = ((const SiftClause *) (*p_0))[(*s_1)].pred[(*s_2)].set.has_nan; (*b_0) = result_b0; (*b_1) = result_b1; (*b_2) = result_b2; (*f_0) = result_f0; (*i_0) = result_i0; (*p_0) = result_p0; (*p_1) = result_p1; (*s_0) = result_s0; (*s_1) = result_s1; (*s_2) = result_s2; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (*w_3) = result_w3; (void) 0; }) : ({ int32 result_s0 = ((const SiftClause *) (*p_0))[(*s_1)].npred; (*b_0) = 0; (*b_1) = 0; (*b_2) = 0; (*f_0) = 0; (*i_0) = 0; (*p_0) = 0; (*p_1) = 0; (*s_0) = result_s0; (*s_1) = 0; (*s_2) = 0; (*w_0) = 0; (*w_1) = 0; (*w_2) = 0; (*w_3) = 0; (void) 0; }))); }
SiftStatus sift_pg_f2store_set(void *p_0, void *p_1, uint32 w_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(memset(p_1, 0, sizeof(SiftColValue)), b_0 ? (void) (((SiftColValue *) p_1)->v.i = ((const SiftPred *) p_0)->set.values[w_1].i) : (void) (((SiftColValue *) p_1)->v.f = ((const SiftPred *) p_0)->set.values[w_1].f)); }
SiftStatus sift_pg_f2store_col_def_is_wide(void **p_0, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ bool result_b0 = sift_col_def_is_wide((const SiftColDef *) (*p_0)); bool result_b1 = sift_col_def_has_path((const SiftColDef *) (*p_0)); (*b_0) = result_b0; (*b_1) = result_b1; (*p_0) = 0; (void) 0; }))); }
SiftStatus sift_pg_f2store_cols(void **p_0, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = (void *) ((const SiftColSchema *) (*p_0))->cols; int32 result_s0 = ((const SiftColSchema *) (*p_0))->ncols; (*p_0) = result_p0; (*s_0) = result_s0; (void) 0; }))); }
SiftStatus sift_pg_f2store_poison(void **p_0, void **p_1, void **p_2, uint32 *w_0, uint32 *w_1, int32 *s_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = ((SiftF2Pull *) (*p_0))->poison; void * result_p1 = &((SiftF2Pull *) (*p_0))->gv; void * result_p2 = (void *) ((SiftF2Pull *) (*p_0))->gm; uint32 result_w0 = ((SiftF2Pull *) (*p_0))->n; uint32 result_w1 = (uint32) ((SiftF2Pull *) (*p_0))->spec.group[(*s_1)].image; int32 result_s0 = ((SiftF2Pull *) (*p_0))->spec.group[(*s_1)].leaf; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*s_0) = result_s0; (*s_1) = 0; (*w_0) = result_w0; (*w_1) = result_w1; (void) 0; }))); }
SiftStatus sift_pg_f2store_grp(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, uint32 w_1, uint32 w_2, uint32 w_3, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((SiftF2Pull *) p_0)->grp[s_1] = (PullGroup) {.doc_valid = (uint64 *) p_1, .lay = {.n_parents = w_1, .n_elems = w_2, .block_elem_off = (uint32 *) p_2, .lengths = (uint32 *) p_3, .offsets = (uint32 *) p_4}, .has_layout = true, .every_elem = true, .n_elems = w_2, .child_data = {p_5}, .child_valid = {(uint64 *) p_6}, .child_type = {(SiftVecType) w_3}})); }
SiftStatus sift_pg_f2store_star_in(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = (void *) ((TwoPreaggCtx *) (*p_0))->u->ps.pred; void * result_p1 = ((TwoPreaggCtx *) (*p_0))->pb.eb.pred_dim; void * result_p2 = ((TwoPreaggCtx *) (*p_0))->pb.dict; void * result_p3 = ((TwoPreaggCtx *) (*p_0))->star_in; void * result_p4 = ((TwoPreaggCtx *) (*p_0))->gcx; void * result_p5 = &((TwoPreaggCtx *) (*p_0))->validation_mem; int32 result_s0 = ((TwoPreaggCtx *) (*p_0))->u->ps.npred; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*s_0) = result_s0; (void) 0; }))); }
SiftStatus sift_pg_f2store_star_in_106_3(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((TwoPreaggCtx *) p_0)->star_in = (TwoStarIn *) p_1)); }
SiftStatus sift_pg_f2store_star_in_106_3_2(void **p_0, void **p_1, uint32 *w_0, int32 *s_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = (void *) ((TwoPreaggCtx *) (*p_0))->star_in[(*s_1)].src; void * result_p1 = (void *) ((TwoPreaggCtx *) (*p_0))->star_in[(*s_1)].vals; uint32 result_w0 = ((TwoPreaggCtx *) (*p_0))->star_in[(*s_1)].n; int32 result_s0 = ((TwoPreaggCtx *) (*p_0))->star_in[(*s_1)].nsrc; (*p_0) = result_p0; (*p_1) = result_p1; (*s_0) = result_s0; (*s_1) = 0; (*w_0) = result_w0; (void) 0; }))); }
SiftStatus sift_pg_f2store_star_in_106_3_3(void *p_0, void *p_1, void *p_2, uint32 w_1, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((TwoPreaggCtx *) p_0)->star_in[s_1] = (TwoStarIn) {.src = (const SiftColValue *) p_1, .nsrc = s_2, .vals = (int64 *) p_2, .n = (uint16) w_1})); }
SiftStatus sift_pg_f2store_cells(void **p_0, void **p_1, uint32 *w_0, uint32 *w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = ((const SiftPreaggGran *) (*p_0))->cells; void * result_p1 = (void *) ((const SiftPreaggGran *) (*p_0))->soa; uint32 result_w0 = ((const SiftPreaggGran *) (*p_0))->ncells; uint32 result_w1 = ((const SiftPreaggGran *) (*p_0))->granule; bool result_b0 = ((const SiftPreaggGran *) (*p_0))->pruned_all; (*b_0) = result_b0; (*p_0) = result_p0; (*p_1) = result_p1; (*w_0) = result_w0; (*w_1) = result_w1; (void) 0; }))); }
SiftStatus sift_pg_f2store_rel_106_4(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, uint64 *u_0, uint32 *w_0, uint32 *w_1, uint32 *w_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = ((const SiftF2GranOffer *) (*p_0))->rel; void * result_p1 = (void *) ((const SiftF2GranOffer *) (*p_0))->part; void * result_p2 = (void *) ((const SiftF2GranOffer *) (*p_0))->gd; void * result_p3 = (void *) ((const SiftF2GranOffer *) (*p_0))->patch; void * result_p4 = (void *) ((const SiftF2GranOffer *) (*p_0))->patch_attno; void * result_p5 = (void *) ((const SiftF2GranOffer *) (*p_0))->schema; uint64 result_u0 = ((const SiftF2GranOffer *) (*p_0))->patch ? ((const SiftF2GranOffer *) (*p_0))->patch->attnum_bloom : 0; uint32 result_w0 = ((const SiftF2GranOffer *) (*p_0))->g; uint32 result_w1 = ((const SiftF2GranOffer *) (*p_0))->gd ? ((const SiftF2GranOffer *) (*p_0))->gd->nrows : 0; uint32 result_w2 = ((const SiftF2GranOffer *) (*p_0))->part ? ((const SiftF2GranOffer *) (*p_0))->part->hdr.ncols : 0; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*p_5) = result_p5; (*u_0) = result_u0; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (void) 0; }))); }
SiftStatus sift_pg_f2store_unconstify(void **p_0, void **p_1, void **p_2, uint32 *w_0, uint32 *w_1, int32 *s_1, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*b_0) ? (void) (unconstify(SiftPart *, ((const SiftF2GranOffer *) (*p_0))->part)->zone_cache = (void **) (*p_1)) : (*b_1) ? (void) (unconstify(SiftPart *, ((const SiftF2GranOffer *) (*p_0))->part)->zone_cache[(*s_1)] = (*p_1)) : (void) (({ void * result_p0 = unconstify(SiftPart *, ((const SiftF2GranOffer *) (*p_0))->part); void * result_p1 = ((const SiftF2GranOffer *) (*p_0))->part->zone_cache; void * result_p2 = (((const SiftF2GranOffer *) (*p_0))->part->zone_cache && (*s_1) >= 0 && (uint32) (*s_1) < ((const SiftF2GranOffer *) (*p_0))->part->hdr.ncols) ? ((const SiftF2GranOffer *) (*p_0))->part->zone_cache[(*s_1)] : NULL; uint32 result_w0 = ((const SiftF2GranOffer *) (*p_0))->part->hdr.ncols; uint32 result_w1 = ((const SiftF2GranOffer *) (*p_0))->part->hdr.ngranules; (*b_0) = 0; (*b_1) = 0; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*s_1) = 0; (*w_0) = result_w0; (*w_1) = result_w1; (void) 0; }))); }
SiftStatus sift_pg_f2store_f2_offer_leaf(void *p_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_1) = sift_f2_offer_leaf((const SiftF2GranOffer *) p_0, (*s_1)))); }
SiftStatus sift_pg_f2store_scan(void **p_0, void **p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = ((const AggScan *) (*p_0))->scan; void * result_p1 = ((const AggScan *) (*p_0))->host; void * result_p2 = ((const AggScan *) (*p_0))->scan ? ((const AggScan *) (*p_0))->scan->xs_snapshot : NULL; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (void) 0; }))); }
SiftStatus sift_pg_f2store_check_for_serializable_conflict_out_needed(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = CheckForSerializableConflictOutNeeded((Relation) p_0, (Snapshot) p_1))); }
SiftStatus sift_pg_f2store_agg_key_bin_107_0(void **p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_key_bin((const SiftAggSpec *) (*p_0), (int) u_0))); }
SiftStatus sift_pg_f2store_agg_correction_view_107_0(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftGranuleView *) (*p_2) = sift_agg_correction_view((const SiftF2GranOffer *) p_0, (const bool *) p_1))); }
SiftStatus sift_pg_f2store_preagg_part_open_section(void **p_0, void *p_1, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_part_open_section((Relation) (*p_0), (const SiftPart *) p_1, (uint16) u_0))); }
SiftStatus sift_pg_f2store_preagg_cond_open(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_cond_open((Relation) (*p_0), (const SiftPart *) p_1))); }
SiftStatus sift_pg_f2store_preagg_cd_read(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_cd_read((Relation) (*p_0), (const SiftDerivedRecord *) p_1, (const SiftPart *) p_2))); }
SiftStatus sift_pg_f2store_preagg_cd_granule_digest(void *p_0, void *p_1, void *p_2, void **p_3, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftPreaggCdDigest *) (*p_3) = sift_preagg_cd_granule_digest(p_0, u_0, (const Bitmapset *) p_1, (const SiftF2Store *) p_2))); }
SiftStatus sift_pg_f2store_preagg_packed_dv(void **p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_packed_dv((*p_0), p_1, p_2, (uint32) u_0, u_1, (const SiftGranuleDesc *) p_3))); }
SiftStatus sift_pg_f2store_f2_deletes_heard(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2_deletes_heard((Relation) p_0, (Relation) p_1, (Snapshot) p_2))); }
SiftStatus sift_pg_f2store_stage_flush(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_stage_flush((Relation) p_0)); }
SiftStatus sift_pg_f2store_agg_note_preagg_used(uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_note_preagg_used((Oid) u_0)); }
SiftStatus sift_pg_f2store_derived_cursor_open(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_derived_cursor_open((Relation) (*p_0), (const SiftColMetaPageData *) p_1, (SiftDerivedLedger *) p_2))); }
SiftStatus sift_pg_f2store_agg_qual_plan_optional(void *p_0, void *p_1, void *p_2, void *p_3, int32 *s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_qual_plan_optional((const SiftAggSpec *) p_0, (Relation) p_1, (List **) p_2, (List **) p_3, s_1))); }
SiftStatus sift_pg_f2store_f2_pin_dv_granule(void *p_0, void *p_1, void *p_2, void **p_4, uint64 u_0, uint64 u_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_4) = (void *) sift_f2_pin_dv_granule((Relation) p_0, (SiftF2PartPin *) p_1, (uint32) u_0), (void) ((*b_0) = p_2 && (u_1 || sift_pdel_idx_may_hit_granule((const SiftPendDelIndex *) p_2, &sift_f2_pin_tidx((Relation) p_0, (SiftF2PartPin *) p_1)[(uint32) u_0])))); }
SiftStatus sift_pg_f2store_open(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_4) = ((SiftDeltaReader *) p_0)->source, ((SiftDeltaReader *) p_0)->source = NULL, sift_f2_delta_ops.open((SiftDeltaReader *) p_0, &(SiftDeltaPart) {(Relation) p_1, (const SiftPartitionEntry *) p_2, (const SiftPartTailView *) p_3, u_0, (const SiftPart *) (uintptr_t) u_1, (*p_4), NULL})); }
SiftStatus sift_pg_f2store_changes(void **p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_delta_ops.changes(((SiftDeltaReader *) (*p_0))->source, (uint32) u_0))); }
SiftStatus sift_pg_f2store_preagg_cd_prior_granule(void **p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_cd_prior_granule((Relation) p_1, (const SiftPartitionEntry *) (uintptr_t) ((const uint64 *) p_3)[6], (const SiftPartTailView *) (uintptr_t) u_0, ((const uint64 *) p_3)[3], ((const uint64 *) p_3)[4], (uint32) (u_1 >> 32), (uint32) u_1, (Snapshot) (uintptr_t) ((const uint64 *) p_3)[5], ((SiftPreaggStored *) p_2)->att_bloom, ((SiftPreaggStored *) p_2)->inputs, ((SiftPreaggStored *) p_2)->binding.store, (SiftPreaggCdDigest) {.delta_cut = ((const uint64 *) p_3)[2], .h0 = ((const uint64 *) p_3)[0], .h1 = ((const uint64 *) p_3)[1]}))); }
SiftStatus sift_pg_f2store_agg_qual_scankeys(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, int32 *s_1, int32 *s_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (sift_agg_qual_scankeys(NULL, (List *) p_2, (Relation) p_0, (List *) p_1, 0, (ScanKey *) p_3, s_1, (IndexRuntimeKeyInfo **) p_4, s_2))); }
SiftStatus sift_pg_f2store_dvd_horizon_open(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_dvd_horizon_open((SiftDvHorizon *) p_0)); }
SiftStatus sift_pg_f2store_preagg_v2_subtract(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, uint64 u_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_v2_subtract((const SiftPreaggCubeDesc *) p_0, (SiftPreaggGran *) p_1, (const SiftGranuleView *) p_2, (const uint16 *) p_3, (int) u_0, (const SiftPreaggReads *) (uintptr_t) u_1))); }
SiftStatus sift_pg_f2store_preagg_gran_read(void *p_0, void *p_1, void *p_3, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_gran_read((Relation) p_0, (const SiftPreaggPart *) p_1, (int) (u_1 >> 32), (uint32) u_1, (SiftPreaggGran *) p_3)); }
SiftStatus sift_pg_f2store_derived_base_of(void *p_0, void *p_1, void *p_2, void **p_3, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftDerivedBase *) (*p_3) = sift_derived_base_of((Relation) p_0, (Relation) p_1, (Relation) p_2, (SiftF2Store *) (uintptr_t) u_0))); }
SiftStatus sift_pg_f2store_derived_bound_107_0(void *p_0, void *p_1, void *p_2, void **p_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftDerivedBase *) (*p_3) = sift_derived_bound((Relation) p_0, (Relation) p_1, (Relation) p_2))); }
SiftStatus sift_pg_f2store_preagg_index_prepare(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_index_prepare((Relation) (*p_0), (Relation) p_1, (const SiftDerivedBase *) p_2, false))); }
SiftStatus sift_pg_f2store_derived_identity(void *p_0, void *p_1, void **p_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftDerivedLinkHeader *) (*p_3) = sift_derived_identity((const SiftDerivedBase *) p_0, (Relation) p_1))); }
SiftStatus sift_pg_f2store_preagg_index_granularity(void *p_0, uint32 *w_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*w_0) = (uint32) sift_preagg_index_granularity((Relation) p_0))); }
SiftStatus sift_pg_f2store_derived_note_unusable(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_note_unusable((Relation) p_0, (const SiftDerivedBase *) p_1, (const SiftDerivedLinkHeader *) p_2, "sift_preagg")); }
SiftStatus sift_pg_f2store_rel_unique_bound(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_rel_unique_bound((PlannerInfo *) p_0, (RelOptInfo *) p_1))); }
SiftStatus sift_pg_f2store_derived_bind(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftDerivedBase *) (*p_2) = sift_derived_bind((Relation) p_0, (Relation) p_1))); }
SiftStatus sift_pg_f2store_derived_base_close(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_base_close((SiftDerivedBase *) p_0, (Relation) p_1)); }
SiftStatus sift_pg_f2store_preagg_veto_append(void **p_0, void *p_1, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_preagg_veto_append((List *) (*p_0), (Oid) w_1, (const char *) p_1))); }
SiftStatus sift_pg_f2store_preagg_stored_oid_allowed(void *p_0, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_stored_oid_allowed((Oid) w_1, (const List *) p_0))); }
SiftStatus sift_pg_f2store_agg_index_advice(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_index_advice((Relation) (*p_0), (const SiftAggSpec *) p_1))); }
SiftStatus sift_pg_f2store_agg_cells_vqual_dict_var(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_cells_vqual_dict_var((const Node *) (*p_0)))); }
SiftStatus sift_pg_f2store_agg_cells_vqual_absent_leaf(void *p_0, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_1) = sift_agg_cells_vqual_absent_leaf((const Node *) p_0))); }
SiftStatus sift_pg_f2store_agg_limit_of(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, uint32 *w_0, uint32 *w_1, int32 *s_0, bool *b_0, bool *b_1, double *f_0, double *f_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = ((PlannerInfo *) (*p_0))->glob; void * result_p1 = ((PlannerInfo *) (*p_0))->glob ? GetMemoryChunkContext(((PlannerInfo *) (*p_0))->glob) : NULL; void * result_p2 = ((PlannerInfo *) (*p_0))->parent_root; void * result_p3 = ((PlannerInfo *) (*p_0))->parse; void * result_p4 = (*p_1) ? ((RelOptInfo *) (*p_1))->indexlist : NIL; uint32 result_w0 = ((*p_1) && ((PlannerInfo *) (*p_0))->simple_rte_array) ? planner_rt_fetch(((RelOptInfo *) (*p_1))->relid, (PlannerInfo *) (*p_0))->relid : InvalidOid; uint32 result_w1 = ((PlannerInfo *) (*p_0))->parse ? sift_agg_limit_of(((PlannerInfo *) (*p_0))->parse) : 0; int32 result_s0 = ((PlannerInfo *) (*p_0))->parse ? list_length(((PlannerInfo *) (*p_0))->parse->rtable) : 0; double result_f0 = (*p_1) ? ((RelOptInfo *) (*p_1))->rows : 0.0; double result_f1 = (*p_1) ? ((RelOptInfo *) (*p_1))->tuples : 0.0; bool result_b0 = (*p_1) && bms_equal(((PlannerInfo *) (*p_0))->all_baserels, ((RelOptInfo *) (*p_1))->reloptkind == RELOPT_OTHER_MEMBER_REL ? ((RelOptInfo *) (*p_1))->top_parent_relids : ((RelOptInfo *) (*p_1))->relids); bool result_b1 = (*p_1) && extract_actual_clauses(((RelOptInfo *) (*p_1))->baserestrictinfo, true) != NIL; (*b_0) = result_b0; (*b_1) = result_b1; (*f_0) = result_f0; (*f_1) = result_f1; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (*p_3) = result_p3; (*p_4) = result_p4; (*s_0) = result_s0; (*w_0) = result_w0; (*w_1) = result_w1; (void) 0; }))); }
SiftStatus sift_pg_f2store_indexkeys(void **p_0, void **p_2, uint32 *w_0, uint32 *w_1, uint32 *w_2, int32 *s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = ((const IndexOptInfo *) (*p_2))->indexkeys; uint32 result_w0 = ((const IndexOptInfo *) (*p_2))->indexoid; uint32 result_w1 = ((const IndexOptInfo *) (*p_2))->relam; uint32 result_w2 = (((const IndexOptInfo *) (*p_2))->hypothetical ? 1u : 0u) | (((const IndexOptInfo *) (*p_2))->indpred != NIL ? 2u : 0u) | (((const IndexOptInfo *) (*p_2))->predOK ? 4u : 0u); int32 result_s0 = ((const IndexOptInfo *) (*p_2))->ncolumns; (*p_0) = result_p0; (*p_2) = 0; (*s_0) = result_s0; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (void) 0; }))); }
SiftStatus sift_pg_f2store_list_append_unique_oid(void *p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((PlannerInfo *) p_0)->glob->relationOids = list_append_unique_oid(((PlannerInfo *) p_0)->glob->relationOids, (Oid) w_1))); }
SiftStatus sift_pg_f2store_agg_arm_candidate_priced(void *p_1, void *p_2, double f_0, double f_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_arm_candidate_priced(p_1 ? "sift_proj" : "sift_preagg", p_2, f_0, p_1 ? sift_agg_normal_cost((RelOptInfo *) p_1, -1) : f_1)); }
SiftStatus sift_pg_f2store_agg_arm_candidate_refused(void *p_1, void *p_2, void *p_3, void *p_4, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_arm_candidate_refused(p_1 ? "sift_proj" : "sift_preagg", p_2, (AggRefusal) (uintptr_t) p_3, (const char *) p_4, f_0 != 0.0)); }
SiftStatus sift_pg_f2store_agg_table_prune(void *p_0, void *p_1, uint32 w_1, double *f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*f_0) = sift_agg_table_prune((PlannerInfo *) p_0, ((RelOptInfo *) p_1)->relid, ((RelOptInfo *) p_1)->baserestrictinfo, sift_agg_table_lead((Oid) w_1)))); }
SiftStatus sift_pg_f2store_derived_predicate_begin(void *p_0, void *p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftDerivedPredicate *) (*p_2) = sift_derived_predicate_begin((Relation) p_0, (List *) p_1))); }
SiftStatus sift_pg_f2store_derived_scalar_datum(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		SiftDerivedPredicate *pr = (SiftDerivedPredicate *) p_0;
		const SiftCell *cells = (const SiftCell *) p_2;
		const int  *atts = (const int *) p_3, *leaves = (const int *) p_4;
		ExecClearTuple(pr->slot), ResetExprContext(pr->context);
		for (int i = 0; i < s_1; i++)
			pr->slot->tts_isnull[atts[i] - 1] = cells[i].isnull, pr->slot->tts_values[atts[i] - 1] = cells[i].isnull ? (Datum) 0 : sift_derived_scalar_datum(((const SiftDerivedBase *) p_1)->store, TupleDescAttr(pr->slot->tts_tupleDescriptor, atts[i] - 1), leaves[i], cells[i], pr->context->ecxt_per_tuple_memory);
		ExecStoreVirtualTuple(pr->slot), (*b_0) = ExecQual(pr->qual, pr->context);
	);
}
SiftStatus sift_pg_f2store_leaf_b_pp_walk_q(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(leaf_b_pp_walk_q((const Query *) p_0, &(PPWalkCtx) {(void (*) (void *, size_t, int)) p_2, (void (*) (void *, size_t, Oid)) p_3, p_1, (size_t) u_0, b_0})); }
SiftStatus sift_pg_f2store_agg_member_vatt(void *p_0, void *p_1, int32 *s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = (((const AggCol *) p_1)->jmember > 0 || !((const AggCol *) p_1)->jsonb_cast) && ((*s_1) = ((const AggCol *) p_1)->jmember > 0 ? sift_agg_member_vatt(((const AggCol *) p_1)->jmember, ((const AggCol *) p_1)->jsonb_cast) : sift_agg_jvatt_base(false, ((const AggCol *) p_1)->jint, ((const AggCol *) p_1)->typid) + ((const AggCol *) p_1)->leaf, leaf_b_reads_attno_walk((Node *) ((const AggScan *) p_0)->spec->vqual, s_1)))); }
SiftStatus sift_pg_f2store_agg_bq_filter(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_bq_filter((SiftAggBq *) p_0, (SiftBatchSel *) p_1)); }
SiftStatus sift_pg_f2store_agg_derived_eval(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_derived_eval((SiftAggDerived *) p_0, (SiftBatchSel *) p_1)); }
SiftStatus sift_pg_f2store_agg_refuse_nan(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_refuse_nan((const SiftVec *) p_0, (const SiftBatchSel *) p_1)); }
SiftStatus sift_pg_f2store_load_leaves(void *p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((const SiftF2Batch *) p_0)->load_leaves(((const SiftF2Batch *) p_0)->load_ctx, (const int *) p_1, s_1, (const uint64 *) p_2, ((const SiftF2Batch *) p_0)->n)); }
SiftStatus sift_pg_f2store_load_elems(void *p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(((const SiftF2Batch *) p_0)->load_elems(((const SiftF2Batch *) p_0)->load_ctx, s_1, (const uint16 *) p_1, (int) (uintptr_t) p_2)); }
SiftStatus sift_pg_f2store_leaf_zone(void *p_0, void *p_1, void *p_2, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((const SiftF2Batch *) p_0)->leaf_zone(((const SiftF2Batch *) p_0)->load_ctx, s_1, (SiftZone *) p_1, (uint32 *) p_2))); }
SiftStatus sift_pg_f2store_shred_held_int(void *p_0, int64 *i_0, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_shred_held_int((const char *) p_0, w_1, i_0))); }
SiftStatus sift_pg_f2store_array_layout_from_lengths(void *p_0, void *p_1, void *p_2, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (sift_array_layout_from_lengths((const int64 *) p_0, (const bool *) p_1, w_1, (SiftArrayLayout *) p_2))); }
SiftStatus sift_pg_f2store_agg_pipe_filter_raising(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_pipe_filter_raising((SiftAggPipe *) (*p_0), (int (*) (void *, int)) p_2, p_1))); }
SiftStatus sift_pg_f2store_agg_pipe_run_gated(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pipe_run_gated((SiftAggPipe *) p_0, (SiftVec **) p_1, (SiftBatchSel *) p_2, (const SiftAggPipeGate *) p_3)); }
SiftStatus sift_pg_f2store_star_probe(void *p_0, void *p_1, void *p_2, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = sift_star_probe((const SiftStarDim *) p_0, (const SiftStarProbe *) p_1, (uint32 *) p_2))); }
SiftStatus sift_pg_f2store_leaf_b_late_jexpr_mut(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 *s_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(b_0 ? (void) ((*s_1) = ((int (*) (const void *, int)) p_1)(p_3, (*s_1))) : (void) ((*p_0) = leaf_b_late_jexpr_mut((Node *) (*p_0), &(LateJexprMutCtx) {(int (*) (const void *, int)) p_1, (Expr *(*) (const void *, int)) p_2, p_3, (const int *) p_4}))); }
SiftStatus sift_pg_f2store_agg_pipe_eval_expr(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pipe_eval_expr((SiftAggPipe *) p_0, (SiftAggPipeBatch *) p_1, (Expr *) p_2)); }
SiftStatus sift_pg_f2store_agg_json_float_int_raise(uint32 w_1, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (sift_agg_json_float_int_raise((Oid) w_1, f_0))); }
SiftStatus sift_pg_f2store_agg_member_numeric_match(void **p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_member_numeric_match((const SiftAggSpec *) (*p_0), s_1))); }
SiftStatus sift_pg_f2store_agg_pgexpr_bind(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_pgexpr_bind(CurrentMemoryContext, (const SiftAggSpec *) (*p_0), (const SiftAggDerive *) p_1, (const SiftVec *(*) (void *, const SiftAggInCol *)) p_2, p_3, (const SiftVec **) p_4))); }
SiftStatus sift_pg_f2store_agg_datebin(void *p_0, void **p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftDateBin *) (*p_1) = sift_agg_datebin((const SiftAggBin *) p_0))); }
SiftStatus sift_pg_f2store_datebin_raise(int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_datebin_raise((SiftDateBinStatus) s_1)); }
SiftStatus sift_pg_f2store_agg_pipe_new(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = sift_agg_pipe_new(CurrentMemoryContext, (const SiftAggSpec *) (*p_0), (SiftAggGroup *) p_2, (SiftAggRows *) p_3, s_1, (const SiftVecType *) p_1), sift_agg_star_attach((SiftAggStarRun *) p_4, (SiftAggPipe *) (*p_0))); }
SiftStatus sift_pg_f2store_agg_preagg_finish(void *p_0, void *p_1, void *p_2, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_finish((SiftAggPreagg *) p_1, (const SiftAggSpec *) p_0, (Relation) p_2, s_1 != 0, u_0)); }
SiftStatus sift_pg_f2store_agg_preagg_try_granule(void **p_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = s_1 == 0 ? (void *) sift_agg_preagg_try_granule : (void *) sift_f2_agg_sink)); }
SiftStatus sift_pg_f2store_agg_bq_open(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_bq_open(CurrentMemoryContext, (const List *) (*p_0), (const SiftAggInput *) p_1, (const SiftVec *(*) (void *, const SiftAggInCol *)) p_2, p_3, (const SiftAggExec *) p_4, b_0))); }
SiftStatus sift_pg_f2store_agg_bq_open_uncast(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_bq_open_uncast(CurrentMemoryContext, (const List *) (*p_0), (const SiftAggInput *) p_1, (const SiftVec *(*) (void *, const SiftAggInCol *)) p_2, p_3, (const SiftAggExec *) p_4, b_0))); }
SiftStatus sift_pg_f2store_agg_tid_mask(void *p_0, void *p_1, void *p_2, uint64 *u_0, uint64 u_1, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = (uint64) sift_agg_tid_mask((SiftAggVet *) p_0, (*u_0), u_1, (const uint64 *) p_1, s_1, s_2, (SiftBatchSel *) p_2))); }
SiftStatus sift_pg_f2store_agg_star_joins_none(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_star_joins_none((const SiftAggStarRun *) p_0))); }
SiftStatus sift_pg_f2store_agg_preagg_star_ok(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_preagg_star_ok((const SiftAggSpec *) p_0))); }
SiftStatus sift_pg_f2store_agg_pgexpr_sourceless(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_pgexpr_sourceless((const SiftAggSpec *) p_0, (const SiftAggDerive *) p_1))); }
SiftStatus sift_pg_f2store_agg_preagg_try_part(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_preagg_try_part((SiftAggPreagg *) p_0, (const SiftPartDesc *) p_1, (const SiftColSchema *) p_2, (*b_0)))); }
SiftStatus sift_pg_f2store_ntids(void *p_0, void *p_1, void *p_2, uint64 *u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = ((SiftAggChunkFn) p_0)(p_1, (const SiftTidBridge **) p_2), (*u_0) = (*b_0) ? (*(const SiftTidBridge **) p_2)->ntids : 0)); }
SiftStatus sift_pg_f2store_agg_derive_batch(void *p_0, void *p_1, void *p_2, void *p_3, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_derive_batch((SiftAggGroup *) p_0, (SiftAggDerived *) p_1, s_1, (SiftBatchSel *) p_2, (SiftVec **) p_3)); }
SiftStatus sift_pg_f2store_agg_vet_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_vet_end((SiftAggVet *) p_0)); }
SiftStatus sift_pg_f2store_agg_group_update(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_group_update((SiftAggGroup *) p_0, (SiftBatchSel *) p_1, (SiftVec **) p_2, (SiftVec **) p_3)); }
SiftStatus sift_pg_f2store_agg_pipe_run(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pipe_run((SiftAggPipe *) p_0, (SiftVec **) p_1, (SiftBatchSel *) p_2)); }
SiftStatus sift_pg_f2store_sift_agg_batch_fn(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, SiftErrBuf *err) { SIFT_LEAF_TRY(((SiftAggBatchFn) p_0)(p_1, (SiftBatchSel *) p_2, (SiftVec **) p_3, (SiftVec **) p_4)); }
SiftStatus sift_pg_f2store_agg_star_scan_end(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_star_scan_end((SiftAggStarRun *) p_0, (SiftAggPipe *) p_1)); }
SiftStatus sift_pg_f2store_agg_test_wait(SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_test_wait()); }
SiftStatus sift_pg_f2store_agg_preagg_attach(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_attach((SiftAggPreagg *) p_0, (Relation) p_1, (Relation) p_2)); }
SiftStatus sift_pg_f2store_agg_preagg_set_group(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_preagg_set_group((SiftAggPreagg *) p_0, (SiftAggGroup *) p_1)); }
SiftStatus sift_pg_f2store_agg_par_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_par_end((struct SiftAggParScan *) p_0)); }
SiftStatus sift_pg_f2store_agg_pinrun_end(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_pinrun_end((struct SiftAggPinRun *) p_0)); }
SiftStatus sift_pg_f2store_pin_win_drain(void *p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_pin_win_drain((SiftPinWin *) p_0, (uint64 *) p_1, (uint64 *) p_2, (uint64 *) p_3)); }
SiftStatus sift_pg_f2store_index_rescan(void *p_0, void *p_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(index_rescan((IndexScanDesc) p_0, (ScanKey) p_1, s_1, NULL, 0)); }
SiftStatus sift_pg_f2store_f2_scan_sink(void *p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_scan_sink((IndexScanDesc) p_0, sift_f2_agg_sink, p_1, (const int *) p_2, s_1)); }
SiftStatus sift_pg_f2store_f2_scan_morsel(void *p_0, void *p_1, uint64 u_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_scan_morsel((IndexScanDesc) p_0, (const SiftParPartRef *) p_1, (uint32) u_0, (uint32) s_1)); }
SiftStatus sift_pg_f2store_vx_affine_check(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_vx_affine_check((const SiftAggSpec *) p_0, (const SiftVec *) p_1, (SiftBatchSel *) p_2)); }
SiftStatus sift_pg_f2store_agg_preagg_begin(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, SiftErrBuf *err) { SIFT_LEAF_TRY((*p_0) = sift_agg_preagg_begin((const SiftAggSpec *) (*p_0), (SiftAggGroup *) p_1, (const int *) p_2, (SiftAggVet *) p_3, (AggVisMap *) p_4, (SiftAggScanStats *) p_5), ((*p_0) && p_6) ? sift_agg_preagg_set_star((SiftAggPreagg *) (*p_0), (SiftAggStarRun *) p_6) : (void) 0); }
SiftStatus sift_pg_f2store_agg_preagg_index_cover(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_7, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_agg_preagg_index_cover((SiftAggPreagg *) (*p_0), (Relation) p_1, (Relation) p_2, (Snapshot) p_3, (const SiftScopeRouter *) p_4, (ScanKey) p_5, s_1, (const uint64 **) p_6, (int *) p_7))); }
SiftStatus sift_pg_f2store_agg_par_begin(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_7, void *p_8, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_par_begin((const SiftAggSpec *) (*p_0), (SiftAggGroup *) p_1, (SiftAggRows *) p_2, (SiftAggScanStats *) p_3, (const int *) p_4, (Relation) p_5, (Snapshot) p_6, (bool (*) (void *, const SiftPartDesc *)) p_7, p_8))); }
SiftStatus sift_pg_f2store_agg_pin_begin(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, void *p_6, void *p_7, void *p_8, void *p_9, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_pin_begin((const SiftAggSpec *) (*p_0), (SiftAggGroup *) p_1, (SiftAggScanStats *) p_3, (const int *) p_4, (Relation) p_5, (Snapshot) p_6, (bool (*) (void *, const SiftPartDesc *)) p_7, p_8, (SiftAggPipe *) p_2, (const SiftAggPinCol *) p_9, s_1))); }
SiftStatus sift_pg_f2store_pin_win_json(void **p_0, void *p_5, void *p_6, void *p_7, void *p_8, void *p_9, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_pin_win_json((Relation) p_5, (Snapshot) p_6, (const int *) p_9, s_1, (const SiftColDef *) (*p_0), (bool (*) (void *, const SiftPartDesc *)) p_7, p_8))); }
SiftStatus sift_pg_f2store_agg_par_window(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_par_window((struct SiftAggParScan *) (*p_0)))); }
SiftStatus sift_pg_f2store_agg_pinrun_window(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_agg_pinrun_window((struct SiftAggPinRun *) (*p_0)))); }
SiftStatus sift_pg_f2store_stage_has_pending(void *p_0, void *p_1, void *p_2, void *p_3, void **p_4, void **p_5, int32 s_1, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		(!RecoveryInProgress() && sift_stage_has_pending((Relation) p_2)) ? sift_stage_flush((Relation) p_2) : (void) 0, sift_meta_plan_cache_begin();
		PG_TRY();
		{
			(*p_4) = (void *) sift_plan_hydrated_get((Relation) p_2, CurrentMemoryContext), sift_agg_vis_fence(&((AggScan *) p_0)->vis, (Relation) p_2, (Snapshot) p_3, sift_agg_vis_ask_index_ver(&((AggScan *) p_0)->vet, (Relation) p_2)), (*p_5) = sift_index_beginscan((Relation) p_1, (Relation) p_2, (Snapshot) p_3, s_1);
		}
		PG_FINALLY();
		{
			sift_meta_plan_cache_end();
		}
		PG_END_TRY();
	);
}
SiftStatus sift_pg_f2store_col_key_preds(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, uint32 w_1, uint32 w_2, int32 s_1, int32 s_2, int32 s_3, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_col_key_preds(&(ScanKeyData) {.sk_flags = s_1, .sk_attno = (AttrNumber) s_2, .sk_strategy = s_3, .sk_subtype = (Oid) w_1, .sk_collation = (Oid) w_2, .sk_argument = (Datum) u_0}, 1, &(ColKeys) {.defs = ((const SiftColSchema *) p_0)->cols, .ndefs = ((const SiftColSchema *) p_0)->ncols, .first = (const int *) p_1, .idesc = (TupleDesc) p_2}, (SiftColPred *) p_3))); }
SiftStatus sift_pg_f2store_col_or_consts(void **p_0, void **p_1, uint32 *w_0, uint32 *w_1, uint32 *w_2, int32 *s_0, int32 *s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		Oid			opno = InvalidOid;
		const Var  *v = sift_col_or_consts((const Node *) (*p_0), &opno, (Datum **) p_1, s_1);
		(v && (*s_1) > 0) ? ({ void * result_p0 = (*p_0); void * result_p1 = (*p_1); uint32 result_w0 = opno; uint32 result_w1 = v->vartype; uint32 result_w2 = (uint32) v->varattno; int32 result_s0 = 0; int32 result_s1 = (*s_1); bool result_b0 = true; (*b_0) = result_b0; (*p_0) = result_p0; (*p_1) = result_p1; (*s_0) = result_s0; (*s_1) = result_s1; (*w_0) = result_w0; (*w_1) = result_w1; (*w_2) = result_w2; (void) 0; }) : ({ (*b_0) = 0; (*p_0) = 0; (*p_1) = 0; (*s_0) = 0; (*s_1) = 0; (*w_0) = 0; (*w_1) = 0; (*w_2) = 0; (void) 0; });
	);
}
SiftStatus sift_pg_f2store_agg_ranges_of(void *p_0, void *p_1, void *p_2, void *p_3, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_agg_ranges_of(CurrentMemoryContext, (const Node *) p_0, SIFT_AGG_BQ_RELID, (ParamListInfo) p_1, (SiftAggInput *) p_2, (SiftAggRangeSet *) p_3) && ((SiftAggRangeSet *) p_3)->nranges > 0)); }
SiftStatus sift_pg_f2store_agg_star_attr_pushes(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*s_1) = sift_agg_star_attr_pushes((const SiftAggStarRun *) p_0, (int *) p_1, (const SiftAggXDim **) p_2, (const SiftStarDim **) p_3, (int *) p_4, (SiftStarPush *) p_5))); }
SiftStatus sift_pg_f2store_f2_agg_eval_const_or_runtime(void *p_0, void *p_1, uint64 *u_0, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2_agg_eval_const_or_runtime((const SiftAggSpec *) p_0, (const Node *) p_1, (Datum *) u_0, b_1))); }
SiftStatus sift_pg_f2store_f2_store_part_phys(void **p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_store_part_phys((const SiftF2Store *) p_1, ((const SiftF2Store *) p_1)->host->build_col_map((const SiftF2Store *) p_1, (Relation) (*p_0), (SiftPart *) p_2, CurrentMemoryContext), CurrentMemoryContext))); }
SiftStatus sift_pg_f2store_plan_cache_get_plan(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_plan_cache_get_plan((Relation) (*p_0)))); }
SiftStatus sift_pg_f2store_plan_tail_stats(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_plan_tail_stats((Relation) p_0, (const SiftPlanSnapshot **) p_1, (MemoryContext) p_2).has_l0)); }
SiftStatus sift_pg_f2store_plan_card_built(void *p_0, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_plan_card_built((const SiftPlanSnapshot *) p_0, w_1))); }
SiftStatus sift_pg_f2store_plan_card_get(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_plan_card_get((const SiftPlanSnapshot *) (*p_0)))); }
SiftStatus sift_pg_f2store_plan_card_put(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_plan_card_put((const SiftPlanSnapshot *) p_0, (SiftCardStatsView *) p_1, (MemoryContext) p_2, w_1, (const SiftPlanCardPart *) p_3, s_1)); }
SiftStatus sift_pg_f2store_part_set_read_page(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_part_set_read_page((SiftPart *) p_0, MemoryContextAllocZero((MemoryContext) p_1, sizeof(SiftPartReadPage)), 0)); }
SiftStatus sift_pg_f2store_f2_store_scan_open(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_f2_store_scan_open((const SiftStoreScanOpts *) (*p_0)))); }
SiftStatus sift_pg_f2store_f2_store_scan_next_run(void **p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_f2_store_scan_next_run((SiftStoreScan *) (*p_0), b_0))); }
SiftStatus sift_pg_f2store_f2_store_part_next(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2_store_part_next((SiftStorePart *) p_0, (SiftF2Batch *) p_1))); }
SiftStatus sift_pg_f2store_f2_store_scan_morsel_begin(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_store_scan_morsel_begin((SiftStoreScan *) p_0, (const uint64 *) p_1)); }
SiftStatus sift_pg_f2store_f2_store_scan_morsel(void *p_0, void *p_1, void *p_2, void *p_3, uint32 w_1, uint32 w_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_store_scan_morsel((SiftStoreScan *) p_0, (const SiftParPartRef *) p_1, w_1, w_2, (SiftF2Sink) p_2, p_3)); }
SiftStatus sift_pg_f2store_f2_store_scan_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_store_scan_close((SiftStoreScan *) p_0)); }
SiftStatus sift_pg_f2store_struct_epoch_hold(void *p_0, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) sift_struct_epoch_hold((Relation) p_0, ((EState *) p_2)->es_query_cxt)); }
SiftStatus sift_pg_f2store_agg_vexpr_filter(void *p_0, void *p_1, void *p_2, void *p_3, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = (uint64) sift_agg_vexpr_filter((SiftVexprCtx *) p_0, (const SiftAggVexpr *) p_1, (const SiftAggBatch *) p_2, (uint64 *) p_3))); }
SiftStatus sift_pg_f2store_es_query_cxt(void **p_0, void **p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({ void * result_p0 = ((EState *) (*p_0))->es_query_cxt; void * result_p1 = ((EState *) (*p_0))->es_snapshot; void * result_p2 = ((EState *) (*p_0))->es_param_list_info; (*p_0) = result_p0; (*p_1) = result_p1; (*p_2) = result_p2; (void) 0; }))); }
SiftStatus sift_pg_f2store_f2_tid_set(void *p_0, void *p_1, void *p_2, uint64 u_0, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(
		ItemPointerData tid;
		sift_f2_tid_set(&tid, u_0), (*b_0) = table_tuple_fetch_row_version((Relation) p_0, &tid, (Snapshot) p_1, (TupleTableSlot *) p_2);
	);
}
SiftStatus sift_pg_f2store_tourn_run(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tourn_run((SiftTournament *) p_0, (const SiftTournOps *) p_1, p_2)); }
SiftStatus sift_pg_f2store_part_has_col_delta(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_part_has_col_delta((Relation) p_0, (const SiftPartitionEntry *) p_1))); }
SiftStatus sift_pg_f2store_part_tail_read(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_part_tail_read((Relation) p_0, (const SiftPartitionEntry *) p_1, (SiftPartTailView *) p_2)); }
SiftStatus sift_pg_f2store_tourn_page_frontier(void *p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_tourn_page_frontier((SiftTournament *) p_0, w_1)); }
SiftStatus sift_pg_f2store_tourn_push(void *p_0, void *p_1, void *p_2, uint32 w_1, uint32 w_2, uint32 w_3, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_tourn_push((SiftTournament *) p_0, (SiftTournKind) s_1, w_1, w_2, w_3, (const SiftTournBound *) p_1, (const SiftTournBound *) p_2))); }
SiftStatus sift_pg_f2store_tourn_offer(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_tourn_offer((SiftTournament *) p_0, (const SiftTopNWinRow *) p_1))); }
SiftStatus sift_pg_f2store_agg_input_bind(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_input_bind((SiftAggInput *) p_0, (EState *) p_1)); }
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
 void *result = NULL;
 SiftStatus st;
 SIFT_HOST_TRY(err, st) {
  MemoryContext old = cx ? MemoryContextSwitchTo(cx) : CurrentMemoryContext;
  result = sift_part_read_section(rel, part, tag, len_out);
  if (cx) MemoryContextSwitchTo(old);
 }
 SIFT_HOST_CATCH();
 if (st != SIFT_STATUS_OK) *len_out = 0;
 return st == SIFT_STATUS_OK ? result : NULL;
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
