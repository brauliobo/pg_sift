/*
 * agg/unnest/cells.c - the statements of a LATERAL unnest the cells of a cube of the elements answer (agg/unnest/cells.h).
 */
#include "postgres.h"

#include "access/nbtree.h"
#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "port/pg_bitutils.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/date.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"
#include "core/opclass.h"

#include "agg/datum.h"
#include "agg/expr/pg.h"
#include "agg/filter/pg.h"
#include "agg/qual/bqual.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_int.h"
#include "agg/unnest/jsonb.h"
#include "agg/vexpr/vexpr.h"
#include "agg/win/datebin.h"
#include "col/am/preds.h"
#include "core/limits.h"
#include "core/steps.h"

/* The aggregate counts the elements, counts unique rows of a map unnest, or reads a column of them as it is */
bool
sift_agg_cells_agg_ok(const SiftAggSpec *spec, const SiftAggCall *a, bool allow_f2)
{
	const SiftAggClass cls = sift_agg_class(a->arg.typid);

	if (a->nxcols != 0 || a->arg.derive > 0)
		return false;
	if (a->kind == SAGG_COUNT_STAR)
		return true;
	if (allow_f2 && a->kind == SAGG_GROUPING)
		return true;
	if (a->kind == SAGG_COUNT_ROWS)
		return spec->ext != NULL &&
			(spec->ext->elem.fn == SAGG_E_EACH || spec->ext->elem.fn == SAGG_E_EACH_TEXT);
	if (a->kind == SAGG_COUNT_DISTINCT)
	{
		if (a->arg.src == SAGG_SRC_ELEM)
			return cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_TEXT;
		return a->arg.src == SAGG_SRC_ATTR && a->arg.scale == 0 &&
			(a->arg.jleaf == 0 || cls == SAGG_C_TEXT) && !a->arg.jtype && !a->arg.jsonb_cast && !a->arg.jmember && !a->arg.jint &&
			(cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_TEXT);
	}
	if (a->arg.src != SAGG_SRC_ELEM)
		return false;
	if (a->kind == SAGG_COUNT)
		return true;
	if (sift_agg_exact_float && cls == SAGG_C_F64 && (a->kind == SAGG_SUM || a->kind == SAGG_AVG))
		return false;
	return (a->kind == SAGG_SUM || a->kind == SAGG_AVG || a->kind == SAGG_MIN || a->kind == SAGG_MAX) && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64);
}

/* Element columns referenced directly by aggregates, element WHERE predicates, or GROUP BY keys. */
uint64
sift_agg_raw_elem_cols(const SiftAggSpec *spec, const SiftAggElemEval *eev)
{
	uint64		mask = eev != NULL ? sift_agg_elem_eval_cols(eev) : 0;

	for (int i = 0; i < spec->naggs + spec->nkeys; i++)
	{
		if (i < spec->naggs)
		{
			const SiftAggCol *c = &spec->agg[i].arg;

			if (c->src == SAGG_SRC_ELEM && c->slot >= 0 && c->slot < SIFT_AGG_XELEM_COLS)
				mask |= UINT64CONST(1) << c->slot;
		}
		else
		{
			const SiftAggCol *k = &spec->key[i - spec->naggs];

			if (k->derive == 0 && k->src == SAGG_SRC_ELEM)
				mask |= UINT64CONST(1) << k->slot;
		}
	}
	return mask;
}

static bool derive_dims(const SiftAggSpec *spec, int k, uint64 *dims);

/* The column is an element column, or a derivation of element columns: those are dimensions */
static bool
col_dims(const SiftAggSpec *spec, const SiftAggCol *c, uint64 *dims)
{
	if (c->derive > 0)
		return derive_dims(spec, c->derive - 1, dims);
	if (c->src != SAGG_SRC_ELEM)
		return false;
	*dims |= UINT64CONST(1) << c->slot;
	return true;
}

static bool
derive_dims(const SiftAggSpec *spec, int k, uint64 *dims)
{
	const SiftAggDerive *d = &spec->derive[k];
	SiftAggPgItem it;

	if (d->kind != SVD_PG_EXPR)
	{
		for (int c = 0; c < d->ncond; c++)
			if (!col_dims(spec, &d->cond[c], dims))
				return false;
		return col_dims(spec, &d->src, dims);
	}
	sift_agg_pgexpr_item(spec, d, &it);
	for (int c = 0; c < it.nin; c++)
		if (!col_dims(spec, &it.col[c], dims))
			return false;
	return true;
}

/* If FILTER clause fclause (1-based) is solely `elem_col IS NOT NULL`, return that element slot; else -1. */
int
sift_agg_dist_notnull_elem(const SiftAggSpec *spec, int fclause)
{
	SiftClause	cl;
	const SiftAggCol *col;

	if (fclause <= 0 || fclause > spec->nfilters)
		return -1;
	if (!sift_agg_clause_bind(CurrentMemoryContext, list_nth(spec->filter, fclause - 1), spec, &cl) ||
		cl.npred != 1 || cl.pred[0].op != SPO_NOT_NULL)
		return -1;
	col = &spec->fcol[cl.pred[0].vec];
	if (col->src != SAGG_SRC_ELEM || col->derive > 0 || col->slot < 0 || col->slot >= SIFT_AGG_XELEM_COLS)
		return -1;
	return col->slot;
}

