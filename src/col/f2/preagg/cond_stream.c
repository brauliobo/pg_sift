/*
 * col/f2/preagg/cond_stream.c - Format 2.4 sparse conditional state streams
 * (SEC_PREAGG_COND_STREAMS) keyed by canonical predicate.
 */
#include "postgres.h"

#include <math.h>
#include <stdlib.h>

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "nodes/parsenodes.h"
#include "nodes/primnodes.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/varlena.h"

#include "col/f2/part/format.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/build_read.h"
#include "col/f2/preagg/cond_stream.h"
#include "col/f2/preagg/measure.h"
#include "col/f2/store/schema.h"
#include "core/float4.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/steps.h"

static int
cmp_cond_term(const void *a, const void *b)
{
	const SiftPreaggCondTerm *ta = (const SiftPreaggCondTerm *) a;
	const SiftPreaggCondTerm *tb = (const SiftPreaggCondTerm *) b;

	if (ta->leaf != tb->leaf)
		return (ta->leaf > tb->leaf) - (ta->leaf < tb->leaf);
	if (ta->op != tb->op)
		return (ta->op > tb->op) - (ta->op < tb->op);
	if (ta->val_kind != tb->val_kind)
		return (ta->val_kind > tb->val_kind) - (ta->val_kind < tb->val_kind);
	if (ta->val_kind == SIFT_PCOND_VAL_STR)
	{
		if (ta->str_len != tb->str_len)
			return (ta->str_len > tb->str_len) - (ta->str_len < tb->str_len);
		return memcmp(ta->str_val, tb->str_val, ta->str_len);
	}
	return (ta->val_i64 > tb->val_i64) - (ta->val_i64 < tb->val_i64);
}

void
sift_preagg_cond_canonicalize(SiftPreaggCondPred *pred)
{
	uint64		h;

	if (pred->nterms > 1)
		qsort(pred->terms, pred->nterms, sizeof(SiftPreaggCondTerm), cmp_cond_term);
	h = sift_fmix64((uint64) pred->nterms + 0xA24BAED4963EE407ULL);
	for (uint8 i = 0; i < pred->nterms; i++)
	{
		const SiftPreaggCondTerm *t = &pred->terms[i];

		h = sift_fold64(h, t->leaf);
		h = sift_fold64(h, t->op);
		h = sift_fold64(h, t->val_kind);
		if (t->val_kind == SIFT_PCOND_VAL_STR)
		{
			h = sift_fold64(h, t->str_len);
			for (uint32 k = 0; k < t->str_len; k++)
				h = sift_fold64(h, (uint8) t->str_val[k]);
		}
		else
			h = sift_fold64(h, (uint64) t->val_i64);
	}
	pred->pred_hash = sift_fmix64(h) | UINT64_C(1);
}

bool
sift_preagg_cond_pred_equal(const SiftPreaggCondPred *a, const SiftPreaggCondPred *b)
{
	if (a->pred_hash != b->pred_hash || a->nterms != b->nterms)
		return false;
	for (uint8 i = 0; i < a->nterms; i++)
		if (cmp_cond_term(&a->terms[i], &b->terms[i]) != 0)
			return false;
	return true;
}

static SiftPreaggCondOp
flip_op(SiftPreaggCondOp op)
{
	switch (op)
	{
		case SIFT_PCOND_LT: return SIFT_PCOND_GT;
		case SIFT_PCOND_LE: return SIFT_PCOND_GE;
		case SIFT_PCOND_GT: return SIFT_PCOND_LT;
		case SIFT_PCOND_GE: return SIFT_PCOND_LE;
		default: return op;
	}
}

static SiftPreaggCondOp
op_from_name(const char *name)
{
	if (name == NULL)
		return 0;
	if (strcmp(name, "=") == 0)
		return SIFT_PCOND_EQ;
	if (strcmp(name, "<>") == 0 || strcmp(name, "!=") == 0)
		return SIFT_PCOND_NE;
	if (strcmp(name, "<") == 0)
		return SIFT_PCOND_LT;
	if (strcmp(name, "<=") == 0)
		return SIFT_PCOND_LE;
	if (strcmp(name, ">") == 0)
		return SIFT_PCOND_GT;
	if (strcmp(name, ">=") == 0)
		return SIFT_PCOND_GE;
	return 0;
}

