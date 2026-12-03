/*
 * agg/vexpr/ext_node.c - PostgreSQL AST lowering for vectorized TEXT, JSONB ->>, LIKE/ILIKE, and regex expressions.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "regex/regex.h"
#include "utils/builtins.h"
#include "utils/datum.h"

#include "agg/vexpr/ext.h"
#include "agg/vexpr/str.h"
#include "core/compat.h"

static SiftVexprNode *
ext_node_new(SiftVexprAstCtx *ac, SiftVexprKind kind, SiftVecType type)
{
	SiftVexprNode *n = MemoryContextAllocZero(ac->cxt, sizeof(SiftVexprNode));

	n->kind = kind;
	n->type = type;
	return n;
}

const SiftStrView *
vx_ext_str_const(MemoryContext keep, Datum val)
{
	text	   *t = DatumGetTextPP(val);
	uint32		len = VARSIZE_ANY_EXHDR(t);
	const char *p = VARDATA_ANY(t);
	SiftStrView *sv = MemoryContextAllocAligned(keep, sizeof(SiftStrView), 16, MCXT_ALLOC_ZERO);

	if (len > 12)
	{
		char	   *copy = MemoryContextAlloc(keep, len);

		memcpy(copy, p, len);
		p = copy;
	}
	*sv = sift_vstr_make(p, len);
	return sv;
}

const SiftStrView *
vx_ext_str_const_cstr(MemoryContext keep, const char *s)
{
	uint32		len = (uint32) strlen(s);
	const char *p = s;
	SiftStrView *sv = MemoryContextAllocAligned(keep, sizeof(SiftStrView), 16, MCXT_ALLOC_ZERO);

	if (len > 12)
	{
		char	   *copy = MemoryContextAlloc(keep, len);

		memcpy(copy, s, len);
		p = copy;
	}
	*sv = sift_vstr_make(p, len);
	return sv;
}

static bool
is_text_expr(const Node *e)
{
	Oid			t = getBaseType(exprType(e));

	return t == TEXTOID || t == VARCHAROID;
}

static const Const *
text_const_node(const Node *e)
{
	while (e != NULL && IsA(e, RelabelType))
		e = (const Node *) ((const RelabelType *) e)->arg;
	if (e == NULL || !IsA(e, Const))
		return NULL;
	{
		const Const *k = (const Const *) e;
		Oid			t = getBaseType(k->consttype);

		return (t == TEXTOID || t == VARCHAROID) ? k : NULL;
	}
}

static SiftVexprPat *
make_pat(MemoryContext keep, const Const *k, bool is_regex, bool icase, Oid collid)
{
	text	   *t = DatumGetTextPP(k->constvalue);
	uint32		plen = VARSIZE_ANY_EXHDR(t);
	const char *p = VARDATA_ANY(t);
	SiftVexprPat *pat = MemoryContextAllocZero(keep, sizeof(SiftVexprPat));
	MemoryContext old = MemoryContextSwitchTo(keep);

	pat->collid = collid;
	pat->is_regex = is_regex;
	pat->icase = icase;
	pat->pat_text = cstring_to_text_with_len(p, (int) plen);
	if (is_regex)
	{
		pat->cflags = REG_ADVANCED | (icase ? REG_ICASE : 0);
	}
	else
	{
		uint8	   *lit = palloc(Max(plen, 1));
		uint32		litlen = 0;

		pat->shape = sift_like_parse((const uint8 *) p, plen, lit, &litlen);
		pat->lit = lit;
		pat->litlen = litlen;
		pat->c_ctype = collid == InvalidOid || sift_ctype_is_c(collid);
		if (pat->shape != SIFT_LIKE_OTHER)
		{
			bool		high = sift_like_has_high(lit, litlen);
			bool		det = !OidIsValid(collid) || sift_collation_deterministic(collid);

			pat->ascii_fast = det && (!icase || (!high && (pat->c_ctype || vx_ext_collation_ascii_lower(collid))));
			if (pat->ascii_fast)
			{
				if (icase)
					sift_like_fold_ascii(lit, lit, litlen);
				sift_like_needle_borrow(&pat->nd, lit, litlen, icase);
			}
		}
	}
	MemoryContextSwitchTo(old);
	return pat;
}

static SiftVexprNode *
match_op_node(SiftVexprAstCtx *ac, const OpExpr *op, bool is_regex, bool icase, bool negate)
{
	const Node *l = linitial(op->args);
	const Node *r = lsecond(op->args);
	const Const *patc = text_const_node(r);
	SiftVexprNode *a;
	SiftVexprNode *n;

	if (!is_text_expr(l) || patc == NULL)
		return NULL;
	if (patc->constisnull)
	{
		n = ext_node_new(ac, SVX_BOOL_CONST, SVEC_BOOL);
		n->aux = 1;				/* NULL */
		return n;
	}
	if ((a = ac->conv_fn(ac->comp, l)) == NULL || a->type != SVEC_STRVIEW)
		return NULL;
	if (is_regex && !OidIsValid(op->inputcollid))
		return NULL;
	if (OidIsValid(op->inputcollid) && !sift_collation_deterministic(op->inputcollid))
		return NULL;
	n = ext_node_new(ac, SVX_STR_MATCH, SVEC_BOOL);
	n->args[n->nargs++] = a;
	n->collid = op->inputcollid;
	n->flags = (is_regex ? VOP_FLAG_REGEX : 0) | (icase ? VOP_FLAG_ICASE : 0) | (negate ? VOP_FLAG_NEGATE : 0);
	n->ext = make_pat(ac->keep, patc, is_regex, icase, op->inputcollid);
	return n;
}

