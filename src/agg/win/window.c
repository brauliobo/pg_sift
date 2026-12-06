/*
 * agg/win/window.c - the path and the node of Sift Window. The plan's private list holds what the node needs to describe itself: sift_agg_window_spec turns it into the spec of the
 * engine (agg/window.h) and the columns of the input; the planner calls it to know that the engine runs the query, the node to run it.
 */
#include "postgres.h"

#include <stdalign.h>

#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/selfuncs.h"
#include "utils/typcache.h"

#include "agg/plan_id.h"
#include "agg/budget.h"
#include "agg/cscan.h"
#include "agg/datum.h"
#include "agg/ht/generic.h"
#include "agg/ht/ht.h"
#include "agg/refuse.h"

#include "agg/safety.h"
#include "agg/par/winrun.h"
#include "agg/source_quals.h"
#include "agg/source_rel.h"
#include "agg/cost/card.h"
#include "agg/win/window.h"
#include "agg/win/carry.h"
#include "agg/win/frame.h"
#include "agg/win/func.h"
#include "agg/win/par.h"
#include "agg/win/partsort.h"
#include "agg/win/x_glue.h"
#include "agg/settings.h"
#include "core/compat.h"
#include "core/limits.h"

enum
{
	PRIV_INTS = 0,				/* the oid of the source, rti, mode, run condition function (-1: none), range frame, how the partitions are made (WIN_EXACT, WIN_PARTSORT, WIN_REGROUP), the source is a sift_table, frame bits, then per order key desc | nulls_first << 1 */
	PRIV_TLIST = 1,				/* the scan tlist: sift_agg_plan_scan reads it from here */
	PRIV_PART = 2,
	PRIV_ORD = 3,
	PRIV_FUNCS = 4,
	PRIV_BOUND = 5,				/* the bounds of the run conditions: pairs of (a Const int8 or an external Param, a Const 1 when the condition is strict), or NIL */
	PRIV_FRAME = 6,				/* when custom frame: 2 Const INT8OID (start_off, end_off); else NIL */
	PRIV_QUALS = 7
};

/* How the rows of a partition reach the engine: the parts are sorted by the keys and the order, by the keys only (each partition is sorted), or by neither (the partitions are put together, then sorted) */
typedef enum WinPartMode
{
	WIN_EXACT,
	WIN_PARTSORT,
	WIN_REGROUP
} WinPartMode;

static bool
is_key_type(const SiftAggInCol *c)
{
	return c->type == SVEC_I32 || c->type == SVEC_I64;
}

static int
key_slot(SiftAggInput *in, const Var *v, bool partsort)
{
	if (partsort)
	{
		const int	text = sift_agg_input_add_text(in, v);

		return text >= 0 ? text : sift_agg_input_add_value(in, v);
	}
	return sift_agg_input_add_var(in, v);
}

static bool
add_keys(SiftAggInput *in, const List *vars, int *slots, uint8 *n, Oid *collids, bool partsort, bool regroup_part, int max_keys)
{
	*n = 0;
	if (list_length(vars) > max_keys)
		return false;
	foreach_ptr(Var, v, (List *) vars)
	{
		const int	slot = key_slot(in, v, partsort);

		if (slot < 0 || !(partsort ? sift_win_ps_type_ok(in->col[slot].type) : is_key_type(&in->col[slot])))
			return false;
		if (regroup_part && in->col[slot].type == SVEC_DATUM && !sift_genkey_supported(getBaseType(v->vartype)))
			return false;
		if (collids != NULL)
			collids[*n] = v->varcollid;
		slots[(*n)++] = slot;
	}
	return true;
}

/* The bound of one run condition in this execution: rn <= K, or rn < K + 1 */
static int64
cond_value(const Node *n, bool strict, ParamListInfo params)
{
	int64		k = 1;

	if (IsA(n, Const))
		k = ((const Const *) n)->consttype == INT4OID ? DatumGetInt32(((const Const *) n)->constvalue) : DatumGetInt64(((const Const *) n)->constvalue);
	else if (params != NULL)
	{
		const int	id = ((const Param *) n)->paramid;
		ParamExternData work;
		const ParamExternData *prm = params->paramFetch != NULL ? params->paramFetch(params, id, false, &work) : &params->params[id - 1];

		k = prm->isnull ? 0 : prm->ptype == INT4OID ? DatumGetInt32(prm->value) : DatumGetInt64(prm->value);
	}
	return Max(k, 0) - strict;
}

/* The bound of the run conditions of this execution, all of which a row passes: the least of theirs */
static int64
bound_value(const List *bound, ParamListInfo params)
{
	int64		k = PG_INT64_MAX;

	for (int i = 0; i < list_length(bound); i += 2)
		k = Min(k, cond_value(list_nth(bound, i), DatumGetInt64(((const Const *) list_nth(bound, i + 1))->constvalue) != 0, params));
	return k;
}

/* ORDER BY keys of a window that sorts its partitions: the flags of key j in the private ints */
static void
ps_order(const List *ints, SiftAggWindowSpec *out)
{
	if (!out->partsort)
		return;
	for (int j = 0; j < out->win.n_ord; j++)
		out->ps.ord[j] = (SiftWinPsKey) {.slot = out->ord_slot[j],.desc = list_nth_int(ints, 8 + j) & 1,.nulls_first = (list_nth_int(ints, 8 + j) >> 1) & 1};
}

