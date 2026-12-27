/* check-memory: allow-allocs sort contexts own temporary tuples and sort support */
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
#include "agg/ffi.h"
#include "agg/exec/int.h"
#include "agg/filter/ffi.h"
#include "agg/fuse/ffi.h"
#include "agg/gpu/scan.h"
#include "agg/order/ffi.h"
#include "agg/plan/ffi.h"
#include "agg/qual/ffi.h"
#include "agg/two/ffi.h"
#include "agg/unnest/cells_two.h"
#include "core/bounds.h"
#include "core/ffi.h"
#include "core/shm/budget.h"
#include "host_pg/ffi_pg.h"
typedef struct CRankKeyInit
{
	int16 att;
	int16 typlen;
	uint32 sortop, collation;
	uint32 init_kind;
	bool nulls_first, reverse;
	bool byval;
	void *ssup;
} CRankKeyInit;
typedef struct RankPgState
{
	CustomScanState css;
	void *rs;
	SiftRsOwned *owned;
	MemoryContext cxt, tupcxt, rowcxt;
	SortSupportData *ssup;
	int nkeys;
} RankPgState;
typedef struct RankInputs
{
    MemoryContext parent;
    MemoryContext context;
    MemoryContext tuples;
    MemoryContext row;
    TupleDesc desc;
    PlanState *child;
    TupleTableSlot *slot;
    bool random;
    int nkeys;
} RankInputs;

extern SiftStatus sift_explain_open_group(ExplainState *es, const char *group, const char *label, bool labeled, SiftErrBuf *err);

SiftStatus
sift_explain_open_group(ExplainState *es, const char *group, const char *label, bool labeled, SiftErrBuf *err)
{
    SiftStatus  st;

    SIFT_HOST_TRY(err, st)
    {
        ExplainOpenGroup(group, label, labeled, es);
    }
    SIFT_HOST_CATCH();
    return st;
}

extern SiftStatus sift_explain_close_group(ExplainState *es, const char *group, const char *label, bool labeled, SiftErrBuf *err);

SiftStatus
sift_explain_close_group(ExplainState *es, const char *group, const char *label, bool labeled, SiftErrBuf *err)
{
    SiftStatus  st;

    SIFT_HOST_TRY(err, st)
    {
        ExplainCloseGroup(group, label, labeled, es);
    }
    SIFT_HOST_CATCH();
    return st;
}

extern SiftStatus sift_apc_bsort_ctx_new(MemoryContext parent, MemoryContext *out, uint32 *rows, SiftErrBuf *err);

SiftStatus
sift_apc_bsort_ctx_new(MemoryContext parent, MemoryContext *out, uint32 *rows, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		*out = sift_mem_allocset_exact_create(parent, "sift block sort");
		*rows = sift_limit(bsort_run_rows, PG_UINT32_MAX);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern uint64 sift_ord_ctx_mem(MemoryContext cx, bool recurse);

uint64
sift_ord_ctx_mem(MemoryContext cx, bool recurse)
{
	return MemoryContextMemAllocated(cx, recurse);
}

extern SiftStatus sift_apc_bsort_par_run(int nt, void (*worker)(int, void *), void (*stop)(void *), void *ctx, SiftErrBuf *err);

SiftStatus
sift_apc_bsort_par_run(int nt, void (*worker)(int, void *), void (*stop)(void *), void *ctx, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		PG_TRY();
		{
		    sift_par_pool_start(nt, worker, stop, ctx);
		    worker(0, ctx);
		}
		PG_FINALLY();
		{
		    sift_par_pool_wait();
		}
		PG_END_TRY();
	}
	SIFT_HOST_CATCH();
	return st;
}

extern void sift_ord_buffile_tell(BufFile *file, int *fileno, int64 *offset);

void
sift_ord_buffile_tell(BufFile *file, int *fileno, int64 *offset)
{
	off_t pos;

	BufFileTell(file, fileno, &pos);
	*offset = pos;
}

extern SiftStatus sift_ord_buffile_create(MemoryContext cx, BufFile **out, SiftErrBuf *err);

