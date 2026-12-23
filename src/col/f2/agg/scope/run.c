/*
 * col/f2/agg/scope/run.c - the executor of the scope aggregate of Sift Aggregate over a summary of Format 2 (planned by agg/scope/plan.c): the cube of each key the statement reads, or of each
 * month of it, or the newest rows of its ring, as the tuples of the scan.
 * The summary, with the rows of the parts it does not count read as the snapshot sees them, answers only when the index has heard of every change the snapshot sees (sift_f2_scope_open) and the cubes can say what the statement asks
 * (months are those of UTC: a timestamptz is cut into them only where the session writes its times in UTC); when they cannot, the node runs the aggregate over the join as the planner priced it,
 * which the path holds as its child.
 */
/* check-memory: allow-allocs every array here follows the aggregates of one statement and the keys of one summary */
#include "postgres.h"

#include <math.h>

#include "access/genam.h"
#include "catalog/pg_type.h"
#include "utils/rel.h"
#include "access/relation.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "access/tableam.h"
#include "commands/explain.h"
#include "common/int.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "pgstat.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/timestamp.h"
#include "utils/tuplestore.h"

#include "agg/agg.h"
#include "agg/scope/route.h"
#include "agg/cscan.h"
#include "agg/scan_src.h"
#include "col/f2/agg/scan.h"
#include "col/f2/agg/scope/int.h"
#include "col/f2/agg/scope/lookup.h"
#include "col/f2/agg/scope/run.h"
#include "col/f2/agg/scope/topn_ext.h"
#include "core/zoneoff.h"
#include "col/am.h"
#include "col/col.h"
#include "col/f2/scope/scope.h"
#include "core/errctx.h"
#include "core/explain.h"
#include "col/f2/scope/route.h"
#include "col/f2/scope/xstats.h"
#include "core/page_io.h"
#include "core/cmp.h"
#include "core/memtrack.h"
#include "core/compat.h"

static Datum
member_col_datum(const ScopeState *st, int col, int64 eid)
{
	const Oid	t = TupleDescAttr(st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, col)->atttypid;

	return t == INT2OID ? Int16GetDatum((int16) eid) : t == INT4OID ? Int32GetDatum((int32) eid) : Int64GetDatum(eid);
}

static void
scope_begin(CustomScanState *node, EState *estate, int eflags)
{
	ScopeState *st = (ScopeState *) node;
	CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	const Bitmapset *kept = sift_agg_scope_parts_kept(cs, &node->ss.ps, eflags);

	foreach_ptr(List, packed, (List *) linitial(cs->custom_private))
		if (bms_is_member(foreach_current_index(packed), kept))
			st->scopes = lappend(st->scopes, sift_agg_scope_spec_unpack(packed));
	st->spec = st->scopes != NIL ? linitial(st->scopes) : sift_agg_scope_spec_unpack(linitial(linitial(cs->custom_private)));
	for (int i = 0; i < st->spec->ncols; i++)
	{
		st->emit_key |= st->spec->col[i] == SCOPE_COL_KEY;
		if (st->spec->col[i] == SCOPE_COL_MONTH && i < list_length(cs->custom_scan_tlist))
			st->time_grain = sift_agg_scope_expr_grain((const Node *) list_nth_node(TargetEntry, cs->custom_scan_tlist, i)->expr);
	}
	if (st->scopes != NIL)
		st->rel = st->spec->is_table ? table_open(st->spec->relid, AccessShareLock) : index_open(st->spec->relid, AccessShareLock);
	st->rcx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg scope rows");
	st->nkeys = -1;
	st->dset1_meas = -1;
	if (st->rel != NULL && sift_keymap_type(st->spec->key_type))
		st->km = sift_f2_scope_plan_keymap(st->rel, st->spec->summary_oid, st->spec->ord);
	foreach_ptr(Plan, child, cs->custom_plans)
	{
		const bool	defer = foreach_current_index(child) == 0 && st->spec->fallback_final;
		const bool	prev_defer = sift_agg_defer_route_init;
		PlanState  *ps;

		if (defer)
			sift_agg_defer_route_init = true;
		PG_TRY();
		{
			ps = ExecInitNode(child, estate, eflags);
		}
		PG_FINALLY();
		{
			sift_agg_defer_route_init = prev_defer;
		}
		PG_END_TRY();
		node->custom_ps = lappend(node->custom_ps, ps);
	}
	{
		SiftScopeInputLayout layout;

		sift_agg_scope_input_layout(st->spec, list_length(node->custom_ps), list_length(cs->custom_exprs), &layout);
		if (layout.expr_key >= 0)
		{
			Expr	   *kexpr = list_nth(cs->custom_exprs, layout.expr_key);

			st->key = ExecInitExpr(kexpr, &node->ss.ps);
			st->key_type = st->spec->key_array ? get_element_type(exprType((Node *) kexpr)) : exprType((Node *) kexpr);
		}
		{
			int			expr_at = layout.expr_lo.at;

			sift_f2_scope_init_bound_exprs(&node->ss.ps, cs->custom_exprs, layout.expr_lo.n, &expr_at, &st->lo, &st->lo_type);
			SIFT_INVARIANT(expr_at == layout.expr_hi.at, "scope lo_exprs end %d does not match hi_exprs start %d", expr_at, layout.expr_hi.at);
			sift_f2_scope_init_bound_exprs(&node->ss.ps, cs->custom_exprs, layout.expr_hi.n, &expr_at, &st->hi, &st->hi_type);
			if (layout.expr_limit >= 0)
				st->limit = ExecInitExpr(list_nth(cs->custom_exprs, layout.expr_limit), &node->ss.ps);
			if (layout.expr_offset >= 0)
				st->offset = ExecInitExpr(list_nth(cs->custom_exprs, layout.expr_offset), &node->ss.ps);
		}
		if (layout.expr_member_cover >= 0)
		{
			Expr	   *expr = list_nth(cs->custom_exprs, layout.expr_member_cover);

			st->member_cover = ExecInitExpr(expr, &node->ss.ps);
			st->member_cover_type = exprType((Node *) expr);
		}
	}
	if (st->spec->topk)
		st->scan_spec = sift_agg_spec_unpack(lsecond(cs->custom_private), estate->es_param_list_info);
}

