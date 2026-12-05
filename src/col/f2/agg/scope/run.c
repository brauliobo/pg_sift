/*
 * col/f2/agg/scope/run.c - the executor of the scope aggregate of Sift Aggregate over a summary of Format 2 (planned by agg/scope/plan.c): the cube of each key the statement reads, or of each
 * month of it, or the newest rows of its ring, as the tuples of the scan.
 * The summary, with the rows of the parts it does not count read as the snapshot sees them, answers only when the index has heard of every change the snapshot sees (sift_f2_scope_open_keys) and the cubes can say what the statement asks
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
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgrprotos.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"
#include "utils/timestamp.h"

#include "agg/agg.h"
#include "agg/scan_src.h"
#include "col/f2/agg/scan.h"
#include "col/f2/agg/scope/int.h"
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
	MemoryContext rcx;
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
	bool		inexact;		/* a minimum or maximum cannot be kept after the pair edits, or a bucket has no label: the join answers */
	SiftScopeServeMode mode;	/* how the summary served the read */
	SiftF2Scope *sc;			/* active summary during read_summary for dim_run */
	SiftScopeDimExec dx;		/* prepared dim join keys & dict codes */
	SiftScopeDimExt dim_ext;	/* extended dim filters, output dim join map, F8<->numeric */
	ScopeTimeGrain time_grain;	/* month / year / day when spec->by_month is set */
	SiftScopeExecStats xs;		/* EXPLAIN (ANALYZE): what the reads of the summary did */
} ScopeState;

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
	if (st->rel != NULL && sift_keymap_type(st->spec->key_type))
		st->km = sift_f2_scope_keymap(st->rel, st->spec->ord);
	foreach_ptr(Plan, child, cs->custom_plans)
		node->custom_ps = lappend(node->custom_ps, ExecInitNode(child, estate, eflags));
	if (st->spec->key_given)
	{
		st->key = ExecInitExpr(linitial(cs->custom_exprs), &node->ss.ps);
		st->key_type = st->spec->key_array ? get_element_type(exprType(linitial(cs->custom_exprs))) : exprType(linitial(cs->custom_exprs));
	}
	{
		int			expr_at = st->spec->key_given;

		if (st->spec->nlo > 0)
		{
			st->lo = palloc(st->spec->nlo * sizeof(ExprState *));
			st->lo_type = palloc(st->spec->nlo * sizeof(Oid));
			for (int i = 0; i < st->spec->nlo; i++)
			{
				Expr	   *e = list_nth(cs->custom_exprs, expr_at++);

				st->lo[i] = ExecInitExpr(e, &node->ss.ps);
				st->lo_type[i] = exprType((Node *) e);
			}
		}
		if (st->spec->nhi > 0)
		{
			st->hi = palloc(st->spec->nhi * sizeof(ExprState *));
			st->hi_type = palloc(st->spec->nhi * sizeof(Oid));
			for (int i = 0; i < st->spec->nhi; i++)
			{
				Expr	   *e = list_nth(cs->custom_exprs, expr_at++);

				st->hi[i] = ExecInitExpr(e, &node->ss.ps);
				st->hi_type[i] = exprType((Node *) e);
			}
		}
	}
	if (st->spec->topk && st->spec->limit == 0)
		st->limit = ExecInitExpr(llast(cs->custom_exprs), &node->ss.ps);
	if (st->spec->topk)
		st->scan_spec = sift_agg_spec_unpack(lsecond(cs->custom_private), estate->es_param_list_info);
}

static bool
key_list(ScopeState *st, int64 **keys, uint32 *nkeys)
{
	const ScopeSpec *sp = st->spec;
	const SiftScopeKeyArgs a = {.key = st->key,.key_type = st->key_type,.array = sp->key_array,.km = st->km,.ec = st->css.ss.ps.ps_ExprContext,
	.rel = sp->key_rel ? list_nth(st->css.custom_ps, 1 + sp->ndim_joins) : NULL};

	if (sift_f2_scope_key_list(&a, keys, nkeys))
		return true;
	st->fallback = "the relations joined to the scope key give more keys than the summary is read for";
	return false;
}

