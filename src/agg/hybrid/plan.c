/*
 * agg/hybrid/plan.c - the path of Sift Hybrid Scan: a single heap relation with one text query (body @@> 'const' or $1) on a sift index and at least one structured qual, of which a sift_col
 * index of format major 2 (whole, or partial with a predicate the query implies) decides those agg/hybrid/quals.h names exactly: the others stay as quals of the scan for the heap (a query
 * of the text alone is the text index's own scan). A sift_table is its own store and takes the comparisons and NULL tests of a constant. Nothing else the scan could not serve (a row-level
 * policy, a volatile function, a score in a qual, a join). A parameter in the query or a qual leaves the direction to the executor (SIFT_HYB_ADAPTIVE) when both apply; sift_hybrid_choose
 * (hybrid.c) picks the direction, or none and the standard paths stay.
 */
#include "postgres.h"

#include <float.h>
#include <math.h>

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "optimizer/restrictinfo.h"
#include "miscadmin.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/selfuncs.h"

#include "agg/agg.h"
#include "agg/source_rel.h"
#include "agg/hybrid/core.h"
#include "agg/hybrid/int.h"
#include "agg/hybrid/par.h"
#include "agg/hybrid/quals.h"
#include "agg/engine.h"
#include "agg/refuse.h"
#include "bm25/planner/planner.h"
#include "bm25/planner/int.h"
#include "col/am.h"
#include "agg/cost/model.h"
#include "agg/cost/card.h"
#include "agg/join/join.h"
#include "core/catalog.h"
#include "core/store/ops.h"
#include "core/store/table_qual.h"
#include "table/dispatch.h"
#include "core/sift.h"

static set_rel_pathlist_hook_type prev_pathlist_hook;
static create_upper_paths_hook_type prev_upper_hook;

/* The columnar side of the relation the planner reads its columns and operators from: the sift_col index, or the store of the sift_table (NULL index) */
typedef struct SiftHybridStoreRef
{
	IndexOptInfo *index;
	bool		is_table;
	bool		numeric_keys;
	Oid			relid;			/* a sift_table: the table */
	SiftStoreSchema tsch;		/* and the schema of its store */
} SiftHybridStoreRef;

typedef struct HybridPlan
{
	PlannerInfo *root;
	RelOptInfo *rel;
	IndexOptInfo *text;
	SiftHybridStoreRef store;
	Relation	colrel;			/* the sift_col index, open */
	List	   *matches;		/* the RestrictInfo clauses of ANDed @@> matches (or the single OR) */
	List	   *match_exprs;	/* the match Exprs */
	bool		disjunct;		/* match OR quals: quals are the OR's other branch */
	List	   *queries;		/* the query Exprs (one per match) */
	List	   *quals;			/* the quals the store decides, the column on the left */
	List	   *qinfo;			/* of each three integers: SiftHybQualKind, the column of the store's index, whether the pattern folds */
	List	   *clauses;		/* the clauses the scan keeps for the rows it returns: the pushed ones and the others */
	List	   *residuals;		/* the clauses the store does not decide: the heap does */
	bool		residual;		/* a qual the store does not decide */
	bool		params;			/* the query or a qual has a parameter: the selectivities are not known */
	PathKey    *pk;
	bool		ranked;
	int64		k;
	Expr	   *keyset;			/* the hint of hybrid_semi_plan.c, (col = ANY (set)) IS NOT UNKNOWN */
	ScalarArrayOpExpr *key_set;	/* the key set the store takes */
	double		key_scale;		/* the values its init plan is estimated to return over the SIFT_HYB_ARRAY_GUESS values its selectivity assumes; 1 when a parameter leaves them unknown */
} HybridPlan;

/* The column of the store (0-based) a heap attribute is: the column of the index, or the attribute of the table; -1: the store does not hold it */
static int
store_attr(const SiftHybridStoreRef *store, AttrNumber attno)
{
	if (store->is_table)
		return attno > 0 && attno <= store->tsch.natts && store->tsch.att_first[attno] >= 0 ? attno - 1 : -1;
	for (int i = 0; i < store->index->ncolumns; i++)
		if (store->index->indexkeys[i] == attno)
			return i;
	return -1;
}

static bool
scores_only(PlannerInfo *root, RelOptInfo *rel)
{
	bool		is_max;

	foreach_ptr(Node, e, score_exprs(root, rel))
		if (!sift_is_score_expr(e, rel->relid, &is_max) || is_max)
			return false;
	return true;
}

static bool
shape_ok(PlannerInfo *root, RelOptInfo *rel, RangeTblEntry *rte, bool for_agg)
{
	return sift_hybrid_par_shape_ok(root, rel, rte, for_agg) && scores_only(root, rel);
}

/* The index holds attribute v in a form the scan can decode and return without fetching the heap */
static bool
index_holds(IndexOptInfo *ix, Relation colrel, Var *v)
{
	if (v->varattno == SelfItemPointerAttributeNumber)
		return true;
	for (int i = 0; i < ix->ncolumns; i++)
		if (ix->indexkeys[i] == v->varattno)
		{
			const SiftColDef *d = &sift_col_rel(colrel)->schema->cols[sift_col_rel(colrel)->first[i + 1]];

			return sift_hybrid_type_usable(v->vartype) || (v->vartype == NUMERICOID && sift_hybrid_numeric_stored(colrel, d)) ||
				(sift_col_def_arrlen_head(d) && !(d->flags & SIFT_COLD_NOIMAGE) &&
				 (v->vartype == TEXTARRAYOID || v->vartype == INT4ARRAYOID || v->vartype == INT8ARRAYOID));
		}
	return false;
}

