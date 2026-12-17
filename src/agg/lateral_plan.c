/*
 * agg/lateral_plan.c - a lateral sub-select cut to one row as a dimension of the node (agg/lateral_plan.h).
 */
#include "postgres.h"

#include "access/sysattr.h"
#include "access/transam.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_inherits.h"
#include "access/stratnum.h"
#include "catalog/pg_opfamily_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/tidbitmap.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "optimizer/tlist.h"
#include "parser/parse_relation.h"
#include "parser/parsetree.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/selfuncs.h"
#include "utils/typcache.h"

#include "agg/safety.h"
#include "agg/agg.h"
#include "agg/plan/ast.h"
#include "agg/plan/join.h"
#include "agg/cost/card.h"
#include "agg/exists_plan.h"
#include "agg/lateral_keys.h"
#include "agg/lateral_plan.h"
#include "agg/source_rel.h"
#include "agg/expr/pg.h"
#include "agg/unique_key.h"
#include "utils/memutils.h"
#ifdef SIFT_TESTING
#include "access/htup_details.h"
#include "funcapi.h"
#include "agg/join/plan.h"

static int64 lateral_dim_subq_plans;
static int64 keyed_dim_subq_plans;
static int64 lateral_dim_memo_hits;
static int64 keyed_dim_memo_hits;
#endif

typedef struct LateralDimMemoEntry
{
	const PlannerInfo *home;
	const RelOptInfo *lateral;
	Index		relid;
	Index	   *map;
	int			map_len;
	Bitmapset  *attrs;
	bool		unread;
	bool		ok;
	SiftAggLateralDim dim;
	struct LateralDimMemoEntry *next;
} LateralDimMemoEntry;

typedef struct KeyedDimMemoEntry
{
	const PlannerInfo *home;
	const RelOptInfo *lateral;
	Index		relid;
	Index	   *map;
	int			map_len;
	Bitmapset  *attrs;
	const RelOptInfo *fact;
	bool		has_elem;
	List	   *rels;
	List	   *kquals;
	bool		ok;
	SiftAggLateralDim dim;
	struct KeyedDimMemoEntry *next;
} KeyedDimMemoEntry;

typedef struct LateralPlanMemo
{
	MemoryContextCallback gone;
	PlannerInfo *root;
	LateralDimMemoEntry *dims;
	KeyedDimMemoEntry *keyed;
	struct LateralPlanMemo *prev;
	struct LateralPlanMemo *next;
} LateralPlanMemo;

static LateralPlanMemo *lateral_memos;

static void
lateral_memo_gone(void *arg)
{
	LateralPlanMemo *m = (LateralPlanMemo *) arg;

	if (m->prev != NULL)
		m->prev->next = m->next;
	else if (lateral_memos == m)
		lateral_memos = m->next;
	if (m->next != NULL)
		m->next->prev = m->prev;
	m->prev = m->next = NULL;
}

static LateralPlanMemo *
lateral_memo_of(PlannerInfo *root)
{
	LateralPlanMemo *m;

	for (m = lateral_memos; m != NULL; m = m->next)
		if (m->root == root)
			return m;
	m = MemoryContextAllocZero(root->planner_cxt, sizeof(LateralPlanMemo));
	m->root = root;
	m->gone = (MemoryContextCallback) {.func = lateral_memo_gone,.arg = m};
	MemoryContextRegisterResetCallback(root->planner_cxt, &m->gone);
	m->next = lateral_memos;
	if (lateral_memos != NULL)
		lateral_memos->prev = m;
	lateral_memos = m;
	return m;
}

static bool
memo_map_equal(const Index *a, int alen, const Index *b, int blen)
{
	if (a == NULL && b == NULL)
		return true;
	if (a == NULL || b == NULL || alen != blen)
		return false;
	return memcmp(a, b, (size_t) alen * sizeof(Index)) == 0;
}

static Index *
memo_map_copy(MemoryContext cxt, const Index *map, int len)
{
	Index	   *copy;

	if (map == NULL || len <= 0)
		return NULL;
	copy = MemoryContextAlloc(cxt, (size_t) len * sizeof(Index));
	memcpy(copy, map, (size_t) len * sizeof(Index));
	return copy;
}

static bool
memo_ptr_list_equal(const List *a, const List *b)
{
	ListCell   *la,
			   *lb;

	if (list_length(a) != list_length(b))
		return false;
	forboth(la, a, lb, b)
		if (lfirst(la) != lfirst(lb))
			return false;
	return true;
}
#include "core/compat.h"

/* the query levels above the sub-select that its expressions read: its own columns are level 0 */
typedef struct Levels
{
	bool		local;
	bool		up1;
	bool		up2;
	bool		deeper;
} Levels;

static bool
levels_walker(Node *n, Levels *r)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var))
	{
		const int	up = ((const Var *) n)->varlevelsup;

		r->local |= up == 0;
		r->up1 |= up == 1;
		r->up2 |= up == 2;
		r->deeper |= up > 2;
		return false;
	}
	if (IsA(n, SubLink) || IsA(n, Aggref) || IsA(n, WindowFunc) || IsA(n, PlaceHolderVar))
	{
		r->deeper = true;
		return false;
	}
	return expression_tree_walker(n, levels_walker, r);
}

static Levels
levels_of(Node *n)
{
	Levels		r = {0};

	levels_walker(n, &r);
	return r;
}

/* the columns the sub-select reads outside itself, as columns of the planner of the node: those one level up are of home (map names their relation in root), those two up are of root */
typedef struct Lift
{
	const Index *map;
	bool		ok;
} Lift;

static Node *
lift_columns(Node *n, Lift *l)
{
	Var		   *v;

	if (n == NULL)
		return NULL;
	if (!IsA(n, Var))
		return expression_tree_mutator(n, lift_columns, l);
	v = copyObject((Var *) n);
	if (l->map != NULL && v->varlevelsup == 1)
	{
		v->varno = v->varnosyn = l->map[v->varno];
		l->ok &= v->varno != 0;
	}
	v->varlevelsup = 0;
	v->varnullingrels = NULL;
	return (Node *) v;
}

/* the equalities that tie the sub-select's table to the relations before it, and the conditions of the table alone */
typedef struct Ties
{
	List	   *keys;			/* the Var of the table of each equality; a sub-select the gates alone tie to the outer rows has the one key 1 (gate_key) */
	List	   *probes;			/* the expression of the outer relations it is equal to, in the terms of the planner of the node */
	List	   *colls;			/* the collation each equality compares by */
	List	   *ops;			/* and its operator */
	List	   *null_safe;		/* IS NOT DISTINCT FROM: NULL matches NULL */
	List	   *rest;
	List	   *gates;			/* the conditions of the outer relations alone, in the terms of the planner of the node: a row that fails one has no row of the sub-select */
	List	   *gate_quals;		/* the same as conditions of the sub-select */
	const Index *map;
} Ties;