static Datum
key_datum(const ScopeState *st, int64 key)
{
	return sift_scope_key_datum(st->spec->key_type, st->km, key);
}

static void
push_row(void *arg, Datum *v, bool *n)
{
	ScopeState *st = arg;

	if (st->nrows == st->cap_rows)
	{
		st->cap_rows = st->cap_rows == 0 ? 64 : st->cap_rows * 2;
		st->vals = st->vals ? repalloc(st->vals, (Size) st->cap_rows * sizeof(Datum *)) : palloc((Size) st->cap_rows * sizeof(Datum *));
		st->nulls = st->nulls ? repalloc(st->nulls, (Size) st->cap_rows * sizeof(bool *)) : palloc((Size) st->cap_rows * sizeof(bool *));
	}
	st->vals[st->nrows] = v;
	st->nulls[st->nrows++] = n;
}

static SiftI128
i128_of(SiftCI128 v)
{
	return (SiftI128) {.lo = (uint64) v,.hi = (int64) (v >> 64)};
}

static Datum
sum_datum(const SiftAggCall *a, SiftCI128 sum)
{
	if (a->restype == INT8OID && (sum > PG_INT64_MAX || sum < PG_INT64_MIN))
		ereport(ERROR, (errcode(ERRCODE_NUMERIC_VALUE_OUT_OF_RANGE), errmsg("bigint out of range")));
	return a->restype == INT8OID ? Int64GetDatum((int64) sum) : sift_agg_scaled_numeric(i128_of(sum), a->arg.scale);
}

static double
bits_double(int64 bits)
{
	double		d;

	memcpy(&d, &bits, sizeof(d));
	return d;
}

static Datum
float_datum(const SiftAggCall *a, const SiftScopeLeafAgg *l, uint64 nn)
{
	if (a->restype == NUMERICOID)
	{
		if (a->kind == SAGG_SUM)
			return DirectFunctionCall1(float8_numeric, Float8GetDatum(l->sum_f));
		if (a->kind == SAGG_AVG)
			return DirectFunctionCall2(numeric_div, DirectFunctionCall1(float8_numeric, Float8GetDatum(l->sum_f)),
									   NumericGetDatum(int64_to_numeric((int64) nn)));
		return DirectFunctionCall1(float8_numeric, Float8GetDatum(bits_double(a->kind == SAGG_MIN ? l->min : l->max)));
	}
	{
		const double v = a->kind == SAGG_SUM ? l->sum_f : a->kind == SAGG_AVG ? l->sum_f / (double) nn :
			bits_double(a->kind == SAGG_MIN ? l->min : l->max);

		return a->restype == FLOAT4OID ? DirectFunctionCall1(dtof, Float8GetDatum(v)) : Float8GetDatum(v);
	}
}

static Datum
agg_datum(const SiftAggCall *a, const SiftScopeCubeAcc *c, bool *isnull)
{
	if (a->fclause <= 0 && a->kind != SAGG_COUNT_STAR && a->kind != SAGG_COUNT)
	{
		const SiftScopeLeafAgg *l = &c->leaf[a->arg.attno];
		const uint64 nn = c->row_count - l->nnull;

		if (nn > 0)
		{
			*isnull = false;
			if ((l->zflags & SIFT_SLA_FLOAT) != 0)
				return float_datum(a, l, nn);
			if (a->kind == SAGG_SUM && sift_agg_class(a->restype) != SAGG_C_F64)
				return sum_datum(a, l->sum);
		}
	}
	return sift_f2_scope_agg_datum(a, c, isnull);
}

