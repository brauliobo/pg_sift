/*
 * agg/unique_key.c - whether a unique index of a table holds only given columns (agg/unique_key.h)
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "catalog/pg_attribute.h"
#include "catalog/pg_index.h"
#include "optimizer/optimizer.h"
#include "optimizer/restrictinfo.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"

#include "agg/plan/int.h"
#include "agg/unique_key.h"

/* a column of a relation one of its conditions ties to a constant or a parameter, with the operator and the collation it compares them with */
typedef struct Pinned
{
	AttrNumber	attno;
	Oid			opno;
	Oid			collid;
} Pinned;

bool
sift_agg_att_not_null(Oid relid, int att)
{
	HeapTuple	tup = SearchSysCache2(ATTNUM, ObjectIdGetDatum(relid), Int16GetDatum(att));
	bool		notnull = HeapTupleIsValid(tup) && ((Form_pg_attribute) GETSTRUCT(tup))->attnotnull;

	if (HeapTupleIsValid(tup))
		ReleaseSysCache(tup);
	return notnull;
}

bool
sift_agg_unique_key(Oid relid, int nkey, int nord, const int *atts, List **cols)
{
	Relation	rel = table_open(relid, AccessShareLock);
	List	   *indexes = RelationGetIndexList(rel);
	bool		found = false;

	foreach_oid(indexoid, indexes)
	{
		HeapTuple	tup = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(indexoid));
		Form_pg_index ix;
		int			n;

		if (!HeapTupleIsValid(tup))
			continue;
		ix = (Form_pg_index) GETSTRUCT(tup);
		/* as the planner's own use of an index (get_relation_info): one that is not valid yet, is deferrable, partial or on an expression proves nothing */
		if (ix->indisunique && ix->indimmediate && ix->indisvalid && ix->indislive && ix->indnkeyatts > 0 &&
			heap_attisnull(tup, Anum_pg_index_indpred, NULL) && heap_attisnull(tup, Anum_pg_index_indexprs, NULL) &&
			(!ix->indcheckxmin || TransactionIdPrecedes(HeapTupleHeaderGetXmin(tup->t_data), TransactionXmin)))
		{
			for (n = 0; n < ix->indnkeyatts; n++)
			{
				int			k = 0;

				while (k < nkey + nord && atts[k] != ix->indkey.values[n])
					k++;
				if (k == nkey + nord || (k >= nkey && !ix->indnullsnotdistinct && !sift_agg_att_not_null(relid, atts[k])))
					break;
			}
			found = n == ix->indnkeyatts;
			for (n = 0; found && cols != NULL && n < ix->indnkeyatts; n++)
				*cols = lappend_int(*cols, ix->indkey.values[n]);
		}
		ReleaseSysCache(tup);
		if (found)
			break;
	}
	list_free(indexes);
	table_close(rel, AccessShareLock);
	return found;
}

static List *
pinned_cols(const RelOptInfo *rel)
{
	List	   *pinned = NIL;

	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
	{
		const OpExpr *op = (const OpExpr *) ri->clause;
		const Var  *v;
		Node	   *value;
		Oid			opno;

		if (!IsA(op, OpExpr) || list_length(op->args) != 2)
			continue;
		v = sift_agg_plain_var(linitial(op->args));
		value = lsecond(op->args);
		opno = op->opno;
		if (v == NULL)
		{
			v = sift_agg_plain_var(value);
			value = linitial(op->args);
			opno = get_commutator(opno);
		}
		if (v != NULL && (Index) v->varno == rel->relid && v->varattno > 0 && OidIsValid(opno) &&
			((IsA(value, Const) && !((Const *) value)->constisnull) || (IsA(value, Param) && ((Param *) value)->paramkind == PARAM_EXTERN)))
		{
			Pinned	   *pin = palloc(sizeof(*pin));

			*pin = (Pinned) {.attno = v->varattno,.opno = opno,.collid = op->inputcollid};
			pinned = lappend(pinned, pin);
		}
	}
	return pinned;
}

/* key column k of ix is pinned to one value as the index compares it: a btree equality of its family, under its collation or one whose equal strings are the same string */
static bool
pinned_key(const List *pinned, const IndexOptInfo *ix, int k)
{
	foreach_ptr(Pinned, pin, pinned)
		if (pin->attno == ix->indexkeys[k] && get_op_opfamily_strategy(pin->opno, ix->opfamily[k]) == BTEqualStrategyNumber &&
			(!OidIsValid(pin->collid) || pin->collid == ix->indexcollations[k] || get_collation_isdeterministic(pin->collid)))
			return true;
	return false;
}

static bool
att_among(AttrNumber att, int n, const AttrNumber *atts)
{
	for (int i = 0; i < n; i++)
		if (atts[i] == att && att != InvalidAttrNumber)
			return true;
	return false;
}

bool
sift_agg_rel_unique_on(const RelOptInfo *rel, int n, const AttrNumber *atts)
{
	List	   *pinned = pinned_cols(rel);
	List	   *clauses = extract_actual_clauses(rel->baserestrictinfo, false);

	foreach_ptr(IndexOptInfo, ix, rel->indexlist)
	{
		bool		all = ix->unique && ix->immediate && ix->indexprs == NIL && !ix->hypothetical && ix->nkeycolumns > 0 &&
			(ix->indpred == NIL || predicate_implied_by(ix->indpred, clauses, false));

		for (int k = 0; all && k < ix->nkeycolumns; k++)
			all = att_among(ix->indexkeys[k], n, atts) || pinned_key(pinned, ix, k);
		if (all)
			return true;
	}
	return false;
}
