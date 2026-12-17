/*
 * agg/join/plan.c - the planner of the joins of a fact table that need a lookup of the node: a relation with a key more than once, an outer, semi or anti join, a RIGHT or FULL join, a
 * key that is the element of an unnest or a column of an earlier relation, a condition the keys do not say (agg/join/plan.h).
 *
 * The statement's relations are split into the fact table (the one of the index), the element of its unnest (a lateral function scan of one of its columns), and the dimensions: each relation
 * that an inner or left join adds, each side a RIGHT or FULL join preserves, and each set of relations under a semi or anti join (read as the join PostgreSQL planned of them). Every equality
 * that joins a dimension to the relations before it is a key; any other condition of the join runs on the pairs of a batch with PostgreSQL's evaluator, unless it belongs to an outer, semi or anti
 * join (its ON clause is part of the match, which no filter of the result says).
 */
#include "postgres.h"

#include "access/transam.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_inherits.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "parser/parsetree.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/plan/ast.h"
#include "agg/plan/int.h"
#include "agg/plan/join.h"
#include "agg/plan/part.h"
#include "agg/plan/qual.h"
#include "agg/plan/rows.h"
#include "agg/plan/unnest.h"
#include "agg/scope/route.h"
#include "agg/cost/card.h"
#include "agg/dim_keys.h"
#include "agg/ext.h"
#include "agg/exists_plan.h"
#include "agg/join/pairs.h"
#include "agg/join/period.h"
#include "agg/join/plan.h"
#include "agg/join/push.h"
#include "agg/join/series_plan.h"
#include "agg/source_rel.h"
#include "agg/join/shape.h"
#include "agg/lateral_plan.h"
#include "agg/safety.h"
#include "agg/expr/pg.h"
#include "agg/unnest/exists.h"
#include "agg/unnest/jsonb.h"
#include "agg/unique_key.h"

/* the part a relation has in the join: the fact table, the element, the index of its dimension, or none */
static int
role_of_rel(const SiftAggJoinShape *sh, Index relid)
{
	if (relid == sh->fact->relid)
		return ROLE_FACT;
	if (sh->elem != NULL && relid == sh->elem->relid)
		return ROLE_ELEM;
	foreach_ptr(SiftAggExistsTestDim, td, sh->test_dims)
		if (td->elem_rel != NULL && relid == td->elem_rel->relid)
			return ROLE_ELEM;
	for (int i = 0; i < sh->nd; i++)
		if (bms_is_member(relid, sh->dim[i].rels))
			return i;
	return ROLE_NONE;
}

int
sift_agg_join_role(const SiftAggJoinShape *sh, const Var *v)
{
	return role_of_rel(sh, v->varno);
}

/* the part of the latest relation the columns of e are of; ROLE_NONE when it reads a column the join does not know, or none */
int
sift_agg_join_expr_role(const SiftAggJoinShape *sh, const Node *e)
{
	List	   *vars;
	int			role = ROLE_FACT;

	if (contain_agg_clause((Node *) e) || contain_window_function((Node *) e))
		return ROLE_NONE;
	vars = pull_var_clause((Node *) e, PVC_RECURSE_PLACEHOLDERS);
	if (vars == NIL)
		return ROLE_NONE;
	foreach_node(Var, v, vars)
	{
		const int	r = v->varlevelsup == 0 ? sift_agg_join_role(sh, v) : ROLE_NONE;

		if (r == ROLE_NONE)
			return ROLE_NONE;
		role = Max(role, r);
	}
	return role;
}

/* the same probe: a column by its attribute, an expression by its tree */
static bool
same_probe(const Node *a, const Node *b)
{
	if (IsA(a, Var) && IsA(b, Var))
		return ((const Var *) a)->varno == ((const Var *) b)->varno && ((const Var *) a)->varattno == ((const Var *) b)->varattno;
	return equal(a, b);
}

bool
sift_agg_join_add_key_expr_mode(SiftAggJoinDim *d, const Node *probe, const Var *key, const Node *kexpr, Oid opno, Oid inputcollid, bool null_safe)
{
	for (int k = 0; k < d->nkeys; k++)
		if (d->null_safe[k] == null_safe && same_probe(d->probe[k], probe) && equal(d->kexpr[k], kexpr) &&
			(kexpr != NULL || (d->key[k]->varno == key->varno && d->key[k]->varattno == key->varattno)))
			return true;
	if (d->nkeys == SIFT_STAR_MAX_KEYS || opno >= FirstNormalObjectId || !sift_agg_key_types_agree(exprType(probe), key->vartype, inputcollid))
		return false;
	d->probe[d->nkeys] = probe;
	d->kexpr[d->nkeys] = kexpr;
	d->kcoll[d->nkeys] = inputcollid;
	d->kopno[d->nkeys] = opno;
	d->null_safe[d->nkeys] = null_safe;
	d->key[d->nkeys++] = key;
	return true;
}

/* the dimension e is a key of, and the key: a column of it, or an expression of its columns that the plan of the dimension computes (key is then a Var of the type of the expression, and kexpr the expression) */
static int
dim_key_of(const SiftAggJoinShape *sh, Node *e, const Var **key, const Node **kexpr)
{
	const int	d = sift_agg_join_expr_role(sh, e);

	*key = sift_agg_plain_var(e);
	*kexpr = NULL;
	if (*key != NULL)
		return sift_agg_join_role(sh, *key);
	if (d < 0 || !sift_agg_pgexpr_plan_ok(NULL, (const Expr *) e))
		return ROLE_NONE;
	foreach_node(Var, v, pull_var_clause(e, PVC_RECURSE_PLACEHOLDERS))
		if (sift_agg_join_role(sh, v) != d)
			return ROLE_NONE;
	*key = makeVar(bms_next_member(sh->dim[d].rels, -1), InvalidAttrNumber, exprType(e), exprTypmod(e), exprCollation(e), 0);
	*kexpr = e;
	return d;
}