/* Count pushable structured quals of clause on index ix, noting whether the leading index key is matched */
static int
index_clause_push(IndexOptInfo *ix, Relation colrel, Expr *clause, bool allow_or, bool *lead)
{
	SiftHybQual q;
	Expr	   *norm;

	if (sift_hybrid_is_key_set(clause))
	{
		if (sift_hybrid_qual_pushable(ix, colrel, ((BooleanTest *) clause)->arg, &q, &norm) && q.kind == SHQ_STD)
		{
			*lead |= q.col == 0;
			return 1;
		}
		return 0;
	}
	if (allow_or && is_orclause((Node *) clause))
	{
		int			best = 0;

		foreach_ptr(Expr, arm, ((BoolExpr *) clause)->args)
		{
			int			n = 0;
			bool		ok = true;

			foreach_ptr(Expr, c, is_andclause((Node *) arm) ? ((BoolExpr *) arm)->args : list_make1(arm))
			{
				if (sift_hybrid_qual_pushable(ix, colrel, c, &q, &norm))
				{
					*lead |= q.col == 0;
					n++;
				}
				else
					ok = false;
			}
			if (ok && n > best)
				best = n;
		}
		return best;
	}
	if (sift_hybrid_qual_pushable(ix, colrel, clause, &q, &norm))
	{
		*lead |= q.col == 0;
		return 1;
	}
	return 0;
}

/* Score a candidate F2 sift_col index: higher tuple wins; agg prioritizes full coverage, scan prioritizes pushed quals */
static bool
better_col_index(bool agg, bool covers, int pushed, int held, bool lead, int ncols,
				 bool best_covers, int best_pushed, int best_held, bool best_lead, int best_cols)
{
	if (!agg && (pushed > 0) != (best_pushed > 0))
		return pushed > 0;
	if (agg && covers != best_covers)
		return covers;
	if (pushed != best_pushed)
		return pushed > best_pushed;
	if (!agg && covers != best_covers)
		return covers;
	if (held != best_held)
		return held > best_held;
	return lead != best_lead ? lead : ncols < best_cols;
}

/* Pick the best covering F2 sift_col index for the query's quals and output columns */
static IndexOptInfo *
col_index(HybridPlan *h, bool agg, List *extra_exprs)
{
	List	   *cands = NIL, *needed = NIL;
	IndexOptInfo *best = NULL;
	int			best_pushed = -1, best_held = -1, best_cols = INT_MAX;
	bool		best_covers = false, best_lead = false;

	foreach_ptr(IndexOptInfo, ix, h->rel->indexlist)
		if ((ix->indpred == NIL || ix->predOK) && !ix->hypothetical && sift_store_ops_may_own(ix->relam, false) &&
			sift_store_ops_serves_hybrid(sift_store_ops_for_oid(ix->indexoid, false)))
			cands = lappend(cands, ix);
	if (cands == NIL)
		return NULL;
	if (list_length(cands) == 1)
		return linitial_node(IndexOptInfo, cands);
	{
		List	   *exprs = list_copy(h->rel->reltarget->exprs);

		foreach_node(RestrictInfo, ri, h->rel->baserestrictinfo)
			if (!list_member_ptr(h->matches, ri) && !sift_hybrid_is_key_set(ri->clause))
				exprs = lappend(exprs, ri->clause);
		if (extra_exprs != NIL)
			exprs = list_concat(exprs, list_copy(extra_exprs));
		foreach_node(Var, v, pull_var_clause((Node *) exprs, PVC_RECURSE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS))
			if ((Index) v->varno == h->rel->relid)
				needed = list_append_unique(needed, v);
	}
	foreach_ptr(IndexOptInfo, ix, cands)
	{
		Relation	colrel = index_open(ix->indexoid, AccessShareLock);
		int			pushed = 0,
					held = 0;
		bool		lead = false,
					covers;

		foreach_node(RestrictInfo, ri, h->rel->baserestrictinfo)
			if (!list_member_ptr(h->matches, ri) && !ri->pseudoconstant && !contain_volatile_functions((Node *) ri->clause))
				pushed += index_clause_push(ix, colrel, ri->clause, h->matches == NIL, &lead);
		foreach_node(Var, v, needed)
			held += index_holds(ix, colrel, v);
		covers = held == list_length(needed);
		index_close(colrel, AccessShareLock);
		if (best == NULL || better_col_index(agg, covers, pushed, held, lead, ix->ncolumns,
											 best_covers, best_pushed, best_held, best_lead, best_cols))
		{
			best = ix;
			best_pushed = pushed;
			best_held = held;
			best_covers = covers;
			best_lead = lead;
			best_cols = ix->ncolumns;
		}
	}
	return best;
}

/* The columnar side: the store of the sift_table, or the best F2 sift_col index of the heap (opened as colrel) */
static bool
pick_store(HybridPlan *h, RangeTblEntry *rte, bool agg, List *extra_exprs)
{
	if (sift_relid_is_sift_table(rte->relid))
	{
		const SiftStoreOps *ops = sift_store_ops_for_oid(rte->relid, true);

		h->store.relid = rte->relid;
		h->store.is_table = sift_store_ops_serves_hybrid(ops) && ops->zone != NULL && ops->schema(rte->relid, true, &h->store.tsch);
		h->store.numeric_keys = h->store.is_table && ops->hybrid->numeric_keys;
	}
	else
		h->store.index = col_index(h, agg, extra_exprs);
	if (h->store.index != NULL)
		h->colrel = index_open(h->store.index->indexoid, AccessShareLock);
	return h->store.is_table || h->store.index != NULL;
}

static void
close_store(HybridPlan *h)
{
	if (h->colrel != NULL)
		index_close(h->colrel, AccessShareLock);
	h->colrel = NULL;
}

static bool
runtime_query(Expr *q)
{
	return !contain_var_clause((Node *) q) && !contain_volatile_functions((Node *) q) && !(IsA(q, Const) && ((Const *) q)->constisnull);
}