static bool
key_list(ScopeState *st, int64 **keys, uint32 *nkeys)
{
	const ScopeSpec *sp = st->spec;
	SiftScopeInputLayout layout;
	SiftScopeKeyArgs a;

	sift_agg_scope_input_layout(sp, list_length(st->css.custom_ps), -1, &layout);
	a = (SiftScopeKeyArgs) {.key = st->key,.key_type = st->key_type,.array = sp->key_array,.km = st->km,.ec = st->css.ss.ps.ps_ExprContext,
		.rel = layout.ps_key_rel >= 0 ? list_nth(st->css.custom_ps, layout.ps_key_rel) : NULL,.n_group_cols = sp->nkey_rel_groups};

	if (sift_f2_scope_key_list(&a, keys, nkeys, &st->kr_vals, &st->kr_nulls))
		return true;
	st->fallback = "the relations joined to the scope key give more keys than the summary is read for";
	return false;
}


static void
push_row(void *arg, Datum *v, bool *n)
{
	ScopeState *st = arg;
	MemoryContext old = MemoryContextSwitchTo(st->rcx);

	if (st->ts == NULL)
	{
		/* Share work_mem with the open scope reader (sift scope reader + summary) inside st->rcx. */
		const int	max_kb = Max(work_mem / 2, 64);

		st->ts = tuplestore_begin_heap(false, false, max_kb);
		st->ts_slot = MakeSingleTupleTableSlot(st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, &TTSOpsMinimalTuple);
	}
	tuplestore_putvalues(st->ts, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, v, n);
	st->nrows++;
	if ((st->nrows & 255) == 0 && st->mt_init)
		(void) sift_mem_used(&st->mt);
	MemoryContextSwitchTo(old);
}

void
sift_f2_scope_dim_push_row(void *arg, Datum *v, bool *n)
{
	ScopeState *st = arg;
	const ScopeSpec *sp = st->spec;

	for (int i = 0; i < sp->ncols; i++)
	{
		const int	label_idx = scope_col_idx(sp->col[i], SCOPE_COL_PERIOD);

		if (label_idx >= 0)
		{
			const Const *l = list_nth(list_nth(sp->period_labels, st->period), label_idx);

			n[i] = l->constisnull;
			v[i] = l->constvalue;
		}
		else if (sp->col[i] == SCOPE_COL_MEMBER && !n[i])
			v[i] = member_col_datum(st, i, DatumGetInt64(v[i]));
		else if (sp->col[i] == SCOPE_COL_KEY && sp->by_member && !n[i])
			v[i] = st->member_key_datum;
	}
	push_row(st, v, n);
}