static const char *
raw_col_name(const Node *node)
{
	const ColumnRef *col = IsA(node, ColumnRef) ? (const ColumnRef *) node : NULL;

	return col != NULL && list_length(col->fields) == 1 && IsA(linitial(col->fields), String) ?
		strVal(linitial(col->fields)) : NULL;
}

static bool
raw_const_to_term(A_Const *c, const SiftColDef *col, SiftPreaggCondTerm *t)
{
	if (c == NULL || c->isnull)
		return false;
	if (col->store == SIFT_COLS_INT && col->type != SIFT_COLT_NUMERIC)
	{
		t->val_kind = SIFT_PCOND_VAL_I64;
		if (IsA(&c->val, Integer))
			t->val_i64 = intVal(&c->val);
		else if (IsA(&c->val, Boolean))
			t->val_i64 = boolVal(&c->val) ? 1 : 0;
		else if (IsA(&c->val, Float))
		{
			char	   *end = NULL;
			const char *fs = c->val.fval.fval;
			long long	v;

			errno = 0;
			v = strtoll(fs, &end, 10);
			if (errno != 0 || end == fs || *end != '\0')
				return false;
			t->val_i64 = (int64) v;
		}
		else
			return false;
		return true;
	}
	if (col->store == SIFT_COLS_F4 || col->store == SIFT_COLS_F8)
	{
		double		fv;

		if (IsA(&c->val, Integer))
			fv = (double) intVal(&c->val);
		else if (IsA(&c->val, Float))
			fv = floatVal(&c->val);
		else
			return false;
		if (isnan(fv))
			return false;
		t->val_kind = SIFT_PCOND_VAL_F64;
		memcpy(&t->val_i64, &fv, sizeof(fv));
		return true;
	}
	if (col->type == SIFT_COLT_TEXT && IsA(&c->val, String))
	{
		const char *s = strVal(&c->val);
		const size_t slen = strlen(s);

		if (slen > SIFT_PREAGG_COND_STR_MAX)
			return false;
		t->val_kind = SIFT_PCOND_VAL_STR;
		t->str_len = (uint32) slen;
		if (slen > 0)
			memcpy(t->str_val, s, slen);
		return true;
	}
	return false;
}

static const Node *
strip_relabel(const Node *node)
{
	while (node != NULL && IsA(node, RelabelType))
		node = (const Node *) ((const RelabelType *) node)->arg;
	return node;
}

static int
var_to_phys_leaf(const Node *node, const SiftColSchema *schema,
				 const int *first, const int16 *phys_map,
				 int *raw_leaf_out)
{
	const Var  *v;
	int			fleaf;

	node = strip_relabel(node);
	if (node == NULL || !IsA(node, Var))
		return -1;
	v = (const Var *) node;
	if (v->varattno <= 0)
		return -1;
	fleaf = first[v->varattno];
	if (fleaf < 0 || fleaf >= schema->ncols)
		return -1;
	*raw_leaf_out = fleaf;
	if (phys_map != NULL)
		return phys_map[fleaf] >= 0 ? (int) phys_map[fleaf] : -1;
	return fleaf;
}

