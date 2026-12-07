/*
 * agg/unnest/members.c - jsonb_array_elements(doc) or (doc -> 'key') AS e over a list of objects the index keeps shredded (`doc.key[]{k1 t1, ..}`), read by the members of its elements, `e ->> 'k'`
 * and `(e ->> 'k')::type`, as the aggregate scan of an unnest takes it (agg/unnest/jsonb.h, SAGG_E_MEMBERS): each member the statement reads is a column of the element, the leaf the same member of a
 * jsonb_to_recordset is. A row whose list the leaves cannot hold is read from the heap and taken apart by the function, the members read as the statement does: the text of the member, and the input
 * function of the cast, whose error is the one of the pair of that element (the late values of agg/unnest/jsonb.h). The same function in the sub-select of an EXISTS reads its stream of the Ext the
 * same way (AggPlan.elem_stream).
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/unnest/jsonb.h"
#include "col/am.h"

bool
sift_agg_members_rte(const RangeTblFunction *rtf, const Expr *v, SiftAggElemRte *out)
{
	sift_agg_unnest_array_rte(v, out);
	out->fn = SAGG_E_MEMBERS;
	return exprType((const Node *) v) == JSONBOID && rtf->funccolcount == 1;
}

bool
sift_agg_members_seed(const SiftAggLeaves *r, SiftAggXElem *e, const char *key, int att)
{
	if (!r->json[att] || (e->group_leaf = sift_agg_unnest_group_of(r, att, key)) < 0)
		return false;
	e->ncols = 0;
	return true;
}

/* e ->> 'name' of the element of the lateral relation: the name */
static const char *
member_name(const AggPlan *p, const Node *n)
{
	const OpExpr *op = (const OpExpr *) n;
	const Var  *v;
	const Const *k;

	if (!IsA(n, OpExpr) || get_opcode(op->opno) != F_JSONB_OBJECT_FIELD_TEXT || list_length(op->args) != 2 || !IsA(linitial(op->args), Var) || !IsA(lsecond(op->args), Const))
		return NULL;
	v = linitial(op->args);
	k = lsecond(op->args);
	if (v->varno != p->elem_rel->relid || v->varlevelsup != 0 || v->varattno != 1 || k->constisnull || k->consttype != TEXTOID)
		return NULL;
	return TextDatumGetCString(k->constvalue);
}

static bool
cast_type(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID || t == FLOAT8OID;
}

typedef struct NullReads
{
	const Node *e;
	int			nulls;
	int			values;
} NullReads;

/* count(e), not DISTINCT: the count of the rows where e is not NULL */
static bool
counts_nulls(const Node *n, const Node *e)
{
	const Aggref *a = (const Aggref *) n;

	return IsA(n, Aggref) && a->aggfnoid == F_COUNT_ANY && a->aggdistinct == NIL && list_length(a->args) == 1 && equal(((const TargetEntry *) linitial(a->args))->expr, e);
}

static bool
null_reads_walker(Node *n, NullReads *r)
{
	if (n == NULL)
		return false;
	if ((IsA(n, NullTest) && equal(((NullTest *) n)->arg, r->e)) || counts_nulls(n, r->e))
	{
		r->nulls++;
		return IsA(n, Aggref) && (expression_tree_walker((Node *) ((Aggref *) n)->aggfilter, null_reads_walker, r) ||
								  expression_tree_walker((Node *) ((Aggref *) n)->aggorder, null_reads_walker, r));
	}
	if (equal(n, r->e))
	{
		r->values++;
		return false;
	}
	if (IsA(n, CoerceViaIO) && cast_type(((CoerceViaIO *) n)->resulttype) && equal(((CoerceViaIO *) n)->arg, r->e))
		return false;
	return expression_tree_walker(n, null_reads_walker, r);
}

/* the statement reads only whether e is NULL: in null tests and counts, nowhere as a value (its cast to a number is a column of its own) */
static bool
reads_nulls_only(PlannerInfo *root, const Node *e)
{
	NullReads	r = {.e = e};
	const Query *q = root->parse;

	null_reads_walker((Node *) q->targetList, &r);
	null_reads_walker(q->havingQual, &r);
	null_reads_walker((Node *) q->jointree, &r);
	return r.nulls > 0 && r.values == 0;
}

/* the member e reads and the type it has: the text of e ->> 'k', or its cast to an integer or float8 */
static const char *
member_read(const AggPlan *p, const Expr *e, Oid *type)
{
	*type = TEXTOID;
	if (IsA(e, CoerceViaIO) && cast_type(((const CoerceViaIO *) e)->resulttype))
	{
		*type = ((const CoerceViaIO *) e)->resulttype;
		e = ((const CoerceViaIO *) e)->arg;
	}
	return member_name(p, (const Node *) e);
}