static bool
find_match(HybridPlan *h)
{
	const bool	allow_multi = sift_format_version >= SIFT_F2_FMT_2_1;

	foreach_ptr(IndexOptInfo, ix, h->rel->indexlist)
	{
		List	   *matches = NIL,
				   *mexprs = NIL,
				   *queries = NIL;
		Expr	   *q;

		if (!sift_agg_text_index(ix))
			continue;
		foreach_node(RestrictInfo, ri, h->rel->baserestrictinfo)
			if (sift_match_clause((Node *) ri->clause, ix, &q))
			{
				if ((matches != NIL && !allow_multi) || !runtime_query(q))
					return false;
				matches = lappend(matches, ri);
				mexprs = lappend(mexprs, ri->clause);
				queries = lappend(queries, q);
			}
		if (matches != NIL)
		{
			h->text = ix;
			h->matches = matches;
			h->match_exprs = mexprs;
			h->queries = queries;
			return true;
		}
	}
	return false;
}

static bool
no_score(HybridPlan *h, Expr *clause)
{
	ScoreRefs	refs = {h->rel->relid, NIL};

	score_walker((Node *) clause, &refs);
	return refs.found == NIL;
}

static bool
has_param(Node *node, void *context)
{
	return node != NULL && (IsA(node, Param) || expression_tree_walker(node, has_param, context));
}

static Expr *
table_qual(const SiftHybridStoreRef *store, Expr *clause)
{
	Expr	   *q = sift_store_table_qual(&store->tsch, clause);
	List	   *args;

	if (q == NULL || store->numeric_keys)
		return q;
	args = IsA(q, OpExpr) ? ((OpExpr *) q)->args :
		IsA(q, ScalarArrayOpExpr) ? ((ScalarArrayOpExpr *) q)->args : NIL;
	return args != NIL && exprType(linitial(args)) == NUMERICOID ? NULL : q;
}

/* A sift_table decides the comparisons with a constant and the NULL tests, all of them: no residual, no parameter, no key set */
static bool
classify_table_quals(HybridPlan *h)
{
	foreach_node(RestrictInfo, ri, h->rel->baserestrictinfo)
	{
		Expr	   *q;

		if (list_member_ptr(h->matches, ri))
			continue;
		if (ri->pseudoconstant || contain_volatile_functions((Node *) ri->clause) || !no_score(h, ri->clause) || (q = table_qual(&h->store, ri->clause)) == NULL)
			return false;
		h->quals = lappend(h->quals, q);
		h->qinfo = lappend_int(lappend_int(lappend_int(h->qinfo, SHQ_STD), 0), 0);
		h->clauses = lappend(h->clauses, ri->clause);
	}
	return true;
}

static Plan *
key_set_plan(PlannerInfo *root, const Node *n)
{
	if (IsA(n, Param) && ((const Param *) n)->paramkind == PARAM_EXEC)
		foreach_node(SubPlan, sp, root->init_plans)
			if (list_member_int(sp->setParam, ((const Param *) n)->paramid))
				return list_nth(root->glob->subplans, sp->plan_id - 1);
	return NULL;
}

static double
init_plan_rows(PlannerInfo *root, Param *param)
{
	const Plan *plan = key_set_plan(root, (Node *) param);

	return plan != NULL ? plan->plan_rows : 0;
}

static int
key_set_cap(PlannerInfo *root, const ScalarArrayOpExpr *sa)
{
	const Plan *plan = key_set_plan(root, lsecond(sa->args));
	const Node *limit = plan != NULL && IsA(plan, Limit) ? ((const Limit *) plan)->limitCount : NULL;

	return limit != NULL && IsA(limit, Const) ? (int) Min(DatumGetInt64(((const Const *) limit)->constvalue) - 1, (int64) INT_MAX) : Max(sift_hyb_acl_push_max(1, 8), 1);
}

/* The share a key set's init plan is estimated to keep over the share its selectivity took for an array it cannot see, as the executor scales it once the set is bound (key_set_scale of
 * agg/hybrid/store.c); 1 for a set that is no init plan's */
static double
key_set_scale(PlannerInfo *root, ScalarArrayOpExpr *sa, double tuples)
{
	Node	   *set = lsecond(sa->args);
	const double n = IsA(set, Param) ? init_plan_rows(root, (Param *) set) : 0;

	return n <= 0 ? 1.0 : (n > key_set_cap(root, sa) ? Max(tuples, 1.0) : n) / SIFT_HYB_ARRAY_GUESS;
}

static bool
classify_quals(HybridPlan *h)
{
	h->params = false;
	foreach_ptr(Expr, mq, h->queries)
		h->params |= has_param((Node *) mq, NULL);
	if (h->store.is_table)
		return !h->params && classify_table_quals(h);
	foreach_node(RestrictInfo, ri, h->rel->baserestrictinfo)
	{
		SiftHybQual q;
		Expr	   *norm;

		if (list_member_ptr(h->matches, ri))
			continue;
		if (ri->pseudoconstant || contain_volatile_functions((Node *) ri->clause) || !no_score(h, ri->clause))
			return false;
		if (sift_hybrid_is_key_set(ri->clause))
		{
			h->keyset = ri->clause;
			if (sift_hybrid_qual_pushable(h->store.index, h->colrel, ((BooleanTest *) ri->clause)->arg, &q, &norm) && q.kind == SHQ_STD)
			{
				h->quals = lappend(h->quals, norm);
				h->key_set = (ScalarArrayOpExpr *) ((BooleanTest *) ri->clause)->arg;
				h->qinfo = lappend_int(lappend_int(lappend_int(h->qinfo, SHQ_KEYSET), q.col), key_set_cap(h->root, h->key_set));
			}
			continue;
		}
		h->clauses = lappend(h->clauses, ri->clause);
		if (sift_hybrid_qual_pushable(h->store.index, h->colrel, ri->clause, &q, &norm))
		{
			h->quals = lappend(h->quals, norm);
			h->qinfo = lappend_int(lappend_int(lappend_int(h->qinfo, q.kind), q.col), q.fold);
			h->params |= has_param((Node *) norm, NULL);
		}
		else
		{
			h->residual = true;
			h->residuals = lappend(h->residuals, ri->clause);
		}
	}
	return true;
}