SiftVexprNode *
vx_ext_op_node(SiftVexprAstCtx *ac, const OpExpr *op, const char *name)
{
	if (list_length(op->args) != 2)
		return NULL;
	if (strcmp(name, "||") == 0)
	{
		const Node *l = linitial(op->args);
		const Node *r = lsecond(op->args);
		SiftVexprNode *a,
				   *b,
				   *n;

		if (!is_text_expr(l) || !is_text_expr(r))
			return NULL;
		if ((a = ac->conv_fn(ac->comp, l)) == NULL || (b = ac->conv_fn(ac->comp, r)) == NULL)
			return NULL;
		if (a->type != SVEC_STRVIEW || b->type != SVEC_STRVIEW)
			return NULL;
		n = ext_node_new(ac, SVX_STR_CONCAT, SVEC_STRVIEW);
		n->args[0] = a;
		n->args[1] = b;
		n->nargs = 2;
		n->flag = true;			/* strict */
		return n;
	}
	if (strcmp(name, "->>") == 0)
	{
		const Node *l = linitial(op->args);
		const Node *r = lsecond(op->args);
		SiftVexprNode *a,
				   *b,
				   *n;

		if (getBaseType(exprType(l)) != JSONBOID || !is_text_expr(r))
			return NULL;
		if ((a = ac->conv_fn(ac->comp, l)) == NULL || (b = ac->conv_fn(ac->comp, r)) == NULL)
			return NULL;
		if (a->type != SVEC_DATUM || b->type != SVEC_STRVIEW)
			return NULL;
		n = ext_node_new(ac, SVX_JSONB_TEXT, SVEC_STRVIEW);
		n->args[0] = a;
		n->args[1] = b;
		n->nargs = 2;
		return n;
	}
	if (strcmp(name, "~~") == 0)
		return match_op_node(ac, op, false, false, false);
	if (strcmp(name, "!~~") == 0)
		return match_op_node(ac, op, false, false, true);
	if (strcmp(name, "~~*") == 0)
		return match_op_node(ac, op, false, true, false);
	if (strcmp(name, "!~~*") == 0)
		return match_op_node(ac, op, false, true, true);
	if (strcmp(name, "~") == 0)
		return match_op_node(ac, op, true, false, false);
	if (strcmp(name, "!~") == 0)
		return match_op_node(ac, op, true, false, true);
	if (strcmp(name, "~*") == 0)
		return match_op_node(ac, op, true, true, false);
	if (strcmp(name, "!~*") == 0)
		return match_op_node(ac, op, true, true, true);
	return NULL;
}

static SiftVexprNode *
concat_arg_node(SiftVexprAstCtx *ac, const Node *arg)
{
	while (arg != NULL && IsA(arg, RelabelType))
		arg = (const Node *) ((const RelabelType *) arg)->arg;
	if (arg == NULL)
		return NULL;
	if (IsA(arg, Const))
	{
		const Const *k = (const Const *) arg;

		if (k->constisnull)
			return ext_node_new(ac, SVX_NULL, SVEC_STRVIEW);
		if (k->consttype == UNKNOWNOID)
		{
			SiftVexprNode *n = ext_node_new(ac, SVX_CONST, SVEC_STRVIEW);

			n->ext = vx_ext_str_const_cstr(ac->keep, DatumGetCString(k->constvalue));
			return n;
		}
	}
	if (!is_text_expr(arg))
		return NULL;
	return ac->conv_fn(ac->comp, arg);
}

