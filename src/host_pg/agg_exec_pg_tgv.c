/*
 * host_pg/agg_exec_pg_tgv.c - thin PG C-API leaf primitives for Wave-32 Slice 4
 * (Explain helpers, BlockSort, and Sift Sort / RankSort).
 */
/* check-memory: allow-allocs planner/explain/sort allocations follow statement metadata */
#include "postgres.h"
#include "access/detoast.h"
#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/ruleutils.h"
#include "utils/sortsupport.h"
#include "agg/cscan.h"
#include "agg/order/bsort.h"
#include "agg/order/order.h"
#include "agg/order/rank_int.h"
#include "agg/plan/ast.h"
#include "agg/rescan.h"
#include "core/bounds.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/par/pool.h"
#include "core/reads.h"
#include "host_pg/ffi_pg.h"

typedef struct TgvIo
{
	void	   *p[6];
	int64		i[6];
	uint64		u[6];
	double		f[2];
	bool		b[6];
} TgvIo;

typedef struct BsTupleCtx
{
	MemoryContext cmp_cx;
	TupleDesc	desc;
	int			nkeys;
	AttrNumber *attnos;
	SortSupportData *ssup;
	bool		k0_byval, k0_abbrev, k0_fast_nothrow, all_byval_rest;
	TupleTableSlot *cmp_a, *cmp_b;
	uint32		cmp_ops;
} BsTupleCtx;

typedef struct CRankKeyInit
{
	int16		att;
	uint32		sortop, collation;
	bool		nulls_first, reverse;
	int16		typlen;
	bool		byval;
	uint32		init_kind;
	void	   *ssup;
} CRankKeyInit;

typedef struct RankPgState
{
	CustomScanState css;
	void	   *rs;
	SiftRsOwned *owned;
	MemoryContext cxt, tupcxt, rowcxt;
	SortSupportData *ssup;
	int			nkeys;
} RankPgState;

extern void sift_tgv_store_min_tuple(void *slot, const uint8 *row);
extern void sift_tgv_clear_slot(void *slot);
extern SiftStatus sift_tgv_explain_op(uint32 op, void *es_p, const char *label, const char *unit, const char *text, int64 ival, uint64 uval, bool bval, SiftErrBuf *err);
extern SiftStatus sift_tgv_bsort_tuple_cmp(void *tuple_ctx, const uint8 *a, uint64 ak0, bool anull, const uint8 *b, uint64 bk0, bool bnull, int *cmp_out, SiftErrBuf *err);
extern SiftStatus sift_tgv_bsort_put_slot_extract(void *tuple_ctx, void *cx, void *slot_p, uint64 *k0_out, uint32 *flags_out, uint8 **mt_out, uint32 *len_out, SiftErrBuf *err);
extern SiftStatus sift_tgv_order_op(uint32 op, TgvIo *io, SiftErrBuf *err);
extern void sift_tgv_rank_begin(CustomScanState *node, EState *estate, int eflags);
extern TupleTableSlot *sift_tgv_rank_exec(CustomScanState *node);
extern void sift_tgv_rank_end(CustomScanState *node);
extern void sift_tgv_rank_rescan(CustomScanState *node);
extern void sift_tgv_rank_mark(CustomScanState *node);
extern void sift_tgv_rank_restore(CustomScanState *node);
extern void sift_tgv_rank_explain(CustomScanState *node, List *ancestors, ExplainState *es);

void
sift_tgv_store_min_tuple(void *slot, const uint8 *row)
{
	ExecStoreMinimalTuple((MinimalTuple) unconstify(uint8 *, row), (TupleTableSlot *) slot, false);
}

void
sift_tgv_clear_slot(void *slot)
{
	ExecClearTuple((TupleTableSlot *) slot);
}