/* the plan of each dimension is one the node reads (a lateral one is cut to a row and must fit already; the others fit once chained dimensions are joined, dims_fit) */
static bool
dim_rels_ok(PlannerInfo *root, SiftAggJoinShape *sh)
{
	for (int i = 0; i < sh->nd; i++)
	{
		SiftAggJoinDim *d = &sh->dim[i];
		RelOptInfo *rel;

		if (bms_membership(d->rels) == BMS_SINGLETON)
			rel = root->simple_rel_array[bms_singleton_member(d->rels)];
		else
			rel = find_join_rel(root, d->rels);
		if (rel != NULL && rel->lateral_relids != NULL)
		{
			if (rel->reloptkind != RELOPT_BASEREL || !sift_agg_lateral_join_dim(root, root, NULL, rel, rel->relid, sh, i) || !sift_agg_dim_rel_ok(root, d->rel, sh->nd))
				return false;
		}
		else if (rel == NULL || !sift_agg_dim_rel_readable(root, rel))
			return false;
		else
			d->rel = rel;
		const RangeTblEntry *rte = d->rel->rtekind == RTE_RELATION && d->rel->relid != 0 ?
			planner_rt_fetch(d->rel->relid, root) : NULL;
		d->key_relid = rte != NULL && !(rte->inh && rte->relkind == RELKIND_RELATION && has_subclass(rte->relid)) ?
			d->rel->relid : 0;
	}
	return true;
}

static bool
dims_fit(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	for (const SiftAggJoinDim *d = sh->dim; d < sh->dim + sh->nd; d++)
		if (!d->lateral && !sift_agg_dim_rel_passes(root, d->rel, sh->nd, d->mode, d->on != NIL))
			return false;
	return true;
}

/* the relations are all under one dimension: its plan applies what joins them */
static bool
within_one_dim(const SiftAggJoinShape *sh, Relids rels)
{
	for (int i = 0; i < sh->nd; i++)
		if (bms_is_subset(rels, sh->dim[i].rels))
			return true;
	return false;
}

/* a class with an expression of the columns of a dimension (lower(d.t) = f.g) is not a key: its equalities run on the pairs, which is what an inner join of the relations says */
static bool
computed_class_ok(const SiftAggJoinShape *sh, Relids rels)
{
	int			r = -1;

	while ((r = bms_next_member(rels, r)) >= 0)
	{
		const int	role = role_of_rel(sh, r);

		if (role == ROLE_NONE || (role >= 0 && sh->dim[role].mode != SAGG_J_INNER_EQUI))
			return false;
	}
	return true;
}

/* the one part every column of e is of; ROLE_NONE when they are of several */
static int
single_role(const SiftAggJoinShape *sh, Node *e)
{
	int			role = ROLE_NONE;

	foreach_node(Var, v, pull_var_clause(e, PVC_RECURSE_PLACEHOLDERS))
	{
		const int	r = v->varlevelsup == 0 ? sift_agg_join_role(sh, v) : ROLE_NONE;

		if (r == ROLE_NONE || (role != ROLE_NONE && r != role))
			return ROLE_NONE;
		role = r;
	}
	return role;
}

/* the member equivalence_keys took as the probe of the class (its plain column, or the expression itself) */
static bool
is_probe(const EquivalenceMember *em, const Node *probe)
{
	const Var  *v = sift_agg_plain_var((Node *) em->em_expr);

	return equal(v != NULL ? (const Node *) v : (const Node *) em->em_expr, probe);
}

/* every member of the class is the probe, a key of its dimension, or of a part the probe or a key reads already (the planner applies the equality of the members of one relation in its scan):
 * a member of several parts that is no key (coalesce(f.a, d.b)) would drop the equality */
static bool
class_keyed(PlannerInfo *root, Relids base, const SiftAggJoinShape *sh, const EquivalenceClass *ec, const Node *probe, int probe_role)
{
	Bitmapset  *keyed = bms_make_singleton(probe_role - ROLE_NONE),
			   *rest = NULL;

	foreach_node(EquivalenceMember, em, ec->ec_members)
	{
		const Var  *key;
		const Node *kexpr;
		int			d;

		if (em->em_is_child || !bms_overlap(pull_varnos(root, (Node *) em->em_expr), base) || is_probe(em, probe))
			continue;
		d = dim_key_of(sh, (Node *) em->em_expr, &key, &kexpr);
		if (d >= 0 && d != probe_role)
			keyed = bms_add_member(keyed, d - ROLE_NONE);
		else if ((d = single_role(sh, (Node *) em->em_expr)) == ROLE_NONE)
			return false;
		else
			rest = bms_add_member(rest, d - ROLE_NONE);
	}
	return bms_is_subset(rest, keyed);
}

/* the equality of the class between the probe and a key of a dimension (the column key, or the expression kexpr of its columns) */
static Oid
class_equality(const EquivalenceClass *ec, const Node *probe, const Var *key, const Node *kexpr)
{
	const Oid	ktype = kexpr != NULL ? exprType(kexpr) : key->vartype;

	foreach_oid(opf, ec->ec_opfamilies)
		if (opf < FirstNormalObjectId)
		{
			const Oid	eq = get_opfamily_member(opf, exprType(probe), ktype, BTEqualStrategyNumber);

			if (OidIsValid(eq) && eq < FirstNormalObjectId)
				return eq;
		}
	return InvalidOid;
}

/* every member of the class that is a key of a dimension has a type the hash of the probe takes */
static bool
class_key_types_ok(const SiftAggJoinShape *sh, const EquivalenceClass *ec, const Node *probe, int probe_role)
{
	foreach_node(EquivalenceMember, em, ec->ec_members)
	{
		const Var  *key;
		const Node *kexpr;
		const int	d = em->em_is_child ? ROLE_NONE : dim_key_of(sh, (Node *) em->em_expr, &key, &kexpr);

		if (d >= 0 && d != probe_role && !sift_agg_key_types_agree(exprType(probe), key->vartype, ec->ec_collation))
			return false;
	}
	return true;
}

