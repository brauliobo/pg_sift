/*
 * agg/scope/dim_compose.c - planner support for low-cardinality scope dimensions (INT, DICT,
 * KEY_EXISTS, ARR_FLAGS), multi-column rollups, and small-dimension join composition
 * (`facts JOIN pairs JOIN dims ON dims.pk = facts.fk`).
 */
/* check-memory: allow-allocs planner-context allocations bounded by query clauses and dim joins */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_opfamily_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/jsonb.h"
#include "utils/jsonpath.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/engine.h"
#include "agg/jsonpath.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "agg/scope/scope.h"
#include "col/api/rel.h"

#define SIFT_SCOPE_DIM_JOIN_PLAN_ROWS 1024.0

static bool
is_int_oid(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

static bool
init_agg_rel(const ScopePlan *p, SiftAggRel *rel, SiftStoreSchema *sch)
{
	*rel = (SiftAggRel) {
		.relid = p->fact->relid,
		.reloid = p->spec.relid,
		.index = p->index,
		.ops = p->ops,
		.numeric_paths = true
	};
	if (p->ops == NULL || p->ops->jsonb == NULL || !p->ops->jsonb->exact_values)
		return false;
	rel->int_casts = p->ops->jsonb->int_casts;
	if (p->index != NULL)
		rel->colrel = sift_col_rel(p->irel);
	else if (p->ops->schema(p->spec.relid, true, sch))
		rel->table = sch;
	else
		return false;
	return true;
}

static int
find_layout_dim(const ScopePlan *p, int col, int path, SiftScopeLayoutDimKind kind)
{
	for (int d = 0; d < p->layout.ndims; d++)
		if (p->layout.dims[d].col == col && p->layout.dims[d].path == path && p->layout.dims[d].kind == kind)
			return d;
	return -1;
}

bool
sift_agg_scope_add_dim_filter(ScopePlan *p, ScopeDimFilter flt)
{
	if (p->spec.ndim_filters >= SCOPE_DIM_FILTERS_MAX)
		return false;
	p->spec.dim_filters[p->spec.ndim_filters++] = flt;
	p->spec.dim_mask |= UINT32_C(1) << flt.dim;
	return true;
}

static int
add_dim_str(ScopePlan *p, const char *s)
{
	int			idx = 0;

	foreach_node(String, item, p->spec.dim_strs)
	{
		if (strcmp(strVal(item), s) == 0)
			return idx;
		idx++;
	}
	p->spec.dim_strs = lappend(p->spec.dim_strs, makeString(pstrdup(s)));
	return idx;
}

static bool
const_int_or_bool(const Const *c, int64 *out)
{
	if (c->constisnull)
		return false;
	switch (c->consttype)
	{
		case BOOLOID:
			*out = DatumGetBool(c->constvalue) ? 1 : 0;
			return true;
		case INT2OID:
			*out = DatumGetInt16(c->constvalue);
			return true;
		case INT4OID:
			*out = DatumGetInt32(c->constvalue);
			return true;
		case INT8OID:
			*out = DatumGetInt64(c->constvalue);
			return true;
		default:
			return false;
	}
}

/* Match a dim expression: plain INT/BOOL/TEXT/VARCHAR Var or shredded JSONB ->> TEXT scalar */
int
sift_agg_scope_scalar_dim(const ScopePlan *p, const Node *n, SiftScopeLayoutDimKind *kind_out)
{
	const Node *bare = sift_agg_strip_relabel((Node *) n);

	if (IsA(bare, Var))
	{
		const Var  *v = (const Var *) bare;
		const int	col = sift_agg_scope_index_col(p, v);

		if (col < 1)
			return -1;
		if (is_int_oid(v->vartype) || v->vartype == BOOLOID)
		{
			const int	d = find_layout_dim(p, col, 0, SIFT_SLDIM_INT);

			if (d >= 0)
				*kind_out = SIFT_SLDIM_INT;
			return d;
		}
		if (v->vartype == TEXTOID || v->vartype == VARCHAROID)
		{
			const int	d = find_layout_dim(p, col, 0, SIFT_SLDIM_DICT);

			if (d >= 0)
				*kind_out = SIFT_SLDIM_DICT;
			return d;
		}
		return -1;
	}
	{
		SiftAggRel	rel;
		SiftStoreSchema sch;
		SiftAggCol	jc;

		if (!init_agg_rel(p, &rel, &sch))
			return -1;
		if (!sift_agg_json_read(&rel, (const Expr *) bare, &jc) || jc.typid != TEXTOID)
			return -1;
		{
			const int	d = find_layout_dim(p, jc.attno, jc.jleaf, SIFT_SLDIM_DICT);

			if (d >= 0)
				*kind_out = SIFT_SLDIM_DICT;
			return d;
		}
	}
}

/* Parse jsonb_path_exists(f.arr, '$[*] ? (@.field == "val")') or @? into (dim, bit) */
static bool
match_arr_flag_call(const ScopePlan *p, const Node *n, int *dim_out, int *bit_out)
{
	Oid			fid = InvalidOid;
	List	   *args = NIL;
	const Node *doc;
	const Node *path_arg;
	const JsonPath *jp;
	const Jsonb *vars = NULL;
	JsonPathItem root, any, filt, cmp, lhs, rhs, cur;
	char	   *arr_key = NULL;
	char	   *fld;
	Lit			lit;
	int			col;
	SiftAggRel	rel;
	SiftStoreSchema sch;
	const SiftColSchema *schema;

	if (IsA(n, FuncExpr))
	{
		fid = ((const FuncExpr *) n)->funcid;
		args = ((const FuncExpr *) n)->args;
	}
	else if (IsA(n, OpExpr))
	{
		fid = get_opcode(((const OpExpr *) n)->opno);
		args = ((const OpExpr *) n)->args;
	}
	if (fid == F_JSONB_PATH_EXISTS)
	{
		bool		vok = true;

		if (list_length(args) != 2 && list_length(args) != 4)
			return false;
		if (list_length(args) == 4)
		{
			const Node *silent = sift_agg_strip_relabel(lfourth(args));

			vars = jsonpath_vars(lthird(args), &vok);
			if (!vok || !IsA(silent, Const) || ((const Const *) silent)->constisnull || DatumGetBool(((const Const *) silent)->constvalue))
				return false;
		}
	}
	else if (fid == F_JSONB_PATH_EXISTS_OPR)
	{
		if (list_length(args) != 2)
			return false;
	}
	else
		return false;

	doc = sift_agg_strip_relabel(linitial(args));
	path_arg = sift_agg_strip_relabel(lsecond(args));
	if (!IsA(doc, Var) || !IsA(path_arg, Const) || ((const Const *) path_arg)->constisnull)
		return false;
	col = sift_agg_scope_index_col(p, (const Var *) doc);
	if (col < 1)
		return false;
	jp = DatumGetJsonPathP(((const Const *) path_arg)->constvalue);
	if ((jp->header & JSONPATH_LAX) == 0)
		return false;
	jspInit(&root, unconstify(JsonPath *, jp));
	if (root.type != jpiRoot || !jspGetNext(&root, &any))
		return false;
	if (any.type == jpiKey)
	{
		int32		klen;
		char	   *ks = jspGetString(&any, &klen);

		arr_key = pnstrdup(ks, klen);
		cur = any;
		if (!jspGetNext(&cur, &any))
			return false;
	}
	if (any.type != jpiAnyArray || !jspGetNext(&any, &filt) || filt.type != jpiFilter)
		return false;
	/* Must have no further path steps after the filter */
	if (jspGetNext(&filt, &cur))
		return false;
	jspGetArg(&filt, &cmp);
	if (cmp.type != jpiEqual)
		return false;
	jspGetLeftArg(&cmp, &lhs);
	jspGetRightArg(&cmp, &rhs);
	if ((fld = jsonpath_key(&lhs)) != NULL && jsonpath_lit(&rhs, vars, &lit))
		;
	else if ((fld = jsonpath_key(&rhs)) != NULL && jsonpath_lit(&lhs, vars, &lit))
		;
	else
		return false;
	if (lit.kind != 's')
		return false;

	if (!init_agg_rel(p, &rel, &sch))
		return false;
	schema = sift_agg_rel_leaves(&rel);
	for (int d = 0; d < p->layout.ndims; d++)
	{
		const SiftScopeLayoutDim *ld = &p->layout.dims[d];
		const SiftColDef *cd;
		const SiftColDef *pd;
		const char *dot;
		const char *pdot;

		if (ld->kind != SIFT_SLDIM_ARR_FLAGS || ld->col != col || ld->path < 1)
			continue;
		cd = &schema->cols[ld->path - 1];
		if (cd->parent < 0 || cd->path == NULL)
			continue;
		pd = &schema->cols[cd->parent];
		pdot = pd->path != NULL ? strchr(pd->path, '.') : NULL;
		if (arr_key == NULL)
		{
			if (pdot != NULL)
				continue;
		}
		else
		{
			const size_t alen = strlen(arr_key);

			if (pdot == NULL || strncmp(pdot + 1, arr_key, alen) != 0 || strcmp(pdot + 1 + alen, "[]") != 0)
				continue;
		}
		dot = strrchr(cd->path, '.');
		if (strcmp(dot != NULL ? dot + 1 : cd->path, fld) != 0)
			continue;
		for (uint8 b = 0; b < ld->nflags; b++)
			if ((int) strlen(ld->flags[b]) == lit.len && memcmp(ld->flags[b], lit.s, lit.len) == 0)
			{
				*dim_out = d;
				*bit_out = b;
				return true;
			}
	}
	return false;
}

bool
sift_agg_scope_compile_arr_filter(ScopePlan *p, const Node *filter, int *fclause_out)
{
	int			d = -1, bit = -1;
	uint8		neg = 0;
	const Node *inner = filter;

	if (IsA(inner, BoolExpr) && ((const BoolExpr *) inner)->boolop == NOT_EXPR && list_length(((const BoolExpr *) inner)->args) == 1)
	{
		neg = 1;
		inner = linitial(((const BoolExpr *) inner)->args);
	}
	if (!match_arr_flag_call(p, inner, &d, &bit))
		return false;
	p->spec.dim_mask |= UINT32_C(1) << d;
	*fclause_out = SCOPE_FCLAUSE_ARR_FLAG | (d << 4) | (neg ? 8 : 0) | bit;
	return true;
}

static bool
match_key_exists_dim(const ScopePlan *p, const Node *n, int *dim_out)
{
	const OpExpr *op;
	const Node *doc,
			   *key;
	int			col,
				leaf,
				d;
	char	   *kstr;

	if (!IsA(n, OpExpr))
		return false;
	op = (const OpExpr *) n;
	if (get_opcode(op->opno) != F_JSONB_EXISTS || list_length(op->args) != 2 ||
		p->ops == NULL || p->ops->jsonb == NULL || p->ops->jsonb->key_leaf == NULL)
		return false;
	doc = sift_agg_strip_relabel(linitial(op->args));
	key = sift_agg_strip_relabel(lsecond(op->args));
	if (!IsA(doc, Var) || !IsA(key, Const) || ((const Const *) key)->constisnull || ((const Const *) key)->consttype != TEXTOID)
		return false;
	col = sift_agg_scope_index_col(p, (const Var *) doc);
	if (col < 1)
		return false;
	kstr = TextDatumGetCString(((const Const *) key)->constvalue);
	leaf = p->ops->jsonb->key_leaf(p->spec.relid, p->spec.is_table, col, list_make1(makeString(kstr)));
	if (leaf < 0)
		return false;
	d = find_layout_dim(p, col, leaf + 1, SIFT_SLDIM_KEY_EXISTS);
	if (d < 0)
		return false;
	*dim_out = d;
	return true;
}

/* Map FILTER (WHERE <scalar dim predicate>) onto a cube cell filter encoded in fclause */
bool
sift_agg_scope_compile_dim_filter(ScopePlan *p, const Node *filter, int *fclause_out)
{
	const Node *clause = sift_agg_strip_relabel((Node *) filter);
	SiftScopeLayoutDimKind kind;
	int			d;

	if (p->ndim_rels > 0 && sift_agg_scope_compile_dim_join_filter(p, filter, fclause_out))
		return true;
	if (IsA(clause, NullTest))
	{
		const NullTest *nt = (const NullTest *) clause;

		if (nt->argisrow || (d = sift_agg_scope_scalar_dim(p, (const Node *) nt->arg, &kind)) < 0)
			return false;
		p->spec.dim_mask |= UINT32_C(1) << d;
		*fclause_out = SCOPE_FCLAUSE_DIM_MAKE(SCOPE_FCLAUSE_DIM_NULL, d, nt->nulltesttype == IS_NOT_NULL ? 1 : 0, 0);
		return true;
	}
	if (IsA(clause, Var) && ((const Var *) clause)->vartype == BOOLOID)
	{
		const int	col = sift_agg_scope_index_col(p, (const Var *) clause);

		if (col < 1 || (d = find_layout_dim(p, col, 0, SIFT_SLDIM_INT)) < 0)
			return false;
		p->spec.dim_mask |= UINT32_C(1) << d;
		*fclause_out = SCOPE_FCLAUSE_DIM_MAKE(SCOPE_FCLAUSE_DIM_EQ_INT, d, 0, add_dim_str(p, "1"));
		return true;
	}
	if (IsA(clause, BoolExpr) && ((const BoolExpr *) clause)->boolop == NOT_EXPR && list_length(((const BoolExpr *) clause)->args) == 1)
	{
		const Node *arg = sift_agg_strip_relabel(linitial(((const BoolExpr *) clause)->args));

		if (IsA(arg, Var) && ((const Var *) arg)->vartype == BOOLOID)
		{
			const int	col = sift_agg_scope_index_col(p, (const Var *) arg);

			if (col < 1 || (d = find_layout_dim(p, col, 0, SIFT_SLDIM_INT)) < 0)
				return false;
			p->spec.dim_mask |= UINT32_C(1) << d;
			*fclause_out = SCOPE_FCLAUSE_DIM_MAKE(SCOPE_FCLAUSE_DIM_EQ_INT, d, 0, add_dim_str(p, "0"));
			return true;
		}
		if (match_key_exists_dim(p, arg, &d))
		{
			p->spec.dim_mask |= UINT32_C(1) << d;
			*fclause_out = SCOPE_FCLAUSE_DIM_MAKE(SCOPE_FCLAUSE_DIM_KEY_EX, d, 1, 0);
			return true;
		}
		return false;
	}
	if (match_key_exists_dim(p, clause, &d))
	{
		p->spec.dim_mask |= UINT32_C(1) << d;
		*fclause_out = SCOPE_FCLAUSE_DIM_MAKE(SCOPE_FCLAUSE_DIM_KEY_EX, d, 0, 0);
		return true;
	}
	if (IsA(clause, OpExpr) && list_length(((const OpExpr *) clause)->args) == 2)
	{
		const OpExpr *op = (const OpExpr *) clause;
		const Node *l = sift_agg_strip_relabel(linitial(op->args));
		const Node *r = sift_agg_strip_relabel(lsecond(op->args));
		const int	st = agg_op_strategy(op->opno, exprType(IsA(l, Const) ? r : l));
		const uint8 neg = st == AGG_OP_NE;

		if (st != BTEqualStrategyNumber && st != AGG_OP_NE)
			return false;
		if (IsA(l, Const) && !IsA(r, Const))
		{
			const Node *t = l;

			l = r;
			r = t;
		}
		if (!IsA(r, Const) || ((const Const *) r)->constisnull || (d = sift_agg_scope_scalar_dim(p, l, &kind)) < 0)
			return false;
		if (kind == SIFT_SLDIM_INT)
		{
			int64		iv;
			char		buf[32];

			if (!const_int_or_bool((const Const *) r, &iv))
				return false;
			snprintf(buf, sizeof(buf), INT64_FORMAT, iv);
			p->spec.dim_mask |= UINT32_C(1) << d;
			*fclause_out = SCOPE_FCLAUSE_DIM_MAKE(SCOPE_FCLAUSE_DIM_EQ_INT, d, neg, add_dim_str(p, buf));
			return true;
		}
		if (kind == SIFT_SLDIM_DICT)
		{
			const Const *c = (const Const *) r;
			char	   *str;

			if (c->consttype != TEXTOID || (OidIsValid(op->inputcollid) && !get_collation_isdeterministic(op->inputcollid)))
				return false;
			str = TextDatumGetCString(c->constvalue);
			p->spec.dim_mask |= UINT32_C(1) << d;
			*fclause_out = SCOPE_FCLAUSE_DIM_MAKE(SCOPE_FCLAUSE_DIM_EQ_STR, d, neg, add_dim_str(p, str));
			return true;
		}
	}
	return false;
}

bool
sift_agg_scope_compile_dim_out_group(ScopePlan *p, Node *g)
{
	const Node *bare = sift_agg_strip_relabel(g);
	const Var  *v;

	if (p->spec.group_dim >= 0 || !IsA(bare, Var))
		return false;
	v = (const Var *) bare;
	for (int k = 0; k < p->ndim_rels; k++)
	{
		if (v->varno == p->dim_rels[k]->relid && v->varlevelsup == 0)
		{
			Var			fv = {.xpr.type = T_Var,.varno = p->fact->relid,.varattno = p->dim_fk_att[k]};
			const int	col = sift_agg_scope_index_col(p, &fv);
			const int	d = col > 0 ? find_layout_dim(p, col, 0, SIFT_SLDIM_INT) : -1;

			if (d < 0)
				return false;
			p->spec.group_dim = d;
			p->spec.group_dim_type = exprType(g);
			p->spec.dim_mask |= UINT32_C(1) << d;
			p->dim_group_expr = (Expr *) g;
			return true;
		}
	}
	return false;
}

bool
sift_agg_scope_compile_dim_group(ScopePlan *p, Node *g)
{
	SiftScopeLayoutDimKind kind;
	int			d;

	if (p->spec.group_dim >= 0 || !agg_coll_det(exprCollation(g)))
		return false;
	d = sift_agg_scope_scalar_dim(p, g, &kind);
	if (d < 0)
		return false;
	p->spec.group_dim = d;
	p->spec.group_dim_type = exprType(g);
	p->spec.dim_mask |= UINT32_C(1) << d;
	p->dim_group_expr = (Expr *) g;
	return true;
}

bool
sift_agg_scope_is_dim_col(const ScopePlan *p, int col)
{
	for (int d = 0; d < p->layout.ndims; d++)
		if (p->layout.dims[d].col == col && p->layout.dims[d].path == 0)
			return true;
	return false;
}

static bool
compile_key_exists_expr(ScopePlan *p, const Node *n, uint8 neg)
{
	const OpExpr *op;
	const Node *doc;
	const Node *key;
	int			col, leaf, d;
	char	   *kstr;

	if (!IsA(n, OpExpr))
		return false;
	op = (const OpExpr *) n;
	if (get_opcode(op->opno) != F_JSONB_EXISTS || list_length(op->args) != 2 || p->ops == NULL || p->ops->jsonb == NULL || p->ops->jsonb->key_leaf == NULL)
		return false;
	doc = sift_agg_strip_relabel(linitial(op->args));
	key = sift_agg_strip_relabel(lsecond(op->args));
	if (!IsA(doc, Var) || !IsA(key, Const) || ((const Const *) key)->constisnull || ((const Const *) key)->consttype != TEXTOID)
		return false;
	col = sift_agg_scope_index_col(p, (const Var *) doc);
	if (col < 1)
		return false;
	kstr = TextDatumGetCString(((const Const *) key)->constvalue);
	leaf = p->ops->jsonb->key_leaf(p->spec.relid, p->spec.is_table, col, list_make1(makeString(kstr)));
	if (leaf < 0)
		return false;
	d = find_layout_dim(p, col, leaf + 1, SIFT_SLDIM_KEY_EXISTS);
	if (d < 0)
		return false;
	return sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {.dim = d,.op = SDFLT_KEY_EXISTS,.neg = neg,.ival = 1});
}