static bool
tie_sides(Ties *t, Node *inner, Node *outer, const OpExpr *op, bool null_safe)
{
	const Var  *key = sift_agg_plain_var(inner);
	Levels		r = levels_of(outer);
	Lift		l = {t->map, true};
	Node	   *probe;

	if (key == NULL || key->varno != 1 || key->varattno <= 0 || !(r.up1 || r.up2) || r.local || r.deeper || (r.up2 && t->map == NULL) || contain_volatile_functions(outer))
		return false;
	probe = lift_columns(outer, &l);
	if (sift_agg_plain_var(probe) != NULL)
		probe = (Node *) sift_agg_plain_var(probe);
	if (!l.ok || !sift_agg_key_types_agree(exprType(probe), key->vartype, op->inputcollid))
		return false;
	t->keys = lappend(t->keys, copyObject((Var *) key));
	t->probes = lappend(t->probes, probe);
	t->colls = lappend_oid(t->colls, op->inputcollid);
	t->ops = lappend_oid(t->ops, op->opno);
	t->null_safe = lappend_int(t->null_safe, null_safe);
	return true;
}

static bool
gate_clause(Ties *t, Node *qual, Levels r)
{
	Lift		l = {t->map, true};
	const bool	outer_only = !r.local && !(r.up2 && t->map == NULL) && !contain_volatile_functions(qual);

	if (outer_only)
	{
		t->gates = lappend(t->gates, lift_columns(qual, &l));
		t->gate_quals = lappend(t->gate_quals, qual);
	}
	return outer_only && l.ok;
}

static bool
tie_clause(Ties *t, Node *qual)
{
	const bool	ns = is_notclause(qual) && IsA(get_notclausearg((Expr *) qual), DistinctExpr);
	const OpExpr *op = ns ? (const OpExpr *) get_notclausearg((Expr *) qual) : (const OpExpr *) qual;
	Levels		r = levels_of(qual);

	if (r.deeper)
		return false;
	if (!r.up1 && !r.up2)
	{
		t->rest = lappend(t->rest, qual);
		return true;
	}
	if ((IsA(qual, OpExpr) || ns) && list_length(op->args) == 2 && op->opno < FirstNormalObjectId && op_hashjoinable(op->opno, exprType(linitial(op->args))) &&
		(tie_sides(t, linitial(op->args), lsecond(op->args), op, ns) || tie_sides(t, lsecond(op->args), linitial(op->args), op, ns)))
		return true;
	return gate_clause(t, qual, r);
}

/* the parser leaves the LIMIT as the cast of its constant to bigint */
static bool
limit_is_one(Node *limit)
{
	const Const *c = (const Const *) (limit == NULL ? NULL : eval_const_expressions(NULL, limit));

	return c != NULL && IsA(c, Const) && !c->constisnull && c->consttype == INT8OID && DatumGetInt64(c->constvalue) == 1;
}

/* a constant count of the LIMIT or OFFSET of a sub-select, -1 for any other */
static int64
count_of(Node *n)
{
	const Const *c = (const Const *) (n == NULL ? NULL : eval_const_expressions(NULL, n));

	return c != NULL && IsA(c, Const) && !c->constisnull && c->consttype == INT8OID ? DatumGetInt64(c->constvalue) : -1;
}

/* the sub-select gives the rows of ranks (*from, *to] of a key in its order: ORDER BY .. LIMIT n [OFFSET m] that is not the first row alone */
static bool
ranked_rows(const Query *q, int64 *from, int64 *to)
{
	const int64 n = count_of(q->limitCount);

	*from = q->limitOffset == NULL ? 0 : count_of(q->limitOffset);
	*to = *from + n;
	return q->sortClause != NIL && n >= 1 && *from >= 0 && *to > *from && !(n == 1 && *from == 0);
}

/*
 * the table of a sub-select that is one table, read through its plain relation, cut to its first row by LIMIT 1 or to the rows of some ranks of its order, whose quals tie it to the outer query by
 * equalities; NULL for any other
 */
static const RangeTblEntry *
one_row_table(const Query *q)
{
	const RangeTblEntry *rte;
	int64		from,
				to;

	if (q->commandType != CMD_SELECT || q->setOperations != NULL || q->hasAggs || q->hasWindowFuncs || q->hasTargetSRFs || q->hasSubLinks || q->hasForUpdate || q->hasRecursive ||
		q->groupClause != NIL || q->groupingSets != NIL || q->havingQual != NULL || q->distinctClause != NIL || q->cteList != NIL || q->rowMarks != NIL ||
		q->limitOption != LIMIT_OPTION_COUNT || !((q->limitOffset == NULL && limit_is_one(q->limitCount)) || ranked_rows(q, &from, &to)) ||
		list_length(q->rtable) != 1 || list_length(q->jointree->fromlist) != 1 || q->jointree->quals == NULL || !IsA(linitial(q->jointree->fromlist), RangeTblRef))
		return NULL;
	rte = linitial_node(RangeTblEntry, q->rtable);
	return sift_agg_rte_stored(rte) && rte->tablesample == NULL && !agg_query_rte_has_rls(q, rte) && !has_subclass(rte->relid) &&
		!contain_volatile_functions((Node *) q->targetList) && !contain_volatile_functions((Node *) q->jointree) &&
		!agg_node_may_raise((Node *) q->targetList) && !agg_node_may_raise((Node *) q->jointree) ? rte : NULL;
}

/* a sub-select that names the outer rows in its gates alone gives each row that passes them the same first row: the dimension of one key, 1, which the gated probe 1 finds */
static void
gate_key(Ties *t)
{
	Const	   *one = makeConst(INT4OID, -1, InvalidOid, sizeof(int32), Int32GetDatum(1), false, true);

	t->keys = list_make1(one);
	t->probes = list_make1(copyObject(one));
	t->colls = list_make1_oid(InvalidOid);
	t->ops = list_make1_oid(InvalidOid);
	t->null_safe = list_make1_int(false);
}

static bool
split_ties(const Query *q, Ties *t)
{
	foreach_ptr(Node, qual, make_ands_implicit((Expr *) q->jointree->quals))
		if (!tie_clause(t, qual))
			return false;
	if (t->keys == NIL && t->gates != NIL)
		gate_key(t);
	return t->keys != NIL && list_length(t->keys) <= SIFT_STAR_MAX_KEYS;
}