/* True when FILTER clause f (0-based) is used only by COUNT(DISTINCT ...) and is solely `elem_col IS NOT NULL`. */
static bool
filter_dist_only_notnull(const SiftAggSpec *spec, int f)
{
	bool		used = false;

	if (sift_agg_dist_notnull_elem(spec, f + 1) < 0)
		return false;
	for (int j = 0; j < spec->naggs; j++)
	{
		if (spec->agg[j].fclause != f + 1)
			continue;
		if (spec->agg[j].kind != SAGG_COUNT_DISTINCT)
			return false;
		used = true;
	}
	return used;
}

/* Bit i: the clause of some FILTER (WHERE ..) reads fcol[i]; the others are columns of the WHERE of the rows */
static uint64
filter_cols(const SiftAggSpec *spec, bool skip_dist_nn)
{
	uint64		cols = 0;
	SiftClause	cl;

	for (int f = 0; f < spec->nfilters; f++)
	{
		const bool	bound = sift_agg_clause_bind(CurrentMemoryContext, list_nth(spec->filter, f), spec, &cl);

		if (skip_dist_nn && filter_dist_only_notnull(spec, f))
			continue;
		SIFT_INVARIANT(bound, "the FILTER clause %d of the aggregate scan of relation %u is not compiled", f, spec->relid);
		for (int p = 0; p < cl.npred; p++)
			cols |= UINT64CONST(1) << cl.pred[p].vec;
	}
	return cols;
}

/* The single SAGG_J_RANGE_SMALL period dimension of x, or -1 if none */
int
sift_agg_cells_range_dim(const SiftAggExt *x)
{
	if (x == NULL)
		return -1;
	for (int d = 0; d < x->ndims; d++)
		if (x->dim[d].mode == SAGG_J_RANGE_SMALL)
			return d;
	return -1;
}

/* Each dimension only filters the fact rows (equi/semi) or is a single period range join (<@) whose payload may be grouped by */
bool
sift_agg_cells_filter_dims(const SiftAggExt *x)
{
	bool		has_range = false;

	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];

		if (xd->first_row || xd->probed || xd->nkeys != 1 || xd->fsrc[0] != SAGG_SRC_ATTR || xd->kx[0] != 0 || x->on[d] != NIL)
			return false;
		if (xd->mode == SAGG_J_RANGE_SMALL)
		{
			if (has_range || xd->fatt[0] <= 0)
				return false;
			has_range = true;
		}
		else if ((xd->mode != SAGG_J_INNER_EQUI && xd->mode != SAGG_J_SEMI_EQUI) || xd->npay != 0)
			return false;
	}
	return true;
}

static bool
lookup_key_type_ok(Oid typid)
{
	typid = getBaseType(typid);
	return typid == INT2OID || typid == INT4OID || typid == INT8OID;
}

static bool
kdim_attr_type_ok(Oid typid)
{
	typid = getBaseType(typid);
	return lookup_key_type_ok(typid) || typid == TEXTOID || typid == VARCHAROID;
}

static bool
kdim_elem0_key_ok(const SiftAggXDim *xd, int k)
{
	return xd->kx[k] == 0 && xd->fsrc[k] == SAGG_SRC_ELEM && xd->fslot[k] == 0 &&
		getBaseType(xd->ftype[k]) == TEXTOID &&
		(getBaseType(xd->ktype[k]) == TEXTOID || getBaseType(xd->ktype[k]) == VARCHAROID);
}

static bool
kdim_attr_key_ok(const SiftAggXDim *xd, int k)
{
	return xd->kx[k] == 0 && xd->fsrc[k] == SAGG_SRC_ATTR && xd->fatt[k] > 0 &&
		kdim_attr_type_ok(xd->ftype[k]) && kdim_attr_type_ok(xd->ktype[k]);
}