SiftStatus
sift_ord_buffile_create(MemoryContext cx, BufFile **out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);

		*out = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern void sift_ord_phase_visit(uint32 which);

void
sift_ord_phase_visit(uint32 which)
{
	static const uint64 ph_ids[] = {
	    sift_resource_id(agg_order_merge, grow_run_buffer_visits, count),
	    sift_resource_id(agg_order_merge, run_room_visits, count),
	    sift_resource_id(agg_order_merge, finish_run_visits, count),
	    sift_resource_id(agg_order_merge, write_run_record_visits, count),
	    sift_resource_id(agg_order_merge, bsort_spill_current_run_visits, count),
	    sift_resource_id(agg_order_merge, row_buffer_visits, count),
	    sift_resource_id(agg_order_merge, heap_init_runs_visits, count),
	    sift_resource_id(agg_order_merge, merge_group_visits, count),
	    sift_resource_id(agg_order_merge, bsort_materialize_random_file_visits, count),
	    sift_resource_id(agg_order_merge, bsort_merge_runs_visits, count),
	    sift_resource_id(agg_order_merge, read_random_row_visits, count)
	};

	if (which < lengthof(ph_ids))
	    sift_phase_visit(ph_ids[which]);
}

extern SiftStatus sift_apc_rank_cxt_new(MemoryContext parent, const char *name, MemoryContext *out, SiftErrBuf *err);

SiftStatus
sift_apc_rank_cxt_new(MemoryContext parent, const char *name, MemoryContext *out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		*out = sift_mem_allocset_create(parent ? parent : CurrentMemoryContext, name);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_apc_rank_apply_cmp(SortSupport ssup, Datum a, Datum b, int *out, SiftErrBuf *err);

SiftStatus
sift_apc_rank_apply_cmp(SortSupport ssup, Datum a, Datum b, int *out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		*out = ApplySortComparator(a, false, b, false, ssup);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_apc_rank_detoast(MemoryContext cx, Datum d, Datum *out, SiftErrBuf *err);

SiftStatus
sift_apc_rank_detoast(MemoryContext cx, Datum d, Datum *out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);

		*out = PointerGetDatum(pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d)));
		MemoryContextSwitchTo(old);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_apc_rank_toast_raw_size(Datum d, Size *out, SiftErrBuf *err);