/* the table holds one row for each key among the rows its own conditions keep */
static bool
unique_key(const RangeTblEntry *rte, const Ties *t)
{
	SiftAggKey	keys[SIFT_STAR_MAX_KEYS];
	const int	nkeys = Min(list_length(t->keys), SIFT_STAR_MAX_KEYS);

	for (int k = 0; k < nkeys; k++)
		keys[k] = (SiftAggKey) {.expr = list_nth(t->keys, k),.opno = list_nth_oid(t->ops, k),.collid = list_nth_oid(t->colls, k),.null_safe = list_nth_int(t->null_safe, k) != 0};
	return sift_agg_unique_key_under(rte->relid, 1, nkeys, keys, t->rest);
}

/* the column is read above the sub-select, or by a condition of its own relation (which the plan of the dimension applies to the rows of a key) */
static Bitmapset *
needed_columns(const RelOptInfo *lateral)
{
	Bitmapset  *attrs = NULL;

	pull_varattnos((Node *) lateral->reltarget->exprs, lateral->relid, &attrs);
	foreach_node(RestrictInfo, ri, lateral->baserestrictinfo)
		pull_varattnos((Node *) ri->clause, lateral->relid, &attrs);
	return attrs;
}

static bool
needed_column(const Bitmapset *attrs, AttrNumber attno)
{
	return bms_is_member(attno - FirstLowInvalidHeapAttributeNumber, attrs) ||
		bms_is_member(InvalidAttrNumber - FirstLowInvalidHeapAttributeNumber, attrs);
}

/* the outputs the statement does not read are NULL, as PostgreSQL plans a sub-select it reads some columns of */
static List *
visible_outputs(const Bitmapset *attrs, Query *q, List **junk)
{
	List	   *visible = NIL;

	foreach_node(TargetEntry, te, q->targetList)
	{
		if (te->resjunk)
			*junk = lappend(*junk, te);
		else
		{
			if (te->ressortgroupref == 0 && !needed_column(attrs, te->resno))
			{
				Node	   *e = (Node *) te->expr;

				te->expr = (Expr *) makeNullConst(exprType(e), exprTypmod(e), exprCollation(e));
			}
			visible = lappend(visible, te);
		}
	}
	return visible;
}

/*
 * an output the statement reads takes a value of the row: without an ORDER BY of the sub-select, the row LIMIT 1 keeps of a key the table repeats is then the answer, the one
 * PostgreSQL's own plan of the sub-select meets first
 */
static bool
reads_row_value(const Bitmapset *attrs, const Query *q)
{
	foreach_node(TargetEntry, te, q->targetList)
		if (!te->resjunk && needed_column(attrs, te->resno) && contain_var_clause((Node *) te->expr))
			return true;
	return false;
}

/* the scan under a path of the plan of a sub-select, through its LIMIT and its projections */
static const Path *
scan_of(const Path *p)
{
	while (IsA(p, LimitPath) || IsA(p, ProjectionPath))
		p = IsA(p, LimitPath) ? ((const LimitPath *) p)->subpath : ((const ProjectionPath *) p)->subpath;
	return p;
}

/* the cheapest path of the plan of the sub-select: the one PostgreSQL runs for each row of the outer side */
static const Path *
native_path(const RelOptInfo *lateral)
{
	const Path *best = NULL;

	foreach_ptr(Path, p, fetch_upper_rel(lateral->subroot, UPPERREL_FINAL, NULL)->pathlist)
		if (best == NULL || p->total_cost < best->total_cost)
			best = p;
	return best;
}

/*
 * PostgreSQL's plan of the sub-select scans an index backward: it meets equal entries in no order a lookup can follow (separate entries from the last row of the heap,
 * those of a posting list from the first)
 */
static bool
native_backward(const RelOptInfo *lateral)
{
	const Path *scan = scan_of(native_path(lateral));

	return IsA(scan, IndexPath) && ((const IndexPath *) scan)->indexscandir == BackwardScanDirection;
}

/* the ORDER BY of the sub-select picks one row of a key: a unique index holds the keys and the order columns, which are NOT NULL */
static bool
total_order(const RangeTblEntry *rte, const Query *q, const Ties *t)
{
	SiftAggKey	keys[INDEX_MAX_KEYS];
	int			nkeys = 0;
	int			nord = 0;

	foreach_ptr(Node, key, t->keys)
	{
		if (nkeys == INDEX_MAX_KEYS)
			return false;
		keys[nkeys] = (SiftAggKey) {.expr = key,.opno = list_nth_oid(t->ops, nkeys),.collid = list_nth_oid(t->colls, nkeys),.null_safe = list_nth_int(t->null_safe, nkeys) != 0};
		nkeys++;
	}
	foreach_node(SortGroupClause, sgc, q->sortClause)
	{
		const Var  *v = (const Var *) get_sortgroupclause_expr(sgc, q->targetList);

		if (!IsA(v, Var) || v->varno != 1 || v->varlevelsup != 0 || v->varattno <= 0 || nkeys + nord == INDEX_MAX_KEYS)
			return false;
		keys[nkeys + nord++] = (SiftAggKey) {.expr = (const Node *) v,.opno = sgc->eqop,.collid = v->varcollid};
	}
	return sift_agg_unique_key(rte->relid, 1, nkeys, nord, keys);
}

/*
 * the index whose entries the scan meets the rows of a key in the order of: an index scan, or the one index of a bitmap heap scan on the keys alone, whose entries of a key are in the
 * order of their TIDs, as the bitmap meets them while it keeps every TID (no page lossy within work_mem); NULL for any other scan
 */
static const IndexOptInfo *
entry_order(const Path *scan, int nkeys)
{
	const IndexPath *ip;

	if (IsA(scan, IndexPath))
		return ((const IndexPath *) scan)->indexscandir == ForwardScanDirection ? ((const IndexPath *) scan)->indexinfo : NULL;
	if (!IsA(scan, BitmapHeapPath) || !IsA(((const BitmapHeapPath *) scan)->bitmapqual, IndexPath))
		return NULL;
	ip = (const IndexPath *) ((const BitmapHeapPath *) scan)->bitmapqual;
	return ip->indexinfo->nkeycolumns == nkeys && ip->path.rows < tbm_calculate_entries((Size) work_mem * 1024) ? ip->indexinfo : NULL;
}

/*
 * The order in which PostgreSQL's plan of the sub-select meets the rows of a key: the heap's (a sequential scan: heap is set), or that of the entries of an ordered index, ascending
 * on each column, whose leading columns are the keys (entry_order: the versions of a key in the order of their entries, which updates leave apart from the order of the heap).
 * NULL with heap unset for any other scan: an unordered index, a backward scan, a bitmap of several indexes
 */