static bool
filter_dims_f2(const SiftAggExt *x, int *ldim_out, int *kdim_out)
{
	bool		has_range = false;

	*ldim_out = -1;
	*kdim_out = -1;
	for (int d = 0; d < x->ndims; d++)
	{
		const SiftAggXDim *xd = &x->dim[d];

		if (xd->first_row || xd->probed || x->on[d] != NIL)
			return false;
		if (xd->mode == SAGG_J_LEFT_EQUI && xd->npay > 0 && xd->null_safe == 0)
		{
			if (*kdim_out >= 0)
				return false;
			if (xd->nkeys == 1)
			{
				if (!kdim_elem0_key_ok(xd, 0))
					return false;
			}
			else if (xd->nkeys == 2)
			{
				if (!((kdim_elem0_key_ok(xd, 0) && kdim_attr_key_ok(xd, 1)) ||
					  (kdim_elem0_key_ok(xd, 1) && kdim_attr_key_ok(xd, 0))))
					return false;
			}
			else
				return false;
			*kdim_out = d;
			continue;
		}
		if (xd->nkeys < 1 || xd->fsrc[0] != SAGG_SRC_ATTR || xd->kx[0] != 0)
			return false;
		if (xd->nkeys > 1)
		{
			if ((xd->mode != SAGG_J_INNER_EQUI && xd->mode != SAGG_J_SEMI_EQUI) ||
				xd->fatt[0] <= 0 || !lookup_key_type_ok(xd->ftype[0]))
				return false;
			for (int k = 1; k < xd->nkeys; k++)
				if (xd->fsrc[k] != SAGG_SRC_ATTR || xd->kx[k] != 0 ||
					xd->fatt[k] != xd->fatt[0] || xd->ftype[k] != xd->ftype[0] ||
					xd->ktype[k] != xd->ktype[0])
					return false;
		}
		if (xd->mode == SAGG_J_RANGE_SMALL)
		{
			if (has_range || xd->fatt[0] <= 0)
				return false;
			has_range = true;
		}
		else if (xd->mode == SAGG_J_INNER_EQUI && xd->npay > 0)
		{
			if (*ldim_out >= 0 || xd->fatt[0] <= 0 || !lookup_key_type_ok(xd->ftype[0]))
				return false;
			*ldim_out = d;
		}
		else if ((xd->mode != SAGG_J_INNER_EQUI && xd->mode != SAGG_J_SEMI_EQUI) || xd->npay != 0)
			return false;
	}
	return true;
}

typedef struct SafeSubPlanCtx
{
	List	   *own_params;
	bool		bad;
} SafeSubPlanCtx;

static bool
safe_subplan_walker(Node *n, SafeSubPlanCtx *c)
{
	if (n == NULL)
		return false;
	if (IsA(n, AlternativeSubPlan) || IsA(n, SubLink))
	{
		c->bad = true;
		return true;
	}
	if (IsA(n, SubPlan))
	{
		const SubPlan *sp = (const SubPlan *) n;
		List	   *saved;

		if (sp->subLinkType != ANY_SUBLINK || !sp->useHashTable || sp->testexpr == NULL ||
			sp->parParam != NIL || sp->args != NIL || sp->setParam != NIL ||
			agg_node_may_raise(sp->testexpr))
		{
			c->bad = true;
			return true;
		}
		saved = c->own_params;
		c->own_params = list_concat_copy(saved, sp->paramIds);
		expression_tree_walker(sp->testexpr, safe_subplan_walker, c);
		list_free(c->own_params);
		c->own_params = saved;
		return c->bad;
	}
	if (IsA(n, Param))
	{
		const Param *p = (const Param *) n;

		if (p->paramkind != PARAM_EXTERN &&
			!(p->paramkind == PARAM_EXEC && list_member_int(c->own_params, p->paramid)))
		{
			c->bad = true;
			return true;
		}
		return false;
	}
	return expression_tree_walker(n, safe_subplan_walker, c);
}

static Node *
strip_subplans_mutator(Node *n, void *ctx)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, SubPlan))
		return (Node *) makeBoolConst(true, false);
	return expression_tree_mutator(n, strip_subplans_mutator, ctx);
}

bool
sift_agg_cells_pgexpr_ok(const Node *e)
{
	SafeSubPlanCtx c = {0};
	Node	   *stripped;

	if (e == NULL || contain_volatile_functions((Node *) e))
		return false;
	if (!sift_agg_pgexpr_exec(e))
		return !agg_node_may_raise((Node *) e);
	safe_subplan_walker((Node *) e, &c);
	if (c.bad)
		return false;
	stripped = strip_subplans_mutator((Node *) e, NULL);
	return !agg_node_may_raise(stripped);
}

static bool
attr_key_ok(const SiftAggCol *k)
{
	const SiftAggClass cls = sift_agg_class(k->typid);

	return k->derive == 0 && k->src == SAGG_SRC_ATTR && k->attno > 0 && k->scale == 0 &&
		(k->jleaf == 0 || cls == SAGG_C_TEXT) && !k->jtype && !k->jsonb_cast && k->jmember == 0 && !k->jint &&
		!sift_agg_col_is_flag(k) && sift_agg_type_native(k->typid) &&
		(cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_TEXT);
}

bool
sift_agg_cells_attr_input_ok(const SiftAggCol *k)
{
	const SiftAggClass cls = sift_agg_class(k->typid);

	if (k->derive != 0 || k->src != SAGG_SRC_ATTR || k->attno <= 0 || k->scale != 0 ||
		k->jtype || k->jsonb_cast || k->jmember != 0 || k->jint || sift_agg_col_is_flag(k))
		return false;
	if (k->jleaf > 0)
		return k->typid == TEXTOID;
	return sift_agg_type_native(k->typid) &&
		(cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL || cls == SAGG_C_TEXT);
}