/* a class of equal columns and expressions that the planner made of the inner and semi joins (a class of one member, the sort key of a side of a merge join, states no equality): the members that are dimensions are joined to the member before them, the column or expression of the fact table, of the element or of the first dimension */
static bool
equivalence_keys(PlannerInfo *root, Relids base, SiftAggJoinShape *sh)
{
	foreach_node(EquivalenceClass, ec, root->eq_classes)
	{
		const Node *probe = NULL;
		int			probe_role = ROLE_NONE;
		Relids		rels = NULL;
		int			ncolumns = 0,
					nmembers = 0;

		if (ec->ec_has_const || ec->ec_has_volatile || ec->ec_broken || !sift_agg_ec_equates(ec))
			continue;
		foreach_node(EquivalenceMember, em, ec->ec_members)
		{
			const Var  *v = sift_agg_plain_var((Node *) em->em_expr);
			Relids		vr = bms_intersect(pull_varnos(root, (Node *) em->em_expr), base);
			const int	role = bms_is_empty(vr) ? ROLE_NONE : sift_agg_join_expr_role(sh, (Node *) em->em_expr);

			if (em->em_is_child)
				continue;
			nmembers++;
			rels = bms_add_members(rels, vr);
			if (role == ROLE_NONE)
				continue;
			ncolumns += role < 0;
			if (probe == NULL || role < probe_role)
			{
				probe = v != NULL ? (const Node *) v : (const Node *) em->em_expr;
				probe_role = role;
			}
		}
		if (nmembers < 2 || bms_membership(rels) != BMS_MULTIPLE || within_one_dim(sh, rels))
			continue;
		if (probe == NULL || ncolumns > 1 || (!IsA(probe, Var) && (probe_role >= 0 || !sift_agg_pgexpr_plan_ok(NULL, (const Expr *) probe))) ||
			!sift_agg_std_ec_ops(ec) || !class_keyed(root, base, sh, ec, probe, probe_role) || !class_key_types_ok(sh, ec, probe, probe_role))
		{
			if (!computed_class_ok(sh, rels))
				return false;
			sh->resid = list_concat_unique_ptr(sh->resid, ec->ec_sources);
			continue;
		}
		foreach_node(EquivalenceMember, em, ec->ec_members)
		{
			const Var  *key;
			const Node *kexpr;
			const int	d = em->em_is_child ? ROLE_NONE : dim_key_of(sh, (Node *) em->em_expr, &key, &kexpr);

			if (d < 0 || d == probe_role)
				continue;
			if ((sh->dim[d].mode != SAGG_J_INNER_EQUI && sh->dim[d].mode != SAGG_J_SEMI_EQUI) ||
				!sift_agg_join_add_key_expr_mode(&sh->dim[d], probe, key, kexpr, class_equality(ec, probe, key, kexpr), ec->ec_collation, false))
				return false;
		}
	}
	return true;
}

static int dim_of_rels(const SiftAggJoinShape *sh, Relids rels);
static int on_dim(const SiftAggJoinShape *sh, const RestrictInfo *ri);

/* the equality of a column of a dimension (other) and a column or an expression of the relations before it (arg), as a key of the dimension */
static bool
place_key(SiftAggJoinShape *sh, const RestrictInfo *ri, Node *arg, Node *other, Oid opno, Oid inputcollid, bool null_safe)
{
	const Var  *key;
	const Node *kexpr;
	Node	   *stripped = sift_agg_placeholder_strip(arg);
	const Var  *column = sift_agg_plain_var(stripped);
	const Node *probe = column != NULL ? (const Node *) column : stripped;
	const int	d = dim_key_of(sh, sift_agg_placeholder_strip(other), &key, &kexpr);

	if (d < 0 || sift_star_period(sh->dim[d].mode) || sift_agg_join_expr_role(sh, probe) == ROLE_NONE || sift_agg_join_expr_role(sh, probe) >= d)
		return false;
	if (!ri->is_pushed_down && on_dim(sh, ri) != d)
		return false;
	if (ri->is_pushed_down && sh->dim[d].mode == SAGG_J_SEMI_EQUI && dim_of_rels(sh, ri->required_relids) != d)
		return false;
	return (column != NULL || sift_agg_pgexpr_plan_ok(NULL, (const Expr *) probe)) && sift_agg_join_clause_level_ok(ri, sh->dim[d].mode) &&
		sift_agg_join_add_key_expr_mode(&sh->dim[d], probe, key, kexpr, opno, inputcollid, null_safe);
}

static bool
place_key_either(SiftAggJoinShape *sh, const RestrictInfo *ri, Node *a, Node *b, Oid opno, Oid inputcollid, bool null_safe)
{
	return place_key(sh, ri, a, b, opno, inputcollid, null_safe) || place_key(sh, ri, b, a, opno, inputcollid, null_safe);
}

/* jsonb_build_array(a1, .. an): its arguments, or NIL when it is not one (or takes a VARIADIC array) */
static List *
jsonb_array_args(const Node *e)
{
	const FuncExpr *f = (const FuncExpr *) e;

	return IsA(e, FuncExpr) && f->funcid == F_JSONB_BUILD_ARRAY_ANY && !f->funcvariadic ? f->args : NIL;
}

/* the text of the jsonb array e, compared by its bytes */
static Node *
jsonb_text(Node *e)
{
	CoerceViaIO *c = makeNode(CoerceViaIO);

	c->arg = (Expr *) e;
	c->resulttype = TEXTOID;
	c->resultcollid = C_COLLATION_OID;
	c->coerceformat = COERCE_IMPLICIT_CAST;
	c->location = -1;
	return (Node *) c;
}

/*
 * jsonb_build_array(a1, .. an) = jsonb_build_array(b1, .. bn), each ai and bi of key types that agree: the two arrays are equal exactly when their texts are (an integer is the same number,
 * a date, timestamp, bool or string the same text, a NULL element the same null), so the texts are a key of the dimension, probed by hash where the equality of the arrays tests every pair
 */
