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
#include "agg/cscan.h"
#include "agg/scan_src.h"
#include "col/f2/agg/scan.h"
#include "col/f2/agg/scope/int.h"
#include "col/f2/agg/scope/lookup.h"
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

typedef struct ScopeState
{
	CustomScanState css;
	ScopeSpec  *spec;
	List	   *scopes;
	SiftScopeMerge *merge;
	Relation	rel;			/* the index that keeps the summary, or the sift_table */
	ExprState  *key;
	Oid			key_type;
	SiftKeyMap *km;				/* the codes of a text, varchar or uuid key of the scope (the statement's own map), NULL for an integer key */
	ExprState **lo;
	Oid		   *lo_type;
	ExprState **hi;
	Oid		   *hi_type;
	ExprState  *limit;
	ExprState  *offset;
	MemoryContext rcx;
	MemoryContext row_cx;
	Tuplestorestate *ts;
	TupleTableSlot *ts_slot;
	SiftMemTracker mt;
	bool		mt_init;
	bool		started;
	bool		from_summary;
	bool		emit_key;
	Datum	  **vals;
	bool	  **nulls;
	int			nrows;
	int			cap_rows;
	int			at;
	uint64		keys_read;
	int64		merged_keys;	/* of the cube the keys of a list or of the summary add up to: those that hold a row */
	int64		nkeys;			/* the keys the run had (-1: not run) */
	const char *fallback;		/* why the run took the join (NULL: it read the summary) */
	SiftAggSpec *scan_spec;				/* the newest rows of a key (spec->topk): the columns of the rows */
	bool		inexact;		/* a minimum or maximum cannot be kept after the pair edits, a measure holds NaNs of distinct bits, or a bucket has no label: the join answers */
	SiftScopeServeMode mode;	/* how the summary served the read */
	SiftF2Scope *sc;			/* active summary during read_summary for dim_run */
	SiftScopeDimExec dx;		/* prepared dim join keys & dict codes */
	SiftScopeDimExt dim_ext;	/* extended dim filters, output dim join map, F8<->numeric */
	ScopeTimeGrain time_grain;	/* month / year / day when spec->by_month is set */
	int			period;			/* the period being read, whose labels its tuples carry */
	uint64		heap_fetches;	/* the rows of a ring fetched by their unique key */
	Datum	   *cur_kr_vals;
	bool	   *cur_kr_nulls;
	Datum	  **kr_vals;
	bool	  **kr_nulls;
	SiftScopeMonthTable *kr_mt;
	bool		buf_cubes;
	SiftScopeCubeAcc *pcubes;
	int64	   *pkey;
	int32	   *pmonth;
	int			npending;
	int			cap_pending;
	const SiftScopeMonthWindow *w_cur;
	int			dset1_meas;
	Datum		member_key_datum;
	bool		member_is_null;
	SiftScopeExecStats xs;		/* EXPLAIN (ANALYZE): what the reads of the summary did */
} ScopeState;

static Datum
member_col_datum(const ScopeState *st, int col, int64 eid)
{
	const Oid	t = TupleDescAttr(st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, col)->atttypid;

	return t == INT2OID ? Int16GetDatum((int16) eid) : t == INT4OID ? Int32GetDatum((int32) eid) : Int64GetDatum(eid);
}

