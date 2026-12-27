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

/*
 * host_pg/f2_agg_pg_preagg_scan.c - Thin SIFT_HOST_TRY-guarded PG C-API leaf
 * dispatcher and external C trampolines for F2E, Preagg, Map, Stats, and Scan.
 */
/* check-memory: allow-allocs leaf primitives follow caller MemoryContext */
extern void sift_pg_pp_note_stat_impl(int which);
extern uint64 sift_rs_f2_gf_load_cols(void *ctx, uint32 g, const int *cols, int ncols);
extern bool sift_rs_f2_gf_load_whole(void *ctx, uint32 g, bool dense, uint64 *bytes);
extern bool sift_rs_f2_gf_eval(void *ctx, uint32 g, int slot, uint32 nrows, uint64 *active, uint32 *nactive);
extern uint32 sift_rs_f2_gf_chunk_len(void *ctx, uint32 g, int col);
extern bool sift_rs_f2_gf_runnable(void *ctx, uint32 g, int slot);
static SiftCacheKind leaf_b_colstat_cache;
static Size leaf_b_card_shm_bytes;
static void leaf_b_card_shm_init(SIFT_DSM_INIT_ARGS) { memset(ptr, 0, leaf_b_card_shm_bytes); }
typedef struct GranuleFilter {
	Relation	rel;
	F2Scan	   *s;
	SiftLazyGranule *lg;
	const SiftGranuleView *v;
	const PartPreds *pp;
	const bool *exceptions;
	bool	   *decided;
	instr_time	t0;
} GranuleFilter;
static double gf_now_ns(void *ctx) {
	instr_time	t;
	INSTR_TIME_SET_CURRENT(t);
	INSTR_TIME_SUBTRACT(t, ((GranuleFilter *) ctx)->t0);
	return (double) INSTR_TIME_GET_NANOSEC(t);
}
const SiftLfOps sift_f2_granule_filter_ops = {sift_rs_f2_gf_load_cols, sift_rs_f2_gf_load_whole, sift_rs_f2_gf_eval, gf_now_ns, sift_rs_f2_gf_chunk_len, sift_rs_f2_gf_runnable};
uint32 sift_f2_filter_chunks(Relation rel, F2Scan *s, uint32 g, SiftLazyGranule *lg, const SiftGranuleView *v, const PartPreds *pp, const bool *exceptions, bool *decided, uint64 *active) {
	GranuleFilter gf = {.rel = rel, .s = s, .lg = lg, .v = v, .pp = pp, .exceptions = exceptions, .decided = decided};
	INSTR_TIME_SET_CURRENT(gf.t0);
	return (s->lf.ctx = &gf, sift_lf_granule(&s->lf, g, lg->gd.nrows, active).n_active);
}
typedef struct MapOnlyGranule {
	uint64		part_gen;
	uint32		g;
} MapOnlyGranule;
typedef struct PPWalkCtx {
	void		(*mark_cov) (void *, size_t, int);
	void		(*add_rel) (void *, size_t, Oid);
	void	   *state;
	size_t		level;
	bool		record_covered;
} PPWalkCtx;
typedef struct LateJexprMutCtx {
	int			(*slot_raising) (const void *, int);
	Expr	   *(*make_expr) (const void *, int);
	const void *arg;
	const int  *rslot;
} LateJexprMutCtx;
static bool leaf_b_skip_other_gran(void *arg, const SiftF2GranOffer *o) { return !o->desc || o->desc->part_gen != ((const MapOnlyGranule *) arg)->part_gen || o->g != ((const MapOnlyGranule *) arg)->g; }
static bool leaf_b_reads_attno_walk(Node *n, void *attno) { return n && ((IsA(n, Var) && ((const Var *) n)->varattno == *(const int *) attno) || expression_tree_walker(n, leaf_b_reads_attno_walk, attno)); }
static void leaf_b_pp_walk_q(const Query *q, PPWalkCtx *c);
static bool leaf_b_pp_walk_sub(Node *n, void *arg) {
	if (!n)
		return false;
	sift_pg_pp_note_stat_impl(1);
	if (IsA(n, SubLink))
		return (((const SubLink *) n)->subselect && IsA(((const SubLink *) n)->subselect, Query)
					? leaf_b_pp_walk_q((const Query *) ((const SubLink *) n)->subselect, arg)
					: (void) 0,
				expression_tree_walker(((const SubLink *) n)->testexpr, leaf_b_pp_walk_sub, arg));
	return IsA(n, Query) ? (leaf_b_pp_walk_q((const Query *) n, arg), false) : expression_tree_walker(n, leaf_b_pp_walk_sub, arg);
}
static void leaf_b_pp_walk_q(const Query *q, PPWalkCtx *c) {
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
static Node * leaf_b_late_jexpr_mut(Node *n, const LateJexprMutCtx *ctx) {
	if (!n)
		return NULL;
	if (IsA(n, Var)) {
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
#include "postgres/ffi.h"

static inline F2CardView *
sift_f2_card_view_alloc(uint32 ncols, uint32 nparts, uint32 nsample, MemoryContext card_cx, Oid relid)
{
	char	   *base = palloc0(sift_f2_card_view_size(ncols, nparts, nsample));
	F2CardView *fv = (F2CardView *) base;
	SiftCardStatsView *v = &fv->view;
	Size		off = MAXALIGN(sizeof(F2CardView));

	v->cols = (SiftColCardStats *) (base + off);
	off += MAXALIGN(ncols * sizeof(SiftColCardStats));
	v->parts = (SiftCardPartition *) (base + off);
	off += MAXALIGN(nparts * sizeof(SiftCardPartition));
	v->sample = (SiftSampleGranule *) (base + off);
	off += MAXALIGN(nsample * sizeof(SiftSampleGranule));
	fv->col_loaded = (uint8 *) (base + off);
	off += MAXALIGN(ncols);
	fv->col_zones = (const SiftCardZone **) (base + off);
	v->col_zones = fv->col_zones;
	v->ensure_col = sift_f2_card_ensure_col;
	fv->cx = card_cx;
	fv->relid = relid;
	return fv;
}
static inline double sift_derived_part_share(const SiftDerivedRecord *record) { return (double) sift_derived_granule_span(record) / (double) Max(record->part.ngranules, 1); }
static inline bool sift_derived_meta_has_dir(const SiftColMetaPageData *meta) { return (meta->common.compat_flags & (SIFT_F21_PREAGG_GRANULE_DIR | SIFT_F23_DERIVED_DIR_V3 | SIFT_F25_DERIVED_EPOCH_TREE)) != 0; }
static inline void sift_plan_part_anchor(const SiftPlanPartList *pl, uint64 *first_gen, BlockNumber *first_blk, uint32 *total_parts) {
	if (pl->nparts > 0 && *first_blk == InvalidBlockNumber) {
		*first_gen = pl->parts[0].part_gen;
		*first_blk = pl->parts[0].header_blk;
	}
	*total_parts += (uint32) pl->nparts;
}
SiftStatus sift_pg_f2store_agg_vis_map(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		(void) (*m = (AggVisMap) {.cx = (MemoryContext) p_1, .vmbuf = InvalidBuffer});
	); }
SiftStatus sift_pg_f2store_vis_f2_begin(void *p_0, void *p_1, void *p_2, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		(m->fenced = true, m->mvcc = IsMVCCSnapshot((Snapshot) p_2), sift_vis_f2_begin(&m->guard, (Relation) p_1, u_0));
	); }
SiftStatus sift_pg_f2store_heap(void **p_0, void **p_1, void **p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(SiftAggVet *v = (SiftAggVet *) (*p_0); (void) (({
					  void *result_p0 = v->heap;
					  void *result_p1 = v->snap;
					  void *result_p2 = CurrentMemoryContext;
					  (*p_0) = result_p0;
					  (*p_1) = result_p1;
					  (*p_2) = result_p2;
					  (void) 0;
				  }));
	); }
SiftStatus sift_pg_f2store_sparse(void *p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		(void) (m->sparse = b_0);
	); }