bool
sift_agg_scope_compile_dim_qual(ScopePlan *p, Expr *clause)
{
	if (IsA(clause, NullTest))
	{
		const NullTest *nt = (const NullTest *) clause;
		SiftScopeLayoutDimKind kind;
		int			d;

		if (nt->argisrow)
			return false;
		d = sift_agg_scope_scalar_dim(p, (const Node *) nt->arg, &kind);
		if (d < 0)
			return false;
		return sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {
			.dim = d,
			.op = nt->nulltesttype == IS_NULL ? SDFLT_IS_NULL : SDFLT_IS_NOT_NULL
		});
	}
	if (IsA(clause, Var) && ((Var *) clause)->vartype == BOOLOID)
	{
		const int	col = sift_agg_scope_index_col(p, (const Var *) clause);
		const int	d = col > 0 ? find_layout_dim(p, col, 0, SIFT_SLDIM_INT) : -1;

		if (d >= 0)
			return sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {.dim = d,.op = SDFLT_EQ_INT,.ival = 1});
		return false;
	}
	if (IsA(clause, BoolExpr) && ((BoolExpr *) clause)->boolop == NOT_EXPR && list_length(((BoolExpr *) clause)->args) == 1)
	{
		const Node *arg = linitial(((BoolExpr *) clause)->args);
		int			d, bit;

		if (IsA(arg, Var) && ((const Var *) arg)->vartype == BOOLOID)
		{
			const int	col = sift_agg_scope_index_col(p, (const Var *) arg);

			d = col > 0 ? find_layout_dim(p, col, 0, SIFT_SLDIM_INT) : -1;
			if (d >= 0)
				return sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {.dim = d,.op = SDFLT_EQ_INT,.ival = 0});
			return false;
		}
		if (compile_key_exists_expr(p, arg, 1))
			return true;
		if (match_arr_flag_call(p, arg, &d, &bit))
			return sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {.dim = d,.op = SDFLT_ARR_FLAG_HAS,.neg = 1,.ival = INT64_C(1) << bit});
		return false;
	}
	if (IsA(clause, FuncExpr))
	{
		int			d, bit;

		if (match_arr_flag_call(p, (const Node *) clause, &d, &bit))
			return sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {.dim = d,.op = SDFLT_ARR_FLAG_HAS,.ival = INT64_C(1) << bit});
		return false;
	}
	if (IsA(clause, ScalarArrayOpExpr))
		return sift_agg_scope_compile_dim_set(p, (const ScalarArrayOpExpr *) clause);
	if (IsA(clause, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) clause;
		const Node *l, *r;
		SiftScopeLayoutDimKind kind;
		int			d, bit, st;

		if (compile_key_exists_expr(p, (const Node *) clause, 0))
			return true;
		if (match_arr_flag_call(p, (const Node *) clause, &d, &bit))
			return sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {.dim = d,.op = SDFLT_ARR_FLAG_HAS,.ival = INT64_C(1) << bit});
		if (list_length(op->args) != 2)
			return false;
		l = sift_agg_strip_relabel(linitial(op->args));
		r = sift_agg_strip_relabel(lsecond(op->args));
		st = agg_op_strategy(op->opno, exprType(IsA(l, Const) ? r : l));
		if (st != BTEqualStrategyNumber && st != AGG_OP_NE)
			return false;
		if (IsA(l, Const) && !IsA(r, Const))
		{
			const Node *t = l;

			l = r;
			r = t;
		}
		if (!IsA(r, Const) || ((const Const *) r)->constisnull)
			return false;
		d = sift_agg_scope_scalar_dim(p, l, &kind);
		if (d < 0)
			return false;
		if (kind == SIFT_SLDIM_INT)
		{
			int64		iv;

			if (!const_int_or_bool((const Const *) r, &iv))
				return false;
			return sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {.dim = d,.op = SDFLT_EQ_INT,.neg = st == AGG_OP_NE,.ival = iv});
		}
		if (kind == SIFT_SLDIM_DICT)
		{
			const Const *c = (const Const *) r;
			char	   *str;

			if (c->consttype != TEXTOID || (OidIsValid(op->inputcollid) && !get_collation_isdeterministic(op->inputcollid)))
				return false;
			str = TextDatumGetCString(c->constvalue);
			return sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {.dim = d,.op = SDFLT_EQ_STR,.neg = st == AGG_OP_NE,.str_idx = add_dim_str(p, str)});
		}
	}
	return false;
}