/* count(DISTINCT key) of a tuple: the keys added into it that hold a row, or whether the one key of it does */
static int64
row_keys(const ScopeState *st, const SiftScopeCubeAcc *c)
{
	const ScopeSpec *sp = st->spec;

	return !sp->by_key && sp->ngroup_dims == 0 && (!sift_agg_scope_keys_bound(sp) || sift_agg_scope_keys_listed(sp)) ? st->merged_keys : c->row_count > 0;
}

/* A tuple: the key, the time bucket and the aggregates of the cube, in the order of the scan tlist */
static void
emit_row(void *arg, Datum key, int32 month, const SiftScopeCubeAcc *c)
{
	ScopeState *st = arg;
	const ScopeSpec *sp = st->spec;
	const int	d1m = st->merge ? sift_scope_merge_dset1_meas(st->merge) : (st->sc ? st->sc->dset_filter_meas : st->dset1_meas);
	MemoryContext old;
	Datum	   *v;
	bool	   *n;

	if (sp->map_each)
		return sift_f2_scope_map_each_emit(st->sc, sp, st->w_cur, st->time_grain, d1m, key, month, c, st->cur_kr_vals,
										   st->cur_kr_nulls, row_keys(st, c), st->member_key_datum,
										   st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, sift_f2_scope_dim_push_row, st, &st->inexact);
	if (sp->nbin_bands > 0)
		return sift_f2_scope_bin_band_emit(sp, st->time_grain, key, month, c, st->cur_kr_vals, st->cur_kr_nulls, st->member_key_datum, sift_f2_scope_dim_push_row, st, &st->inexact);
	old = MemoryContextSwitchTo(st->row_cx);
	v = palloc(Max(sp->ncols, 1) * sizeof(Datum));
	n = palloc0(Max(sp->ncols, 1) * sizeof(bool));

	for (int i = 0; i < sp->ncols; i++)
	{
		const int	label_idx = scope_col_idx(sp->col[i], SCOPE_COL_PERIOD);
		const Const *label = label_idx >= 0 ? list_nth(list_nth(sp->period_labels, st->period), label_idx) : NULL;
		const int	kridx = scope_col_idx(sp->col[i], SCOPE_COL_KEY_REL_GROUP);
		uint64		dval = 0;
		bool		is_dist = false;

		if (sp->col[i] >= 0 && !sift_f2_scope_col_check(st->sc, sp, st->w_cur, st->time_grain, month, &sp->agg[sp->col[i]], c, d1m, &dval, &is_dist))
		{
			st->inexact = true;
			break;
		}
		if (kridx >= 0 && st->cur_kr_vals != NULL)
		{
			n[i] = st->cur_kr_nulls[kridx];
			v[i] = st->cur_kr_vals[kridx];
		}
		else if (sp->col[i] == SCOPE_COL_MEMBER)
		{
			n[i] = st->member_is_null;
			v[i] = st->member_is_null ? (Datum) 0 : member_col_datum(st, i, DatumGetInt64(key));
		}
		else
		{
			n[i] = label != NULL && label->constisnull;
			v[i] = label != NULL ? label->constvalue : is_dist ? Int64GetDatum((int64) dval) :
				sp->col[i] == SCOPE_COL_KEY ? (sp->by_member ? st->member_key_datum : key) :
				sp->col[i] == SCOPE_COL_MONTH ? sift_f2_scope_bucket_datum(sp, st->time_grain, month) :
				sp->col[i] == SCOPE_COL_KEYS ? Int64GetDatum(row_keys(st, c)) : sift_f2_scope_agg_datum(&sp->agg[sp->col[i]], c, &n[i]);
		}
	}
	if (!st->inexact)
		push_row(st, v, n);
	MemoryContextSwitchTo(old);
	if (old != st->row_cx)
		MemoryContextReset(st->row_cx);
}