static bool
place_jsonb_array_key(SiftAggJoinShape *sh, const RestrictInfo *ri)
{
	const OpExpr *op = (const OpExpr *) ri->clause;
	List	   *a,
			   *b;

	if (!IsA(op, OpExpr) || get_opcode(op->opno) != F_JSONB_EQ || (a = jsonb_array_args(linitial(op->args))) == NIL || (b = jsonb_array_args(lsecond(op->args))) == NIL ||
		list_length(a) != list_length(b))
		return false;
	for (int i = 0; i < list_length(a); i++)
	{
		const Oid	at = exprType(list_nth(a, i)),
					bt = exprType(list_nth(b, i));

		if (at == FLOAT4OID || at == FLOAT8OID || at == NUMERICOID ||
			bt == FLOAT4OID || bt == FLOAT8OID || bt == NUMERICOID ||
			sift_agg_date_ts_pair(at, bt) || !sift_agg_key_types_agree(at, bt, C_COLLATION_OID))
			return false;
	}
	return place_key_either(sh, ri, jsonb_text(linitial(op->args)), jsonb_text(lsecond(op->args)), TextEqualOperator, C_COLLATION_OID, false);
}

/* a semi or anti join matches a row once, by its first dimension row: a condition on the pairs would decide on that one only */
static bool
matches_once(const SiftAggJoinShape *sh, Relids rels)
{
	for (int i = 0; i < sh->nd; i++)
		if (sift_star_filters(sh->dim[i].mode) && bms_overlap(sh->dim[i].rels, rels))
			return true;
	return false;
}

/* the last dimension in sh whose relations overlap rels; -1 when none */
static int
dim_of_rels(const SiftAggJoinShape *sh, Relids rels)
{
	int			last = -1;

	for (int i = 0; i < sh->nd; i++)
		if (bms_overlap(sh->dim[i].rels, rels))
			last = i;
	return last;
}

/* the dimension an ON clause belongs to: the RHS dim when outer_relids names the LHS, else the last dim its relids name; -1 when not an outer, semi or anti join */
static int
on_dim(const SiftAggJoinShape *sh, const RestrictInfo *ri)
{
	const int	req = dim_of_rels(sh, ri->required_relids);
	int			last = ri->outer_relids != NULL ? dim_of_rels(sh, bms_difference(ri->required_relids, ri->outer_relids)) : -1;

	if (last < 0 || (req >= 0 && sift_star_preserves_dim(sh->dim[req].mode) && bms_overlap(sh->dim[req].rels, ri->outer_relids)))
		last = req;
	if (last < 0 || last < dim_of_rels(sh, ri->clause_relids) ||
		(!sift_star_preserves_dim(sh->dim[last].mode) && bms_overlap(sh->dim[last].rels, ri->outer_relids)) ||
		(!sift_star_keeps_fact(sh->dim[last].mode) && !sift_star_preserves_dim(sh->dim[last].mode) &&
		 !sift_star_filters(sh->dim[last].mode)))
		return -1;
	return last;
}

/* non-key ON clause of outer/semi/anti join; Const(true) is a no-op */
static bool
place_on(SiftAggJoinShape *sh, RestrictInfo *ri)
{
	const int	d = on_dim(sh, ri);
	const Const *c = (const Const *) ri->clause;

	if (d < 0)
		return false;
	if (!IsA(c, Const) || c->constisnull || c->consttype != BOOLOID || !DatumGetBool(c->constvalue))
		sh->dim[d].on = lappend(sh->dim[d].on, ri);
	return true;
}

/* the RIGHT or FULL join a condition of the relations under its nullable side belongs to (it reads them, and its relations do not name the outer join): it drops their rows before the join; -1 for none, -2 if a later dim is needed */
static int
preserved_over(const SiftAggJoinShape *sh, const RestrictInfo *ri)
{
	const int	need = dim_of_rels(sh, ri->clause_relids);

	for (int i = 0; i < sh->nd; i++)
		if (sift_star_preserves_dim(sh->dim[i].mode) && !bms_is_empty(ri->clause_relids) &&
			bms_is_subset(ri->clause_relids, sh->dim[i].under) &&
			!bms_is_member(sh->dim[i].ojrelid, ri->clause_relids) &&
			!bms_is_member(sh->dim[i].ojrelid, ri->required_relids))
			return need > i ? -2 : i;
	return -1;
}

/* A filter below a RIGHT join can become an ON condition only if discarding unmatched input rows before evaluating it cannot hide an error. */
static bool
place_other(PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri)
{
	bool		null_safe = false;
	const OpExpr *op = sift_agg_join_key_op(ri, &null_safe);
	int			d;

	if (op != NULL &&
		((!null_safe && place_jsonb_array_key(sh, ri)) ||
		 place_key_either(sh, ri, linitial(op->args), lsecond(op->args), op->opno, op->inputcollid, null_safe)))
		return true;
	if (!ri->is_pushed_down)
		return place_on(sh, ri);
	if (matches_once(sh, ri->required_relids))
		return (d = on_dim(sh, ri)) >= 0 && sh->dim[d].mode == SAGG_J_SEMI_EQUI &&
			(sh->dim[d].on = lappend(sh->dim[d].on, ri), true);
	d = preserved_over(sh, ri);
	if (d == -1)
		sh->resid = lappend(sh->resid, ri);
	else if (d >= 0 && sh->dim[d].mode == SAGG_J_RIGHT_EQUI && !agg_planned_qual_may_raise(root, (Node *) ri->clause))
		sh->dim[d].on = lappend(sh->dim[d].on, ri);
	else
		return false;
	return true;
}

/*
 * where a condition of the join goes: a key of the dimension it joins to the relations before it, the periods of one, a condition of the plan of one dimension, or a condition on the pairs. false: the join has no place
 * for it. A clone (is_clone) is the form of the clause for an order of commuting outer joins other than the statement's, the order the pipe joins in: the clause it is a clone of is placed.
 * A condition under a RIGHT join decides which rows a row of the preserved dimension meets, as its ON clause does; the rows a FULL join keeps of the other side would pass no such filter
 */
static bool
place_clause(PlannerInfo *root, SiftAggJoinShape *sh, RestrictInfo *ri)
{
	return ri->is_clone || within_one_dim(sh, ri->required_relids) || sift_agg_join_place_period(sh, ri) || sift_agg_join_place_bound(root, sh, ri) || place_other(root, sh, ri);
}

typedef struct JoinClauseCtx
{
	PlannerInfo *root;
	SiftAggJoinShape *sh;
	List	   *seen;
	List	   *exists;
} JoinClauseCtx;