static bool
sift_agg_window_spec(const List *priv, SiftAggInput *in, ParamListInfo params, SiftAggWindowSpec *out)
{
	const List *ints = list_nth(priv, PRIV_INTS);
	const List *funcs = list_nth(priv, PRIV_FUNCS);
	const List *bound = list_nth(priv, PRIV_BOUND);
	const List *flist = list_nth(priv, PRIV_FRAME);
	const int	topk_func = list_nth_int(ints, 3);
	const int	mode = list_nth_int(ints, 5);
	const int	fbits = list_nth_int(ints, 7);
	const bool	ps = mode != WIN_EXACT;
	const bool	rg = mode == WIN_REGROUP;
	int			f = 0;

	*out = (SiftAggWindowSpec) {.indexoid = (Oid) list_nth_int(ints, 0),.rti = (Index) list_nth_int(ints, 1),.partsort = ps,.regroup = rg};
	out->win.mode = (SiftWinMode) list_nth_int(ints, 2);
	out->win.limit = SIFT_WIN_NO_LIMIT;
	out->win.has_frame = (fbits & 1) != 0;
	if (out->win.has_frame)
		out->win.frame = (SiftWinFrame) {.mode = (fbits >> 1) & 3,.start_kind = (fbits >> 3) & 7,.end_kind = (fbits >> 6) & 7,
			.exclude = (fbits >> 9) & 3,.start_off = DatumGetInt64(((const Const *) linitial(flist))->constvalue),
			.end_off = DatumGetInt64(((const Const *) lsecond(flist))->constvalue)};
	if (sift_agg_winx_wanted(funcs, out->win.has_frame))
	{
		const int	max_keys = (int) sift_limit(winx_keys, SIFT_WINX_MAX_KEYS);

		out->winx = palloc0(sizeof(SiftAggWinx));
		out->win.n_funcs = (uint16) list_length(funcs);
		if (!(out->win.mode == SWIN_MODE_WINDOW && topk_func < 0 &&
			  add_keys(in, list_nth(priv, PRIV_PART), out->part_slot, &out->win.n_part, out->part_collid, ps, rg, max_keys) &&
			  add_keys(in, list_nth(priv, PRIV_ORD), out->ord_slot, &out->win.n_ord, out->ord_collid, ps, false, max_keys) &&
			  sift_agg_winx_spec(funcs, list_nth_int(ints, 4) != 0, in, out->winx)))
			return false;
		out->winx->spec.n_part = out->win.n_part;
		out->winx->spec.n_ord = out->win.n_ord;
		ps_order(ints, out);
		return true;
	}
	{
		const int	max_keys = (int) sift_limit(win_keys, SIFT_WIN_MAX_KEYS);

		if (list_length(funcs) > sift_limit(win_funcs, SIFT_WIN_MAX_FUNCS) ||
			!add_keys(in, list_nth(priv, PRIV_PART), out->part_slot, &out->win.n_part, out->part_collid, ps, rg, max_keys) ||
			!add_keys(in, list_nth(priv, PRIV_ORD), out->ord_slot, &out->win.n_ord, out->ord_collid, ps, false, max_keys))
			return false;
	}
	ps_order(ints, out);
	foreach_node(WindowFunc, wf, funcs)
	{
		if (!sift_agg_win_func_spec(in, wf, list_nth_int(ints, 4) != 0, out, f++))
			return false;
	}
	out->win.n_funcs = (uint16) f;
	if (topk_func >= 0)
	{
		const SiftWinFuncKind k = out->win.funcs[topk_func].kind;

		if (bound == NIL || sift_win_needs_frame_buf(&out->win) ||
			(k != SWIN_ROW_NUMBER && k != SWIN_RANK && k != SWIN_DENSE_RANK))
			return false;
		out->win.topk = (SiftWinTopK) {.active = true,.func = (uint16) topk_func,.k = (uint64) Max(bound_value(bound, params), 1)};
		out->empty = bound_value(bound, params) < 1;
	}
	return true;
}

/* ---- the planner ---- */

typedef struct WinPlan
{
	PlannerInfo *root;
	RelOptInfo *rel;
	RelOptInfo *out;
	const SiftAggRelSource *src;
	List	   *part;
	List	   *ord;
	List	   *funcs;
	List	   *scan_tlist;
	List	   *quals;
	List	   *bound;
	int			mode;
	int			topk_func;
	int			range;
	bool		has_frame;
	SiftWinFrame frame;
	WinPartMode part_mode;
	List	   *ord_flags;		/* with partsort: of each order key, desc | nulls_first << 1 */
} WinPlan;

/* the Var of a sort or group clause, NULL for another expression */
static Var *
clause_var(PlannerInfo *root, const SortGroupClause *sgc, Index relid)
{
	Node	   *e = (Node *) get_sortgroupclause_expr((SortGroupClause *) sgc, root->parse->targetList);

	return IsA(e, Var) && ((Var *) e)->varno == relid && ((Var *) e)->varlevelsup == 0 ? (Var *) e : NULL;
}

/* the sort of the parts: ascending, NULLs last (reverse: descending, NULLs first) */
static bool
sort_is(const SortGroupClause *sgc, bool reverse)
{
	bool		desc;

	return OidIsValid(get_equality_op_for_ordering_op(sgc->sortop, &desc)) && desc == reverse && sgc->nulls_first == reverse;
}

static bool
vars_of(WinPlan *p, const List *clauses, bool reverse, List **out)
{
	foreach_node(SortGroupClause, sgc, (List *) clauses)
	{
		Var		   *v = clause_var(p->root, sgc, p->rel->relid);

		if (v == NULL || !sort_is(sgc, reverse) || !sift_agg_col_order_ok(v->vartype, v->varcollid, true))
			return false;
		*out = lappend(*out, v);
	}
	return true;
}