bool
sift_agg_scope_compile_dim_joins(ScopePlan *p)
{
	p->spec.ndim_joins = 0;
	for (int k = 0; k < SCOPE_DIM_JOINS_MAX; k++)
		p->dim_filter_exprs[k] = NIL;
	for (int k = 0; k < p->ndim_rels; k++)
	{
		Var			fv = {.xpr.type = T_Var,.varno = p->fact->relid,.varattno = p->dim_fk_att[k]};
		const int	col = sift_agg_scope_index_col(p, &fv);
		const int	d = col > 0 ? find_layout_dim(p, col, 0, SIFT_SLDIM_INT) : -1;

		if (d < 0)
			return false;
		if (!sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {.dim = d,.op = SDFLT_JOIN_KEYS,.ival = k}))
			return false;
	}
	p->spec.ndim_joins = p->ndim_rels;
	return true;
}

List *
sift_agg_scope_dim_join_paths(ScopePlan *p)
{
	List	   *paths = NIL;
	const Var  *out_v = (p->dim_group_expr != NULL && IsA(sift_agg_strip_relabel((Node *) p->dim_group_expr), Var)) ?
						(const Var *) sift_agg_strip_relabel((Node *) p->dim_group_expr) : NULL;

	for (int k = 0; k < p->ndim_rels; k++)
	{
		RelOptInfo *dr = p->dim_rels[k];
		Var		   *v = makeVar(dr->relid, p->dim_pk_att[k], p->dim_pk_type[k], -1, InvalidOid, 0);
		PathTarget *pt = create_empty_pathtarget();
		Path	   *proj;

		add_column_to_pathtarget(pt, (Expr *) v, 0);
		if (out_v != NULL && out_v->varno == dr->relid)
			add_column_to_pathtarget(pt, copyObject(p->dim_group_expr), 0);
		foreach_ptr(Expr, fe, p->dim_filter_exprs[k])
			add_column_to_pathtarget(pt, copyObject(fe), 0);
		set_pathtarget_cost_width(p->root, pt);
		proj = (Path *) create_projection_path(p->root, dr, dr->cheapest_total_path, pt);
		paths = lappend(paths, proj);
	}
	return paths;
}

