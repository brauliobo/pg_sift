/*
 * agg/unnest/table_elems.c - the elements of an unnest over a sift_table (agg/unnest/jsonb.h) whose array no declared leaves hold: every row is read again by its address and its array taken apart
 * with the function of the statement itself (unnest, jsonb_to_recordset, jsonb_array_elements_text, jsonb_array_elements read by members, jsonb_each and jsonb_each_text), so the columns of the
 * elements need no leaf: unnest has the one element, a recordset the columns it declares, jsonb_array_elements_text the text of each element, the members of jsonb_array_elements are added as the
 * statement reads them, and a member of a map is its key and its value read as a float8 (a cast of the jsonb or of its text). A jsonpath test has none: the call itself decides each row.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"

#include "agg/unnest/jsonb.h"

bool
sift_agg_table_elem_type(Oid t)
{
	return t == TEXTOID || t == INT2OID || t == INT4OID || t == INT8OID || t == FLOAT8OID;
}

/* the declared columns of jsonb_to_recordset, of the types the vectors of the elements hold */
static bool
seed_declared(SiftAggXElem *e, const SiftAggElemRte *rte, List **names)
{
	int			c = 0;

	foreach_node(String, n, rte->names)
	{
		const Oid	t = list_nth_oid(rte->types, c);

		if (!sift_agg_table_elem_type(t))
			return false;
		e->col_leaf[c] = -1;
		e->col_type[c++] = t;
		*names = lappend(*names, makeString(pstrdup(strVal(n))));
	}
	e->ncols = c;
	return true;
}

bool
sift_agg_table_elems_seed(const AggPlan *p, SiftAggXElem *e, const SiftAggElemRte *rte, List **names)
{
	const Var  *v = (const Var *) rte->base;

	if (!IsA(v, Var) || v->varattno <= 0 || v->varattno > p->sch.natts || (rte->fn != SAGG_E_UNNEST && v->vartype != JSONBOID))
		return false;
	e->attno = v->varattno;
	e->group_leaf = e->col_leaf[0] = -1;
	e->ncols = 0;
	switch (rte->fn)
	{
		case SAGG_E_UNNEST:
			e->col_type[0] = rte->elem;
			e->ncols = 1;
			return rte->key == NULL;
		case SAGG_E_RECORDSET:
			return seed_declared(e, rte, names);
		case SAGG_E_ELEMS_TEXT:
		case SAGG_E_OBJECT_KEYS:
			e->col_type[0] = TEXTOID;
			e->ncols = 1;
			*names = list_make1(makeString(pstrdup(rte->fn == SAGG_E_OBJECT_KEYS ? "jsonb_object_keys" : "value")));
			return true;
		case SAGG_E_MEMBERS:
		case SAGG_E_PATH:
		case SAGG_E_ELEMS_INT:
			return true;
		case SAGG_E_EACH:
		case SAGG_E_EACH_TEXT:
			e->col_leaf[1] = -1;
			e->col_type[0] = TEXTOID;
			e->col_type[1] = FLOAT8OID;
			e->ncols = 2;
			return true;
		default:
			return false;
	}
}
