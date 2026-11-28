/*
 * agg/plan/order.c - the paths of SiftAggV6 whose groups leave sorted (agg/group/order.h), so that no Sort is planned above the node: for the ORDER BY, the window or the DISTINCT of the
 * statement that groups, and, from the pathlist hook of a sub-select (an inlined CTE), for the order the query that reads its groups sorts them by (its ORDER BY, its window, its ordered
 * aggregates). An order is offered when every pathkey orders by a key of the groups, by a COALESCE of a key and a constant (its NULL group sorts as the constant), or by a constant.
 * The path pays what a Sort of the groups pays, less the Sort's handing out of its rows.
 */
#include "postgres.h"

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "parser/parsetree.h"

#include "agg/agg.h"
#include "agg/join/push.h"
#include "agg/plan/int.h"
#include "agg/settings.h"
#include "core/compat.h"

static set_rel_pathlist_hook_type prev_pathlist_hook;

/* The order being built: the items of the spec and the constant each one's NULLs sort as */
typedef struct OrderBuild
{
	SiftV6Spec *s;
	const List *scan_tlist;
	List	   *subst;
	bool		any_subst;
} OrderBuild;

static Node *
strip_nulling(Node *n, void *context)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		v->varnullingrels = NULL;
		return (Node *) v;
	}
	if (IsA(n, PlaceHolderVar))
	{
		PlaceHolderVar *ph = (PlaceHolderVar *) expression_tree_mutator(n, strip_nulling, context);

		ph->phnullingrels = NULL;
		return (Node *) ph;
	}
	return expression_tree_mutator(n, strip_nulling, context);
}

/* e as the scan tlist writes a key: no relabeling, no nulling of an outer join or of a grouping set */
static Expr *
bare(Expr *e)
{
	while (IsA(e, RelabelType))
		e = ((RelabelType *) e)->arg;
	return (Expr *) strip_nulling((Node *) e, NULL);
}

/* the position of the key of the groups that e is (-1: none) */
static int
key_pos(const OrderBuild *b, Expr *e)
{
	for (int i = 0; i < b->s->nkeys; i++)
		if (equal(bare(((TargetEntry *) list_nth(b->scan_tlist, i))->expr), e))
			return i;
	return -1;
}

/* One more item that orders the groups by e as pathkey pk does (type: the type pk compares); false when e is no key, nor a COALESCE of a key and a constant. A constant needs no item */
static bool
add_item(OrderBuild *b, Expr *e, const PathKey *pk, Oid type)
{
	Const	   *subst = NULL;
	int			pos;
	Oid			sortop;

	e = bare(e);
	if (IsA(e, Const))
		return true;
	pos = key_pos(b, e);
	if (pos < 0 && IsA(e, CoalesceExpr) && list_length(((CoalesceExpr *) e)->args) == 2 && IsA(lsecond(((CoalesceExpr *) e)->args), Const))
	{
		subst = lsecond(((CoalesceExpr *) e)->args);
		pos = key_pos(b, linitial(((CoalesceExpr *) e)->args));
		if (pos >= 0 && (subst->constisnull || subst->consttype != exprType(linitial(((CoalesceExpr *) e)->args))))
			return false;
	}
	sortop = sift_pathkey_sortop(pk, type);
	if (pos < 0 || b->s->nord == SIFT_V6_MAX_TOPK_ITEMS || !OidIsValid(sortop))
		return false;
	b->s->ord[b->s->nord++] = (SiftV6TopKItem) {.pos = pos,.sortop = sortop,.collid = pk->pk_eclass->ec_collation,.nulls_first = pk->pk_nulls_first};
	b->subst = lappend(b->subst, subst);
	b->any_subst |= subst != NULL;
	return true;
}