static bool
two_key_input(const SiftAggCol *col, uint32 lookup_dims, uint32 *key_lookup_dims)
{
	if (col->derive == 0 && col->src == SAGG_SRC_DIM && ((lookup_dims >> col->dim) & 1) &&
		col->slot >= 0 && col->slot < SIFT_STAR_MAX_PAY)
	{
		*key_lookup_dims |= UINT32_C(1) << col->dim;
		return true;
	}
	return sift_agg_cells_attr_input_ok(col);
}

bool
sift_agg_cells_jexpr_inputs_ok(const SiftAggSpec *spec, const Expr *je, uint32 lookup_dims, uint32 *key_lookup_dims)
{
	const SiftAggExt *x = spec->ext;
	List	   *vars;
	bool		ok = true;

	if (x == NULL || !sift_agg_cells_pgexpr_ok((const Node *) je))
		return false;
	vars = pull_var_clause((Node *) je, PVC_RECURSE_PLACEHOLDERS);
	if (vars == NIL)
		return false;
	foreach_ptr(Var, v, vars)
	{
		const SiftAggCol *rc;

		if (v->varno != SIFT_AGG_PGX_RELID || v->varlevelsup != 0 || v->varattno < 1 || v->varattno > x->nrcol)
		{
			ok = false;
			break;
		}
		rc = &x->rcol[v->varattno - 1];
		if (!two_key_input(rc, lookup_dims, key_lookup_dims))
		{
			ok = false;
			break;
		}
	}
	list_free(vars);
	return ok;
}

bool
sift_agg_cells_derive_inputs_ok(const SiftAggSpec *spec, int k, uint32 lookup_dims, uint32 *key_lookup_dims)
{
	const SiftAggDerive *d = &spec->derive[k];
	SiftAggPgItem it;

	if (d->kind != SVD_PG_EXPR)
		return false;
	sift_agg_pgexpr_item(spec, d, &it);
	if (it.nin == 0 || (!sift_agg_month_invariant_derive(spec, k) && !sift_agg_cells_pgexpr_ok((const Node *) it.expr)))
		return false;
	for (int c = 0; c < it.nin; c++)
	{
		const SiftAggCol *rc = &it.col[c];

		if (!two_key_input(rc, lookup_dims, key_lookup_dims))
			return false;
	}
	return true;
}

static bool
f2_input_ok(const SiftAggCol *rc, int ldim, int kdim, uint64 *dims)
{
	if (ldim >= 0 && rc->derive == 0 && rc->src == SAGG_SRC_DIM && rc->dim == ldim)
		return rc->slot >= 0 && rc->slot < SIFT_STAR_MAX_PAY;
	if (kdim >= 0 && rc->derive == 0 && rc->src == SAGG_SRC_DIM && rc->dim == kdim)
		return rc->slot >= 0 && rc->slot < SIFT_STAR_MAX_PAY;
	if (rc->derive == 0 && rc->src == SAGG_SRC_ELEM && rc->slot == 0 && getBaseType(rc->typid) == TEXTOID)
	{
		if (dims != NULL)
			*dims |= UINT64CONST(1) << 0;
		return true;
	}
	return sift_agg_cells_attr_input_ok(rc);
}

static bool
jexpr_f2_ok(const SiftAggSpec *spec, int jexpr_idx, int ldim, int kdim, uint64 *dims)
{
	const SiftAggExt *x = spec->ext;
	const Expr *je;
	List	   *vars;
	bool		ok = true;

	if (x == NULL || jexpr_idx < 0 || jexpr_idx >= list_length(x->jexpr))
		return false;
	je = (const Expr *) list_nth(x->jexpr, jexpr_idx);
	if (!sift_agg_cells_pgexpr_ok((const Node *) je))
		return false;
	vars = pull_var_clause((Node *) je, PVC_RECURSE_PLACEHOLDERS);
	if (vars == NIL)
		return false;
	foreach_ptr(Var, v, vars)
	{
		if (v->varno != SIFT_AGG_PGX_RELID || v->varlevelsup != 0 ||
			v->varattno < 1 || v->varattno > x->nrcol ||
			!f2_input_ok(&x->rcol[v->varattno - 1], ldim, kdim, dims))
		{
			ok = false;
			break;
		}
	}
	list_free(vars);
	return ok;
}

static bool
derive_f2_ok(const SiftAggSpec *spec, int k, int ldim, int kdim, uint64 *dims)
{
	const SiftAggDerive *d = &spec->derive[k];
	SiftAggPgItem it;

	if (d->kind != SVD_PG_EXPR)
		return false;
	sift_agg_pgexpr_item(spec, d, &it);
	if (it.nin == 0 || (!sift_agg_month_invariant_derive(spec, k) && !sift_agg_cells_pgexpr_ok((const Node *) it.expr)))
		return false;
	for (int c = 0; c < it.nin; c++)
		if (!f2_input_ok(&it.col[c], ldim, kdim, dims))
			return false;
	return true;
}