/* count(DISTINCT key) of a tuple: the keys added into it that hold a row, or whether the one key of it does */
static int64
row_keys(const ScopeState *st, const SiftScopeCubeAcc *c)
{
	const ScopeSpec *sp = st->spec;

	return !sp->by_key && sp->group_dim < 0 && (!sift_agg_scope_keys_bound(sp) || sift_agg_scope_keys_listed(sp)) ? st->merged_keys : c->row_count > 0;
}

/* A tuple: the key, the time bucket and the aggregates of the cube, in the order of the scan tlist */
static void
emit_row(void *arg, Datum key, int32 month, const SiftScopeCubeAcc *c)
{
	ScopeState *st = arg;
	const ScopeSpec *sp = st->spec;
	/* MEM[MEM-SCOPE-11]: scope scan materialized rows (2 pallocs/row in st->rcx) */
	Datum	   *v = palloc(Max(sp->ncols, 1) * sizeof(Datum));
	bool	   *n = palloc0(Max(sp->ncols, 1) * sizeof(bool));

	for (int i = 0; i < sp->ncols; i++)
	{
		if (sp->col[i] >= 0 && sp->agg[sp->col[i]].fclause > 0 && c->row_count > 0 && !(c->leaf[sp->agg[sp->col[i]].arg.attno].zflags & SIFT_SLA_BINS))
			st->inexact = true;
		v[i] = sp->col[i] == SCOPE_COL_KEY ? key : sp->col[i] == SCOPE_COL_MONTH ? sift_f2_scope_bucket_datum(sp->month_type, st->time_grain, month) :
			sp->col[i] == SCOPE_COL_KEYS ? Int64GetDatum(row_keys(st, c)) : agg_datum(&sp->agg[sp->col[i]], c, &n[i]);
	}
	push_row(st, v, n);
}

static void
add_row(ScopeState *st, const SiftScopeCubeAcc *c, int64 key, int32 month)
{
	const Datum datum = st->emit_key ? key_datum(st, key) : (Datum) 0;

	if (st->spec->by_month && !sift_f2_scope_bucket_ok(st->spec->time_type, st->time_grain, month))
	{
		st->fallback = "a bucket of the dates from 294277-01-01 on, which date_trunc raises on";
		st->inexact = true;
		return;
	}
	if (st->spec->has_dim_usage)
	{
		if (st->dim_ext.use_ext)
			sift_f2_scope_dim_ext_emit(st->spec, st->sc, &st->dx, &st->dim_ext, c, datum, month, st->time_grain, push_row, st, &st->inexact);
		else
			sift_f2_scope_dim_emit(st->spec, st->sc, &st->dx, c, datum, month, push_row, st, &st->inexact);
	}
	else if (st->merge != NULL)
		sift_scope_merge_add(st->merge, datum, month, st->spec, c);
	else
		emit_row(st, datum, month, c);
}

static void
emit_bucket_cb(void *arg, const SiftScopeCubeAcc *c, int64 key, int32 bucket)
{
	add_row((ScopeState *) arg, c, key, bucket);
}

static bool
needs_minmax(const ScopeSpec *sp)
{
	for (int j = 0; j < sp->naggs; j++)
		if (sp->agg[j].kind == SAGG_MIN || sp->agg[j].kind == SAGG_MAX)
			return true;
	return false;
}

#define MONTH_WINDOW_MAX	600

static bool
month_whole(const SiftScopeMonthWindow *w, int32 month)
{
	const int64 start = sift_scope_month_first(month);
	const int64 end = sift_scope_month_end(month);

	return w->lo <= start && (w->hi_max || sift_scope_ends_by(end, w->hi));
}

/* The cube of the key (of the month q names) as the snapshot sees it: with the pairs edited the entity side tells what the summary lacks or counts too many */
static bool
cube_at(ScopeState *st, SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key, const SiftScopeQueryNeeds *q, SiftScopeCubeAcc *out)
{
	bool		exact;
	bool		has;

	(void) root;
	has = sift_f2_scope_key_cube(sc, key, q, out, &exact);
	st->inexact |= !exact;
	return has;
}

