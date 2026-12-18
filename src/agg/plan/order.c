/*
 * agg/plan/order.c - the paths of Sift Aggregate whose groups leave sorted (agg/group/order.h), so that no Sort is planned above the node: for the ORDER BY, the window or the DISTINCT of the
 * statement that groups, and, from the pathlist hook of a sub-select (an inlined CTE), for the order the query that reads its groups sorts them by (its ORDER BY, its window, its ordered
 * aggregates), through the windows of sub-selects between them: a window keeps its partitions in one run when its parent sorts by its partition keys alone, and the groups sort by the
 * parent's keys, then the window's own. An order is offered when every pathkey orders by an expression of one key of the groups (the key, a COALESCE of it, a flag), or by a constant.
 * The path pays what a Sort of the groups pays, less the Sort's handing out of its rows.
 */
#include "postgres.h"

#include <float.h>

#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/join/push.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/safety.h"
#include "agg/settings.h"
#include "core/compat.h"
#include "core/limits.h"

static set_rel_pathlist_hook_type prev_pathlist_hook;

/* The order being built: the items of the spec and the expression of its key each one sorts by */
typedef struct OrderBuild
{
	SiftAggSpec *s;
	const List *scan_tlist;
	bool		paid;			/* the path already sorts its groups (an order of its own) */
	List	   *exprs;
	bool		any_expr;
} OrderBuild;

/* An item the order asks for: its pathkey, and the expressions that may give it where the path being reordered is planned, each with the type the pathkey compares it as */
typedef struct Want
{
	PathKey    *pk;
	List	   *exprs;
	List	   *types;
} Want;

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

/* An expression of one key the node can sort its groups by: the key, and over it constants, COALESCEs, IS NULL tests and operators that cannot fail (a flag: key = constant) */
typedef struct KeyRef
{
	const OrderBuild *b;
	int			pos;
	bool		ok;
} KeyRef;

static Node *
key_ref(Node *n, KeyRef *k)
{
	int			pos;

	if (n == NULL || !k->ok)
		return n;
	if (!IsA(n, RelabelType) && (pos = key_pos(k->b, (Expr *) n)) >= 0)
	{
		const Node *key = (const Node *) ((TargetEntry *) list_nth(k->b->scan_tlist, pos))->expr;

		k->ok = k->pos < 0 || k->pos == pos;
		k->pos = pos;
		return (Node *) makeVar(INDEX_VAR, pos + 1, exprType(key), exprTypmod(key), exprCollation(key), 0);
	}
	if (IsA(n, OpExpr))
		set_opfuncid((OpExpr *) n);
	k->ok = IsA(n, List) || IsA(n, Const) || IsA(n, RelabelType) || IsA(n, CoalesceExpr) || IsA(n, NullTest) || (IsA(n, OpExpr) && get_func_leakproof(((OpExpr *) n)->opfuncid));
	return expression_tree_mutator(n, key_ref, k);
}

/* One more item that orders the groups by e as pathkey pk does (type: the type pk compares); false when e is no expression of one key the node sorts by. A constant needs no item */
static bool
add_item(OrderBuild *b, Expr *e, const PathKey *pk, Oid type)
{
	KeyRef		k = {.b = b,.pos = -1,.ok = true};
	Expr	   *by;
	Oid			sortop;

	e = bare(e);
	if (IsA(e, Const))
		return true;
	by = (Expr *) key_ref((Node *) e, &k);
	sortop = sift_pathkey_sortop(pk, type);
	if (!k.ok || k.pos < 0 || b->s->nord >= sift_limit(agg_topk_items, SIFT_AGG_MAX_TOPK_ITEMS) || !OidIsValid(sortop))
		return false;
	b->s->ord[b->s->nord++] = (SiftAggTopKItem) {.pos = k.pos,.sortop = sortop,.collid = pk->pk_eclass->ec_collation,.nulls_first = pk->pk_nulls_first};
	b->exprs = lappend(b->exprs, IsA(by, Var) ? NULL : by);
	b->any_expr |= !IsA(by, Var);
	return true;
}