SiftStatus sift_pg_f2store_vis_part_inserts_settled(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggVet *v = (SiftAggVet *) p_0;
		(void) ((*b_0) = p_1 && sift_vis_part_inserts_settled((const SiftPartDesc *) p_1, v->heard_xmin));
	); }
SiftStatus sift_pg_f2store_vis_f2_desc(void *p_0, void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		(void) ((*b_0) = (m->fenced && (!p_1 || m->guard.part_gen != ((const SiftPartDesc *) p_1)->part_gen)) ? (sift_vis_f2_desc(&m->guard, (const SiftPartDesc *) p_1), true) : false);
	); }
SiftStatus sift_pg_f2store_vis_f2_current(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		(void) ((*b_0) = m->fenced && m->mvcc && sift_vis_f2_current(&m->guard));
	); }
SiftStatus sift_pg_f2store_col_deletes_heard(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggVet *v = (SiftAggVet *) p_0;
		{
			((sift_col_ops((Relation) p_1)->deletes_heard && sift_col_ops((Relation) p_1)->deletes_heard((Relation) p_1, v->heap, v->snap))) ? (void) (v->heard_xmin = sift_vis_snap_xmin(v->snap)) : (void) 0;
			(void) 0;
		}
	); }
SiftStatus sift_pg_f2store_f2_deletes_heard_ver(void *p_0, void *p_1, uint64 *u_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggVet *v = (SiftAggVet *) p_0;
		{
			uint64		ver = 0;
			bool		hv = false;
			(sift_f2_deletes_heard_ver((Relation) p_1, v->heap, v->snap, &ver, &hv)) ? (void) (v->heard_xmin = sift_vis_snap_xmin(v->snap)) : (void) 0;
			(void) ((*u_0) = hv ? ver : sift_vis_f2_manifest_now((Relation) p_1));
		}
	); }
SiftStatus sift_pg_f2store_vis_f2_current_100_9(void *p_0, void *p_1, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggVet *v = (SiftAggVet *) p_0;
		(void) ((*b_0) = IsMVCCSnapshot(v->snap) && VM_ALL_VISIBLE(v->heap, (BlockNumber) w_1, &v->vmbuf) && sift_vis_f2_current((SiftVisF2Guard *) p_1));
	); }
SiftStatus sift_pg_f2store_agg_vet_fetch(void *p_0, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		SiftAggVet *v = (SiftAggVet *) p_0;
		(void) ((*b_0) = sift_agg_vet_fetch(v, u_0));
	); }
SiftStatus sift_pg_f2store_visibilitymap_get_status(void *p_0, void *p_1, uint32 w_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		(void) ((*b_0) = (visibilitymap_get_status((Relation) p_1, (BlockNumber) w_1, &m->vmbuf) & VISIBILITYMAP_ALL_VISIBLE) != 0);
	); }
SiftStatus sift_pg_f2store_vm_dirty_build(void *p_0, void *p_1, uint32 w_1, uint32 w_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		{
			if (!m->built) {
				MemoryContext old = MemoryContextSwitchTo(m->cx);
				sift_vm_dirty_build(&m->dirty, (Relation) p_1);
				MemoryContextSwitchTo(old);
				m->built = true;
			}
			(*b_0) = !sift_vm_dirty_overlaps(&m->dirty, (BlockNumber) w_1, (BlockNumber) w_2);
		}
	); }
SiftStatus sift_pg_f2store_vm_dirty_free(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		AggVisMap  *m = (AggVisMap *) p_0;

		BufferIsValid(m->vmbuf) ? (ReleaseBuffer(m->vmbuf), m->vmbuf = InvalidBuffer) : 0, m->built ? (sift_vm_dirty_free(&m->dirty), (void) (m->built = false)) : (void) 0;
	); }
SiftStatus sift_pg_f2store_sparse_100_14(void **p_0, bool *b_0, bool *b_1, bool *b_2, bool *b_3, SiftErrBuf *err) {
	SIFT_LEAF_TRY(AggVisMap *m = (AggVisMap *) (*p_0);

				  (void) (({
					  bool result_b0 = m->sparse;
					  bool result_b1 = m->guard.remapped;
					  bool result_b2 = m->fenced;
					  bool result_b3 = m->mvcc;
					  (*b_0) = result_b0;
					  (*b_1) = result_b1;
					  (*b_2) = result_b2;
					  (*b_3) = result_b3;
					  (*p_0) = 0;
					  (void) 0;
				  }));
	); }
SiftStatus sift_pg_f2store_cache_room(uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_cache_room((Size) u_0))); }
SiftStatus sift_pg_f2store_cache_register(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(leaf_b_colstat_cache =
					  (SiftCacheKind){"part column totals", (uint64 (*)(void *)) p_0, (bool (*)(void *)) p_1, NULL},
				  sift_cache_register(&leaf_b_colstat_cache));
}
SiftStatus sift_pg_f2store_cache_commit(bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_cache_commit())); }
SiftStatus sift_pg_f2store_agg_acc_combine(void *p_0, void *p_1, void *p_2, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_agg_acc_combine(group_acc_op(&((const SiftAggSpec *) p_0)->agg[s_0]),
									   sift_agg_nan_op(&((const SiftAggSpec *) p_0)->agg[s_0]),
									   &((SiftAggGroup *) p_1)->set[0].plain[s_0], (const AggAcc *) p_2));
}
SiftStatus sift_pg_f2store_live(void **p_0, void **p_1, void **p_2, uint64 *u_0, int32 *s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = (void *) ((const SiftF2Batch *) (*p_0))->live;
		void *result_p1 = (*s_0) >= 0 ? (void *) ((const SiftF2Batch *) (*p_0))->views[(*s_0)].i : NULL;
		void *result_p2 = (*s_0) >= 0 ? (void *) ((const SiftF2Batch *) (*p_0))->views[(*s_0)].isnull : NULL;
		uint64 result_u0 =
			((const SiftF2Batch *) (*p_0))->part ? ((const SiftF2Batch *) (*p_0))->part->part_gen : 0;
		int32 result_s0 = ((const SiftF2Batch *) (*p_0))->n;
		bool result_b0 = ((const SiftF2Batch *) (*p_0))->part != NULL;
		(*b_0) = result_b0;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(*s_0) = result_s0;
		(*u_0) = result_u0;
		(void) 0;
	})));
}
SiftStatus
sift_pg_f2store_col_meta_read_tail_inline(void *p_0, void **p_1, void *p_2, uint64 u_0, uint64 *u_1, uint64 *u_2,
										  uint64 *u_3, uint64 *u_4, uint64 *u_5, uint64 *u_6, uint32 *w_0,
										  uint32 *w_1, uint32 *w_2, int32 *s_1, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		const SiftColMetaPageData m = sift_col_meta_read_tail_inline((Relation) p_0, (SiftPartitionEntry **) p_1, s_1, (char *) p_2, (Size) u_0, (Size *) u_1);
		(*u_2) = m.common.compat_flags, (*u_3) = m.manifest_version, (*u_4) = m.total_rows, (*u_5) = m.total_dead, (*u_6) = m.total_bytes, (*w_0) = m.common.format_minor, (*w_1) = m.nscopes, (*w_2) = m.npartitions;
	); }
