/*
 * agg/fuse/safety.c - plan-time and execution-time raising proofs for SiftAggFuse (agg/fuse/keys.h, agg/fuse/fuse.h).
 */
#include "postgres.h"

#include <math.h>

#include "access/transam.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "nodes/plannodes.h"
#include "optimizer/clauses.h"
#include "parser/parsetree.h"
#include "tcop/pquery.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/call_raises.h"
#include "agg/ext.h"
#include "agg/expr/pg.h"
#include "agg/fuse/keys.h"
#include "agg/int_bounds.h"
#include "agg/plan_id.h"
#include "agg/safety.h"
#include "agg/scan_src.h"
#include "agg/sort_raises.h"
#include "agg/vexpr.h"
#include "core/compat.h"

static bool
safe_pct_directarg(const Aggref *a)
{
	const Const *c;
	double		v;

	if (list_length(a->aggdirectargs) != 1)
		return false;
	c = linitial(a->aggdirectargs);
	if (!IsA(c, Const) || c->constisnull || c->consttype != FLOAT8OID)
		return false;
	v = DatumGetFloat8(c->constvalue);
	return isfinite(v) && v >= 0.0 && v <= 1.0;
}

static bool
expr_may_raise(PlannerInfo *root, const Node *n)
{
	if (n == NULL)
		return false;
	return root != NULL ? agg_planned_expr_may_raise(root, unconstify(Node *, n)) :
		(agg_node_may_raise(unconstify(Node *, n)) || contain_subplans(unconstify(Node *, n)));
}

static bool
virtual_expr_may_raise(PlannerInfo *root, const Node *n)
{
	return n != NULL && agg_planned_virtual_expr_may_raise_opt(root, unconstify(Node *, n), false);
}

static bool
test_quals_may_raise(PlannerInfo *root, const List *test_quals)
{
	foreach_ptr(List, tq, test_quals)
	{
		foreach_ptr(List, quals, (const List *) linitial(tq))
			foreach_ptr(Node, q, quals)
				if (virtual_expr_may_raise(root, IsA(q, List) ? linitial((List *) q) : q))
					return true;
		if (expr_may_raise(root, (const Node *) lsecond(tq)))
			return true;
		foreach_ptr(List, arms, (const List *) lthird(tq))
			foreach_ptr(Node, q, arms)
				if (virtual_expr_may_raise(root, IsA(q, List) ? linitial((List *) q) : q))
					return true;
	}
	return false;
}

static bool
gen_agg_raises(PlannerInfo *root, const Aggref *a, bool real_vars)
{
	if (real_vars ?
		(expr_may_raise(root, (const Node *) a->args) || expr_may_raise(root, (const Node *) a->aggdirectargs) ||
		 expr_may_raise(root, (const Node *) a->aggfilter)) :
		(virtual_expr_may_raise(root, (const Node *) a->args) || virtual_expr_may_raise(root, (const Node *) a->aggdirectargs) ||
		 virtual_expr_may_raise(root, (const Node *) a->aggfilter)) ||
		agg_sort_raises(a->aggorder, a->args) || agg_sort_raises(a->aggdistinct, a->args))
		return true;
	if (a->aggfnoid == F_STRING_AGG_TEXT_TEXT || a->aggfnoid == F_STRING_AGG_BYTEA_BYTEA)
		return false;
	if ((a->aggfnoid == F_PERCENTILE_CONT_FLOAT8_FLOAT8 || a->aggfnoid == F_PERCENTILE_DISC_FLOAT8_ANYELEMENT) &&
		a->aggkind == AGGKIND_ORDERED_SET && safe_pct_directarg(a))
		return false;
	return agg_aggref_raises(a);
}

static bool
spec_exprs_ok(PlannerInfo *root, const SiftAggSpec *spec, bool *date_range_raises)
{
	const SiftAggExt *x = spec->ext;
	const bool	use_written = root != NULL && spec->gen_written != NIL;

	if (date_range_raises != NULL)
		*date_range_raises = false;
	if (virtual_expr_may_raise(root, (const Node *) spec->vqual) || virtual_expr_may_raise(root, (const Node *) spec->filter) ||
		virtual_expr_may_raise(root, (const Node *) spec->indexqual) || spec->affine)
		return false;
	for (int b = 0; b < spec->nbins; b++)
	{
		if (spec->bin[b].status != SDB_OK)
			return false;
		if (date_range_raises != NULL)
			*date_range_raises = true;
	}
	for (int k = 0; k < spec->nderive; k++)
		if (spec->derive[k].kind == SVD_ARITH || spec->derive[k].kind == SVD_NUM_EXPR)
			return false;
	foreach_ptr(List, item, spec->pgexpr)
	{
		if (linitial(item) != NULL && agg_planned_virtual_expr_may_raise_opt(root, linitial(item), true))
			return false;
		if (date_range_raises != NULL && virtual_expr_may_raise(root, linitial(item)))
			*date_range_raises = true;
	}
	foreach_node(Aggref, a, use_written ? spec->gen_written : spec->genref)
		if (gen_agg_raises(root, a, use_written))
			return false;
	if (x == NULL)
		return true;
	if (virtual_expr_may_raise(root, (const Node *) x->kexpr) || virtual_expr_may_raise(root, (const Node *) x->jexpr) ||
		virtual_expr_may_raise(root, (const Node *) x->resid) || (x->series.lo > 0 && x->series.step == 0))
		return false;
	for (int d = 0; d < x->ndims; d++)
		if (virtual_expr_may_raise(root, (const Node *) x->on[d]))
			return false;
	if (!x->unnest)
		return true;
	foreach_ptr(Node, q, x->elem_where)
		if (virtual_expr_may_raise(root, IsA(q, List) ? linitial((List *) q) : q))
			return false;
	return !virtual_expr_may_raise(root, (const Node *) x->where) &&
		!expr_may_raise(root, (const Node *) x->heap_where) &&
		!virtual_expr_may_raise(root, (const Node *) x->late_where) && !test_quals_may_raise(root, x->test_quals) &&
		!expr_may_raise(root, (const Node *) x->elem_array) && !expr_may_raise(root, (const Node *) x->stream_arrays);
}