static const IndexOptInfo *
native_order(const RelOptInfo *lateral, const Ties *t, bool *heap)
{
	const Path *scan = scan_of(native_path(lateral));
	const int	nkeys = list_length(t->keys);
	const IndexOptInfo *ix = entry_order(scan, nkeys);

	*heap = scan->pathtype == T_SeqScan;
	if (ix == NULL || ix->sortopfamily == NULL || ix->nkeycolumns < nkeys)
		return NULL;
	for (int c = 0; c < ix->nkeycolumns; c++)
	{
		bool		tie = false;

		foreach_ptr(Node, key, t->keys)
			tie |= IsA(key, Var) && ((const Var *) key)->varattno == ix->indexkeys[c];
		if (ix->indexkeys[c] == 0 || ix->reverse_sort[c] || ix->nulls_first[c] || tie != (c < nkeys))
			return NULL;
	}
	return ix;
}

/* the entry of the column of the table among the outputs, or a junk one for it */
static TargetEntry *
column_entry(Query *q, AttrNumber attno)
{
	Oid			type,
				coll;
	int32		typmod;

	foreach_node(TargetEntry, o, q->targetList)
		if (IsA(o->expr, Var) && ((Var *) o->expr)->varattno == attno && ((Var *) o->expr)->varlevelsup == 0)
			return o;
	get_atttypetypmodcoll(rt_fetch(1, q->rtable)->relid, attno, &type, &typmod, &coll);
	return makeTargetEntry((Expr *) makeVar(1, attno, type, typmod, coll, 0), 0, "sift_order", true);
}

/*
 * the rows of a key that the table repeats are cut to the first one, DISTINCT ON the keys: in the order of the sub-select, then of the table (the row a sequential scan meets first),
 * or in the order of the columns of ix, which a scan of ix gives with the versions of a key in the order of their entries (the planner of the dimension is given that scan)
 */
static bool
first_row_of_a_key(Query *q, List *keys, List *junk, const IndexOptInfo *ix)
{
	TargetEntry *tid = makeTargetEntry((Expr *) makeVar(1, SelfItemPointerAttributeNumber, TIDOID, -1, InvalidOid, 0), 0, "sift_tid", true);
	List	   *order = NIL;
	SortGroupClause *sgc;

	q->targetList = list_concat(q->targetList, junk);
	if (ix == NULL)
	{
		q->targetList = lappend(q->targetList, tid);
		foreach_ptr(TargetEntry, te, keys)
		{
			if ((sgc = sift_agg_sort_clause(q, te)) == NULL)
				return false;
			order = lappend(order, sgc);
		}
		q->distinctClause = list_copy(order);
		if ((sgc = sift_agg_sort_clause(q, tid)) == NULL)
			return false;
		q->sortClause = lappend(list_concat(order, q->sortClause), sgc);
	}
	else
	{
		for (int c = 0; c < ix->nkeycolumns; c++)
		{
			TargetEntry *te = column_entry(q, ix->indexkeys[c]);

			if (!list_member_ptr(q->targetList, te))
				q->targetList = lappend(q->targetList, te);
			if ((sgc = sift_agg_sort_clause(q, te)) == NULL)
				return false;
			order = lappend(order, sgc);
		}
		q->distinctClause = list_copy_head(order, list_length(keys));
		q->sortClause = order;
	}
	q->hasDistinctOn = true;
	return true;
}

/* the sub-select without the equalities and the LIMIT: its outputs, then a column for each key (the first row of a key in the order of ix when it is given) */
static Query *
dimension_query(const Bitmapset *attrs, const Query *sub, const Ties *t, bool unique, const IndexOptInfo *ix)
{
	Query	   *q = (Query *) copyObject(sub);
	List	   *junk = NIL,
			   *keys = NIL;
	int			k = 0,
				resno = 0;

	q->targetList = visible_outputs(attrs, q, &junk);
	q->jointree->quals = t->rest == NIL ? NULL : (Node *) make_ands_explicit(copyObject(t->rest));
	q->limitCount = NULL;
	foreach_ptr(Expr, key, t->keys)
	{
		TargetEntry *te = makeTargetEntry((Expr *) copyObject(key), 0, psprintf("sift_key%d", ++k), false);

		q->targetList = lappend(q->targetList, te);
		keys = lappend(keys, te);
	}
	if (unique)
		q->sortClause = NIL;
	else if (!first_row_of_a_key(q, keys, junk, ix))
		return NULL;
	foreach_node(TargetEntry, te, q->targetList)
		te->resno = ++resno;
	return q;
}

/* rank > n or rank <= n of the int8 rank */
static Expr *
rank_bound(Var *rank, StrategyNumber strategy, int64 n)
{
	return make_opclause(get_opfamily_member(INTEGER_BTREE_FAM_OID, INT8OID, INT8OID, strategy), BOOLOID, false, (Expr *) copyObject(rank),
						 (Expr *) makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(n), false, FLOAT8PASSBYVAL), InvalidOid, InvalidOid);
}

/*
 * the rows of ranks (from, to] of each key in the order of the sub-select, then of the table: the outputs and keys of the sub-select without its equalities and LIMIT, numbered by
 * row_number() OVER (PARTITION BY the keys ORDER BY ..), under a query that keeps those ranks
 */
static Query *
ranked_query(const Bitmapset *attrs, const Query *sub, const Ties *t, int64 from, int64 to, Levels *r)
{
	Query	   *in = (Query *) copyObject(sub), *q = NULL;
	List	   *junk = NIL, *cols = NIL, *tlist = NIL;
	WindowClause *wc = makeNode(WindowClause);
	WindowFunc *rank = makeNode(WindowFunc);
	TargetEntry *tid = makeTargetEntry((Expr *) makeVar(1, SelfItemPointerAttributeNumber, TIDOID, -1, InvalidOid, 0), 0, "sift_tid", true);
	RangeTblEntry *rte = makeNode(RangeTblEntry);
	SortGroupClause *sgc;
	Var		   *rv;
	int			k = 0, first_key, resno = 0;

	in->targetList = visible_outputs(attrs, in, &junk);
	in->jointree->quals = t->rest == NIL ? NULL : (Node *) make_ands_explicit(copyObject(t->rest));
	in->limitCount = in->limitOffset = NULL;
	first_key = list_length(in->targetList);
	foreach_ptr(Expr, key, t->keys)
		in->targetList = lappend(in->targetList, makeTargetEntry((Expr *) copyObject(key), 0, psprintf("sift_key%d", ++k), false));
	query_tree_walker(in, levels_walker, r, 0);
	levels_walker((Node *) junk, r);
	*rank = (WindowFunc) {.xpr.type = T_WindowFunc,.winfnoid = F_ROW_NUMBER,.wintype = INT8OID,.winref = 1,.location = -1};
	in->targetList = lappend(list_concat(lappend(in->targetList, makeTargetEntry((Expr *) rank, 0, "sift_rank", false)), junk), tid);
	for (int i = 0; i < k; i++)
	{
		if ((sgc = sift_agg_sort_clause(in, list_nth_node(TargetEntry, in->targetList, first_key + i))) == NULL)
			return NULL;
		wc->partitionClause = lappend(wc->partitionClause, sgc);
	}
	if ((sgc = sift_agg_sort_clause(in, tid)) == NULL)
		return NULL;
	wc->orderClause = lappend(list_copy(in->sortClause), sgc);
	wc->frameOptions = FRAMEOPTION_DEFAULTS;
	wc->winref = 1;
	in->windowClause = list_make1(wc);
	in->hasWindowFuncs = true;
	in->sortClause = NIL;
	foreach_node(TargetEntry, te, in->targetList)
	{
		te->resno = ++resno;
		if (!te->resjunk)
		{
			cols = lappend(cols, makeString(pstrdup(te->resname != NULL ? te->resname : "c")));
			if (te->expr != (Expr *) rank)
				sift_agg_tlist_add(&tlist, (Expr *) makeVarFromTargetEntry(1, te), te->resname, false);
		}
	}
	rte->rtekind = RTE_SUBQUERY;
	rte->subquery = in;
	rte->eref = makeAlias("sift_ranked", cols);
	rte->inFromCl = true;
	rv = makeVar(1, list_length(tlist) + 1, INT8OID, -1, InvalidOid, 0);
	q = sift_agg_single_rel_query(rte, NIL, (Node *) make_andclause(list_make2(rank_bound(rv, BTGreaterStrategyNumber, from),
																									  rank_bound(rv, BTLessEqualStrategyNumber, to))), tlist);
	return q;
}