void
sift_f2_scope_add_row(ScopeState *st, const SiftScopeCubeAcc *c, int64 key, int32 month)
{
	MemoryContext old;
	Datum		datum;

	if (st->spec->by_month && !sift_f2_scope_bucket_ok(st->spec, st->time_grain, month))
	{
		st->fallback = "a bucket of the dates from 294277-01-01 on, which date_trunc raises on";
		st->inexact = true;
		return;
	}
	if (st->buf_cubes)
	{
		if (st->npending >= SIFT_SCOPE_DIM_JOIN_MAX_KEYS)
		{
			st->inexact = true;
			return;
		}
		if (st->npending == st->cap_pending)
		{
			st->cap_pending = st->cap_pending == 0 ? 16 : st->cap_pending * 2;
			st->pcubes = st->pcubes ? repalloc(st->pcubes, (Size) st->cap_pending * sizeof(SiftScopeCubeAcc)) : palloc((Size) st->cap_pending * sizeof(SiftScopeCubeAcc));
			st->pkey = st->pkey ? repalloc(st->pkey, (Size) st->cap_pending * sizeof(int64)) : palloc((Size) st->cap_pending * sizeof(int64));
			st->pmonth = st->pmonth ? repalloc(st->pmonth, (Size) st->cap_pending * sizeof(int32)) : palloc((Size) st->cap_pending * sizeof(int32));
		}
		sift_scube_copy(&st->pcubes[st->npending], c);
		st->pkey[st->npending] = key;
		st->pmonth[st->npending++] = month;
		return;
	}
	if (st->kr_mt != NULL)
	{
		if (c->row_count > 0)
			sift_smonth_merge_cube(st->kr_mt, c->shape, month, c, NULL);
		return;
	}
	old = MemoryContextSwitchTo(st->row_cx);
	datum = st->spec->by_member ? Int64GetDatum(key) : st->emit_key ? key_datum(st, key) : (Datum) 0;
	if (st->spec->nlookups > 0)
		sift_f2_scope_lookup_emit(st->spec, st->sc, &st->dx, &st->dim_ext, c, datum, month, st->time_grain, sift_f2_scope_dim_push_row, st, &st->inexact);
	else if (st->spec->has_dim_usage)
	{
		if (st->dim_ext.use_ext)
			sift_f2_scope_dim_ext_emit(st->spec, st->sc, &st->dx, &st->dim_ext, c, datum, month, st->time_grain, sift_f2_scope_dim_push_row, st, &st->inexact);
		else
			sift_f2_scope_dim_emit(st->spec, st->sc, &st->dx, c, datum, month, sift_f2_scope_dim_push_row, st, &st->inexact);
	}
	else if (st->merge != NULL)
		sift_scope_merge_add(st->merge, datum, month, st->spec, st->sc != NULL ? st->sc->dset_filter_meas : -1, c);
	else
		emit_row(st, datum, month, c);
	MemoryContextSwitchTo(old);
	MemoryContextReset(st->row_cx);
}

/* The months of the cubes are those of UTC: a statement that cuts a timestamptz into the months of another zone is the join's */
static bool
months_exact(const ScopeState *st)
{
	return !st->spec->by_month || st->spec->month_utc || sift_scope_monthmap_tz_safe(st->spec->month_zoned, zone_is_utc(session_timezone));
}

typedef struct SavedSource
{
	ScopeSpec  *spec;
	Relation	rel;
	SiftKeyMap *km;
} SavedSource;

static inline SavedSource
save_source(const ScopeState *st)
{
	return (SavedSource) {st->spec, st->rel, st->km};
}

static inline void
restore_source(ScopeState *st, SavedSource saved)
{
	st->spec = saved.spec;
	st->rel = saved.rel;
	st->km = saved.km;
}

typedef struct OpenSource
{
	ScopeSpec  *spec;
	Relation	rel;
	SiftKeyMap *km;
	SiftF2Scope *sc;
	int64	   *keys;
	uint32		nkeys;
	Datum	  **kr_vals;
	bool	  **kr_nulls;
	uint64		keys_read;
} OpenSource;

static bool
open_source(ScopeState *st, EState *estate, SiftScopeSpan span, OpenSource *os)
{
	os->spec = st->spec;
	os->rel = st->rel;
	os->km = st->km;
	st->kr_vals = NULL;
	st->kr_nulls = NULL;
	if (IsolationUsesXactSnapshot() && estate->es_snapshot != NULL && estate->es_snapshot->curcid > FirstCommandId)
	{
		st->fallback = "REPEATABLE READ after own DML";
		return false;
	}
	if (!key_list(st, &os->keys, &os->nkeys) ||
		(os->sc = sift_f2_scope_open_summary(st->rel, st->spec, st->km, estate->es_snapshot, span, os->keys, os->nkeys)) == NULL)
		return false;
	os->kr_vals = st->kr_vals;
	os->kr_nulls = st->kr_nulls;
	if ((st->spec->has_member_cover || st->spec->has_member_rel || st->spec->has_cover_probe) &&
		!sift_f2_scope_verify_member_cover(&st->css, st->spec, st->rel, os->sc, st->km, estate->es_snapshot,
										   st->member_cover, st->member_cover_type, os->keys, os->nkeys, &st->fallback))
	{
		sift_f2_scope_close(os->sc);
		os->sc = NULL;
		return false;
	}
	return true;
}