/*
 * The build of an order of a serial path of the groups (of the scan, or of the scan a join pushes its keys into) that may leave them in an order, with no order yet: false for any other. A path
 * in an order of its own is one of the orders offered for the statement, which another order replaces
 */
static void
build_end(OrderBuild *b)
{
	sift_agg_spec_free(b->s);
	b->s = NULL;
}

static bool
build_begin(OrderBuild *b, const Path *path)
{
	const CustomPath *cp = (const CustomPath *) path;
	SiftAggSpec *s;

	if (!IsA(path, CustomPath) || (cp->methods != sift_agg_group_methods() && cp->methods != sift_agg_push_methods()) || path->parallel_aware)
		return false;
	s = sift_agg_spec_unpack(linitial(cp->custom_private), NULL);
	if (s->topk > 0 || s->rows || s->lock_k > 0 || s->par_strategy != 0 || s->nkeys == 0 ||
		sift_agg_spec_path_avgs(s) > 0 || sift_agg_has_numeric_paths(s))
	{
		sift_agg_spec_free(s);
		return false;
	}
	*b = (OrderBuild) {.s = s,.scan_tlist = lsecond(cp->custom_private),.paid = s->nord > 0};
	s->nord = 0;
	s->ord_expr = NIL;
	return true;
}

/*
 * The copy of cp whose groups leave in the order b built (pathkeys: the order as the planner of root names it), priced as a Sort of them that hands no rows out. A path in an order already
 * paid that sort: the order that replaces it is the same sort of the same groups by other keys
 */
static CustomPath *
ordered_copy(PlannerInfo *root, const CustomPath *cp, OrderBuild *b, List *pathkeys)
{
	CustomPath *top = sift_agg_copy_custom_path(cp);
	top->path.pathkeys = pathkeys;
	if (!b->paid)
	{
		const Path *sort = &create_sort_path(root, cp->path.parent, (Path *) &cp->path, pathkeys, -1.0)->path;
		const Cost input = cp->path.total_cost,
				startup = sort->startup_cost - input - sift_sort_disabled_cost(),
				total = sort->total_cost - input - sift_sort_disabled_cost() - cpu_operator_cost * sort->rows;

		top->path.startup_cost = input + sift_agg_forced(startup);
		top->path.total_cost = input + sift_agg_forced(Max(startup, total));
	}
	b->s->ord_expr = b->any_expr ? b->exprs : NIL;
	top->custom_private = list_copy(cp->custom_private);
	linitial(top->custom_private) = sift_agg_spec_pack(b->s);
	return top;
}

/* The wants of pathkeys, by the members of their classes */
static List *
wants_of(List *pathkeys)
{
	List	   *wants = NIL;

	foreach_node(PathKey, pk, pathkeys)
	{
		Want	   *w = palloc0(sizeof(Want));

		w->pk = pk;
		foreach_node(EquivalenceMember, em, pk->pk_eclass->ec_members)
			if (!em->em_is_child)
			{
				w->exprs = lappend(w->exprs, bare(em->em_expr));
				w->types = lappend_oid(w->types, em->em_datatype);
			}
		wants = lappend(wants, w);
	}
	return wants;
}

/* The items of the wants, each by the first of its expressions that is one */
static bool
want_items(OrderBuild *b, List *wants)
{
	foreach_ptr(Want, w, wants)
	{
		bool		found = false;
		ListCell   *e,
				   *t;

		forboth(e, w->exprs, t, w->types)
			if ((found = add_item(b, lfirst(e), w->pk, lfirst_oid(t))))
				break;
		if (!found)
			return false;
	}
	return true;
}

/* The orders the statement that groups sorts its groups by: its windows, its DISTINCT, its ORDER BY, and extra */
static List *
wanted_orders(PlannerInfo *root, List *extra)
{
	List	   *wanted = NIL;

	foreach_ptr(List, pathkeys, list_make4(root->window_pathkeys, root->distinct_pathkeys, root->sort_pathkeys, extra))
		if (pathkeys != NIL && !list_member(wanted, pathkeys))
			wanted = lappend(wanted, pathkeys);
	foreach_node(WindowClause, wc, root->parse->windowClause)
	{
		List	   *wpk = make_pathkeys_for_sortclauses(root, list_concat_copy(wc->partitionClause, wc->orderClause), root->parse->targetList);

		if (wpk != NIL && !list_member(wanted, wpk))
			wanted = lappend(wanted, wpk);
	}
	return wanted;
}