static bool
vqual_atom_ok(const Node *atom, int *attno, Oid *vartype)
{
	const OpExpr *op;
	const Node *lhs, *rhs, *vn = NULL, *kn = NULL;
	const Var  *v = NULL;
	const Const *c = NULL;
	Oid			opno = InvalidOid, family;
	int			strat;
	bool		ok = atom != NULL && IsA(atom, OpExpr) && list_length(((const OpExpr *) atom)->args) == 2;

	if (ok)
	{
		op = (const OpExpr *) atom;
		lhs = (const Node *) linitial(op->args);
		rhs = (const Node *) lsecond(op->args);
		opno = op->opno;
		vn = sift_strip_relabel_const(lhs);
		kn = rhs;
		if (vn == NULL || !IsA(vn, Var))
		{
			vn = sift_strip_relabel_const(rhs);
			kn = lhs;
			opno = get_commutator(opno);
		}
		ok = vn != NULL && IsA(vn, Var) && OidIsValid(opno) && kn != NULL && IsA(kn, Const);
	}
	if (ok)
	{
		v = (const Var *) vn;
		c = (const Const *) kn;
		ok = v->varno == SIFT_AGG_BQ_RELID && v->varlevelsup == 0 && v->varattno > 0 && !c->constisnull && c->consttype == v->vartype;
	}
	if (ok)
	{
		if (v->vartype == DATEOID)
		{
			const DateADT d = DatumGetDateADT(c->constvalue);

			ok = !DATE_NOT_FINITE(d) && d >= SIFT_DATEBIN_MONTH_DAY_MIN && d <= SIFT_DATEBIN_MONTH_DAY_MAX;
		}
		else if (v->vartype == TIMESTAMPOID || v->vartype == TIMESTAMPTZOID)
			ok = !TIMESTAMP_NOT_FINITE(DatumGetTimestamp(c->constvalue));
		else
			ok = false;
	}
	if (ok)
	{
		if (*attno == 0)
			*attno = v->varattno, *vartype = v->vartype;
		else
			ok = *attno == v->varattno && *vartype == v->vartype;
	}
	if (ok)
	{
		family = get_opclass_family(sift_default_btree_opclass(v->vartype));
		strat = get_op_opfamily_strategy(opno, family);
		ok = strat >= BTLessStrategyNumber && strat <= BTGreaterStrategyNumber;
	}
	return ok;
}

int
sift_agg_cells_vqual_absent_leaf(const Node *clause)
{
	const Node *arg = is_notclause(clause) ? (const Node *) get_notclausearg(clause) : NULL;
	const Var  *v = (const Var *) arg;

	if (arg != NULL && IsA(arg, Var) && v->varno == SIFT_AGG_BQ_RELID &&
		v->varlevelsup == 0 && sift_agg_vatt_is_presence(v->varattno))
		return v->varattno - SIFT_AGG_JPRES_VATT;
	return -1;
}

static bool
vqual_array_var_ok(const Var *v, Oid arr_type, Oid eq_opno)
{
	Oid			elem_type = InvalidOid;
	Oid			family = InvalidOid;
	bool		ok = v != NULL && v->varno == SIFT_AGG_BQ_RELID && v->varlevelsup == 0 && v->varattno > 0 &&
		OidIsValid(eq_opno);

	if (ok)
	{
		switch (v->vartype)
		{
			case INT2OID:
			case INT4OID:
			case INT8OID:
			case DATEOID:
			case TIMESTAMPOID:
			case TIMESTAMPTZOID:
			case BOOLOID:
			case TEXTOID:
			case VARCHAROID:
				break;
			default:
				ok = false;
				break;
		}
	}
	if (ok)
	{
		elem_type = get_element_type(arr_type);
		ok = OidIsValid(elem_type) &&
			(elem_type == v->vartype || sift_int_pair(v->vartype, elem_type) ||
			 (sift_agg_class(v->vartype) == SAGG_C_TEXT && sift_agg_class(elem_type) == SAGG_C_TEXT));
	}
	if (ok)
	{
		family = lookup_type_cache(v->vartype, TYPECACHE_BTREE_OPFAMILY)->btree_opf;
		ok = OidIsValid(family) && get_op_opfamily_strategy(eq_opno, family) == BTEqualStrategyNumber;
	}
	return ok;
}

static bool
vqual_param_array_ok(const Node *clause)
{
	const ScalarArrayOpExpr *sa = NULL;
	const Node *lhs = NULL;
	const Node *rhs = NULL;
	const Param *p = NULL;
	bool		ok = clause != NULL && IsA(clause, ScalarArrayOpExpr);

	if (ok)
	{
		sa = (const ScalarArrayOpExpr *) clause;
		ok = sa->useOr && list_length(sa->args) == 2 &&
			!contain_volatile_functions((Node *) clause) &&
			!contain_subplans((Node *) clause) &&
			!agg_node_may_raise((Node *) clause);
	}
	if (ok)
	{
		lhs = sift_strip_relabel_const((const Node *) linitial(sa->args));
		rhs = sift_strip_relabel_const((const Node *) lsecond(sa->args));
		ok = lhs != NULL && IsA(lhs, Var) && rhs != NULL && IsA(rhs, Param);
	}
	if (ok)
	{
		p = (const Param *) rhs;
		ok = p->paramkind == PARAM_EXEC && vqual_array_var_ok((const Var *) lhs, p->paramtype, sa->opno);
	}
	return ok;
}