static bool
read_open_source(ScopeState *st, const SiftScopeMonthWindow *w, OpenSource *os)
{
	SiftF2Scope *sc = os->sc;
	const uint64 saved_keys = st->keys_read;
	bool		ok;
	bool		overflow = false;

	st->spec = os->spec;
	st->rel = os->rel;
	st->km = os->km;
	st->kr_vals = os->kr_vals;
	st->kr_nulls = os->kr_nulls;
	st->keys_read = 0;
	memset(&st->dim_ext, 0, sizeof(st->dim_ext));
	st->dim_ext.w_cur = st->w_cur;
	st->dim_ext.lookup = st->lookup;
	if (st->spec->has_dim_usage || st->spec->nlookups > 0)
	{
		const bool	use_ext = sift_f2_scope_dim_ext_needed(&st->css, st->spec) || st->time_grain != SCOPE_GRAIN_MONTH;
		const int	rc = use_ext ? sift_f2_scope_dim_ext_prepare(&st->css, st->spec, sc, &st->dx, &st->dim_ext, false) :
			sift_f2_scope_dim_prepare(&st->css, st->spec, sc, &st->dx);
		if (rc == 0)
		{
			st->fallback = "dimension values cannot be resolved";
			st->keys_read = saved_keys;
			return false;
		}
		overflow = (rc < 0);
	}
	st->sc = sc;
	st->member_key_datum = st->emit_key && st->spec->by_member && os->nkeys > 0 ? key_datum(st, os->keys[0]) : (Datum) 0;
	st->mode = Max(st->mode, sift_f2_scope_mode(sc));
	st->nkeys = sift_agg_scope_keys_bound(st->spec) || st->spec->topk ? os->nkeys : sc->meta.hdr.nkeys;
	if (overflow && st->spec->nkey_rel_groups > 0 && !st->spec->by_key)
	{
		st->fallback = "dimension groups exceed the scope limit";
		st->sc = NULL;
		st->keys_read = saved_keys;
		return false;
	}
	if (overflow)
	{
		st->buf_cubes = true;
		st->npending = 0;
		ok = sift_f2_scope_read_summary(st, sc, w, os->keys, os->nkeys);
		st->buf_cubes = false;
		if (ok)
			ok = sift_f2_scope_collect_active_fks(st->spec, st->pcubes, st->npending, &st->dim_ext) &&
				sift_f2_scope_dim_ext_prepare(&st->css, st->spec, sc, &st->dx, &st->dim_ext, true) == 1;
		for (int i = 0; i < st->npending; i++)
		{
			if (ok && !st->inexact)
				sift_f2_scope_add_row(st, &st->pcubes[i], st->pkey[i], st->pmonth[i]);
			sift_scube_free(&st->pcubes[i]);
		}
		ok = ok && !st->inexact;
	}
	else if (st->spec->list_cube)
		ok = sift_f2_scope_list_cube_run(st, sc, w, os->keys, os->nkeys);
	else if (st->spec->topk)
		ok = sift_f2_scope_topk_run(&st->css, st->spec, st->scan_spec, st->rel, sc, st->km, st->limit, st->offset, w, os->keys, os->nkeys,
									&st->vals, &st->nulls, &st->nrows, &st->cap_rows, &st->heap_fetches, &st->fallback);
	else
		ok = sift_f2_scope_read_summary(st, sc, w, os->keys, os->nkeys);
	if (st->keys_read > os->keys_read)
		os->keys_read = st->keys_read;
	st->keys_read = saved_keys;
	st->sc = NULL;
	return ok;
}