/* The spec of a serial path of the groups (of the scan, or of the scan a join pushes its keys into) that may leave them in an order, with no order: NULL for any other. A path in an order of its own is one of the orders offered for the statement, which another order replaces */
static SiftV6Spec *
orderable_spec(const Path *path)
{
	const CustomPath *cp = (const CustomPath *) path;
	SiftV6Spec *s;

	if (!IsA(path, CustomPath) || (cp->methods != sift_v6_group_path_methods() && cp->methods != sift_v6_push_path_methods()) || path->parallel_aware)
		return NULL;
	s = sift_v6_spec_unpack(linitial(cp->custom_private), NULL);
	if (s->topk > 0 || s->rows || s->lock_k > 0 || s->par_strategy != 0 || s->nkeys == 0)
		return NULL;
	s->nord = 0;
	s->ord_subst = NIL;
	return s;
}

/*
 * The copy of cp whose groups leave in the order b built (pathkeys: the order as the planner of root names it), priced as a Sort of them that hands no rows out. A path in an order already
 * paid that sort: the order that replaces it is the same sort of the same groups by other keys
 */
static CustomPath *
ordered_copy(PlannerInfo *root, const CustomPath *cp, OrderBuild *b, List *pathkeys)
{
	CustomPath *top = makeNode(CustomPath);

	*top = *cp;
	top->path.pathkeys = pathkeys;
	if (cp->path.pathkeys == NIL)
	{
		const Path *sort = &create_sort_path(root, cp->path.parent, (Path *) &cp->path, pathkeys, -1.0)->path;

		top->path.startup_cost = sort->startup_cost;
		top->path.total_cost = Max(sort->total_cost - sift_v6_forced(cpu_operator_cost * sort->rows), sort->startup_cost);
#if PG_VERSION_NUM >= 180000
		top->path.disabled_nodes = sort->disabled_nodes;
#endif
	}
	b->s->ord_subst = b->any_subst ? b->subst : NIL;
	top->custom_private = list_copy(cp->custom_private);
	linitial(top->custom_private) = sift_v6_spec_pack(b->s);
	return top;
}

/* The items of the pathkeys of the statement that groups, each by a member of its class that is a key */
static bool
own_items(OrderBuild *b, List *pathkeys)
{
	foreach_node(PathKey, pk, pathkeys)
	{
		bool		found = false;

		foreach_node(EquivalenceMember, em, pk->pk_eclass->ec_members)
			if (!em->em_is_child && (found = add_item(b, em->em_expr, pk, em->em_datatype)))
				break;
		if (!found)
			return false;
	}
	return true;
}

/* The orders the statement that groups sorts its groups by: its window, its DISTINCT, its ORDER BY, and extra */
static List *
wanted_orders(PlannerInfo *root, List *extra)
{
	List	   *wanted = NIL;

	foreach_ptr(List, pathkeys, list_make4(root->window_pathkeys, root->distinct_pathkeys, root->sort_pathkeys, extra))
		if (pathkeys != NIL && !list_member(wanted, pathkeys))
			wanted = lappend(wanted, pathkeys);
	return wanted;
}

/* The copies of the path of the groups that leave them in each order wanted the node can give */
static void
add_ordered(PlannerInfo *root, RelOptInfo *out, const CustomPath *cp, List *wanted)
{
	if (cp->path.rows < 2 || orderable_spec(&cp->path) == NULL)
		return;
	foreach_ptr(List, pathkeys, wanted)
	{
		OrderBuild	b = {.s = orderable_spec(&cp->path),.scan_tlist = lsecond(cp->custom_private)};

		if (own_items(&b, pathkeys))
			add_path(out, &ordered_copy(root, cp, &b, pathkeys)->path);
	}
}

/* As a Sort is planned over the cheapest path of the groups only (create_ordered_paths), so is the order of the node */
void
sift_v6_order_paths(PlannerInfo *root, RelOptInfo *out)
{
	Path	   *cheapest = NULL;

	foreach_ptr(Path, path, out->pathlist)
		if (cheapest == NULL || path->total_cost < cheapest->total_cost)
			cheapest = path;
	if (cheapest != NULL && IsA(cheapest, CustomPath))
		add_ordered(root, out, (const CustomPath *) cheapest, wanted_orders(root, NIL));
}