SiftStatus
sift_tgv_explain_op(uint32 op, void *es_p, const char *label, const char *unit, const char *text, int64 ival, uint64 uval, bool bval, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;
	ExplainState *es = (ExplainState *) es_p;

	SIFT_HOST_TRY(err, st)
	{
		switch (op)
		{
			case 1:
				ExplainPropertyText(label, text, es);
				break;
			case 2:
				ExplainPropertyInteger(label, unit, ival, es);
				break;
			case 3:
				ExplainPropertyUInteger(label, unit, uval, es);
				break;
			case 4:
				ExplainOpenGroup(label, unit, bval, es);
				break;
			case 5:
				ExplainCloseGroup(label, unit, bval, es);
				break;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

/* ---- 1. Order (BlockSort & Sift Sort) ---- */

static inline bool
bsort_fast_t(Oid t)
{
	return t == BOOLOID || t == INT2OID || t == INT4OID || t == INT8OID || t == OIDOID ||
		t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID || t == FLOAT4OID || t == FLOAT8OID;
}

SiftStatus
sift_tgv_bsort_tuple_cmp(void *tuple_ctx, const uint8 *a, uint64 ak0, bool anull, const uint8 *b, uint64 bk0, bool bnull, int *cmp_out, SiftErrBuf *err)
{
	BsTupleCtx *tc = (BsTupleCtx *) tuple_ctx;
	SiftStatus	st = SIFT_STATUS_OK;

	if (tc->nkeys == 0)
	{
		*cmp_out = 0;
		return SIFT_STATUS_OK;
	}
	if (tc->k0_fast_nothrow)
	{
		int			c = ApplySortComparator((Datum) ak0, anull, (Datum) bk0, bnull, &tc->ssup[0]);

		if (c != 0 || ((anull || !tc->k0_abbrev) && tc->nkeys == 1))
		{
			*cmp_out = c;
			return SIFT_STATUS_OK;
		}
	}
	SIFT_HOST_TRY(err, st)
	{
		int			start = tc->k0_fast_nothrow ? ((anull || !tc->k0_abbrev) ? 1 : 0) : 0, c = 0;
		MemoryContext old = NULL;

		if (!tc->k0_fast_nothrow && tc->k0_byval)
		{
			c = ApplySortComparator((Datum) ak0, anull, (Datum) bk0, bnull, &tc->ssup[0]);
			if (c != 0 || tc->nkeys == 1)
			{
				*cmp_out = c;
				goto done;
			}
			start = 1;
		}
		if (!tc->all_byval_rest)
		{
			if (++tc->cmp_ops % 64 == 0)
				MemoryContextReset(tc->cmp_cx);
			old = MemoryContextSwitchTo(tc->cmp_cx);
		}
		ExecStoreMinimalTuple((MinimalTuple) unconstify(uint8 *, a), tc->cmp_a, false);
		ExecStoreMinimalTuple((MinimalTuple) unconstify(uint8 *, b), tc->cmp_b, false);
		for (int k = start; k < tc->nkeys; k++)
		{
			bool		na, nb;
			Datum		da = slot_getattr(tc->cmp_a, tc->attnos[k], &na), db = slot_getattr(tc->cmp_b, tc->attnos[k], &nb);

			c = (k == 0 && tc->k0_abbrev) ? ApplySortAbbrevFullComparator(da, na, db, nb, &tc->ssup[0]) : ApplySortComparator(da, na, db, nb, &tc->ssup[k]);
			if (c != 0)
				break;
		}
		if (old != NULL)
			MemoryContextSwitchTo(old);
		*cmp_out = c;
done:;
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_tgv_bsort_put_slot_extract(void *tuple_ctx, void *cx, void *slot_p, uint64 *k0_out, uint32 *flags_out, uint8 **mt_out, uint32 *len_out, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;

	SIFT_HOST_TRY(err, st)
	{
		BsTupleCtx *tc = (BsTupleCtx *) tuple_ctx;
		TupleTableSlot *slot = (TupleTableSlot *) slot_p;
		uint64		k0 = 0;
		uint32		flags = 0;
		MemoryContext old;
		MinimalTuple mt;

		if (tc->nkeys > 0 && (tc->k0_byval || tc->k0_abbrev))
		{
			bool		isnull;
			Datum		d = slot_getattr(slot, tc->attnos[0], &isnull);

			if (isnull)
				flags = UINT32_C(0x80000000);
			else if (tc->k0_abbrev)
			{
				if (++tc->cmp_ops % 64 == 0)
					MemoryContextReset(tc->cmp_cx);
				old = MemoryContextSwitchTo(tc->cmp_cx);
				k0 = (uint64) tc->ssup[0].abbrev_converter(d, &tc->ssup[0]);
				MemoryContextSwitchTo(old);
			}
			else
				k0 = (uint64) d;
		}
		old = MemoryContextSwitchTo((MemoryContext) cx);
		mt = ExecCopySlotMinimalTuple(slot);
		MemoryContextSwitchTo(old);
		*k0_out = k0;
		*flags_out = flags;
		*mt_out = (uint8 *) mt;
		*len_out = mt->t_len;
	}
	SIFT_HOST_CATCH();
	return st;
}

SiftStatus
sift_tgv_order_op(uint32 op, TgvIo *io, SiftErrBuf *err)
{
	SiftStatus	st = SIFT_STATUS_OK;
	static const uint64 ph_ids[] = {
		sift_resource_id(agg_order_merge, grow_run_buffer_visits, count), sift_resource_id(agg_order_merge, run_room_visits, count),
		sift_resource_id(agg_order_merge, finish_run_visits, count), sift_resource_id(agg_order_merge, write_run_record_visits, count),
		sift_resource_id(agg_order_merge, bsort_spill_current_run_visits, count), sift_resource_id(agg_order_merge, row_buffer_visits, count),
		sift_resource_id(agg_order_merge, heap_init_runs_visits, count), sift_resource_id(agg_order_merge, merge_group_visits, count),
		sift_resource_id(agg_order_merge, bsort_materialize_random_file_visits, count), sift_resource_id(agg_order_merge, bsort_merge_runs_visits, count),
		sift_resource_id(agg_order_merge, read_random_row_visits, count)
	};

	if (op == 2 || op == 4 || op == 6 || op == 17 || op == 18 || op == 21)
	{
		if (op == 2)
			io->u[0] = (uint64) MemoryContextMemAllocated((MemoryContext) io->p[0], io->b[0]);
		else if (op == 4)
		{
			int			fn = 0;
			off_t		off = 0;

			BufFileTell((BufFile *) io->p[0], &fn, &off);
			SIFT_OUT2(io->i, fn, (int64) off);
		}
		else if (op == 6 && io->u[0] < lengthof(ph_ids))
			sift_phase_visit(ph_ids[io->u[0]]);
		else if (op == 17)
			io->u[0] = (uint64) ((size_t) work_mem * 1024L);
		else if (op == 18)
			SIFT_PREAGG_RSTAT(rank_sort_skips);
		else if (op == 21)
		{
			RankPgState *pg = (RankPgState *) io->p[0];

			SIFT_OUT2(io->p + 1, pg->rs, pg->css.ss.ss_ScanTupleSlot);
			io->b[0] = pg->css.ss.ps.state != NULL && ScanDirectionIsForward(pg->css.ss.ps.state->es_direction);
		}
		return SIFT_STATUS_OK;
	}
	SIFT_HOST_TRY(err, st)
	{
		switch (op)
		{
			case 1:
				io->p[1] = sift_mem_allocset_exact_create((MemoryContext) io->p[0], "sift block sort");
				io->u[0] = sift_limit(bsort_run_rows, PG_UINT32_MAX);
				break;
			case 3:
				{
					void		(*w) (int, void *) = (void (*) (int, void *)) io->p[0];

					PG_TRY();
					{
						sift_par_pool_start((int) io->i[0], w, (void (*) (void *)) io->p[1], io->p[2]);
						w(0, io->p[2]);
					}
					PG_FINALLY();
					{
						sift_par_pool_wait();
					}
					PG_END_TRY();
				}
				break;
			case 5:
				{
					MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[0]);

					io->p[1] = BufFileCreateTemp(false);
					MemoryContextSwitchTo(old);
				}
				break;
			case 7:
				{
					MemoryContext mcx = (MemoryContext) io->p[0], old = MemoryContextSwitchTo(mcx);
					BsTupleCtx *tc = palloc0(sizeof(BsTupleCtx));
					const int	nk = (int) io->i[0];
					const int16 *atts = (const int16 *) io->p[2];
					const uint32 *ops = (const uint32 *) io->p[3], *colls = (const uint32 *) io->p[4];
					const bool *nfs = (const bool *) io->p[5];

					tc->cmp_cx = AllocSetContextCreate(mcx, "sift block sort cmp", ALLOCSET_SMALL_SIZES);
					tc->desc = CreateTupleDescCopy((TupleDesc) io->p[1]);
					tc->nkeys = nk;
					if (nk > 0)
					{
						tc->attnos = palloc((Size) nk * sizeof(AttrNumber));
						tc->ssup = palloc0((Size) nk * sizeof(SortSupportData));
						for (int k = 0; k < nk; k++)
						{
							tc->attnos[k] = atts[k];
							tc->ssup[k] = (SortSupportData) {
								.ssup_cxt = mcx, .ssup_collation = colls ? colls[k] : InvalidOid,
								.ssup_nulls_first = nfs ? nfs[k] : false, .ssup_attno = atts[k], .abbreviate = (k == 0)
							};
							PrepareSortSupportFromOrderingOp(ops[k], &tc->ssup[k]);
						}
						tc->k0_byval = TupleDescAttr(tc->desc, atts[0] - 1)->attbyval;
						tc->k0_abbrev = tc->ssup[0].abbrev_converter && tc->ssup[0].abbrev_full_comparator;
						tc->k0_fast_nothrow = tc->k0_abbrev || (tc->k0_byval && bsort_fast_t(TupleDescAttr(tc->desc, atts[0] - 1)->atttypid) && tc->ssup[0].comparator);
						tc->all_byval_rest = !tc->k0_abbrev;
						for (int k = tc->k0_byval ? 1 : 0; k < nk; k++)
							tc->all_byval_rest &= TupleDescAttr(tc->desc, atts[k] - 1)->attbyval;
					}
					tc->cmp_a = MakeSingleTupleTableSlot(tc->desc, &TTSOpsMinimalTuple);
					tc->cmp_b = MakeSingleTupleTableSlot(tc->desc, &TTSOpsMinimalTuple);
					MemoryContextSwitchTo(old);
					io->p[0] = tc;
				}
				break;
			case 8:
				{
					BsTupleCtx *tc = (BsTupleCtx *) io->p[0];

					if (tc->cmp_a)
						ExecDropSingleTupleTableSlot(tc->cmp_a);
					if (tc->cmp_b)
						ExecDropSingleTupleTableSlot(tc->cmp_b);
					if (tc->desc)
						FreeTupleDesc(tc->desc);
				}
				break;
			case 9:
				io->p[1] = sift_mem_allocset_create((MemoryContext) (io->p[0] ? io->p[0] : CurrentMemoryContext), (const char *) io->p[1]);
				break;
			case 10:
				io->i[0] = ApplySortComparator((Datum) io->u[0], false, (Datum) io->u[1], false, (SortSupport) io->p[0]);
				break;
			case 11:
				{
					MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[0]);

					io->u[1] = (uint64) PointerGetDatum(pg_detoast_datum_packed((struct varlena *) DatumGetPointer((Datum) io->u[0])));
					MemoryContextSwitchTo(old);
				}
				break;
			case 12:
				io->u[1] = (uint64) toast_raw_datum_size((Datum) io->u[0]);
				break;
			case 13:
				io->p[1] = MakeSingleTupleTableSlot((TupleDesc) io->p[0], io->b[0] ? &TTSOpsVirtual : &TTSOpsMinimalTuple);
				break;
			case 14:
				if (io->p[0])
					ExecDropSingleTupleTableSlot((TupleTableSlot *) io->p[0]);
				break;
			case 15:
				ExecStoreMinimalTuple((MinimalTuple) io->p[1], (TupleTableSlot *) io->p[0], false);
				io->u[0] = (uint64) slot_getattr((TupleTableSlot *) io->p[0], (AttrNumber) io->i[0], &io->b[0]);
				break;
			case 16:
				{
					TupleTableSlot *in = ExecProcNode((PlanState *) io->p[0]);

					io->b[0] = !TupIsNull(in);
					if (io->b[0] && io->p[2])
						sift_bsort_put_slot((SiftBlockSort *) io->p[2], in);
					else if (io->b[0])
					{
						MemoryContext old = MemoryContextSwitchTo((MemoryContext) io->p[1]);
						MinimalTuple mt;

						slot_getsomeattrs(in, (int) io->i[0]);
						mt = ExecCopySlotMinimalTuple(in);
						MemoryContextSwitchTo(old);
						io->p[3] = mt;
						io->u[0] = mt->t_len;
						for (int k = 0; k < (int) io->i[1]; k++)
						{
							const AttrNumber att = ((const int16 *) io->p[4])[k];

							((size_t *) io->p[5])[k] = (size_t) in->tts_values[att - 1];
							((bool *) (uintptr_t) io->u[1])[k] = in->tts_isnull[att - 1];
						}
					}
				}
				break;
			case 19:
				{
					RankPgState *pg = (RankPgState *) io->p[0];
					CustomScan *cs = (CustomScan *) pg->css.ss.ps.plan;
					TupleDesc	desc = pg->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor;
					List	   *att = linitial(cs->custom_private), *op_l = lsecond(cs->custom_private), *coll = lthird(cs->custom_private), *nf = lfourth(cs->custom_private);
					MemoryContext pcxt = CurrentMemoryContext;
					CRankKeyInit *init = (CRankKeyInit *) io->p[2];

					pg->cxt = sift_mem_allocset_create(pcxt, "sift rank sort");
					pg->tupcxt = BumpContextCreate(pcxt, "sift rank sort tuples", ALLOCSET_DEFAULT_MINSIZE, SIFT_MEM_INIT_BLOCK, SIFT_MEM_MAX_BLOCK);
					pg->rowcxt = AllocSetContextCreate(pcxt, "sift rank sort row", ALLOCSET_SMALL_SIZES);
					pg->nkeys = list_length(att);
					pg->ssup = palloc0((Size) pg->nkeys * sizeof(SortSupportData));
					outerPlanState(&pg->css) = ExecInitNode(outerPlan(cs), (EState *) io->p[1], (int) io->i[0] & ~(EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK));
					for (int k = 0; k < pg->nkeys; k++)
					{
						AttrNumber	a = (AttrNumber) list_nth_int(att, k);
						int16		typlen;
						bool		byval;

						get_typlenbyval(TupleDescAttr(desc, a - 1)->atttypid, &typlen, &byval);
						pg->ssup[k] = (SortSupportData) {.ssup_cxt = pcxt, .ssup_collation = list_nth_oid(coll, k), .ssup_nulls_first = list_nth_int(nf, k) != 0};
						PrepareSortSupportFromOrderingOp(list_nth_oid(op_l, k), &pg->ssup[k]);
						init[k] = (CRankKeyInit) {
							.att = a, .sortop = list_nth_oid(op_l, k), .collation = pg->ssup[k].ssup_collation, .nulls_first = pg->ssup[k].ssup_nulls_first,
							.reverse = pg->ssup[k].ssup_reverse, .typlen = typlen, .byval = byval, .ssup = &pg->ssup[k],
							.init_kind = (byval && pg->ssup[k].comparator == ssup_datum_int32_cmp) ? RK_DIRECT_I32 :
								(byval && pg->ssup[k].comparator == ssup_datum_signed_cmp) ? RK_DIRECT_I64 :
								(byval && pg->ssup[k].comparator == ssup_datum_unsigned_cmp) ? RK_DIRECT_U64 : RK_RANKED
						};
					}
					SIFT_OUT4(io->p, pcxt, pg->cxt, pg->tupcxt, pg->rowcxt);
					SIFT_OUT2(io->p + 4, desc, outerPlanState(&pg->css));
					io->u[0] = SIFT_U64_PTR(pg->css.ss.ss_ScanTupleSlot);
					io->b[0] = ((int) io->i[0] & (EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK)) != 0;
					io->i[0] = pg->nkeys;
				}
				break;
			case 20:
				{
					RankPgState *pg = (RankPgState *) io->p[0];

					pg->rs = io->p[2];
					pg->owned = sift_rs_own((MemoryContext) io->p[1], pg->rs, (void (*) (void *)) io->p[3]);
				}
				break;
			case 22:
				{
					RankPgState *pg = (RankPgState *) io->p[0];

					ExecEndNode(outerPlanState(&pg->css));
					if (pg->owned)
						sift_rs_owned_drop(pg->owned);
					pg->owned = NULL;
					pg->rs = NULL;
					MemoryContextDelete(pg->cxt);
					MemoryContextDelete(pg->tupcxt);
					MemoryContextDelete(pg->rowcxt);
				}
				break;
			case 23:
				{
					RankPgState *pg = (RankPgState *) io->p[0];
					PlanState  *ch = outerPlanState(&pg->css);

					if (io->i[0] == 0)
					{
						io->b[0] = ch->chgParam == NULL && !bms_overlap(pg->css.ss.ps.chgParam, ch->plan->allParam);
						io->p[1] = pg->rs;
						ExecScanReScan(&pg->css.ss);
					}
					else
						sift_agg_rescan_child(&pg->css.ss.ps, ch);
				}
				break;
			case 24:
				{
					RankPgState *pg = (RankPgState *) io->p[0];
					ExplainState *es = (ExplainState *) io->p[2];
					CustomScan *cs = (CustomScan *) pg->css.ss.ps.plan;
					Plan	   *ch = outerPlan(cs);
					List	   *att = linitial(cs->custom_private), *coll = lthird(cs->custom_private), *nf = lfourth(cs->custom_private);
					List	   *ca = lcons(cs, list_copy((List *) io->p[1])), *ctx = set_deparse_context_plan(es->deparse_cxt, ch, ca), *keys = NIL;
					const bool	up = list_length(es->rtable) > 1 || es->verbose;

					for (int k = 0; k < list_length(att); k++)
					{
						const TargetEntry *tle = get_tle_by_resno(ch->targetlist, list_nth_int(att, k));
						StringInfoData buf;

						initStringInfo(&buf);
						appendStringInfoString(&buf, deparse_expression((Node *) tle->expr, ctx, up, true));
						if (OidIsValid(list_nth_oid(coll, k)) && list_nth_oid(coll, k) != exprCollation((Node *) tle->expr))
							appendStringInfo(&buf, " COLLATE %s", generate_collation_name(list_nth_oid(coll, k)));
						if (pg->ssup[k].ssup_reverse)
							appendStringInfoString(&buf, " DESC");
						if ((list_nth_int(nf, k) != 0) != pg->ssup[k].ssup_reverse)
							appendStringInfoString(&buf, list_nth_int(nf, k) != 0 ? " NULLS FIRST" : " NULLS LAST");
						keys = lappend(keys, buf.data);
					}
					list_free(ca);
					ExplainPropertyList("Sort Key", keys, es);
					io->p[3] = pg->rs;
					SIFT_OUT2(io->b, es->analyze, es->format == EXPLAIN_FORMAT_TEXT);
				}
				break;
			case 25:
				MemoryContextReset((MemoryContext) io->p[0]);
				break;
			case 26:
				MemoryContextDelete((MemoryContext) io->p[0]);
				break;
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

static const CustomExecMethods rank_exec_methods = {
	.CustomName = "Sift Sort", .BeginCustomScan = sift_tgv_rank_begin, .ExecCustomScan = sift_tgv_rank_exec,
	.EndCustomScan = sift_tgv_rank_end, .ReScanCustomScan = sift_tgv_rank_rescan, .MarkPosCustomScan = sift_tgv_rank_mark,
	.RestrPosCustomScan = sift_tgv_rank_restore, .ExplainCustomScan = sift_tgv_rank_explain,
};
SIFT_CSCAN_CREATE_STATE(rank_create_state, RankPgState, rank_exec_methods, &TTSOpsMinimalTuple)
const CustomScanMethods sift_agg_rank_plan_methods = {"Sift Sort", rank_create_state};

