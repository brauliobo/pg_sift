/*
 * agg/plan/placeholder.c - the placeholders of a statement (an expression of a sub-select PostgreSQL pulls up into a join, which an outer join above it may null) as the scan computes them.
 */
#include "postgres.h"

#include "access/sysattr.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/placeholder.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"

#include "agg/ext.h"
#include "agg/join/pairs.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/plan/qual.h"
#include "agg/safety.h"
#include "agg/star/star.h"
#include "agg/unnest/jsonb.h"
#include "core/compat.h"

/* the outer join oj is the LEFT JOIN of an unnest: the scan reads whether a pair has its element */
static bool
elem_left_join(PlannerInfo *root, Index oj)
{
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		if (sj->ojrelid == oj && sj->jointype == JOIN_LEFT)
		{
			int			r = -1;

			while ((r = bms_next_member(sj->min_righthand, r)) >= 0)
				if (planner_rt_fetch(r, root)->rtekind == RTE_FUNCTION)
					return true;
		}
	return false;
}

/*
 * the outer join oj nulls the one relation rels on its nullable side alone: a LEFT JOIN to it or a FULL JOIN, which the scan of that relation runs as the dimension it preserves, whose rows
 * no fact row matched have NULL derivations
 */
static bool
fact_left_join(PlannerInfo *root, Index oj, Relids rels)
{
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		if (sj->ojrelid == oj)
			return bms_membership(rels) == BMS_SINGLETON && (bms_equal(sj->min_righthand, rels) || (sj->jointype == JOIN_FULL && bms_equal(sj->min_lefthand, rels))) &&
				(sj->jointype == JOIN_LEFT || sj->jointype == JOIN_FULL);
	return false;
}

/* the outer joins that null a placeholder: not the grouping of 18, whose grouping sets null their keys in the rows of a super-aggregate, as the scan computes them */
static Relids
outer_nulling(PlannerInfo *root, const PlaceHolderVar *phv)
{
	return sift_phv_outer_nulling(root, phv);
}

/* the LEFT JOIN oj nulls the whole input of the placeholder: it is computed where the rows of the nullable side are, and is NULL in a row the join adds */
static bool
input_nulled_by(PlannerInfo *root, const PlaceHolderVar *phv, Relids oj)
{
	const Node *e = (const Node *) phv->phexpr;

	if (bms_membership(oj) != BMS_SINGLETON || phv->phlevelsup != 0 || contain_volatile_functions((Node *) e) || contain_subplans((Node *) e))
		return false;
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		if (sj->ojrelid == bms_singleton_member(oj))
			return sj->jointype == JOIN_LEFT && bms_is_subset(pull_varnos(root, (Node *) e), sj->min_righthand);
	return false;
}

/* a placeholder one relation computes, which the scan of that relation reads as its expression when it is the fact table (sift_agg_placeholder_values) */
static bool
one_rel_placeholder(PlannerInfo *root, PlaceHolderVar *phv)
{
	return phv->phlevelsup == 0 && bms_membership(find_placeholder_info(root, phv)->ph_eval_at) == BMS_SINGLETON && !contain_volatile_functions((Node *) phv->phexpr);
}

bool
sift_agg_nulled_placeholder(Node *n, PlannerInfo *root)
{
	Relids		oj;

	if (n == NULL)
		return false;
	if (IsA(n, PlaceHolderVar) && !bms_is_empty(oj = outer_nulling(root, (const PlaceHolderVar *) n)) && !sift_agg_placeholder_is_expr(root, (PlaceHolderVar *) n) &&
		(bms_membership(oj) != BMS_SINGLETON ||
		 !(elem_left_join(root, bms_singleton_member(oj)) || fact_left_join(root, bms_singleton_member(oj), ((const PlaceHolderVar *) n)->phrels))) && !input_nulled_by(root, (const PlaceHolderVar *) n, oj) && !one_rel_placeholder(root, (PlaceHolderVar *) n))
		return true;
	return expression_tree_walker(n, sift_agg_nulled_placeholder, root);
}

/* the outer join sj nulls the relation rel: its nullable side, or either side of a FULL JOIN */
static bool
join_nulls(const SpecialJoinInfo *sj, Index rel)
{
	return bms_is_member(rel, sj->min_righthand) || (sj->jointype == JOIN_FULL && bms_is_member(rel, sj->min_lefthand));
}

/*
 * the outer join oj of the placeholder is one the star join of p keeps the rows of a dimension for (a spine of buckets LEFT JOIN the rows of the scan), which nulls all the placeholder reads:
 * a join that nulls the fact table, not the LEFT JOIN of its unnest, whose rows of no element the scan has
 */
static bool
kept_dims_join(const AggPlan *p, const PlaceHolderVar *phv, Relids oj)
{
	const SiftAggExt *x = p->xseed;
	bool		preserved = false,
				fact = false;

	if (x == NULL || !input_nulled_by(p->root, phv, oj))
		return false;
	foreach_node(SpecialJoinInfo, sj, p->root->join_info_list)
		fact |= sj->ojrelid == bms_singleton_member(oj) && join_nulls(sj, p->rel->relid);
	if (!fact)
		return false;
	for (int d = 0; d < x->ndims; d++)
		preserved |= sift_star_preserves_dim(x->dim[d].mode);
	return preserved;
}