static bool
vqual_excl_ok(const Node *clause)
{
	const ScalarArrayOpExpr *sa = IsA(clause, ScalarArrayOpExpr) ? (const ScalarArrayOpExpr *) clause : NULL;
	const Node *lhs = sa != NULL && !sa->useOr && list_length(sa->args) == 2 ?
		sift_strip_relabel_const((const Node *) linitial(sa->args)) : NULL;
	const Var  *v = lhs != NULL && IsA(lhs, Var) ? (const Var *) lhs : NULL;
	const Const *c = sa != NULL && v != NULL ? (const Const *) lsecond(sa->args) : NULL;
	bool		ok = c != NULL && IsA(c, Const) && !c->constisnull &&
		vqual_array_var_ok(v, c->consttype, get_negator(sa->opno));

	if (ok)
	{
		const ArrayType *arr = DatumGetArrayTypeP(c->constvalue);

		ok = ArrayGetNItems(ARR_NDIM(arr), ARR_DIMS(arr)) <= sift_limit(vexpr_in_elems, SIFT_VEXPR_MAX_IN_ELEMS) &&
			!array_contains_nulls((ArrayType *) arr);
	}
	return ok;
}

const Var *
sift_agg_cells_vqual_dict_var(const Node *clause)
{
	List	   *vars;
	const Var  *ref = NULL;

	if (clause == NULL || contain_volatile_functions((Node *) clause) ||
		contain_subplans((Node *) clause) || agg_node_may_raise((Node *) clause) ||
		exprType(clause) != BOOLOID)
		return NULL;
	vars = pull_var_clause((Node *) clause,
						   PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS);
	if (vars == NIL)
		return NULL;
	foreach_ptr(Node, n, vars)
	{
		const Var  *v;

		if (!IsA(n, Var))
		{
			list_free(vars);
			return NULL;
		}
		v = (const Var *) n;
		if (v->varattno <= 0 || v->varlevelsup != 0 || sift_agg_class(v->vartype) != SAGG_C_TEXT)
		{
			list_free(vars);
			return NULL;
		}
		if (ref == NULL)
			ref = v;
		else if (v->varno != ref->varno || v->varattno != ref->varattno || v->vartype != ref->vartype)
		{
			list_free(vars);
			return NULL;
		}
	}
	list_free(vars);
	return ref;
}

bool
sift_agg_cells_vqual_ok(const SiftAggSpec *spec, int rdim)
{
	int			attno = 0;
	Oid			vartype = InvalidOid;
	bool		ok = spec->vqual_prune_n == list_length(spec->vqual);

	if (!ok || spec->vqual == NIL)
		return ok;
	SIFT_LINEAR_WALK(vqual_w, list_length(spec->vqual));
	foreach_ptr(Node, clause, spec->vqual)
	{
		const BoolExpr *or_be = (const BoolExpr *) clause;

		SIFT_WALK_STEP(vqual_w);
		if (spec->naggs == 0 && sift_agg_cells_vqual_absent_leaf(clause) >= 0)
			continue;
		if (!spec->is_table && vqual_param_array_ok(clause))
			continue;
		if (!contain_volatile_functions(clause) && !contain_subplans(clause) && !agg_node_may_raise(clause) &&
			vqual_excl_ok(clause))
			continue;
		if (sift_agg_cells_vqual_dict_var(clause) != NULL)
			continue;
		ok = !contain_volatile_functions(clause) && !contain_subplans(clause) && !agg_node_may_raise(clause) &&
			is_orclause(clause) && or_be->args != NIL;
		for (ListCell *lc = ok ? list_head(or_be->args) : NULL; ok && lc != NULL; lc = lnext(or_be->args, lc))
		{
			const Node *arm = (const Node *) lfirst(lc);

			if (is_andclause(arm))
			{
				const BoolExpr *and_be = (const BoolExpr *) arm;

				ok = and_be->args != NIL;
				for (ListCell *ac = ok ? list_head(and_be->args) : NULL; ok && ac != NULL; ac = lnext(and_be->args, ac))
					ok = vqual_atom_ok((const Node *) lfirst(ac), &attno, &vartype);
			}
			else
				ok = vqual_atom_ok(arm, &attno, &vartype);
		}
		if (!ok)
			break;
	}
	return ok && (attno == 0 || rdim < 0 || vartype == spec->ext->dim[rdim].ftype[0]);
}