bool
sift_agg_fuse_plan_ok(PlannerInfo *root, const SiftAggSpec *spec, bool *date_range_raises)
{
	return spec_exprs_ok(root, spec, date_range_raises);
}

static bool
col_cast_ok(const SiftAggCol *c, Bitmapset **f8_paths)
{
	if (c->jint)
		return false;
	if (c->jmember > 0)
	{
		if (c->typid == TEXTOID || c->typid == JSONBOID || c->jtype)
			return !c->jsonb_cast;
		if (c->typid != FLOAT8OID || c->jleaf <= 0)
			return false;
		*f8_paths = bms_add_member(*f8_paths, c->jleaf - 1);
		return true;
	}
	if (c->jleaf > 0 && !c->jtype && c->typid != TEXTOID && c->typid != JSONBOID)
	{
		if (c->typid != FLOAT8OID)
			return false;
		*f8_paths = bms_add_member(*f8_paths, c->jleaf - 1);
	}
	return true;
}

static bool
elem_cast_ok(const SiftAggXElem *el, Bitmapset **exact_paths, Bitmapset **f8_paths, bool *needs_uncond)
{
	const int	vleaf = el->fn == SAGG_E_EACH && el->ncols > 1 ? el->col_leaf[1] : el->group_leaf;

	if (el->fn == SAGG_E_UNNEST || el->fn == SAGG_E_PATH || el->fn == SAGG_E_ELEMS_INT)
		return true;
	if (el->group_leaf < 0)
		return false;
	if (el->vread >= SAGG_V_CAST && el->vread != SAGG_V_NUMBER)
	{
		if (el->vread == SAGG_V_CAST && vleaf >= 0)
			*f8_paths = bms_add_member(*f8_paths, vleaf);
		else
			*needs_uncond = true;
	}
	*exact_paths = bms_add_member(*exact_paths, el->group_leaf);
	if ((el->fn == SAGG_E_RECORDSET || el->fn == SAGG_E_MEMBERS || el->fn == SAGG_E_EACH))
		for (int c = 0; c < el->ncols; c++)
			if (!el->col_kind[c] && el->col_leaf[c] >= 0 && el->col_type[c] != TEXTOID && el->col_type[c] != JSONBOID)
			{
				*exact_paths = bms_add_member(*exact_paths, el->col_leaf[c]);
				if (el->fn == SAGG_E_RECORDSET && el->col_type[c] == FLOAT8OID)
					*f8_paths = bms_add_member(*f8_paths, el->col_leaf[c]);
			}
	return true;
}

static bool
agg_overflow_risk(const SiftAggCall *a)
{
	const SiftAggKind base = sift_agg_kind_base(a->kind);

	return sift_agg_folds_overflow(a) ||
		(a->arg.typid == NUMERICOID &&
		 (base == SAGG_SUM || base == SAGG_AVG || (a->kind >= SAGG_STDDEV_POP && a->kind <= SAGG_VAR_SAMP)));
}

static bool
agg_bounded_f8(const SiftAggSpec *spec, const SiftAggCall *a, const Bitmapset *f8_paths)
{
	if (a->arg.typid != FLOAT8OID || f8_paths == NULL || a->nxcols > 0 || a->arg2.typid != InvalidOid)
		return false;
	if (a->arg.jleaf > 0)
		return bms_is_member(a->arg.jleaf - 1, f8_paths);
	if (a->arg.src == SAGG_SRC_ELEM && spec->ext != NULL && spec->ext->unnest)
	{
		const SiftAggXElem *el = &spec->ext->elem;
		const int	vleaf = el->fn == SAGG_E_RECORDSET && a->arg.slot < el->ncols &&
			!el->col_kind[a->arg.slot] && el->col_type[a->arg.slot] == FLOAT8OID ? el->col_leaf[a->arg.slot] :
			el->fn == SAGG_E_EACH && el->ncols > 1 ? el->col_leaf[1] : el->group_leaf;

		return vleaf >= 0 && (el->fn == SAGG_E_RECORDSET || el->vread == SAGG_V_CAST) && bms_is_member(vleaf, f8_paths);
	}
	return false;
}

static bool
spec_has_agg_overflow(const SiftAggSpec *spec)
{
	for (int j = 0; j < spec->naggs; j++)
		if (agg_overflow_risk(&spec->agg[j]))
			return true;
	return false;
}

static const SiftAggFuseArm *
find_fuse_arm(EState *estate, const Plan *plan)
{
	if (estate == NULL || plan == NULL)
		return NULL;
	foreach_ptr(SiftAggFuseArm, arm, sift_agg_fuse_reg(estate)->arms)
		if (arm->owner != NULL && ((const PlanState *) arm->owner)->plan == plan)
			return arm;
	return NULL;
}