/* The copies of the path of the groups that leave them in each order wanted the node can give */
static List *
order_alternatives(PlannerInfo *root, const CustomPath *cp, List *wanted, List *paths)
{
	OrderBuild	b;

	if (cp->path.rows < 2)
		return paths;
	foreach_ptr(List, pathkeys, wanted)
	{
		if (!build_begin(&b, &cp->path))
			break;
		if (want_items(&b, wants_of(pathkeys)))
			paths = lappend(paths, ordered_copy(root, cp, &b, pathkeys));
		build_end(&b);
	}
	return paths;
}

/* The order of the GROUP BY, for a query that reads the groups and sorts them with no LIMIT (that merges the sorted arms of a UNION ALL) */
static List *
merged_order(PlannerInfo *root)
{
	const PlannerInfo *parent = root->parent_root;

	if (parent == NULL || (parent->query_pathkeys == NIL && parent->window_pathkeys == NIL) || parent->parse->limitCount != NULL)
		return NIL;
	return make_pathkeys_for_sortclauses(root, root->processed_groupClause, root->parse->targetList);
}

/* The paths can estimate different numbers of groups, so compare the cost of each with its order. */
void
sift_agg_order_paths(PlannerInfo *root, RelOptInfo *out)
{
	List	   *wanted;
	List	   *paths = NIL;
	bool		has_custom = false;
	Cost		cheapest_custom = DBL_MAX;

	foreach_ptr(Path, path, out->pathlist)
		if (IsA(path, CustomPath))
		{
			has_custom = true;
			if (path->total_cost < cheapest_custom)
				cheapest_custom = path->total_cost;
		}
	if (!has_custom)
		return;
	wanted = wanted_orders(root, merged_order(root));
	foreach_ptr(Path, path, out->pathlist)
		if (IsA(path, CustomPath))
		{
			if (sift_agg_force && path->total_cost > cheapest_custom * 1.01)
				continue;
			paths = order_alternatives(root, (const CustomPath *) path, wanted, paths);
		}
	foreach_node(CustomPath, cp, paths)
		add_path(out, &cp->path);
}

void
sift_agg_order_push_paths(PlannerInfo *root, RelOptInfo *out, const CustomPath *cp)
{
	List	   *paths = order_alternatives(root, cp, wanted_orders(root, root->group_pathkeys), NIL);

	foreach_node(CustomPath, ordered, paths)
		add_path(out, &ordered->path);
}

/* A Var of the sub-select rel as the expression of the sub-select that column is; ok false when a Var is of any other rel, or is no plain column of rel */
typedef struct SubMap
{
	const RelOptInfo *rel;
	bool		ok;
} SubMap;

static Node *
sub_var(Node *n, SubMap *m)
{
	if (n == NULL || !m->ok)
		return n;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		const TargetEntry *te = v->varno == m->rel->relid && v->varlevelsup == 0 && v->varattno > 0 ? get_tle_by_resno(m->rel->subroot->parse->targetList, v->varattno) : NULL;

		m->ok = te != NULL && !te->resjunk;
		return m->ok ? (Node *) bare(te->expr) : n;
	}
	m->ok = !IsA(n, PlaceHolderVar);
	return expression_tree_mutator(n, sub_var, m);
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

/* The wants of the parent of the sub-select rel, as expressions of the sub-select: false when one has none left */
static bool
sub_wants(const RelOptInfo *rel, List *wants, List **out)
{
	*out = NIL;
	foreach_ptr(Want, w, wants)
	{
		Want	   *sw = palloc0(sizeof(Want));
		ListCell   *e,
				   *t;

		sw->pk = w->pk;
		forboth(e, w->exprs, t, w->types)
		{
			SubMap		m = {.rel = rel,.ok = true};
			Node	   *x = sub_var(lfirst(e), &m);

			if (m.ok)
			{
				sw->exprs = lappend(sw->exprs, x);
				sw->types = lappend_oid(sw->types, lfirst_oid(t));
			}
		}
		if (sw->exprs == NIL)
			return false;
		*out = lappend(*out, sw);
	}
	return true;
}

