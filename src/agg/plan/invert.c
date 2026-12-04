/*
 * agg/plan/invert.c - a rewrite of a statement before it is planned (agg/plan/flat_rewrite.h) that leaves the aggregate scan a statement it takes:
 * `count(*) FROM parent p WHERE EXISTS (SELECT .. FROM child c WHERE c.fk = p.key AND q)`, p.key unique and an integer, counts the keys of the children that have a parent: the
 * scan reads the child alone, `count(DISTINCT c.fk) .. WHERE q AND EXISTS (the parent of c.fk)`, which a connected index answers from its found flag and an index of the parent from
 * its rows as a lookup, where the plan as written reads the child for every parent or loads its rows into a semi table. A NULL key matches no row either way. NOT EXISTS is the
 * parents the conditions keep less those keys.
 */
#include "postgres.h"

#include "catalog/namespace.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "parser/parse_oper.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/jsonpath.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/safety.h"
#include "agg/unique_key.h"

/* the statement `SELECT count(*) FROM parent WHERE [NOT] EXISTS (<child tied by its key>) AND <the parent's conditions>` */
typedef struct Invert
{
	TargetEntry *count;			/* count(*), the one column of the statement */
	Query	   *sub;			/* the child's sub-select */
	OpExpr	   *eq;				/* child.fk = parent.key */
	Var		   *ckey;
	Var		   *pkey;
	List	   *crest;			/* the child's other conditions */
	List	   *prest;			/* the parent's conditions */
	bool		not;
} Invert;

/* count(*) alone: its entry */
static TargetEntry *
counts_rows(const Query *q)
{
	TargetEntry *te = list_length(q->targetList) == 1 ? linitial_node(TargetEntry, q->targetList) : NULL;
	const Aggref *a = te != NULL ? (const Aggref *) te->expr : NULL;

	return a != NULL && IsA(a, Aggref) && a->aggfnoid == F_COUNT_ && a->agglevelsup == 0 && a->aggfilter == NULL && a->aggorder == NIL && a->aggdistinct == NIL ? te : NULL;
}

/* one plain table, one count(*), nothing but a WHERE */
static bool
count_of_table(const Query *q)
{
	const RangeTblEntry *rte;

	if (q->commandType != CMD_SELECT || !q->hasAggs || !q->hasSubLinks || q->hasWindowFuncs || q->hasTargetSRFs || q->setOperations != NULL || q->cteList != NIL ||
		q->rowMarks != NIL || q->groupClause != NIL || q->groupingSets != NIL || q->havingQual != NULL || q->distinctClause != NIL || q->sortClause != NIL ||
		q->limitCount != NULL || q->limitOffset != NULL || list_length(q->rtable) != 1 || list_length(q->jointree->fromlist) != 1 ||
		!IsA(linitial(q->jointree->fromlist), RangeTblRef) || q->jointree->quals == NULL)
		return false;
	rte = rt_fetch(1, q->rtable);
	return rte->rtekind == RTE_RELATION && rte->relkind == RELKIND_RELATION && !has_subclass(rte->relid);
}

/* the sub-select of one table tied to the parent by one equality of an integer key: the child's other conditions read it alone */
static bool
child_tie(Invert *iv, Query *sq)
{
	List	   *eqs;

	if (!sift_agg_one_table(sq) || sq->groupClause != NIL || sq->hasAggs || !sift_agg_split_ties(sq, &eqs, &iv->crest) || list_length(eqs) != 1)
		return false;
	iv->eq = linitial_node(OpExpr, eqs);
	sift_agg_key_equality((Node *) iv->eq, &iv->ckey, &iv->pkey);
	iv->sub = sq;
	return iv->pkey->varno == 1 && (iv->ckey->vartype == INT2OID || iv->ckey->vartype == INT4OID || iv->ckey->vartype == INT8OID);
}

/* the parent's key unique (a NULL key matches no child either way), one [NOT] EXISTS, the other conditions plain and unable to raise (the rewrite tests them on fewer rows) */
static bool
invert_of(Query *q, Invert *iv)
{
	SubLink    *link = NULL;

	*iv = (Invert) {.count = counts_rows(q)};
	if (iv->count == NULL || !count_of_table(q))
		return false;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) q->jointree->quals))
	{
		const bool	not = is_notclause(c);
		Node	   *n = not ? (Node *) get_notclausearg((Expr *) c) : c;

		if (link == NULL && IsA(n, SubLink) && ((SubLink *) n)->subLinkType == EXISTS_SUBLINK)
		{
			link = (SubLink *) n;
			iv->not = not;
		}
		else if (checkExprHasSubLink(c) || contain_volatile_functions(c) || agg_node_may_raise(c))
			return false;
		else
			iv->prest = lappend(iv->prest, c);
	}
	return link != NULL && child_tie(iv, castNode(Query, link->subselect)) && sift_agg_unique_key(rt_fetch(1, q->rtable)->relid, 1, 1, 0, &(SiftAggKey) {.expr = (Node *) iv->pkey,.opno = iv->eq->opno,.collid = iv->eq->inputcollid});
}