static bool
read_open_sources(ScopeState *st, OpenSource *opened, int nopened, const SiftScopeMonthWindow *w)
{
	const SavedSource saved = save_source(st);
	bool		ok = true;
	SiftErrCtx	ctx;
	SiftScopeMerge *merge = nopened != 1 ? sift_scope_merge_begin(st->spec) : NULL;

	st->merge = merge;
	st->w_cur = w;
	PG_TRY();
	{
		for (int i = 0; i < nopened; i++)
		{
			sift_errctx_push(&ctx, RelationGetRelid(opened[i].rel));
			ok = read_open_source(st, w, &opened[i]);
			sift_errctx_pop(&ctx);
			if (!ok)
				break;
		}
	}
	PG_FINALLY();
	{
		restore_source(st, saved);
		st->sc = NULL;
		st->merge = NULL;
	}
	PG_END_TRY();
	if (ok && merge != NULL)
	{
		st->dset1_meas = sift_scope_merge_dset1_meas(merge);
		sift_scope_merge_emit(merge, emit_row, st);
		if (!st->inexact && st->nrows == 0 && sift_f2_scope_is_scalar(st->spec))
			emit_row(st, 0, 0, sift_scube_none());
	}
	else if (merge != NULL)
		sift_scope_merge_free(merge);
	st->w_cur = NULL;
	st->dset1_meas = -1;
	return ok && !st->inexact;
}

static void
scope_run(ScopeState *st, EState *estate)
{
	MemoryContext old = MemoryContextSwitchTo(st->rcx);
	const int	np = Max(st->spec->nperiods, 1);
	const int	nscopes = list_length(st->scopes);
	MemoryContext open_cx = sift_mem_allocset_create(st->rcx, "sift agg scope open");
	MemoryContext period_cx = st->spec->nperiods > 0 ? sift_mem_allocset_create(st->rcx, "sift agg scope period") : st->rcx;
	SiftScopeMonthWindow wins_stack[8];
	SiftScopeMonthWindow *wins = np <= (int) lengthof(wins_stack) ? wins_stack : palloc_array(SiftScopeMonthWindow, np);
	OpenSource	open_stack[4];
	OpenSource *opened = nscopes <= (int) lengthof(open_stack) ? open_stack : palloc0_array(OpenSource, nscopes);
	volatile int nopened = 0;

	if (nscopes <= (int) lengthof(open_stack))
		memset(open_stack, 0, sizeof(open_stack));
	if (!st->mt_init)
	{
		sift_mem_init(&st->mt, "agg_scope_summary", st->rcx, false, SIFT_BUDGET_WORK_MEM, 1, 1);
		st->mt_init = true;
	}
	if (st->row_cx == NULL)
		st->row_cx = sift_mem_allocset_create(st->rcx, "sift agg scope row");
	st->started = true;
	st->from_summary = months_exact(st);
	if (!st->from_summary)
		st->fallback = "the months of the summary are those of UTC, not of the session time zone";
	for (int p = 0; st->from_summary && p < np; p++)
	{
		const int	lo = p * st->spec->nlo,
					hi = p * st->spec->nhi;

		if (!sift_f2_scope_month_window(st->css.ss.ps.ps_ExprContext, st->spec, lo > 0 ? st->lo + lo : st->lo, lo > 0 ? st->lo_type + lo : st->lo_type,
										hi > 0 ? st->hi + hi : st->hi, hi > 0 ? st->hi_type + hi : st->hi_type, &wins[p]))
		{
			st->fallback = "the time window has a NULL or infinite bound, or spans more months than the cubes are worth";
			st->from_summary = false;
		}
	}
	if (st->from_summary && nscopes > 0)
	{
		const SiftScopeSpan span = sift_f2_scope_union_window_spans(wins, np);
		const SavedSource saved = save_source(st);
		SiftErrCtx	ctx;

		PG_TRY();
		{
			MemoryContextSwitchTo(open_cx);
			foreach_ptr(ScopeSpec, spec, st->scopes)
			{
				const int	idx = foreach_current_index(spec);

				st->spec = spec;
				if (idx > 0)
				{
					st->rel = spec->is_table ? table_open(spec->relid, AccessShareLock) : index_open(spec->relid, AccessShareLock);
					st->km = saved.km == NULL ? NULL : sift_f2_scope_plan_keymap(st->rel, spec->summary_oid, spec->ord);
				}
				else
					st->rel = saved.rel, st->km = saved.km;
				opened[idx].rel = st->rel;
				nopened = idx + 1;
				sift_errctx_push(&ctx, RelationGetRelid(st->rel));
				st->from_summary = open_source(st, estate, span, &opened[idx]);
				sift_errctx_pop(&ctx);
				if (!st->from_summary)
					break;
			}
			restore_source(st, saved);
			if (st->from_summary && st->spec->nlookups > 0 &&
				!sift_f2_scope_lookup_prepare(&st->css, st->spec, &st->lookup))
			{
				st->fallback = "dimension values cannot be resolved";
				st->from_summary = false;
			}
			MemoryContextSwitchTo(period_cx);
			for (st->period = 0; st->from_summary && st->period < np; st->period++)
			{
				sift_f2_scope_apply_period_shift(st->scopes, st->spec, st->period);
				st->from_summary = read_open_sources(st, opened, nopened, &wins[st->period]);
				if (period_cx != st->rcx)
					MemoryContextReset(period_cx);
			}
		}
		PG_FINALLY();
		{
			sift_f2_scope_lookup_free(&st->lookup);
			st->dim_ext.lookup = NULL;
			for (int i = 0; i < nopened; i++)
			{
				if (opened[i].sc != NULL)
				{
					if (st->from_summary && opened[i].sc->summary != NULL)
						pgstat_count_index_scan(opened[i].sc->summary);
					sift_f2_scope_close(opened[i].sc);
				}
				st->keys_read += opened[i].keys_read;
				if (opened[i].rel != NULL && opened[i].rel != saved.rel)
					relation_close(opened[i].rel, NoLock);
			}
			restore_source(st, saved);
			st->sc = NULL;
			st->merge = NULL;
			st->kr_vals = NULL;
			st->kr_nulls = NULL;
		}
		PG_END_TRY();
	}
	else if (st->from_summary && nscopes == 0)
	{
		if (sift_f2_scope_is_scalar(st->spec))
			emit_row(st, 0, 0, sift_scube_none());
		st->from_summary = !st->inexact;
	}
	if (!st->from_summary && st->fallback == NULL)
		st->fallback = sift_scope_xs.fallback != NULL ? sift_scope_xs.fallback :
			sift_agg_scope_repair_reason(sift_f2_scope_has_agg_kind(st->spec, true),
										 sift_f2_scope_has_agg_kind(st->spec, false), sift_scope_xs.delta.updates > 0);
	(void) sift_mem_used(&st->mt);
	MemoryContextSwitchTo(old);
	if (period_cx != st->rcx)
		MemoryContextDelete(period_cx);
	MemoryContextDelete(open_cx);
}

