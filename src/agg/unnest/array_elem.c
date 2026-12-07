/*
 * agg/unnest/array_elem.c - jsonb_array_elements_text over a list of strings the index keeps shredded, as the aggregate scan of an unnest takes it (agg/unnest/jsonb.h): the lengths of the
 * group leaf are the elements of each row, its text leaf their values (a JSON null element is NULL, as the function gives it). A row whose list the leaves cannot hold is read from the heap and
 * taken apart by the function itself. An unnest of an int4[], int8[] or text[] the index keeps as its image alone reads the elements of each image.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "utils/fmgroids.h"

#include "agg/unnest/array_len.h"
#include "agg/unnest/jsonb.h"
#include "col/am.h"

bool
sift_agg_elems_rte(const RangeTblFunction *rtf, const Expr *v, SiftAggElemRte *out)
{
	sift_agg_unnest_array_rte(v, out);
	out->fn = SAGG_E_ELEMS_TEXT;
	return exprType((const Node *) v) == JSONBOID && rtf->funccolcount == 1;
}

int
sift_agg_elems_leaf(const SiftAggLeaves *r, int att, int group)
{
	const SiftColDef *g = &r->schema->cols[group];

	foreach_att_leaf(i, r, att)
	{
		const SiftColDef *d = &r->schema->cols[i];

		if (d->parent == group && d->kind == SIFT_COLK_SCALAR && d->path != NULL && strcmp(d->path, g->path) == 0)
			return i;
	}
	return -1;
}

static Oid
elems_type(const SiftColDef *d, SiftAggElemFn fn)
{
	static const Oid ints[] = {INT2OID, INT4OID, INT8OID};

	if (fn == SAGG_E_ELEMS_TEXT)
		return sift_agg_leaf_holds(TEXTOID, -1, d) ? TEXTOID : InvalidOid;
	for (int i = 0; i < lengthof(ints); i++)
		if (sift_agg_leaf_holds(ints[i], -1, d))
			return ints[i];
	return InvalidOid;
}

bool
sift_agg_elems_seed(const SiftAggLeaves *r, SiftAggXElem *e, const char *key, int att, List **names)
{
	if (!r->json[att] || (e->group_leaf = sift_agg_unnest_group_of(r, att, key)) < 0 || (e->col_leaf[0] = sift_agg_elems_leaf(r, att, e->group_leaf)) < 0 ||
		!OidIsValid(e->col_type[0] = elems_type(&r->schema->cols[e->col_leaf[0]], e->fn)))
		return false;
	e->ncols = 1;
	*names = list_make1(makeString(pstrdup("value")));
	return true;
}

/* the leaf of an array that is its whole image: alone, or the head of the lanes of its lengths */
static bool
image_leaf(const SiftColDef *d)
{
	return d->type == SIFT_COLT_VARLENA && d->lane == 0 && !(d->flags & (SIFT_COLD_SHAPE | SIFT_COLD_NOIMAGE | SIFT_COLD_LOSSY));
}

bool
sift_agg_image_elems_seed(const SiftAggLeaves *r, SiftAggXElem *e, Oid elem, int att)
{
	const SiftArrKind kind = elem == INT4OID ? SIFT_ARR_INT4 : elem == INT8OID ? SIFT_ARR_INT8 : elem == TEXTOID ? SIFT_ARR_TEXT : 0;

	foreach_att_leaf(i, r, att)
		if (kind != 0 && image_leaf(&r->schema->cols[i]))
	{
		*e = (SiftAggXElem) {.fn = e->fn,.attno = e->attno,.type = e->type,.left = e->left,.image = kind,.group_leaf = i,.ncols = 1,.col_leaf = {i},.col_type = {elem}};
		return true;
	}
	return false;
}

Oid
sift_agg_elem_fn_oid(SiftAggElemFn fn)
{
	switch (fn)
	{
		case SAGG_E_EACH:
			return F_JSONB_EACH;
		case SAGG_E_EACH_TEXT:
			return F_JSONB_EACH_TEXT;
		case SAGG_E_ELEMS_TEXT:
			return F_JSONB_ARRAY_ELEMENTS_TEXT;
		case SAGG_E_OBJECT_KEYS:
			return F_JSONB_OBJECT_KEYS;
		default:
			return F_JSONB_TO_RECORDSET;
	}
}

static int
length_lane(const FuncExpr *f)
{
	if (f->funcid == F_CARDINALITY)
		return 1;
	if (f->funcid == F_ARRAY_LENGTH && IsA(lsecond(f->args), Const))
	{
		const Const *dim = lsecond_node(Const, f->args);

		if (!dim->constisnull && DatumGetInt32(dim->constvalue) == 1)
			return 2;
	}
	return 0;
}

static int
length_leaf(const AggPlan *p, const Expr *arg, int lane)
{
	const SiftAggXElem *e = &p->xseed->elem;
	const Var  *v = (const Var *) arg;

	if (!IsA(arg, Var) || v->varno != p->rel->relid || v->varlevelsup != 0 || v->varattno <= 0)
		return -1;
	if (p->index == NULL)
		return v->varattno == e->attno && lane == 1 ? e->group_leaf : -1;
	for (int a = 1; a <= p->index->ncolumns; a++)
		if (p->index->indexkeys[a - 1] == v->varattno)
		{
			const int head = p->leaves.first[a];

			if (sift_col_def_arrlen_head(&p->leaves.schema->cols[head]))
				return head + lane;
			if (a == e->attno && lane == 1)
				return e->group_leaf;
		}
	return -1;
}

static Node *
length_vars(Node *n, AggPlan *p)
{
	if (n != NULL && IsA(n, FuncExpr))
	{
		const FuncExpr *f = (const FuncExpr *) n;
		const int lane = length_lane(f);
		const int leaf = lane == 0 ? -1 : length_leaf(p, linitial(f->args), lane);

		if (leaf >= 0 && leaf < SIFT_AGG_JVIRT_SPAN)
			return (Node *) makeVar(p->rel->relid, SIFT_AGG_JHELD_VATT + leaf, INT4OID, -1, InvalidOid, 0);
	}
	return expression_tree_mutator(n, length_vars, p);
}

Expr *
sift_agg_unnest_length_vars(AggPlan *p, Expr *qual)
{
	if (p->xseed == NULL || !p->xseed->unnest || p->xseed->elem.fn != SAGG_E_UNNEST || p->xseed->elem.group_leaf < 0)
		return qual;
	return (Expr *) length_vars((Node *) qual, p);
}

SiftVec
sift_agg_unnest_cardinality(const SiftArrayLayout *layout, const uint64 *valid, int64 *values)
{
	for (uint32 i = 0; i < layout->n_parents; i++)
		values[i] = layout->lengths[i];
	return (SiftVec) {.type = SVEC_I64,.len = layout->n_parents,.data = values,.valid = (uint64 *) valid,.all_valid = valid == NULL,.dense = true};
}
