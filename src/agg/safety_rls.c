/*
 * agg/safety_rls.c - row-level security and security-barrier guards of agg/safety.h.
 */
#include "postgres.h"

#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "utils/rls.h"

#include "agg/agg.h"
#include "agg/safety.h"

typedef struct RlsWalk
{
	const Query *query;			/* whose range table the entries are of: the one that holds their permission info */
} RlsWalk;

typedef struct RlsRootMemo
{
	MemoryContextCallback gone;
	const PlannerInfo *root;
	const Query *parse;
	bool		has_rls;
} RlsRootMemo;

static RlsRootMemo *rls_memos[8];
static int rls_memo_next;

static void
rls_memo_gone(void *arg)
{
	for (int i = 0; i < lengthof(rls_memos); i++)
		if (rls_memos[i] == arg)
			rls_memos[i] = NULL;
}

static bool query_has_rls(const Query *q);

/*
 * the role the policies of the entry apply to is the owner of the view it is read through, else the invoking one. A scan of the columns of an index refuses a table with row security
 * for the invoking role whoever owns the view (invoker_too); a read of the scope indexes alone is the view's own rows, and PostgreSQL applies the policies of the owner only.
 */
static bool
rte_has_rls(const Query *q, const RangeTblEntry *rte, bool invoker_too)
{
	Oid			view_owner = InvalidOid;

	if (rte == NULL)
		return true;
	if (rte->security_barrier || rte->securityQuals != NIL)
		return true;
	if (rte->rtekind != RTE_RELATION)
		return false;
	if (rte->perminfoindex > 0 && rte->perminfoindex <= list_length(q->rteperminfos))
		view_owner = getRTEPermissionInfo(q->rteperminfos, (RangeTblEntry *) rte)->checkAsUser;
	return check_enable_rls(rte->relid, view_owner, true) == RLS_ENABLED ||
		(invoker_too && OidIsValid(view_owner) && check_enable_rls(rte->relid, InvalidOid, true) == RLS_ENABLED);
}

static bool
rls_walker(Node *node, RlsWalk *w)
{
	if (node == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(node, false);
	if (IsA(node, Query))
		return query_has_rls((Query *) node);
	return expression_tree_walker(node, rls_walker, w);
}

static bool
query_has_rls(const Query *q)
{
	if (q->hasRowSecurity)
		return true;
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		if (rte_has_rls(q, rte, true))
			return true;
		if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL &&
			query_has_rls(rte->subquery))
			return true;
	}
	foreach_node(CommonTableExpr, cte, q->cteList)
		if (IsA(cte->ctequery, Query) && query_has_rls((const Query *) cte->ctequery))
			return true;
	if (q->hasSubLinks)
	{
		RlsWalk		w = {.query = q};

		return query_tree_walker((Query *) q, rls_walker, &w,
								 QTW_IGNORE_RT_SUBQUERIES | QTW_IGNORE_CTE_SUBQUERIES | QTW_IGNORE_JOINALIASES);
	}
	return false;
}

bool
agg_query_rte_has_rls(const Query *q, const RangeTblEntry *rte)
{
	return rte_has_rls(q, rte, false);
}

bool
agg_rte_has_rls(PlannerInfo *root, const RangeTblEntry *rte)
{
	return root == NULL || root->parse == NULL || rte_has_rls(root->parse, rte, true);
}

bool
agg_rel_security_ok(PlannerInfo *root, RelOptInfo *rel)
{
	if (agg_rte_has_rls(root, planner_rt_fetch(rel->relid, root)) || root->qual_security_level > 0)
		return false;
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		if (ri->security_level > 0)
			return false;
	return true;
}

bool
agg_query_has_rls(PlannerInfo *root)
{
	RlsRootMemo *m;
	MemoryContext old;

	if (root == NULL || root->parse == NULL)
		return true;
	for (int i = 0; i < lengthof(rls_memos); i++)
		if (rls_memos[i] != NULL && rls_memos[i]->root == root && rls_memos[i]->parse == root->parse)
			return rls_memos[i]->has_rls;
	old = MemoryContextSwitchTo(root->planner_cxt);
	m = palloc0(sizeof(*m));
	m->root = root;
	m->parse = root->parse;
	m->has_rls = query_has_rls(root->parse);
	m->gone = (MemoryContextCallback) {.func = rls_memo_gone,.arg = m};
	MemoryContextRegisterResetCallback(root->planner_cxt, &m->gone);
	MemoryContextSwitchTo(old);
	rls_memos[rls_memo_next++ & (lengthof(rls_memos) - 1)] = m;
	return m->has_rls;
}

bool
agg_query_reads_rls(const Query *q)
{
	return query_has_rls(q);
}

bool
agg_relid_has_rls(Oid relid)
{
	return check_enable_rls(relid, InvalidOid, true) != RLS_NONE;
}
