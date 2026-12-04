/*
 * agg/order/rank_plan.c - where the finished plan of a statement that runs the aggregate scan sorts many rows, Sift Sort (agg/order/rank.c) sorts them
 *
 * What the Sort does that the node does not do, it leaves to the Sort: a Sort under a Limit stays (the bounded heapsort), so does one under a Gather or in a subplan a worker may run, one of
 * few rows expected and one of a single key the Sort compares as an integer.
 */
#include "postgres.h"

#include "nodes/extensible.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/sortsupport.h"

#include "agg/order/order.h"

/* the Sort stays above this many keys */
#define RANK_MAX_KEYS 8

/* a key the node gives an id by its bytes: a type of fixed length or a varlena */
static bool
rank_key_ok(Oid typid)
{
	int16		len;
	bool		byval;

	get_typlenbyval(typid, &len, &byval);
	return len != -2 && (!byval || (len >= 1 && len <= (int16) sizeof(Datum)));
}

/* the sort support of the key compares the datum as an integer: one such key is sorted by the Sort at about the price of the node's own work */
static bool
int_compare(Oid sortop, Oid collation)
{
	SortSupportData ssup = {0};

	ssup.ssup_cxt = CurrentMemoryContext;
	ssup.ssup_collation = collation;
	PrepareSortSupportFromOrderingOp(sortop, &ssup);
	return ssup.comparator == ssup_datum_signed_cmp || ssup.comparator == ssup_datum_int32_cmp || ssup.comparator == ssup_datum_unsigned_cmp;
}

static bool
sort_keys_ok(const Sort *srt, const Plan *child)
{
	if (srt->numCols < 1 || srt->numCols > RANK_MAX_KEYS)
		return false;
	for (int i = 0; i < srt->numCols; i++)
	{
		const TargetEntry *tle = get_tle_by_resno(child->targetlist, srt->sortColIdx[i]);

		if (tle == NULL || !rank_key_ok(exprType((Node *) tle->expr)) || !OidIsValid(srt->sortOperators[i]))
			return false;
	}
	return srt->numCols > 1 || !int_compare(srt->sortOperators[0], srt->collations[0]);
}

/* the labels (name, junk, sort group) of the Sort's entries by their number: the planner sets them on the node it hands over, the entries of the child do not always carry them */
static TargetEntry **
labels_of(const Sort *srt, int *max_resno)
{
	TargetEntry **by_resno;

	*max_resno = 0;
	foreach_node(TargetEntry, stle, srt->plan.targetlist)
		*max_resno = Max(*max_resno, stle->resno);
	by_resno = palloc0((*max_resno + 1) * sizeof(TargetEntry *));
	foreach_node(TargetEntry, stle, srt->plan.targetlist)
		if (by_resno[stle->resno] == NULL)
			by_resno[stle->resno] = stle;
	return by_resno;
}