/* the path of the planned dimension: its cheapest, or with ix the scan of ix (under the projection of the relation) that meets the rows of a key in the order of its entries, cut to the first row of each key (NULL: none) */
static Path *
first_rows_path(PlannerInfo *sub, const IndexOptInfo *ix, int nkeys)
{
	RelOptInfo *final = fetch_upper_rel(sub, UPPERREL_FINAL, NULL);

	set_cheapest(final);
	if (ix == NULL)
		return final->cheapest_total_path;
	foreach_ptr(Path, p, find_base_rel(sub, 1)->pathlist)
		if (IsA(scan_of(p), IndexPath) && ((const IndexPath *) scan_of(p))->indexinfo->indexoid == ix->indexoid && p->param_info == NULL &&
			((const IndexPath *) scan_of(p))->indexscandir == ForwardScanDirection && list_length(p->pathkeys) >= nkeys)
			return (Path *) create_projection_path(sub, final, (Path *) sift_create_sorted_unique_path(sub, final, p, nkeys, final->cheapest_total_path->rows),
												   sub->upper_targets[UPPERREL_FINAL]);
	return NULL;
}

/* the scan of the planned dimension: parallel safe as its plan is, which has no LIMIT (the first row of each key, ties split by the row) and gives the same rows in any process */
static Path *
dimension_path(RelOptInfo *dim, Path *subpath)
{
	SubqueryScanPath *p = makeNode(SubqueryScanPath);

	p->path.pathtype = T_SubqueryScan;
	p->path.parent = dim;
	p->path.pathtarget = dim->reltarget;
	p->path.parallel_safe = subpath->parallel_safe;
	p->subpath = subpath;
	p->path.rows = p->subpath->rows;
	p->path.startup_cost = p->subpath->startup_cost;
	p->path.total_cost = p->subpath->total_cost + cpu_tuple_cost * p->path.rows;
	return (Path *) p;
}

/* the conditions of the relation of the sub-select, those of home as the relations of root (map): the plan of the dimension applies them to the row it keeps for a key, as the sub-select's LIMIT left it */
static bool
dimension_quals(RelOptInfo *dim, const RelOptInfo *lateral, const Index *map)
{
	bool		ok = true;

	foreach_node(RestrictInfo, ri, lateral->baserestrictinfo)
	{
		RestrictInfo *c = ri;

		if (map != NULL)
		{
			c = makeNode(RestrictInfo);
			*c = *ri;
			c->clause = (Expr *) sift_agg_remap_columns((Node *) ri->clause, map, &ok);
		}
		dim->baserestrictinfo = lappend(dim->baserestrictinfo, c);
	}
	return ok;
}

/* the relation of the sub-select as the node reads it: relation relid, not lateral, planned by sub, with the key columns after the outputs */
static RelOptInfo *
dimension_rel(PlannerInfo *root, const RelOptInfo *lateral, Index relid, PlannerInfo *sub, const Ties *t, const Bitmapset *attrs, SiftAggLateralDim *out)
{
	RelOptInfo *dim = makeNode(RelOptInfo);
	PathTarget *target = create_empty_pathtarget();
	int			nvisible = 0;

	*dim = *lateral;
	if (needed_column(attrs, InvalidAttrNumber))
		return NULL;
	foreach_node(TargetEntry, te, sub->processed_tlist)
		nvisible += !te->resjunk;
	foreach_ptr(Node, n, lateral->reltarget->exprs)
	{
		Var		   *col;

		if (!IsA(n, Var) || ((const Var *) n)->varattno <= 0)
			return NULL;
		col = copyObject((Var *) n);
		col->varno = col->varnosyn = relid;
		col->varnullingrels = NULL;
		add_column_to_pathtarget(target, (Expr *) col, 0);
	}
	for (int k = 0; k < list_length(t->keys); k++)
	{
		AttrNumber	attno = nvisible - list_length(t->keys) + k + 1;
		TargetEntry *kte = get_tle_by_resno(sub->processed_tlist, attno);
		Oid			ktype;
		Var		   *col;

		if (kte == NULL)
			return NULL;
		ktype = exprType((Node *) kte->expr);
		col = makeVar(relid, attno, ktype, exprTypmod((Node *) kte->expr), exprCollation((Node *) kte->expr), 0);
		add_column_to_pathtarget(target, (Expr *) col, 0);
		out->key[k] = col;
		out->probe[k] = list_nth(t->probes, k);
		out->coll[k] = list_nth_oid(t->colls, k);
		out->op[k] = list_nth_oid(t->ops, k);
		out->null_safe[k] = list_nth_int(t->null_safe, k) != 0;
		if (ktype != exprType(list_nth(t->keys, k)))
		{
			const TypeCacheEntry *tc = lookup_type_cache(ktype, TYPECACHE_EQ_OPR);

			if (!OidIsValid(tc->eq_opr))
				return NULL;
			out->op[k] = tc->eq_opr;
		}
	}
	out->nkeys = list_length(t->keys);
	set_pathtarget_cost_width(root, target);
	dim->relid = relid;
	dim->relids = bms_make_singleton(relid);
	dim->reltarget = target;
	dim->lateral_relids = NULL;
	dim->lateral_vars = NIL;
	dim->subroot = sub;
	dim->subplan_params = NIL;
	dim->baserestrictinfo = NIL;
	dim->pathlist = NIL;
	dim->partial_pathlist = NIL;
	return dim;
}