/* One branch of the OR of the match: its conjuncts, each a qual the store decides and none reading a score; the quals and their qinfo are added */
static bool
or_branch(HybridPlan *h, Expr *branch, List **quals, List **qinfo)
{
	foreach_ptr(Expr, c, is_andclause((Node *) branch) ? ((BoolExpr *) branch)->args : list_make1(branch))
	{
		SiftHybQual q = {SHQ_STD, 0, false};
		Expr	   *norm;

		if (contain_mutable_functions((Node *) c) || !no_score(h, c))
			return false;
		if (h->store.is_table)
			norm = table_qual(&h->store, c);
		else if (!sift_hybrid_qual_pushable(h->store.index, h->colrel, c, &q, &norm))
			norm = NULL;
		if (norm == NULL)
			return false;
		*quals = lappend(*quals, norm);
		*qinfo = lappend_int(lappend_int(lappend_int(*qinfo, q.kind), q.col), q.fold);
	}
	return true;
}

/* A text match ORed with structured quals the store decides (the match is a constant query): the OR is the scan's match, the other branch its quals */
static bool
find_or_match(HybridPlan *h)
{
	foreach_ptr(IndexOptInfo, ix, h->rel->indexlist)
	{
		if (!sift_agg_text_index(ix))
			continue;
		foreach_node(RestrictInfo, ri, h->rel->baserestrictinfo)
		{
			List	   *args = is_orclause((Node *) ri->clause) ? ((BoolExpr *) ri->clause)->args : NIL;

			if (list_length(args) != 2 || ri->pseudoconstant || contain_volatile_functions((Node *) ri->clause))
				continue;
			for (int side = 0; side < 2; side++)
			{
				Expr	   *m = list_nth(args, side),
						   *q;
				List	   *quals = NIL,
						   *qinfo = NIL;

				if (!sift_match_clause((Node *) m, ix, &q) || !IsA(q, Const) || ((Const *) q)->constisnull || !or_branch(h, list_nth(args, 1 - side), &quals, &qinfo))
					continue;
				*h = (HybridPlan) {.root = h->root,.rel = h->rel,.text = ix,.store = h->store,.colrel = h->colrel,.matches = list_make1(ri),.match_exprs = list_make1(m),.disjunct = true,
					.queries = list_make1(q),.quals = quals,.qinfo = qinfo};
				return true;
			}
		}
	}
	return false;
}

/* The store gives a column of the query's rows back: of a type it decodes, or an array whose image it keeps */
static bool
store_holds(HybridPlan *h, Var *v)
{
	if (v->varattno == SelfItemPointerAttributeNumber)
		return true;
	if (store_attr(&h->store, v->varattno) < 0)
		return false;
	if (h->store.is_table)
		return sift_store_table_col_exact(&h->store.tsch, v->varattno);
	for (int i = 0; i < h->store.index->ncolumns; i++)
		if (h->store.index->indexkeys[i] == v->varattno)
		{
			const SiftColDef *d = &sift_col_rel(h->colrel)->schema->cols[sift_col_rel(h->colrel)->first[i + 1]];

			return sift_hybrid_type_usable(v->vartype) || (v->vartype == NUMERICOID && sift_hybrid_numeric_stored(h->colrel, d)) || (sift_col_def_arrlen_head(d) && !(d->flags & SIFT_COLD_NOIMAGE) &&
														   (v->vartype == TEXTARRAYOID || v->vartype == INT4ARRAYOID || v->vartype == INT8ARRAYOID));
		}
	return false;
}

static bool
store_covers(HybridPlan *h)
{
	List	   *vars = pull_var_clause((Node *) list_concat_copy(h->rel->reltarget->exprs, h->clauses), PVC_RECURSE_PLACEHOLDERS);

	foreach_node(Var, v, vars)
		if ((Index) v->varno == h->rel->relid && !store_holds(h, v))
			return false;
	return true;
}

/* The keys a plan that probes the table by the tenant's key set reads, when a btree starts on the column the set names and the set is known (not a parameter's value); else 0. A query that reads the score gets it from the text index, so no probe serves it */
static double
probe_rows(HybridPlan *h)
{
	ScalarArrayOpExpr *sa;
	Node	   *col,
			   *set;

	if (h->keyset == NULL || h->params || h->ranked || score_exprs(h->root, h->rel) != NIL || !enable_nestloop || !enable_indexscan)
		return 0;
	sa = (ScalarArrayOpExpr *) ((BooleanTest *) h->keyset)->arg;
	col = linitial(sa->args);
	set = lsecond(sa->args);
	while (IsA(col, RelabelType))
		col = (Node *) ((RelabelType *) col)->arg;
	if (!IsA(col, Var) || !IsA(set, Param))
		return 0;
	foreach_ptr(IndexOptInfo, ix, h->rel->indexlist)
		if (ix->relam == BTREE_AM_OID && ix->indpred == NIL && ix->indexkeys[0] == ((Var *) col)->varattno)
			return init_plan_rows(h->root, (Param *) set);
	return 0;
}

static bool
is_exists_subplan(Node *n)
{
	if (IsA(n, SubPlan))
		return ((SubPlan *) n)->subLinkType == EXISTS_SUBLINK;
	return IsA(n, AlternativeSubPlan) && is_exists_subplan(linitial(((AlternativeSubPlan *) n)->subplans));
}

/* [(] EXISTS (..) [) IS TRUE]: the sub-select of the planner's key set (agg/hybrid/semi_plan.c) says it as a SubPlan, or the choice between its plans */
static bool
is_exists_clause(Expr *clause)
{
	Node	   *n = (Node *) clause;

	if (IsA(n, BooleanTest) && ((BooleanTest *) n)->booltesttype == IS_TRUE)
		n = (Node *) ((BooleanTest *) n)->arg;
	return is_exists_subplan(n);
}