static Plan *
rank_node(Sort *srt)
{
	Plan	   *child = srt->plan.lefttree;
	CustomScan *cs = makeNode(CustomScan);
	List	   *att = NIL,
			   *op = NIL,
			   *coll = NIL,
			   *nf = NIL;
	int			resno = 1,
				max_resno;
	TargetEntry **by_resno = labels_of(srt, &max_resno);

	for (int i = 0; i < srt->numCols; i++)
	{
		att = lappend_int(att, srt->sortColIdx[i]);
		op = lappend_oid(op, srt->sortOperators[i]);
		coll = lappend_oid(coll, srt->collations[i]);
		nf = lappend_int(nf, srt->nullsFirst[i]);
	}
	cs->scan.plan.startup_cost = srt->plan.startup_cost;
	cs->scan.plan.total_cost = srt->plan.total_cost;
	cs->scan.plan.plan_rows = srt->plan.plan_rows;
	cs->scan.plan.plan_width = srt->plan.plan_width;
	cs->scan.plan.parallel_safe = srt->plan.parallel_safe;
	cs->scan.plan.plan_node_id = srt->plan.plan_node_id;
	cs->scan.plan.initPlan = srt->plan.initPlan;
	cs->scan.plan.extParam = srt->plan.extParam;
	cs->scan.plan.allParam = srt->plan.allParam;
	cs->flags = CUSTOMPATH_SUPPORT_BACKWARD_SCAN | CUSTOMPATH_SUPPORT_MARK_RESTORE;
	cs->custom_plans = list_make1(child);
	/*
	 * The columns of the child, as a Sort has them (OUTER_VAR): the child is also the node's lefttree, which only EXPLAIN reads (the deparse of the columns of the plans above goes
	 * through the node to the child), and the executor starts the custom plan alone
	 */
	foreach_node(TargetEntry, ctle, child->targetlist)
	{
		const Node *e = (Node *) ctle->expr;
		const TargetEntry *tle = resno <= max_resno && by_resno[resno] != NULL ? by_resno[resno] : ctle;
		TargetEntry *t = makeTargetEntry((Expr *) makeVar(INDEX_VAR, resno, exprType(e), exprTypmod(e), exprCollation(e), 0), resno, tle->resname, tle->resjunk);

		t->ressortgroupref = tle->ressortgroupref;
		cs->scan.plan.targetlist = lappend(cs->scan.plan.targetlist, t);
		cs->custom_scan_tlist = lappend(cs->custom_scan_tlist,
										makeTargetEntry((Expr *) makeVar(OUTER_VAR, resno, exprType(e), exprTypmod(e), exprCollation(e), 0), resno, tle->resname, tle->resjunk));
		resno++;
	}
	cs->scan.plan.lefttree = child;
	cs->custom_private = list_make4(att, op, coll, nf);
	cs->methods = &sift_agg_rank_plan_methods;
	return &cs->scan.plan;
}

/* the nodes ExecSetTupleBound passes a Limit's bound through: a Sort below them sorts for the first rows only */
static bool
passes_bound(const Plan *p)
{
	return IsA(p, SubqueryScan) || IsA(p, Result) || IsA(p, Gather) || IsA(p, GatherMerge);
}

static Plan *rank_walk(Plan *p, bool bound, bool parallel);

static void
rank_walk_list(List *plans, bool parallel)
{
	ListCell   *lc;

	foreach(lc, plans)
		lfirst(lc) = rank_walk(lfirst(lc), false, parallel);
}

static Plan *
rank_walk(Plan *p, bool bound, bool parallel)
{
	bool		below;

	if (p == NULL)
		return NULL;
	below = IsA(p, Limit) || (bound && passes_bound(p));
	parallel = parallel || IsA(p, Gather) || IsA(p, GatherMerge);
	p->lefttree = rank_walk(p->lefttree, below, parallel);
	p->righttree = rank_walk(p->righttree, false, parallel);
	switch (nodeTag(p))
	{
		case T_SubqueryScan:
			((SubqueryScan *) p)->subplan = rank_walk(((SubqueryScan *) p)->subplan, below, parallel);
			break;
		case T_Append:
			rank_walk_list(((Append *) p)->appendplans, parallel);
			break;
		case T_MergeAppend:
			rank_walk_list(((MergeAppend *) p)->mergeplans, parallel);
			break;
		case T_CustomScan:
			rank_walk_list(((CustomScan *) p)->custom_plans, parallel);
			break;
		case T_Sort:
			if (!bound && !parallel && p->plan_rows >= SIFT_RANK_MIN_ROWS && p->lefttree != NULL && sort_keys_ok((Sort *) p, p->lefttree))
				return rank_node((Sort *) p);
			break;
		default:
			break;
	}
	return p;
}

void
sift_agg_rank_sorts(PlannedStmt *stmt)
{
	ListCell   *lc;

	stmt->planTree = rank_walk(stmt->planTree, false, false);
	foreach(lc, stmt->subplans)
		lfirst(lc) = rank_walk(lfirst(lc), false, stmt->parallelModeNeeded && lfirst(lc) != NULL && ((Plan *) lfirst(lc))->parallel_safe);
}
