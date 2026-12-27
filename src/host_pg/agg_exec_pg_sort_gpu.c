/*
 * host_pg/agg_exec_pg_sort_gpu.c - thin SIFT_HOST_TRY PG C-API leaf dispatchers for
 * TGV Order (BlockSort + RankSort), GPU + Fuse, and Vexpr + Jsonb-Order.
 */
/* check-memory: allow-allocs planner/explain/sort allocations follow statement metadata */
#include "postgres.h"
#include <sys/mman.h>
#include "access/detoast.h"
#include "access/relation.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_statistic.h"
#include "executor/nodeSubplan.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "storage/latch.h"
#include "tcop/pquery.h"
#include "tcop/tcopprot.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/formatting.h"
#include "utils/ruleutils.h"
#include "utils/timestamp.h"
#include "utils/varlena.h"
#include "agg/agg.h"
#include "agg/call_raises.h"
#include "agg/exec/int.h"
#include "agg/filter/eval.h"
#include "agg/fuse/keys.h"
#include "agg/fuse/safety_int.h"
#include "agg/gpu/shm.h"
#include "agg/gpu/dict.h"
#include "agg/gpu/emit.h"
#include "agg/jsonb_check.h"
#include "agg/order/rank_int.h"
#include "agg/plan/ast.h"
#include "agg/plan/qual.h"
#include "agg/plan/unnest.h"
#include "agg/qual/qual.h"
#include "agg/sort_raises.h"
#include "agg/two/exec_int.h"
#include "agg/unnest/cells_two.h"
#include "core/bounds.h"
#include "core/build_guard.h"
#include "core/collation.h"
#include "core/reads.h"
#include "core/shm/budget.h"
#include "host_pg/ffi_pg.h"
#undef SIFT_OUT2
#undef SIFT_OUT3
#undef SIFT_OUT4
#define SIFT_OUT2(o, a, b) ((o)[0] = (a), (void) ((o)[1] = (b)))
#define SIFT_OUT3(o, a, b, c) ((o)[0] = (a), (o)[1] = (b), (void) ((o)[2] = (c)))
#define SIFT_OUT4(o, a, b, c, d) ((o)[0] = (a), (o)[1] = (b), (o)[2] = (c), (void) ((o)[3] = (d)))
typedef struct TgvIo { void *p[6]; int64 i[6]; uint64 u[6]; double f[2]; bool b[6]; } TgvIo;
typedef struct BsTupleCtx {
	MemoryContext cmp_cx; TupleDesc desc; int nkeys, first, maxatt;
	AttrNumber *attnos; SortSupportData *ssup; TupleTableSlot *deform;
	bool k0_byval, k0_abbrev, k0_fast_nothrow, all_byval_rest, *byval; uint32 cmp_ops;
} BsTupleCtx;
typedef struct CRankKeyInit { int16 att; uint32 sortop, collation; bool nulls_first, reverse; int16 typlen; bool byval; uint32 init_kind; void *ssup; } CRankKeyInit;
typedef struct RankPgState { CustomScanState css; void *rs; SiftRsOwned *owned; MemoryContext cxt, tupcxt, rowcxt; SortSupportData *ssup; int nkeys; } RankPgState;
typedef struct CFuseIo { const void *p[4]; int64 i[4]; uint32 u[4]; bool b[4]; } CFuseIo;
typedef struct FuseCtx { const SiftAggSpec *spec; const SiftAggScanSrc *sources, *fact; PlanState *arm; EState *estate; const Plan *arm_plan; int eflags; } FuseCtx;
typedef struct CGpuAccSlot { int64 n; uint64 v0; int64 v1; } CGpuAccSlot;
static bool bsort_fast_t(Oid t) { return t == BOOLOID || t == INT2OID || t == INT4OID || t == INT8OID || t == OIDOID || t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID || t == FLOAT4OID || t == FLOAT8OID; }
static MinimalTuple bsort_copy_row(BsTupleCtx *tc, TupleTableSlot *slot, uint32 *len_out) {
	MinimalTuple mt = ExecCopySlotMinimalTuple(slot);
	*len_out = mt->t_len;
	if (tc->maxatt) {
		int n = tc->nkeys - tc->first;
		Size off = MAXALIGN(mt->t_len);
		Datum *keys; bool *nulls;
		*len_out = off + n * (sizeof(Datum) + sizeof(bool));
		mt = repalloc(mt, *len_out);
		memset((uint8 *) mt + mt->t_len, 0, off - mt->t_len);
		keys = (Datum *) ((uint8 *) mt + off), nulls = (bool *) (keys + n);
		ExecStoreMinimalTuple(mt, tc->deform, false), slot_getsomeattrs(tc->deform, tc->maxatt);
		for (int i = 0; i < n; i++) {
			int k = tc->first + i, att = tc->attnos[k] - 1;
			nulls[i] = tc->deform->tts_isnull[att];
			keys[i] = nulls[i] ? 0 : tc->deform->tts_values[att];
			if (!nulls[i] && !tc->byval[k])
				keys[i] -= PointerGetDatum(mt);
		}
		ExecClearTuple(tc->deform);
	}
	return mt;
}
extern void sift_tgv_store_min_tuple(void *slot, const uint8 *row), sift_tgv_clear_slot(void *slot);
extern SiftStatus sift_tgv_explain_op(uint32 op, void *es_p, const char *label, const char *unit, const char *text, int64 ival, uint64 uval, bool bval, SiftErrBuf *err), sift_tgv_bsort_tuple_cmp(void *tuple_ctx, const uint8 *a, uint64 ak0, bool anull, const uint8 *b, uint64 bk0, bool bnull, int *cmp_out, SiftErrBuf *err), sift_tgv_bsort_put_slot_extract(void *tuple_ctx, void *cx, void *slot_p, uint64 *k0_out, uint32 *flags_out, uint8 **mt_out, uint32 *len_out, SiftErrBuf *err);
extern SiftStatus sift_tgv_order_op(uint32 op, TgvIo *io, SiftErrBuf *err);
extern bool sift_tgv_gpu_built(void);
extern SiftStatus sift_tgv_gpu_op(uint32 op, TgvIo *io, SiftErrBuf *err), sift_tgv_fuse_cb(int op, const void *vctx, void *vio, SiftErrBuf *err), sift_tgv_vx_row_try(uint32 op, TgvIo *io, void **host_err_out, SiftErrBuf *err);
extern SiftStatus sift_tgv_jorder_op(uint32 op, uint64 a, uint64 b, uint64 c, uint64 *out, SiftErrBuf *err), sift_tgv_vx_op(uint32 op, TgvIo *io, SiftErrBuf *err);
void sift_tgv_store_min_tuple(void *slot, const uint8 *row) { ExecStoreMinimalTuple((MinimalTuple) unconstify(uint8 *, row), (TupleTableSlot *) slot, false); }
void sift_tgv_clear_slot(void *slot) { ExecClearTuple((TupleTableSlot *) slot); }
bool sift_tgv_gpu_built(void) {
#ifdef SIFT_VULKAN
	return true;
#else
	return false;
#endif
}
SiftStatus sift_tgv_explain_op(uint32 op, void *es_p, const char *l, const char *u, const char *t, int64 iv, uint64 uv, bool bv, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		(void) (op == 1 ? (ExplainPropertyText(l, t, es_p), 0) : op == 2 ? (ExplainPropertyInteger(l, u, iv, es_p), 0) : op == 3 ? (ExplainPropertyUInteger(l, u, uv, es_p), 0) : op == 4 ? (ExplainOpenGroup(l, u, bv, es_p), 0) : (ExplainCloseGroup(l, u, bv, es_p), 0));
	} SIFT_HOST_CATCH();
	return st;
}
/* ---- 1. Order (BlockSort & Sift Sort) ---- */
SiftStatus sift_tgv_bsort_tuple_cmp(void *tuple_ctx, const uint8 *a, uint64 ak0, bool anull, const uint8 *b, uint64 bk0, bool bnull, int *cmp_out, SiftErrBuf *err) {
	BsTupleCtx *tc = (BsTupleCtx *) tuple_ctx;
	SiftStatus	st = SIFT_STATUS_OK;
	if (tc->nkeys == 0)
		return (*cmp_out = 0), SIFT_STATUS_OK;
	if (tc->k0_fast_nothrow) {
		int			c = ApplySortComparator((Datum) ak0, anull, (Datum) bk0, bnull, &tc->ssup[0]);
		if (c != 0 || ((anull || !tc->k0_abbrev) && tc->nkeys == 1))
			return (*cmp_out = c), SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st) {
		int			start = tc->k0_fast_nothrow ? ((anull || !tc->k0_abbrev) ? 1 : 0) : 0, c = 0;
		MemoryContext old = NULL;
		const Datum *ka, *kb;
		const bool *na_vec, *nb_vec;
		if (!tc->k0_fast_nothrow && tc->k0_byval) {
			c = ApplySortComparator((Datum) ak0, anull, (Datum) bk0, bnull, &tc->ssup[0]);
			if (c != 0 || tc->nkeys == 1) {
				*cmp_out = c;
				goto done;
			}
			start = 1;
		}
		if (!tc->all_byval_rest) {
			if (++tc->cmp_ops % 64 == 0)
				MemoryContextReset(tc->cmp_cx);
			old = MemoryContextSwitchTo(tc->cmp_cx);
		}
		ka = (const Datum *) (a + MAXALIGN(((MinimalTuple) a)->t_len));
		kb = (const Datum *) (b + MAXALIGN(((MinimalTuple) b)->t_len));
		na_vec = (const bool *) (ka + (tc->nkeys - tc->first));
		nb_vec = (const bool *) (kb + (tc->nkeys - tc->first));
		for (int k = start; k < tc->nkeys; k++) {
			int			i = k - tc->first;
			bool		na = na_vec[i], nb = nb_vec[i];
			Datum		da = ka[i], db = kb[i];
			if (!tc->byval[k]) {
				da = PointerGetDatum(a + da);
				db = PointerGetDatum(b + db);
			}
			c = (k == 0 && tc->k0_abbrev) ? ApplySortAbbrevFullComparator(da, na, db, nb, &tc->ssup[0]) : ApplySortComparator(da, na, db, nb, &tc->ssup[k]);
			if (c != 0)
				break;
		}
		if (old != NULL)
			MemoryContextSwitchTo(old);
		*cmp_out = c;
done:;
	} SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_tgv_bsort_put_slot_extract(void *tuple_ctx, void *cx, void *slot_p, uint64 *k0_out, uint32 *flags_out, uint8 **mt_out, uint32 *len_out, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		BsTupleCtx *tc = (BsTupleCtx *) tuple_ctx;
		TupleTableSlot *slot = (TupleTableSlot *) slot_p;
		uint64		k0 = 0;
		uint32		flags = 0;
		MemoryContext old;
		MinimalTuple mt;
		if (tc->nkeys > 0 && (tc->k0_byval || tc->k0_abbrev)) {
			bool		isnull;
			Datum		d = slot_getattr(slot, tc->attnos[0], &isnull);
			if (isnull)
				flags = UINT32_C(0x80000000);
			else if (tc->k0_abbrev) {
				if (++tc->cmp_ops % 64 == 0)
					MemoryContextReset(tc->cmp_cx);
				old = MemoryContextSwitchTo(tc->cmp_cx), k0 = (uint64) tc->ssup[0].abbrev_converter(d, &tc->ssup[0]), MemoryContextSwitchTo(old);
			} else
				k0 = (uint64) d;
		}
		old = MemoryContextSwitchTo((MemoryContext) cx);
		mt = bsort_copy_row(tc, slot, len_out);
		MemoryContextSwitchTo(old);
		*k0_out = k0, *flags_out = flags, *mt_out = (uint8 *) mt;
	} SIFT_HOST_CATCH();
	return st;
}
SiftStatus sift_tgv_order_op(uint32 op, TgvIo *io, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	static const uint64 ph_ids[] = {sift_resource_id(agg_order_merge, grow_run_buffer_visits, count), sift_resource_id(agg_order_merge, run_room_visits, count), sift_resource_id(agg_order_merge, finish_run_visits, count), sift_resource_id(agg_order_merge, write_run_record_visits, count), sift_resource_id(agg_order_merge, bsort_spill_current_run_visits, count), sift_resource_id(agg_order_merge, row_buffer_visits, count), sift_resource_id(agg_order_merge, heap_init_runs_visits, count), sift_resource_id(agg_order_merge, merge_group_visits, count), sift_resource_id(agg_order_merge, bsort_materialize_random_file_visits, count), sift_resource_id(agg_order_merge, bsort_merge_runs_visits, count), sift_resource_id(agg_order_merge, read_random_row_visits, count)};
	if (op == 2 || op == 4 || op == 6 || op == 17 || op == 18 || op == 21) {
		if (op == 4) {
			int			fn = 0;
			off_t		off = 0;
			BufFileTell((BufFile *) io->p[0], &fn, &off), SIFT_OUT2(io->i, fn, (int64) off);
		} else if (op == 18)
			SIFT_PREAGG_RSTAT(rank_sort_skips);
		else if (op == 21) {
			RankPgState *pg = (RankPgState *) io->p[0];
			SIFT_OUT2(io->p + 1, pg->rs, pg->css.ss.ss_ScanTupleSlot), io->b[0] = pg->css.ss.ps.state != NULL && ScanDirectionIsForward(pg->css.ss.ps.state->es_direction);
		} else
			(void) (op == 2 ? (io->u[0] = (uint64) MemoryContextMemAllocated((MemoryContext) io->p[0], io->b[0])) : op == 6 ? (io->u[0] < lengthof(ph_ids) ? (sift_phase_visit(ph_ids[io->u[0]]), 0) : 0) : (io->u[0] = (uint64) ((size_t) work_mem * 1024L)));
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st) {
		if (op == 3) {
			void		(*w) (int, void *) = (void (*) (int, void *)) io->p[0];
			PG_TRY();
			{
				sift_par_pool_start((int) io->i[0], w, (void (*) (void *)) io->p[1], io->p[2]);
				w(0, io->p[2]);
			} PG_FINALLY();
			{
				sift_par_pool_wait();
			} PG_END_TRY();
		} else if (op == 7) {
			MemoryContext mcx = (MemoryContext) io->p[0], old = MemoryContextSwitchTo(mcx);
			BsTupleCtx *tc = palloc0(sizeof(BsTupleCtx));
			const int	nk = (int) io->i[0];
			const int16 *atts = (const int16 *) io->p[2];
			const uint32 *ops = (const uint32 *) io->p[3], *colls = (const uint32 *) io->p[4];
			const bool *nfs = (const bool *) io->p[5];
			tc->cmp_cx = AllocSetContextCreate(mcx, "sift block sort cmp", ALLOCSET_SMALL_SIZES), tc->desc = CreateTupleDescCopy((TupleDesc) io->p[1]), tc->nkeys = nk;
			if (nk > 0) {
				tc->attnos = palloc((Size) nk * sizeof(AttrNumber)), tc->ssup = palloc0((Size) nk * sizeof(SortSupportData));
				for (int k = 0; k < nk; k++) {
					tc->attnos[k] = atts[k];
					tc->ssup[k] = (SortSupportData) {.ssup_cxt = mcx, .ssup_collation = colls ? colls[k] : InvalidOid, .ssup_nulls_first = nfs ? nfs[k] : false, .ssup_attno = atts[k], .abbreviate = (k == 0)};
					PrepareSortSupportFromOrderingOp(ops[k], &tc->ssup[k]);
				}
				tc->k0_byval = TupleDescAttr(tc->desc, atts[0] - 1)->attbyval, tc->k0_abbrev = tc->ssup[0].abbrev_converter && tc->ssup[0].abbrev_full_comparator;
				tc->k0_fast_nothrow = tc->k0_abbrev || (tc->k0_byval && bsort_fast_t(TupleDescAttr(tc->desc, atts[0] - 1)->atttypid) && tc->ssup[0].comparator);
				tc->first = tc->k0_byval && !tc->k0_abbrev ? 1 : 0;
				tc->byval = palloc(nk * sizeof(bool));
				tc->all_byval_rest = !tc->k0_abbrev;
				for (int k = tc->first; k < nk; k++) {
					tc->maxatt = Max(tc->maxatt, atts[k]);
					tc->byval[k] = TupleDescAttr(tc->desc, atts[k] - 1)->attbyval;
					tc->all_byval_rest &= tc->byval[k];
				}
				if (tc->maxatt)
					tc->deform = MakeSingleTupleTableSlot(tc->desc, &TTSOpsMinimalTuple);
			}
			MemoryContextSwitchTo(old), io->p[0] = tc;
		} else if (op == 16) {
			TupleTableSlot *in = ExecProcNode((PlanState *) io->p[0]);
			io->b[0] = !TupIsNull(in);
			if (io->b[0] && io->p[2])
				sift_bsort_put_slot((SiftBlockSort *) io->p[2], in);
			else if (io->b[0]) {
				MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[1]);
				MinimalTuple mt;
				slot_getsomeattrs(in, (int) io->i[0]), mt = ExecCopySlotMinimalTuple(in), MemoryContextSwitchTo(old);
				io->p[3] = mt, io->u[0] = mt->t_len;
				for (int k = 0; k < (int) io->i[1]; k++) {
					const AttrNumber att = ((const int16 *) io->p[4])[k];
					((size_t *) io->p[5])[k] = (size_t) in->tts_values[att - 1], ((bool *) (uintptr_t) io->u[1])[k] = in->tts_isnull[att - 1];
				}
			}
		} else if (op == 19) {
			RankPgState *pg = (RankPgState *) io->p[0];
			CustomScan *cs = (CustomScan *) pg->css.ss.ps.plan;
			TupleDesc	desc = pg->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor;
			List	   *att = linitial(cs->custom_private), *op_l = lsecond(cs->custom_private), *coll = lthird(cs->custom_private), *nf = lfourth(cs->custom_private);
			MemoryContext pcxt = CurrentMemoryContext;
			CRankKeyInit *init = (CRankKeyInit *) io->p[2];
			pg->cxt = sift_mem_allocset_create(pcxt, "sift rank sort");
			pg->tupcxt = BumpContextCreate(pcxt, "sift rank sort tuples", ALLOCSET_DEFAULT_MINSIZE, SIFT_MEM_INIT_BLOCK, SIFT_MEM_MAX_BLOCK);
			pg->rowcxt = AllocSetContextCreate(pcxt, "sift rank sort row", ALLOCSET_SMALL_SIZES);
			pg->nkeys = list_length(att), pg->ssup = palloc0((Size) pg->nkeys * sizeof(SortSupportData));
			outerPlanState(&pg->css) = ExecInitNode(outerPlan(cs), (EState *) io->p[1], (int) io->i[0] & ~(EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK));
			for (int k = 0; k < pg->nkeys; k++) {
				AttrNumber	a = (AttrNumber) list_nth_int(att, k);
				int16		typlen;
				bool		byval;
				get_typlenbyval(TupleDescAttr(desc, a - 1)->atttypid, &typlen, &byval);
				pg->ssup[k] = (SortSupportData) {.ssup_cxt = pcxt, .ssup_collation = list_nth_oid(coll, k), .ssup_nulls_first = list_nth_int(nf, k) != 0};
				PrepareSortSupportFromOrderingOp(list_nth_oid(op_l, k), &pg->ssup[k]);
				init[k] = (CRankKeyInit) {.att = a, .sortop = list_nth_oid(op_l, k), .collation = pg->ssup[k].ssup_collation, .nulls_first = pg->ssup[k].ssup_nulls_first, .reverse = pg->ssup[k].ssup_reverse, .typlen = typlen, .byval = byval, .ssup = &pg->ssup[k], .init_kind = (byval && pg->ssup[k].comparator == ssup_datum_int32_cmp) ? RK_DIRECT_I32 : (byval && pg->ssup[k].comparator == ssup_datum_signed_cmp) ? RK_DIRECT_I64 : (byval && pg->ssup[k].comparator == ssup_datum_unsigned_cmp) ? RK_DIRECT_U64 : RK_RANKED};
			}
			SIFT_OUT4(io->p, pcxt, pg->cxt, pg->tupcxt, pg->rowcxt), SIFT_OUT2(io->p + 4, desc, outerPlanState(&pg->css));
			io->u[0] = SIFT_U64_PTR(pg->css.ss.ss_ScanTupleSlot), io->b[0] = ((int) io->i[0] & (EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK)) != 0, io->i[0] = pg->nkeys;
		} else if (op == 24) {
			RankPgState *pg = (RankPgState *) io->p[0];
			ExplainState *es = (ExplainState *) io->p[2];
			CustomScan *cs = (CustomScan *) pg->css.ss.ps.plan;
			Plan	   *ch = outerPlan(cs);
			List	   *att = linitial(cs->custom_private), *coll = lthird(cs->custom_private), *nf = lfourth(cs->custom_private);
			List	   *ca = lcons(cs, list_copy((List *) io->p[1])), *ctx = set_deparse_context_plan(es->deparse_cxt, ch, ca), *keys = NIL;
			const bool	up = list_length(es->rtable) > 1 || es->verbose;
			for (int k = 0; k < list_length(att); k++) {
				const TargetEntry *tle = get_tle_by_resno(ch->targetlist, list_nth_int(att, k));
				StringInfoData buf;
				initStringInfo(&buf), appendStringInfoString(&buf, deparse_expression((Node *) tle->expr, ctx, up, true));
				if (OidIsValid(list_nth_oid(coll, k)) && list_nth_oid(coll, k) != exprCollation((Node *) tle->expr))
					appendStringInfo(&buf, " COLLATE %s", generate_collation_name(list_nth_oid(coll, k)));
				if (pg->ssup[k].ssup_reverse)
					appendStringInfoString(&buf, " DESC");
				if ((list_nth_int(nf, k) != 0) != pg->ssup[k].ssup_reverse)
					appendStringInfoString(&buf, list_nth_int(nf, k) != 0 ? " NULLS FIRST" : " NULLS LAST");
				keys = lappend(keys, buf.data);
			}
			list_free(ca), ExplainPropertyList("Sort Key", keys, es), io->p[3] = pg->rs, SIFT_OUT2(io->b, es->analyze, es->format == EXPLAIN_FORMAT_TEXT);
		} else if (op == 5 || op == 11) {
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[0]);
			op == 5 ? (void) (io->p[1] = BufFileCreateTemp(false)) : (void) (io->u[1] = (uint64) PointerGetDatum(pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) io->u[0]))));
			MemoryContextSwitchTo(old);
		} else if (op == 8 || op == 22 || op == 23)
			(void) (op == 8 ? ((((BsTupleCtx *) io->p[0])->deform ? ExecDropSingleTupleTableSlot(((BsTupleCtx *) io->p[0])->deform) : (void) 0), (((BsTupleCtx *) io->p[0])->desc ? FreeTupleDesc(((BsTupleCtx *) io->p[0])->desc) : (void) 0), 0) : op == 22 ? (ExecEndNode(outerPlanState(&((RankPgState *) io->p[0])->css)), (((RankPgState *) io->p[0])->owned ? sift_rs_owned_drop(((RankPgState *) io->p[0])->owned) : (void) 0), ((RankPgState *) io->p[0])->owned = NULL, ((RankPgState *) io->p[0])->rs = NULL, MemoryContextDelete(((RankPgState *) io->p[0])->cxt), MemoryContextDelete(((RankPgState *) io->p[0])->tupcxt), MemoryContextDelete(((RankPgState *) io->p[0])->rowcxt), 0) : io->i[0] == 0 ? (io->b[0] = outerPlanState(&((RankPgState *) io->p[0])->css)->chgParam == NULL && !bms_overlap(((RankPgState *) io->p[0])->css.ss.ps.chgParam, outerPlanState(&((RankPgState *) io->p[0])->css)->plan->allParam), io->p[1] = ((RankPgState *) io->p[0])->rs, ExecScanReScan(&((RankPgState *) io->p[0])->css.ss), 0) : (sift_agg_rescan_child(&((RankPgState *) io->p[0])->css.ss.ps, outerPlanState(&((RankPgState *) io->p[0])->css)), 0));
		else
			(void) (op == 1 ? (io->p[1] = sift_mem_allocset_exact_create((MemoryContext) io->p[0], "sift block sort"), io->u[0] = sift_limit(bsort_run_rows, PG_UINT32_MAX)) : op == 9 ? (io->p[1] = sift_mem_allocset_create((MemoryContext) (io->p[0] ? io->p[0] : CurrentMemoryContext), (const char *) io->p[1]), 0) : op == 10 ? (io->i[0] = ApplySortComparator((Datum) io->u[0], false, (Datum) io->u[1], false, (SortSupport) io->p[0]), 0) : op == 12 ? (io->u[1] = (uint64) toast_raw_datum_size((Datum) io->u[0])) : op == 13 ? (io->p[1] = MakeSingleTupleTableSlot((TupleDesc) io->p[0], io->b[0] ? &TTSOpsVirtual : &TTSOpsMinimalTuple), 0) : op == 14 ? (io->p[0] ? (ExecDropSingleTupleTableSlot((TupleTableSlot *) io->p[0]), 0) : 0) : op == 15 ? (ExecStoreMinimalTuple((MinimalTuple) io->p[1], (TupleTableSlot *) io->p[0], false), io->u[0] = (uint64) slot_getattr((TupleTableSlot *) io->p[0], (AttrNumber) io->i[0], &io->b[0])) : op == 20 ? (((RankPgState *) io->p[0])->rs = io->p[2], ((RankPgState *) io->p[0])->owned = sift_rs_own((MemoryContext) io->p[1], io->p[2], (void (*) (void *)) io->p[3]), 0) : op == 25 ? (MemoryContextReset((MemoryContext) io->p[0]), 0) : (MemoryContextDelete((MemoryContext) io->p[0]), 0));
	} SIFT_HOST_CATCH();
	return st;
}
/* ---- 2. GPU Scan / Worker & Fuse Safety ---- */
static void (*gpu_dsm_cb) (void *, size_t) = NULL;
static void gpu_dsm_init_tramp(SIFT_DSM_INIT_ARGS) { (void) (gpu_dsm_cb ? (gpu_dsm_cb(ptr, 0), 0) : 0); }
static void tgv_gpu_serve_try_fn(TgvIo *io) {
	MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[0]);
	SiftStatus	(*fn) (void *, SiftErrBuf *) = (SiftStatus (*) (void *, SiftErrBuf *)) io->p[1];
	SIFT_PG_TRY_QUIET();
	{
		io->b[0] = fn(io->p[2], (SiftErrBuf *) io->p[3]) != SIFT_STATUS_OK;
	} SIFT_PG_CATCH_QUIET();
	{
		MemoryContextSwitchTo((MemoryContext) io->p[0]), io->p[4] = CopyErrorData()->message, FlushErrorState(), io->b[0] = true;
	} SIFT_PG_END_TRY_QUIET();
	MemoryContextSwitchTo(old);
}
static char *
sift_gpu_stage(SiftGpuShm *shm, int slot)
{
	return (char *) shm + TYPEALIGN(64, sizeof(SiftGpuShm)) + (Size) slot * SIFT_GPU_STAGE_BYTES;
}
SiftStatus sift_tgv_gpu_op(uint32 op, TgvIo *io, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	if (op == 14)
		return (io->i[0] = GetCurrentTimestamp()), SIFT_STATUS_OK;
	if (op == 15)
		return (io->b[0] = io->i[0] == 0 ? (QueryCancelPending || ProcDiePending) : ProcDiePending), SIFT_STATUS_OK;
	if (op == 20)
		proc_exit((int) io->i[0]);
	SIFT_HOST_TRY(err, st) {
		if (op == 1) {
			Relation	rel = (Relation) io->p[0];
			const SiftStoreOps *ops = sift_store_ops_for_oid(RelationGetRelid(rel), io->b[0]);
			SiftStoreStats stats;
			io->b[1] = ops && ops->gpu && ops->schema(RelationGetRelid(rel), io->b[0], (SiftStoreSchema *) io->p[1]) && ops->stats(RelationGetRelid(rel), io->b[0], &stats);
			if (io->b[1])
				io->p[2] = unconstify(SiftGpuOps *, ops->gpu), io->f[0] = stats.live_rows;
		} else if (op == 3) {
			Oid			opf, opc;
			SiftCmpStrategy cmpt = 0;
			SIFT_OUT2(io->b, get_ordering_op_properties((Oid) io->u[0], &opf, &opc, &cmpt), OidIsValid((Oid) io->u[1]) && sift_collate_is_c((Oid) io->u[1]));
			io->i[0] = (int) cmpt;
		} else if (op == 4) {
			SiftGpuPlan *p = (SiftGpuPlan *) io->p[0];
			if (io->i[0] == 3) {
				uint32		g1 = (uint32) io->u[0];
				const char *why = NULL;
				io->b[0] = p->ops->load(p, (uint32) io->u[0], (uint32) io->u[1], io->u[2], (const uint8 *) io->p[1], &g1, &why), io->u[3] = g1, io->p[2] = unconstify(char *, why);
			} else if (io->i[0] == 6) {
				uint32		pid = 0, g = 0;
				uint64		pgen = 0;
				p->ops->locate(p, (uint32) io->u[0], &pid, &pgen, &g), SIFT_OUT3(io->u + 1, pid, pgen, g);
			} else
				(void) (io->i[0] == 0 ? (io->p[2] = ((const SiftGpuQuery *) io->p[0])->ops->plan((const SiftGpuQuery *) io->p[0], (MemoryContext) io->p[1]), 0) : io->i[0] == 1 ? (p->ops->free(p), 0) : io->i[0] == 2 ? (p->ops->keys(p, (SiftVkKey *) io->p[1]), 0) : io->i[0] == 4 ? (p->ops->tab_key(p, (uint32) io->u[0], (uint32) io->u[1], (SiftVkTabKey *) io->p[1]), 0) : (p->ops->unload(p), 0));
		} else if (op == 5) {
			const char *w = NULL;
			io->p[3] = sift_gpu_units((const SiftGpuQuery *) io->p[0], (const SiftGpuPlan *) io->p[1], (MemoryContext) io->p[2], &w), io->p[4] = unconstify(char *, w);
		} else if (op == 6) {
			const SiftGpuQuery *q = (const SiftGpuQuery *) io->p[0];
			SiftAggGroup *g = (SiftAggGroup *) (uintptr_t) io->i[0];
			SiftAggAccIn in[SIFT_VK_MAXAGGS];
			SiftAggStrIn str[SIFT_VK_MAXKEYS];
			const CGpuAccSlot *accs = (const CGpuAccSlot *) io->p[5];
			if (!g)
				g = sift_agg_group_new(q->spec, (MemoryContext) (uintptr_t) io->u[4], (TupleDesc) (uintptr_t) io->u[5]);
			for (uint32 i = 0; i < (uint32) io->u[1]; i++)
				in[i] = (SiftAggAccIn) {.n = accs[i].n, .v0 = accs[i].v0, .v1 = accs[i].v1};
			sift_agg_group_fold_rec(g, (const int64 *) io->p[4], sift_gpu_key_strings(q, (const SiftGpuPlan *) io->p[1], (const SiftGpuUnits *) io->p[2], (const SiftGpuUnit *) io->p[3], (uint32) io->u[2], ((const SiftGpuEmit *) (uintptr_t) io->u[3])->key_slot, (const int64 *) io->p[4], io->u[0], str), io->u[0], in);
			if (io->b[0])
				CHECK_FOR_INTERRUPTS();
			io->i[0] = (int64) (uintptr_t) g;
		} else if (op == 8)
			ereport(WARNING, (errmsg("sift.gpu: %s; the scan runs on the CPU", (const char *) io->p[0])));
		else if (op == 9)
			ereport(ERROR, (errcode(io->u[0] == 2 ? ERRCODE_DIVISION_BY_ZERO : io->u[0] == 3 ? ERRCODE_DATETIME_VALUE_OUT_OF_RANGE : ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("%s", (const char *) io->p[0])));
		else if (op == 19)
			ereport(LOG, (errmsg("sift: GPU worker: %s", (const char *) io->p[0])));
		else if (op == 12) {
			BackgroundWorker bw = {.bgw_flags = BGWORKER_SHMEM_ACCESS, .bgw_start_time = BgWorkerStart_ConsistentState, .bgw_restart_time = BGW_NEVER_RESTART, .bgw_notify_pid = MyProcPid, .bgw_library_name = "pg_sift", .bgw_function_name = "sift_gpu_worker_main", .bgw_name = "sift gpu worker", .bgw_type = "sift gpu"};
			BackgroundWorkerHandle *h;
			pid_t		pid;
			memcpy(bw.bgw_extra, io->p[0], (size_t) io->u[0]), sift_bgw_stamp_build(&bw), io->b[0] = RegisterDynamicBackgroundWorker(&bw, &h) && WaitForBackgroundWorkerStartup(h, &pid) == BGWH_STARTED;
		} else if (op == 16) {
			const Size	pg = sysconf(_SC_PAGESIZE);
			for (int i = 0; i < SIFT_GPU_SLOTS; i++)
				if ((io->u[0] >> i) & 1)
					(void) madvise((void *) TYPEALIGN(pg, sift_gpu_stage((SiftGpuShm *) io->p[0], i)), SIFT_GPU_STAGE_BYTES - pg, MADV_DONTNEED);
			sift_mem_trim_os();
		} else if (op == 17)
			(void) (io->i[0] == 0 ? (io->u[0] = (uint32) MyProcPid) : io->i[0] == 1 ? (sift_bgw_check_build(), memcpy(io->p[0], MyBgworkerEntry->bgw_extra, (size_t) io->u[0]), pqsignal(SIGTERM, die), BackgroundWorkerUnblockSignals(), io->u[0] = (uint32) MyProcPid, io->i[1] = MyProcNumber, io->p[1] = CurrentMemoryContext, 0) : (sift_shm_register_before_exit((pg_on_exit_callback) io->p[0], PointerGetDatum(io->p[1])), 0));
		else if (op == 24) {
			const List *args = io->i[0] == 0 ? ((const OpExpr *) io->p[0])->args : ((const ScalarArrayOpExpr *) io->p[0])->args;
			io->b[0] = list_length(args) == 2 && IsA(linitial(args), Var) && IsA(lsecond(args), Const) && !((const Const *) lsecond(args))->constisnull;
			if (io->b[0]) {
				const Var  *v = linitial(args);
				const Const *k = lsecond(args);
				io->p[1] = unconstify(Var *, v), io->i[1] = v->varattno, io->u[4] = (uint64) k->constvalue, io->b[1] = io->i[0] == 1 && ((const ScalarArrayOpExpr *) io->p[0])->useOr, SIFT_OUT4(io->u, io->i[0] == 0 ? ((const OpExpr *) io->p[0])->opno : ((const ScalarArrayOpExpr *) io->p[0])->opno, io->i[0] == 0 ? ((const OpExpr *) io->p[0])->inputcollid : InvalidOid, v->vartype, k->consttype);
			}
		} else if (op == 26) {
			ArrayType  *arr = DatumGetArrayTypeP((Datum) io->u[0]);
			Datum	   *el = NULL;
			bool	   *nl = NULL;
			int			n = 0;
			io->u[1] = ARR_ELEMTYPE(arr), sift_agg_array_elems(arr, &el, &nl, &n), SIFT_OUT2(io->p, el, nl), io->i[0] = n;
		} else if (op == 25 || op == 29) {
			const EState *es = (const EState *) io->p[0];
			const bool	pv = op == 29 && PortalIsValid(ActivePortal);
			if (op == 25)
				(io->b[0] = IsA(((const NullTest *) io->p[0])->arg, Var)) ? (io->p[1] = ((const NullTest *) io->p[0])->arg, io->i[0] = ((const Var *) io->p[1])->varattno, io->u[0] = ((const Var *) io->p[1])->vartype, io->b[1] = ((const NullTest *) io->p[0])->nulltesttype == IS_NULL) : false;
			else
				io->u[0] = (agg_eflags_rescannable((int) io->i[0]) ? 1U : 0U) | (es && agg_eflags_rescannable(es->es_top_eflags) ? 2U : 0U) | (pv ? 4U : 0U) | (pv && (!es || (ActivePortal->queryDesc && ActivePortal->queryDesc->estate == es)) ? 8U : 0U) | (pv && ActivePortal->commandTag == CMDTAG_DECLARE_CURSOR ? 16U : 0U) | (pv && ActivePortal->name && ActivePortal->name[0] ? 32U : 0U) | (pv && (ActivePortal->cursorOptions & (CURSOR_OPT_SCROLL | CURSOR_OPT_HOLD | CURSOR_OPT_FAST_PLAN | CURSOR_OPT_BINARY)) ? 64U : 0U);
		} else
			(void) (op == 2 ? (SIFT_OUT2(io->i, get_op_opfamily_strategy((Oid) io->u[0], (Oid) io->u[1]), get_op_opfamily_strategy(get_negator((Oid) io->u[0]), (Oid) io->u[1])), 0) : op == 7 ? (io->i[0] == 0 ? (io->p[3] = sift_agg_group_new((const SiftAggSpec *) io->p[0], (MemoryContext) io->p[1], (TupleDesc) io->p[2]), 0) : (sift_agg_group_free((SiftAggGroup *) io->p[0]), 0)) : op == 10 ? (gpu_dsm_cb = (void (*) (void *, size_t)) io->p[0], io->p[1] = sift_dsm_try(SIFT_GPU_SHM_NAME, SIFT_GPU_SHM_BYTES, gpu_dsm_init_tramp), 0) : op == 11 ? (io->p[0] = sift_dsm_find(SIFT_GPU_SHM_NAME, NULL), 0) : op == 13 ? (io->i[0] == 0 ? (ResetLatch(MyLatch), 0) : ((void) WaitLatch(MyLatch, WL_LATCH_SET | WL_TIMEOUT | WL_EXIT_ON_PM_DEATH, (long) io->i[1], PG_WAIT_EXTENSION), io->i[0] == 2 ? (ResetLatch(MyLatch), 0) : 0)) : op == 18 ? (tgv_gpu_serve_try_fn(io), 0) : op == 21 ? (io->p[0] ? (void) MemoryContextSwitchTo((MemoryContext) io->p[0]) : (void) 0, io->b[0] ? sift_mem_release_os(MemoryContextMemAllocated((MemoryContext) io->p[1], true)) : (void) 0, MemoryContextDelete((MemoryContext) io->p[1]), 0) : op == 22 ? ((void) sift_rs_own((MemoryContext) io->p[0], io->p[1], (void (*) (void *)) io->p[2]), 0) : op == 23 ? (SIFT_OUT2(io->i, ((const SiftAggTopNSpec *) io->p[0])->nkeys, ((const SiftAggTopNSpec *) io->p[0])->key[0].attno), SIFT_OUT3(io->b, ((const SiftAggTopNSpec *) io->p[0])->with_ties, ((const SiftAggTopNSpec *) io->p[0])->order[0].desc, ((const SiftAggTopNSpec *) io->p[0])->order[0].nulls_first), SIFT_OUT2(io->u, ((const SiftAggTopNSpec *) io->p[0])->key[0].typid, ((const SiftAggTopNSpec *) io->p[0])->rows), 0) : op == 27 ? (io->u[0] = ((Relation) io->p[0])->rd_opfamily[(int) io->i[0] - 1]) : (io->i[0] = IsA(io->p[0], ScalarArrayOpExpr) ? 1 : IsA(io->p[0], OpExpr) ? 2 : IsA(io->p[0], NullTest) ? 3 : 0));
	} SIFT_HOST_CATCH();
	return st;
}
static Bitmapset *tgv_ints_to_bms(const int *v, int n) {
	Bitmapset  *b = NULL;
	for (int i = 0; i < n; i++)
		b = bms_add_member(b, v[i]);
	return b;
}
static bool tgv_gen_agg_raises(PlannerInfo *r, const Aggref *a, bool rv) {
	const bool	bad = rv ? (sift_agg_fuse_expr_may_raise(r, (const Node *) a->args) || sift_agg_fuse_expr_may_raise(r, (const Node *) a->aggdirectargs) || sift_agg_fuse_expr_may_raise(r, (const Node *) a->aggfilter)) : (sift_agg_fuse_virtual_expr_may_raise(r, (const Node *) a->args) || sift_agg_fuse_virtual_expr_may_raise(r, (const Node *) a->aggdirectargs) || sift_agg_fuse_virtual_expr_may_raise(r, (const Node *) a->aggfilter));
	if (bad || agg_sort_raises(a->aggorder, a->args) || agg_sort_raises(a->aggdistinct, a->args))
		return true;
	if (a->aggfnoid == F_STRING_AGG_TEXT_TEXT || a->aggfnoid == F_STRING_AGG_BYTEA_BYTEA)
		return false;
	if ((a->aggfnoid == F_PERCENTILE_CONT_FLOAT8_FLOAT8 || a->aggfnoid == F_PERCENTILE_DISC_FLOAT8_ANYELEMENT) && a->aggkind == AGGKIND_ORDERED_SET && list_length(a->aggdirectargs) == 1) {
		const Const *c = linitial(a->aggdirectargs);
		if (IsA(c, Const) && !c->constisnull && c->consttype == FLOAT8OID && !isnan(DatumGetFloat8(c->constvalue)) && DatumGetFloat8(c->constvalue) >= 0.0 && DatumGetFloat8(c->constvalue) <= 1.0)
			return false;
	}
	return agg_aggref_raises(a);
}
SiftStatus sift_tgv_fuse_cb(int op, const void *vctx, void *vio, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	CFuseIo    *io = (CFuseIo *) vio;
	SIFT_HOST_TRY(err, st) {
		const FuseCtx *cx = (const FuseCtx *) vctx;
		const SiftAggSpec *s = cx->spec;
		const SiftAggExt *x = s ? s->ext : NULL;
		if (op == 0) {
			PlannerInfo *r = (PlannerInfo *) unconstify(void *, io->p[0]);
			const Node *nd = (const Node *) io->p[1];
			bool		bad = false, dr = false;
			if (io->i[0] == 0)
				bad = sift_agg_fuse_expr_may_raise(r, nd);
			else if (io->i[0] == 1)
				bad = sift_agg_fuse_virtual_expr_may_raise(r, nd);
			else if (io->i[0] == 3)
				foreach_node(Aggref, a, (const List *) nd)
					bad |= tgv_gen_agg_raises(r, a, io->b[0]);
			else if (io->i[0] == 4)
				foreach_ptr(List, tq, (const List *) nd) {
					bad |= sift_agg_fuse_expr_may_raise(r, (const Node *) lsecond(tq));
					foreach_ptr(List, ql, (const List *) linitial(tq))
						foreach_ptr(Node, q, ql)
							bad |= sift_agg_fuse_virtual_expr_may_raise(r, IsA(q, List) ? linitial((List *) q) : q);
					foreach_ptr(List, al, (const List *) lthird(tq))
						foreach_ptr(Node, q, al)
							bad |= sift_agg_fuse_virtual_expr_may_raise(r, IsA(q, List) ? linitial((List *) q) : q);
				} else if (io->i[0] == 5)
				foreach_ptr(Node, q, (const List *) nd)
					bad |= sift_agg_fuse_virtual_expr_may_raise(r, IsA(q, List) ? linitial((List *) q) : q);
			else if (io->i[0] == 6)
				foreach_ptr(List, it, (const List *) nd) {
					if (linitial(it) && agg_planned_virtual_expr_may_raise_opt(r, linitial(it), true))
						bad = true;
					else if (sift_agg_fuse_virtual_expr_may_raise(r, linitial(it)))
						dr = true;
				}
			SIFT_OUT2(io->b, bad, dr);
		} else if (op == 1) {
			const List *oe = (const List *) io->p[0];
			const Node *ex = io->i[0] < list_length(oe) ? (const Node *) list_nth(oe, (int) io->i[0]) : NULL;
			const Oid	ty = ex ? exprType(ex) : (Oid) io->u[1];
			SIFT_OUT2(io->u + 1, OidIsValid(io->u[0]) ? get_opcode(io->u[0]) : InvalidOid, ty), io->b[0] = OidIsValid(ty) && agg_type_user_compared(ty);
		} else if (op == 2) {
			io->b[0] = OidIsValid(s->relid) && sift_store_ops_for_oid(s->relid, s->is_table) != NULL;
			if (cx->arm) {
				PlanRaiseWalk w = {.estate = cx->arm->state, .planned = cx->arm->state ? cx->arm->state->es_plannedstmt : NULL};
				io->b[1] = sift_agg_fuse_session_dependent(cx->arm), io->b[2] = false;
				if (!io->b[1] && !s->may_raise && IsA(cx->arm->plan, CustomScan) && x)
					foreach_ptr(Plan, cp, ((const CustomScan *) cx->arm->plan)->custom_plans)
						io->b[2] |= sift_agg_fuse_plan_may_raise(&w, cp, 0);
				io->b[3] = w.planned != NULL, io->u[0] = sift_agg_fuse_cursor_exec(cx->arm->state, cx->eflags) ? 1U : 0U;
			}
		} else if (op == 3) {
			SiftAggPgItem it;
			SiftAggCol *dst = (SiftAggCol *) unconstify(void *, io->p[0]);
			int			n = 0;
			sift_agg_pgexpr_item(s, &s->derive[io->i[0]], &it);
			for (int c = 0; c < it.nin && n < io->i[1]; c++)
				if (it.col[c].src == SAGG_SRC_ATTR && sift_agg_vatt_is_json(it.col[c].attno))
					dst[n++] = sift_agg_spec_vatt_col(s, it.col[c].attno, it.col[c].typid, it.col[c].scale);
			io->i[0] = n;
		} else if (op == 4) {
			const int	si = (int) io->i[0];
			const SiftStoreOps *ops = si < 0 ? sift_store_ops_for_oid(s->relid, s->is_table) : cx->sources[si].ops;
			const bool	is_tbl = si < 0 ? s->is_table : (cx->sources[si].index == NULL);
			Relation	host = si < 0 ? relation_open(s->relid, AccessShareLock) : (cx->sources[si].index ? cx->sources[si].index : cx->sources[si].heap);
			Bitmapset  *f8b = tgv_ints_to_bms((const int *) io->p[0], (int) io->i[1]), *exb = tgv_ints_to_bms((const int *) io->p[1], (int) io->i[2]);
			const bool	not_cheap = si < 0 && ops->jsonb && ops->jsonb->paths_plan_cheap && !ops->jsonb->paths_plan_cheap(host, is_tbl);
			const bool	has_f8 = ops->jsonb && ops->jsonb->float8_paths_bounded;
			volatile bool f8_ok = true, ex_ok = true;
			if (!not_cheap) {
				const bool	cp = sift_col_plan_begin();
				PG_TRY();
				{
					if (f8b && has_f8)
						f8_ok = ops->jsonb->float8_paths_bounded(host, is_tbl, f8b, 0x1p400);
					if (exb && (!f8b || (has_f8 && f8_ok)))
						ex_ok = ops->jsonb && ops->jsonb->paths_exact && ops->jsonb->paths_exact(host, is_tbl, exb);
				} PG_FINALLY();
				{
					sift_col_plan_end(cp);
				} PG_END_TRY();
			}
			if (si < 0)
				relation_close(host, AccessShareLock);
			bms_free(f8b), bms_free(exb), SIFT_OUT4(io->b, not_cheap, has_f8, f8_ok, ex_ok);
		} else if (op == 5) {
			EState	   *es = cx->arm ? cx->arm->state : cx->estate;
			PlanRaiseWalk w = {.estate = es, .planned = es ? es->es_plannedstmt : NULL, .target_mask = (uint8) io->u[0]};
			io->b[0] = w.planned && sift_agg_fuse_plan_exec_unconditional(&w, w.planned->planTree, cx->arm ? cx->arm->plan : cx->arm_plan, (uint8) io->u[0], io->b[0]);
		} else if (op == 7) {
			Bitmapset  *paths = tgv_ints_to_bms((const int *) io->p[0], (int) io->i[0]);
			io->b[0] = cx->fact->ops->jsonb->recordset_exact(cx->fact->index ? cx->fact->index : cx->fact->heap, s->is_table, x->elem.group_leaf, paths), bms_free(paths);
		} else if (op == 9) {
			const Plan *p = (const Plan *) io->p[0];
			const List *kids = IsA(p, Append) ? ((const Append *) p)->appendplans : IsA(p, MergeAppend) ? ((const MergeAppend *) p)->mergeplans : IsA(p, CustomScan) ? ((const CustomScan *) p)->custom_plans : NIL;
			SIFT_OUT4(io->p, IsA(p, SubqueryScan) ? ((const SubqueryScan *) p)->subplan : p->lefttree, IsA(p, SubqueryScan) ? p->lefttree : IsA(p, NestLoop) ? NULL : p->righttree, kids, p->initPlan), SIFT_OUT2(io->i, list_length(p->initPlan), list_length(kids));
		} else if (op == 10) {
			uint32	   *dst = (uint32 *) unconstify(void *, io->p[1]);
			int			skip = (int) io->i[0], cap = (int) io->i[1], got = 0, seen = 0, m = -1;
			if (io->b[0]) {
				foreach_int(pid, (const List *) io->p[0])
					if (seen++ >= skip && got < cap)
						dst[got++] = (uint32) pid;
			} else
				while ((m = bms_next_member((const Bitmapset *) io->p[0], m)) >= 0)
					if (seen++ >= skip && got < cap)
						dst[got++] = (uint32) m;
			io->b[0] = seen > skip + got, io->i[0] = got;
		} else if (op == 11 && io->b[0]) {
			const SubPlan *sp = list_nth_node(SubPlan, (const List *) io->p[0], (int) io->i[0]);
			const PlannedStmt *pl = cx->estate->es_plannedstmt;
			const Plan *sub = !sp->parParam && !sp->args && sp->plan_id >= 1 && sp->plan_id <= list_length(pl->subplans) ? list_nth(pl->subplans, sp->plan_id - 1) : NULL;
			io->b[0] = sub != NULL, SIFT_OUT2(io->p, sub ? sub->extParam : NULL, sub ? sp->setParam : NIL);
		} else
			(void) (op == 6 ? (io->b[0] = s->relid == RelationGetRelid(cx->fact->index ? cx->fact->index : cx->fact->heap) && s->is_table == (cx->fact->index == NULL) && cx->fact->ops->jsonb->recordset_exact && equal(x->elem_names, cx->fact->spec->ext->elem_names)) : op == 8 ? (SIFT_OUT2(io->p, cx->estate->es_plannedstmt->planTree, cx->arm_plan->extParam), 0) : op == 11 ? (io->p[0] = list_nth((const List *) io->p[0], (int) io->i[0]), 0) : op == 12 ? (io->p[0] = ((const SiftAggScanSrc *) io->p[0])->spec, 0) : (SIFT_OUT2(io->b, cx->arm_plan && cx->arm_plan->extParam, cx->estate && cx->estate->es_plannedstmt), 0));
	} SIFT_HOST_CATCH();
	return st;
}
/* ---- 3. Vexpr, Jsonb-Order & Group-Order ---- */
SiftStatus sift_tgv_vx_row_try(uint32 op, TgvIo *io, void **host_err_out, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	MemoryContext old = CurrentMemoryContext;
	MemoryContext bcx = (op != 4 && op != 5 && io->p[0] != NULL) ? (MemoryContext) io->p[0] : old;
	const uint32 ho = InterruptHoldoffCount, cho = QueryCancelHoldoffCount;
	*host_err_out = NULL;
	SIFT_PG_TRY_QUIET();
	{
		if (bcx != old)
			MemoryContextSwitchTo(bcx);
		if (op == 6) {
			char		sb[128];
			const uint32 sl = (uint32) io->u[0];
			text	   *t = sl <= 126 ? (SET_VARSIZE_SHORT(sb, sl + VARHDRSZ_SHORT), memcpy(sb + VARHDRSZ_SHORT, io->p[1], sl), (text *) sb) : cstring_to_text_with_len((const char *) io->p[1], (int) sl);
			io->b[1] = DatumGetBool(DirectFunctionCall2Coll(io->b[0] ? texticlike : textlike, (Oid) io->u[1], PointerGetDatum(t), PointerGetDatum(io->p[2])));
			if (t != (text *) sb)
				pfree(t);
		} else if (op == 7) {
			const uint32 sl = (uint32) io->u[0];
			pg_wchar	ws[512], *wb = sl < 512 ? ws : palloc((size_t) (sl + 1) * sizeof(pg_wchar));
			int			wl = pg_mb2wchar_with_len((const char *) io->p[1], wb, (int) sl), rc;
			regex_t    *re = io->p[3] ? (regex_t *) io->p[3] : RE_compile_and_cache((text *) io->p[2], (int) io->i[0], (Oid) io->u[1]);
			io->p[3] = re, rc = pg_regexec(re, wb, (size_t) wl, 0, NULL, 0, NULL, 0);
			if (wb != ws)
				pfree(wb);
			if (rc != REG_OKAY && rc != REG_NOMATCH) {
				char		eb[100];
				pg_regerror(rc, re, eb, sizeof(eb));
				ereport(ERROR, (errcode(ERRCODE_INVALID_REGULAR_EXPRESSION), errmsg("regular expression failed: %s", eb)));
			}
			io->b[0] = rc == REG_OKAY;
		} else if (op == 8) {
			const uint32 kl = (uint32) io->u[1];
			char		kb[128];
			Datum		kd = kl <= 126 ? (SET_VARSIZE_SHORT(kb, kl + VARHDRSZ_SHORT), memcpy(kb + VARHDRSZ_SHORT, io->p[1], kl), PointerGetDatum(kb)) : PointerGetDatum(cstring_to_text_with_len((const char *) io->p[1], (int) kl));
			FmgrInfo	fl;
			Datum		res;
			LOCAL_FCINFO(fc, 2);
			fmgr_info(F_JSONB_OBJECT_FIELD_TEXT, &fl);
			InitFunctionCallInfoData(*fc, &fl, 2, InvalidOid, NULL, NULL);
			fc->args[0] = (NullableDatum) {.value = (Datum) io->u[0], .isnull = false}, fc->args[1] = (NullableDatum) {.value = kd, .isnull = false};
			res = jsonb_object_field_text(fc);
			if (kl > 126)
				pfree(DatumGetPointer(kd));
			io->b[0] = fc->isnull;
			if (!fc->isnull) {
				text	   *t = DatumGetTextPP(res);
				io->p[2] = VARDATA_ANY(t), io->u[2] = VARSIZE_ANY_EXHDR(t);
			}
		} else if (op == 9) {
			char	   *cv = io->b[0] ? str_toupper((const char *) io->p[1], (size_t) io->u[0], (Oid) io->u[1]) : str_tolower((const char *) io->p[1], (size_t) io->u[0], (Oid) io->u[1]);
			io->p[2] = cv, io->u[2] = (uint32) strlen(cv);
		} else
			(void) (op == 1 ? (io->u[3] = (uint64) (io->u[2] == VOP_ADD ? DirectFunctionCall2(numeric_add, (Datum) io->u[0], (Datum) io->u[1]) : io->u[2] == VOP_SUB ? DirectFunctionCall2(numeric_sub, (Datum) io->u[0], (Datum) io->u[1]) : io->u[2] == VOP_MUL ? DirectFunctionCall2(numeric_mul, (Datum) io->u[0], (Datum) io->u[1]) : io->u[2] == VOP_NEG ? DirectFunctionCall1(numeric_uminus, (Datum) io->u[0]) : DirectFunctionCall1(numeric_abs, (Datum) io->u[0]))) : op == 2 ? (io->u[0] = (uint64) (io->i[0] == 0 ? DirectFunctionCall1(int4_numeric, Int32GetDatum((int32) io->i[1])) : io->i[0] == 1 ? DirectFunctionCall1(int8_numeric, Int64GetDatum(io->i[1])) : DirectFunctionCall3(numeric_in, CStringGetDatum((const char *) io->p[1]), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1)))) : op == 3 ? (io->i[0] = DatumGetInt32(DirectFunctionCall2(numeric_cmp, (Datum) io->u[0], (Datum) io->u[1])), 0) : op == 4 ? (io->u[0] = (uint64) DirectFunctionCall3(numeric_in, CStringGetDatum((const char *) io->p[0]), ObjectIdGetDatum(InvalidOid), Int32GetDatum(-1))) : (io->i[0] = varstr_cmp((const char *) io->p[0], (int) io->u[0], (const char *) io->p[1], (int) io->u[1], (Oid) io->u[2]), 0));
		MemoryContextSwitchTo(old);
	} SIFT_PG_CATCH_QUIET();
	{
		if (ERRCODE_TO_CATEGORY(geterrcode()) == ERRCODE_DATA_EXCEPTION && op != 4)
			InterruptHoldoffCount = ho, QueryCancelHoldoffCount = cho, MemoryContextSwitchTo(bcx), *host_err_out = CopyErrorData(), MemoryContextSwitchTo(old), FlushErrorState();
		else
			MemoryContextSwitchTo(old), st = sift_pg_capture_error(err);
	} SIFT_PG_END_TRY_QUIET();
	return st;
}
static bool direct_child_w(Node *n, List **out) { return n != NULL ? ((*out = lappend(*out, n)), false) : false; }
static int jcol_read_c(const AggPlan *p, const SiftAggCol *c) { return sift_agg_json_check_safe(p, c) ? -1 : c->jmember > 0 ? SIFT_AGG_JVIRT_SPAN + sift_agg_col_input_attno(c) - SIFT_AGG_JMEMBER_VATT : (c->jleaf > 0 && !c->jtype && (c->jint || c->jsonb_cast || c->typid == FLOAT8OID) ? c->jleaf : -1); }
static int jvatt_read_c(const AggPlan *p, int att) { return sift_agg_vatt_is_member(att) ? (sift_agg_json_check_vatt_safe(p, att) ? -1 : SIFT_AGG_JVIRT_SPAN + att - SIFT_AGG_JMEMBER_VATT) : sift_agg_vatt_raises(att) ? (sift_agg_json_check_vatt_safe(p, att) ? -1 : sift_agg_vatt_leaf(att)) : -1; }
SiftStatus sift_tgv_jorder_op(uint32 op, uint64 a, uint64 b, uint64 c pg_attribute_unused(), uint64 *out, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		const AggPlan *p = (const AggPlan *) (uintptr_t) a;
		if (op == 8) {
			const SiftAggDerive *d = &p->spec.derive[(int) b - 1];
			List	   *l = NIL;
			if (d->kind != SVD_PG_EXPR) {
				l = lappend_int(l, jcol_read_c(p, &d->src));
				for (int i = 0; i < d->ncond; i++)
					l = lappend_int(l, jcol_read_c(p, &d->cond[i]));
			} else {
				SiftAggPgItem it;
				sift_agg_pgexpr_item(&p->spec, d, &it);
				for (int i = 0; i < it.nin; i++) {
					int			rd = jvatt_read_c(p, it.col[i].attno);
					l = lappend_int(l, rd >= 0 ? rd : jcol_read_c(p, &it.col[i]));
				}
			}
			out[0] = SIFT_U64_PTR(l);
		} else if (op == 25) {
			List	   *l = NIL;
			(void) expression_tree_walker((Node *) (uintptr_t) a, direct_child_w, &l), out[0] = SIFT_U64_PTR(l);
		} else if (op == 28) {
			QualCost	qc;
			double		tot;
			cost_qual_eval_node(&qc, (Node *) ((const RestrictInfo *) (uintptr_t) b)->clause, p->root);
			tot = qc.startup + qc.per_tuple, memcpy(&out[0], &tot, sizeof(double));
		} else if (op == 31) {
			AggPlan    *mp = (AggPlan *) (uintptr_t) a;
			const Query *q = mp->root->parse;
			bool		ok = true;
			foreach_node(SortGroupClause, sgc, list_copy_head(q->sortClause, mp->spec.ntopk))
				if (agg_planned_expr_may_raise(mp->root, sift_agg_strip_safe_json_casts(mp, (Node *) sift_agg_plan_json_vars(mp, (Expr *) get_sortgroupclause_expr(sgc, q->targetList), true))))
					ok = false;
			foreach_node(TargetEntry, te, q->targetList)
				if (ok && contain_window_function((Node *) te->expr) && agg_planned_expr_may_raise(mp->root, sift_agg_strip_safe_json_casts(mp, (Node *) sift_agg_plan_json_vars(mp, te->expr, true))))
					ok = false;
			if (ok && b == 0 && mp->spec.vqual && agg_planned_qual_may_raise(mp->root, sift_agg_strip_safe_json_casts(mp, (Node *) mp->spec.vqual)))
				ok = false;
			out[0] = ok ? 1 : 0;
		} else if (op == 1) {
			const SiftJsonbOps *j = p->ops ? p->ops->jsonb : NULL;
			SIFT_OUT4(out, SIFT_U64_PTR(&p->spec), SIFT_U64_PTR(p->xseed), SIFT_U64_PTR(p->rel->baserestrictinfo), (p->text ? 1 : 0) | (j ? 2 : 0) | (j && j->raise_after_quals ? 4 : 0) | (j && j->raise_after_filter ? 8 : 0) | (j && j->raise_in_groups ? 16 : 0) | (j && j->tests_raise_in_groups ? 32 : 0) | (j && j->unnest_raise_rows ? 64 : 0));
		} else if (op == 29) {
			const RestrictInfo *ri = (const RestrictInfo *) (uintptr_t) b;
			SIFT_OUT4(out, ri->pseudoconstant ? 1 : 0, SIFT_U64_PTR(ri->clause), SIFT_U64_PTR(sift_agg_guarded_qual(p->root, p->rel, ri)), list_member_ptr(p->batch_quals, ri) ? 1 : 0), out[4] = sift_agg_unnest_test_ri(p, ri) ? 1 : 0;
		} else
			(void) (op == 2 ? (out[0] = sift_agg_json_check_safe(p, (const SiftAggCol *) (uintptr_t) b) ? 1 : 0) : op == 9 ? (out[0] = (p->leaves.schema && (int) b <= p->leaves.schema->ncols && p->leaves.schema->cols[(int) b - 1].kind == SIFT_COLK_GROUP) ? 1 : 0) : op == 12 ? (out[0] = (uint64) (int64) jvatt_read_c(p, (int) (int64) b)) : op == 15 ? (out[0] = (uint64) (int64) (SIFT_AGG_JVIRT_SPAN + (sift_agg_member_col(&p->spec, (int) (int64) b).jsonb_cast ? (int) sift_agg_member_col(&p->spec, (int) (int64) b).typid : 0))) : op == 16 ? (out[0] = (a && IsA((const Node *) (uintptr_t) a, Const) && DatumGetBool(((const Const *) (uintptr_t) a)->constvalue)) ? 1 : 0) : op == 20 ? (SIFT_OUT3(out, SIFT_U64_PTR(((const CaseExpr *) (uintptr_t) a)->arg), SIFT_U64_PTR(((const CaseExpr *) (uintptr_t) a)->args), SIFT_U64_PTR(((const CaseExpr *) (uintptr_t) a)->defresult)), 0) : op == 21 ? (SIFT_OUT2(out, SIFT_U64_PTR(((const CaseWhen *) (uintptr_t) a)->expr), SIFT_U64_PTR(((const CaseWhen *) (uintptr_t) a)->result)), 0) : op == 22 ? (out[0] = ((const CoalesceExpr *) (uintptr_t) a)->args ? SIFT_U64_PTR(linitial(((const CoalesceExpr *) (uintptr_t) a)->args)) : 0) : op == 23 ? (SIFT_OUT2(out, ((const RowCompareExpr *) (uintptr_t) a)->largs ? SIFT_U64_PTR(linitial(((const RowCompareExpr *) (uintptr_t) a)->largs)) : 0, ((const RowCompareExpr *) (uintptr_t) a)->rargs ? SIFT_U64_PTR(linitial(((const RowCompareExpr *) (uintptr_t) a)->rargs)) : 0), 0) : op == 24 ? (out[0] = SIFT_U64_PTR(((const JsonExpr *) (uintptr_t) a)->formatted_expr)) : op == 26 ? (out[0] = contain_leaked_vars((Node *) (uintptr_t) a) ? 1 : 0) : op == 27 ? (out[0] = contain_subplans((Node *) (uintptr_t) a) ? 1 : 0) : op == 30 ? (out[0] = SIFT_U64_PTR(sift_agg_plan_json_vars((AggPlan *) (uintptr_t) a, (const Expr *) (uintptr_t) b, true))) : (out[0] = sift_agg_expr_has_jsonb((Node *) (uintptr_t) a) ? 1 : 0));
	} SIFT_HOST_CATCH();
	return st;
}
static void tgv_vx_op_1(TgvIo *io) {
	const Node *e = (const Node *) io->p[0];
	check_stack_depth();
	if (IsA(e, RestrictInfo))
		io->i[0] = 1, io->p[1] = ((const RestrictInfo *) e)->clause;
	else if (IsA(e, Var))
		SIFT_OUT3(io->i, 2, ((const Var *) e)->vartypmod, ((const Var *) e)->varattno), SIFT_OUT4(io->u, ((const Var *) e)->vartype, sift_base_type(((const Var *) e)->vartype), ((const Var *) e)->varno, ((const Var *) e)->varlevelsup);
	else if (IsA(e, Const))
		SIFT_OUT2(io->i, 3, ((const Const *) e)->consttypmod), io->u[0] = ((const Const *) e)->consttype, io->u[4] = (uint64) ((const Const *) e)->constvalue, io->b[0] = ((const Const *) e)->constisnull;
	else if (IsA(e, Param))
		SIFT_OUT2(io->i, 4, ((const Param *) e)->paramtypmod), SIFT_OUT2(io->u, ((const Param *) e)->paramtype, sift_base_type(((const Param *) e)->paramtype));
	else if (IsA(e, RelabelType))
		io->i[0] = 5, SIFT_OUT2(io->u, sift_base_type(exprType(e)), sift_base_type(exprType((Node *) ((const RelabelType *) e)->arg))), io->p[1] = ((const RelabelType *) e)->arg;
	else if (IsA(e, CaseTestExpr))
		io->i[0] = 6;
	else if (IsA(e, OpExpr) || IsA(e, DistinctExpr)) {
		const OpExpr *oe = (const OpExpr *) e;
		SIFT_OUT2(io->i, IsA(e, DistinctExpr) ? 8 : 7, list_length(oe->args)), io->p[4] = sift_pg_catalog_opname(oe->opno, oe->opfuncid), io->p[1] = oe->args;
		SIFT_OUT4(io->u, io->i[1] >= 1 ? sift_base_type(exprType(linitial(oe->args))) : 0, io->i[1] >= 2 ? sift_base_type(exprType(lsecond(oe->args))) : 0, sift_base_type(oe->opresulttype), oe->inputcollid);
	} else if (IsA(e, ScalarArrayOpExpr)) {
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) e;
		const Oid	eq = sa->useOr ? sa->opno : get_negator(sa->opno);
		const Node *arr = lsecond(sa->args);
		io->i[0] = 9, io->p[4] = get_opname(eq), io->p[1] = linitial(sa->args);
		SIFT_OUT2(io->b, sa->useOr, IsA(arr, Const) && get_func_namespace(get_opcode(eq)) == PG_CATALOG_NAMESPACE);
		SIFT_OUT2(io->u, sift_base_type(exprType(linitial(sa->args))), IsA(arr, Const) ? sift_base_type(get_element_type(((const Const *) arr)->consttype)) : InvalidOid);
	} else if (IsA(e, FuncExpr)) {
		const FuncExpr *f = (const FuncExpr *) e;
		SIFT_OUT2(io->i, 10, list_length(f->args)), io->p[1] = f->args, io->u[2] = sift_base_type(f->funcresulttype);
		io->p[4] = (f->funcid >= FirstGenbkiObjectId && get_func_namespace(f->funcid) != PG_CATALOG_NAMESPACE) ? NULL : get_func_name(f->funcid);
		if (io->i[1] == 1)
			io->u[3] = exprType(linitial(f->args)), io->u[0] = sift_base_type((Oid) io->u[3]);
	} else if (IsA(e, BoolExpr))
		SIFT_OUT2(io->i, 11, list_length(((const BoolExpr *) e)->args)), io->u[0] = (uint32) ((const BoolExpr *) e)->boolop, io->p[1] = ((const BoolExpr *) e)->args;
	else if (IsA(e, NullTest))
		io->i[0] = 12, SIFT_OUT2(io->b, ((const NullTest *) e)->argisrow, ((const NullTest *) e)->nulltesttype == IS_NULL), io->p[1] = ((const NullTest *) e)->arg;
	else if (IsA(e, CaseExpr))
		SIFT_OUT2(io->i, 13, list_length(((const CaseExpr *) e)->args)), SIFT_OUT3(io->p + 1, ((const CaseExpr *) e)->args, ((const CaseExpr *) e)->arg, ((const CaseExpr *) e)->defresult);
	else if (IsA(e, CoalesceExpr))
		SIFT_OUT2(io->i, 14, list_length(((const CoalesceExpr *) e)->args)), io->p[1] = ((const CoalesceExpr *) e)->args;
}
SiftStatus sift_tgv_vx_op(uint32 op, TgvIo *io, SiftErrBuf *err) {
	SiftStatus	st = SIFT_STATUS_OK;
	SIFT_HOST_TRY(err, st) {
		if (op == 1)
			tgv_vx_op_1(io);
		else if (op == 2) {
			SiftAggInput *in = (SiftAggInput *) io->p[0];
			if (io->i[0] == 0) {
				const IndexOptInfo *ix = (const IndexOptInfo *) io->p[1];
				in->indexoid = ix->indexoid, in->nkeys = ix->ncolumns;
				for (int i = 0; i < ix->ncolumns; i++)
					in->keys[i] = ix->indexkeys[i];
			} else if (io->i[0] == 1) {
				Relation	idx = (Relation) io->p[1];
				in->indexoid = RelationGetRelid(idx), in->nkeys = idx->rd_index->indnatts;
				memcpy(in->keys, idx->rd_index->indkey.values, in->nkeys * sizeof(AttrNumber));
			} else
				in->indexoid = RelationGetRelid((Relation) io->p[1]), in->is_table = true, in->nkeys = RelationGetDescr((Relation) io->p[1])->natts;
		} else if (op == 5 || op == 18 || op == 30) {
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[0]);
			if (op == 5)
				io->u[1] = (uint64) datumCopy((Datum) io->u[0], false, -1);
			else if (op == 18)
				io->p[2] = cstring_to_text_with_len((const char *) io->p[1], (int) io->u[0]), io->i[0] = REG_ADVANCED | (io->b[1] ? REG_ICASE : 0);
			else {
				Datum		cp = datumCopy((Datum) io->u[0], false, -1);
				io->b[0] = numeric_is_nan(DatumGetNumeric(cp)), io->u[1] = (uint64) cp;
			}
			MemoryContextSwitchTo(old);
		} else if (op == 6) {
			if (!io->b[0]) {
				Numeric		num = DatumGetNumeric((Datum) io->u[0]);
				io->b[0] = numeric_is_nan(num) || numeric_is_inf(num);
				if (!io->b[0])
					io->i[1] = DatumGetInt32(DirectFunctionCall1(numeric_scale, (Datum) io->u[0]));
			} else {
				bool		bad = false;
				io->i[2] = sift_numeric_int8(sift_numeric_mul(DatumGetNumeric((Datum) io->u[0]), int64_to_numeric(io->i[0]), &bad), &bad), io->b[1] = bad;
			}
		} else if (op == 8) {
			const Param *p = (const Param *) io->p[0];
			Datum		val = (Datum) 0;
			bool		isnull = true;
			if (p->paramkind == PARAM_EXEC) {
				EState	   *es = (EState *) io->p[2];
				io->b[0] = true;
				if (es && es->es_param_exec_vals) {
					ParamExecData *prm = &es->es_param_exec_vals[p->paramid];
					if (prm->execPlan)
						ExecSetParamPlan(prm->execPlan, GetPerTupleExprContext(es));
					val = prm->value, isnull = prm->isnull;
				}
			} else if (p->paramkind == PARAM_EXTERN)
				io->b[0] = !io->p[1] || sift_agg_param_value((ParamListInfo) io->p[1], p, &val, &isnull);
			io->u[0] = (uint64) val, io->b[1] = isnull;
		} else if (op == 9) {
			pg_tz	   *tzp = io->b[0] ? sift_agg_resolve_tz((const char *) io->p[1]) : session_timezone;
			if (io->b[0])
				io->b[1] = tzp != NULL, io->b[2] = tzp != NULL && zone_is_utc(tzp);
			if (tzp && (!io->b[0] || !io->b[2]))
				io->p[2] = zone_open((MemoryContext) io->p[0], tzp);
		} else if (op == 10) {
			const Node *e = (const Node *) io->p[0];
			io->u[0] = sift_base_type(exprType(e));
			if (io->b[0] && IsA(e, FuncExpr)) {
				const FuncExpr *f = (const FuncExpr *) e;
				const char *fn;
				if (list_length(f->args) == 1 && (f->funcid < FirstGenbkiObjectId || get_func_namespace(f->funcid) == PG_CATALOG_NAMESPACE) && (fn = get_func_name(f->funcid)) && (!strcmp(fn, "timestamptz") || !strcmp(fn, "timestamp")) && exprType(linitial(f->args)) == DATEOID)
					io->p[1] = linitial(f->args);
			}
		} else if (op == 11) {
			const Node *e = (const Node *) io->p[0];
			while (IsA(e, RelabelType))
				e = (const Node *) ((const RelabelType *) e)->arg;
			io->b[0] = IsA(e, Const);
			if (io->b[0])
				io->u[0] = (uint64) ((const Const *) e)->constvalue, io->b[1] = ((const Const *) e)->constisnull;
		} else if (op == 14) {
			const Const *arr = (const Const *) lsecond(((const ScalarArrayOpExpr *) io->p[0])->args);
			Datum	   *el = NULL;
			bool	   *nulls = NULL;
			int			n = 0;
			io->b[0] = arr->constisnull, io->u[0] = get_element_type(arr->consttype);
			if (!arr->constisnull) {
				ArrayType  *at = DatumGetArrayTypeP(arr->constvalue);
				if (ArrayGetNItems(ARR_NDIM(at), ARR_DIMS(at)) > io->i[0])
					io->b[1] = true;
				else
					sift_agg_array_elems(at, &el, &nulls, &n);
			}
			io->i[1] = n, SIFT_OUT2(io->p + 1, el, nulls);
		} else if (op == 15) {
			SiftAggVexpr *out = (SiftAggVexpr *) io->p[3];
			SiftAggInput *in = (SiftAggInput *) (uintptr_t) io->u[1];
			sift_agg_bounds_of((const Node *) io->p[1], (Index) io->u[0], (ParamListInfo) io->p[2], in, &out->nbounds, out->bound);
			if (out->nsets < SIFT_AGG_MAX_SETS && (sift_agg_or_ranges_of((MemoryContext) io->p[0], (const Node *) io->p[1], (Index) io->u[0], (ParamListInfo) io->p[2], in, &out->set[out->nsets]) || sift_agg_null_range_of((MemoryContext) io->p[0], (const Node *) io->p[1], (Index) io->u[0], (ParamListInfo) io->p[2], in, &out->set[out->nsets])))
				out->nsets++;
			if (out->ninsets < SIFT_AGG_MAX_INSETS && sift_agg_inset_of((MemoryContext) io->p[0], (const Node *) io->p[1], (Index) io->u[0], (ParamListInfo) io->p[2], in, &out->inset[out->ninsets]))
				out->ninsets++, io->b[0] = true;
		} else if (op == 19) {
			const Node *e = (const Node *) io->p[0];
			if (io->i[0] == 1 || io->i[0] == 4) {
				while (e && IsA(e, RelabelType))
					e = (const Node *) ((const RelabelType *) e)->arg;
				if (io->i[0] == 1 && e && IsA(e, Const) && !((const Const *) e)->constisnull && (sift_base_type(((const Const *) e)->consttype) == TEXTOID || sift_base_type(((const Const *) e)->consttype) == VARCHAROID)) {
					text	   *t = DatumGetTextPP(((const Const *) e)->constvalue);
					io->b[0] = true, io->p[1] = VARDATA_ANY(t), io->u[0] = VARSIZE_ANY_EXHDR(t);
				} else if (io->i[0] == 4) {
					io->p[1] = unconstify(Node *, e);
					if (e && IsA(e, Const)) {
						io->i[1] = ((const Const *) e)->constisnull ? 1 : 2, io->u[0] = ((const Const *) e)->consttype;
						if (io->i[1] == 2 && io->u[0] == UNKNOWNOID)
							io->p[2] = DatumGetCString(((const Const *) e)->constvalue), io->u[1] = (uint32) strlen((const char *) io->p[2]);
					}
				}
			} else
				(void) (io->i[0] == 0 ? (io->u[0] = sift_base_type(exprType(e))) : io->i[0] == 2 ? (io->u[0] = ((const FuncExpr *) e)->inputcollid, io->b[0] = ((const FuncExpr *) e)->funcvariadic) : (io->p[1] = (io->i[1] == 1 && IsA(linitial((const List *) e), ArrayExpr)) ? ((const ArrayExpr *) linitial((const List *) e))->elements : io->p[0], 0));
		} else if (op == 23) {
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[0]);
			const SiftAggSpec *spec = (const SiftAggSpec *) io->p[1];
			TupleDesc	node_d = ((TupleTableSlot *) io->p[2])->tts_tupleDescriptor, d;
			ExprState **exprs = (ExprState **) io->p[3];
			int			ne = 0;
			for (int i = 0; i < spec->nord; i++)
				ne += (spec->ord_expr && list_nth(spec->ord_expr, i));
			d = CreateTemplateTupleDesc(node_d->natts + ne);
			for (int a = 0; a < node_d->natts; a++)
				TupleDescCopyEntry(d, a + 1, node_d, a + 1);
			for (int i = 0, a = node_d->natts; i < spec->nord; i++) {
				const Node *e = spec->ord_expr ? (const Node *) list_nth(spec->ord_expr, i) : NULL;
				exprs[i] = e ? ExecInitExpr((Expr *) e, NULL) : NULL;
				if (e)
					TupleDescInitEntry(d, ++a, NULL, exprType(e), exprTypmod(e), 0), TupleDescInitEntryCollation(d, a, exprCollation(e));
			}
			sift_tupdesc_finalize(d), SIFT_OUT2(io->p + 4, d, MakeSingleTupleTableSlot(d, &TTSOpsVirtual)), SIFT_OUT2(io->u, SIFT_U64_PTR(MakeSingleTupleTableSlot(d, &TTSOpsMinimalTuple)), SIFT_U64_PTR(CreateStandaloneExprContext())), io->i[0] = node_d->natts, MemoryContextSwitchTo(old);
		} else if (op == 24) {
			MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[0]);
			TupleTableSlot *slot = (TupleTableSlot *) io->p[1], *in = (TupleTableSlot *) io->p[2];
			ExprContext *ec = (ExprContext *) io->p[3];
			ExprState **exprs = (ExprState **) io->p[4];
			const int	natts = (int) io->i[0], nord = (int) io->i[1];
			bool		got = io->b[0] ? sift_agg_group_next((SiftAggGroup *) io->p[5], slot->tts_values, slot->tts_isnull) : ((SiftAggGroupNext) (uintptr_t) io->u[0])(io->p[5], slot);
			io->b[1] = got;
			if (got) {
				ExecClearTuple(in), memcpy(in->tts_values, slot->tts_values, natts * sizeof(Datum)), memcpy(in->tts_isnull, slot->tts_isnull, natts * sizeof(bool)), memset(in->tts_isnull + natts, true, (in->tts_tupleDescriptor->natts - natts) * sizeof(bool)), ExecStoreVirtualTuple(in), ec->ecxt_scantuple = in;
				for (int i = 0, a = natts; i < nord; i++)
					if (exprs[i])
						in->tts_values[a] = ExecEvalExpr(exprs[i], ec, &in->tts_isnull[a]), a++;
				ResetExprContext(ec);
			}
			MemoryContextSwitchTo(old);
		} else if (op == 27) {
			const SiftAggScanSrc *src = (const SiftAggScanSrc *) io->p[0];
			HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(src->heap)), Int16GetDatum(src->index->rd_index->indkey.values[(int) io->i[0] - 1]), BoolGetDatum(false));
			io->f[0] = 0, io->b[0] = HeapTupleIsValid(tp);
			if (io->b[0]) {
				AttStatsSlot mcv;
				io->f[1] = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct, io->u[0] = (uint64) src->heap->rd_rel->reltuples;
				if (get_attstatsslot(&mcv, tp, STATISTIC_KIND_MCV, InvalidOid, ATTSTATSSLOT_NUMBERS))
					io->f[0] = mcv.nnumbers > 0 ? mcv.numbers[0] * src->heap->rd_rel->reltuples : 0, free_attstatsslot(&mcv);
				ReleaseSysCache(tp);
			}
		} else if (op == 28 && io->i[0] > 2) {
			SiftAggSweepLead *lead = (SiftAggSweepLead *) io->p[5];
			bool		rev = false;
			get_equality_op_for_ordering_op((Oid) io->u[0], &rev), lead->desc = rev, lead->nulls_first = io->b[0];
			io->p[0] = sift_agg_sweep_begin((const SiftAggSpec *) io->p[0], (const SiftAggScanSrc *) io->p[1], (Snapshot) io->p[2], (SiftAggScanStats *) io->p[3], (TupleDesc) io->p[4], lead);
		} else
			(void) (op == 3 ? (SIFT_OUT2(io->i, ((const Var *) io->p[0])->varattno, ((const Var *) io->p[0])->vartypmod), io->u[0] = sift_base_type(((const Var *) io->p[0])->vartype)) : op == 4 ? (io->b[0] = sift_agg_input_holds((const SiftAggInput *) io->p[0], (int) io->i[0], (SiftAggClass) io->u[0])) : op == 7 ? (io->p[0] = VARDATA_ANY(DatumGetTextPP((Datum) io->u[0])), io->u[1] = VARSIZE_ANY_EXHDR(DatumGetTextPP((Datum) io->u[0]))) : op == 12 ? (io->p[1] = list_nth((const List *) io->p[0], (int) io->i[0]), 0) : op == 13 ? (SIFT_OUT2(io->p + 1, ((const CaseWhen *) list_nth((const List *) io->p[0], (int) io->i[0]))->expr, ((const CaseWhen *) list_nth((const List *) io->p[0], (int) io->i[0]))->result), 0) : op == 16 ? (io->b[0] = io->p[0] && IsA(io->p[0], Const) && !((const Const *) io->p[0])->constisnull && ((const Const *) io->p[0])->consttype == TEXTOID, io->b[0] ? (void) (io->p[1] = TextDatumGetCString(((const Const *) io->p[0])->constvalue)) : (void) 0, 0) : op == 17 ? (SIFT_OUT4(io->b, OidIsValid((Oid) io->u[0]) && sift_collate_is_c((Oid) io->u[0]), OidIsValid((Oid) io->u[0]) && sift_collation_deterministic((Oid) io->u[0]), !OidIsValid((Oid) io->u[0]) || sift_ctype_is_c((Oid) io->u[0]), OidIsValid((Oid) io->u[0]) && sift_collation_ascii_lower((Oid) io->u[0])), 0) : op == 20 ? (io->i[0] = list_length((const List *) io->p[0]), 0) : op == 21 ? (sift_in_set_add_numeric((SiftInSet *) io->p[0], (Datum) io->u[0], (int) io->i[0]), 0) : op == 22 ? (io->u[1] = sift_vexpr_filter((SiftVexprCtx *) io->p[0], (const SiftVexprProg *) io->p[1], &(const SiftVexprIn) {.cols = (const SiftVec *) io->p[2], .masks = (const SiftVexprMaskIn *) io->p[3]}, (uint64 *) io->p[4], (uint16) io->u[0])) : op == 25 ? (slot_getsomeattrs((TupleTableSlot *) io->p[0], (int) io->i[0]), memcpy(((TupleTableSlot *) io->p[1])->tts_values, ((TupleTableSlot *) io->p[0])->tts_values, (int) io->i[0] * sizeof(Datum)), memcpy(((TupleTableSlot *) io->p[1])->tts_isnull, ((TupleTableSlot *) io->p[0])->tts_isnull, (int) io->i[0] * sizeof(bool)), 0) : op == 26 ? (io->p[0] ? sift_agg_sweep_end((SiftAggSweep *) io->p[0]) : (void) 0, ExecDropSingleTupleTableSlot((TupleTableSlot *) io->p[1]), ExecDropSingleTupleTableSlot((TupleTableSlot *) io->p[2]), FreeExprContext((ExprContext *) io->p[3], true), 0) : op == 28 ? (io->i[0] == 0 ? (io->b[0] = ((const SiftAggScanSrc *) io->p[0])->index != NULL, io->f[0] = (double) get_hash_memory_limit(), 0) : io->i[0] == 1 ? (io->p[1] = sift_agg_sweep_next((SiftAggSweep *) io->p[0]), 0) : (sift_agg_sweep_done((SiftAggSweep *) io->p[0], (SiftAggGroup *) io->p[1]), io->u[0] = sift_agg_sweep_spills((SiftAggSweep *) io->p[0]))) : (SIFT_OUT3(io->b, ((const ExplainState *) io->p[0])->analyze, ((const ExplainState *) io->p[0])->format == EXPLAIN_FORMAT_TEXT, ((const ExplainState *) io->p[0])->verbose), 0));
	} SIFT_HOST_CATCH();
	return st;
}
typedef struct SiftCoreBArgs {
	void	   *p0, *p1, *p2, *p3, *p4;
	int64		i0, i1;
	uint64		u0, u1, u2;
	double		d0, d1;
	bool		b0, b1;
} SiftCoreBArgs;
typedef struct CohortPrepReq {
	TwoState   *st;
	SiftTwoSharedArm *sarms;
	TwoFold    *fold;
	TwoHash    *hash;
	SiftTwoCoverage *cov;
	SiftTwoExtPlan *plans;
	SiftAggState *ist0, *ist_a;
	CustomScanState *css_a;
	int			arm, idx, pair_a0, pair_a1;
	bool		disj, cohort_stream_ok, has_pair, share_star, fold_was_null;
} CohortPrepReq;
extern SiftStatus sift_cb_two_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err);
SiftStatus sift_cb_two_op(uint32 op, SiftCoreBArgs *a, SiftErrBuf *err) {
	SiftStatus	st;
	SIFT_HOST_TRY(err, st) {
		if (op == 13) {
			TwoState   *ts = a->p0;
			PlanState  *arm = list_nth(ts->arms, (int) a->i0);
			const int	id = sift_two_arm_id_attno(ts, (int) a->i0);
			a->b0 = id > 0 && !sift_two_fold_arm_projection_raises(arm) && (!a->p1 || sift_two_stream_can_add(a->p1, a->p2, arm, id, ts->gcx));
			if (a->b0)
				a->p1 = lappend(a->p1, arm), a->p2 = lappend_int(a->p2, id);
		} else if (op == 15) {
			CohortPrepReq *r = a->p0;
			TwoState   *ts = r->st;
			SiftAggSpec *os = r->disj ? sift_two_fold_outer_spec(ts->spec, &r->plans[r->arm], ts->ndims == 1 && ts->dim_kind[0] == TWO_DIM_SPINE_LEFT, ts->gcx) : ts->spec;
			TwoFold    *af;
			MemoryContext icx;
			if (r->hash)
				r->plans[r->arm].spine_hash = r->hash, r->plans[r->arm].arm_desc = ExecGetResultType(list_nth(ts->arms, r->arm));
			if (r->disj)
				af = sift_two_fold_new(os, ts->inputs, ts->fold_cx, ts->gcx, ts->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
			else {
				if (!r->fold)
					r->fold = sift_two_open_fold(ts);
				if (r->cohort_stream_ok && r->plans[r->arm].base.rewrite_dist_id != 0)
					sift_two_fold_add_dist_pieces(r->fold, r->plans[r->arm].base.rewrite_dist_id);
				else if (r->has_pair && (r->arm == r->pair_a0 || r->arm == r->pair_a1))
					sift_two_fold_add_dist_pieces(r->fold, r->plans[r->pair_a0].base.rewrite_dist_id | r->plans[r->pair_a1].base.rewrite_dist_id);
				af = r->fold;
			}
			icx = sift_mem_allocset_create(ts->gcx, "sift agg two shared inner");
			r->sarms[r->idx] = (SiftTwoSharedArm) {.outer_spec = os, .outer_group = sift_two_fold_group(af), .plan = &r->plans[r->arm].base, .inner_spec = r->ist_a->sources[0].spec, .inner_group = sift_agg_group_new(r->ist_a->sources[0].spec, icx, r->css_a->ss.ss_ScanTupleSlot->tts_tupleDescriptor), .stats = &r->ist_a->stats, .star = r->share_star ? r->ist0->star : r->ist_a->star, .cov = r->cov, .allow_bail = r->fold_was_null, .allow_partial = r->cohort_stream_ok};
			a->p0 = af, a->p1 = icx, a->u0 = r->ist_a->stats.grans_preagg;
		} else
			(void) (op == 1 ? (((SiftTwoExtPlan *) a->p2)->spine_hash = a->p1, ((SiftTwoExtPlan *) a->p2)->arm_desc = ExecGetResultType(list_nth(((const TwoState *) a->p0)->arms, (int) a->i0)), 0) : op == 2 ? (a->b0 = ((SiftAggState *) a->p0)->star != NULL, a->p2 = ((SiftAggState *) a->p0)->spec->ext, a->i0 = ((const SiftTwoExtPlan *) a->p1)->dead_left_dim, a->b1 = OidIsValid(((const SiftTwoExtPlan *) a->p1)->dead_lookup.plan.lookup_relid)) : op == 3 ? (a->b0 = agg_lookup_skip_unsafe(list_nth(((SiftAggState *) a->p0)->css.custom_ps, (int) a->i0), ((SiftAggState *) a->p0)->spec->ext->dim[(int) a->i0].probed, NULL)) : op == 9 ? (a->b0 = ((SiftAggState *) a->p1)->sources[0].ops->jsonb->two_lookup_distinct_ok(((SiftAggState *) a->p0)->star, &((SiftTwoExtPlan *) a->p2)[(int) a->i0])) : op == 19 ? (a->p0 = sift_two_stream_cov(((TwoState *) a->p0)->spec, ((TwoState *) a->p0)->inputs, a->p1, a->p2, a->p3 ? linitial(((TwoState *) a->p0)->dims) : NIL, NULL, ((TwoState *) a->p0)->fold_cx, ((TwoState *) a->p0)->hash_cx, ((TwoState *) a->p0)->gcx, ((TwoState *) a->p0)->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, a->p3, a->p4, (SiftTwoCoverage *) (uintptr_t) a->u0, &((TwoState *) a->p0)->streamed), 0) : (a->p1 = &((SiftTwoExtPlan *) a->p0)[(int) a->i0], 0));
	} SIFT_HOST_CATCH();
	return st;
}
static const struct config_enum_entry gpu_mode_options[] = {{"off", SIFT_GPU_OFF, false}, {"auto", SIFT_GPU_AUTO, false}, {"on", SIFT_GPU_ON, false}, {"true", SIFT_GPU_ON, true}, {"false", SIFT_GPU_OFF, true}, {NULL, 0, false}};
int			sift_gpu_mode = SIFT_GPU_OFF, sift_gpu_min_rows = 1000000, sift_gpu_cache_mb = 256;
char	   *sift_gpu_device = NULL;
void sift_agg_define_gucs(void) {
	DefineCustomBoolVariable("sift.enable_agg", "Enables aggregate pushdown into sift_col column indexes (Custom Scan (SiftAgg)).", NULL, &sift_enable_agg, true, PGC_USERSET, 0, NULL, NULL, NULL);
	DefineCustomBoolVariable("sift.agg_exact_float", "Adds float8 values in the order of the rows, in one process, instead of the order of the vector kernels, so that a sum repeats to the last bit.", NULL, &sift_agg_exact_float, false, PGC_USERSET, 0, NULL, NULL, NULL);
#ifdef SIFT_TESTING
	DefineCustomBoolVariable("sift.enable_dim_cache", "Caches journal-validated aggregate lookup dimensions across statements.", NULL, &sift_enable_dim_cache, true, PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
	DefineCustomBoolVariable("sift.agg_force", "A diagnostic: takes the aggregate scan wherever one is possible, whatever the plans cost (an arm that is refused for its shape stays refused).", "The scan is priced at a millionth of its cost (the paths with workers and without keep their order) and the inline plan of a shared CTE is kept when it has a scan, to time the plan the cost model refused.", &sift_agg_force, false, PGC_USERSET, GUC_NOT_IN_SAMPLE, NULL, NULL, NULL);
#endif
}
void sift_gpu_agg_init_gucs(void) {
	DefineCustomEnumVariable("sift.gpu", "Runs aggregates and top-N scans on a Vulkan device: off, auto (when it is cheaper) or on.", "A build without Vulkan (make VULKAN=1) runs on the CPU.", &sift_gpu_mode, SIFT_GPU_OFF, gpu_mode_options, PGC_SUSET, 0, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.gpu_min_rows", "Rows below which sift.gpu = auto runs on the CPU without asking what the device would cost.", NULL, &sift_gpu_min_rows, 1000000, 0, INT_MAX, PGC_SUSET, 0, NULL, NULL, NULL);
	DefineCustomStringVariable("sift.gpu_device", "The Vulkan device sift.gpu uses: its index, a PCI bus and device (BB:DD), or a part of its name. Empty: the best one.", NULL, &sift_gpu_device, "", PGC_SUSET, 0, NULL, NULL, NULL);
	DefineCustomIntVariable("sift.gpu_cache_mb", "Device memory, in MB, for the decoded column chunks that stay on the Vulkan device between queries (shared by the server).", NULL, &sift_gpu_cache_mb, 256, 16, 1 << 20, PGC_SUSET, GUC_UNIT_MB, NULL, NULL, NULL);
}