static void
init_bound_exprs(PlanState *ps, const List *exprs, int n, int *at, ExprState ***out, Oid **types)
{
	if (n <= 0)
		return;
	*out = palloc(n * sizeof(ExprState *));
	*types = palloc(n * sizeof(Oid));
	for (int i = 0; i < n; i++)
	{
		Expr	   *e = list_nth(exprs, (*at)++);

		(*out)[i] = ExecInitExpr(e, ps);
		(*types)[i] = exprType((Node *) e);
	}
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
		node->custom_ps = lappend(node->custom_ps, ExecInitNode(child, estate, eflags));
	if (st->spec->key_given)
	{
		st->key = ExecInitExpr(linitial(cs->custom_exprs), &node->ss.ps);
		st->key_type = st->spec->key_array ? get_element_type(exprType(linitial(cs->custom_exprs))) : exprType(linitial(cs->custom_exprs));
	}
	{
		const int	periods = Max(st->spec->nperiods, 1);
		int			expr_at = st->spec->key_given;

		init_bound_exprs(&node->ss.ps, cs->custom_exprs, periods * st->spec->nlo, &expr_at, &st->lo, &st->lo_type);
		init_bound_exprs(&node->ss.ps, cs->custom_exprs, periods * st->spec->nhi, &expr_at, &st->hi, &st->hi_type);
		if (st->spec->topk && st->spec->limit == 0)
			st->limit = ExecInitExpr(list_nth(cs->custom_exprs, expr_at++), &node->ss.ps);
		if (st->spec->topk && st->spec->offset < 0)
			st->offset = ExecInitExpr(list_nth(cs->custom_exprs, expr_at++), &node->ss.ps);
	}
	if (st->spec->topk)
		st->scan_spec = sift_agg_spec_unpack(lsecond(cs->custom_private), estate->es_param_list_info);
}

static bool
key_list(ScopeState *st, int64 **keys, uint32 *nkeys)
{
	const ScopeSpec *sp = st->spec;
	const SiftScopeKeyArgs a = {.key = st->key,.key_type = st->key_type,.array = sp->key_array,.km = st->km,.ec = st->css.ss.ps.ps_ExprContext,
	.rel = sp->key_rel ? list_nth(st->css.custom_ps, 1 + sp->ndim_joins) : NULL,.n_group_cols = sp->nkey_rel_groups};

	if (sift_f2_scope_key_list(&a, keys, nkeys, &st->kr_vals, &st->kr_nulls))
		return true;
	st->fallback = "the relations joined to the scope key give more keys than the summary is read for";
	return false;
}

static Datum key_datum(const ScopeState *st, int64 key) { return sift_scope_key_datum(st->spec->key_type, st->km, key); }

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

static void
dim_push_row(void *arg, Datum *v, bool *n)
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
										   st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor, dim_push_row, st, &st->inexact);
	if (sp->nbin_bands > 0)
		return sift_f2_scope_bin_band_emit(sp, st->time_grain, key, month, c, st->cur_kr_vals, st->cur_kr_nulls, st->member_key_datum, dim_push_row, st, &st->inexact);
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

static void
add_row(ScopeState *st, const SiftScopeCubeAcc *c, int64 key, int32 month)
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
		sift_f2_scope_lookup_emit(st->spec, st->sc, &st->dx, &st->dim_ext, c, datum, month, st->time_grain, dim_push_row, st, &st->inexact);
	else if (st->spec->has_dim_usage)
	{
		if (st->dim_ext.use_ext)
			sift_f2_scope_dim_ext_emit(st->spec, st->sc, &st->dx, &st->dim_ext, c, datum, month, st->time_grain, dim_push_row, st, &st->inexact);
		else
			sift_f2_scope_dim_emit(st->spec, st->sc, &st->dx, c, datum, month, dim_push_row, st, &st->inexact);
	}
	else if (st->merge != NULL)
		sift_scope_merge_add(st->merge, datum, month, st->spec, st->sc != NULL ? st->sc->dset_filter_meas : -1, c);
	else
		emit_row(st, datum, month, c);
	MemoryContextSwitchTo(old);
	MemoryContextReset(st->row_cx);
}

static void
emit_bucket_cb(void *arg, const SiftScopeCubeAcc *c, int64 key, int32 bucket)
{
	add_row((ScopeState *) arg, c, key, bucket);
}