/* A qual stays for the heap to check on each match: a residual, but for a tenant's EXISTS whose key set the store takes, which leaves the rows exact (sift_hybrid_rows_exact) */
static bool
heap_checks(HybridPlan *h)
{
	const bool	set_taken = h->key_set != NULL && h->key_scale * SIFT_HYB_ARRAY_GUESS <= key_set_cap(h->root, h->key_set);

	foreach_ptr(Expr, c, h->residuals)
		if (!(set_taken && is_exists_clause(c)))
			return true;
	return false;
}

/* The share of the granules of the store its zones, TID envelopes and lead key leave for the structured quals (the clauses the store decides) */
static double
store_prune(HybridPlan *h)
{
	List	   *pushed = NIL;

	foreach_node(RestrictInfo, ri, h->rel->baserestrictinfo)
		if (!list_member_ptr(h->matches, ri) && !list_member_ptr(h->residuals, ri->clause))
			pushed = lappend(pushed, ri);
	if (h->store.is_table)
		return sift_agg_table_prune(h->root, h->rel->relid, pushed, sift_agg_table_lead(h->store.relid));
	return sift_agg_index_prune(h->root, h->rel, h->store.index, pushed);
}

static void
estimate(HybridPlan *h, SiftHybridEst *e)
{
	RelOptInfo *rel = h->rel;
	const double key_scale = h->key_scale = h->key_set != NULL && !h->params ? key_set_scale(h->root, h->key_set, rel->tuples) : 1.0;
	double		rows = Max(rel->tuples, 1.0),
				granules = Max(1.0, ceil(rows / sift_f2_granule_rows())),
				sel_col = h->quals == NIL ? 1.0 : Min(1.0, clauselist_selectivity(h->root, h->quals, rel->relid, JOIN_INNER, NULL) * key_scale),
				cold = 1.0 - Min(1.0, (double) effective_cache_size / Max((double) rel->pages, 1.0)),
				sel_bm25 = 1.0,
				docs,
				postings;
	Cost		dict = 0;

	foreach_ptr(Expr, me, h->match_exprs)
		sel_bm25 *= clause_selectivity(h->root, (Node *) me, rel->relid, JOIN_INNER, NULL);
	docs = rows * sel_bm25;
	postings = docs;
	if (sift_query_estimate(h->text, h->queries, &docs, &postings, &dict) && (h->text->indpred != NIL || list_length(h->queries) > 1))
		sel_bm25 = Min(docs / rows, 1.0);
	*e = (SiftHybridEst) {
		.host = h->store.is_table ? SIFT_HYB_HOST_TABLE : SIFT_HYB_HOST_COL,.rows = rows,.granules = granules,
		.col_granules = granules * (h->disjunct ? sift_hybrid_granule_hit(sel_col, rows / granules) : store_prune(h)),
		.heap_fetch = h->store.is_table ? SIFT_TABLE_VET_OPS * cpu_operator_cost : SIFT_HYB_HEAP_ROW + random_page_cost * cold,
		.row_fetch = (h->store.is_table ? SIFT_HYB_TABLE_ROW : SIFT_HYB_HEAP_ROW) + random_page_cost * cold,.sel_col = sel_col,
		.sel_bm25 = sel_bm25,.postings = postings,
		.limit = h->k,.hit_budget = work_mem * 1024.0,.ranked = h->ranked,.has_col_quals = h->quals != NIL,.covered = store_covers(h),
		.sel_acl = 1.0,.has_residual = heap_checks(h),.bm25_dict_cost = dict,.allvisfrac = rel->allvisfrac,
		.reads_score = score_exprs(h->root, rel) != NIL,.heap_blocks = ceil(Max((double) rel->pages, 1.0) / SIFT_BLK_PAGES),
		.wide_scan = sift_format_version >= SIFT_F2_FMT_2_1 && (is_partition(rel) || bms_membership(h->root->all_baserels) != BMS_SINGLETON || list_length(h->queries) > 1)
	};
	e->probe_rows = probe_rows(h);
	e->probeable = e->probe_rows > 0;
}

/* The numbers the executor needs to choose a direction once the query is bound (SIFT_HYB_ADAPTIVE) */
static List *
estimate_consts(const HybridPlan *h, const SiftHybridEst *e)
{
	const double v[] = {e->rows, e->granules, e->col_granules, e->heap_fetch, e->sel_col / h->key_scale, e->limit, e->allvisfrac, e->heap_blocks};
	List	   *l = NIL;

	for (int i = 0; i < SIFT_NHYBE; i++)
		l = lappend(l, makeConst(FLOAT8OID, -1, InvalidOid, sizeof(float8), Float8GetDatum(v[i]), false, FLOAT8PASSBYVAL));
	return l;
}

static List *
scan_tlist(PlannerInfo *root, RelOptInfo *rel, List *quals)
{
	List	   *vars = pull_var_clause((Node *) list_concat_copy(rel->reltarget->exprs, quals), PVC_RECURSE_PLACEHOLDERS),
			   *exprs = NIL,
			   *tlist = NIL;
	int			resno = 1;

	foreach_node(Var, v, vars)
		if ((Index) v->varno == rel->relid)
			exprs = list_append_unique(exprs, v);
	exprs = list_concat(exprs, list_copy(score_exprs(root, rel)));
	foreach_ptr(Node, e, exprs)
		tlist = lappend(tlist, makeTargetEntry((Expr *) e, resno++, NULL, false));
	return tlist;
}

static List *
score_outputs(PlannerInfo *root, RelOptInfo *rel, List *tlist)
{
	foreach_ptr(Node, e, score_exprs(root, rel))
		if (tlist_member((Expr *) e, tlist) == NULL)
			tlist = lappend(list_copy(tlist), makeTargetEntry((Expr *) e, list_length(tlist) + 1, NULL, true));
	return tlist;
}