typedef struct PlanRaiseWalk
{
	EState	   *estate;
	const PlannedStmt *planned;
	uint8		target_mask;
	Bitmapset  *visiting;
	uint8	   *sub_memo;		/* per subplan: 0x10/0x20 = valid/raises for mask 0; 0x01/0x02 = valid/raises for target_mask */
} PlanRaiseWalk;

static bool plan_may_raise(PlanRaiseWalk *w, const Plan *plan, uint8 target_raise_mask);

static bool
initplans_may_raise(PlanRaiseWalk *w, const List *inits)
{
	foreach_node(SubPlan, sp, inits)
		if ((sp->subLinkType != CTE_SUBLINK && sp->subLinkType != EXISTS_SUBLINK &&
			 sp->subLinkType != ANY_SUBLINK && sp->subLinkType != ALL_SUBLINK) ||
			sp->useHashTable ||
			virtual_expr_may_raise(NULL, (const Node *) sp->args) ||
			virtual_expr_may_raise(NULL, sp->testexpr) ||
			w->planned == NULL || sp->plan_id < 1 || sp->plan_id > list_length(w->planned->subplans) ||
			plan_may_raise(w, (const Plan *) list_nth(w->planned->subplans, sp->plan_id - 1), 0))
			return true;
	return false;
}

static bool
spec_cols_cast_ok(const SiftAggSpec *spec, Bitmapset **f8_paths)
{
	bool		ok = true;

	for (int i = 0; i < spec->nkeys && ok; i++)
		ok = col_cast_ok(&spec->key[i], f8_paths);
	for (int j = 0; j < spec->naggs && ok; j++)
	{
		const SiftAggCall *a = &spec->agg[j];

		ok = col_cast_ok(&a->arg, f8_paths) && col_cast_ok(&a->arg2, f8_paths);
		for (int c = 0; c < a->nxcols && ok; c++)
			ok = col_cast_ok(&a->xcol[c], f8_paths);
	}
	for (int i = 0; i < spec->nfcols && ok; i++)
		ok = col_cast_ok(&spec->fcol[i], f8_paths);
	for (int k = 0; k < spec->nderive && ok; k++)
	{
		const SiftAggDerive *d = &spec->derive[k];

		if (d->kind == SVD_PG_EXPR)
		{
			SiftAggPgItem it;

			sift_agg_pgexpr_item(spec, d, &it);
			for (int c = 0; c < it.nin && ok; c++)
				if (it.col[c].src == SAGG_SRC_ATTR && sift_agg_vatt_is_json(it.col[c].attno))
				{
					const SiftAggCol vc = sift_agg_spec_vatt_col(spec, it.col[c].attno, it.col[c].typid, it.col[c].scale);

					ok = col_cast_ok(&vc, f8_paths);
				}
		}
		else
		{
			ok = col_cast_ok(&d->src, f8_paths);
			for (int c = 0; c < d->ncond && ok; c++)
				ok = col_cast_ok(&d->cond[c], f8_paths);
		}
	}
	return ok;
}

static bool
is_two_level_scan(const CustomScan *cs)
{
	return cs->methods != NULL && cs->methods->CustomName != NULL &&
		strcmp(cs->methods->CustomName, "Sift Two-Level Aggregate") == 0;
}

static bool win_op_raises(Oid op);

static bool
spec_ord_raises(const SiftAggSpec *spec)
{
	if (spec->nord <= 0)
		return false;
	if (virtual_expr_may_raise(NULL, (const Node *) spec->ord_expr))
		return true;
	for (int i = 0; i < spec->nord; i++)
	{
		const int	pos = spec->ord[i].pos;
		const Node *ex = i < list_length(spec->ord_expr) ? (const Node *) list_nth(spec->ord_expr, i) : NULL;
		const Oid	typid = ex != NULL ? exprType(ex) :
			(pos >= 0 && pos < spec->nkeys ? spec->key[pos].typid : InvalidOid);

		if (win_op_raises(spec->ord[i].sortop) || !OidIsValid(typid) || agg_type_user_compared(typid))
			return true;
	}
	return false;
}

static bool
spec_may_raise(const SiftAggSpec *spec, uint8 target_raise_mask, bool *skip_kids)
{
	Bitmapset  *f8_paths = NULL;
	bool		dr = false;
	uint8		mask = 0;

	if (skip_kids != NULL)
		*skip_kids = spec->ext == NULL;
	if (spec->may_raise || !spec_exprs_ok(NULL, spec, &dr) || spec_ord_raises(spec) ||
		!spec_cols_cast_ok(spec, &f8_paths) || f8_paths != NULL ||
		(spec->ext != NULL && spec->ext->unnest))
		return (bms_free(f8_paths), true);
	if (spec->date_range_raises || dr)
		mask |= FUSE_RAISE_DATE;
	if (spec_has_agg_overflow(spec))
		mask |= FUSE_RAISE_OVF;
	return (mask & ~target_raise_mask) != 0;
}

static bool
two_dim_may_raise(const List *dm)
{
	const List *ops = list_length(dm) >= 4 ? (const List *) lfourth(dm) : NIL;

	if ((list_length(dm) >= 2 && virtual_expr_may_raise(NULL, (const Node *) lsecond(dm))) ||
		(list_length(dm) >= 3 && virtual_expr_may_raise(NULL, (const Node *) lthird(dm))) ||
		(list_length(ops) >= 4 && virtual_expr_may_raise(NULL, (const Node *) lfourth(ops))))
		return true;
	if (ops != NIL)
		foreach_oid(op, (const List *) linitial(ops))
			if (op >= FirstNormalObjectId)
				return true;
	return false;
}