/* A tuple for each time bucket (month/year/day) the key has rows in: false when rows have NULL time */
static bool
read_months(ScopeState *st, SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key, SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w)
{
	int32	   *months = NULL;
	uint32		nm;
	uint64		in_months = 0;
	SiftScopeCubeAcc all;
	bool		exact;

	if (w->empty)
		return true;
	st->keys_read++;
	if (st->time_grain != SCOPE_GRAIN_MONTH)
	{
		typedef bool (*ReadGrainFn)(SiftF2Scope *, const ScopeSpec *, const SiftScopeL2Root *, int64, SiftScopeQueryNeeds, const SiftScopeMonthWindow *, SiftScopeEmitBucket, void *, bool *);
		extern bool sift_f2_scope_read_weeks(SiftF2Scope *sc, const ScopeSpec *sp, const SiftScopeL2Root *root, int64 key, SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w, SiftScopeEmitBucket emit, void *arg, bool *inexact);
		const ReadGrainFn fn = st->time_grain == SCOPE_GRAIN_YEAR ? sift_f2_scope_read_years : st->time_grain == SCOPE_GRAIN_QUARTER ? sift_f2_scope_read_quarters : st->time_grain == SCOPE_GRAIN_WEEK ? sift_f2_scope_read_weeks : sift_f2_scope_read_days;

		if (st->time_grain == SCOPE_GRAIN_DAY && st->merge != NULL && st->spec->month_shifted && st->spec->shift_months != 0)
			return false;
		return fn(sc, st->spec, root, key, q, w, emit_bucket_cb, st, &st->inexact);
	}
	nm = sift_f2_scope_key_months(sc, root, key, &q, w, &months, &st->inexact);
	if (st->inexact)
		return false;
	for (uint32 i = 0; i < nm; i++)
	{
		SiftScopeCubeAcc c;

		CHECK_FOR_INTERRUPTS();
		if (w->ranged && (months[i] < w->first || months[i] > w->last))
			continue;
		if (st->spec->time_type == DATEOID && st->spec->month_utc && !sift_f2_scope_date_utc_bucket_safe(SCOPE_GRAIN_MONTH, months[i]))
		{
			pfree(months);
			st->fallback = "the months of the summary are those of UTC, not of the session time zone";
			st->inexact = true;
			return false;
		}
		if (!sift_f2_scope_window_month_cube(sc, key, q, w, months[i], &c, &st->inexact))
			continue;
		in_months += c.row_count;
		add_row(st, &c, key, months[i]);
		sift_scube_free(&c);
	}
	if (months != NULL)
		pfree(months);
	if (w->ranged)
		return true;
	q.month = SIFT_SCOPE_NO_MONTH;
	if (!sift_f2_scope_key_cube(sc, key, &q, &all, &exact))
	{
		st->inexact |= !exact;
		return in_months == 0;
	}
	st->inexact |= !exact;
	in_months = all.row_count == in_months;
	sift_scube_free(&all);
	return in_months;
}

static void
read_key(ScopeState *st, SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key, const SiftScopeQueryNeeds *q, const SiftScopeMonthWindow *w)
{
	SiftScopeCubeAcc cube;

	st->keys_read++;
	if (sift_f2_scope_read_cube(sc, root, key, *q, w, &cube, &st->inexact))
	{
		add_row(st, &cube, key, 0);
		sift_scube_free(&cube);
	}
	else if (!st->spec->by_key && !st->spec->grouped_const && st->spec->nmap_groups == 0 && st->spec->ngroup_dims == 0 && st->spec->nkey_rel_groups == 0 && st->spec->nlookup_key_groups == 0 && st->spec->nbin_bands == 0)
		add_row(st, sift_scube_none(), 0, 0);
}

/* The cubes of the keys added, for a statement that names several keys or none and does not group by them: the aggregates of the join over all of them (a row of the facts counts once for each key its member is in) */
static bool
read_merged(ScopeState *st, SiftF2Scope *sc, const int64 *keys, uint32 nkeys, const SiftScopeQueryNeeds *q, const SiftScopeMonthWindow *w)
{
	SiftScopeCubeAcc all;
	bool		any = false;
	int64	   *ak = NULL;
	uint32		na = keys == NULL ? sift_f2_scope_added_keys(sc, &ak) : 0;

	st->merged_keys = 0;
	for (uint32 i = 0, j = 0; i < nkeys || j < na;)
	{
		SiftScopeL2Root scratch;
		const SiftScopeL2Root *r = keys == NULL ? (i < nkeys ? sift_scope_root_at(&sc->meta, i, &scratch) : NULL) :
			sift_scope_l2_find(&sc->meta, keys[i], &scratch);
		int64		key;
		const SiftScopeL2Root *root;
		SiftScopeCubeAcc c;

		if (keys != NULL)
		{
			key = keys[i++];
			root = r;
		}
		else if (r != NULL && (j == na || r->scope_key <= ak[j]))
		{
			key = r->scope_key;
			root = r;
			i++;
			if (j < na && ak[j] == key)
				j++;
		}
		else
		{
			key = ak[j++];
			root = NULL;
		}
		st->keys_read++;
		if (!sift_f2_scope_read_cube(sc, root, key, *q, w, &c, &st->inexact))
			continue;
		st->merged_keys += c.row_count > 0;
		if (sift_f2_scope_flat_need(q))
			sift_scube_flatten_leaves(&c);
		if (any)
		{
			sift_scube_merge(&all, &c, NULL);
			sift_scube_free(&c);
		}
		else
			all = c;
		any = true;
	}
	if (ak != NULL)
		pfree(ak);
	if (any)
	{
		add_row(st, &all, 0, 0);
		sift_scube_free(&all);
	}
	else if (!st->spec->grouped_const && st->spec->nmap_groups == 0 && st->spec->ngroup_dims == 0 && st->spec->nkey_rel_groups == 0 && st->spec->nbin_bands == 0)
		add_row(st, sift_scube_none(), 0, 0);
	return !st->inexact;
}