static bool
expr_const_to_term(const Const *c, const SiftColDef *col, SiftPreaggCondTerm *t)
{
	if (c == NULL || c->constisnull)
		return false;
	if (col->store == SIFT_COLS_INT && col->type != SIFT_COLT_NUMERIC)
	{
		t->val_kind = SIFT_PCOND_VAL_I64;
		switch (c->consttype)
		{
			case BOOLOID:
				t->val_i64 = DatumGetBool(c->constvalue) ? 1 : 0;
				return true;
			case INT2OID:
				t->val_i64 = DatumGetInt16(c->constvalue);
				return true;
			case INT4OID:
			case DATEOID:
				t->val_i64 = DatumGetInt32(c->constvalue);
				return true;
			case INT8OID:
			case TIMESTAMPOID:
			case TIMESTAMPTZOID:
				t->val_i64 = DatumGetInt64(c->constvalue);
				return true;
			default:
				return false;
		}
	}
	if (col->store == SIFT_COLS_F4 || col->store == SIFT_COLS_F8)
	{
		double		fv;

		switch (c->consttype)
		{
			case FLOAT4OID:
				fv = sift_f4_datum_wide(c->constvalue);
				break;
			case FLOAT8OID:
				fv = DatumGetFloat8(c->constvalue);
				break;
			case INT2OID:
				fv = (double) DatumGetInt16(c->constvalue);
				break;
			case INT4OID:
				fv = (double) DatumGetInt32(c->constvalue);
				break;
			case INT8OID:
				fv = (double) DatumGetInt64(c->constvalue);
				break;
			default:
				return false;
		}
		if (isnan(fv))
			return false;
		t->val_kind = SIFT_PCOND_VAL_F64;
		memcpy(&t->val_i64, &fv, sizeof(fv));
		return true;
	}
	if (col->type == SIFT_COLT_TEXT &&
		(c->consttype == TEXTOID || c->consttype == VARCHAROID || c->consttype == BPCHAROID))
	{
		text	   *txt = DatumGetTextPP(c->constvalue);
		const int	slen = VARSIZE_ANY_EXHDR(txt);

		if (slen < 0 || slen > SIFT_PREAGG_COND_STR_MAX)
			return false;
		t->val_kind = SIFT_PCOND_VAL_STR;
		t->str_len = (uint32) slen;
		if (slen > 0)
			memcpy(t->str_val, VARDATA_ANY(txt), (Size) slen);
		return true;
	}
	return false;
}

typedef struct CondParseCtx
{
	bool		is_raw;
	Relation	heap;
	const int16 *att_leaf;
	const SiftColSchema *schema;
	const int  *first;
	const int16 *phys_map;
} CondParseCtx;

static int
resolve_cond_leaf(const Node *node, const CondParseCtx *ctx, int *schema_leaf_out)
{
	if (ctx->is_raw)
	{
		const char *name = raw_col_name(node);
		AttrNumber	att = name != NULL ? get_attnum(RelationGetRelid(ctx->heap), name) : InvalidAttrNumber;
		int			leaf = att > 0 ? ctx->att_leaf[att] : -1;

		if (leaf < 0 || leaf >= ctx->schema->ncols)
			return -1;
		*schema_leaf_out = leaf;
		return leaf;
	}
	return var_to_phys_leaf(node, ctx->schema, ctx->first, ctx->phys_map, schema_leaf_out);
}

static bool
parse_cond_binop(const Node *node, const CondParseCtx *ctx, SiftPreaggCondPred *out)
{
	SiftPreaggCondOp op;
	const Node *lhs;
	const Node *rhs;
	const Node *cnode;
	int			sleaf = -1;
	int			leaf;
	SiftPreaggCondTerm t = {0};

	if (ctx->is_raw)
	{
		const A_Expr *ae = (const A_Expr *) node;
		const char *opname = list_length(ae->name) == 1 && IsA(linitial(ae->name), String) ?
			strVal(linitial(ae->name)) : NULL;

		op = ae->kind == AEXPR_OP ? op_from_name(opname) : 0;
		lhs = ae->lexpr;
		rhs = ae->rexpr;
	}
	else
	{
		const OpExpr *oe = (const OpExpr *) node;
		char	   *opname;

		if (list_length(oe->args) != 2)
			return false;
		opname = get_opname(oe->opno);
		op = op_from_name(opname);
		if (opname != NULL)
			pfree(opname);
		lhs = linitial(oe->args);
		rhs = lsecond(oe->args);
	}
	if (op == 0 || lhs == NULL || rhs == NULL)
		return false;
	if ((leaf = resolve_cond_leaf(lhs, ctx, &sleaf)) >= 0)
		cnode = ctx->is_raw ? rhs : strip_relabel(rhs);
	else if ((leaf = resolve_cond_leaf(rhs, ctx, &sleaf)) >= 0)
	{
		cnode = ctx->is_raw ? lhs : strip_relabel(lhs);
		op = flip_op(op);
	}
	else
		return false;
	t.leaf = (uint16) leaf;
	t.op = (uint8) op;
	if (ctx->is_raw)
	{
		if (!IsA(cnode, A_Const) || !raw_const_to_term(unconstify(A_Const *, (const A_Const *) cnode), &ctx->schema->cols[sleaf], &t))
			return false;
	}
	else if (!IsA(cnode, Const) || !expr_const_to_term((const Const *) cnode, &ctx->schema->cols[sleaf], &t))
		return false;
	out->terms[out->nterms++] = t;
	return true;
}