/* The rows of the key in the month that the window holds: the cube of the month when it holds all of it, else the rows of the part the window cuts */
static bool
window_month_cube(ScopeState *st, SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key, SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w, int32 month, SiftScopeCubeAcc *out)
{
	if (w->ranged && !month_whole(w, month))
	{
		const int64 end = sift_scope_month_end(month);

		if (w->hi_max && end == PG_INT64_MAX)
		{
			st->inexact = true;
			return false;
		}
		return sift_f2_scope_window_cube(sc, key, &q, Max(w->lo, sift_scope_month_first(month)), Min(w->hi, end), out);
	}
	q.month = month;
	return cube_at(st, sc, root, key, &q, out);
}

static bool
read_cube(ScopeState *st, SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key, SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w, SiftScopeCubeAcc *out)
{
	bool		any = false;
	int32	   *months = NULL;
	int32		first = w->first,
				last = w->last;
	uint32		count;

	CHECK_FOR_INTERRUPTS();
	if (w->empty)
		return false;
	{
		bool		served = false;
		bool		has = sift_f2_scope_range_cube(sc, key, &q, w->ranged, w->has_lo, w->hi_max, w->lo, w->hi, out, &served);

		if (served)
			return has;
	}
	if (!w->ranged)
		return cube_at(st, sc, root, key, &q, out);
	if ((!w->has_lo || w->hi_max) && sc->nchanged > 0)
	{
		SiftScopeCubeAcc all;

		if (!cube_at(st, sc, root, key, &(SiftScopeQueryNeeds) {.month = SIFT_SCOPE_NO_MONTH,.has_need = q.has_need,.need = q.need}, &all))
			return false;
		if (!all.has_time)
		{
			sift_scube_free(&all);
			return false;
		}
		if (!w->has_lo)
			first = sift_scope_month_of(all.time_min);
		if (w->hi_max)
			last = sift_scope_month_of(all.time_max);
		sift_scube_free(&all);
		if ((int64) last - first >= MONTH_WINDOW_MAX)
		{
			st->inexact = true;
			return false;
		}
	}
	count = (!w->has_lo || w->hi_max) && sc->nchanged == 0 ?
		sift_scope_months_live(&sc->meta, root != NULL ? root : &(SiftScopeL2Root) {.scope_key = key}, &sc->entity, &months) :
		(uint32) Max((int64) last - first + 1, 0);

	for (uint32 i = 0; i < count; i++)
	{
		const int32 m = months != NULL ? months[i] : first + (int32) i;
		SiftScopeCubeAcc c;

		if (m < first || m > last || !window_month_cube(st, sc, root, key, q, w, m, any ? &c : out))
			continue;
		if (sift_f2_scope_flat_need(&q))
			sift_scube_flatten_leaves(any ? &c : out);
		if (any)
		{
			sift_scube_merge(out, &c, NULL);
			sift_scube_free(&c);
		}
		any = true;
	}
	if (months != NULL)
		pfree(months);
	return any;
}