static void
kr_merge_emit(void *arg, Datum key, int32 month, const SiftScopeCubeAcc *cube)
{
	add_row((ScopeState *) arg, cube, key, month);
}

static bool
read_kr_groups(ScopeState *st, SiftF2Scope *sc, const int64 *keys, uint32 nkeys, const SiftScopeQueryNeeds *q, const SiftScopeMonthWindow *w)
{
	SiftScopeKrGroup *groups = NULL;
	uint32		ngroups = 0;
	bool		ok = true;

	sift_f2_scope_group_kr(st->spec, keys, nkeys, st->kr_vals, st->kr_nulls, &groups, &ngroups);
	for (uint32 g = 0; g < ngroups && ok && !st->inexact; g++)
	{
		st->cur_kr_vals = st->dim_ext.cur_kr_vals = groups[g].vals;
		st->cur_kr_nulls = st->dim_ext.cur_kr_nulls = groups[g].nulls;
		if (!st->spec->by_month)
			ok = read_merged(st, sc, groups[g].keys, groups[g].nkeys, q, w);
		else if (st->spec->has_dim_usage)
		{
			SiftScopeMonthTable mt;

			sift_smonth_init(&mt);
			st->kr_mt = &mt;
			for (uint32 i = 0; i < groups[g].nkeys && ok; i++)
			{
				const SiftScopeL2Root *root = sift_scope_l2_find(&sc->meta, groups[g].keys[i], &(SiftScopeL2Root) {0});

				ok = read_months(st, sc, root, groups[g].keys[i], *q, w);
			}
			st->kr_mt = NULL;
			if (ok && !st->inexact)
			{
				sift_smonth_sort(&mt);
				for (uint32 i = 0; i < mt.n && !st->inexact; i++)
					if (mt.e[i].cube.row_count > 0)
						add_row(st, &mt.e[i].cube, 0, mt.e[i].month_id);
			}
			sift_smonth_free(&mt);
		}
		else
		{
			SiftScopeMerge *saved_merge = st->merge;
			SiftScopeMerge *km = sift_scope_merge_begin(st->spec);

			st->merge = km;
			for (uint32 i = 0; i < groups[g].nkeys && ok; i++)
			{
				const SiftScopeL2Root *root = sift_scope_l2_find(&sc->meta, groups[g].keys[i], &(SiftScopeL2Root) {0});

				ok = read_months(st, sc, root, groups[g].keys[i], *q, w);
			}
			st->merge = saved_merge;
			if (ok && !st->inexact)
				sift_scope_merge_emit_counted(km, kr_merge_emit, st, &st->merged_keys);
		}
	}
	return ok && !st->inexact;
}