static bool
two_post_may_raise(const CustomScan *cs, const List *dims_priv, uint8 target_raise_mask)
{
	const List *priv = cs->custom_private;

	if ((priv != NIL && spec_may_raise(sift_agg_spec_unpack(linitial(priv), NULL), target_raise_mask, NULL)) ||
		(list_length(priv) >= 2 && virtual_expr_may_raise(NULL, (const Node *) lsecond(priv))) ||
		(list_length(dims_priv) >= 2 && virtual_expr_may_raise(NULL, (const Node *) lsecond(dims_priv))))
		return true;
	if (list_length(priv) >= 4)
		foreach_ptr(List, s, (const List *) lfourth(priv))
			if ((Oid) lsecond_int(s) >= FirstNormalObjectId)
				return true;
	return false;
}

static bool
two_level_priv_may_raise(const CustomScan *cs, uint8 target_raise_mask)
{
	const List *dims_priv = list_length(cs->custom_private) >= 5 ? (const List *) list_nth(cs->custom_private, 4) : NIL;
	const List *dims = dims_priv != NIL ? (const List *) linitial(dims_priv) : NIL;

	if (two_post_may_raise(cs, dims_priv, target_raise_mask))
		return true;
	foreach_ptr(List, dm, dims)
		if (two_dim_may_raise(dm))
			return true;
	return false;
}

static bool
win_op_raises(Oid op)
{
	Oid			fn;

	return !OidIsValid(op) || op >= FirstNormalObjectId ||
		!OidIsValid(fn = get_opcode(op)) || fn >= FirstNormalObjectId;
}

static bool
cols_may_raise(const Plan *child, int ncols, const AttrNumber *col_idx, const Oid *ops)
{
	if (ncols <= 0)
		return false;
	if (child == NULL || col_idx == NULL || ops == NULL)
		return true;
	for (int i = 0; i < ncols; i++)
	{
		const TargetEntry *tle = get_tle_by_resno(child->targetlist, col_idx[i]);

		if (tle == NULL || win_op_raises(ops[i]) ||
			agg_type_user_compared(exprType((const Node *) tle->expr)))
			return true;
	}
	return false;
}

static bool
merge_append_cols_may_raise(const MergeAppend *ma)
{
	if (ma->numCols <= 0)
		return false;
	if (ma->mergeplans == NIL)
		return true;
	foreach_ptr(Plan, child, ma->mergeplans)
		if (cols_may_raise(child, ma->numCols, ma->sortColIdx, ma->sortOperators))
			return true;
	return false;
}

static bool
window_agg_may_raise(const WindowAgg *wa)
{
	return agg_window_frame_raises(wa->frameOptions, wa->startOffset, wa->endOffset) ||
		OidIsValid(wa->startInRangeFunc) || OidIsValid(wa->endInRangeFunc) ||
		wa->runCondition != NIL ||
		cols_may_raise(wa->plan.lefttree, wa->partNumCols, wa->partColIdx, wa->partOperators) ||
		cols_may_raise(wa->plan.lefttree, wa->ordNumCols, wa->ordColIdx, wa->ordOperators);
}

static bool
memoize_may_raise(const Memoize *m)
{
	if (expr_may_raise(NULL, (const Node *) m->param_exprs))
		return true;
	if (m->numKeys <= 0)
		return false;
	if (m->hashOperators == NULL || list_length(m->param_exprs) < m->numKeys)
		return true;
	for (int i = 0; i < m->numKeys; i++)
	{
		const Node *e = (const Node *) list_nth(m->param_exprs, i);

		if (win_op_raises(m->hashOperators[i]) || agg_type_user_compared(exprType(e)))
			return true;
	}
	return false;
}

static bool
agg_may_raise(PlanRaiseWalk *w, const Agg *a, uint8 target_raise_mask)
{
	if (cols_may_raise(a->plan.lefttree, a->numCols, a->grpColIdx, a->grpOperators))
		return true;
	foreach_ptr(Plan, ch, a->chain)
	{
		const Agg  *ca;
		const Sort *s;

		if (!IsA(ch, Agg) || virtual_expr_may_raise(NULL, (const Node *) ch->targetlist) ||
			virtual_expr_may_raise(NULL, (const Node *) ch->qual) ||
			(ch->initPlan != NIL && initplans_may_raise(w, ch->initPlan)) || ch->righttree != NULL)
			return true;
		ca = (const Agg *) ch;
		if (ca->chain != NIL || cols_may_raise(a->plan.lefttree, ca->numCols, ca->grpColIdx, ca->grpOperators))
			return true;
		if (ch->lefttree == NULL)
			continue;
		s = IsA(ch->lefttree, Sort) && ch->lefttree->lefttree == NULL && ch->lefttree->righttree == NULL &&
			ch->lefttree->qual == NIL && ch->lefttree->initPlan == NIL &&
			!virtual_expr_may_raise(NULL, (const Node *) ch->lefttree->targetlist) ? (const Sort *) ch->lefttree : NULL;
		if (s != NULL ? cols_may_raise(a->plan.lefttree, s->numCols, s->sortColIdx, s->sortOperators) :
			plan_may_raise(w, ch->lefttree, target_raise_mask))
			return true;
	}
	return false;
}