SiftStatus sift_pg_f2store_col_meta_read_tail(void *p_0, void *p_2, uint64 u_0, uint64 *u_1, uint64 *u_2, uint64 *u_3, uint64 *u_4, uint64 *u_5, uint64 *u_6, uint32 *w_0, uint32 *w_1, uint32 *w_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftColMetaPageData m = sift_col_meta_read_tail((Relation) p_0, (char *) p_2, (Size) u_0, (Size *) u_1);
		(*u_2) = m.common.compat_flags, (*u_3) = m.manifest_version, (*u_4) = m.total_rows, (*u_5) = m.total_dead, (*u_6) = m.total_bytes, (*w_0) = m.common.format_minor, (*w_1) = m.nscopes, (*w_2) = m.npartitions;
	); }
SiftStatus sift_pg_f2store_col_meta_read_inline(void *p_0, void **p_1, uint64 *u_2, uint64 *u_3, uint64 *u_4, uint64 *u_5, uint64 *u_6, uint32 *w_0, uint32 *w_1, uint32 *w_2, int32 *s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const SiftColMetaPageData m = sift_col_meta_read_inline((Relation) p_0, (SiftPartitionEntry **) p_1, s_1);
		(*u_2) = m.common.compat_flags, (*u_3) = m.manifest_version, (*u_4) = m.total_rows, (*u_5) = m.total_dead, (*u_6) = m.total_bytes, (*w_0) = m.common.format_minor, (*w_1) = m.nscopes, (*w_2) = m.npartitions;
	); }
SiftStatus sift_pg_f2store_partitions(void **p_0, void **p_1, uint64 *u_0, uint64 *u_1, uint64 *u_2, uint64 *u_3, int32 *s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (({
		void *result_p0 = (void *) ((const SiftPlanSnapshot *) (*p_0))->partitions;
		void *result_p1 = (void *) ((const SiftPlanSnapshot *) (*p_0))->partlists;
		uint64 result_u0 = ((const SiftPlanSnapshot *) (*p_0))->manifest_version;
		uint64 result_u1 = ((const SiftPlanSnapshot *) (*p_0))->total_rows;
		uint64 result_u2 = ((const SiftPlanSnapshot *) (*p_0))->total_dead;
		uint64 result_u3 = ((const SiftPlanSnapshot *) (*p_0))->total_bytes;
		int32 result_s0 = ((const SiftPlanSnapshot *) (*p_0))->npartitions;
		bool result_b0 = ((const SiftPlanSnapshot *) (*p_0))->slabs_in_memory;
		(*b_0) = result_b0;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*s_0) = result_s0;
		(*u_0) = result_u0;
		(*u_1) = result_u1;
		(*u_2) = result_u2;
		(*u_3) = result_u3;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_f2_card_view_alloc(void **p_0, void *p_1, uint32 w_1, uint32 w_2, uint32 w_3, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = sift_f2_card_view_alloc(w_1, w_2, w_3, (MemoryContext) p_1,
														   RelationGetRelid((Relation) (*p_0)))));
}
SiftStatus
sift_pg_f2store_view(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7,
					 uint64 *u_0, uint64 *u_1, uint64 *u_2, uint64 *u_3, uint32 *w_0, uint32 *w_1, uint32 *w_2,
					 uint32 *w_3, uint32 *w_4, uint32 *w_5, int32 *s_0, int32 *s_1, int32 *s_2, bool *b_0,
					 bool *b_1, bool *b_2, bool *b_3, bool *b_4, SiftErrBuf *err)
{
	SIFT_LEAF_TRY(
		F2CardView *fv = (F2CardView *) (*p_0);
		SiftCardStatsView *v = &fv->view;
		(*b_0) ? (void) (({
			void *result_p0 = v;
			void *result_p1 = (void *) v->cols;
			void *result_p2 = (void *) v->parts;
			void *result_p3 = (void *) v->sample;
			void *result_p4 = fv->joints;
			void *result_p5 = fv->col_loaded;
			void *result_p6 = (void *) fv->col_zones;
			void *result_p7 = &fv->shm_key;
			uint64 result_u0 = v->total_live_rows;
			uint64 result_u1 = v->total_granules;
			uint64 result_u2 = v->total_bytes;
			uint64 result_u3 = fv->represented_rows;
			uint32 result_w0 = v->ncols;
			uint32 result_w1 = v->nparts;
			uint32 result_w2 = v->nfiles;
			uint32 result_w3 = v->n_sample;
			uint32 result_w4 = fv->nchosen;
			uint32 result_w5 = fv->granules;
			int32 result_s0 = (int32) fv->stride;
			int32 result_s1 = (int32) v->n_joints;
			bool result_b0 = fv->all_parts;
			(*b_0) = result_b0;
			(*b_1) = 0;
			(*b_2) = 0;
			(*b_3) = 0;
			(*b_4) = 0;
			(*p_0) = result_p0;
			(*p_1) = result_p1;
			(*p_2) = result_p2;
			(*p_3) = result_p3;
			(*p_4) = result_p4;
			(*p_5) = result_p5;
			(*p_6) = result_p6;
			(*p_7) = result_p7;
			(*s_0) = result_s0;
			(*s_1) = result_s1;
			(*s_2) = 0;
			(*u_0) = result_u0;
			(*u_1) = result_u1;
			(*u_2) = result_u2;
			(*u_3) = result_u3;
			(*w_0) = result_w0;
			(*w_1) = result_w1;
			(*w_2) = result_w2;
			(*w_3) = result_w3;
			(*w_4) = result_w4;
			(*w_5) = result_w5;
			(void) 0;
		}))
			   : (fv->is_table = (*b_1), fv->all_parts = (*b_2), fv->needs_chosen = (*w_4) > 0,
				  fv->has_shm_key = (*b_3), fv->shm_key = (*b_3) ? *(const CardShmKey *) (*p_1) : fv->shm_key,
				  fv->nchosen = (*w_4), fv->granules = (*w_5), fv->stride = (uint32) (*s_0),
				  fv->live = v->total_live_rows = (*u_0), fv->represented_rows = (*u_3), v->total_granules = (*u_1),
				  v->total_bytes = (*u_2), v->ncols = (*w_1), v->nparts = (*w_2), v->nfiles = (*w_3),
				  v->n_sample = (uint32) (*s_2), v->has_l0 = (*b_4), v->n_joints = (uint32) (*s_1),
				  (void) (v->joints = v->n_joints > 0 ? fv->joints : v->joints));
	); }
SiftStatus sift_pg_f2store_f24_ext_write_allowed(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f24_ext_write_allowed() && !RecoveryInProgress() &&
								   !sift_am_is_derived(sift_derived_kind(((Relation) p_0)->rd_rel->relam))));
}
SiftStatus sift_pg_f2store_struct_read_begin(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation rel = (Relation) (*p_0);
		SiftStructRead rd;
		SiftPartitionEntry *ents = NULL;
		int nents = 0;
		SiftColMetaPageData m = {0};
		SiftPlanSnapshot *lp = palloc0(sizeof(SiftPlanSnapshot));
		SiftPlanPartList *pl = palloc0(sizeof(SiftPlanPartList));
		bool have = false;
		sift_struct_read_begin(rel, &rd);
		PG_TRY();
		{
			m = sift_col_meta_read_inline(rel, &ents, &nents);
			(m.nscopes == 0 && m.npartitions == 1 && nents == 1 && ents && m.total_rows > m.total_dead &&
			 ents[0].nparts >= 4)
				? (pl->part_id = ents[0].part_id, pl->manifest_gen = ents[0].manifest_gen,
				   pl->parts = sift_manifest_read_parts(rel, &ents[0], &pl->nparts),
				   (void) (have = pl->nparts >= 4))
				: (void) 0;
		} PG_FINALLY();
		{
			sift_struct_read_end(&rd);
		} PG_END_TRY();
		have ? (void) (*lp = (SiftPlanSnapshot){.locator = rel->rd_locator,
												.manifest_version = m.manifest_version,
												.total_rows = m.total_rows,
												.total_dead = m.total_dead,
												.total_bytes = m.total_bytes,
												.npartitions = 1,
												.partitions = ents,
												.partlists = pl,
												.cx = (MemoryContext) p_1})
			 : (void) 0;
		(*p_0) = have ? lp : NULL;
	); }