/*
 * e, sorted in collation coll, reads no column but the window's partition keys part, each in a collation (colls) whose equal values coll keeps in one run, and no window function. Under a
 * nondeterministic coll, values unequal in their own collation may sort equal: only a bare key keeps its partitions apart
 */
static bool
of_partition(Expr *e, Oid coll, List *part, List *colls)
{
	if (!agg_coll_det(coll) && !list_member(part, bare(e)))
		return false;
	foreach_ptr(Node, x, pull_var_clause((Node *) e, PVC_INCLUDE_AGGREGATES | PVC_INCLUDE_WINDOWFUNCS | PVC_INCLUDE_PLACEHOLDERS))
	{
		bool		found = false;
		ListCell   *p,
				   *c;

		forboth(p, part, c, colls)
			found |= equal(lfirst(p), bare((Expr *) x)) && (coll == lfirst_oid(c) || (agg_coll_det(coll) && agg_coll_det(lfirst_oid(c))));
		if (!found)
			return false;
	}
	return true;
}

/* The order the window wc sorts its input by, as the planner of subroot names it: its partition keys, then its own order. Not the pathkeys of its input, which reorder_chain leaves empty */
static List *
window_order(PlannerInfo *subroot, const WindowClause *wc)
{
	return make_pathkeys_for_sortclauses(subroot, list_concat_copy(wc->partitionClause, wc->orderClause), subroot->processed_tlist);
}

static bool
want_matches(const Want *a, const Want *b)
{
	ListCell   *ea,
			   *ta;

	if (a->pk->pk_nulls_first != b->pk->pk_nulls_first ||
		a->pk->pk_opfamily != b->pk->pk_opfamily || a->pk->pk_eclass->ec_collation != b->pk->pk_eclass->ec_collation)
		return false;
	forboth(ea, a->exprs, ta, a->types)
	{
		const Oid	op_a = sift_pathkey_sortop(a->pk, lfirst_oid(ta));
		ListCell   *eb,
				   *tb;

		if (!OidIsValid(op_a))
			continue;
		forboth(eb, b->exprs, tb, b->types)
			if (lfirst_oid(ta) == lfirst_oid(tb) && op_a == sift_pathkey_sortop(b->pk, lfirst_oid(tb)) && equal(lfirst(ea), lfirst(eb)))
				return true;
	}
	return false;
}

static bool
wants_prefix_compatible(const List *a, const List *b)
{
	const int	n = Min(list_length(a), list_length(b));

	for (int i = 0; i < n; i++)
		if (!want_matches(list_nth(a, i), list_nth(b, i)))
			return false;
	return true;
}

/*
 * The wants under the window of wp: either prefix-compatible with the window's own order (its partition keys, then its own order), or those of its parent that keep each partition
 * of the window in one run (expressions of the partition keys alone), followed by the window's order. in: the input of the window, under the Sort planned for it
 */
static bool
window_wants(PlannerInfo *subroot, const WindowAggPath *wp, List *wants, List **out, Path **in)
{
	List	   *win_wants = wants_of(window_order(subroot, wp->winclause));
	List	   *part = NIL,
			   *colls = NIL;

	*in = IsA(wp->subpath, SortPath) || IsA(wp->subpath, IncrementalSortPath) ? ((SortPath *) wp->subpath)->subpath : wp->subpath;
	if (wants_prefix_compatible(wants, win_wants))
	{
		*out = list_length(wants) >= list_length(win_wants) ? wants : win_wants;
		return true;
	}
	foreach_node(SortGroupClause, sgc, wp->winclause->partitionClause)
	{
		Expr	   *key = (Expr *) get_sortgroupclause_expr(sgc, subroot->processed_tlist);

		part = lappend(part, bare(key));
		colls = lappend_oid(colls, exprCollation((Node *) key));
	}
	*out = NIL;
	foreach_ptr(Want, w, wants)
	{
		Want	   *pw = palloc0(sizeof(Want));
		ListCell   *e,
				   *t;

		pw->pk = w->pk;
		forboth(e, w->exprs, t, w->types)
			if (of_partition(lfirst(e), w->pk->pk_eclass->ec_collation, part, colls))
			{
				pw->exprs = lappend(pw->exprs, lfirst(e));
				pw->types = lappend_oid(pw->types, lfirst_oid(t));
			}
		if (pw->exprs == NIL)
			return false;
		*out = lappend(*out, pw);
	}
	*out = list_concat(*out, win_wants);
	return true;
}

