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
#include "agg/scope/dim_expr.h"
#include "agg/scope/ext.h"
#include "agg/scope/scope.h"
#include "col/api/rel.h"
#include "core/host.h"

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

int
sift_agg_scope_find_layout_dim(const ScopePlan *p, int col, int path, SiftScopeLayoutDimKind kind)
{
	return find_layout_dim(p, col, path, kind);
}

bool
sift_agg_scope_add_dim_filter(ScopePlan *p, ScopeDimFilter flt)
{
	if (p->spec.ndim_filters == p->cap_filters)
	{
		p->cap_filters = p->cap_filters == 0 ? 4 : p->cap_filters * 2;
		SIFT_REGROW(p->spec.dim_filters, (Size) p->cap_filters * sizeof(ScopeDimFilter));
	}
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
	return sift_agg_scope_dim_out_slot(p, g) >= 0;
}

int
sift_agg_scope_add_dim_group(ScopePlan *p)
{
	if (p->spec.ngroup_dims == p->cap_groups)
	{
		p->cap_groups = p->cap_groups == 0 ? 4 : p->cap_groups * 2;
		SIFT_REGROW(p->spec.dim_groups, (Size) p->cap_groups * sizeof(ScopeDimGroup));
	}
	return p->spec.ngroup_dims++;
}

bool
sift_agg_scope_compile_dim_group(ScopePlan *p, Node *g)
{
	SiftScopeLayoutDimKind kind;
	int			d,
				slot;
	bool		derived = false;

	for (int i = 0; i < p->spec.ngroup_dims; i++)
		if (p->spec.dim_groups[i].join < 0 && equal(p->spec.dim_groups[i].expr, g))
			return true;
	if (!sift_agg_scope_expr_hashable_det(g))
		return false;
	d = sift_agg_scope_scalar_dim(p, g, &kind);
	if (d < 0)
	{
		if (!sift_agg_scope_derived_dim_match(p, g, &d))
			return false;
		derived = true;
	}
	slot = sift_agg_scope_add_dim_group(p);
	p->spec.ngroup_key_dims++;
	p->spec.dim_groups[slot].dim = d;
	p->spec.dim_groups[slot].type = exprType(g);
	p->spec.dim_groups[slot].coll = exprCollation(g);
	p->spec.dim_groups[slot].join = derived ? -2 : -1;
	p->spec.dim_groups[slot].attr = 0;
	p->spec.dim_mask |= UINT32_C(1) << d;
	p->spec.dim_groups[slot].expr = (Expr *) g;
	if (slot == 0)
	{
		p->spec.group_dim = d;
		p->spec.group_dim_type = exprType(g);
		p->dim_group_expr = (Expr *) g;
	}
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
	p->dim_flt_null_exprs = NIL;
	for (int k = 0; k < p->ndim_rels; k++)
	{
		Var			fv = {.xpr.type = T_Var,.varno = p->fact->relid,.varattno = p->dim_rels[k].fk_att};
		const int	col = sift_agg_scope_index_col(p, &fv);
		const int	d = col > 0 ? find_layout_dim(p, col, 0, SIFT_SLDIM_INT) : -1;

		if (d < 0)
			return false;
		p->spec.dim_joins[k].dim = d;
		p->spec.dim_joins[k].left = p->dim_rels[k].left;
		p->spec.dim_joins[k].check_dup = p->dim_rels[k].check_dup;
		p->spec.dim_joins[k].nout = list_length(p->spec.dim_joins[k].out_exprs);
		if (!p->dim_rels[k].left)
		{
			if (!sift_agg_scope_add_dim_filter(p, (ScopeDimFilter) {.dim = d,.op = SDFLT_JOIN_KEYS,.ival = k}))
				return false;
		}
		else if (p->dim_rels[k].check_dup)
			p->spec.dim_mask |= UINT32_C(1) << d;
	}
	p->spec.ndim_joins = p->ndim_rels;
	return true;
}