static bool
parse_cond_node(const Node *node, const CondParseCtx *ctx, SiftPreaggCondPred *out)
{
	int			sleaf = -1;
	int			leaf;

	if (node == NULL)
		return false;
	if (IsA(node, BoolExpr))
	{
		const BoolExpr *be = (const BoolExpr *) node;

		if (be->boolop != AND_EXPR)
			return false;
		{
			SIFT_LINEAR_WALK(arg_w, (uint64) list_length(be->args));

			foreach_ptr(const Node, arg, be->args)
			{
				SIFT_WALK_STEP(arg_w);
				if (!parse_cond_node(arg, ctx, out))
					return false;
			}
		}
		return true;
	}
	if (out->nterms >= SIFT_PREAGG_COND_MAX_TERMS)
		return false;
	if ((leaf = resolve_cond_leaf(node, ctx, &sleaf)) >= 0)
	{
		if (ctx->schema->cols[sleaf].type != SIFT_COLT_BOOL)
			return false;
		out->terms[out->nterms++] = (SiftPreaggCondTerm) {
			.leaf = (uint16) leaf, .op = SIFT_PCOND_EQ,
			.val_kind = SIFT_PCOND_VAL_I64, .val_i64 = 1
		};
		return true;
	}
	if (IsA(node, NullTest))
	{
		const NullTest *nt = (const NullTest *) node;

		if (nt->argisrow || (leaf = resolve_cond_leaf((const Node *) nt->arg, ctx, &sleaf)) < 0)
			return false;
		out->terms[out->nterms++] = (SiftPreaggCondTerm) {
			.leaf = (uint16) leaf,
			.op = nt->nulltesttype == IS_NULL ? SIFT_PCOND_ISNULL : SIFT_PCOND_NOTNULL,
			.val_kind = SIFT_PCOND_VAL_NONE
		};
		return true;
	}
	if (IsA(node, BooleanTest))
	{
		const BooleanTest *bt = (const BooleanTest *) node;

		if ((bt->booltesttype != IS_TRUE && bt->booltesttype != IS_FALSE) ||
			(leaf = resolve_cond_leaf((const Node *) bt->arg, ctx, &sleaf)) < 0 ||
			ctx->schema->cols[sleaf].type != SIFT_COLT_BOOL)
			return false;
		out->terms[out->nterms++] = (SiftPreaggCondTerm) {
			.leaf = (uint16) leaf, .op = SIFT_PCOND_EQ,
			.val_kind = SIFT_PCOND_VAL_I64,
			.val_i64 = bt->booltesttype == IS_TRUE ? 1 : 0
		};
		return true;
	}
	if (ctx->is_raw ? IsA(node, A_Expr) : IsA(node, OpExpr))
		return parse_cond_binop(node, ctx, out);
	return false;
}

bool
sift_preagg_cond_parse_raw(const Node *raw_expr, Relation heap,
						   const int16 *att_leaf, const SiftColSchema *schema,
						   SiftPreaggCondPred *out)
{
	CondParseCtx ctx = {.is_raw = true, .heap = heap, .att_leaf = att_leaf, .schema = schema};

	memset(out, 0, sizeof(*out));
	if (!parse_cond_node(raw_expr, &ctx, out) || out->nterms == 0)
		return false;
	sift_preagg_cond_canonicalize(out);
	return true;
}