/* the order the window leaves its rows in: the parts stream the partitions ascending, NULLs last, and a regrouped window in none */
static List *
streamed_pathkeys(PlannerInfo *root, const WindowClause *wc, WinPartMode mode)
{
	if (mode == WIN_REGROUP)
		return NIL;
	foreach_node(SortGroupClause, sgc, wc->partitionClause)
		if (!sort_is(sgc, false))
			return NIL;
	return root->window_pathkeys;
}

/* the keys the parts are cut and ordered by without a sort of the partition: of the types the sorted index holds as the order of the sort */
static bool
int_vars(const List *vars)
{
	SiftAggInCol c;

	foreach_ptr(Var, v, (List *) vars)
		if (!sift_agg_vec_type(v->vartype, v->vartypmod, &c) || !is_key_type(&c))
			return false;
	return true;
}

static bool
frame_off_const(const Node *n, int64 *out)
{
	const Const *c = (const Const *) n;
	int64		v;

	if (!IsA(n, Const) || c->constisnull)
		return false;
	if (c->consttype == INT8OID)
		v = DatumGetInt64(c->constvalue);
	else if (c->consttype == INT4OID)
		v = DatumGetInt32(c->constvalue);
	else
		return false;
	if (v < 0)
		return false;
	*out = v;
	return true;
}

static bool
frame_bound(int o, int unb_p, int cur, int unb_f, int off_p, int off_f, const Node *off_n,
			SiftWinBoundKind *kind, int64 *off)
{
	if (o & unb_p)
		*kind = SWIN_BND_UNBOUNDED_PRECEDING;
	else if (o & cur)
		*kind = SWIN_BND_CURRENT_ROW;
	else if (o & unb_f)
		*kind = SWIN_BND_UNBOUNDED_FOLLOWING;
	else if (o & (off_p | off_f))
	{
		*kind = (o & off_p) ? SWIN_BND_OFFSET_PRECEDING : SWIN_BND_OFFSET_FOLLOWING;
		return frame_off_const(off_n, off);
	}
	else
		return false;
	return true;
}

static bool
frame_ok(const WindowClause *wc, int *range, bool *has_frame, SiftWinFrame *fr)
{
	const int	o = wc->frameOptions;
	const int	excl = FRAMEOPTION_EXCLUDE_CURRENT_ROW | FRAMEOPTION_EXCLUDE_GROUP | FRAMEOPTION_EXCLUDE_TIES;
	const int	offs = FRAMEOPTION_START_OFFSET_PRECEDING | FRAMEOPTION_START_OFFSET_FOLLOWING |
					   FRAMEOPTION_END_OFFSET_PRECEDING | FRAMEOPTION_END_OFFSET_FOLLOWING;

	*fr = (SiftWinFrame) {0};
	*range = (o & FRAMEOPTION_RANGE) != 0;
	if ((o & (FRAMEOPTION_RANGE | FRAMEOPTION_ROWS)) != 0 && (o & FRAMEOPTION_START_UNBOUNDED_PRECEDING) &&
		(o & FRAMEOPTION_END_CURRENT_ROW) && !(o & excl) && wc->startOffset == NULL && wc->endOffset == NULL)
	{
		*has_frame = false;
		return true;
	}
	if (!(o & (FRAMEOPTION_RANGE | FRAMEOPTION_ROWS | FRAMEOPTION_GROUPS)) ||
		(*range && ((o & offs) || wc->startOffset != NULL || wc->endOffset != NULL)))
		return false;
	*has_frame = true;
	fr->mode = (o & FRAMEOPTION_ROWS) ? SWIN_FRAME_ROWS : (o & FRAMEOPTION_GROUPS) ? SWIN_FRAME_GROUPS : SWIN_FRAME_RANGE;
	fr->exclude = (o & FRAMEOPTION_EXCLUDE_CURRENT_ROW) ? SWIN_EXCL_CURRENT_ROW :
				  (o & FRAMEOPTION_EXCLUDE_GROUP) ? SWIN_EXCL_GROUP :
				  (o & FRAMEOPTION_EXCLUDE_TIES) ? SWIN_EXCL_TIES : SWIN_EXCL_NONE;
	return frame_bound(o, FRAMEOPTION_START_UNBOUNDED_PRECEDING, FRAMEOPTION_START_CURRENT_ROW, FRAMEOPTION_START_UNBOUNDED_FOLLOWING,
					   FRAMEOPTION_START_OFFSET_PRECEDING, FRAMEOPTION_START_OFFSET_FOLLOWING, wc->startOffset, &fr->start_kind, &fr->start_off) &&
		   frame_bound(o, FRAMEOPTION_END_UNBOUNDED_PRECEDING, FRAMEOPTION_END_CURRENT_ROW, FRAMEOPTION_END_UNBOUNDED_FOLLOWING,
					   FRAMEOPTION_END_OFFSET_PRECEDING, FRAMEOPTION_END_OFFSET_FOLLOWING, wc->endOffset, &fr->end_kind, &fr->end_off);
}

/* A count in a run condition: an int4 or int8 constant, or an external parameter of those types (its value is that of the execution) */
static bool
count_node(const Node *n, int64 *plan_value)
{
	const Const *c = (const Const *) n;
	const Param *p = (const Param *) n;

	*plan_value = 1;
	if (IsA(n, Param))
		return p->paramkind == PARAM_EXTERN && (p->paramtype == INT4OID || p->paramtype == INT8OID);
	if (!IsA(n, Const) || c->constisnull || (c->consttype != INT4OID && c->consttype != INT8OID))
		return false;
	return (*plan_value = c->consttype == INT4OID ? DatumGetInt32(c->constvalue) : DatumGetInt64(c->constvalue), true);
}