bool
sift_agg_cells_month_key_ok(const SiftAggSpec *spec, int key_idx)
{
	const SiftAggCol *k = &spec->key[key_idx];
	const SiftAggBin *bin = sift_agg_key_bin(spec, key_idx);

	return k->derive == 0 && k->src == SAGG_SRC_ATTR && k->attno > 0 &&
		k->scale == 0 && k->jleaf == 0 && !k->jtype && !k->jsonb_cast &&
		!k->jmember && !k->jint &&
		(k->typid == DATEOID || k->typid == TIMESTAMPOID || k->typid == TIMESTAMPTZOID) &&
		bin != NULL && bin->status == SDB_OK && bin->origin == 0 &&
		sift_calendar_stride_ok(bin->stride_us);
}

static bool
spec_ok(const SiftAggSpec *spec, bool allow_vqual, bool allow_month, int *ldim_out, int *kdim_out)
{
	const SiftAggExt *x = spec->ext;

	*ldim_out = -1;
	*kdim_out = -1;
	if (spec->nbins > (allow_month ? 1 : 0) || (!allow_month && spec->nfuncs != 0) || spec->text_queries != NIL || spec->jsonqual != NIL ||
		(!allow_vqual && spec->vqual != NIL) || spec->genref != NIL || spec->constant_groups ||
		spec->lock_k != 0 || spec->rows || spec->affine || spec->tid_range || spec->indexqual != NIL ||
		(spec->naggs == 0 && (!allow_month || spec->nkeys == 0)))
		return false;
	if (x == NULL || !x->unnest || x->elem.group_leaf < 0 || x->ntests != 0 || x->resid != NIL || x->elem.left || x->elem.semi ||
		sift_agg_elem_null_cast_raises(&x->elem, 1))
		return false;
	if (allow_month)
	{
		if (!filter_dims_f2(x, ldim_out, kdim_out) ||
			(*kdim_out >= 0 && x->elem.fn != SAGG_E_EACH && x->elem.fn != SAGG_E_EACH_TEXT) ||
			(x->jexpr == NIL && x->nrcol != 0) || list_length(x->jexpr) > SIFT_AGG_MAX_KEYS)
			return false;
	}
	else if (!sift_agg_cells_filter_dims(x) || x->nrcol != 0 || x->jexpr != NIL)
		return false;
	if (spec->vqual != NIL && !sift_agg_cells_vqual_ok(spec, sift_agg_cells_range_dim(x)))
		return false;
	for (int c = 0; c < x->elem.ncols; c++)
		if (x->elem.col_leaf[c] == SIFT_AGG_ORD_LEAF || x->elem.col_kind[c] || sift_agg_elem_int_bits(&x->elem, c) > 0)
			return false;
	for (int j = 0; j < spec->naggs; j++)
		if (!sift_agg_cells_agg_ok(spec, &spec->agg[j], allow_month))
			return false;
	return true;
}

/* A qual of the element or a derivation PostgreSQL evaluates may raise for some value: on the cells it would meet the values in another order than on the elements, and raise another error */
bool
sift_agg_cells_may_raise(const SiftAggSpec *spec)
{
	const int	rdim = spec->ext != NULL ? sift_agg_cells_range_dim(spec->ext) : -1;

	foreach_ptr(Node, q, spec->ext->elem_where)
		if (agg_node_may_raise(IsA(q, List) ? linitial((List *) q) : q))
			return true;
	for (int k = 0; k < spec->nderive; k++)
	{
		SiftAggPgItem it;

		if (spec->derive[k].kind != SVD_PG_EXPR)
			continue;
		if (sift_agg_month_expr_derive(spec, k, rdim, NULL, NULL, NULL, NULL) ||
			sift_agg_month_invariant_derive(spec, k))
			continue;
		sift_agg_pgexpr_item(spec, &spec->derive[k], &it);
		if (!sift_agg_cells_pgexpr_ok((const Node *) it.expr))
			return true;
	}
	if (spec->ext != NULL)
	{
		foreach_ptr(Expr, je, spec->ext->jexpr)
		{
			if (sift_agg_month_expr_jexpr(spec, foreach_current_index(je), rdim, true, NULL, NULL, NULL, NULL))
				continue;
			if (!sift_agg_cells_pgexpr_ok((const Node *) je))
				return true;
		}
	}
	return false;
}

uint64
sift_agg_elem_filter_only(const SiftAggSpec *spec, const SiftAggElemEval *ee)
{
	uint64		other = ee != NULL ? sift_agg_elem_eval_cols(ee) : 0,
				only = 0;

	for (int i = 0; i < spec->nkeys; i++)
		(void) col_dims(spec, &spec->key[i], &other);
	for (int k = 0; k < spec->nderive; k++)
		(void) derive_dims(spec, k, &other);
	if (spec->ext != NULL)
	{
		for (int i = 0; i < spec->ext->nrcol; i++)
			if (spec->ext->rcol[i].src == SAGG_SRC_ELEM && spec->ext->rcol[i].derive == 0)
				other |= UINT64CONST(1) << spec->ext->rcol[i].slot;
		for (int d = 0; d < spec->ext->ndims; d++)
			for (int k = 0; k < spec->ext->dim[d].nkeys; k++)
				if (spec->ext->dim[d].fsrc[k] == SAGG_SRC_ELEM)
					other |= UINT64CONST(1) << spec->ext->dim[d].fslot[k];
	}
	for (uint64 f = filter_cols(spec, false); f != 0; f &= f - 1)
	{
		const SiftAggCol *c = &spec->fcol[pg_rightmost_one_pos64(f)];

		if (c->derive > 0)
			(void) col_dims(spec, c, &other);
		else if (c->src == SAGG_SRC_ELEM)
			only |= UINT64CONST(1) << c->slot;
	}
	return only & ~other;
}