static bool
place_join_clause(RestrictInfo *ri, void *arg)
{
	JoinClauseCtx *ctx = arg;

	ctx->seen = lappend(ctx->seen, ri);
	if (sift_agg_exists_join_clause(ctx->root, ctx->sh, ri) ||
		(ctx->sh->elem != NULL && sift_agg_exists_test_subplan(ctx->root, ctx->sh, ri) != NULL))
		return (ctx->exists = lappend(ctx->exists, ri), true);
	return place_clause(ctx->root, ctx->sh, ri);
}

/* the conditions of the join in the shape. An EXISTS of the fact row alone is the semi unnest of the join when each main dimension matches a row once (the unnest counts the row once);
 * else it stays a qual of the table, which the tests of the scan decide (sift_agg_join_seed_dims) */
static bool
join_clauses(PlannerInfo *root, Relids base, SiftAggJoinShape *sh)
{
	JoinClauseCtx ctx = {root, sh, NIL, NIL};

	if (!sift_agg_join_for_clauses(root, base, place_join_clause, &ctx) ||
		!sift_agg_join_make_periods(root, sh, place_other, ctx.seen))
		return false;
	foreach_node(RestrictInfo, ri, ctx.exists)
		if (!(sift_agg_exists_join(root, sh, ri) ||
			  (sh->elem != NULL && !sh->semi && sift_agg_exists_test_dim(root, sh, ri)) ||
			  (sift_agg_exists_subplan(ri->clause) != NULL && sift_agg_exists_split(root, sh, ri))))
			return false;
	foreach_node(RestrictInfo, ri, sh->fact->baserestrictinfo)
	{
		SiftAggJoinShape trial = *sh;

		if (sh->elem == NULL && sift_agg_exists_join(root, &trial, ri) && sift_agg_exists_main_unique(root, &trial))
		{
			*sh = trial;
			sh->sub_qual = ri;
		}
		else if (sh->elem != NULL && !sh->semi && sift_agg_exists_test_dim(root, &trial, ri))
			*sh = trial;
	}
	if (sh->sub_qual != NULL)
	{
		QualCost	sub_cost;

		cost_qual_eval_node(&sub_cost, (Node *) sh->sub_qual->clause, root);
		foreach_node(RestrictInfo, ri, sh->fact->baserestrictinfo)
			if (ri != sh->sub_qual && !ri->pseudoconstant && agg_node_may_raise((Node *) ri->clause))
			{
				QualCost	c;

				cost_qual_eval_node(&c, (Node *) ri->clause, root);
				if (c.startup + c.per_tuple >= sub_cost.startup + sub_cost.per_tuple)
					return false;
			}
	}
	if (sh->test_dims != NIL)
	{
		foreach_node(RestrictInfo, ri, sh->fact->baserestrictinfo)
			if (!ri->pseudoconstant && sift_agg_exists_test_dim_of(sh->test_dims, ri) == NULL &&
				sift_agg_exists_subplan(ri->clause) == NULL && agg_planned_qual_may_raise(root, (Node *) ri->clause))
				return false;
	}
	return true;
}

/* a key the push reads as integers */
static bool
int_key(Oid typid)
{
	const SiftAggClass cls = sift_agg_class(typid);

	return (cls == SAGG_C_I32 || cls == SAGG_C_I64) && typid != NUMERICOID;
}

/* the join needs the lookup of this node: the planner of the star join (of tables, not of their joins) or of the unnest alone takes every other, and the push of the keys into the scan (join/push.h) the aggregates of a semi join of a small table */
static bool
needs_lookup(PlannerInfo *root, const SiftAggJoinShape *sh, bool rows)
{
	if (sh->elem != NULL || sh->resid != NIL || sh->splits != NIL || sh->test_dims != NIL)
		return true;
	for (int i = 0; i < sh->nd; i++)
	{
		const SiftAggJoinDim *d = &sh->dim[i];

		if (d->lateral || d->nkeys == 0 || d->on != NIL || d->rel->reloptkind != RELOPT_BASEREL || (d->mode == SAGG_J_INNER_EQUI && bms_membership(d->rels) != BMS_SINGLETON) ||
			!sift_agg_dim_rel_ok(root, d->rel, sh->nd))
			return true;
		if (d->mode == SAGG_J_SEMI_EQUI && (rows || sh->nd > 1 || d->nkeys > 1 || !root->parse->hasAggs || bms_membership(d->rels) != BMS_SINGLETON || !sift_agg_push_small_side(root, d->rel)))
			return true;
		if (d->mode != SAGG_J_INNER_EQUI && d->mode != SAGG_J_LEFT_EQUI && d->mode != SAGG_J_SEMI_EQUI)
			return true;
		for (int k = 0; k < d->nkeys; k++)
			if (d->null_safe[k] || d->kexpr[k] != NULL || !IsA(d->probe[k], Var) || sift_agg_join_role(sh, (const Var *) d->probe[k]) != ROLE_FACT ||
				!int_key(exprType(d->probe[k])) || (d->mode == SAGG_J_SEMI_EQUI && sift_agg_date_ts_pair(exprType(d->probe[k]), d->key[k]->vartype)))
				return true;
	}
	return false;
}

/* the preserved dimension i is the last main dim, and no other is preserved: the rows of it that nothing matched come out with a NULL side for the relations before it, and no later main join may drop them */
static bool
last_preserved(const SiftAggJoinShape *sh, int i)
{
	const int	nmain = sift_agg_join_nmain(sh);

	for (int j = 0; j < nmain; j++)
		if (j != i && sift_star_preserves_dim(sh->dim[j].mode)) return false;
	return i == nmain - 1;
}

/* a condition on the pairs reads the dimension: of an EXISTS, the pairs run it before they probe a RIGHT or FULL dimension (agg/pipe.h) */
static bool
resid_reads(PlannerInfo *root, const SiftAggJoinShape *sh, const SiftAggJoinDim *d)
{
	foreach_node(RestrictInfo, ri, sh->resid)
	{
		const Relids rels = pull_varnos(root, (Node *) ri->clause);

		if (bms_overlap(rels, d->rels) || bms_is_member(d->ojrelid, rels))
			return true;
	}
	return false;
}