bool
sift_agg_scope_finalize_dims(ScopePlan *p)
{
	const int	nb = pg_popcount32(p->spec.dim_mask);

	if (nb == 0)
	{
		p->spec.has_dim_usage = false;
		p->spec.use_rollup = -1;
		return true;
	}
	if (p->leaf != NULL)
		return false;
	if (p->spec.by_month && p->month_expr != NULL && sift_agg_scope_expr_grain((const Node *) p->month_expr) == SCOPE_GRAIN_DAY)
		return false;
	for (int j = 0; j < p->spec.naggs; j++)
	{
		const SiftAggCall *a = &p->spec.agg[j];

		if (a->kind == SAGG_MIN || a->kind == SAGG_MAX)
			return false;
		if (a->fclause > 0 && !(a->fclause & (SCOPE_FCLAUSE_ARR_FLAG | SCOPE_FCLAUSE_DIM_TAG_MASK)))
			return false;
	}
	p->spec.has_dim_usage = true;
	if (nb == 1)
	{
		p->spec.use_rollup = -1;
		return true;
	}
	for (int r = 0; r < p->layout.nrollups; r++)
	{
		uint32		rmask = 0;

		for (uint8 i = 0; i < p->layout.rollups[r].nd; i++)
			rmask |= UINT32_C(1) << p->layout.rollups[r].dim[i];
		if ((rmask & p->spec.dim_mask) == p->spec.dim_mask)
		{
			p->spec.use_rollup = r;
			return true;
		}
	}
	return false;
}