bool
sift_agg_elem_cells_ok_f2(const SiftAggSpec *spec, const SiftAggElemEval *ee, uint64 *dims, bool allow_vqual, bool allow_month)
{
	int			rdim,
				ldim = -1,
				kdim = -1;
	bool		has_month = false;
	bool		ok = true;
	bool		jexpr_ok[SIFT_AGG_MAX_KEYS] = {0};
	bool		derive_ok[SIFT_AGG_MAX_DERIVE] = {0};

	*dims = ee != NULL ? sift_agg_elem_eval_cols(ee) : 0;
	if (!spec_ok(spec, allow_vqual, allow_month, &ldim, &kdim) || sift_agg_cells_may_raise(spec))
		ok = false;
	rdim = ok ? sift_agg_cells_range_dim(spec->ext) : -1;
	if (ok && kdim >= 0)
		*dims |= UINT64CONST(1) << 0;
	for (int i = 0; ok && i < spec->nkeys; i++)
	{
		const SiftAggCol *k = &spec->key[i];

		if (rdim >= 0 && k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == rdim &&
			k->scale == 0 && sift_agg_type_native(k->typid) && !sift_agg_key_generic(spec, k) &&
			sift_agg_key_bin(spec, i) == NULL)
			continue;
		if (allow_month && ldim >= 0 && k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == ldim &&
			(k->scale == 0 || k->scale == SIFT_AGG_SCALE_DATUM) && sift_agg_key_bin(spec, i) == NULL)
			continue;
		if (allow_month && kdim >= 0 && k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == kdim &&
			(k->scale == 0 || k->scale == SIFT_AGG_SCALE_DATUM) && sift_agg_key_bin(spec, i) == NULL)
			continue;
		if (allow_month && k->derive == 0 && k->src == SAGG_SRC_DIM && k->dim == SIFT_AGG_JOINED_DIM &&
			sift_agg_key_bin(spec, i) == NULL)
		{
			if (k->slot < 0 || k->slot >= list_length(spec->ext->jexpr))
				ok = false;
			else if (sift_agg_month_expr_jexpr(spec, k->slot, rdim, true, NULL, NULL, NULL, NULL))
			{
				if (has_month)
					ok = false;
				has_month = true;
				jexpr_ok[k->slot] = true;
			}
			else if (jexpr_f2_ok(spec, k->slot, ldim, kdim, dims))
				jexpr_ok[k->slot] = true;
			else
				ok = false;
			continue;
		}
		if (allow_month && sift_agg_cells_month_key_ok(spec, i))
		{
			if (has_month)
				ok = false;
			has_month = true;
			continue;
		}
		if (allow_month && k->derive > 0 && sift_agg_key_bin(spec, i) == NULL &&
			sift_agg_month_expr_derive(spec, k->derive - 1, rdim, NULL, NULL, NULL, NULL))
		{
			if (has_month)
				ok = false;
			has_month = true;
			derive_ok[k->derive - 1] = true;
			continue;
		}
		if (allow_month && attr_key_ok(k) && sift_agg_key_bin(spec, i) == NULL)
			continue;
		if (allow_month && k->derive > 0 && sift_agg_key_bin(spec, i) == NULL &&
			derive_f2_ok(spec, k->derive - 1, ldim, kdim, dims))
		{
			derive_ok[k->derive - 1] = true;
			continue;
		}
		if (!col_dims(spec, k, dims))
			ok = false;
	}
	for (int j = 0; ok && spec->ext != NULL && j < list_length(spec->ext->jexpr); j++)
		if (!jexpr_ok[j])
			ok = false;
	for (uint64 f = ok ? filter_cols(spec, allow_month) : 0; ok && f != 0; f &= f - 1)
		if (!col_dims(spec, &spec->fcol[pg_rightmost_one_pos64(f)], dims))
			ok = false;
	for (int k = 0; ok && k < spec->nderive; k++)
		if (!derive_ok[k] && !derive_dims(spec, k, dims))
			ok = false;
	return ok && (!allow_month || spec->nbins == 0 || has_month);
}

bool
sift_agg_elem_cells_ok(const SiftAggSpec *spec, const SiftAggElemEval *ee, uint64 *dims)
{
	if (!sift_agg_elem_cells_ok_f2(spec, ee, dims, false, false))
		return false;
	return true;
}