/* WHERE rn <= K as PostgreSQL left it in the run conditions of the function (the outer clause is gone): the engine stops at the least K, so they are the only conditions the node can
 * honour; false for any other, or for those of a second function */
static bool
run_condition(WinPlan *p)
{
	int			i = 0;

	p->topk_func = -1;
	p->bound = NIL;
	foreach_node(WindowFunc, wf, p->funcs)
	{
		foreach_node(WindowFuncRunCondition, rc, wf->runCondition)
		{
			const char *name = get_opname(rc->opno);
			const bool	upper = name != NULL && strcmp(name, rc->wfunc_left ? "<=" : ">=") == 0;
			const bool	strict = name != NULL && strcmp(name, rc->wfunc_left ? "<" : ">") == 0;
			int64		k;

			if ((p->topk_func >= 0 && p->topk_func != i) || !(upper || strict) || !count_node((Node *) rc->arg, &k) || (IsA(rc->arg, Const) && k < 1 + strict))
				return false;
			p->topk_func = i;
			p->bound = lappend(lappend(p->bound, copyObject(rc->arg)), makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(strict), false, true));
		}
		i++;
	}
	return true;
}

static Plan *sift_agg_window_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

static List *
private_of(const WinPlan *p)
{
	List	   *ints = list_make5_int((int) p->src->reloid, (int) p->rel->relid, p->mode, p->topk_func, p->range);
	const int	fbits = (p->has_frame ? 1 : 0) | ((int) p->frame.mode << 1) | ((int) p->frame.start_kind << 3) |
						((int) p->frame.end_kind << 6) | ((int) p->frame.exclude << 9);
	List	   *flist = p->has_frame ? list_make2(makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(p->frame.start_off), false, true),
												  makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(p->frame.end_off), false, true))
									 : NIL;

	ints = lappend_int(lappend_int(lappend_int(ints, p->part_mode), p->src->is_table), fbits);
	ints = list_concat(ints, list_copy(p->ord_flags));
	return lappend(lappend(lappend(list_make5(ints, p->scan_tlist, p->part, p->ord, p->funcs), p->bound), flist), p->quals);
}

const CustomPathMethods sift_agg_window_path_methods = {"Sift Window", sift_agg_window_plan_path, NULL};

/* the engine runs the plan and the parts are sorted by the keys: the path is added */
/* the Vars of the scan tlist: the columns the node gives back */
static List *
vars_of_tlist(const List *tlist)
{
	List	   *vars = NIL;

	foreach_node(TargetEntry, te, (List *) tlist)
		if (IsA(te->expr, Var))
			vars = lappend(vars, te->expr);
	return vars;
}

/* the first rows of each partition the engine reads, when the plan knows them: the K of a ROW_NUMBER <= K constant; 0 for all */
static uint64
planned_keep(const WinPlan *p, const SiftAggWindowSpec *spec)
{
	for (int i = 0; i < list_length(p->bound); i += 2)
		if (!IsA(list_nth(p->bound, i), Const))
			return 0;
	return sift_agg_window_keep(spec);
}

static bool
window_finish(WinPlan *p, List *pathkeys, double rows)
{
	SiftAggInput in = p->src->input;
	SiftAggWindowSpec spec;
	SiftAggSplitQuals probe;
	SiftAggVexpr filters[SIFT_WINX_MAX_FUNCS];
	int			atts[2 * SIFT_WIN_MAX_KEYS];
	int			n = 0;
	List	   *priv;
	Cost		open,
				total;
	bool		whole;

	foreach_node(RestrictInfo, ri, p->rel->baserestrictinfo)
	{
		if (ri->pseudoconstant)
			return false;
		p->quals = lappend(p->quals, ri->clause);
	}
	priv = private_of(p);
	if (!sift_agg_window_spec(priv, &in, NULL, &spec) || (spec.win.n_ord == 0 && (spec.win.n_part == 0 || !(spec.winx != NULL ? sift_agg_winx_order_free(&spec.winx->spec) : sift_agg_win_order_free(&spec.win)))) || !sift_agg_split_quals(CurrentMemoryContext, p->root, p->quals, p->rel->relid, NULL, &in, &probe) ||
		(spec.winx != NULL && !sift_agg_winx_filters(CurrentMemoryContext, p->funcs, p->rel->relid, NULL, &in, filters)))
		return false;
	whole = p->part_mode == WIN_PARTSORT && spec.win.n_part == 0;
	for (int c = 0; p->part_mode == WIN_PARTSORT && c < in.ncols; c++)
		if (!sift_win_ps_type_ok(in.col[c].type))
			return false;
	for (int i = 0; i < spec.win.n_part; i++)
		atts[n++] = in.col[spec.part_slot[i]].attno;
	for (int i = 0; p->part_mode == WIN_EXACT && i < spec.win.n_ord; i++)
		atts[n++] = in.col[spec.ord_slot[i]].attno;
	if (p->part_mode == WIN_REGROUP ? !sift_win_regroup_fits(&in, vars_of_tlist(p->scan_tlist), spec.win.n_part, p->rel->rows, estimate_num_groups(p->root, p->part, p->rel->rows, NULL, NULL), planned_keep(p, &spec), (uint64) work_mem * 1024 / 2) :
		(n > 0 && !sift_agg_rel_sorted_by(p->src->reloid, p->src->is_table, atts, n)))
		return false;
	if (whole && !sift_agg_window_whole_fits(&spec, &in, p->rel->rows))
		return false;
	sift_agg_source_scan_price(p->root, p->rel, p->src, 0, &open, &total);
	total += cpu_tuple_cost * rows + cpu_operator_cost * p->rel->rows * (spec.win.n_funcs + list_length(p->quals));
	if (p->part_mode != WIN_EXACT)
		total += cpu_operator_cost * p->rel->rows * 2.0 * (1 + spec.win.n_ord);
	if (p->part_mode == WIN_REGROUP)
		total += cpu_operator_cost * p->rel->rows * 4.0;
	if (whole)
		total += sift_agg_window_whole_cost(&spec, p->rel->rows);
	sift_agg_add_path(p->out, &sift_agg_window_path_methods, sift_agg_forced(open), sift_agg_forced(total), rows, pathkeys, priv, NIL);
	return true;
}