static Plan *
sift_hybrid_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	List	   *ints = linitial(best->custom_private),
			   *exprs = lthird(best->custom_private),
			   *all = lfourth(best->custom_private),
			   *kept = NIL;

	foreach_node(RestrictInfo, ri, clauses)
		if (list_member(all, ri->clause))
			kept = lappend(kept, ri->clause);
	cs->scan.plan.targetlist = score_outputs(root, rel, tlist);
	cs->scan.plan.qual = kept;
	cs->scan.scanrelid = rel->relid;
	cs->flags = best->flags;
	cs->custom_scan_tlist = scan_tlist(root, rel, list_concat_copy(list_copy(all), exprs));
	cs->custom_exprs = exprs;
	cs->custom_private = list_make2(ints, lsecond(best->custom_private));
	cs->custom_private = lappend(cs->custom_private, list_nth(best->custom_private, 4));
	cs->methods = &sift_hybrid_plan_methods;
	root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) list_nth_int(ints, SIFT_HYBP_TEXT_INDEX));
	root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) list_nth_int(ints, SIFT_HYBP_STORE_OID));
	return &cs->scan.plan;
}

static const CustomPathMethods sift_hybrid_path_methods = {"Sift Hybrid Scan", sift_hybrid_plan_path, NULL};

static void
add_path_of(HybridPlan *h, const SiftHybridEst *e, SiftHybridDir dir, double cost)
{
	CustomPath *cp = makeNode(CustomPath);
	List	   *ints = list_make5_int(dir, h->store.is_table ? SIFT_HYB_HOST_TABLE : SIFT_HYB_HOST_COL, (int) h->text->indexoid,
									   (int) (h->store.is_table ? h->store.relid : h->store.index->indexoid), (int) h->k);
	bool		par_safe;

	ints = lappend_int(lappend_int(lappend_int(lappend_int(lappend_int(ints, h->ranked), 0), e->covered), h->residual), list_length(h->queries));
	par_safe = sift_hybrid_par_can_parallel(h->root, h->rel, h->disjunct, h->ranked, h->k, h->keyset, h->queries, h->quals, h->clauses);
	cp->path.pathtype = T_CustomScan;
	cp->path.parent = h->rel;
	cp->path.pathtarget = h->rel->reltarget;
	cp->path.rows = clamp_row_est(e->rows * (dir == SIFT_HYB_OR ? e->sel_bm25 + e->sel_col - e->sel_bm25 * e->sel_col : e->sel_bm25 * e->sel_col));
	cp->path.startup_cost = dir == SIFT_HYB_COL_TO_BM25 || dir == SIFT_HYB_OR ? cost : cost * 0.5;
	cp->path.total_cost = cost;
	cp->path.pathkeys = h->ranked ? list_make1(h->pk) : NIL;
	cp->path.parallel_safe = par_safe;
	cp->path.parallel_aware = false;
	cp->methods = &sift_hybrid_path_methods;
	cp->custom_private = list_make5(ints, h->qinfo, list_concat_copy(h->queries, h->quals), h->clauses, estimate_consts(h, e));
	if (par_safe && (dir == SIFT_HYB_BM25_TO_COL || (dir == SIFT_HYB_ADAPTIVE && !h->params)) && e->rows * e->sel_bm25 >= 1024.0)
		sift_hybrid_par_add_partial(h->root, h->rel, h->text, cp, cost, cp->path.rows);
	add_path(h->rel, &cp->path);
}

/* The cost of a bound query is known only at execution: the adaptive scan is priced just under the best path the planner has for a guessed one (of the rel it adds its path to) */
static double
cheapest_total(RelOptInfo *rel)
{
	double		best = DBL_MAX;

	foreach_ptr(Path, p, rel->pathlist)
		best = Min(best, p->total_cost);
	return best;
}

/* match OR quals: a constant query, the quals that are all the OR's other branch and no other, no score read, no order wanted */
static bool
or_ok(HybridPlan *h)
{
	foreach_node(RestrictInfo, ri, h->rel->baserestrictinfo)
		if (!list_member_ptr(h->matches, ri) && is_orclause((Node *) ri->clause))
			return false;
	return classify_quals(h) && h->keyset == NULL && score_exprs(h->root, h->rel) == NIL;
}

static bool
has_or_clause(RelOptInfo *rel)
{
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		if (is_orclause((Node *) ri->clause))
			return true;
	return false;
}

static void
add_or_path(HybridPlan *h)
{
	SiftHybridEst e;

	estimate(h, &e);
	add_path_of(h, &e, SIFT_HYB_OR, sift_hybrid_or_cost(&e));
}

static void
add_choice_paths(HybridPlan *h)
{
	SiftHybridEst e;
	SiftHybridCosts costs;
	SiftHybridDir dir;

	h->ranked = bms_membership(h->root->all_baserels) == BMS_SINGLETON && sorted_by_score(h->root, h->rel, &h->pk);
	h->k = h->ranked && !h->residual ? scan_limit(h->root, true) : 0;
	estimate(h, &e);
	dir = sift_hybrid_choose(&e, &costs);
	if (h->params && sift_hybrid_both_apply(&e))
		add_path_of(h, &e, SIFT_HYB_ADAPTIVE, Min(Min(costs.col_to_bm25, costs.bm25_to_col), cheapest_total(h->rel) * SIFT_HYB_WIN));
	else if (dir != SIFT_HYB_NONE)
		add_path_of(h, &e, !h->store.is_table && dir == SIFT_HYB_BM25_TO_COL && sift_hybrid_both_apply(&e) ? SIFT_HYB_ADAPTIVE : dir, dir == SIFT_HYB_COL_TO_BM25 ? costs.col_to_bm25 : costs.bm25_to_col);
}