static bool
plan_list_may_raise(PlanRaiseWalk *w, const List *plans, uint8 target_raise_mask)
{
	foreach_ptr(Plan, child, plans)
		if (plan_may_raise(w, child, target_raise_mask))
			return true;
	return false;
}

static bool
single_child_may_raise(PlanRaiseWalk *w, const Plan *plan, uint8 target_raise_mask)
{
	switch (nodeTag(plan))
	{
		case T_WindowAgg:
			return window_agg_may_raise((const WindowAgg *) plan);
		case T_Agg:
			return agg_may_raise(w, (const Agg *) plan, target_raise_mask);
		case T_Sort:
			return cols_may_raise(plan->lefttree, ((const Sort *) plan)->numCols, ((const Sort *) plan)->sortColIdx, ((const Sort *) plan)->sortOperators);
		case T_IncrementalSort:
			return cols_may_raise(plan->lefttree, ((const IncrementalSort *) plan)->sort.numCols, ((const IncrementalSort *) plan)->sort.sortColIdx, ((const IncrementalSort *) plan)->sort.sortOperators);
		case T_Unique:
			return cols_may_raise(plan->lefttree, ((const Unique *) plan)->numCols, ((const Unique *) plan)->uniqColIdx, ((const Unique *) plan)->uniqOperators);
		case T_GatherMerge:
			return cols_may_raise(plan->lefttree, ((const GatherMerge *) plan)->numCols, ((const GatherMerge *) plan)->sortColIdx, ((const GatherMerge *) plan)->sortOperators);
		case T_Memoize:
			return memoize_may_raise((const Memoize *) plan);
		case T_Hash:
			return virtual_expr_may_raise(NULL, (const Node *) ((const Hash *) plan)->hashkeys);
		default:
			return false;
	}
}