bool
sift_agg_scope_ec_equality(const EquivalenceClass *ec, Oid type)
{
	const Oid	opfamily = lookup_type_cache(type, TYPECACHE_BTREE_OPFAMILY)->btree_opf;

	return !ec->ec_broken && OidIsValid(opfamily) && list_member_oid(ec->ec_opfamilies, opfamily) &&
		(!OidIsValid(ec->ec_collation) || get_collation_isdeterministic(ec->ec_collation));
}

bool
sift_agg_scope_unique_col(const RelOptInfo *drel, AttrNumber pk_att, const EquivalenceClass *ec)
{
	foreach_node(IndexOptInfo, ix, drel->indexlist)
		if (ix->unique && ix->immediate && !ix->hypothetical && ix->indpred == NIL && ix->nkeycolumns == 1 && ix->indexkeys[0] == pk_att &&
			list_member_oid(ec->ec_opfamilies, ix->opfamily[0]))
			return true;
	return false;
}

List *
sift_agg_scope_dim_pack(const ScopeSpec *s)
{
	List	   *ints = list_make5_int(s->group_dim, (int) s->group_dim_type, s->use_rollup, s->ndim_filters, s->ndim_joins);

	ints = list_concat(ints, list_make2_int((int) s->dim_mask, s->has_dim_usage ? 1 : 0));
	for (int i = 0; i < s->ndim_filters; i++)
	{
		const ScopeDimFilter *f = &s->dim_filters[i];

		ints = list_concat(ints, list_make4_int(f->dim, f->op, f->neg, f->str_idx));
		ints = list_concat(ints, list_make2_int((int) (uint32) (f->ival & UINT32_MAX), (int) (uint32) ((uint64) f->ival >> 32)));
	}
	return list_make2(ints, s->dim_strs);
}