static bool
common_shape(PlannerInfo *root)
{
	const Query *q = root->parse;

	return sift_enable_agg && q->commandType == CMD_SELECT && !q->hasAggs && q->groupClause == NIL && q->groupingSets == NIL && !q->hasTargetSRFs &&
		q->setOperations == NULL && q->rowMarks == NIL;
}

/* the scan tlist of a window: the Vars the node outputs (plain columns of the table) and the functions of the one window; false for anything else */
static bool
collect_funcs(WinPlan *p, const WindowClause *wc)
{
	p->scan_tlist = sift_agg_scan_tlist(p->out->reltarget->exprs, p->rel->relid, T_WindowFunc);
	foreach_node(TargetEntry, te, p->scan_tlist)
	{
		if (IsA(te->expr, WindowFunc))
		{
			if (((WindowFunc *) te->expr)->winref != wc->winref)
				return false;
			p->funcs = lappend(p->funcs, te->expr);
		}
		else if (((Var *) te->expr)->varattno <= 0)
			return false;
	}
	return p->funcs != NIL;
}

/* The Vars of a PARTITION BY or an ORDER BY clause of any direction; with exact_coll only byte-order text collations are accepted, otherwise any deterministic collation is. */
static bool
vars_any(WinPlan *p, const List *clauses, List **vars, List **flags, bool exact_coll)
{
	foreach_node(SortGroupClause, sgc, (List *) clauses)
	{
		Var		   *v = clause_var(p->root, sgc, p->rel->relid);
		bool		desc;

		if (v == NULL || !OidIsValid(get_equality_op_for_ordering_op(sgc->sortop, &desc)))
			return false;
		if (exact_coll)
		{
			if (!sift_agg_col_order_ok(v->vartype, v->varcollid, true))
				return false;
		}
		else if (sift_agg_class(v->vartype) == SAGG_C_TEXT && OidIsValid(v->varcollid) && !sift_collation_deterministic(v->varcollid))
			return false;
		if (flags != NULL)
		{
			TypeCacheEntry *te = lookup_type_cache(getBaseType(v->vartype),
												   TYPECACHE_CMP_PROC | TYPECACHE_EQ_OPR | TYPECACHE_LT_OPR | TYPECACHE_GT_OPR);

			if (!OidIsValid(te->cmp_proc) || !OidIsValid(te->eq_opr) || !OidIsValid(te->lt_opr) || !OidIsValid(te->gt_opr) ||
				sgc->sortop != (desc ? te->gt_opr : te->lt_opr))
				return false;
			*flags = lappend_int(*flags, desc | (sgc->nulls_first << 1));
		}
		*vars = lappend(*vars, v);
	}
	return true;
}

/*
 * The window over the index with the partitions made as mode says: from the parts that are sorted by the keys and the order (integer keys, no sort), by the keys (each partition is sorted;
 * with no PARTITION BY the whole input is the one partition, agg/win/whole.c), or by
 * neither (the rows of a partition are put together first, and the rows leave in no order: a path with no pathkeys, so that PostgreSQL sorts them when the statement wants them sorted).
 */
static bool
window_try(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, const SiftAggRelSource *src, const WindowClause *wc, WinPartMode mode)
{
	WinPlan		p = {.root = root,.rel = input_rel,.out = output_rel,.src = src,.mode = SWIN_MODE_WINDOW,.part_mode = mode};

	if (!frame_ok(wc, &p.range, &p.has_frame, &p.frame) ||
		(mode == WIN_EXACT ? !(vars_of(&p, wc->partitionClause, false, &p.part) && vars_of(&p, wc->orderClause, false, &p.ord) && int_vars(p.part) && int_vars(p.ord)) :
		 ((wc->partitionClause == NIL && mode == WIN_REGROUP) || !vars_any(&p, wc->partitionClause, &p.part, NULL, mode == WIN_PARTSORT) || !vars_any(&p, wc->orderClause, &p.ord, &p.ord_flags, false))))
		return false;
	return collect_funcs(&p, wc) && run_condition(&p) && window_finish(&p, streamed_pathkeys(root, wc, mode), input_rel->rows);
}

/* a window function of the statement is cut by a condition on it (WHERE rn <= N): the first rows of each group are asked */
static bool
cut_asked(const RelOptInfo *output_rel)
{
	bool		cut = false;

	foreach_ptr(Node, e, output_rel->reltarget->exprs)
		cut |= IsA(e, WindowFunc) && ((const WindowFunc *) e)->runCondition != NIL;
	return cut;
}