SiftStatus sift_pg_f2store_f2_card_build_full(void **p_0, void *p_1, void *p_2, uint32 *w_0, bool b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*p_0) = sift_f2_card_build_full((Relation) (*p_0), b_0, (const SiftPlanSnapshot *) p_1,
														   (MemoryContext) p_2, w_0)));
}
SiftStatus sift_pg_f2store_manifest_publish_lock(void *p_0, void *p_1, uint64 u_0, uint64 u_1, uint64 u_2, uint64 u_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		Relation	rel = (Relation) p_0;
		SiftManifestPublish pub = sift_manifest_publish_lock(rel, LW_EXCLUSIVE);
		volatile Buffer buf = InvalidBuffer;
		SiftXlog   *xbuf = palloc0(sizeof(*xbuf));
		uint32		holdoff = InterruptHoldoffCount;
		PG_TRY();
		{
			buf = sift_col_meta_lock(rel, SIFT_BUF_LOCK_EXCLUSIVE);
			const SiftColMetaPageData *cur = SIFT_COL_META(BufferGetPage(buf));
			if (cur->manifest_version == u_0 && cur->common.format_minor >= SIFT_F2_FMT_2_4 && sift_col_meta_base_size(cur) + (Size) u_1 <= SIFT_PAGE_PAYLOAD) {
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
	); }
SiftStatus sift_pg_f2store_dsm_attach(void **p_0, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		leaf_b_card_shm_bytes = (Size) u_0, (*b_0) = false,
		(void) ((*p_0) =
					(RecoveryInProgress() || RelationUsesLocalBuffers((Relation) (*p_0)))
						? NULL
						: sift_dsm_attach("pg_sift_f2_card_2", leaf_b_card_shm_bytes, leaf_b_card_shm_init, b_0,
										  "the Format 2.0 planner card summaries", "sift.shared_cache_kb", false)));
}
SiftStatus sift_pg_f2store_plan_part_anchor(void **p_0, uint64 *u_0, uint32 *w_0, uint32 *w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(uint32 tp = 0;
	uint64 fg = 0;
	BlockNumber fb = InvalidBlockNumber;
				  for (int i = 0; i < ((const SiftPlanSnapshot *) (*p_0))->npartitions; i++)
					  sift_plan_part_anchor(&((const SiftPlanSnapshot *) (*p_0))->partlists[i], &fg, &fb, &tp);
				  ({
					  uint64 result_u0 = fg;
					  uint32 result_w0 = fb;
					  uint32 result_w1 = tp;
					  (*p_0) = 0;
					  (*u_0) = result_u0;
					  (*w_0) = result_w0;
					  (*w_1) = result_w1;
					  (void) 0;
				  });
	); }
SiftStatus sift_pg_f2store_agg_card_leaf(void **p_0, void **p_1, void **p_2, uint32 *w_0, uint32 *w_1, int32 *s_0, int32 *s_1, int32 *s_2, bool *b_0, bool *b_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(*b_0)	 ? (void) (({
			uint32 result_w0 = ((const CardRel *) (*p_0))->schema_hash;
			int32 result_s0 = ((const CardRel *) (*p_0))->ncols;
			bool result_b0 = ((const CardRel *) (*p_0))->timed;
			(*b_0) = result_b0;
			(*b_1) = 0;
			(*p_0) = 0;
			(*p_1) = 0;
			(*p_2) = 0;
			(*s_0) = result_s0;
			(*s_1) = 0;
			(*s_2) = 0;
			(*w_0) = result_w0;
			(*w_1) = 0;
			(void) 0;
		}))
		: (*b_1) ? (void) ((*s_1) = -1, (*p_0) = (void *) ((const IndexOptInfo *) (*p_1))->indexkeys,
						   (*s_2) = ((const IndexOptInfo *) (*p_1))->ncolumns)
				 : ((*s_0) = sift_agg_card_leaf((const IndexOptInfo *) (*p_1), (*s_0)),
					(void) ((*p_0) = (*p_2) ? (void *) sift_card_col((const SiftCardStatsView *) (*p_2), (*w_1))
											: NULL)));
}
SiftStatus sift_pg_f2store_plan_cache_get(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_plan_cache_get((Relation) (*p_0), (MemoryContext) p_1))); }
SiftStatus sift_pg_f2store_f2_slab_view(void **p_0, void *p_1, void *p_2, void *p_3, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = (void *) sift_f2_slab_view((Relation) (*p_0), (SiftF2Store *) p_1,
													(const SiftPlanSnapshot *) p_2, (MemoryContext) p_3)));
}
SiftStatus sift_pg_f2store_part_section(void **p_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_part_section((const SiftPart *) (*p_0), (uint16) w_1))); }
SiftStatus sift_pg_f2store_part_read_section_bytes(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, uint64 u_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_part_read_section_bytes((Relation) p_0, (const SiftPart *) p_1,
											   (const SiftSecDirEntry *) p_2, u_0, u_1, p_3));
}
SiftStatus sift_pg_f2store_part_read_section(void **p_0, void *p_1, void *p_2, uint64 *u_0, uint32 w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		MemoryContext old = p_2 ? MemoryContextSwitchTo((MemoryContext) p_2) : CurrentMemoryContext;
		(*p_0) = sift_part_read_section((Relation) (*p_0), (const SiftPart *) p_1, (uint16) w_1, u_0), p_2 ? (void) MemoryContextSwitchTo(old) : (void) 0;
	); }