static bool
plan_may_raise(PlanRaiseWalk *w, const Plan *plan, uint8 target_raise_mask)
{
	bool		raises = false;

	if (plan == NULL)
		return false;
	check_stack_depth();
	if (virtual_expr_may_raise(NULL, (const Node *) plan->targetlist) ||
		virtual_expr_may_raise(NULL, (const Node *) plan->qual) ||
		(plan->initPlan != NIL && initplans_may_raise(w, plan->initPlan)))
		return true;
	switch (nodeTag(plan))
	{
		case T_Result:
			raises = virtual_expr_may_raise(NULL, ((const Result *) plan)->resconstantqual);
			break;
		case T_HashJoin:
			raises = virtual_expr_may_raise(NULL, (const Node *) ((const HashJoin *) plan)->hashclauses) ||
				virtual_expr_may_raise(NULL, (const Node *) ((const HashJoin *) plan)->join.joinqual);
			break;
		case T_MergeJoin:
			raises = virtual_expr_may_raise(NULL, (const Node *) ((const MergeJoin *) plan)->mergeclauses) ||
				virtual_expr_may_raise(NULL, (const Node *) ((const MergeJoin *) plan)->join.joinqual);
			break;
		case T_NestLoop:
			raises = virtual_expr_may_raise(NULL, (const Node *) ((const NestLoop *) plan)->join.joinqual);
			break;
		case T_IndexScan:
			raises = virtual_expr_may_raise(NULL, (const Node *) ((const IndexScan *) plan)->indexqual) ||
				virtual_expr_may_raise(NULL, (const Node *) ((const IndexScan *) plan)->indexorderby);
			break;
		case T_IndexOnlyScan:
			raises = virtual_expr_may_raise(NULL, (const Node *) ((const IndexOnlyScan *) plan)->indexqual) ||
				virtual_expr_may_raise(NULL, (const Node *) ((const IndexOnlyScan *) plan)->indexorderby);
			break;
		case T_BitmapIndexScan:
			raises = virtual_expr_may_raise(NULL, (const Node *) ((const BitmapIndexScan *) plan)->indexqual);
			break;
		case T_BitmapHeapScan:
			raises = virtual_expr_may_raise(NULL, (const Node *) ((const BitmapHeapScan *) plan)->bitmapqualorig);
			break;
		case T_BitmapAnd:
		case T_BitmapOr:
			raises = plan_list_may_raise(w, IsA(plan, BitmapAnd) ? ((const BitmapAnd *) plan)->bitmapplans :
										 ((const BitmapOr *) plan)->bitmapplans, target_raise_mask);
			break;
		case T_TidScan:
		case T_TidRangeScan:
			raises = virtual_expr_may_raise(NULL, IsA(plan, TidScan) ?
											(const Node *) ((const TidScan *) plan)->tidquals :
											(const Node *) ((const TidRangeScan *) plan)->tidrangequals);
			break;
		case T_FunctionScan:
			raises = virtual_expr_may_raise(NULL, (const Node *) ((const FunctionScan *) plan)->functions);
			break;
		case T_ValuesScan:
			raises = virtual_expr_may_raise(NULL, (const Node *) ((const ValuesScan *) plan)->values_lists);
			break;
		case T_Limit:
			{
				const Limit *l = (const Limit *) plan;

				raises = (l->limitCount != NULL && !agg_int_const_in(l->limitCount, 0, PG_INT64_MAX, true)) ||
					(l->limitOffset != NULL && !agg_int_const_in(l->limitOffset, 0, PG_INT64_MAX, true)) ||
					cols_may_raise(plan->lefttree, l->uniqNumCols, l->uniqColIdx, l->uniqOperators);
				break;
			}
		case T_WindowAgg:
		case T_Sort:
		case T_IncrementalSort:
		case T_Unique:
		case T_Agg:
		case T_GatherMerge:
		case T_Memoize:
		case T_Hash:
			raises = single_child_may_raise(w, plan, target_raise_mask);
			break;
		case T_Group:
			raises = cols_may_raise(plan->lefttree, ((const Group *) plan)->numCols,
									((const Group *) plan)->grpColIdx, ((const Group *) plan)->grpOperators);
			break;
		case T_SetOp:
			raises = cols_may_raise(plan->lefttree, ((const SetOp *) plan)->numCols,
									SIFT_SETOP_COL_IDX((const SetOp *) plan), SIFT_SETOP_OPERATORS((const SetOp *) plan));
			break;
		case T_RecursiveUnion:
			raises = cols_may_raise(plan->lefttree, ((const RecursiveUnion *) plan)->numCols,
									((const RecursiveUnion *) plan)->dupColIdx,
									((const RecursiveUnion *) plan)->dupOperators);
			break;
		case T_SubqueryScan:
			raises = plan_may_raise(w, ((const SubqueryScan *) plan)->subplan, target_raise_mask);
			break;
		case T_CteScan:
			{
				const PlannedStmt *planned = w->planned;
				const int	id = ((const CteScan *) plan)->ctePlanId;
				const bool	use_memo = w->sub_memo != NULL && (target_raise_mask == 0 || target_raise_mask == w->target_mask);
				const uint8 valid_bit = target_raise_mask == 0 ? 0x10 : 0x01;
				const uint8 raise_bit = target_raise_mask == 0 ? 0x20 : 0x02;

				if (planned == NULL || id < 1 || id > list_length(planned->subplans) || bms_is_member(id, w->visiting))
					return true;
				if (use_memo && (w->sub_memo[id - 1] & valid_bit))
					return (w->sub_memo[id - 1] & raise_bit) != 0;
				w->visiting = bms_add_member(w->visiting, id);
				raises = plan_may_raise(w, (const Plan *) list_nth(planned->subplans, id - 1), target_raise_mask);
				w->visiting = bms_del_member(w->visiting, id);
				if (use_memo)
					w->sub_memo[id - 1] = (w->sub_memo[id - 1] & ~raise_bit) | valid_bit | (raises ? raise_bit : 0);
				break;
			}
		case T_Append:
			raises = plan_list_may_raise(w, ((const Append *) plan)->appendplans, target_raise_mask);
			break;
		case T_MergeAppend:
			raises = merge_append_cols_may_raise((const MergeAppend *) plan) ||
				plan_list_may_raise(w, ((const MergeAppend *) plan)->mergeplans, target_raise_mask);
			break;
		case T_CustomScan:
			{
				const CustomScan *cs = (const CustomScan *) plan;
				const SiftAggFuseArm *arm = find_fuse_arm(w->estate, plan);
				bool		skip_kids = false;

				if (arm != NULL)
					return (arm->raise_mask & ~target_raise_mask) != 0;
				if (virtual_expr_may_raise(NULL, (const Node *) cs->custom_scan_tlist))
					return true;
				if (sift_has_agg_spec(cs) && cs->custom_private != NIL)
					raises = spec_may_raise(sift_agg_spec_unpack(cs->custom_private, NULL), target_raise_mask, &skip_kids);
				else if (is_two_level_scan(cs))
					raises = two_level_priv_may_raise(cs, target_raise_mask);
				if (!raises && !skip_kids)
					raises = plan_list_may_raise(w, cs->custom_plans, target_raise_mask);
				break;
			}
		case T_SeqScan:
		case T_Material:
		case T_Gather:
		case T_NamedTuplestoreScan:
		case T_WorkTableScan:
			break;
		case T_ModifyTable:
		case T_LockRows:
		case T_ProjectSet:
		case T_TableFuncScan:
		case T_ForeignScan:
		case T_SampleScan:
		default:
			return true;
	}
	return raises || plan_may_raise(w, plan->lefttree, target_raise_mask) ||
		plan_may_raise(w, plan->righttree, target_raise_mask);
}