/* the placeholder reads the scanned table and its element only, which every row of the scan has and a row of a dimension no fact row matched has none of */
static bool
scan_side(const AggPlan *p, const PlaceHolderVar *phv)
{
	Relids		scan = p->elem_rel != NULL ? bms_union(p->rel->relids, p->elem_rel->relids) : p->rel->relids;

	return bms_is_subset(pull_varnos(p->root, (Node *) phv->phexpr), scan);
}

/* a placeholder the scan computes before its join (sift_agg_placeholder_values): no join nulls it there, and the pipe gives the rows the join adds a NULL of it */
static Node *
below_join(const PlaceHolderVar *phv, Node *e)
{
	PlaceHolderVar *b = (PlaceHolderVar *) copyObjectImpl(phv);

	b->phexpr = (Expr *) e;
	b->phnullingrels = NULL;
	return (Node *) b;
}

bool
sift_agg_placeholder_below_join(const Node *n)
{
	return n != NULL && IsA(n, PlaceHolderVar) && bms_is_empty(((const PlaceHolderVar *) n)->phnullingrels);
}

static Node *
below_join_stripped(Node *n, void *cx)
{
	if (sift_agg_placeholder_below_join(n))
		return below_join_stripped((Node *) ((PlaceHolderVar *) n)->phexpr, cx);
	return expression_tree_mutator(n, below_join_stripped, cx);
}

Node *
sift_agg_placeholder_strip(Node *n)
{
	return below_join_stripped(n, NULL);
}

/* unwrap PlaceHolderVars that are not nulled by any outer join, or only by a LEFT JOIN that nulls their whole input (strict callers reject NULL) */
const Node *
sift_agg_placeholder_unwrap(const PlannerInfo *root, const Node *n)
{
	while (n != NULL && IsA(n, PlaceHolderVar))
	{
		const PlaceHolderVar *phv = (const PlaceHolderVar *) n;
		const Relids oj = outer_nulling((PlannerInfo *) root, phv);

		if (!bms_is_empty(oj) && !input_nulled_by((PlannerInfo *) root, phv, oj))
			break;
		n = (const Node *) phv->phexpr;
	}
	return n;
}

static bool
nonstrict_below_join(Node *n, void *cx)
{
	if (sift_agg_placeholder_below_join(n))
		return !agg_node_null_on_null((Node *) ((PlaceHolderVar *) n)->phexpr);
	return expression_tree_walker(n, nonstrict_below_join, cx);
}

Node *
sift_agg_placeholder_strip_strict(Node *n)
{
	return nonstrict_below_join(n, NULL) ? NULL : sift_agg_placeholder_strip(n);
}

static Node *
below_join_as_null(Node *n, void *cx)
{
	if (sift_agg_placeholder_below_join(n))
		return (Node *) makeNullConst(exprType(n), exprTypmod(n), exprCollation(n));
	return expression_tree_mutator(n, below_join_as_null, cx);
}

Node *
sift_agg_placeholder_above_join(Node *n)
{
	return below_join_as_null(n, NULL);
}

/* the outer join of the statement that nulls the element of the unnest of p for a row with none, whose presence the scan reads; 0: none */
static Index
elem_join(const AggPlan *p)
{
	if (p->elem_rel == NULL || p->xseed == NULL || !sift_agg_ext_stream(p->xseed, p->elem_stream)->left)
		return 0;
	foreach_node(SpecialJoinInfo, sj, p->root->join_info_list)
		if (sj->jointype == JOIN_LEFT && bms_is_member(p->elem_rel->relid, sj->min_righthand))
			return sj->ojrelid;
	return 0;
}

typedef struct Contents
{
	AggPlan	   *p;
	Index		oj;
	bool		ok;
	bool		key;			/* of a group key: a placeholder of the fact table the outer join of a preserved dimension nulls is its expression (unmatched) */
	bool		unmatched;
	bool		outer;			/* ... or NULL, to test what the key computes around it */
} Contents;

/* the condition of the join jt numbers oj in the statement; NULL when there is none */
static Node *
join_quals(Node *jt, Index oj)
{
	Node	   *q = NULL;

	if (IsA(jt, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) jt;

		if (j->rtindex == (int) oj)
			return j->quals;
		return (q = join_quals(j->larg, oj)) != NULL ? q : join_quals(j->rarg, oj);
	}
	if (IsA(jt, FromExpr))
		foreach_ptr(Node, item, ((const FromExpr *) jt)->fromlist)
			if ((q = join_quals(item, oj)) != NULL)
				return q;
	return NULL;
}