static bool
sift_agg_lateral_dim_plan(PlannerInfo *root, const RangeTblEntry *lrte, const RangeTblEntry *rte, const Index *map,
						  RelOptInfo *lateral, Index relid, bool unread, const Ties *t, const Bitmapset *attrs, SiftAggLateralDim *out)
{
	Levels		r = {0};
	Query	   *dq;
	PlannerInfo *sub;
	Path	   *path;
	const IndexOptInfo *ix = NULL;
	bool		unique,
				heap = true;
	int64		from,
				to;

	unique = unique_key(rte, t);
	if (!unique && lrte->subquery->sortClause != NIL && native_backward(lateral) && !total_order(rte, lrte->subquery, t))
		return false;
	if (ranked_rows(lrte->subquery, &from, &to))
	{
		out->ranked = true;
		dq = ranked_query(attrs, lrte->subquery, t, from, to, &r);
	}
	else
	{
		if (!unique && lrte->subquery->sortClause == NIL && reads_row_value(attrs, lrte->subquery))
			ix = native_order(lateral, t, &heap);
		if (ix == NULL && !heap)
			return false;
		dq = dimension_query(attrs, lrte->subquery, t, unique, ix);
		if (dq != NULL && unread)
			dq->jointree->quals = (Node *) makeBoolConst(false, false);
		if (dq != NULL)
			query_tree_walker(dq, levels_walker, &r, 0);
	}
	if (dq == NULL || r.up1 || r.up2 || r.deeper)
		return false;
#ifdef SIFT_TESTING
	lateral_dim_subq_plans++;
#endif
	sub = sift_subquery_planner(root->glob, dq, root, lrte->eref->aliasname);
	out->gates = t->gates;
	out->rel = dimension_rel(root, lateral, relid, sub, t, attrs, out);
	if (out->rel == NULL || !dimension_quals(out->rel, lateral, map))
		return false;
	if ((path = first_rows_path(sub, ix, out->nkeys)) == NULL)
		return false;
	path = dimension_path(out->rel, path);
	out->rel->rows = path->rows;
	out->rel->pathlist = list_make1(path);
	out->rel->cheapest_startup_path = out->rel->cheapest_total_path = path;
	out->rel->cheapest_parameterized_paths = list_make1(path);
	return true;
}

static bool
sift_agg_lateral_dim(PlannerInfo *root, const PlannerInfo *home, const RangeTblEntry *lrte, const RangeTblEntry *rte, const Index *map,
					 RelOptInfo *lateral, Index relid, bool unread, const Ties *t, const Bitmapset *attrs, SiftAggLateralDim *out)
{
	LateralPlanMemo *memo = lateral_memo_of(root);
	const int	map_len = map != NULL ? home->simple_rel_array_size : 0;
	LateralDimMemoEntry *e;
	MemoryContext oldcxt;
	bool		ok;

	for (e = memo->dims; e != NULL; e = e->next)
		if (e->home == home && e->lateral == lateral && e->relid == relid && e->unread == unread &&
			memo_map_equal(e->map, e->map_len, map, map_len) && bms_equal(e->attrs, attrs))
		{
#ifdef SIFT_TESTING
			lateral_dim_memo_hits++;
#endif
			if (e->ok)
				*out = e->dim;
			return e->ok;
		}
	ok = sift_agg_lateral_dim_plan(root, lrte, rte, map, lateral, relid, unread, t, attrs, out);
	oldcxt = MemoryContextSwitchTo(root->planner_cxt);
	e = palloc0(sizeof(LateralDimMemoEntry));
	e->home = home;
	e->lateral = lateral;
	e->relid = relid;
	e->map = memo_map_copy(root->planner_cxt, map, map_len);
	e->map_len = map_len;
	e->attrs = bms_copy(attrs);
	e->unread = unread;
	e->ok = ok;
	if (ok)
		e->dim = *out;
	e->next = memo->dims;
	memo->dims = e;
	MemoryContextSwitchTo(oldcxt);
	return ok;
}

/*
 * the sub-select run for each key of the rows before it, as PostgreSQL runs it for each row: SELECT its outputs, the keys FROM (the query of the keys) k CROSS JOIN LATERAL (the sub-select, its outer
 * columns those of k) s; a key the sub-select gives no row has none, as the LEFT JOIN of the statement gives its rows no match
 */
static Query *
keyed_query(const Bitmapset *attrs, const Query *sub, Query *keys, const Ties *t, List *cols)
{
	Query	   *s = sift_agg_key_cols_query(sub, cols);
	Query	   *q = sift_agg_make_query(list_make2(sift_agg_subquery_rte(keys, "sift_keys", false), sift_agg_subquery_rte(s, "sift_probe", true)),
									NIL, list_make2(sift_agg_rtr(1), sift_agg_rtr(2)), NULL, NIL);
	int			k = 0;

	foreach_node(TargetEntry, te, s->targetList)
		if (!te->resjunk)
		{
			Expr	   *e = needed_column(attrs, te->resno) ? (Expr *) makeVarFromTargetEntry(2, te) :
				(Expr *) makeNullConst(exprType((Node *) te->expr), exprTypmod((Node *) te->expr), exprCollation((Node *) te->expr));

			sift_agg_tlist_add(&q->targetList, e, te->resname, false);
		}
	foreach_ptr(Node, probe, t->probes)
		sift_agg_tlist_add(&q->targetList, (Expr *) sift_agg_key_cols((Node *) probe, cols), psprintf("sift_key%d", ++k), false);
	return q;
}

/* the sub-select without its gates: the probe of a row that fails one is NULL (gated_probe), so the rows of a key are those of the rows that pass them */
static Query *
ungated(const Query *sub, const Ties *t)
{
	Query	   *q = (Query *) copyObject(sub);
	List	   *quals = NIL;

	foreach_ptr(Node, qual, make_ands_implicit((Expr *) sub->jointree->quals))
		if (!list_member_ptr(t->gate_quals, qual))
			quals = lappend(quals, copyObject(qual));
	q->jointree->quals = (Node *) make_ands_explicit(quals);
	return q;
}

/*
 * The dimension of the lateral relation read by probes of its sub-select for the keys of the rows before it (keyed_query), where the sub-select is cut to its first row and reads nothing outside
 * it but its gates and the columns its keys are equal to, of the fact table (a plain table), of the element of its rows or of the table of an earlier dimension, so that each key is one row of the
 * query of the keys and the planner may make a nested loop of the keys and the sub-select; the rows of the keys pass the gates. NULL for none
 */