List *
sift_agg_scope_dim_join_paths(ScopePlan *p)
{
	List	   *paths = NIL;

	for (int k = 0; k < p->ndim_rels; k++)
	{
		RelOptInfo *dr = p->dim_rels[k].rel;
		Var		   *v = makeVar(dr->relid, p->dim_rels[k].pk_att, p->dim_rels[k].pk_type, -1, InvalidOid, 0);
		PathTarget *pt = create_empty_pathtarget();
		Path	   *proj;

		add_column_to_pathtarget(pt, (Expr *) v, 0);
		foreach_ptr(Expr, oe, p->spec.dim_joins[k].out_exprs)
			add_column_to_pathtarget(pt, (Expr *) sift_agg_scope_strip_nullingrels((Node *) oe), 0);
		foreach_ptr(Expr, fe, p->spec.dim_joins[k].filter_exprs)
			add_column_to_pathtarget(pt, (Expr *) sift_agg_scope_strip_nullingrels((Node *) fe), 0);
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
		const bool	is_map = j < 32 && ((p->spec.map_agg_mask >> j) & 1U) != 0;
		const bool	bin_ok = a->fclause >= 1 && a->fclause <= 63 &&
			(is_map ? p->map_has_cuts : (a->arg.attno >= 0 && a->arg.attno < 32 && ((p->layout.bin_meas >> a->arg.attno) & 1) != 0));
		const bool	dist_ok = is_map && p->spec.map_each && a->kind == SAGG_COUNT_DISTINCT && a->fclause == SCOPE_FCLAUSE_DIST_NOTNULL;

		if (a->fclause > 0 && !(a->fclause & (SCOPE_FCLAUSE_ARR_FLAG | SCOPE_FCLAUSE_DIM_TAG_MASK)) && !dist_ok && !bin_ok)
			return false;
	}
	p->spec.has_dim_usage = true;
	if (nb == 1)
		p->spec.use_rollup = -1;
	else
	{
		p->spec.use_rollup = -1;
		for (int r = 0; r < p->layout.nrollups; r++)
		{
			uint32		rmask = 0;

			for (uint8 i = 0; i < p->layout.rollups[r].nd; i++)
				rmask |= UINT32_C(1) << p->layout.rollups[r].dim[i];
			if ((rmask & p->spec.dim_mask) == p->spec.dim_mask)
			{
				p->spec.use_rollup = r;
				break;
			}
		}
		if (p->spec.use_rollup < 0)
			return false;
	}
	for (int s = 0; s < p->spec.ngroup_dims; s++)
		if (p->spec.dim_groups[s].join == -2)
		{
			Expr	   *re = sift_agg_scope_derived_dim_rewrite(p, p->spec.dim_groups[s].expr);

			if (re == NULL)
				return false;
			p->spec.dim_groups[s].attr = list_length(p->spec.dim_strs);
			p->spec.dim_strs = lappend(p->spec.dim_strs, re);
		}
	return true;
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

Oid
sift_agg_scope_unique_op_index(const RelOptInfo *drel, AttrNumber pk_att, Oid opno)
{
	foreach_node(IndexOptInfo, ix, drel->indexlist)
		if (ix->unique && ix->immediate && !ix->hypothetical && ix->indpred == NIL && ix->nkeycolumns == 1 &&
			ix->indexkeys[0] == pk_att && get_op_opfamily_strategy(opno, ix->opfamily[0]) == BTEqualStrategyNumber)
			return ix->indexoid;
	return InvalidOid;
}

List *
sift_agg_scope_dim_pack(const ScopeSpec *s)
{
	List	   *ints = list_make5_int(s->group_dim, (int) s->group_dim_type, s->use_rollup, s->ndim_filters, s->ndim_joins);

	ints = list_concat(ints, list_make4_int((int) s->dim_mask, s->has_dim_usage ? 1 : 0, s->ngroup_dims, s->ngroup_key_dims));
	for (int i = 0; i < s->ndim_filters; i++)
	{
		const ScopeDimFilter *f = &s->dim_filters[i];

		ints = list_concat(ints, list_make4_int(f->dim, f->op, f->neg, f->str_idx));
		ints = list_concat(ints, list_make2_int((int) (uint32) (f->ival & UINT32_MAX), (int) (uint32) ((uint64) f->ival >> 32)));
	}
	for (int i = 0; i < s->ngroup_dims; i++)
		ints = list_concat(ints, list_make5_int(s->dim_groups[i].dim, (int) s->dim_groups[i].type, (int) s->dim_groups[i].coll,
												s->dim_groups[i].join, s->dim_groups[i].attr));
	for (int k = 0; k < s->ndim_joins; k++)
	{
		const ScopeDimJoin *j = &s->dim_joins[k];

		ints = list_concat(ints, list_make5_int(j->dim, j->nout, j->nfilters, j->left, j->check_dup));
	}
	return list_make3(ints, s->dim_strs, s->join_filter_refs);
}

void
sift_agg_scope_dim_unpack(const List *packed, ScopeSpec *s)
{
	const List *ints;
	int			at = 9;

	s->group_dim = -1;
	s->use_rollup = -1;
	if (packed == NIL)
		return;
	ints = linitial(packed);
	s->dim_strs = lsecond(packed);
	s->join_filter_refs = lthird(packed);
	SIFT_INVARIANT(list_length(ints) >= at, "corrupt packed scope dimensions");
	s->group_dim = list_nth_int(ints, 0);
	s->group_dim_type = (Oid) list_nth_int(ints, 1);
	s->use_rollup = list_nth_int(ints, 2);
	s->ndim_filters = list_nth_int(ints, 3);
	s->ndim_joins = list_nth_int(ints, 4);
	s->dim_mask = (uint32) list_nth_int(ints, 5);
	s->has_dim_usage = list_nth_int(ints, 6) != 0;
	s->ngroup_dims = list_nth_int(ints, 7);
	s->ngroup_key_dims = list_nth_int(ints, 8);
	SIFT_INVARIANT(s->ndim_filters >= 0 && s->ndim_joins >= 0 && s->ngroup_dims >= 0 &&
				   at + (int64) s->ndim_filters * 6 + (int64) s->ngroup_dims * 5 + (int64) s->ndim_joins * 5 == list_length(ints),
				   "corrupt packed scope dimensions");
	if (s->ndim_filters > 0)
		s->dim_filters = palloc_array(ScopeDimFilter, s->ndim_filters);
	if (s->ngroup_dims > 0)
		s->dim_groups = palloc_array(ScopeDimGroup, s->ngroup_dims);
	if (s->ndim_joins > 0)
		s->dim_joins = palloc_array(ScopeDimJoin, s->ndim_joins);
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
	for (int i = 0; i < s->ngroup_dims; i++, at += 5)
		s->dim_groups[i] = (ScopeDimGroup) {
			.dim = list_nth_int(ints, at),.type = (Oid) list_nth_int(ints, at + 1),.coll = (Oid) list_nth_int(ints, at + 2),
			.join = list_nth_int(ints, at + 3),.attr = list_nth_int(ints, at + 4)};
	for (int k = 0; k < s->ndim_joins; k++, at += 5)
		s->dim_joins[k] = (ScopeDimJoin) {
			.dim = list_nth_int(ints, at),.nout = list_nth_int(ints, at + 1),.nfilters = list_nth_int(ints, at + 2),
			.left = list_nth_int(ints, at + 3) != 0,.check_dup = list_nth_int(ints, at + 4) != 0};
}

bool
sift_agg_scope_check_dim_rel(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *pairs, RelOptInfo *drel, RelOptInfo *out, GroupPathExtraData *extra,
							 AttrNumber *pk_att, AttrNumber *fk_att, Oid *pk_type, bool *is_left_out, bool *check_dup_out, bool *used_out)
{
	bool		is_union_all = false;
	Oid			pk_index = InvalidOid;
	double		scoped_members_est;

	if (drel == NULL || drel->reloptkind != RELOPT_BASEREL ||
		drel->lateral_relids != NULL || drel->cheapest_total_path == NULL ||
		!sift_agg_scope_dim_rel_source_ok(root, drel, &is_union_all) ||
		!agg_rel_security_ok(root, drel))
		return false;
	scoped_members_est = Min(pairs->rows, fact->rows);
	if (Min(drel->rows, scoped_members_est) > SIFT_SCOPE_DIM_JOIN_PLAN_ROWS)
		return false;
	foreach_node(RestrictInfo, ri, drel->baserestrictinfo)
		if (!agg_node_alone((Node *) ri->clause) || agg_planned_dim_may_raise(root, (Node *) ri->clause))
			return false;
	if (!sift_agg_scope_dim_join_edge(root, fact, drel, is_left_out, pk_att, fk_att, pk_type, &pk_index, !is_union_all, false))
		return false;
	*check_dup_out = is_union_all;
	return sift_agg_scope_check_dim_output_usage(root, drel->relid, out, extra, *pk_att, used_out);
}

bool
sift_agg_scope_try_dim_compose(const SiftScopeOps *scope, PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *out, GroupPathExtraData *extra)
{
	Relids		rels = bms_intersect(input_rel->relids, root->all_baserels);
	int			nrels = bms_num_members(rels);
	int		   *rtis;
	int			nr = 0, r = -1;

	if (nrels < 3 || list_length(root->join_info_list) >= nrels)
		return false;
	rtis = palloc_array(int, nrels);
	while ((r = bms_next_member(rels, r)) >= 0)
		rtis[nr++] = r;
	for (int fi = 0; fi < nr; fi++)
	{
		RelOptInfo *fact = root->simple_rel_array[rtis[fi]];

		if (fact == NULL || !sift_agg_scope_fact_ok(root, fact))
			continue;
		for (int pi = 0; pi < nr; pi++)
		{
			ScopePlan	p = {.scope = scope,.root = root,.fact = fact,.pairs = root->simple_rel_array[rtis[pi]]};
			bool		dims_ok = true;
			Relids		dim_relids = NULL;

			if (pi == fi || p.pairs == NULL || p.pairs->joininfo != NIL ||
				!sift_agg_scope_pairs_ok(&p) || !sift_agg_scope_pairs_joined(&p) || p.outer)
				continue;
			p.dim_rels = palloc_array(ScopeDimRel, nr - 2);
			for (int di = 0; di < nr && dims_ok; di++)
			{
				RelOptInfo *dr;
				AttrNumber	pk_att = InvalidAttrNumber, fk_att = InvalidAttrNumber;
				Oid			pk_type = InvalidOid;
				bool		is_left = false, check_dup = false, used_out = false;

				if (di == fi || di == pi)
					continue;
				dr = root->simple_rel_array[rtis[di]];
				if (dr == NULL || !sift_agg_scope_check_dim_rel(root, fact, p.pairs, dr, out, extra, &pk_att, &fk_att, &pk_type,
																 &is_left, &check_dup, &used_out))
					dims_ok = false;
				else
				{
					int			k = p.ndim_rels++;

					p.dim_rels[k] = (ScopeDimRel) {.rel = dr,.pk_att = pk_att,.fk_att = fk_att,.pk_type = pk_type,.left = is_left,.check_dup = check_dup};
					dim_relids = bms_add_member(dim_relids, dr->relid);
				}
			}
			if (!dims_ok || p.ndim_rels == 0 || !sift_agg_scope_facts_joininfo_ok(root, fact, dim_relids))
			{
				bms_free(dim_relids);
				continue;
			}
			bms_free(dim_relids);
			if (sift_agg_scope_compile_summary_rel(&p, extra, out))
			{
				sift_agg_scope_add_path(list_make1(&p), input_rel, out, extra);
				return true;
			}
		}
	}
	return false;
}