/* the attributes of relation relid that no pair of the LEFT JOIN sj has NULL where the row of relid is there: NOT NULL ones, and those its strict condition compares */
static Bitmapset *
present_atts(PlannerInfo *root, const SpecialJoinInfo *sj, const RelOptInfo *rel)
{
	const List *strict = sj->jointype == JOIN_LEFT ? find_nonnullable_vars(join_quals((Node *) root->parse->jointree, sj->ojrelid)) : NIL;
	Bitmapset  *atts = bms_copy(rel->notnullattnums);
	int			b = -1;

	if (rel->relid < (Index) list_length(strict))
		while ((b = bms_next_member(list_nth(strict, rel->relid), b)) >= 0)
			if (b + FirstLowInvalidHeapAttributeNumber > 0)
				atts = bms_add_member(atts, b + FirstLowInvalidHeapAttributeNumber);
	return atts;
}

/* a placeholder of the fact table of p alone, nulled by the outer join that preserves a dimension: the derivations of the rows of the dimension no fact row matched are NULL, as it is */
static bool
fact_nulled(const AggPlan *p, const PlaceHolderVar *phv)
{
	const Relids oj = outer_nulling(p->root, phv);

	return bms_membership(oj) == BMS_SINGLETON && bms_equal(phv->phrels, p->rel->relids) && fact_left_join(p->root, bms_singleton_member(oj), phv->phrels);
}

/* a column of the fact table that no row has NULL, as the outer join oj nulls it when it keeps a row of its other side alone; NULL when oj does not null the fact table or the scan reads none */
static Expr *
fact_present(AggPlan *p, Index oj)
{
	const RelOptInfo *rel = p->rel;
	SiftAggCol	col;
	int			att = 0;

	foreach_node(SpecialJoinInfo, sj, p->root->join_info_list)
		if (sj->ojrelid == oj && join_nulls(sj, rel->relid))
		{
			const Bitmapset *atts = present_atts(p->root, sj, rel);

			while ((att = bms_next_member(atts, att)) > 0)
			{
				Var		   *v = makeVar(rel->relid, (AttrNumber) att, InvalidOid, -1, InvalidOid, 0);

				get_atttypetypmodcoll(planner_rt_fetch(rel->relid, p->root)->relid, v->varattno, &v->vartype, &v->vartypmod, &v->varcollid);
				v->varnullingrels = bms_make_singleton(oj);
				if (sift_agg_read_of(p, (Expr *) v, true, &col))
					return (Expr *) v;
			}
		}
	return NULL;
}

/* true for a row the outer join oj kept with its nullable side: the element of the unnest is there, or the row of the fact table; NULL when the scan cannot tell */
static Node *
kept_by(Contents *c, Index oj)
{
	NullTest   *t = makeNode(NullTest);

	t->arg = oj == c->oj ? (Expr *) makeVar(c->p->elem_rel->relid, SIFT_AGG_ELEM_PRESENT, INT8OID, -1, InvalidOid, 0) : fact_present(c->p, oj);
	t->nulltesttype = IS_NOT_NULL;
	t->location = -1;
	return t->arg != NULL ? (Node *) t : NULL;
}

static Node *
contents_mutator(Node *n, Contents *c)
{
	const PlaceHolderVar *phv = (const PlaceHolderVar *) n;
	Relids		ojs;
	List	   *kept = NIL;
	Node	   *e;
	int			oj = -1;

	if (n == NULL)
		return NULL;
	if (!IsA(n, PlaceHolderVar))
		return expression_tree_mutator(n, contents_mutator, c);
	e = contents_mutator((Node *) phv->phexpr, c);
	if (bms_is_empty(ojs = outer_nulling(c->p->root, phv)))
		return e;
	if (sift_agg_placeholder_is_expr(c->p->root, (PlaceHolderVar *) phv))
		return add_nulling_relids(e, find_placeholder_info(c->p->root, (PlaceHolderVar *) phv)->ph_eval_at, ojs);
	if (kept_dims_join(c->p, phv, ojs))
		return scan_side(c->p, phv) ? below_join(phv, e) : sift_agg_case_when(below_join(phv, makeBoolConst(true, false)), e);
	while ((oj = bms_next_member(ojs, oj)) >= 0)
		kept = lappend(kept, kept_by(c, (Index) oj));
	if (!list_member_ptr(kept, NULL))
		return sift_agg_case_when((Node *) make_ands_explicit(kept), e);
	if (c->key && fact_nulled(c->p, phv))
	{
		c->unmatched = true;
		return c->outer ? (Node *) makeNullConst(exprType(e), exprTypmod(e), exprCollation(e)) : e;
	}
	c->ok = false;
	return e;
}

bool
sift_agg_placeholder_values(AggPlan *p, Node *n, Node **out)
{
	Contents	c = {p, elem_join(p), true};

	*out = contents_mutator(n, &c);
	return c.ok;
}

bool
sift_agg_placeholder_key(AggPlan *p, Node *n, Node **out, bool *unmatched)
{
	Contents	c = {p, elem_join(p), true, true},
				o = {p, elem_join(p), true, true, false, true};

	*out = contents_mutator(n, &c);
	*unmatched = c.unmatched;
	return c.ok && (!c.unmatched || !agg_node_nonstrict(sift_agg_placeholder_above_join(contents_mutator(n, &o))));
}