SiftStatus
sift_apc_rank_toast_raw_size(Datum d, Size *out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		*out = toast_raw_datum_size(d);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_apc_rank_slot_new(TupleDesc desc, TupleTableSlot **out, SiftErrBuf *err);

SiftStatus
sift_apc_rank_slot_new(TupleDesc desc, TupleTableSlot **out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		*out = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern void sift_apc_rank_slot_drop(TupleTableSlot *slot);

void
sift_apc_rank_slot_drop(TupleTableSlot *slot)
{
	if (slot)
	    ExecDropSingleTupleTableSlot(slot);
}

extern SiftStatus sift_apc_rank_slot_getattr(TupleTableSlot *slot, MinimalTuple tup, AttrNumber att, Datum *value, bool *isnull, SiftErrBuf *err);

SiftStatus
sift_apc_rank_slot_getattr(TupleTableSlot *slot, MinimalTuple tup, AttrNumber att, Datum *value, bool *isnull, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		ExecStoreMinimalTuple(tup, slot, false);
		*value = slot_getattr(slot, att, isnull);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_apc_rank_exec_child(PlanState *child, int16 maxatt, MemoryContext cx, SiftBlockSort *sort, int nkeys, const int16 *atts, MinimalTuple *tup, uint32 *len, Datum *values, bool *nulls, bool *got, SiftErrBuf *err);

SiftStatus
sift_apc_rank_exec_child(PlanState *child, int16 maxatt, MemoryContext cx, SiftBlockSort *sort, int nkeys, const int16 *atts, MinimalTuple *tup, uint32 *len, Datum *values, bool *nulls, bool *got, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		TupleTableSlot *in = ExecProcNode(child);

		*got = !TupIsNull(in);
		if (*got && sort)
		    sift_bsort_put_slot(sort, in);
		else if (*got)
		{
		    MemoryContext old = MemoryContextSwitchTo(cx);

		    slot_getsomeattrs(in, maxatt);
		    *tup = ExecCopySlotMinimalTuple(in);
		    MemoryContextSwitchTo(old);
		    *len = (*tup)->t_len;
		    for (int k = 0; k < nkeys; k++)
		    {
		        values[k] = in->tts_values[atts[k] - 1];
		        nulls[k] = in->tts_isnull[atts[k] - 1];
		    }
		}
	}
	SIFT_HOST_CATCH();
	return st;
}

extern Size sift_ord_work_mem_bytes(void);

Size
sift_ord_work_mem_bytes(void)
{
	return (Size) work_mem * 1024;
}

extern void sift_apc_rank_rstat_skip(void);

void
sift_apc_rank_rstat_skip(void)
{
	SIFT_PREAGG_RSTAT(rank_sort_skips);
}

extern SiftStatus sift_rank_begin_pg(RankPgState *pg, EState *estate, int flags, CRankKeyInit *init, RankInputs *out, SiftErrBuf *err);

SiftStatus
sift_rank_begin_pg(RankPgState *pg, EState *estate, int flags, CRankKeyInit *init, RankInputs *out, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		CustomScan *cs = (CustomScan *) pg->css.ss.ps.plan;
		TupleDesc	desc = pg->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor;
		SIFT_INVARIANT(list_length(cs->custom_private) >= 4, "incomplete rank sort keys");
		List	   *att = linitial(cs->custom_private), *op_l = lsecond(cs->custom_private), *coll = lthird(cs->custom_private), *nf = lfourth(cs->custom_private);
		MemoryContext pcxt = CurrentMemoryContext;

		pg->cxt = sift_mem_allocset_create(pcxt, "sift rank sort");
		pg->tupcxt = BumpContextCreate(pcxt, "sift rank sort tuples", ALLOCSET_DEFAULT_MINSIZE, SIFT_MEM_INIT_BLOCK, SIFT_MEM_MAX_BLOCK);
		pg->rowcxt = AllocSetContextCreate(pcxt, "sift rank sort row", ALLOCSET_SMALL_SIZES);
		pg->nkeys = list_length(att);
		pg->ssup = palloc0((Size) pg->nkeys * sizeof(SortSupportData));
		outerPlanState(&pg->css) = ExecInitNode(outerPlan(cs), estate, flags & ~(EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK));
		for (int k = 0; k < pg->nkeys; k++) {
			AttrNumber	a = (AttrNumber) list_nth_int(att, k);
			int16		typlen;
			bool		byval;
			get_typlenbyval(TupleDescAttr(desc, a - 1)->atttypid, &typlen, &byval);
			pg->ssup[k] = (SortSupportData) {.ssup_cxt = pcxt, .ssup_collation = list_nth_oid(coll, k), .ssup_nulls_first = list_nth_int(nf, k) != 0};
			PrepareSortSupportFromOrderingOp(list_nth_oid(op_l, k), &pg->ssup[k]);
			init[k] = (CRankKeyInit){
				.att = a,
				.sortop = list_nth_oid(op_l, k),
				.collation = pg->ssup[k].ssup_collation,
				.nulls_first = pg->ssup[k].ssup_nulls_first,
				.reverse = pg->ssup[k].ssup_reverse,
				.typlen = typlen,
				.byval = byval,
				.ssup = &pg->ssup[k],
				.init_kind = (byval && pg->ssup[k].comparator == ssup_datum_int32_cmp)		? RK_DIRECT_I32
							 : (byval && pg->ssup[k].comparator == ssup_datum_signed_cmp)	? RK_DIRECT_I64
							 : (byval && pg->ssup[k].comparator == ssup_datum_unsigned_cmp) ? RK_DIRECT_U64
																							: RK_RANKED};
		}
		out->parent = pcxt;
		out->context = pg->cxt;
		out->tuples = pg->tupcxt;
		out->row = pg->rowcxt;
		out->desc = desc;
		out->child = outerPlanState(&pg->css);
		out->slot = pg->css.ss.ss_ScanTupleSlot;
		out->random = (flags & (EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK)) != 0;
		out->nkeys = pg->nkeys;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_rank_own(RankPgState *pg, MemoryContext parent, void *rs, void (*release)(void *), SiftErrBuf *err);

SiftStatus
sift_rank_own(RankPgState *pg, MemoryContext parent, void *rs, void (*release)(void *), SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		pg->rs = rs;
		pg->owned = sift_rs_own(parent, rs, release);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern void * sift_rank_state(RankPgState *pg);

void *
sift_rank_state(RankPgState *pg)
{
	return pg->rs;
}

extern bool sift_rank_scan(RankPgState *pg, TupleTableSlot **slot);

bool
sift_rank_scan(RankPgState *pg, TupleTableSlot **slot)
{
	*slot = pg->css.ss.ss_ScanTupleSlot;
	return pg->css.ss.ps.state && ScanDirectionIsForward(pg->css.ss.ps.state->es_direction);
}

extern SiftStatus sift_rank_end_pg(RankPgState *pg, SiftErrBuf *err);

SiftStatus
sift_rank_end_pg(RankPgState *pg, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		ExecEndNode(outerPlanState(&pg->css));
		if (pg->owned)
		    sift_rs_owned_drop(pg->owned);
		pg->owned = NULL;
		pg->rs = NULL;
		MemoryContextDelete(pg->cxt);
		MemoryContextDelete(pg->tupcxt);
		MemoryContextDelete(pg->rowcxt);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_rank_rescan_pg(RankPgState *pg, bool *reuse, SiftErrBuf *err);

SiftStatus
sift_rank_rescan_pg(RankPgState *pg, bool *reuse, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		PlanState *child = outerPlanState(&pg->css);

		*reuse = !child->chgParam && !bms_overlap(pg->css.ss.ps.chgParam, child->plan->allParam);
		ExecScanReScan(&pg->css.ss);
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_rank_rescan_child(RankPgState *pg, SiftErrBuf *err);

SiftStatus
sift_rank_rescan_child(RankPgState *pg, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		sift_agg_rescan_child(&pg->css.ss.ps, outerPlanState(&pg->css));
	}
	SIFT_HOST_CATCH();
	return st;
}

extern SiftStatus sift_rank_explain_keys(RankPgState *pg, List *ancestors, ExplainState *es, bool *analyze, bool *text_fmt, SiftErrBuf *err);

SiftStatus
sift_rank_explain_keys(RankPgState *pg, List *ancestors, ExplainState *es, bool *analyze, bool *text_fmt, SiftErrBuf *err)
{
	SiftStatus  st;

	SIFT_HOST_TRY(err, st)
	{
		CustomScan *cs = (CustomScan *) pg->css.ss.ps.plan;
		Plan	   *ch = outerPlan(cs);
		SIFT_INVARIANT(list_length(cs->custom_private) >= 4, "incomplete rank sort keys");
		List	   *att = linitial(cs->custom_private), *coll = lthird(cs->custom_private), *nf = lfourth(cs->custom_private);
		List	   *ca = lcons(cs, list_copy(ancestors)), *ctx = set_deparse_context_plan(es->deparse_cxt, ch, ca), *keys = NIL;
		const bool	up = list_length(es->rtable) > 1 || es->verbose;
		for (int k = 0; k < list_length(att); k++) {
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
		*analyze = es->analyze;
		*text_fmt = es->format == EXPLAIN_FORMAT_TEXT;
	}
	SIFT_HOST_CATCH();
	return st;
}

extern void sift_ord_reset(MemoryContext cx);

void
sift_ord_reset(MemoryContext cx)
{
	if (cx)
	    MemoryContextReset(cx);
}

extern void sift_ord_delete(MemoryContext cx);

void
sift_ord_delete(MemoryContext cx)
{
	if (cx)
	    MemoryContextDelete(cx);
}