void
sift_agg_scope_dim_unpack(const List *packed, ScopeSpec *s)
{
	const List *ints;
	int			at = 7;

	s->group_dim = -1;
	s->use_rollup = -1;
	if (packed == NIL)
		return;
	ints = linitial(packed);
	s->dim_strs = lsecond(packed);
	s->group_dim = list_nth_int(ints, 0);
	s->group_dim_type = (Oid) list_nth_int(ints, 1);
	s->use_rollup = list_nth_int(ints, 2);
	s->ndim_filters = list_nth_int(ints, 3);
	s->ndim_joins = list_nth_int(ints, 4);
	s->dim_mask = (uint32) list_nth_int(ints, 5);
	s->has_dim_usage = list_nth_int(ints, 6) != 0;
	for (int i = 0; i < s->ndim_filters; i++, at += 6)
	{
		const uint32 lo = (uint32) list_nth_int(ints, at + 4);
		const uint32 hi = (uint32) list_nth_int(ints, at + 5);

		s->dim_filters[i] = (ScopeDimFilter) {
			.dim = list_nth_int(ints, at),
			.op = (uint8) list_nth_int(ints, at + 1),
			.neg = (uint8) list_nth_int(ints, at + 2),
			.str_idx = list_nth_int(ints, at + 3),
			.ival = (int64) (((uint64) hi << 32) | lo)
		};
	}
}