static bool
plan_exec_unconditional(PlanRaiseWalk *w, const Plan *plan, const Plan *target,
						uint8 target_raise_mask, bool check_siblings)
{
	if (plan == NULL)
		return false;
	if (plan == target)
		return true;
	if (virtual_expr_may_raise(NULL, (const Node *) plan->targetlist) ||
		virtual_expr_may_raise(NULL, (const Node *) plan->qual) ||
		(plan->initPlan != NIL && initplans_may_raise(w, plan->initPlan)))
		return false;
	switch (nodeTag(plan))
	{
		case T_Result:
			return ((const Result *) plan)->resconstantqual == NULL &&
				plan_exec_unconditional(w, plan->lefttree, target, target_raise_mask, check_siblings);
		case T_SubqueryScan:
			return plan_exec_unconditional(w, ((const SubqueryScan *) plan)->subplan, target,
										   target_raise_mask, check_siblings);
		case T_WindowAgg:
		case T_Agg:
		case T_Sort:
		case T_IncrementalSort:
		case T_Unique:
		case T_GatherMerge:
		case T_Memoize:
		case T_Hash:
			return !single_child_may_raise(w, plan, target_raise_mask) &&
				plan_exec_unconditional(w, plan->lefttree, target, target_raise_mask, check_siblings);
		case T_Material:
			return plan_exec_unconditional(w, plan->lefttree, target, target_raise_mask, check_siblings);
		case T_Append:
		case T_MergeAppend:
			{
				const List *plans = IsA(plan, Append) ? ((const Append *) plan)->appendplans :
					((const MergeAppend *) plan)->mergeplans;

				if (IsA(plan, MergeAppend) && merge_append_cols_may_raise((const MergeAppend *) plan))
					return false;
				foreach_ptr(Plan, child, plans)
				{
					if (plan_exec_unconditional(w, child, target, target_raise_mask, check_siblings))
						return true;
					if (check_siblings && plan_may_raise(w, child, target_raise_mask))
						return false;
				}
				return false;
			}
		case T_MergeJoin:
		case T_HashJoin:
			{
				const bool	clauses_ok = ((const Join *) plan)->jointype == JOIN_FULL &&
					!virtual_expr_may_raise(NULL, (const Node *) ((const Join *) plan)->joinqual) &&
					!(IsA(plan, HashJoin) ? virtual_expr_may_raise(NULL, (const Node *) ((const HashJoin *) plan)->hashclauses) :
					  virtual_expr_may_raise(NULL, (const Node *) ((const MergeJoin *) plan)->mergeclauses));

				return clauses_ok &&
					((plan_exec_unconditional(w, plan->lefttree, target, target_raise_mask, check_siblings) &&
					  (!check_siblings || !plan_may_raise(w, plan->righttree, target_raise_mask))) ||
					 (plan_exec_unconditional(w, plan->righttree, target, target_raise_mask, check_siblings) &&
					  (!check_siblings || !plan_may_raise(w, plan->lefttree, target_raise_mask))));
			}
		case T_CustomScan:
			{
				const CustomScan *cs = (const CustomScan *) plan;

				if (is_two_level_scan(cs))
				{
					const List *dims_priv = list_length(cs->custom_private) >= 5 ? (const List *) list_nth(cs->custom_private, 4) : NIL;
					const List *dims = dims_priv != NIL ? (const List *) linitial(dims_priv) : NIL;
					const int	ndims = list_length(dims);
					const int	narms = list_length(cs->custom_plans) - ndims;

					if (narms < 0)
						return false;
					for (int d = 0; d < ndims; d++)
					{
						const Plan *dim = list_nth(cs->custom_plans, narms + d);
						const List *dm = list_nth_node(List, dims, d);

						if (plan_exec_unconditional(w, dim, target, target_raise_mask, check_siblings))
							return true;
						if (check_siblings && (plan_may_raise(w, dim, target_raise_mask) || two_dim_may_raise(dm)))
							return false;
					}
					if (ndims > 0 || narms > 1)
						for (int i = 0; i < narms; i++)
						{
							const Plan *arm = list_nth(cs->custom_plans, i);

							if (i > 0 && check_siblings && two_post_may_raise(cs, dims_priv, target_raise_mask))
								return false;
							if (plan_exec_unconditional(w, arm, target, target_raise_mask, check_siblings))
								return true;
							if (check_siblings && plan_may_raise(w, arm, target_raise_mask))
								return false;
						}
				}
				return false;
			}
		default:
			return false;
	}
}

static void
collect_init_plans(const Plan *p, List **inits)
{
	if (p == NULL)
		return;
	foreach_ptr(SubPlan, sp, p->initPlan)
		if (sp->parParam == NIL && sp->args == NIL)
			*inits = lappend(*inits, sp);
	collect_init_plans(p->lefttree, inits);
	if (!IsA(p, NestLoop))
		collect_init_plans(p->righttree, inits);
	if (IsA(p, SubqueryScan))
		collect_init_plans(((const SubqueryScan *) p)->subplan, inits);
	else if (IsA(p, Append))
		foreach_ptr(Plan, c, ((const Append *) p)->appendplans)
			collect_init_plans(c, inits);
	else if (IsA(p, MergeAppend))
		foreach_ptr(Plan, c, ((const MergeAppend *) p)->mergeplans)
			collect_init_plans(c, inits);
	else if (IsA(p, CustomScan))
		foreach_ptr(Plan, c, ((const CustomScan *) p)->custom_plans)
			collect_init_plans(c, inits);
}

bool
sift_agg_fuse_const_params(EState *estate, const Plan *arm_plan)
{
	const PlannedStmt *planned = estate != NULL ? estate->es_plannedstmt : NULL;
	PlanRaiseWalk w = {.estate = estate,.planned = planned};
	List	   *inits = NIL;
	Bitmapset  *const_params = NULL;
	bool		changed = true,
				ok;

	if (arm_plan == NULL || arm_plan->extParam == NULL)
		return true;
	if (planned == NULL || !plan_exec_unconditional(&w, planned->planTree, arm_plan, 0, false))
		return (bms_free(w.visiting), false);
	bms_free(w.visiting);
	collect_init_plans(planned->planTree, &inits);
	while (changed)
	{
		changed = false;
		foreach_ptr(SubPlan, sp, inits)
		{
			const Plan *sub = sp->plan_id >= 1 && sp->plan_id <= list_length(planned->subplans) ?
				list_nth(planned->subplans, sp->plan_id - 1) : NULL;

			if (sub == NULL || (sub->extParam != NULL && !bms_is_subset(sub->extParam, const_params)))
				continue;
			foreach_int(pid, sp->setParam)
				if (!bms_is_member(pid, const_params))
				{
					const_params = bms_add_member(const_params, pid);
					changed = true;
				}
		}
	}
	ok = bms_is_subset(arm_plan->extParam, const_params);
	bms_free(const_params);
	list_free(inits);
	return ok;
}