static bool
keyed_dim(PlannerInfo *root, PlannerInfo *home, const Index *map, RelOptInfo *lateral, Index relid, const SiftAggJoinShape *sh, int at, const Ties *t, const Bitmapset *attrs, SiftAggLateralDim *out, List **rels_out)
{
	const RangeTblEntry *lrte = planner_rt_fetch(lateral->relid, home);
	const RangeTblEntry *frte = planner_rt_fetch(sh->fact->relid, root);
	List	   *cols,
			   *rels,
			   *vis,
			   *junk = NIL,
			   *kquals;
	Query	   *sub,
			   *keys;
	PlannerInfo *planned;
	Path	   *path;
	const JoinPath *loop;
	Cost		run;
	int64		from, to;

	if (!sift_nestloop_allowed(lateral) || frte->rtekind != RTE_RELATION || (frte->inh && has_subclass(frte->relid)) || ranked_rows(lrte->subquery, &from, &to))
		return false;
	sub = ungated(lrte->subquery, t);
	vis = visible_outputs(attrs, sub, &junk);
	sub->targetList = list_concat(vis, junk);
	if (map != NULL && (sub = sift_agg_lift_outer_cols(sub, map)) == NULL)
		return false;
	cols = sift_agg_outer_cols(sub);
	if (!sift_agg_outer_cols_match(cols, t->probes) || (rels = sift_agg_key_rels(root, sh, at, cols)) == NIL)
		return false;
	kquals = list_concat(sift_agg_key_ties(root, rels), t->gates);
	foreach_node(RestrictInfo, ri, sh->resid)
		if (!ri->pseudoconstant && !agg_node_may_raise((Node *) ri->clause) && !contain_volatile_functions((Node *) ri->clause))
			kquals = list_append_unique_ptr(kquals, ri->clause);
	{
		LateralPlanMemo *memo = lateral_memo_of(root);
		const int	map_len = map != NULL ? home->simple_rel_array_size : 0;
		const bool	has_elem = sh->elem != NULL;
		KeyedDimMemoEntry *e;
		MemoryContext oldcxt;
		bool		ok = false;

		for (e = memo->keyed; e != NULL; e = e->next)
			if (e->home == home && e->lateral == lateral && e->relid == relid &&
				e->fact == sh->fact && e->has_elem == has_elem &&
				memo_map_equal(e->map, e->map_len, map, map_len) &&
				bms_equal(e->attrs, attrs) &&
				memo_ptr_list_equal(e->rels, rels) &&
				equal(e->kquals, kquals))
			{
#ifdef SIFT_TESTING
				keyed_dim_memo_hits++;
#endif
				if (e->ok)
				{
					*out = e->dim;
					if (rels_out != NULL)
						*rels_out = rels;
				}
				return e->ok;
			}
		if ((keys = sift_agg_keys_query(root, rels, kquals, cols)) != NULL)
		{
			if (has_elem)
				sift_agg_keys_order(keys, cols, t->keys, t->probes, scan_of(native_path(lateral)));
#ifdef SIFT_TESTING
			keyed_dim_subq_plans++;
#endif
			planned = sift_subquery_planner(root->glob, keyed_query(attrs, sub, keys, t, cols), root, lrte->eref->aliasname);
			out->rel = dimension_rel(root, lateral, relid, planned, t, attrs, out);
			if (out->rel != NULL && dimension_quals(out->rel, lateral, map))
			{
				set_cheapest(fetch_upper_rel(planned, UPPERREL_FINAL, NULL));
				path = fetch_upper_rel(planned, UPPERREL_FINAL, NULL)->cheapest_total_path;
				loop = (const JoinPath *) (IsA(path, ProjectionPath) ? ((const ProjectionPath *) path)->subpath : path);
				if (IsA(loop, NestPath) && (run = sift_agg_probe_run_cost(loop->innerjoinpath)) >= 0)
				{
					path = dimension_path(out->rel, path);
					path->rows = out->rel->rows = Min(sift_agg_keys_rows(root, rels, cols), loop->outerjoinpath->rows);
					path->total_cost = sift_agg_dim_cost(root, loop->outerjoinpath, sh->fact) + path->rows * (run + cpu_tuple_cost);
					out->rel->pathlist = out->rel->cheapest_parameterized_paths = list_make1(path);
					out->rel->cheapest_startup_path = out->rel->cheapest_total_path = path;
					ok = true;
				}
			}
		}
		oldcxt = MemoryContextSwitchTo(root->planner_cxt);
		e = palloc0(sizeof(KeyedDimMemoEntry));
		e->home = home;
		e->lateral = lateral;
		e->relid = relid;
		e->map = memo_map_copy(root->planner_cxt, map, map_len);
		e->map_len = map_len;
		e->attrs = bms_copy(attrs);
		e->fact = sh->fact;
		e->has_elem = has_elem;
		e->rels = list_copy(rels);
		e->kquals = copyObject(kquals);
		e->ok = ok;
		if (ok)
			e->dim = *out;
		e->next = memo->keyed;
		memo->keyed = e;
		MemoryContextSwitchTo(oldcxt);
		if (ok && rels_out != NULL)
			*rels_out = rels;
		return ok;
	}
}

/*
 * what the node pays to read the dimension of rel into its table, as the plans of a dimension are chosen (sift_agg_read_cost): a keyed one the keys of the fact rows read and a run of the
 * sub-select for each, the other the plan of its query as the cache holds the pages it reads
 */
static Cost
dim_load(PlannerInfo *root, const RelOptInfo *fact, const RelOptInfo *rel, bool keyed)
{
	const Path *path = rel->cheapest_total_path;
	const Path *sub = ((const SubqueryScanPath *) path)->subpath;

	return (keyed ? path->total_cost : sift_agg_read_cost(root, sub, fact) + path->total_cost - sub->total_cost) + rel->rows * cpu_operator_cost * 2.0;
}

/* the probe of the first key where the outer row passes the gates, else NULL, which matches no row of the sub-select: a row that fails a gate has none, as the sub-select gives it no row */
static const Node *
gated_probe(const Node *probe, List *gates)
{
	CaseExpr   *c = makeNode(CaseExpr);
	CaseWhen   *w = makeNode(CaseWhen);

	w->expr = make_ands_explicit(gates);
	w->result = (Expr *) copyObject(probe);
	w->location = -1;
	c->casetype = exprType(probe);
	c->casecollid = exprCollation(probe);
	c->args = list_make1(w);
	c->defresult = (Expr *) makeNullConst(c->casetype, exprTypmod(probe), c->casecollid);
	c->location = -1;
	return (const Node *) c;
}

/*
 * A LEFT JOIN of the sub-select cut to its first row gives each row before it one row, matched or not: where the statement reads none of its outputs and no condition of the join may raise,
 * the dimension has no row (no row of its table is read) and the join keeps each row once
 */