static bool
check_dim_rel(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *drel, RelOptInfo *out, GroupPathExtraData *extra,
			  AttrNumber *pk_att, AttrNumber *fk_att, Oid *pk_type, bool *used_out)
{
	int			ec_hits = 0;
	const EquivalenceClass *hit = NULL;

	if (drel == NULL || drel->reloptkind != RELOPT_BASEREL ||
		!sift_agg_plain_table(planner_rt_fetch(drel->relid, root)) ||
		drel->lateral_relids != NULL || drel->joininfo != NIL ||
		drel->cheapest_total_path == NULL || drel->rows > SIFT_SCOPE_DIM_JOIN_PLAN_ROWS ||
		!agg_rel_security_ok(root, drel) || !sift_agg_scope_check_dim_output_usage(root, drel->relid, out, extra, used_out))
		return false;
	if (agg_rinfos_may_raise(drel->baserestrictinfo))
		return false;
	foreach_node(RestrictInfo, ri, drel->baserestrictinfo)
		if (contain_volatile_functions((Node *) ri->clause) || contain_subplans((Node *) ri->clause))
			return false;

	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		const Var  *dv = NULL;
		const Var  *fv = NULL;
		bool		touches_d = false;
		bool		bad = false;

		if (!bms_is_member(drel->relid, ec->ec_relids))
			continue;
		if (bms_num_members(ec->ec_relids) == 1)
			continue;
		if (ec->ec_has_volatile)
			return false;
		foreach_node(EquivalenceMember, em, ec->ec_members)
		{
			const Var  *v;

			if (em->em_is_const || em->em_is_child)
				continue;
			v = (const Var *) sift_agg_strip_relabel((Node *) em->em_expr);
			if (!IsA(v, Var) || v->varlevelsup != 0)
			{
				bad = true;
				break;
			}
			if (v->varno == drel->relid)
			{
				touches_d = true;
				if (dv != NULL)
					bad = true;
				dv = v;
			}
			else if (v->varno == fact->relid)
			{
				if (fv != NULL)
					bad = true;
				fv = v;
			}
			else
				bad = true;
		}
		if (!touches_d)
			continue;
		if (bad || dv == NULL || fv == NULL || !is_int_oid(dv->vartype) || !is_int_oid(fv->vartype))
			return false;
		*pk_att = dv->varattno;
		*fk_att = fv->varattno;
		*pk_type = dv->vartype;
		hit = ec;
		ec_hits++;
	}
	return ec_hits == 1 && sift_agg_scope_ec_equality(hit, *pk_type) && sift_agg_scope_unique_col(drel, *pk_att, hit);
}