static void
window_path(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel)
{
	const Query *q = root->parse;
	const WindowClause *wc;
	SiftAggRelSource *src;
	int			nsrc;

	if (!q->hasWindowFuncs || q->distinctClause != NIL)
		return;
	if (list_length(q->windowClause) != 1)
	{
		if (cut_asked(output_rel))
			sift_agg_arm_refused_by("window", AGG_REFUSE_WINDOW_FIRST, "the sub-select has another window function");
		return;
	}
	wc = linitial(q->windowClause);
	src = sift_agg_rel_sources_alloc(root, input_rel, &nsrc);
	for (int i = 0; i < nsrc; i++)
	{
		if (!sift_agg_source_usable(&src[i]))
			continue;
		for (WinPartMode mode = WIN_EXACT; mode <= WIN_REGROUP; mode++)
			if (window_try(root, input_rel, output_rel, &src[i], wc, mode))
				break;
	}
}

/*
 * DISTINCT ON over parts sorted by the keys and the order (the first or, for the reverse order, the last row of each partition), sorted by the keys only (each partition is sorted by the
 * order of the statement), or not sorted (the rows of each partition are put together first, and leave in no order)
 */
static bool
distinct_try(WinPlan *p, const List *keys, const List *rest, WinPartMode mode)
{
	const bool	sorted = mode != WIN_REGROUP;

	*p = (WinPlan) {.root = p->root,.rel = p->rel,.out = p->out,.src = p->src,.mode = SWIN_MODE_DISTINCT_FIRST,.topk_func = -1,.part_mode = mode};
	if (mode == WIN_EXACT)
	{
		if (!vars_of(p, keys, false, &p->part))
			return false;
		if (!vars_of(p, rest, false, &p->ord))
		{
			p->ord = NIL;
			p->mode = SWIN_MODE_DISTINCT_LAST;
			if (!vars_of(p, rest, true, &p->ord))
				return false;
		}
	}
	else if (!(sorted ? vars_of(p, keys, false, &p->part) : vars_any(p, keys, &p->part, NULL, false)) || !vars_any(p, rest, &p->ord, &p->ord_flags, false))
		return false;
	p->scan_tlist = sift_agg_scan_tlist(p->out->reltarget->exprs, p->rel->relid, T_Invalid);
	foreach_node(TargetEntry, te, p->scan_tlist)
		if (((Var *) te->expr)->varattno <= 0)
			return false;
	return window_finish(p, sorted ? (p->root->sort_pathkeys != NIL ? p->root->sort_pathkeys : p->root->distinct_pathkeys) : NIL,
						 estimate_num_groups(p->root, p->part, p->rel->rows, NULL, NULL));
}

static void
distinct_path(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel)
{
	const Query *q = root->parse;
	const int	nd = list_length(q->distinctClause);
	const List *keys = q->sortClause == NIL ? q->distinctClause : list_copy_head(q->sortClause, nd);
	const List *rest = list_copy_tail(q->sortClause, nd);
	SiftAggRelSource *src;
	int			nsrc;

	if (!q->hasDistinctOn || q->hasWindowFuncs || (q->sortClause != NIL && list_length(q->sortClause) < nd))
		return;
	src = sift_agg_rel_sources_alloc(root, input_rel, &nsrc);
	for (int i = 0; i < nsrc; i++)
	{
		WinPlan		p = {.root = root,.rel = input_rel,.out = output_rel,.src = &src[i]};

		if (!sift_agg_source_usable(&src[i]))
			continue;
		for (WinPartMode mode = WIN_EXACT; mode <= WIN_REGROUP; mode++)
			if (distinct_try(&p, keys, rest, mode))
				break;
	}
}

void
sift_agg_window_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	if ((stage != UPPERREL_WINDOW && stage != UPPERREL_DISTINCT) || !common_shape(root) || !sift_agg_base_rel_ok(root, input_rel))
		return;
	sift_agg_stage_target(root, stage, output_rel);
	if (stage == UPPERREL_WINDOW)
		window_path(root, input_rel, output_rel);
	else
		distinct_path(root, input_rel, output_rel);
}

static Plan *
sift_agg_window_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	const List *priv = best->custom_private;
	List	   *quals = list_length(priv) > PRIV_QUALS ? list_nth(priv, PRIV_QUALS) : NIL;

	return sift_agg_plan_scan(root, best, tlist, &sift_agg_window_plan_methods, (Oid) list_nth_int(linitial(priv), 0),
							  (Node *) list_make3(list_nth(priv, PRIV_BOUND), list_nth(priv, PRIV_FUNCS), quals));
}

/* ---- the node ---- */

typedef struct WindowState
{
	CustomScanState css;
	List	   *priv;
	List	   *quals;
	SiftAggWindowSpec *spec;		/* of its own allocation: a 128-bit member needs more alignment than a node has */
	MemoryContext cx;			/* one run of the engine */
	SiftAggSource *src;
	SiftAggWindowRun *run;
	SiftAggWinxRun *winx;
	SiftAggParWinRun *parallel;
	MemoryContext row_cx;
	SiftAggVexpr *filters;		/* SiftWinx: the program of each FILTER clause */
	AttrNumber *attnos;			/* the columns fetched for a row: the Vars of the scan tlist */
	const Var **attvar;
	Datum	   *fetched;
	bool	   *fnull;
	SiftWinCarry *carry;		/* the columns of the rows the batches held, so that no row is fetched */
	int			nattrs;
	int		   *entry;			/* of each entry of the scan tlist: its place among attnos, or -1 - f for the result of function f */
	SiftWinStats stats;
	bool		started;
	bool		done;
} WindowState;