/* A tuple for each time bucket (month/year/day) the key has rows in: false when rows have NULL time */
static bool
read_months(ScopeState *st, SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key, SiftScopeQueryNeeds q, const SiftScopeMonthWindow *w)
{
	int32	   *months = NULL;
	uint32		nm;
	uint64		in_months = 0;
	SiftScopeCubeAcc all;

	if (w->empty)
		return true;
	st->keys_read++;
	if (st->time_grain == SCOPE_GRAIN_YEAR)
		return sift_f2_scope_read_years(sc, st->spec, root, key, q, w, emit_bucket_cb, st, &st->inexact);
	if (st->time_grain == SCOPE_GRAIN_DAY)
		return sift_f2_scope_read_days(sc, st->spec, root, key, q, w, emit_bucket_cb, st, &st->inexact);
	nm = sift_f2_scope_key_months(sc, root, key, &q, w, &months, &st->inexact);
	if (st->inexact)
		return false;
	for (uint32 i = 0; i < nm; i++)
	{
		SiftScopeCubeAcc c;

		CHECK_FOR_INTERRUPTS();
		if (w->ranged && (months[i] < w->first || months[i] > w->last))
			continue;
		if (!window_month_cube(st, sc, root, key, q, w, months[i], &c))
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
	if (!cube_at(st, sc, root, key, &q, &all))
		return in_months == 0;
	in_months = all.row_count == in_months;
	sift_scube_free(&all);
	return in_months;
}

static void
read_key(ScopeState *st, SiftF2Scope *sc, const SiftScopeL2Root *root, int64 key, const SiftScopeQueryNeeds *q, const SiftScopeMonthWindow *w)
{
	SiftScopeCubeAcc cube;

	st->keys_read++;
	if (read_cube(st, sc, root, key, *q, w, &cube))
	{
		add_row(st, &cube, key, 0);
		sift_scube_free(&cube);
	}
	else if (!st->spec->by_key && !st->spec->grouped_const && st->spec->group_dim < 0)
	{
		SiftScopeCubeAcc none = {0};

		add_row(st, &none, 0, 0);
	}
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
		if (!read_cube(st, sc, root, key, *q, w, &c))
			continue;
		st->merged_keys += c.row_count > 0;
		if (!st->spec->has_dim_usage)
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
	else if (!st->spec->grouped_const && st->spec->group_dim < 0)
	{
		SiftScopeCubeAcc none = {0};

		add_row(st, &none, 0, 0);
	}
	return !st->inexact;
}

static SiftScopeSpan
window_span(const SiftScopeMonthWindow *w)
{
	if (!w->ranged)
		return SIFT_SPAN_ALL;
	if (w->empty)
		return (SiftScopeSpan) {0};
	return (SiftScopeSpan) {.all = !w->has_lo && w->hi_max,.hi_open = w->hi_max,
		.lo = w->has_lo ? sift_scope_month_first(w->first) : PG_INT64_MIN,
		.hi = w->hi_max ? PG_INT64_MAX : sift_scope_month_end(w->last)};
}

static bool
read_summary(ScopeState *st, SiftF2Scope *sc, const SiftScopeMonthWindow *w, const int64 *keys, uint32 nkeys)
{
	const SiftScopeQueryNeeds q = {
		.minmax = needs_minmax(st->spec),
		.month = SIFT_SCOPE_NO_MONTH,
		.has_need = true,
		.need = sift_f2_scope_need(sc),
		.unfiltered_excl = st->spec->excl_col == 0 && (sc->meta.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0
	};
	const SiftScopeSpan span = window_span(w);
	bool		ok = true;

	if (!w->empty && (!sift_agg_scope_keys_bound(st->spec) || nkeys > 0) && !sift_f2_scope_prepare_exclusions(sc, span))
	{
		st->fallback = "the exclusion overlay exceeds its row limit";
		return false;
	}
	if (!sift_agg_scope_keys_bound(st->spec) && !st->spec->by_key)
		return read_merged(st, sc, NULL, sc->meta.hdr.nkeys, &q, w);
	if (sift_agg_scope_keys_listed(st->spec) && !st->spec->by_key)
		return read_merged(st, sc, keys, nkeys, &q, w);
	if (sift_agg_scope_keys_bound(st->spec))
	{
		if (nkeys == 0)
		{
			if (!st->spec->by_month && !st->spec->by_key && !st->spec->grouped_const && st->spec->group_dim < 0)
				add_row(st, &(SiftScopeCubeAcc) {0}, 0, 0);
			return !st->inexact;
		}
		for (uint32 i = 0; i < nkeys; i++)
		{
			const int64 key = keys[i];
			const SiftScopeL2Root *root = sift_scope_l2_find(&sc->meta, key, &(SiftScopeL2Root) {0});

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

static Datum
cell_datum(const SiftColDef *d, Oid typid, const SiftF2ScopeCell *c)
{
	switch (sift_agg_class(typid))
	{
		case SAGG_C_I32:
			return Int32GetDatum((int32) c->i);
		case SAGG_C_I64:
			return typid == NUMERICOID ? sift_agg_scaled_numeric((SiftI128) {.lo = (uint64) c->i,.hi = c->i < 0 ? -1 : 0}, d->scale) : Int64GetDatum(c->i);
		case SAGG_C_F64:
			return typid == FLOAT4OID ? Float4GetDatum((float4) c->f) : Float8GetDatum(c->f);
		case SAGG_C_BOOL:
			return BoolGetDatum(c->i != 0);
		default:
			return PointerGetDatum(cstring_to_text_with_len(c->s, c->len));
	}
}

static bool
topk_refuse(ScopeState *st, const char *why)
{
	st->fallback = why;
	return false;
}

/* The cells of the newest rows as the tuples of the scan; false when a leaf holds no value of a row the heap has (the cell of an exception) */
static bool
topk_tuples(ScopeState *st, const SiftF2ScopeCell *cells, const int64 *row_keys, int n, const int *leaves, int nleaves)
{
	const int	nk = st->scan_spec->nkeys;

	st->vals = palloc(Max(n, 1) * sizeof(Datum *));
	st->nulls = palloc(Max(n, 1) * sizeof(bool *));
	for (int k = 0; k < n; k++)
	{
		int			lf = 0;

		st->vals[k] = palloc(Max(nk, 1) * sizeof(Datum));
		st->nulls[k] = palloc(Max(nk, 1) * sizeof(bool));
		for (int j = 0; j < nk; j++)
		{
			if (st->scan_spec->key[j].attno == SCOPE_COL_KEY)
			{
				st->nulls[k][j] = false;
				st->vals[k][j] = key_datum(st, row_keys[k]);
				continue;
			}
			{
				const SiftF2ScopeCell *c = &cells[k * nleaves + lf];

				if (c->isnull && c->tag != 0)
					return topk_refuse(st, "a column of a row holds a value its leaf keeps aside");
				st->nulls[k][j] = c->isnull;
				st->vals[k][j] = c->isnull ? (Datum) 0 : cell_datum(&sift_col_rel(st->rel)->schema->cols[leaves[lf]], st->scan_spec->key[j].typid, c);
				lf++;
			}
		}
	}
	st->nrows = st->cap_rows = n;
	return true;
}

/*
 * ORDER BY ring leaf DESC [, tie leaf] LIMIT n of the facts of one or several keys:
 * k-way merge over each key's ring and the rows the summary lacks, in the order of the statement.
 */
static bool
topk_read(ScopeState *st, SiftF2Scope *sc, const int64 *keys, uint32 nkeys)
{
	ScopeSpec	sp = *st->spec;
	const int	nk = st->scan_spec->nkeys;
	int			leaves[SIFT_AGG_MAX_KEYS],
				nleaves = 0,
				n = 0;
	SiftF2ScopeCell *cells = NULL;
	int64	   *row_keys = NULL;

	if (st->spec->excl_col == 0 && (sc->meta.hdr.flags & SIFT_SMETA_NULL_FILTERED))
		return topk_refuse(st, "the summary leaves out the rows of a column the statement does not exclude");
	if (st->limit != NULL)
	{
		bool		isnull;
		const int64 limit = DatumGetInt64(ExecEvalExprSwitchContext(st->limit, st->css.ss.ps.ps_ExprContext, &isnull));

		if (isnull || limit < 1 || limit > SCOPE_TOPK_MAX)
			return topk_refuse(st, "the LIMIT is NULL or out of the range a ring keeps");
		sp.limit = (int) limit;
	}
	for (int j = 0; j < nk; j++)
		if (st->scan_spec->key[j].attno != SCOPE_COL_KEY)
			leaves[nleaves++] = sift_col_rel(st->rel)->first[st->scan_spec->key[j].attno];
	return sift_agg_scope_topn_multi(sc, &sp, keys, nkeys,
									 sp.tie_col > 0 ? sift_col_rel(st->rel)->first[sp.tie_col] : 0,
									 leaves, nleaves, &cells, &row_keys, &n, &st->fallback) &&
		topk_tuples(st, cells, row_keys, n, leaves, nleaves);
}

/* The summary for the statement's snapshot: of the keys it names the pairs may have been edited since */
static SiftF2Scope *
open_summary(ScopeState *st, EState *estate, const SiftScopeMonthWindow *w, const int64 *keys, uint32 nkeys)
{
	const ScopeSpec *sp = st->spec;
	const SiftScopeSpan span = window_span(w);
	uint32		measures = 0;

	for (int j = 0; j < sp->naggs; j++)
		if (sp->agg[j].kind != SAGG_COUNT_STAR)
			measures |= UINT32_C(1) << sp->agg[j].arg.attno;
	return sift_f2_scope_open_keys(st->rel, sp->ord, estate->es_snapshot, sp->excl_col, keys, nkeys, st->km, measures, sp->dim_mask, sp->map_meas, span);
}

static bool
read_source(ScopeState *st, EState *estate, const SiftScopeMonthWindow *w)
{
	int64	   *keys = NULL;
	uint32		nkeys = 0;
	SiftF2Scope *sc;
	bool		ok;

	if (!key_list(st, &keys, &nkeys))
		return false;
	sc = open_summary(st, estate, w, keys, nkeys);
	if (sc == NULL)
		return false;
	memset(&st->dim_ext, 0, sizeof(st->dim_ext));
	if (st->spec->has_dim_usage)
	{
		const bool	use_ext = sift_f2_scope_dim_ext_needed(&st->css, st->spec) || st->time_grain != SCOPE_GRAIN_MONTH;

		if (use_ext ? !sift_f2_scope_dim_ext_prepare(&st->css, st->spec, sc, &st->dx, &st->dim_ext) :
			!sift_f2_scope_dim_prepare(&st->css, st->spec, sc, &st->dx))
		{
			sift_f2_scope_close(sc);
			return false;
		}
	}
	st->sc = sc;
	st->mode = Max(st->mode, sift_f2_scope_mode(sc));
	st->nkeys = sift_agg_scope_keys_bound(st->spec) || st->spec->topk ? nkeys : sc->meta.hdr.nkeys;
	ok = st->spec->topk ? topk_read(st, sc, keys, nkeys) : read_summary(st, sc, w, keys, nkeys);
	st->sc = NULL;
	sift_f2_scope_close(sc);
	return ok;
}

/* each partition takes the place of the first in st while it is read; the first is back however the read ends */
static bool
read_sources(ScopeState *st, EState *estate, const SiftScopeMonthWindow *w)
{
	Relation	first = st->rel;
	ScopeSpec  *spec0 = st->spec;
	SiftKeyMap *km = st->km;
	bool		ok = true;
	SiftErrCtx	ctx;
	SiftScopeMerge *merge = list_length(st->scopes) != 1 ? sift_scope_merge_begin(st->spec) : NULL;

	st->merge = merge;
	PG_TRY();
	{
		foreach_ptr(ScopeSpec, spec, st->scopes)
		{
			st->spec = spec;
			if (foreach_current_index(spec) > 0)
			{
				st->rel = spec->is_table ? table_open(spec->relid, AccessShareLock) : index_open(spec->relid, AccessShareLock);
				st->km = km == NULL ? NULL : sift_f2_scope_keymap(st->rel, spec->ord);
			}
			sift_errctx_push(&ctx, RelationGetRelid(st->rel));
			ok = read_source(st, estate, w);
			sift_errctx_pop(&ctx);
			if (st->rel != first)
				relation_close(st->rel, NoLock);
			st->rel = first;
			if (!ok)
				break;
		}
	}
	PG_FINALLY();
	{
		if (st->rel != first)
			relation_close(st->rel, NoLock);
		st->spec = spec0;
		st->rel = first;
		st->km = km;
		st->sc = NULL;
		st->merge = NULL;
	}
	PG_END_TRY();
	if (ok && merge != NULL)
	{
		sift_scope_merge_emit(merge, emit_row, st);
		if (st->nrows == 0 && !st->spec->by_key && !st->spec->by_month && !st->spec->grouped_const)
			emit_row(st, 0, 0, &(SiftScopeCubeAcc) {0});
	}
	return ok;
}

static void
scope_run(ScopeState *st, EState *estate)
{
	MemoryContext old = MemoryContextSwitchTo(st->rcx);
	SiftScopeMonthWindow w;

	st->started = true;
	if (!months_exact(st))
		st->fallback = "the months of the summary are those of UTC, not of the session time zone";
	else if (!sift_f2_scope_month_window(st->css.ss.ps.ps_ExprContext, st->spec, st->lo, st->lo_type, st->hi, st->hi_type, &w))
		st->fallback = "the time window has a NULL or infinite bound, or spans more months than the cubes are worth";
	else
	{
		st->from_summary = read_sources(st, estate, &w);
		if (!st->from_summary && st->fallback == NULL)
			st->fallback = st->inexact ? "a minimum or a maximum of the cubes cannot be kept after the pair edits" : "the summary is not exact for the snapshot";
	}
	MemoryContextSwitchTo(old);
}

static TupleTableSlot *
scope_next(ScanState *ss)
{
	ScopeState *st = (ScopeState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;

	ExecClearTuple(slot);
	if (st->at >= st->nrows)
		return NULL;
	memcpy(slot->tts_values, st->vals[st->at], st->spec->ncols * sizeof(Datum));
	memcpy(slot->tts_isnull, st->nulls[st->at], st->spec->ncols * sizeof(bool));
	st->at++;
	return ExecStoreVirtualTuple(slot);
}

static bool
scope_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

/* The rows of the join are the node's own: the slot the child leaves its rows in is not the kind of slot the parents of this node were compiled against */
static TupleTableSlot *
join_next(ScanState *ss)
{
	TupleTableSlot *row = ExecProcNode((PlanState *) linitial(((CustomScanState *) ss)->custom_ps));

	return TupIsNull(row) ? NULL : ExecCopySlot(ss->ss_ScanTupleSlot, row);
}

static void
scope_read(void *arg)
{
	ScopeState *st = arg;

	scope_run(st, st->css.ss.ps.state);
}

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
	MemoryContextReset(st->rcx);
	if (st->km != NULL)
		sift_keymap_forget(st->km);
	st->vals = NULL;
	st->nulls = NULL;
	st->nrows = st->cap_rows = st->at = 0;
	st->started = st->from_summary = st->inexact = false;
	st->keys_read = st->merged_keys = 0;
	st->nkeys = -1;
	st->fallback = NULL;
	st->mode = 0;
}

static void
scope_end(CustomScanState *node)
{
	ScopeState *st = (ScopeState *) node;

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
	sift_agg_rescan_propagate(node);
}

static void
scope_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	ScopeState *st = (ScopeState *) node;
	const ScopeShow show = {st->rel, st->spec, st->spec->key_given ? linitial(((CustomScan *) node->ss.ps.plan)->custom_exprs) : NULL, st->started ? st->nkeys : -1, st->fallback};

	ExplainPropertyText(st->spec->is_table ? "Table" : "Index", get_rel_name(st->spec->relid), es);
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
	if (es->analyze && st->started && sift_explain_wanted(es))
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

static Node *
scope_create_state(CustomScan *cscan)
{
	ScopeState *st = (ScopeState *) newNode(sizeof(ScopeState), T_CustomScanState);

	st->css.methods = &scope_exec_methods;
	return (Node *) st;
}

const CustomScanMethods sift_agg_scope_plan_methods = {"Sift Scope Summary", scope_create_state};