/* of an EXISTS, each condition on the pairs is one of its sub-select (it reads the element or a relation of the sub-select): the error of the function of a row is raised before them, as
 * PostgreSQL runs the EXISTS after the other conditions of the join (agg/pipe.h, late_row) */
static bool
semi_resid_ok(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	foreach_node(RestrictInfo, ri, sh->resid)
	{
		const Relids rels = pull_varnos(root, (Node *) ri->clause);
		bool		sub = bms_is_member(sh->elem->relid, rels);

		for (int d = sh->nmain; d < sh->nd; d++)
			sub |= bms_overlap(rels, sh->dim[d].rels);
		if (!sub)
			return false;
	}
	return true;
}

/*
 * a RIGHT or FULL join keeps the rows of its dimension that no pair matched (a row, or a row and an element of its unnest), and nothing else of the statement may change what matches: not
 * an EXISTS above it (a condition of the join, not one of the fact table's own, sub_qual), which drops those rows, nor the join of another dimension beside a lateral unnest, which
 * PostgreSQL may run before the function, whose error the pairs raise before any join (sift_un_fn_late)
 */
static bool
preserved_ok(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	const int	nmain = sift_agg_join_nmain(sh);

	for (int i = 0; i < sh->nd; i++)
		if (sift_star_preserves_dim(sh->dim[i].mode))
			return i < nmain && (nmain == 1 || (sh->dim[i].closing && last_preserved(sh, i))) &&
				!(sh->semi && (sh->sub_qual == NULL || resid_reads(root, sh, &sh->dim[i])));
	return true;
}

/* a dimension no key joins, or a period with a condition on its pairs, or a semi/anti join with no key, is refused */
static bool
pairs_ok(const SiftAggJoinShape *sh)
{
	for (int i = 0; i < sh->nd; i++)
	{
		const SiftAggJoinDim *d = &sh->dim[i];

		Assert(!sift_star_period(d->mode) || d->nkeys == 1);
		if ((d->nkeys == 0 && (sift_star_filters(d->mode) || sift_star_period(d->mode))) || (d->on != NIL && sift_star_period(d->mode))) return false;
	}
	return true;
}

/* A unique index proves the keys identify at most one row, including after the relation is filtered by a semijoin. */
bool
sift_agg_join_unique_on_keys(PlannerInfo *root, const SiftAggJoinDim *d)
{
	SiftAggKey	keys[SIFT_STAR_MAX_KEYS];

	for (int k = 0; k < d->nkeys; k++)
	{
		const Node *key = d->kexpr[k] != NULL ? d->kexpr[k] : (const Node *) d->key[k];

		keys[k] = bms_is_subset(pull_varnos(root, (Node *) key), bms_make_singleton(d->key_relid)) ? (SiftAggKey) {.expr = key,.opno = d->kopno[k],.collid = d->kcoll[k],.null_safe = d->null_safe[k]} : (SiftAggKey) {0};
	}
	return sift_agg_rel_unique_on(find_base_rel(root, d->key_relid), d->nkeys, keys);
}

/* a dimension of the best K rows keeps or drops a fact row and never repeats it */
static bool
rows_dim_ok(PlannerInfo *root, const SiftAggJoinDim *d)
{
	return sift_star_filters(d->mode) ||
		((d->mode == SAGG_J_INNER_EQUI || d->mode == SAGG_J_LEFT_EQUI) && d->key_relid != 0 && d->on == NIL && sift_agg_join_unique_on_keys(root, d));
}

/* the best K rows of the join are fact rows its dimensions keep, each at most once, with no condition on the pairs */
static bool
rows_shape_ok(PlannerInfo *root, const SiftAggJoinShape *sh)
{
	for (int i = 0; i < sh->nd; i++)
		if (!rows_dim_ok(root, &sh->dim[i]))
			return false;
	return sh->resid == NIL;
}

static bool
outer_covered_ok(const SiftAggJoinShape *sh)
{
	if (sh->outer_covered && (sh->splits != NIL || sh->test_dims != NIL)) return false;
	foreach_ptr(SiftAggExistsTestDim, td, sh->test_dims)
		if (td->outer_covered && sh->splits != NIL) return false;
	return true;
}

static bool
shape_ok(PlannerInfo *root, Relids base, const RelOptInfo *output_rel, const GroupPathExtraData *extra, SiftAggJoinShape *sh, bool rows)
{
	if (!dim_rels_ok(root, sh) || !equivalence_keys(root, base, sh) || (sh->series != NULL && !sift_agg_series_quals(sh)))
		return false;
	sift_agg_join_chain_dims(root, sh, rows);
	if (!join_clauses(root, base, sh))
		return false;
	if (!rows)
		sift_agg_exists_collect_filter_dims(root, output_rel, extra, sh);
	if (!dims_fit(root, sh) || !sift_agg_exists_main_unique(root, sh))
		return false;
	sift_agg_join_elem_keys_late(root, sh);
	return pairs_ok(sh) && needs_lookup(root, sh, rows) && preserved_ok(root, sh) && (!sh->semi || ((sh->nmain == 1 || sh->sub_qual != NULL) && semi_resid_ok(root, sh))) && sift_agg_join_elem_nest_ok(sh) &&
		(sh->splits == NIL || sh->resid == NIL) && outer_covered_ok(sh);
}

/* the dimension of each relation, else the join of the others as one (sift_agg_join_one_dim) */
static bool
shape_of(PlannerInfo *root, RelOptInfo *input_rel, const RelOptInfo *output_rel, const GroupPathExtraData *extra, Relids base, SiftAggJoinShape *sh, bool rows)
{
	if ((bms_num_members(base) == 1 || sift_agg_join_make_dims(root, base, sh)) && shape_ok(root, base, output_rel, extra, sh, rows))
		return true;
	if (bms_num_members(base) == 1)
		return false;
	*sh = (SiftAggJoinShape) {.fact = sh->fact,.elem = sh->elem,.rte = sh->rte,.series = sh->series};
	return sift_agg_join_one_dim(root, input_rel->relids, sh) && shape_ok(root, base, output_rel, extra, sh, rows);
}