bool
sift_agg_scope_try_dim_compose(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, GroupPathExtraData *extra)
{
	Relids		rels = bms_intersect(input_rel->relids, root->all_baserels);
	int			nrels = bms_num_members(rels);
	int			rtis[2 + SCOPE_DIM_JOINS_MAX];
	int			nr = 0, r = -1;

	if (list_length(root->join_info_list) > 1 || nrels < 3 || nrels > 2 + SCOPE_DIM_JOINS_MAX)
		return false;
	while ((r = bms_next_member(rels, r)) >= 0)
		rtis[nr++] = r;
	for (int fi = 0; fi < nr; fi++)
	{
		RelOptInfo *fact = root->simple_rel_array[rtis[fi]];

		if (fact == NULL || !sift_agg_scope_fact_ok(root, fact) || fact->joininfo != NIL)
			continue;
		for (int pi = 0; pi < nr; pi++)
		{
			ScopePlan	p = {.scope = scope,.root = root,.fact = fact,.pairs = root->simple_rel_array[rtis[pi]]};
			bool		dims_ok = true;

			if (pi == fi || p.pairs == NULL || p.pairs->joininfo != NIL ||
				!sift_agg_scope_pairs_ok(&p) || !sift_agg_scope_pairs_joined(&p) || p.outer)
				continue;
			int			n_out_dims = 0;

			for (int di = 0; di < nr && dims_ok; di++)
			{
				RelOptInfo *dr;
				AttrNumber	pk_att = InvalidAttrNumber, fk_att = InvalidAttrNumber;
				Oid			pk_type = InvalidOid;
				bool		used_out = false;

				if (di == fi || di == pi)
					continue;
				dr = root->simple_rel_array[rtis[di]];
				if (dr == NULL || !check_dim_rel(root, fact, dr, out, extra, &pk_att, &fk_att, &pk_type, &used_out))
					dims_ok = false;
				else
				{
					int			k = p.ndim_rels++;

					if (used_out && ++n_out_dims > 1)
						dims_ok = false;
					p.dim_rels[k] = dr;
					p.dim_pk_att[k] = pk_att;
					p.dim_fk_att[k] = fk_att;
					p.dim_pk_type[k] = pk_type;
				}
			}
			if (!dims_ok || p.ndim_rels == 0)
				continue;
			if (sift_agg_scope_compile_summary_rel(&p, extra, out))
			{
				sift_agg_scope_add_path(list_make1(&p), input_rel, out, extra);
				return true;
			}
		}
	}
	return false;
}