/* The window of wp over below, a path in the order it sorts its input by */
static Path *
window_over(const WindowAggPath *wp, Path *below)
{
	WindowAggPath *np = makeNode(WindowAggPath);

	*np = *wp;
	np->subpath = below;
	np->path.pathkeys = NIL;
	np->path.startup_cost += below->startup_cost - wp->subpath->startup_cost;
	np->path.total_cost += below->total_cost - wp->subpath->total_cost;
	sift_path_adjust_disabled(&np->path, below, wp->subpath);
	return &np->path;
}

/*
 * path, planned by subroot, over the ordered copy of the group path at its bottom that gives the wants (expressions of subroot), under the projections, the windows and the scans of
 * sub-selects between them; NULL when there is anything else
 */
static Path *
reorder_chain(PlannerInfo *subroot, Path *path, List *wants)
{
	OrderBuild	b;
	List	   *below_wants;
	Path	   *in;
	Path	   *below;

	if (IsA(path, ProjectionPath))
	{
		below = reorder_chain(subroot, ((ProjectionPath *) path)->subpath, wants);
		return below != NULL ? &create_projection_path(subroot, path->parent, below, path->pathtarget)->path : NULL;
	}
	if (IsA(path, WindowAggPath))
	{
		if (!window_wants(subroot, (WindowAggPath *) path, wants, &below_wants, &in) || (below = reorder_chain(subroot, in, below_wants)) == NULL)
			return NULL;
		return window_over((WindowAggPath *) path, below);
	}
	if (IsA(path, SubqueryScanPath))
	{
		RelOptInfo *rel = path->parent;

		if (!sub_wants(rel, wants, &below_wants) || (below = reorder_chain(rel->subroot, ((SubqueryScanPath *) path)->subpath, below_wants)) == NULL)
			return NULL;
		return &create_subqueryscan_path(subroot, rel, below, trivial_target(rel, rel->relid), NIL, PATH_REQ_OUTER(path))->path;
	}
	if (!build_begin(&b, path))
		return NULL;
	if (!want_items(&b, wants))
	{
		build_end(&b);
		return NULL;
	}
	{
		Path	   *res = &ordered_copy(subroot, (CustomPath *) path, &b, NIL)->path;

		build_end(&b);
		return res;
	}
}

/* The cheapest plan of the sub-select rel of groups leaves them in the order the parent asks for first (its query pathkeys): a scan of it that carries that order */
static void
order_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	RelOptInfo *final;
	List	   *wants;
	Path	   *sub;

	if (prev_pathlist_hook)
		prev_pathlist_hook(root, rel, rti, rte);
	if (!sift_enable_agg || rte->rtekind != RTE_SUBQUERY || rel->subroot == NULL || root->query_pathkeys == NIL || rel->reloptkind != RELOPT_BASEREL)
		return;
	final = fetch_upper_rel(rel->subroot, UPPERREL_FINAL, NULL);
	if (final->cheapest_total_path != NULL && sub_wants(rel, wants_of(root->query_pathkeys), &wants) &&
		(sub = reorder_chain(rel->subroot, final->cheapest_total_path, wants)) != NULL)
		add_path(rel, (Path *) create_subqueryscan_path(root, rel, sub, trivial_target(rel, rti), root->query_pathkeys, rel->lateral_relids));
}

void
sift_agg_order_init(void)
{
	prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = order_pathlist;
}