static bool
unread_left(PlannerInfo *home, const RelOptInfo *lateral, const RangeTblEntry *rte, SiftAggJoinMode mode, const Bitmapset *attrs)
{
	if (mode != SAGG_J_LEFT_EQUI || rte->rtekind != RTE_SUBQUERY || rte->subquery->limitOffset != NULL || !limit_is_one(rte->subquery->limitCount) || lateral->baserestrictinfo != NIL)
		return false;
	if (needed_column(attrs, InvalidAttrNumber))
		return false;
	foreach_node(TargetEntry, te, rte->subquery->targetList)
		if (!te->resjunk && needed_column(attrs, te->resno))
			return false;
	foreach_node(RestrictInfo, ri, lateral->joininfo)
		if (agg_node_may_raise((Node *) ri->clause) || contain_volatile_functions((Node *) ri->clause))
			return false;
	return !contain_volatile_functions((Node *) rte->subquery) &&
		!agg_planned_dim_may_raise(home, (Node *) rte->subquery) &&
		(lateral->subroot == NULL || !agg_planned_query_may_raise(lateral->subroot));
}

static bool
lateral_join_dim(PlannerInfo *root, PlannerInfo *home, const Index *map, RelOptInfo *lateral, Index relid,
				 SiftAggJoinShape *sh, int at, bool check_raise, const SubPlan *sp, int outer_resid_len, int ndims)
{
	SiftAggJoinDim *d = &sh->dim[at];
	SiftAggLateralDim ld = {0},
				kld = {0};
	SiftAggLateralDim *used;
	const RangeTblEntry *rte = planner_rt_fetch(lateral->relid, home);
	const RangeTblEntry *source;
	Ties		t = {.map = map};
	List	   *krels = NIL;
	Bitmapset  *attrs;
	bool		unread, has_keyed, has_dimension;

	if (lateral->rtekind != RTE_SUBQUERY || lateral->lateral_relids == NULL ||
		(source = one_row_table(rte->subquery)) == NULL || !split_ties(rte->subquery, &t))
		return false;
	attrs = needed_columns(lateral);
	unread = unread_left(home, lateral, rte, d->mode, attrs);
	has_dimension = sift_agg_lateral_dim(root, home, rte, source, map, lateral, relid, unread, &t, attrs, &ld);
	has_keyed = has_dimension && !unread &&
		!(!check_raise && sift_agg_dim_rel_ok(root, ld.rel, ndims) && dim_load(root, sh->fact, ld.rel, false) <= 2.0) &&
		keyed_dim(root, home, map, lateral, relid, sh, at, &t, attrs, &kld, &krels);
	bms_free(attrs);
	if (!has_dimension)
		return false;
	d->probed = has_keyed && (dim_load(root, sh->fact, kld.rel, true) < dim_load(root, sh->fact, ld.rel, false) || !sift_agg_dim_rel_ok(root, ld.rel, ndims));
	if (d->probed && check_raise &&
		(!sift_agg_dim_rel_ok(root, kld.rel, ndims) ||
		 sift_agg_keyed_dim_may_raise(root, sh, at, krels, kld.rel->subroot, sp, outer_resid_len)))
	{
		if (!sift_agg_dim_rel_ok(root, ld.rel, ndims) ||
			(ld.rel->subroot != NULL && agg_planned_query_may_raise(ld.rel->subroot)))
			return false;
		d->probed = false;
	}
	used = d->probed ? &kld : &ld;
	d->ranked = used->ranked;
	if (ld.gates != NIL)
	{
		int			gk = -1;

		for (int k = 0; k < used->nkeys; k++)
		{
			const int	r = map != NULL ? sift_agg_join_expr_role(sh, used->probe[k]) : ROLE_FACT;

			if (!used->null_safe[k] && (gk < 0 || (r != ROLE_NONE && r != ROLE_ELEM)))
			{
				gk = k;
				if (map == NULL || (r != ROLE_NONE && r != ROLE_ELEM))
					break;
			}
		}
		if (gk < 0)
			return false;
		used->probe[gk] = gated_probe(used->probe[gk], ld.gates);
	}
	d->rel = used->rel;
	d->lateral = true;
	for (int k = 0; k < used->nkeys; k++)
	{
		const int	role = sift_agg_join_expr_role(sh, used->probe[k]);

		if (role == ROLE_NONE || role >= at || (!IsA(used->probe[k], Var) && !sift_agg_pgexpr_plan_ok(NULL, (const Expr *) used->probe[k])) ||
			!sift_agg_join_add_key_expr_mode(d, used->probe[k], used->key[k], NULL, used->op[k], used->coll[k], used->null_safe[k]))
			return false;
	}
	return true;
}

bool
sift_agg_lateral_join_dim(PlannerInfo *root, PlannerInfo *home, const Index *map, RelOptInfo *lateral, Index relid, SiftAggJoinShape *sh, int at)
{
	return lateral_join_dim(root, home, map, lateral, relid, sh, at, false, NULL, 0, sh->nd);
}

bool
sift_agg_lateral_join_exists_dim(PlannerInfo *root, PlannerInfo *home, const Index *map, RelOptInfo *lateral, Index relid, SiftAggJoinShape *sh, int at,
								 const SubPlan *sp, int outer_resid_len, int ndims)
{
	return lateral_join_dim(root, home, map, lateral, relid, sh, at, true, sp, outer_resid_len, ndims);
}

void
sift_agg_lateral_adopt(PlannerInfo *root, const List *dim_paths, const List *dim_plans)
{
	ListCell   *pc, *sc;

	forboth(pc, dim_paths, sc, dim_plans)
		sift_agg_lateral_register(root, ((Path *) lfirst(pc))->parent, lfirst(sc));
}

#ifdef SIFT_TESTING
PG_FUNCTION_INFO_V1(sift_test_lateral_plan_stats);
Datum
sift_test_lateral_plan_stats(PG_FUNCTION_ARGS)
{
	bool		reset = PG_GETARG_BOOL(0);
	TupleDesc	tupdesc;
	Datum		values[5];
	bool		nulls[5] = {false, false, false, false, false};

	if (get_call_result_type(fcinfo, NULL, &tupdesc) != TYPEFUNC_COMPOSITE)
		elog(ERROR, "return type must be a row type");
	values[0] = Int64GetDatum(lateral_dim_subq_plans);
	values[1] = Int64GetDatum(keyed_dim_subq_plans);
	values[2] = Int64GetDatum(sift_agg_join_test_try_fact_calls(reset));
	values[3] = Int64GetDatum(lateral_dim_memo_hits);
	values[4] = Int64GetDatum(keyed_dim_memo_hits);
	if (reset)
	{
		lateral_dim_subq_plans = 0;
		keyed_dim_subq_plans = 0;
		lateral_dim_memo_hits = 0;
		keyed_dim_memo_hits = 0;
	}
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(tupdesc, values, nulls)));
}
#endif