static SiftVexprNode *
concat_func_node(SiftVexprAstCtx *ac, const FuncExpr *f)
{
	List	   *elems = NIL;
	SiftVexprNode *acc = NULL;

	if (f->funcvariadic)
		return NULL;
	if (list_length(f->args) == 1 && IsA(linitial(f->args), ArrayExpr))
		elems = ((const ArrayExpr *) linitial(f->args))->elements;
	else
		elems = f->args;
	if (list_length(elems) < 1)
		return NULL;
	foreach_ptr(Node, e, elems)
	{
		SiftVexprNode *x = concat_arg_node(ac, e);

		if (x == NULL || x->type != SVEC_STRVIEW)
			return NULL;
		if (acc == NULL)
			acc = x;
		else
		{
			SiftVexprNode *n = ext_node_new(ac, SVX_STR_CONCAT, SVEC_STRVIEW);

			n->args[0] = acc;
			n->args[1] = x;
			n->nargs = 2;
			n->flag = false;	/* NULL-skipping */
			acc = n;
		}
	}
	if (list_length(elems) == 1)
	{
		SiftVexprNode *emp = ext_node_new(ac, SVX_CONST, SVEC_STRVIEW);
		SiftVexprNode *n = ext_node_new(ac, SVX_STR_CONCAT, SVEC_STRVIEW);

		emp->ext = vx_ext_str_const_cstr(ac->keep, "");
		n->args[0] = acc;
		n->args[1] = emp;
		n->nargs = 2;
		n->flag = false;
		acc = n;
	}
	return acc;
}

bool
vx_ext_unit_of(const char *s, int *unit)
{
	static const char *const names[] = {"second", "minute", "hour", "day", "week", "month", "quarter", "year"};

	for (int i = 0; i < lengthof(names); i++)
		if (pg_strcasecmp(s, names[i]) == 0)
			return (*unit = i, true);
	return false;
}

bool
vx_ext_field_of(const char *s, int *field)
{
	static const char *const names[] = {"year", "quarter", "month", "day", "dow", "isodow", "doy", "hour", "minute", "epoch"};

	for (int i = 0; i < lengthof(names); i++)
		if (pg_strcasecmp(s, names[i]) == 0)
			return (*field = i, true);
	return false;
}

SiftVexprNode *
vx_ext_func_node(SiftVexprAstCtx *ac, const FuncExpr *f, const char *name)
{
	if ((strcmp(name, "lower") == 0 || strcmp(name, "upper") == 0) && list_length(f->args) == 1)
	{
		const Node *arg = linitial(f->args);
		SiftVexprNode *a,
				   *n;

		if (!is_text_expr(arg) || (a = ac->conv_fn(ac->comp, arg)) == NULL || a->type != SVEC_STRVIEW)
			return NULL;
		n = ext_node_new(ac, SVX_STR_UNARY, SVEC_STRVIEW);
		n->args[0] = a;
		n->nargs = 1;
		n->aux = name[0] == 'u' ? 1 : 0;
		n->collid = f->inputcollid;
		return n;
	}
	if ((strcmp(name, "substr") == 0 || strcmp(name, "substring") == 0) &&
		(list_length(f->args) == 2 || list_length(f->args) == 3))
	{
		const Node *s = linitial(f->args);
		const Node *st = lsecond(f->args);
		const Node *ln = list_length(f->args) == 3 ? lthird(f->args) : NULL;
		SiftVexprNode *a,
				   *b,
				   *c = NULL,
				   *n;

		if (!is_text_expr(s) || getBaseType(exprType(st)) != INT4OID || (ln != NULL && getBaseType(exprType(ln)) != INT4OID))
			return NULL;
		if ((a = ac->conv_fn(ac->comp, s)) == NULL || (b = ac->conv_fn(ac->comp, st)) == NULL)
			return NULL;
		if (ln != NULL && (c = ac->conv_fn(ac->comp, ln)) == NULL)
			return NULL;
		if (a->type != SVEC_STRVIEW || b->type != SVEC_I32 || (c != NULL && c->type != SVEC_I32))
			return NULL;
		n = ext_node_new(ac, SVX_STR_SUBSTR, SVEC_STRVIEW);
		n->args[0] = a;
		n->args[1] = b;
		n->nargs = 2;
		if (c != NULL)
			n->args[n->nargs++] = c;
		return n;
	}
	if (strcmp(name, "concat") == 0)
		return concat_func_node(ac, f);
	if (strcmp(name, "textcat") == 0 && list_length(f->args) == 2)
	{
		const Node *l = linitial(f->args);
		const Node *r = lsecond(f->args);
		SiftVexprNode *a,
				   *b,
				   *n;

		if (!is_text_expr(l) || !is_text_expr(r))
			return NULL;
		if ((a = ac->conv_fn(ac->comp, l)) == NULL || (b = ac->conv_fn(ac->comp, r)) == NULL)
			return NULL;
		if (a->type != SVEC_STRVIEW || b->type != SVEC_STRVIEW)
			return NULL;
		n = ext_node_new(ac, SVX_STR_CONCAT, SVEC_STRVIEW);
		n->args[0] = a;
		n->args[1] = b;
		n->nargs = 2;
		n->flag = true;
		return n;
	}
	return NULL;
}