/* the plan of a dimension with the keys it computes as columns after its own */
static Path *
computed_keys_path(PlannerInfo *root, SiftAggJoinDim *jd)
{
	PathTarget *target = copy_pathtarget(jd->path->pathtarget);

	for (int k = 0; k < jd->nkeys; k++)
		if (jd->kexpr[k] != NULL)
		{
			jd->kpos[k] = list_length(target->exprs) + 1;
			add_column_to_pathtarget(target, (Expr *) jd->kexpr[k], 0);
		}
	set_pathtarget_cost_width(root, target);
	return (Path *) create_projection_path(root, jd->rel, jd->path, target);
}

/* the plan each dimension is read with: its cheapest, or the one that probes it by the constant keys of the fact table's filter */
static void
plan_dims(PlannerInfo *root, SiftAggJoinShape *sh)
{
	for (int d = 0; d < sh->nd; d++)
	{
		SiftAggJoinDim *jd = &sh->dim[d];
		AttrNumber	probe_attno[SIFT_STAR_MAX_KEYS];

		for (int k = 0; k < jd->nkeys; k++)
		{
			const Var  *v = sift_agg_plain_var(jd->probe[k]);

			probe_attno[k] = v != NULL && v->varno == sh->fact->relid && jd->kexpr[k] == NULL ? v->varattno : 0;
		}
		if (bms_membership(jd->rels) == BMS_SINGLETON && !jd->lateral)
			jd->path = sift_agg_dim_path(root, sh->fact, jd->rel, jd->mode, jd->nkeys, probe_attno, jd->key);
		else if (jd->path == NULL)
			jd->path = jd->rel->cheapest_total_path;
		for (int k = 0; k < jd->nkeys; k++)
			if (jd->kexpr[k] != NULL)
			{
				jd->path = computed_keys_path(root, jd);
				break;
			}
	}
	sift_agg_dim_keys_join(root, sh);
}

/* the statement, the shape of its join and what the planner of the node needs to make a path of a plan that compiled: the groups of an aggregate, or the best topk rows of the join */
typedef struct JoinStmt
{
	RelOptInfo *input_rel;
	GroupPathExtraData *extra;
	List	   *group_exprs;
	const SiftAggJoinShape *sh;
	uint32		topk;
	double	   *charge;			/* what each fact relation's probes are charged for the lookups PostgreSQL guesses (sift_agg_lookup_paths), by relid; NULL: nothing */
	double		lift_rows;		/* AggPlan.lift_rows */
	Relids		cut;			/* sift_agg_join_cut_rels */
} JoinStmt;

static bool
has_join_conds(const SiftAggExt *x)
{
	if (x->resid != NIL || x->jexpr != NIL || x->kexpr != NIL) return true;
	for (int d = 0; d < x->ndims; d++)
		if (x->on[d] != NIL) return true;
	return false;
}

static bool
join_compile(AggPlan *p, const void *arg)
{
	const JoinStmt *js = arg;

	p->pg_input = js->input_rel;
	p->check_path_avg = p->ops->zone != NULL && p->ops->jsonb != NULL && p->ops->jsonb->float8_paths_bounded != NULL;
	p->sub_qual = js->sh->sub_qual;
	return sift_agg_join_seed_dims(p, js->sh, js->extra, js->topk == 0) &&
		(js->topk > 0 ? sift_agg_join_rows_quiet(p, js->sh) && sift_agg_rows_compile(p, js->topk) : sift_agg_compile_on(p, js->extra, js->group_exprs)) &&
		sift_agg_join_seed_resid(p, js->sh) && (!has_join_conds(p->xseed) || sift_agg_json_cast_order_ok(p) || agg_refused_at(p, AGG_REFUSE_JSON_ORDER, NULL)) &&
		sift_agg_join_raise_order_ok(p, js->sh, js->cut) && (!p->xseed->unnest || sift_agg_unnest_ready(p));
}

/* the fewest rows an inner or semi dimension keyed on the lead key of the index keeps of the fact (agg/cost/card.h sift_agg_join_key_share) */
static void
key_prune(AggPlan *p, const SiftAggJoinShape *sh)
{
	p->spec.key_share = 1.0;
	p->spec.key_runs = 0;
	for (int d = 0; d < sh->nd && p->index != NULL; d++)
	{
		const SiftAggJoinDim *jd = &sh->dim[d];

		if (jd->lateral || (jd->mode != SAGG_J_INNER_EQUI && jd->mode != SAGG_J_SEMI_EQUI &&
			!(jd->mode == SAGG_J_RIGHT_EQUI && sh->elem == NULL && jd->on == NIL)))
			continue;
		for (int k = 0; k < jd->nkeys; k++)
		{
			const Var  *fvar = jd->kexpr[k] == NULL ? sift_agg_plain_var(jd->probe[k]) : NULL;

			if (fvar != NULL && fvar->varno == sh->fact->relid && jd->key[k] != NULL && bms_is_member(jd->key[k]->varno, jd->rels))
				sift_agg_join_key_prune_one(p, fvar, jd->rel, jd->key[k]);
		}
	}
}

static void
join_add(AggPlan *p, const void *arg)
{
	const JoinStmt *js = arg;
	Cost		xs,
				xt = sift_agg_join_lookup_cost(p->root, js->sh, js->input_rel, &xs);
	List	   *children = NIL;

	key_prune(p, js->sh);
	if (js->topk == 0)
		sift_agg_scope_route_price(p, js->input_rel->rows);
	else
		sift_agg_scope_route_attach(p);
	if (js->sh->elem != NULL)
		xt += js->sh->series != NULL ? sift_agg_series_cost(js->input_rel->rows) : sift_agg_unnest_pairs_cost(p, js->input_rel);
	for (int d = 0; d < js->sh->nd; d++)
		children = lappend(children, sift_agg_dim_project_pexprs(p, d, js->sh->dim[d].rel, js->sh->dim[d].path));
	p->lift_rows = js->lift_rows;
	if (js->topk > 0)
		foreach_ptr(Path, child, children)
			xt += child->total_cost - sift_agg_dim_cost(p->root, child, js->sh->fact);
	sift_agg_join_add_result(p, js->topk, js->extra, js->group_exprs, children, xs, xt, js->input_rel->rows);
}