static void
sift_hybrid_pathlist(PlannerInfo *root, RelOptInfo *rel, Index rti, RangeTblEntry *rte)
{
	HybridPlan	h = {.root = root,.rel = rel};
	bool		anded;

	if (prev_pathlist_hook)
		prev_pathlist_hook(root, rel, rti, rte);
	if (!sift_query_touches_sift(root) || !shape_ok(root, rel, rte, false))
		return;
	anded = find_match(&h);
	if (!(anded ? pick_store(&h, rte, false, NIL) : has_or_clause(rel) && pick_store(&h, rte, false, NIL) && find_or_match(&h)))
	{
		close_store(&h);
		return;
	}
	if (h.disjunct)
	{
		if (or_ok(&h))
			add_or_path(&h);
	}
	else if (classify_quals(&h) &&
			 (h.quals != NIL || (sift_format_version >= SIFT_F2_FMT_2_1 &&
								 (is_partition(rel) || bms_membership(root->all_baserels) != BMS_SINGLETON || list_length(h.queries) > 1))))
		add_choice_paths(&h);
	close_store(&h);
}

/* ---- Sift Hybrid Aggregate: the groups folded from the rows of the store, where the statement is one the hybrid scan serves and its aggregates are those of agg/ ---- */

/* The keys and aggregates of the groups, then the Vars of the rel that the quals read: the executor finds the columns of its quals in the entries of the scan's tlist */
static List *
agg_scan_tlist(RelOptInfo *rel, List *scan_tlist, List *exprs)
{
	List	   *tlist = list_copy(scan_tlist);

	foreach_node(Var, v, pull_var_clause((Node *) exprs, PVC_RECURSE_PLACEHOLDERS))
		if ((Index) v->varno == rel->relid && tlist_member((Expr *) v, tlist) == NULL)
			tlist = lappend(tlist, makeTargetEntry((Expr *) copyObject(v), list_length(tlist) + 1, NULL, false));
	return tlist;
}

static const CustomPathMethods sift_hybrid_agg_path_methods;

/* A sift.score the statement reads outside an aggregate belongs to a row the folded scan does not return */
static bool
score_outside_aggs(Node *n, Index *relid)
{
	if (n == NULL || IsA(n, Aggref))
		return false;
	return sift_is_score_expr(n, *relid, NULL) || expression_tree_walker(n, score_outside_aggs, relid);
}

static void
add_agg_path(HybridPlan *h, const SiftHybridEst *e, SiftHybridDir dir, double cost, RelOptInfo *out, const SiftAggSpec *spec, List *scan_tlist, List *group_exprs, List *having)
{
	CustomPath *cp = makeNode(CustomPath);
	List	   *ints = list_make5_int(dir == SIFT_HYB_NONE ? SIFT_HYB_BM25_TO_COL : dir, h->store.is_table ? SIFT_HYB_HOST_TABLE : SIFT_HYB_HOST_COL, (int) h->text->indexoid,
									   (int) (h->store.is_table ? h->store.relid : h->store.index->indexoid), 0),
			   *qinfo = list_copy(h->qinfo),
			   *exprs = list_concat_copy(h->queries, h->quals),
			   *priv_base, *agg_tlist;
	const double groups = clamp_row_est((spec->nkeys == 0 ? 1.0 : estimate_num_groups(h->root, group_exprs, e->rows * e->sel_bm25 * e->sel_col, NULL, NULL)) * Max(spec->nsets, 1));

	ints = lappend_int(lappend_int(lappend_int(lappend_int(lappend_int(ints, false), 0), true), h->residual), list_length(h->queries));
	foreach_ptr(Expr, c, h->residuals)
	{
		exprs = lappend(exprs, c);
		qinfo = lappend_int(lappend_int(lappend_int(qinfo, is_exists_clause(c) ? SHQ_EXISTS : SHQ_RESIDUAL), 0), 0);
	}
	priv_base = list_make3(ints, qinfo, estimate_consts(h, e));
	agg_tlist = agg_scan_tlist(h->rel, scan_tlist, exprs);
	cp->path.pathtype = T_CustomScan;
	cp->path.parent = out;
	cp->path.pathtarget = out->reltarget;
	cp->path.rows = groups;
	cp->path.startup_cost = cp->path.total_cost = cost + cpu_tuple_cost * groups;
	cp->methods = &sift_hybrid_agg_path_methods;
	cp->custom_private = list_make5(priv_base, exprs, sift_agg_spec_pack(spec), agg_tlist, list_make2(having, makeInteger(list_length(scan_tlist))));
	if (dir != SIFT_HYB_NONE)
		add_path(out, &cp->path);
	sift_hybrid_agg_add_par_path(h->root, h->rel, out, e, dir == SIFT_HYB_NONE ? SIFT_HYB_BM25_TO_COL : dir, cost, spec, groups, priv_base, exprs, agg_tlist, having, list_length(scan_tlist), &sift_hybrid_agg_path_methods);
}

/* The matches of an OR are folded from the heap's rows: every column the aggregate reads is of a type those rows are read in */
static bool
or_columns_readable(HybridPlan *h, List *scan_tlist)
{
	foreach_node(Var, v, pull_var_clause((Node *) scan_tlist, PVC_RECURSE_AGGREGATES | PVC_RECURSE_PLACEHOLDERS))
		if ((Index) v->varno == h->rel->relid && v->varattno != SelfItemPointerAttributeNumber && !sift_hybrid_point_type(v->vartype))
			return false;
	return true;
}