static TupleTableSlot *
scope_next(ScanState *ss)
{
	ScopeState *st = (ScopeState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;

	ExecClearTuple(slot);
	if (st->ts != NULL)
	{
		if (!tuplestore_gettupleslot(st->ts, true, false, st->ts_slot))
			return NULL;
		return ExecCopySlot(slot, st->ts_slot);
	}
	if (st->at >= st->nrows)
		return NULL;
	memcpy(slot->tts_values, st->vals[st->at], st->spec->ncols * sizeof(Datum));
	memcpy(slot->tts_isnull, st->nulls[st->at], st->spec->ncols * sizeof(bool));
	st->at++;
	return ExecStoreVirtualTuple(slot);
}

static bool scope_recheck(ScanState *ss, TupleTableSlot *slot) { return true; }

/* The rows of the join are the node's own: the slot the child leaves its rows in is not the kind of slot the parents of this node were compiled against */
static TupleTableSlot *
join_next(ScanState *ss)
{
	TupleTableSlot *row = ExecProcNode((PlanState *) linitial(((CustomScanState *) ss)->custom_ps));

	return TupIsNull(row) ? NULL : ExecCopySlot(ss->ss_ScanTupleSlot, row);
}

static void scope_read(void *arg) { ScopeState *st = arg; scope_run(st, st->css.ss.ps.state); }

static TupleTableSlot *
scope_exec(CustomScanState *node)
{
	ScopeState *st = (ScopeState *) node;
	MemoryContext old = CurrentMemoryContext;
	TupleTableSlot *slot;

	if (!st->started)
		sift_scope_xs_count(st->css.ss.ps.instrument != NULL ? &st->xs : NULL, scope_read, st);	/* EXPLAIN (ANALYZE) counts the read */
	if (!st->from_summary && st->spec->fallback_final)
	{
		TupleTableSlot *out_slot = node->ss.ps.ps_ProjInfo != NULL ? node->ss.ps.ps_ProjInfo->pi_state.resultslot : node->ss.ss_ScanTupleSlot;
		TupleTableSlot *row = ExecProcNode((PlanState *) linitial(node->custom_ps));

		slot = TupIsNull(row) ? NULL : ExecCopySlot(out_slot, row);
	}
	else
		slot = ExecScan(&node->ss, st->from_summary ? scope_next : join_next, scope_recheck);
	MemoryContextSwitchTo(old);
	return slot;
}

static void
scope_reset(ScopeState *st)
{
	if (st->ts_slot != NULL) { ExecDropSingleTupleTableSlot(st->ts_slot); st->ts_slot = NULL; }
	if (st->ts != NULL) { tuplestore_end(st->ts); st->ts = NULL; }
	if (st->mt_init) { sift_mem_end(&st->mt); st->mt_init = false; }
	MemoryContextReset(st->rcx);
	st->row_cx = NULL;
	if (st->km != NULL)
		sift_keymap_forget(st->km);
	st->vals = st->kr_vals = NULL; st->cur_kr_vals = NULL;
	st->nulls = st->kr_nulls = NULL; st->cur_kr_nulls = NULL;
	st->kr_mt = NULL;
	st->pcubes = NULL; st->pkey = NULL; st->pmonth = NULL;
	st->w_cur = NULL; st->fallback = NULL; st->member_key_datum = 0;
	st->buf_cubes = st->started = st->from_summary = st->inexact = false;
	st->npending = st->cap_pending = st->nrows = st->cap_rows = st->at = st->mode = 0;
	st->keys_read = st->merged_keys = st->heap_fetches = 0;
	st->nkeys = st->dset1_meas = -1;
}

static void
scope_end(CustomScanState *node)
{
	ScopeState *st = (ScopeState *) node;

	scope_reset(st);
	foreach_ptr(PlanState, child, node->custom_ps)
		ExecEndNode(child);
	MemoryContextDelete(st->rcx);
	if (st->rel != NULL)
		relation_close(st->rel, NoLock);
}

static void
scope_rescan(CustomScanState *node)
{
	scope_reset((ScopeState *) node);
	sift_cscan_rescan(node);
}

static void
scope_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	ScopeState *st = (ScopeState *) node;
	const CustomScan *cs = (const CustomScan *) node->ss.ps.plan;
	SiftScopeInputLayout layout;
	ScopeShow	show;

	sift_agg_scope_input_layout(st->spec, -1, list_length(cs->custom_exprs), &layout);
	show = (ScopeShow) {st->rel, st->spec, layout.expr_key >= 0 ? list_nth(cs->custom_exprs, layout.expr_key) : NULL, st->started ? st->nkeys : -1, st->fallback};

	ExplainPropertyText(st->spec->is_table && !OidIsValid(st->spec->summary_oid) ? "Table" : "Index", get_rel_name(OidIsValid(st->spec->summary_oid) ? st->spec->summary_oid : st->spec->relid), es);
	if (list_length(st->scopes) != 1)
		ExplainPropertyInteger("Partitions Considered", NULL, list_length(st->scopes), es);
	if (st->rel != NULL)
		sift_agg_scope_show(&show, &node->ss.ps, ancestors, es);
	ExplainPropertyText("Scope Source", !st->started ? "Summary or join" : st->from_summary ? (st->spec->topk ? "Stored Top-N" : "Stored summary") : "Join", es);
	if (st->started && st->from_summary && !st->spec->topk)
	{
		ExplainPropertyText("Summary Coverage", st->mode == SIFT_SERVE_DELTA_CUBE ? "Corrected with changes" : "Current", es);
		ExplainPropertyUInteger("Stored Summaries Read", NULL, st->keys_read, es);
	}
	if (st->started && st->from_summary && OidIsValid(st->spec->fetch_index))
		ExplainPropertyUInteger("Heap Fetches", NULL, st->heap_fetches, es);
	if (es->analyze && st->started)
		sift_scope_xs_explain(&st->xs, es);
}

static const CustomExecMethods scope_exec_methods = {
	.CustomName = "Sift Scope Summary",
	.BeginCustomScan = scope_begin,
	.ExecCustomScan = scope_exec,
	.EndCustomScan = scope_end,
	.ReScanCustomScan = scope_rescan,
	.ExplainCustomScan = scope_explain,
};

SIFT_CSCAN_CREATE_STATE(scope_create_state, ScopeState, scope_exec_methods, NULL)

const CustomScanMethods sift_agg_scope_plan_methods = {"Sift Scope Summary", scope_create_state};