#ifdef SIFT_TESTING
static int64 join_try_fact_calls;

int64
sift_agg_join_test_try_fact_calls(bool reset)
{
	int64		n = join_try_fact_calls;

	if (reset)
		join_try_fact_calls = 0;
	return n;
}
#endif

static void
try_fact(PlannerInfo *root, RelOptInfo *output_rel, RelOptInfo *fact, RelOptInfo *elem, const JoinStmt *stmt)
{
	SiftAggJoinShape sh = {.fact = fact,.elem = elem};
	JoinStmt	js = *stmt;
	const Relids base = sift_agg_plan_base_relids(root, js.input_rel);
	bool		need_split = false;

#ifdef SIFT_TESTING
	join_try_fact_calls++;
#endif
	js.sh = &sh;
	if ((elem != NULL && !(sift_agg_unnest_rte_joined(root, fact, elem, &sh.rte) || sift_agg_series_rte(root, fact, elem, &sh.series))) ||
		!shape_of(root, js.input_rel, output_rel, js.extra, base, &sh, js.topk > 0) ||
		(js.topk > 0 && !rows_shape_ok(root, &sh)))
		return;
	if (js.topk == 0 && !sift_agg_join_prep_test_dim(root, output_rel, js.input_rel, &sh, &need_split) && need_split)
	{
		sh = (SiftAggJoinShape) {.fact = fact,.elem = elem,.rte = sh.rte,.series = sh.series,.split_semi = true};
		if (!shape_of(root, js.input_rel, output_rel, js.extra, base, &sh, false))
			return;
		(void) sift_agg_join_prep_test_dim(root, output_rel, js.input_rel, &sh, &need_split);
	}
	plan_dims(root, &sh);
	js.lift_rows = sift_agg_join_charge_and_lift(fact, output_rel, sift_agg_join_guessed_keys(root, &sh, js.input_rel->rows),
												 sift_agg_join_skew_keys(root, &sh, js.input_rel->rows), js.input_rel->rows, js.charge);
	sift_agg_fact_paths(root, fact, output_rel, join_compile, join_add, &js);
}

static void
try_facts(PlannerInfo *root, RelOptInfo *output_rel, const JoinStmt *js)
{
	Relids		base = sift_agg_plan_base_relids(root, js->input_rel);
	const int	nrels = bms_num_members(base);
	Relids		lat_fns = NULL;
	Relids		lat_non_subq = NULL;
	int			r = -1;
	int			f = -1;

	if (nrels < 1 || nrels > 2 + SIFT_STAR_MAX_DIMS || sift_agg_join_placeholder_in_quals(root, base)) return;
	if (root->hasLateralRTEs)
		while ((r = bms_next_member(base, r)) >= 0)
		{
			const RelOptInfo *rel = root->simple_rel_array[r];

			if (rel == NULL || rel->lateral_relids == NULL)
				continue;
			if (rel->rtekind != RTE_SUBQUERY)
				lat_non_subq = bms_add_member(lat_non_subq, r);
			if (js->topk == 0 && rel->reloptkind == RELOPT_BASEREL && rel->rtekind == RTE_FUNCTION &&
				bms_membership(rel->lateral_relids) == BMS_SINGLETON)
				lat_fns = bms_add_member(lat_fns, r);
		}
	while ((f = bms_next_member(base, f)) >= 0)
	{
		RelOptInfo *fact = root->simple_rel_array[f];
		bool		plan_ok;
		bool		needs_elem = false;
		int			e = -1;

		if (fact == NULL || (nrels == 1 && (js->topk > 0 || !sift_agg_exists_in_stmt(fact, output_rel, js->extra))))
			continue;
		plan_ok = sift_agg_plan_fact_ok(root, fact);
		if ((!plan_ok && !sift_agg_partitioned_rel_ok(root, fact)) || sift_agg_join_demotes_lateral_fact(root, base, fact))
			continue;
		while ((e = bms_next_member(lat_non_subq, e)) >= 0)
			if (e != f && bms_is_member(f, root->simple_rel_array[e]->lateral_relids))
			{
				needs_elem = true;
				break;
			}
		if (!needs_elem)
			try_fact(root, output_rel, fact, NULL, js);
		e = -1;
		if (plan_ok && lat_fns != NULL)
			while ((e = bms_next_member(lat_fns, e)) >= 0)
				if (e != f && bms_singleton_member(root->simple_rel_array[e]->lateral_relids) == f)
					try_fact(root, output_rel, fact, root->simple_rel_array[e], js);
	}
	bms_free(lat_fns);
	bms_free(lat_non_subq);
}

static void
sift_agg_join_upper_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs, double *charge, Relids cut)
{
	if (sift_agg_plan_query_ok(root, output_rel))
		try_facts(root, output_rel, &(const JoinStmt) {.input_rel = input_rel,.extra = extra,.group_exprs = group_exprs,.charge = charge,.cut = cut});
}

void sift_agg_join_rows_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, uint32 k, Relids cut)
{ try_facts(root, output_rel, &(const JoinStmt) {.input_rel = input_rel,.topk = k,.cut = cut}); }

void
sift_agg_lookup_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, GroupPathExtraData *extra, List *group_exprs)
{
	double	   *charge;
	Relids		cut;

	if (input_rel->reloptkind != RELOPT_JOINREL && !sift_agg_exists_in_stmt(input_rel, output_rel, extra)) return;
	charge = palloc(root->simple_rel_array_size * sizeof(double));
	cut = sift_agg_join_cut_rels(root, output_rel);
	for (int r = 0; r < root->simple_rel_array_size; r++) charge[r] = 1.0;
	if (input_rel->reloptkind == RELOPT_JOINREL) sift_agg_star_upper_paths(root, input_rel, output_rel, extra, group_exprs, charge, cut);
	sift_agg_join_upper_paths(root, input_rel, output_rel, extra, group_exprs, charge, cut);
	pfree(charge);
}