SiftStatus sift_pg_f2store_part_granule_dir(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_part_granule_dir((Relation) (*p_0), (const SiftPart *) p_1))); }
SiftStatus sift_pg_f2store_part_open_desc(void **p_0, void *p_1, uint32 w_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) ((*p_0) = (void *) sift_part_open_desc((Relation) (*p_0), (const SiftPartDesc *) p_1,
													  b_0 ? sift_derived_part_id((Relation) (*p_0)) : w_1)));
}
SiftStatus sift_pg_f2store_part_dict_load(void **p_0, void *p_1, uint32 w_1, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_part_dict_load((Relation) (*p_0), (const SiftPart *) p_1, s_0, (SiftDictKind) w_1))); }
SiftStatus sift_pg_f2store_f2_pin_zones(void **p_0, void *p_1, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_pin_zones((Relation) (*p_0), (SiftF2PartPin *) p_1, s_0))); }
SiftStatus sift_pg_f2store_f2_pin_range_zone(void **p_0, void **p_1, int64 *i_0, int64 *i_1, int64 *i_2, int64 *i_3, uint32 *w_0, uint32 *w_1, uint32 *w_2, int32 *s_0, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(const SiftRangeZone *rz = sift_f2_pin_range_zone((Relation) (*p_0), (SiftF2PartPin *) (*p_1),
																   (*w_1), (*s_0), (Oid) (*w_2));
		*b_0 = rz != NULL;
		*i_0 = rz ? rz->min[0] : 0;
		*i_1 = rz ? rz->min[1] : 0;
		*i_2 = rz ? rz->max[0] : 0;
		*i_3 = rz ? rz->max[1] : 0;
		*w_0 = rz ? rz->nvalues : 0;
		*p_0 = *p_1 = NULL;
		*s_0 = 0;
		*w_1 = *w_2 = 0;
	); }
SiftStatus sift_pg_f2store_f2_pin_hold(void **p_0, void **p_1, void **p_2, void **p_3, uint32 *w_1, int32 *s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(SiftF2PartPin *pin =
					  sift_f2_pin_hold(sift_f2_scan_pin((Relation) (*p_0), (const SiftPartDesc *) (*p_1), (*w_1)));
				  int nexc = 0; ({
					  void *result_p0 = pin;
					  void *result_p1 = (void *) pin->part;
					  void *result_p2 = (void *) pin->gdir;
					  void *result_p3 = (void *) ((*b_0) ? sift_f2_pin_exc((Relation) (*p_0), pin, &nexc) : NULL);
					  int32 result_s0 = nexc;
					  bool result_b0 = pin->col_map != NULL;
					  (*b_0) = result_b0;
					  (*p_0) = result_p0;
					  (*p_1) = result_p1;
					  (*p_2) = result_p2;
					  (*p_3) = result_p3;
					  (*s_0) = result_s0;
					  (*w_1) = 0;
					  (void) 0;
				  });
	); }
SiftStatus sift_pg_f2store_f2_pin_unhold(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_pin_unhold((SiftF2PartPin *) p_0)); }
SiftStatus sift_pg_f2store_f2_exc_has(void *p_0, uint32 w_1, int32 s_0, int32 s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_f2_exc_has((const SiftVariantExcSummary *) p_0, s_0, w_1, s_1))); }
SiftStatus sift_pg_f2store_l0_slab_rows(void *p_0, uint64 *u_0, uint32 w_1, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = sift_l0_slab_rows((Relation) p_0, (int32) s_0, (BlockNumber) w_1))); }
SiftStatus sift_pg_f2store_lazy_granule_open_desc(void **p_0, void **p_1, void **p_2, uint32 *w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(SiftLazyGranule lg; sift_lazy_granule_open_desc((Relation) (*p_0), (const SiftPart *) (*p_1),
																  (*w_1), (const SiftGranuleDesc *) (*p_2), &lg),
									  ({
										  void *result_p0 = lg.rec;
										  void *result_p1 = (void *) sift_granule_open_part(
																(Relation) (*p_0), (const SiftPart *) (*p_1),
																lg.rec, lg.gd.data_len, &lg.gd)
																.hdr;
										  (*p_0) = result_p0;
										  (*p_1) = result_p1;
										  (*p_2) = 0;
										  (*w_1) = 0;
										  (void) 0;
									  });
	); }
SiftStatus sift_pg_f2store_lazy_granule_load(void *p_0, void *p_1, void *p_2, uint64 *u_0, int32 *s_0, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*u_0) = sift_lazy_granule_load((Relation) p_0, (SiftLazyGranule *) p_1,
														  p_2 ? (const int *) p_2 : s_0, s_1)));
}
SiftStatus sift_pg_f2store_granule_tids(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, uint32 w_1, int32 s_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		sift_granule_tids((const SiftGranuleView *) p_0, (uint64 *) p_1),
		sift_cdi_map_remap_tids((const SiftColDeltaPartMap *) p_2, w_1, (uint64 *) p_1, s_0),
		(void) ((*b_0) = p_3 && sift_dv_mask64((const SiftDvGran *) p_3, (Snapshot) p_4, (uint64 *) p_5) > 0));
}
SiftStatus sift_pg_f2store_granule_strs(void *p_0, void *p_1, void *p_2, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_granule_strs((const SiftGranuleView *) p_0, s_0, (SiftStrCell *) p_1),
				  sift_granule_tags((const SiftGranuleView *) p_0, s_0, (uint8 *) p_2));
}
SiftStatus sift_pg_f2store_pdel_idx_has(void *p_0, uint64 u_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_pdel_idx_has((const SiftPendDelIndex *) p_0, u_0))); }
SiftStatus sift_pg_f2store_f2_decode_keyp(void **p_0, int32 s_1, int32 s_2, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_decode_keyp((const SiftGranuleView *) (*p_0), s_1, s_2))); }
SiftStatus sift_pg_f2store_f2_decode_view(void *p_0, void *p_1, void *p_2, void **p_3, int32 s_1, int32 s_2, int32 s_3, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(
		(void) (*(ColView *) (*p_3) = sift_f2_decode_view((const SiftColDef *) p_0, (const SiftGranuleView *) p_1,
														  s_1, s_2, b_0, (const uint16 *) p_2, s_3)));
}
SiftStatus sift_pg_f2store_f2_decode_payloads(void *p_0, void *p_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_decode_payloads((const SiftGranuleView *) p_0, s_1, (ColView *) p_1)); }
SiftStatus sift_pg_f2store_col_delta_patches_of(void *p_0, void *p_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_col_delta_patches_of((SiftColDeltaPatchIter *) p_0, (const SiftColDeltaGranMap *) p_1, (int16) s_1)); }
SiftStatus sift_pg_f2store_col_delta_patch_next(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_col_delta_patch_next((SiftColDeltaPatchIter *) (*p_0)))); }
SiftStatus sift_pg_f2store_par_part_entry(void *p_0, void *p_1, void *p_2, void *p_3, void *p_4, void *p_5, SiftErrBuf *err) {
	SIFT_LEAF_TRY(const SiftPartitionEntry e = sift_par_part_entry((const SiftParPartRef *) p_1);
				  const SiftPartTailView tv = sift_par_part_tail_view((const SiftParPartRef *) p_1);
				  ((SiftDeltaReader *) p_4)->snapshot = (Snapshot) p_5,
				  sift_xid_cache_init((SiftXidCache *) p_3, (Snapshot) p_5),
				  sift_f2_delta_ops.open((SiftDeltaReader *) p_4,
										 &(SiftDeltaPart){(Relation) p_0, &e, &tv,
														  ((const SiftParPartRef *) p_1)->manifest_ver,
														  (const SiftPart *) p_2, (SiftXidCache *) p_3, NULL});
	); }