static void
window_begin(CustomScanState *node, EState *estate, int eflags)
{
	WindowState *st = (WindowState *) node;
	const CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	List	   *tlist = lsecond(cs->custom_private);
	int			i = 0;

	st->priv = cs->custom_private;
	st->spec = palloc_aligned(sizeof(SiftAggWindowSpec), _Alignof(SiftAggWindowSpec), MCXT_ALLOC_ZERO);
	st->quals = list_length(cs->custom_private) > PRIV_QUALS ? list_nth(cs->custom_private, PRIV_QUALS) : NIL;
	st->attnos = palloc(list_length(tlist) * sizeof(AttrNumber));
	st->attvar = palloc(list_length(tlist) * sizeof(Var *));
	st->fetched = palloc(list_length(tlist) * sizeof(Datum));
	st->fnull = palloc(list_length(tlist) * sizeof(bool));
	st->entry = palloc(list_length(tlist) * sizeof(int));
	st->row_cx = AllocSetContextCreate(estate->es_query_cxt, "sift window row", ALLOCSET_SMALL_SIZES);
	foreach_node(TargetEntry, te, tlist)
	{
		int			f = 0;

		st->entry[i] = -1;
		if (IsA(te->expr, Var))
		{
			st->attvar[st->nattrs] = (Var *) te->expr;
			st->attnos[st->nattrs] = ((Var *) te->expr)->varattno;
			st->entry[i] = st->nattrs++;
		}
		else
			foreach_ptr(Node, wf, list_nth(cs->custom_private, PRIV_FUNCS))
			{
				if (equal(wf, te->expr))
				{
					st->entry[i] = -1 - f;
					break;
				}
				f++;
			}
		i++;
	}
}

/* The row of the window (tag: what the source fetches its columns by) with the result of each function as a Datum, both made in the row context that the put resets */
static void
window_put(WindowState *st, uint64 tag, const Datum *res, const bool *res_null)
{
	TupleTableSlot *slot = st->css.ss.ss_ScanTupleSlot;
	Datum	   *fetched = st->fetched;
	bool	   *fnull = st->fnull;
	const bool	have = st->nattrs == 0 || (st->carry != NULL && sift_win_carry_take(st->carry, tag, fetched, fnull)) ||
		st->src->fetch(st->src, tag, st->attnos, st->nattrs, fetched, fnull);

	SIFT_INVARIANT(have, "a row of the window scan of relation %u has no columns to fetch", st->spec->indexoid);
	for (int i = 0; i < slot->tts_tupleDescriptor->natts; i++)
	{
		const int	e = st->entry[i];

		if (e >= 0)
		{
			slot->tts_values[i] = fetched[e];
			slot->tts_isnull[i] = fnull[e];
		}
		else
		{
			const int	f = -1 - e;

			slot->tts_isnull[i] = res_null[f];
			slot->tts_values[i] = res[f];
		}
	}
	ExecStoreVirtualTuple(slot);
}

static void
emit_res(WindowState *st, uint64 tag, const SiftWinVal *val, uint16 nulls, uint16 nans)
{
	MemoryContext old = MemoryContextSwitchTo(st->row_cx);
	Datum		res[SIFT_WIN_MAX_FUNCS];
	bool		res_null[SIFT_WIN_MAX_FUNCS];

	for (int f = 0; f < st->spec->win.n_funcs; f++)
	{
		res_null[f] = (nulls >> f) & 1;
		res[f] = res_null[f] ? (Datum) 0 : ((nans >> f) & 1) ? sift_agg_numeric_nan() : sift_agg_window_datum(st->spec, f, &val[f]);
	}
	window_put(st, tag, res, res_null);
	MemoryContextSwitchTo(old);
}

static void
window_emit_vals(void *arg, uint64 tag, const SiftWinVal *val, uint16 nulls)
{
	emit_res(arg, tag, val, nulls, 0);
}

static void
window_emit(void *arg, const SiftWinRow *row)
{
	emit_res(arg, row->tag, row->res, row->res_nulls, row->res_nans);
}

static void
winx_emit(void *arg, uint64 tag, const SiftWinxVal *v)
{
	WindowState *st = arg;
	MemoryContext old = MemoryContextSwitchTo(st->row_cx);
	Datum		res[SIFT_WINX_MAX_FUNCS];
	bool		res_null[SIFT_WINX_MAX_FUNCS];

	for (int f = 0; f < st->spec->win.n_funcs; f++)
	{
		res_null[f] = v[f].null;
		res[f] = v[f].null ? (Datum) 0 : sift_agg_winx_datum(st->spec->winx, f, &v[f]);
	}
	window_put(st, tag, res, res_null);
	MemoryContextSwitchTo(old);
}

static void
window_release(WindowState *st)
{
	if (st->run != NULL)
		sift_agg_window_close(st->run);
	if (st->winx != NULL)
		sift_agg_winx_close(st->winx);
	if (st->parallel != NULL)
		sift_agg_par_win_close(st->parallel);
	if (st->src != NULL)
		st->src->close(st->src);
	if (st->carry != NULL)
		sift_win_carry_free(st->carry);
	if (st->cx != NULL)
		MemoryContextDelete(st->cx);
	st->run = NULL;
	st->winx = NULL;
	st->parallel = NULL;
	st->src = NULL;
	st->carry = NULL;
	st->cx = NULL;
	st->started = st->done = false;
	st->stats = (SiftWinStats) {0};
}