/* A text match ORed with structured quals: the OR alone in the restrictions of the rel, the quals' rows folded by the store and the other matches by the heap */
static void
sift_hybrid_or_agg_path(HybridPlan *h, RelOptInfo *rel, RelOptInfo *out, void *extra)
{
	SiftAggSpec	spec;
	List	   *scan_tlist, *group_exprs;
	SiftHybridEst e;

	if (list_length(rel->baserestrictinfo) != 1 || !or_ok(h) ||
		!sift_agg_compile_aggregate(h->root, rel, out, h->store.index, h->colrel, h->store.is_table ? &h->store.tsch : NULL, extra, &spec, &scan_tlist, &group_exprs) ||
		sift_agg_spec_reads_score(&spec) || !or_columns_readable(h, scan_tlist) || score_outside_aggs((Node *) h->root->processed_tlist, &rel->relid))
		return;
	estimate(h, &e);
	e.covered = true;
	add_agg_path(h, &e, SIFT_HYB_OR, sift_hybrid_or_agg_cost(&e), out, &spec, scan_tlist, group_exprs, (List *) ((GroupPathExtraData *) extra)->havingQual);
}

static void
sift_hybrid_agg_paths(PlannerInfo *root, RelOptInfo *rel, RelOptInfo *out, void *extra)
{
	HybridPlan	h = {.root = root,.rel = rel};
	SiftAggSpec	spec;
	List	   *scan_tlist, *group_exprs;
	SiftHybridEst e;
	SiftHybridCosts costs;
	SiftHybridDir dir;
	bool		anded;

	if (!sift_agg_plan_shape(root, rel, out) || !shape_ok(root, rel, planner_rt_fetch(rel->relid, root), true))
		return;
	anded = find_match(&h);
	{
		List	   *agg_exprs = list_concat_copy(root->processed_tlist, (List *) ((GroupPathExtraData *) extra)->havingQual);

		if (!(anded ? pick_store(&h, planner_rt_fetch(rel->relid, root), true, agg_exprs) : has_or_clause(rel) && pick_store(&h, planner_rt_fetch(rel->relid, root), true, agg_exprs) && find_or_match(&h)))
		{
			close_store(&h);
			return;
		}
	}
	if (h.disjunct)
		sift_hybrid_or_agg_path(&h, rel, out, extra);
	else if (classify_quals(&h) && sift_agg_compile_aggregate(root, rel, out, h.store.index, h.colrel, h.store.is_table ? &h.store.tsch : NULL, extra, &spec, &scan_tlist, &group_exprs) &&
			 !score_outside_aggs((Node *) root->processed_tlist, &rel->relid) && !score_outside_aggs((Node *) ((GroupPathExtraData *) extra)->havingQual, &rel->relid))
	{
		List	   *having = (List *) ((GroupPathExtraData *) extra)->havingQual;

		estimate(&h, &e);
		if (sift_agg_search_key_first(root, rel, e.rows * e.sel_bm25))
		{
			sift_agg_refuse("search", AGG_REFUSE_COST, "a scan of a btree on the other conditions reads fewer rows than the scan walks postings", 0, -1);
			close_store(&h);
			return;
		}
		e.covered = true;
		e.reads_score = sift_agg_spec_reads_score(&spec);
		dir = sift_hybrid_agg_choose(&e, &costs);
		if (h.params && sift_hybrid_both_apply(&e))
			add_agg_path(&h, &e, SIFT_HYB_ADAPTIVE, Min(Min(costs.col_to_bm25, costs.bm25_to_col), cheapest_total(out) * SIFT_HYB_WIN), out, &spec, scan_tlist, group_exprs, having);
		else if (dir != SIFT_HYB_NONE || (costs.bm25_to_col < DBL_MAX && max_parallel_workers_per_gather > 0))
			add_agg_path(&h, &e, dir == SIFT_HYB_NONE ? SIFT_HYB_NONE : !h.store.is_table && dir == SIFT_HYB_BM25_TO_COL && sift_hybrid_both_apply(&e) ? SIFT_HYB_ADAPTIVE : dir, dir == SIFT_HYB_COL_TO_BM25 ? costs.col_to_bm25 : costs.bm25_to_col, out, &spec, scan_tlist, group_exprs, having);
	}
	close_store(&h);
}

static Plan *
sift_hybrid_agg_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	List	   *priv = linitial(best->custom_private), *ints = linitial(priv);

	cs->scan.plan.targetlist = tlist;
	cs->scan.plan.qual = linitial(list_nth_node(List, best->custom_private, 4));
	cs->scan.plan.parallel_aware = best->path.parallel_aware;
	cs->scan.plan.parallel_safe = best->path.parallel_safe;
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->custom_exprs = lsecond(best->custom_private);
	cs->custom_scan_tlist = lfourth(best->custom_private);
	cs->custom_private = list_make5(ints, lsecond(priv), lthird(priv), lthird(best->custom_private), lsecond(list_nth_node(List, best->custom_private, 4)));
	cs->methods = &sift_hybrid_agg_plan_methods;
	root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) list_nth_int(ints, SIFT_HYBP_TEXT_INDEX));
	root->glob->relationOids = lappend_oid(root->glob->relationOids, (Oid) list_nth_int(ints, SIFT_HYBP_STORE_OID));
	return &cs->scan.plan;
}

static const CustomPathMethods sift_hybrid_agg_path_methods = {"Sift Hybrid Aggregate", sift_hybrid_agg_plan_path, NULL};

static void
sift_hybrid_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	if (prev_upper_hook)
		prev_upper_hook(root, stage, input_rel, output_rel, extra);
	if (stage == UPPERREL_GROUP_AGG && sift_query_touches_sift(root) && input_rel->reloptkind == RELOPT_BASEREL)
		sift_hybrid_agg_paths(root, input_rel, output_rel, extra);
}

void
sift_hybrid_init(void)
{
	RegisterCustomScanMethods(&sift_hybrid_plan_methods);
	RegisterCustomScanMethods(&sift_hybrid_agg_plan_methods);
	sift_hybrid_semi_init();
	prev_pathlist_hook = set_rel_pathlist_hook;
	set_rel_pathlist_hook = sift_hybrid_pathlist;
	prev_upper_hook = create_upper_paths_hook;
	create_upper_paths_hook = sift_hybrid_upper_paths;
}