SiftStatus sift_pg_f2store_next(void **p_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_delta_ops.next((SiftDeltaReader *) (*p_0)))); }
SiftStatus sift_pg_f2store_close(void *p_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_f2_delta_ops.close((SiftDeltaReader *) p_0)); }
SiftStatus sift_pg_f2store_f2_view_part_open(void **p_0, void *p_1, void *p_2, int32 s_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_f2_view_part_open((Relation) (*p_0), (const SiftF2Store *) p_1,
																   (const SiftPartDesc *) p_2, s_0)));
}
SiftStatus sift_pg_f2store_derived_link_gen(void **p_1, uint64 *u_0, uint64 *u_1, uint64 *u_2, uint32 *w_0, uint32 *w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(({
		uint64 result_u0 = sizeof(SiftDerivedLinkHeader);
		uint64 result_u1 = sizeof(SiftPreaggFamilyMeta);
		uint64 result_u2 = ((const SiftColMetaPageData *) (*p_1))->derived_link_gen;
		uint32 result_w0 = ((const SiftColMetaPageData *) (*p_1))->derived_link_blk;
		uint32 result_w1 = ((const SiftColMetaPageData *) (*p_1))->nderived_links;
		(*p_1) = 0;
		(*u_0) = result_u0;
		(*u_1) = result_u1;
		(*u_2) = result_u2;
		(*w_0) = result_w0;
		(*w_1) = result_w1;
		(void) 0;
	}));
}
SiftStatus sift_pg_f2store_hdr(void *p_0, void *p_1, uint64 *u_0, uint32 *w_0, uint32 *w_1, SiftErrBuf *err) { SIFT_LEAF_TRY(memcpy(p_1, &((const SiftPreaggCostSynopsis *) p_0)->hdr.link_hdr, sizeof(SiftDerivedLinkHeader)),
				  (*w_0) = ((const SiftPreaggCostSynopsis *) p_0)->hdr.flags,
				  (*w_1) = ((const SiftPreaggCostSynopsis *) p_0)->hdr.ncubes,
				  (void) ((*u_0) = ((const SiftPreaggCostSynopsis *) p_0)->hdr.sample_part_bytes));
}
SiftStatus sift_pg_f2store_cube(void *p_0, uint64 *u_0, uint64 *u_1, uint32 *w_0, uint32 w_1, uint32 *w_2, SiftErrBuf *err) { SIFT_LEAF_TRY((*u_0) = ((const SiftPreaggCostSynopsis *) p_0)->cube[w_1].cube_bytes,
				  (*u_1) = ((const SiftPreaggCostSynopsis *) p_0)->cube[w_1].cube_cells,
				  (*w_0) = ((const SiftPreaggCostSynopsis *) p_0)->cube[w_1].soa_blocks,
				  (void) ((*w_2) = ((const SiftPreaggCostSynopsis *) p_0)->cube[w_1].lead_keys));
}
SiftStatus sift_pg_f2store_preagg_cost_synopsis_to_family_meta(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_cost_synopsis_to_family_meta((const SiftPreaggCostSynopsis *) p_0, (SiftPreaggFamilyMeta *) p_1)); }
SiftStatus sift_pg_f2store_derived_ledger_read(void *p_0, void *p_1, void *p_2, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_ledger_read((Relation) p_0, (const SiftColMetaPageData *) p_1, (SiftDerivedLedger *) p_2, b_0)); }
SiftStatus sift_pg_f2store_derived_meta_has_dir(void *p_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_derived_meta_has_dir((const SiftColMetaPageData *) p_1))); }
SiftStatus sift_pg_f2store_derived_dir_read(void *p_0, void *p_1, void *p_2, void *p_3, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_derived_dir_read((Relation) p_0, (const SiftColMetaPageData *) p_1,
										(SiftDerivedLedger *) p_2, b_0, (SiftDerivedRecord *) p_3));
}
SiftStatus sift_pg_f2store_derived_record(void **p_0, void *p_2, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_derived_record((const SiftDerivedLedger *) p_2, u_0))); }
SiftStatus sift_pg_f2store_derived_get(void **p_0, void *p_2, void *p_3, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_derived_get((const SiftDerivedLedger *) p_2, s_1, (SiftDerivedRecord *) p_3))); }
SiftStatus sift_pg_f2store_derived_cursor_find(void **p_0, void *p_1, void *p_2, uint64 u_0, uint32 w_1, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_derived_cursor_find(
							  sift_derived_cursor_open((Relation) (*p_0), (const SiftColMetaPageData *) p_1,
													   (SiftDerivedLedger *) p_2),
							  (const SiftDerivedLedger *) p_2, u_0, w_1, b_0)));
}
SiftStatus sift_pg_f2store_horizon_read_guard(void *p_0, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_horizon_read_guard((Relation) p_0))); }
SiftStatus sift_pg_f2store_horizon_read_unguard(void *p_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_horizon_read_unguard((Relation) p_0, b_0)); }
SiftStatus sift_pg_f2store_preagg_summary_open(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_summary_open((Relation) (*p_0), (const SiftPart *) p_1))); }
SiftStatus sift_pg_f2store_preagg_part_cube_stats(void *p_0, void **p_1, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (*(SiftPreaggCubeStats *) (*p_1) = sift_preagg_part_cube_stats((const SiftPreaggPart *) p_0, s_1))); }
SiftStatus sift_pg_f2store_preagg_sample_soa_cube(void **p_0, void **p_1, uint32 *w_0, uint32 *w_1, int32 *s_1, double *f_0, SiftErrBuf *err) { SIFT_LEAF_TRY(const SiftPreaggSoaSample sm = sift_preagg_sample_soa_cube(
					  (Relation) (*p_0), (const SiftPreaggPart *) (*p_1), (*s_1), (*f_0));

				  ({
					  uint32 result_w0 = sm.blocks;
					  uint32 result_w1 = sm.lead_keys;
					  double result_f0 = sm.cells;
					  (*f_0) = result_f0;
					  (*p_0) = 0;
					  (*p_1) = 0;
					  (*s_1) = 0;
					  (*w_0) = result_w0;
					  (*w_1) = result_w1;
					  (void) 0;
				  });
	); }