bool
sift_agg_members_column(AggPlan *p, const Expr *e, SiftAggCol *out)
{
	SiftAggExt  *x = p->xseed;
	SiftAggXElem *el = p->elem_stream == 0 ? &x->elem : &x->streams[p->elem_stream - 1];
	List	  **names = p->elem_stream == 0 ? &x->elem_names : (List **) &list_nth_cell(x->stream_names, p->elem_stream - 1)->ptr_value;
	Oid			type;
	const char *name = member_read(p, e, &type);
	const int	ord = sift_agg_elem_ord_slot(el);
	int			at = 0;

	if (name == NULL)
		return false;
	foreach_node(String, n, *names)
	{
		if (el->col_leaf[at] != SIFT_AGG_ORD_LEAF && !el->col_kind[at] &&
			strcmp(strVal(n), name) == 0 && el->col_type[at] == type)
			break;
		at++;
	}
	if (at == el->ncols)
	{
		int			leaf = el->group_leaf >= 0 ? sift_agg_unnest_member_leaf(&p->leaves, el->attno, el->group_leaf, name) : -1;
		const bool	held = leaf >= 0 && sift_agg_leaf_holds(type, -1, &p->leaves.schema->cols[leaf]);
		const Oid	valid_type = !held && leaf >= 0 && !p->is_table && type == TEXTOID && reads_nulls_only(p->root, (const Node *) e) ? sift_agg_leaf_oid(&p->leaves.schema->cols[leaf]) : InvalidOid;

		if (p->is_table && !held)
			el->group_leaf = leaf = -1;
		if (el->ncols == SIFT_AGG_XELEM_COLS || (el->group_leaf < 0 ? !sift_agg_table_elem_type(type) : !held && !OidIsValid(valid_type)))
			return false;
		el->col_leaf[at] = leaf;
		el->col_type[at] = type;
		el->col_kind[at] = false;
		el->col_valid_type[at] = valid_type;
		el->ncols++;
		*names = lappend(*names, makeString(pstrdup(name)));
	}
	*out = (SiftAggCol) {.attno = el->attno,.typid = type,.src = SAGG_SRC_ELEM,.slot = at};
	return true;
}

int
sift_agg_elem_int_bits(const SiftAggXElem *e, int c)
{
	if (e->fn != SAGG_E_EACH || c != 1 || e->vread < SAGG_V_INT2)
		return 0;
	return e->vread == SAGG_V_INT2 ? 16 : e->vread == SAGG_V_INT4 ? 32 : 64;
}

Oid
sift_agg_elem_read_type(const SiftAggXElem *e, int c)
{
	return OidIsValid(e->col_valid_type[c]) ? e->col_valid_type[c] : sift_agg_elem_int_bits(e, c) > 0 ? FLOAT8OID : e->col_type[c];
}

SiftVec
sift_agg_elem_col_vec(const SiftAggXElem *e, int c, SiftVecType type, const void *data, const uint64 *valid, uint32 n, MemoryContext cx)
{
	SiftVec		v = {.type = type,.data = unconstify(void *, data),.valid = unconstify(uint64 *, valid),.all_valid = false};

	if (OidIsValid(e->col_valid_type[c]))
		v.data = MemoryContextAllocAligned(cx, (Size) Max(n, 1) * sizeof(SiftStrView) + SIFT_VEC_PAD, SIFT_VEC_ALIGN, MCXT_ALLOC_ZERO);
	if (type == SVEC_DATUM)
	{
		v.typid = e->col_type[c];
		get_typlenbyval(v.typid, &v.typlen, &v.typbyval);
	}
	return v;
}

bool
sift_agg_elem_null_cast_raises(const SiftAggXElem *e, int c)
{
	return SIFT_JSON_NULL_CAST_RAISES && e->fn == SAGG_E_EACH && c == 1 && (e->vread == SAGG_V_CAST || e->vread >= SAGG_V_INT2);
}

bool
sift_agg_elem_late(const SiftAggXElem *e, int slot)
{
	return e->col_leaf[slot] != SIFT_AGG_ORD_LEAF &&
		(e->fn >= SAGG_E_EACH ? slot == 1 && e->vread != SAGG_V_RAW : e->fn == SAGG_E_MEMBERS && e->col_type[slot] != TEXTOID);
}

Datum
sift_agg_member_text(Datum elem, text *name, bool *isnull)
{
	LOCAL_FCINFO(fcinfo, 2);
	Datum		d;

	InitFunctionCallInfoData(*fcinfo, NULL, 2, InvalidOid, NULL, NULL);
	fcinfo->args[0] = (NullableDatum) {elem, false};
	fcinfo->args[1] = (NullableDatum) {PointerGetDatum(name), false};
	d = jsonb_object_field_text(fcinfo);
	*isnull = fcinfo->isnull;
	return d;
}