bool
sift_preagg_cond_parse_expr(const List *quals, const SiftColSchema *schema,
							const int *first, const int16 *phys_map,
							SiftPreaggCondPred *out)
{
	CondParseCtx ctx = {.is_raw = false, .schema = schema, .first = first, .phys_map = phys_map};

	memset(out, 0, sizeof(*out));
	if (quals == NIL)
		return false;
	{
		SIFT_LINEAR_WALK(qual_w, (uint64) list_length(quals));

		foreach_ptr(const Node, q, quals)
		{
			SIFT_WALK_STEP(qual_w);
			if (!parse_cond_node(q, &ctx, out))
				return false;
		}
	}
	if (out->nterms == 0)
		return false;
	sift_preagg_cond_canonicalize(out);
	return true;
}

static bool
cmp_i64(int64 a, SiftPreaggCondOp op, int64 b)
{
	switch (op)
	{
		case SIFT_PCOND_EQ: return a == b;
		case SIFT_PCOND_NE: return a != b;
		case SIFT_PCOND_LT: return a < b;
		case SIFT_PCOND_LE: return a <= b;
		case SIFT_PCOND_GT: return a > b;
		case SIFT_PCOND_GE: return a >= b;
		default: return false;
	}
}

static bool
cmp_f64(double a, SiftPreaggCondOp op, double b)
{
	if (isnan(a) || isnan(b))
		return op == SIFT_PCOND_NE;
	return cmp_i64((a > b) - (a < b), op, 0);
}

static bool
cmp_str(const char *a, uint32 alen, SiftPreaggCondOp op, const char *b, uint32 blen)
{
	const uint32 mlen = alen < blen ? alen : blen;
	int			c = mlen > 0 ? memcmp(a, b, mlen) : 0;

	if (c == 0)
		c = (alen > blen) - (alen < blen);
	return cmp_i64(c, op, 0);
}

bool
sift_preagg_cond_eval_row(const SiftPreaggCondPred *pred,
						  const SiftColIn *cols, const SiftDictEnc *const *dicts,
						  int row)
{
	for (uint8 i = 0; i < pred->nterms; i++)
	{
		const SiftPreaggCondTerm *t = &pred->terms[i];
		const SiftColIn *c = &cols[t->leaf];
		const bool	isnull = c->isnull != NULL && c->isnull[row];

		if (t->op == SIFT_PCOND_ISNULL)
		{
			if (!isnull)
				return false;
			continue;
		}
		if (t->op == SIFT_PCOND_NOTNULL)
		{
			if (isnull)
				return false;
			continue;
		}
		if (isnull)
			return false;
		if (t->val_kind == SIFT_PCOND_VAL_I64)
		{
			if (!cmp_i64(c->i[row], (SiftPreaggCondOp) t->op, t->val_i64))
				return false;
		}
		else if (t->val_kind == SIFT_PCOND_VAL_F64)
		{
			double		rhs;
			double		lhs = c->f[row];

			memcpy(&rhs, &t->val_i64, sizeof(rhs));
			if (!cmp_f64(lhs, (SiftPreaggCondOp) t->op, rhs))
				return false;
		}
		else if (t->val_kind == SIFT_PCOND_VAL_STR)
		{
			const char *s = NULL;
			uint32		slen = 0;

			if (c->kind == SIFT_CELL_STR && dicts != NULL && dicts[t->leaf] != NULL)
			{
				const SiftDictEnc *d = dicts[t->leaf];
				const uint32 code = c->dcode[row];

				if (code >= d->n)
					return false;
				s = d->p[code];
				slen = d->len[code];
			}
			else if (c->s != NULL && c->slen != NULL)
			{
				s = c->s[row];
				slen = c->slen[row];
			}
			else
				return false;
			if (!cmp_str(s, slen, (SiftPreaggCondOp) t->op, t->str_val, t->str_len))
				return false;
		}
		else
			return false;
	}
	return true;
}