SiftStatus sift_pg_f2store_preagg_family_meta_read(void *p_0, void *p_1, void *p_2, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = sift_preagg_family_meta_read((Relation) p_0, (const SiftPart *) p_1,
																(SiftPreaggFamilyMeta *) p_2)));
}
SiftStatus sift_pg_f2store_preagg_family_meta_scale(void *p_0, double f_0, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_family_meta_scale((SiftPreaggFamilyMeta *) p_0, f_0)); }
SiftStatus sift_pg_f2store_preagg_family_meta_accum(void *p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_family_meta_accum((SiftPreaggFamilyMeta *) p_0, (const SiftPreaggFamilyMeta *) p_1)); }
SiftStatus sift_pg_f2store_derived_part_share(void *p_0, double *f_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*f_0) = sift_derived_part_share((const SiftDerivedRecord *) p_0))); }
SiftStatus sift_pg_f2store_preagg_gran_dist_read(void **p_0, void *p_1, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*p_0) = (void *) sift_preagg_gran_dist_read(((const SiftPreaggGran *) (*p_0))->rel,
																	   (const SiftPreaggGran *) (*p_0),
																	   (const SiftPreaggDistRef *) p_1)));
}
SiftStatus sift_pg_f2store_preagg_gran_dist_batch_read(void *p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(sift_preagg_gran_dist_batch_read(((const SiftPreaggGran *) p_0)->rel,
												   (const SiftPreaggGran *) p_0, (const SiftPreaggDistRef **) p_1,
												   s_1, (const uint8 **) p_2));
}
SiftStatus sift_pg_f2store_agg_key_bin(void *p_0, void *p_1, void *p_2, int32 s_1, SiftErrBuf *err) { SIFT_LEAF_TRY(
		leaf_b_bin_key(sift_agg_key_bin(((SiftAggPreagg *) p_0)->spec, s_1),
					   sift_preagg_trunc_stride(((const PartBind *) p_1)
													->pp->cube[((const PartBind *) p_1)->cube]
													.dim_kind[((const PartBind *) p_1)->key_dim[s_1]]) != 0,
					   ((SiftAggPreagg *) p_0)->spec->key[s_1].typid == DATEOID, (SiftVec *) p_2,
					   ((SiftAggPreagg *) p_0)->bin_out[s_1]));
}
SiftStatus sift_pg_f2store_f2_pull_begin(void *p_0, void *p_1, void *p_2, SiftErrBuf *err) { SIFT_LEAF_TRY(
		UnRun *u = (UnRun *) p_0;
		SiftF2PullSpec sp = u->ps;
		MapOnlyGranule only = {.part_gen = ((const SiftF2GranOffer *) p_1)->desc->part_gen,
							   .g = ((const SiftF2GranOffer *) p_1)->g};
		SiftF2Pull * sub;
		const SiftF2ExtBatch *b;
		sp.pred = p_2 ? (const SiftColPred *) p_2 : sp.pred, sp.zones = NULL, sp.nzones = 0,
		sp.gran_sink = leaf_b_skip_other_gran, sp.gran_arg = &only, sp.gran_flush = NULL, sp.gran_bail = NULL,
		sp.skip_gens = NULL, sp.nskip_gens = 0, sp.skip_slabs = true,
		sub = sift_f2_pull_begin(u->host, ((const SiftF2GranOffer *) p_1)->snap, &sp);
		while ((b = sift_f2_pull_next(sub)) != NULL) {
			CHECK_FOR_INTERRUPTS();
			sift_f2_unnest_batch(u, b);
		} sift_f2_pull_end(sub);
	); }
SiftStatus sift_pg_f2store_rel(void **p_0, void **p_1, void **p_2, void **p_3, void **p_4, void **p_5, void **p_6, void **p_7, void **p_8, void **p_9, uint64 *u_0, uint64 *u_1, int32 *s_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) (({
		void *result_p0 = ((GranuleFilter *) (*p_0))->rel;
		void *result_p1 = ((GranuleFilter *) (*p_0))->s;
		void *result_p2 = ((GranuleFilter *) (*p_0))->lg;
		void *result_p3 = (void *) ((GranuleFilter *) (*p_0))->v;
		void *result_p4 = (void *) ((GranuleFilter *) (*p_0))->pp;
		void *result_p5 = (void *) ((GranuleFilter *) (*p_0))->exceptions;
		void *result_p6 = ((GranuleFilter *) (*p_0))->decided;
		void *result_p7 = ((GranuleFilter *) (*p_0))->lg->rec;
		void *result_p8 = (void *) ((GranuleFilter *) (*p_0))->lg->loaded;
		void *result_p9 = ((GranuleFilter *) (*p_0))->s->cf_ok;
		uint64 result_u0 = ((GranuleFilter *) (*p_0))->lg->base;
		uint64 result_u1 = ((GranuleFilter *) (*p_0))->lg->prefix_len;
		int32 result_s0 = ((GranuleFilter *) (*p_0))->s->lf.af.n;
		(*p_0) = result_p0;
		(*p_1) = result_p1;
		(*p_2) = result_p2;
		(*p_3) = result_p3;
		(*p_4) = result_p4;
		(*p_5) = result_p5;
		(*p_6) = result_p6;
		(*p_7) = result_p7;
		(*p_8) = result_p8;
		(*p_9) = result_p9;
		(*s_0) = result_s0;
		(*u_0) = result_u0;
		(*u_1) = result_u1;
		(void) 0;
	})));
}
SiftStatus sift_pg_f2store_grans(void *p_0, uint64 u_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) (((GranuleFilter *) p_0)->s->grans ? (((GranuleFilter *) p_0)->s->grans->bytes_compressed += u_0) : 0)); }
SiftStatus sift_pg_f2store_granule_filter_compressed_live_ex(void *p_0, void *p_1, void *p_2, void *p_3, uint32 *w_0, int32 s_1, bool *b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY((void) ((*w_0) = (uint32) sift_granule_filter_compressed_live_ex(
							  ((GranuleFilter *) p_0)->v, &((GranuleFilter *) p_0)->pp->cf[s_1],
							  (const uint64 *) p_1, (uint64 *) p_2, (uint64 *) p_3, b_0)));
}
SiftStatus sift_pg_f2store_leaf_b_pp_walk_q(void *p_0, void *p_1, void *p_2, void *p_3, uint64 u_0, bool b_0, SiftErrBuf *err) { SIFT_LEAF_TRY(leaf_b_pp_walk_q((const Query *) p_0,
								   &(PPWalkCtx){(void (*)(void *, size_t, int)) p_2,
												(void (*)(void *, size_t, Oid)) p_3, p_1, (size_t) u_0, b_0}));
}
SiftStatus sift_pg_f2store_agg_member_vatt(void *p_0, void *p_1, int32 *s_1, bool *b_0, SiftErrBuf *err) { SIFT_LEAF_TRY((void) ((*b_0) = (((const AggCol *) p_1)->jmember > 0 || !((const AggCol *) p_1)->jsonb_cast) &&
								   ((*s_1) = ((const AggCol *) p_1)->jmember > 0
												 ? sift_agg_member_vatt(((const AggCol *) p_1)->jmember,
																		((const AggCol *) p_1)->jsonb_cast)
												 : sift_agg_jvatt_base(false, ((const AggCol *) p_1)->jint,
																	   ((const AggCol *) p_1)->typid) +
													   ((const AggCol *) p_1)->leaf,
									leaf_b_reads_attno_walk((Node *) ((const AggScan *) p_0)->spec->vqual, s_1))));
}
SiftStatus sift_pg_f2store_leaf_b_late_jexpr_mut(void **p_0, void *p_1, void *p_2, void *p_3, void *p_4, int32 *s_1, bool b_0, SiftErrBuf *err) {
	SIFT_LEAF_TRY(b_0 ? (void) ((*s_1) = ((int (*)(const void *, int)) p_1)(p_3, (*s_1)))
					  : (void) ((*p_0) = leaf_b_late_jexpr_mut(
									(Node *) (*p_0), &(LateJexprMutCtx){(int (*)(const void *, int)) p_1,
																		(Expr * (*)(const void *, int) ) p_2, p_3,
																		(const int *) p_4})));
}
/* ---- Irreducible external C entrypoints (F2E / Map / Prim / Scan) ---- */