void
sift_v6_order_push_paths(PlannerInfo *root, RelOptInfo *out, const CustomPath *cp)
{
	add_ordered(root, out, cp, wanted_orders(root, root->group_pathkeys));
}

/* The expression of the sub-select that the column of rel a member of the parent's class is (NULL: none) */
static Expr *
sub_column(const RelOptInfo *rel, const EquivalenceMember *em)
{
	const Var  *v = (const Var *) bare(em->em_expr);
	const TargetEntry *te;

	if (!IsA(v, Var) || v->varno != rel->relid || v->varlevelsup != 0 || v->varattno <= 0)
		return NULL;
	te = get_tle_by_resno(rel->subroot->parse->targetList, v->varattno);
	return te != NULL && !te->resjunk ? te->expr : NULL;
}

/* The items of the parent's pathkeys, each by a member that is a column of the sub-select rel */
static bool
parent_items(OrderBuild *b, const RelOptInfo *rel, List *pathkeys)
{
	foreach_node(PathKey, pk, pathkeys)
	{
		bool		found = false;

		foreach_node(EquivalenceMember, em, pk->pk_eclass->ec_members)
		{
			Expr	   *col = em->em_is_child ? NULL : sub_column(rel, em);

			if (col != NULL && (found = add_item(b, col, pk, em->em_datatype)))
				break;
		}
		if (!found)
			return false;
	}
	return true;
}

/* path over the ordered copy of the group path at its bottom, under the projections the sub-select puts over the groups; NULL when there is anything else */
static Path *
reorder_chain(PlannerInfo *subroot, const RelOptInfo *rel, Path *path, List *pathkeys)
{
	SiftV6Spec *s;
	OrderBuild	b;
	Path	   *below;
	ProjectionPath *pp;

	if (IsA(path, ProjectionPath))
	{
		below = reorder_chain(subroot, rel, ((ProjectionPath *) path)->subpath, pathkeys);
		if (below == NULL)
			return NULL;
		pp = create_projection_path(subroot, path->parent, below, path->pathtarget);
		return &pp->path;
	}
	if ((s = orderable_spec(path)) == NULL)
		return NULL;
	b = (OrderBuild) {.s = s,.scan_tlist = lsecond(((CustomPath *) path)->custom_private)};
	return parent_items(&b, rel, pathkeys) ? &ordered_copy(subroot, (CustomPath *) path, &b, NIL)->path : NULL;
}

/* The scan of the sub-select gives its columns as they are, which it does not pay to project (set_subquery_pathlist) */
static bool
trivial_target(const RelOptInfo *rel, Index rti)
{
	int			attno = 1;

	foreach_ptr(Node, n, rel->reltarget->exprs)
		if (!IsA(n, Var) || ((Var *) n)->varno != rti || ((Var *) n)->varattno != attno++)
			return false;
	return attno == list_length(rel->subroot->parse->targetList) + 1;
}

/* The cheapest plan of the sub-select rel of groups leaves them in the order the parent asks for first (its query pathkeys): a scan of it that carries that order */
static void
order_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	RelOptInfo *final;
	Path	   *sub;

	if (prev_pathlist_hook)
		prev_pathlist_hook(root, rel, rti, rte);
	if (!sift_enable_agg || rte->rtekind != RTE_SUBQUERY || rel->subroot == NULL || root->query_pathkeys == NIL || rel->reloptkind != RELOPT_BASEREL)
		return;
	final = fetch_upper_rel(rel->subroot, UPPERREL_FINAL, NULL);
	if (final->cheapest_total_path != NULL && (sub = reorder_chain(rel->subroot, rel, final->cheapest_total_path, root->query_pathkeys)) != NULL)
		add_path(rel, (Path *) create_subqueryscan_path(root, rel, sub, trivial_target(rel, rti), root->query_pathkeys, rel->lateral_relids));
}

void
sift_v6_order_init(void)
{
	prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = order_pathlist;
}