static void
window_start(WindowState *st, EState *estate)
{
	SiftAggInput in;
	SiftAggInput open_in;
	SiftAggSplitQuals quals;
	MemoryContext old;
	bool		compiled,
				sorted;
	const bool	is_table = list_nth_int(linitial(st->priv), 6);
	Relation	source = sift_agg_source_open((Oid) list_nth_int(linitial(st->priv), 0), is_table, AccessShareLock, &in);

	sift_agg_source_enter(source, is_table, estate->es_snapshot);
	st->cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg run");
	st->started = true;
	sift_agg_input_bind(&in, estate);
	sift_agg_source_close(source, is_table, NoLock);
	old = MemoryContextSwitchTo(st->cx);
	st->filters = palloc0(SIFT_WINX_MAX_FUNCS * sizeof(SiftAggVexpr));
	compiled = sift_agg_window_spec(st->priv, &in, estate->es_param_list_info, st->spec) && sift_agg_split_quals(st->cx, NULL, st->quals, st->spec->rti, estate->es_param_list_info, &in, &quals) &&
		(st->spec->winx == NULL || sift_agg_winx_filters(st->cx, list_nth(st->priv, PRIV_FUNCS), st->spec->rti, estate->es_param_list_info, &in, st->filters));
	MemoryContextSwitchTo(old);
	SIFT_INVARIANT(compiled, "the window scan of relation %u is not compiled", st->spec->indexoid);
	if (st->spec->empty)
	{
		st->done = true;
		return;
	}
	st->carry = st->spec->winx != NULL ? NULL : sift_win_carry_open(st->cx, &in, st->attvar, st->nattrs, sift_work_budget() / 4);
	open_in = in;
	sift_agg_split_quals_columns(&open_in, &quals);
	sorted = !st->spec->partsort || (!st->spec->regroup && st->spec->win.n_part > 0);
	st->src = sift_agg_source_over_quals(st->cx, sift_agg_rel_open(estate, &open_in, quals.has_machine ? &quals.machine : NULL, sorted), &open_in, &quals);
	if (st->spec->regroup)
		st->src = sift_win_regroup_over(st->cx, st->src, &in, st->spec, sift_work_budget() / 2);
	if (sift_agg_par_win_wanted(st->spec, &in))
	{
		st->parallel = sift_agg_par_win_open(st->cx, st->spec, &in, st->src, st->carry, window_emit_vals, st);
		return;
	}
	if (st->spec->partsort)
	{
		sift_agg_window_partsort(st->spec, &in);
		st->src = sift_win_partsort_open(st->cx, st->src, &st->spec->ps);
	}
	if (st->spec->winx != NULL)
		st->winx = sift_agg_winx_open(st->cx, st->spec->winx, st->spec->part_slot, st->spec->ord_slot, st->src, st->filters, winx_emit, st);
	else
		st->run = sift_agg_window_open(st->cx, st->spec, st->src, st->carry, window_emit, st);
}

static TupleTableSlot *
window_next(ScanState *ss)
{
	WindowState *st = (WindowState *) ss;

	CHECK_FOR_INTERRUPTS();
	if (!st->started)
		window_start(st, ss->ps.state);
	ExecClearTuple(ss->ss_ScanTupleSlot);
	MemoryContextReset(st->row_cx);
	if (st->done)
		return NULL;
	if (st->winx != NULL)
		st->done = !sift_agg_winx_step(st->winx, &st->stats);
	else if (st->parallel != NULL)
		st->done = !sift_agg_par_win_step(st->parallel);
	else
		st->done = !sift_agg_window_step(st->run);
	return st->done ? NULL : ss->ss_ScanTupleSlot;
}

static bool
window_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static TupleTableSlot *
window_exec(CustomScanState *node)
{
	return ExecScan(&node->ss, window_next, window_recheck);
}

static void
window_end(CustomScanState *node)
{
	WindowState *st = (WindowState *) node;

	window_release(st);
	MemoryContextDelete(st->row_cx);
}

/* a scan again reads the input again: no row of the run is kept to be given twice */
static void
window_rescan(CustomScanState *node)
{
	WindowState *st = (WindowState *) node;

	window_release(st);
	MemoryContextReset(st->row_cx);
	sift_cscan_rescan(node);
}

static void
window_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	WindowState *st = (WindowState *) node;
	const SiftWinStats *s = &st->stats;

	if (st->run != NULL)
		s = sift_agg_window_stats(st->run);
	else if (st->parallel != NULL)
		s = sift_agg_par_win_stats(st->parallel);

	sift_agg_explain_index(es, (Oid) list_nth_int(linitial(st->priv), 0), list_nth_int(linitial(st->priv), 6));
	if (st->started)
	{
		sift_agg_explain_count(es, "Input Rows", (int64) s->rows_in);
		sift_agg_explain_count(es, "Output Rows", (int64) s->rows_out);
		sift_agg_explain_count(es, "Window Partitions Skipped", (int64) s->skips);
		if (st->parallel != NULL)
			sift_agg_explain_count(es, "Execution Threads", sift_agg_par_win_threads(st->parallel));
		if (st->spec->regroup && !st->spec->partsort)
			ExplainPropertyBool("Window Regroup Spilled", true, es);
	}
}

static const CustomExecMethods window_exec_methods = {
	.CustomName = "Sift Window",
	.BeginCustomScan = window_begin,
	.ExecCustomScan = window_exec,
	.EndCustomScan = window_end,
	.ReScanCustomScan = window_rescan,
	.ExplainCustomScan = window_explain,
};

SIFT_CSCAN_CREATE_STATE(window_create_state, WindowState, window_exec_methods, &TTSOpsVirtual)

const CustomScanMethods sift_agg_window_plan_methods = {"Sift Window", window_create_state};