static Query *
new_select(const Query *like, List *rtable, List *perms, List *from, List *quals, Expr *out, char *name)
{
	Query	   *r = makeNode(Query);

	r->commandType = CMD_SELECT;
	r->querySource = QSRC_ORIGINAL;
	r->canSetTag = like->canSetTag;
	r->rtable = copyObject(rtable);
	r->rteperminfos = copyObject(perms);
	r->jointree = makeFromExpr(copyObject(from), (Node *) make_ands_explicit(quals));
	r->targetList = list_make1(makeTargetEntry(out, 1, name, false));
	return r;
}

static SubLink *
sublink_of(SubLinkType type, Query *sub)
{
	SubLink    *sl = makeNode(SubLink);

	sl->subLinkType = type;
	sl->subselect = (Node *) sub;
	sl->location = -1;
	return sl;
}

/* count(DISTINCT col) */
static Aggref *
count_distinct(const Var *col)
{
	Aggref	   *a = makeNode(Aggref);
	TargetEntry *arg = makeTargetEntry((Expr *) copyObject(col), 1, NULL, false);
	SortGroupClause *g = makeNode(SortGroupClause);

	arg->ressortgroupref = g->tleSortGroupRef = 1;
	get_sort_group_operators(col->vartype, true, true, false, &g->sortop, &g->eqop, NULL, &g->hashable);
	a->aggfnoid = F_COUNT_ANY;
	a->aggtype = INT8OID;
	a->aggargtypes = list_make1_oid(col->vartype);
	a->args = list_make1(arg);
	a->aggdistinct = list_make1(g);
	a->aggkind = AGGKIND_NORMAL;
	a->aggsplit = AGGSPLIT_SIMPLE;
	a->aggno = a->aggtransno = -1;
	a->location = -1;
	return a;
}

/* `SELECT count(DISTINCT c.fk) FROM child c WHERE <the child's conditions> AND EXISTS (SELECT 1 FROM parent p WHERE p.key = c.fk AND <the parent's conditions>)` */
static Query *
keys_query(const Query *q, const Invert *iv)
{
	OpExpr	   *eq = copyObject(iv->eq);
	Var		   *l = (Var *) strip_relabel(linitial(eq->args)),
			   *r = (Var *) strip_relabel(lsecond(eq->args));
	Query	   *parents,
			   *keys;

	l->varlevelsup = 1 - l->varlevelsup;
	r->varlevelsup = 1 - r->varlevelsup;
	parents = new_select(q, q->rtable, q->rteperminfos, q->jointree->fromlist, lcons(eq, copyObject(iv->prest)),
						 (Expr *) makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(1), false, true), NULL);
	keys = new_select(q, iv->sub->rtable, iv->sub->rteperminfos, iv->sub->jointree->fromlist,
					  lappend(copyObject(iv->crest), sublink_of(EXISTS_SUBLINK, parents)), (Expr *) count_distinct(iv->ckey), iv->count->resname);
	keys->hasAggs = keys->hasSubLinks = true;
	return keys;
}

/* the EXISTS: the keys alone, the statement's own fields kept; NOT EXISTS: the count of the parents its conditions keep, less those keys */
static void
invert_parents(Query *q, const Invert *iv)
{
	Query	   *keys = keys_query(q, iv);
	TargetEntry *te = iv->count;
	Oid			minus = OpernameGetOprid(list_make2(makeString("pg_catalog"), makeString("-")), INT8OID, INT8OID);

	if (iv->not)
	{
		te->expr = make_opclause(minus, INT8OID, false, te->expr, (Expr *) sublink_of(EXPR_SUBLINK, keys), InvalidOid, InvalidOid);
		((OpExpr *) te->expr)->opfuncid = get_opcode(minus);
		q->jointree->quals = (Node *) make_ands_explicit(iv->prest);
		return;
	}
	keys->queryId = q->queryId;
	keys->stmt_location = q->stmt_location;
	keys->stmt_len = q->stmt_len;
	*q = *keys;
}

bool
sift_agg_invert_parents(Query *q, bool apply)
{
	Invert		iv;

	if (!invert_of(q, &iv))
		return false;
	if (apply)
		invert_parents(q, &iv);
	return true;
}