static bool
read_summary(ScopeState *st, SiftF2Scope *sc, const SiftScopeMonthWindow *w, const int64 *keys, uint32 nkeys)
{
	const SiftScopeQueryNeeds q = {
		.minmax = sift_f2_scope_has_agg_kind(st->spec, false),
		.distinct = sift_f2_scope_has_agg_kind(st->spec, true),
		.dim_bins = st->spec->has_dim_usage && sift_f2_scope_need(sc).dim_bins,
		.month = SIFT_SCOPE_NO_MONTH,
		.has_need = true,
		.need = sift_f2_scope_need(sc),
		.unfiltered_excl = st->spec->excl_col == 0 && (sc->meta.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0
	};
	const SiftScopeSpan span = sift_f2_scope_window_span(w);
	bool		ok = true;

	if (!w->empty && (!sift_agg_scope_keys_bound(st->spec) || nkeys > 0) && !sift_f2_scope_prepare_exclusions(sc, span))
	{
		st->fallback = "the exclusion overlay exceeds its row limit";
		return false;
	}
	if (st->spec->by_member)
	{
		SiftScopeCubeAcc rollup;
		bool		has_rollup = false;

		ok = nkeys == 0 ? true : sift_f2_scope_read_member(sc, st->spec, st->time_grain, w, keys[0], emit_bucket_cb, st,
														   st->spec->member_rollup ? &rollup : NULL,
														   st->spec->member_rollup ? &has_rollup : NULL,
														   &st->keys_read, &st->inexact, &st->fallback);
		if (ok && st->spec->member_rollup)
		{
			st->member_is_null = true;
			if (has_rollup)
			{
				add_row(st, &rollup, 0, 0);
				sift_scube_free(&rollup);
			}
			else if (st->spec->nperiods == 0)
				add_row(st, sift_scube_none(), 0, 0);
			st->member_is_null = false;
		}
		else if (has_rollup)
			sift_scube_free(&rollup);
		return ok && !st->inexact;
	}
	if (st->spec->nkey_rel_groups > 0 && !st->spec->by_key)
		return read_kr_groups(st, sc, keys, nkeys, &q, w);
	if (!sift_agg_scope_keys_bound(st->spec) && !st->spec->by_key)
		return read_merged(st, sc, NULL, sc->meta.hdr.nkeys, &q, w);
	if (sift_agg_scope_keys_listed(st->spec) && !st->spec->by_key)
		return read_merged(st, sc, keys, nkeys, &q, w);
	if (sift_agg_scope_keys_bound(st->spec))
	{
		if (nkeys == 0)
		{
			if (!st->spec->by_month && !st->spec->by_key && !st->spec->grouped_const && st->spec->nmap_groups == 0 && st->spec->ngroup_dims == 0 && st->spec->nkey_rel_groups == 0 && st->spec->nlookup_key_groups == 0 && st->spec->nbin_bands == 0)
				add_row(st, sift_scube_none(), 0, 0);
			return !st->inexact;
		}
		for (uint32 i = 0; i < nkeys; i++)
		{
			const int64 key = keys[i];
			const SiftScopeL2Root *root = sift_scope_l2_find(&sc->meta, key, &(SiftScopeL2Root) {0});

			if (st->kr_vals != NULL)
			{
				st->cur_kr_vals = st->dim_ext.cur_kr_vals = st->kr_vals[i];
				st->cur_kr_nulls = st->dim_ext.cur_kr_nulls = st->kr_nulls[i];
			}
			if (st->spec->by_month)
				ok = ok && read_months(st, sc, root, key, q, w);
			else
				read_key(st, sc, root, key, &q, w);
		}
		return ok && !st->inexact;
	}
	{
		int64	   *ak = NULL;
		const uint32 na = sift_f2_scope_added_keys(sc, &ak);

		for (uint32 i = 0, j = 0; i < sc->meta.hdr.nkeys || j < na;)
		{
			const SiftScopeL2Root *r = i < sc->meta.hdr.nkeys ? sift_scope_root_at(&sc->meta, i, &(SiftScopeL2Root) {0}) : NULL;
			const SiftScopeL2Root *root;
			int64		key;

			if (r != NULL && (j == na || r->scope_key <= ak[j]))
			{
				key = r->scope_key;
				root = r;
				i++;
				if (j < na && ak[j] == key)
					j++;
			}
			else
			{
				key = ak[j++];
				root = NULL;
			}
			if (st->spec->by_month)
				ok = ok && read_months(st, sc, root, key, q, w);
			else
				read_key(st, sc, root, key, &q, w);
		}
		if (ak != NULL)
			pfree(ak);
	}
	return ok && !st->inexact;
}

/* The months of the cubes are those of UTC: a statement that cuts a timestamptz into the months of another zone is the join's */
static bool
months_exact(const ScopeState *st)
{
	return !st->spec->by_month || st->spec->month_utc || sift_scope_monthmap_tz_safe(st->spec->month_zoned, zone_is_utc(session_timezone));
}

static SiftScopeSpan
union_window_spans(const SiftScopeMonthWindow *wins, int np)
{
	SiftScopeSpan u = {0};

	for (int i = 0; i < np; i++)
		u = sift_scope_span_union(u, sift_f2_scope_window_span(&wins[i]));
	return u;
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

static SiftF2Scope *
open_summary(ScopeState *st, EState *estate, SiftScopeSpan span, const int64 *keys, uint32 nkeys)
{
	const ScopeSpec *sp = st->spec;
	uint32		measures = 0;
	bool		want_dim_bins = false;

	if (sp->topk)
		span = SIFT_SPAN_ALL;
	if (sp->map_each)
		for (int i = 0; i < Max(sp->nmap_active, 1); i++)
			measures |= UINT32_C(1) << sp->map_slots[i];
	else if (sp->nbin_bands > 0 && sp->bin_band_meas >= 0) measures |= UINT32_C(1) << sp->bin_band_meas;
	for (int j = 0; j < sp->naggs; j++)
	{
		if (!(j < 32 && ((sp->map_agg_mask >> j) & 1U)) &&
			((sp->agg[j].kind != SAGG_COUNT_STAR && sp->agg[j].kind != SAGG_COUNT_DISTINCT) || sp->agg[j].fclause == SCOPE_FCLAUSE_DIST_NOTNULL))
			measures |= UINT32_C(1) << sp->agg[j].arg.attno;
		if (sp->has_dim_usage && sp->agg[j].fclause >= 1 && sp->agg[j].fclause <= 63)
			want_dim_bins = true;
	}
	return sift_f2_scope_open_plan(st->rel, sp->summary_oid, sp->summary_gen, sp->ord, estate->es_snapshot, sp->excl_col, keys, nkeys, st->km, measures, sp->dim_mask, sp->map_meas, span, sift_f2_scope_has_agg_kind(sp, true) || sp->by_member, sp->map_each, want_dim_bins);
}

static bool
open_source(ScopeState *st, EState *estate, SiftScopeSpan span, OpenSource *os)
{
	os->spec = st->spec;
	os->rel = st->rel;
	os->km = st->km;
	st->kr_vals = NULL;
	st->kr_nulls = NULL;
	if (!key_list(st, &os->keys, &os->nkeys) || (os->sc = open_summary(st, estate, span, os->keys, os->nkeys)) == NULL)
		return false;
	os->kr_vals = st->kr_vals;
	os->kr_nulls = st->kr_nulls;
	if ((st->spec->has_member_cover || st->spec->has_member_rel) &&
		!sift_f2_scope_verify_member_cover(&st->css, st->spec, st->rel, os->sc, st->km, estate->es_snapshot, 0, os->keys, os->nkeys, &st->fallback))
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
	ScopeSpec	dim_sp = *os->spec;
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
	if (dim_sp.nperiods > 1)
		dim_sp.nlo *= dim_sp.nperiods, dim_sp.nhi *= dim_sp.nperiods; /* dim_set_exprs follow all period bounds */
	memset(&st->dim_ext, 0, sizeof(st->dim_ext));
	st->dim_ext.w_cur = st->w_cur;
	if (st->spec->has_dim_usage || st->spec->nlookups > 0)
	{
		const bool	use_ext = sift_f2_scope_dim_ext_needed(&st->css, st->spec) || st->time_grain != SCOPE_GRAIN_MONTH;
		const int	rc = use_ext ? sift_f2_scope_dim_ext_prepare(&st->css, &dim_sp, sc, &st->dx, &st->dim_ext, false) :
			sift_f2_scope_dim_prepare(&st->css, &dim_sp, sc, &st->dx);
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
		sift_f2_scope_lookup_free(&st->dim_ext);
		st->sc = NULL;
		st->keys_read = saved_keys;
		return false;
	}
	if (overflow)
	{
		st->buf_cubes = true;
		st->npending = 0;
		ok = read_summary(st, sc, w, os->keys, os->nkeys);
		st->buf_cubes = false;
		if (ok)
			ok = sift_f2_scope_collect_active_fks(st->spec, st->pcubes, st->npending, &st->dim_ext) &&
				sift_f2_scope_dim_ext_prepare(&st->css, &dim_sp, sc, &st->dx, &st->dim_ext, true) == 1;
		for (int i = 0; i < st->npending; i++)
		{
			if (ok && !st->inexact)
				add_row(st, &st->pcubes[i], st->pkey[i], st->pmonth[i]);
			sift_scube_free(&st->pcubes[i]);
		}
		ok = ok && !st->inexact;
	}
	else if (st->spec->topk)
		ok = sift_f2_scope_topk_run(&st->css, st->spec, st->scan_spec, st->rel, sc, st->km, st->limit, st->offset, w, os->keys, os->nkeys,
									&st->vals, &st->nulls, &st->nrows, &st->cap_rows, &st->heap_fetches, &st->fallback);
	else
		ok = read_summary(st, sc, w, os->keys, os->nkeys);
	if (st->keys_read > os->keys_read)
		os->keys_read = st->keys_read;
	st->keys_read = saved_keys;
	st->sc = NULL;
	sift_f2_scope_lookup_free(&st->dim_ext);
	return ok;
}

static bool
read_open_sources(ScopeState *st, OpenSource *opened, int nopened, const SiftScopeMonthWindow *w)
{
	Relation	first = st->rel;
	ScopeSpec  *spec0 = st->spec;
	SiftKeyMap *km = st->km;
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
		sift_f2_scope_lookup_free(&st->dim_ext);
		st->spec = spec0;
		st->rel = first;
		st->km = km;
		st->sc = NULL;
		st->merge = NULL;
	}
	PG_END_TRY();
	if (ok && merge != NULL)
	{
		st->dset1_meas = sift_scope_merge_dset1_meas(merge);
		sift_scope_merge_emit(merge, emit_row, st);
		if (!st->inexact && st->nrows == 0 && !st->spec->by_key && !st->spec->by_member && !st->spec->by_month && !st->spec->grouped_const && st->spec->nmap_groups == 0 && st->spec->nbin_bands == 0)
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
	int			nopened = 0;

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
		const SiftScopeSpan span = union_window_spans(wins, np);
		Relation	first = st->rel;
		ScopeSpec  *spec0 = st->spec;
		SiftKeyMap *km = st->km;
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
					st->km = km == NULL ? NULL : sift_f2_scope_plan_keymap(st->rel, spec->summary_oid, spec->ord);
				}
				else
					st->rel = first, st->km = km;
				opened[idx].rel = st->rel;
				nopened = idx + 1;
				sift_errctx_push(&ctx, RelationGetRelid(st->rel));
				st->from_summary = open_source(st, estate, span, &opened[idx]);
				sift_errctx_pop(&ctx);
				if (!st->from_summary)
					break;
			}
			st->spec = spec0;
			st->rel = first;
			st->km = km;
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
			for (int i = 0; i < nopened; i++)
			{
				if (opened[i].sc != NULL)
				{
					if (st->from_summary && opened[i].sc->summary != NULL)
						pgstat_count_index_scan(opened[i].sc->summary);
					sift_f2_scope_close(opened[i].sc);
				}
				st->keys_read += opened[i].keys_read;
				if (opened[i].rel != NULL && opened[i].rel != first)
					relation_close(opened[i].rel, NoLock);
			}
			st->spec = spec0;
			st->rel = first;
			st->km = km;
			st->sc = NULL;
			st->merge = NULL;
			st->kr_vals = NULL;
			st->kr_nulls = NULL;
		}
		PG_END_TRY();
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
	const ScopeShow show = {st->rel, st->spec, st->spec->key_given ? linitial(((CustomScan *) node->ss.ps.plan)->custom_exprs) : NULL, st->started ? st->nkeys : -1, st->fallback};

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