bool
sift_agg_fuse_cursor_exec(const EState *estate, int eflags)
{
	if (agg_eflags_rescannable(eflags) ||
		(estate != NULL && agg_eflags_rescannable(estate->es_top_eflags)))
		return true;
	return PortalIsValid(ActivePortal) &&
		(estate == NULL || (ActivePortal->queryDesc != NULL && ActivePortal->queryDesc->estate == estate)) &&
		(ActivePortal->commandTag == CMDTAG_DECLARE_CURSOR ||
		 (ActivePortal->cursorOptions & (CURSOR_OPT_SCROLL | CURSOR_OPT_NO_SCROLL | CURSOR_OPT_HOLD |
										 CURSOR_OPT_FAST_PLAN | CURSOR_OPT_BINARY)) != 0);
}

bool
sift_agg_fuse_arm_ok(const SiftAggSpec *spec, const SiftAggScanSrc *sources, int nsources,
					 EState *estate, const Plan *arm_plan, int eflags, uint8 *raise_mask_out)
{
	const PlannedStmt *planned = estate != NULL ? estate->es_plannedstmt : NULL;
	PlanRaiseWalk w = {.estate = estate,.planned = planned,
		.sub_memo = planned != NULL && planned->subplans != NIL ? palloc0(list_length(planned->subplans)) : NULL};
	Bitmapset  *f8_paths = NULL,
			   *exact_paths = NULL;
	bool		ok = true,
				other_raise = false,
				unnest_raise = false,
				col_f8 = false,
				f8_bounded = true,
				exact_ok = true;
	uint8		raise_mask = spec->date_range_raises ? FUSE_RAISE_DATE : 0;

	if (spec->may_raise || expr_may_raise(NULL, (const Node *) spec->vqual) ||
		expr_may_raise(NULL, (const Node *) spec->filter) || expr_may_raise(NULL, (const Node *) spec->indexqual))
	{
		if (w.sub_memo != NULL)
			pfree(w.sub_memo);
		return false;
	}
	if (arm_plan != NULL && IsA(arm_plan, CustomScan) && spec->ext != NULL)
		foreach_ptr(Plan, cp, ((const CustomScan *) arm_plan)->custom_plans)
			if (plan_may_raise(&w, cp, 0))
				other_raise = true;
	if (spec_ord_raises(spec))
		other_raise = true;
	ok = spec_cols_cast_ok(spec, &f8_paths);
	col_f8 = (f8_paths != NULL);
	if (ok && spec->ext != NULL && spec->ext->unnest)
	{
		ok = elem_cast_ok(&spec->ext->elem, &exact_paths, &f8_paths, &unnest_raise);
		for (int s = 0; s < spec->ext->nstreams && ok; s++)
			ok = elem_cast_ok(&spec->ext->streams[s], &exact_paths, &f8_paths, &unnest_raise);
	}
	for (int k = 0; k < nsources && ok; k++)
	{
		const SiftAggScanSrc *s = &sources[k];
		Relation	host = s->index != NULL ? s->index : s->heap;
		const bool	is_table = s->index == NULL;

		if (f8_paths != NULL)
		{
			if (s->ops->jsonb != NULL && s->ops->jsonb->float8_paths_bounded != NULL)
			{
				if (!s->ops->jsonb->float8_paths_bounded(host, is_table, f8_paths, 0x1p400))
				{
					f8_bounded = false;
					if (spec->ext == NULL || !spec->ext->unnest)
						ok = false;
					else
						unnest_raise = true;
				}
			}
			else
			{
				f8_bounded = false;
				if (!col_f8 && spec->ext != NULL && spec->ext->unnest)
					unnest_raise = true;
				else
					other_raise = true;
			}
		}
		if (ok && exact_paths != NULL &&
			(s->ops->jsonb == NULL || s->ops->jsonb->paths_exact == NULL || !s->ops->jsonb->paths_exact(host, is_table, exact_paths)))
		{
			exact_ok = false;
			unnest_raise = true;
		}
	}
	for (int j = 0; j < spec->naggs && ok; j++)
		if (agg_overflow_risk(&spec->agg[j]) && !(f8_bounded && exact_ok && agg_bounded_f8(spec, &spec->agg[j], f8_paths)))
			raise_mask |= FUSE_RAISE_OVF;
	if (spec->ext != NULL && spec->ext->unnest &&
		virtual_expr_may_raise(NULL, (const Node *) spec->ext->late_probe) &&
		(!exact_ok || !f8_bounded || unnest_raise || other_raise))
		unnest_raise = true;
	if (unnest_raise)
		raise_mask |= FUSE_RAISE_UNNEST;
	if (other_raise)
		raise_mask |= FUSE_RAISE_OTHER;
	if (ok && raise_mask != 0)
	{
		w.target_mask = raise_mask;
		ok = planned != NULL && arm_plan != NULL &&
			!sift_agg_fuse_cursor_exec(estate, eflags) &&
			plan_exec_unconditional(&w, planned->planTree, arm_plan, raise_mask, true);
	}
	if (raise_mask_out != NULL)
		*raise_mask_out = raise_mask;
	if (w.sub_memo != NULL)
		pfree(w.sub_memo);
	bms_free(w.visiting);
	bms_free(f8_paths);
	bms_free(exact_paths);
	return ok;
}