#ifdef SIFT_TESTING
#include "core/span.h"
#endif
#include "access/visibilitymap.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_operator_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "storage/latch.h"
#include "storage/proc.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"
#include "utils/uuid.h"
#include "utils/varlena.h"
#include "agg/ffi.h"
#include "agg/par/ffi.h"
#include "agg/gen/gen.h"
#include "agg/expr/pg.h"
#include "agg/two/ffi.h"
#include "col/hll.h"
#include "core/ffi.h"
#include "postgres/ffi.h"
#include "postgres/pg_exec_group.h"

static inline uint64 agg_set_bytes(const AggSet *set) { return set->tlht != NULL ? sift_tlht_bytes(set->tlht) : sift_ht_bytes(&set->ht); }
static inline bool group_set_locked(const AggSet *set) { return set->ht.lock_at != 0 && !set->frozen && set->ht.count >= set->ht.lock_at; }

static inline bool group_set_needs_check(const SiftAggGroup *g, const AggSet *set, uint64 ht_bytes, bool was_near, uint16 chunk_cap) {
	const bool	near = !set->frozen && !group_set_locked(set) && set->ht.count + chunk_cap > set->ht.grow_at;

	return agg_set_bytes(set) != ht_bytes || (!was_near && near) || (g->spilled && near);
}
static inline bool group_row_takes(const SiftAggGroup *g, const SiftAggCall *a, uint16 r) { return a->fclause == 0 || !g->filters_active || ((sift_fmasks_bits(g->fmasks, a->fclause - 1)[r >> 6] >> (r & 63)) & 1) != 0; }

extern SiftStatus sift_rs_group_own_flush(const void *sh, const void *ht, void *put_fn, void *arg, SiftErrBuf *err);
extern SiftStatus sift_rs_group_own_merge(const void *sh, void *m, const uint8 *rec, SiftErrBuf *err);
extern SiftStatus sift_rs_group_own_begin(const void *sh, SiftErrBuf *err);
extern uint64 sift_rs_group_own_held(const void *sh);
static void r3_own_flush(const SiftRadixShape *sh, const SiftSaltedHT *ht, SiftRecBuf *b pg_attribute_unused(), SiftRecPut p, void *a) { SIFT_RS_CALL(NULL, sift_rs_group_own_flush(sh, ht, (void *) p, a, &_sift_eb)); }
static void r3_own_merge(const SiftRadixShape *sh, SiftRecMerge *m, const uint8 *rec) { SIFT_RS_CALL(NULL, sift_rs_group_own_merge(sh, m, rec, &_sift_eb)); }
static void r3_own_begin(const SiftRadixShape *sh) { SIFT_RS_CALL(NULL, sift_rs_group_own_begin(sh, &_sift_eb)); }
static uint64 r3_own_held(const SiftRadixShape *sh) { return sift_rs_group_own_held(sh); }

uint64 sift_leaf_spill_limit(void) { return sift_spill_arena_limit(); }

bool sift_leaf_mvcc(Snapshot snap) { return IsMVCCSnapshot(snap); }

int sift_leaf_prefetch(Relation heap, int limit) { return heap->rd_rel->relam == HEAP_TABLE_AM_OID ? Min(limit, effective_io_concurrency) : 0; }

void sift_leaf_latch(int procno) { SetLatch(&GetPGProcByNumber((ProcNumber) procno)->procLatch); }

double sift_leaf_rows(const PlanState *ps) { return ps && ps->plan ? ps->plan->plan_rows : 0; }

void sift_leaf_store(MinimalTuple tuple, TupleTableSlot *slot) { ExecStoreMinimalTuple(tuple, slot, false); }

void sift_leaf_outer(ExprContext *ec, TupleTableSlot *slot) { ec->ecxt_outertuple = slot; }

uint64 sift_leaf_int_key(Oid type, int64 value) { return sift_int_key_datum(type, value); }

SortSupport sift_leaf_sort_key(SortSupport ss, int i) { return &ss[i]; }

uint64 sift_leaf_first_bytes(MemoryContext cx, TupleTableSlot *slot) { return MemoryContextMemAllocated(cx, false) + slot->tts_tupleDescriptor->natts * sizeof(Datum) + sizeof(MinimalTupleData); }

void sift_leaf_reset_row(FirstPgState *ps) { MemoryContextReset(ps->row_cx); }

void sift_leaf_first_free(FirstPgState *ps) {
	ExecDropSingleTupleTableSlot(ps->held);
	ExecDropSingleTupleTableSlot(ps->spilled);
	ExecDropSingleTupleTableSlot(ps->sput);
	ExecDropSingleTupleTableSlot(ps->sget);
	FreeTupleDesc(ps->sdesc);
	MemoryContextDelete(ps->row_cx);
	pfree(ps);
}

void sift_leaf_source_close(SiftAggSource *s) { s->close(s); }

void sift_leaf_finish_eval(R3TwoHash *h) {
	MemoryContextReset(h->eval_cx);
	ResetExprContext(h->pg_keys->econtext);
}

void sift_leaf_close_hash(R3TwoHash *h) {
	ExecDropSingleTupleTableSlot(h->slot);
	ResetExprContext(h->pg_keys->econtext);
	MemoryContextDelete(h->rows_cx);
	MemoryContextDelete(h->eval_cx);
	MemoryContextDelete(h->probe_cx);
}

TupleTableSlot * sift_leaf_hash_slot(R3TwoHash *h, MinimalTuple tup) { return ExecStoreMinimalTuple(tup, h->slot, false); }

SiftStatus sift_leaf_own(MemoryContext cx, void *ptr, void (*drop)(void *), SiftRsOwned **out, SiftErrBuf *err) { SIFT_LEAF_TRY(*out = sift_rs_own(cx, ptr, drop)); }

void sift_leaf_install(AggSet *s) {
	s->shape.flush = r3_own_flush;
	s->shape.merge_rec = r3_own_merge;
	s->shape.part_begin = r3_own_begin;
	s->shape.held = r3_own_held;
}

SiftStatus sift_leaf_text(Datum d, const uint8 **ptr, uint32 *len, SiftErrBuf *err) { SIFT_LEAF_TRY(
		const text *t = DatumGetTextPP(d);

		*ptr = (const uint8 *) VARDATA_ANY(t);
		*len = VARSIZE_ANY_EXHDR(t);
	); }

int sift_leaf_nvec(const SiftAggSpec *s) { return sift_agg_spec_nvec(s); }

bool sift_leaf_takes(const SiftAggGroup *g, const SiftAggCall *call, uint16 row) { return group_row_takes(g, call, row); }

bool sift_leaf_needs_check(const SiftAggGroup *g, const AggSet *set, uint64 bytes, bool near_limit, uint16 cap) { return group_set_needs_check(g, set, bytes, near_limit, cap); }

uint64 sift_leaf_bytes(const AggSet *set) { return agg_set_bytes(set); }
