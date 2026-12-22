/*
 * agg/two/disjoint.c - per-arm row-id discovery and fail-closed outer-group disjointness analysis for Sift Two-Level Aggregate.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "executor/tuptable.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/typcache.h"

#include "agg/cost/model.h"
#include "agg/ext.h"
#include "agg/ht/generic.h"
#include "agg/ht/ht.h"
#include "agg/plan_id.h"
#include "agg/scope/route.h"
#include "agg/two/plan_int.h"
#include "agg/unnest/cells_two.h"
#include "core/compat.h"
#include "core/granule_rows.h"
#include "core/hash.h"
#include "core/store/ops.h"

static const Var *
row_column(Node *e)
{
	while (IsA(e, RelabelType) || (IsA(e, PlaceHolderVar) && bms_is_empty(((PlaceHolderVar *) e)->phnullingrels)))
		e = IsA(e, RelabelType) ? (Node *) ((RelabelType *) e)->arg : (Node *) ((PlaceHolderVar *) e)->phexpr;
	if (!IsA(e, Var))
		return NULL;
	const Var  *v = (const Var *) e;

	return v->varlevelsup == 0 && v->varattno > 0 && bms_is_empty(v->varnullingrels) ? v : NULL;
}

static List *
index_id(const RelOptInfo *rel, const IndexOptInfo *ix, const List *groups)
{
	List	   *id = NIL;
	const bool	nnd = sift_index_nulls_not_distinct(ix);

	if (!ix->unique || !ix->immediate || ix->hypothetical || (ix->indpred != NIL && !ix->predOK))
		return NIL;
	for (int k = 0; k < ix->nkeycolumns; k++)
	{
		const AttrNumber att = ix->indexkeys[k];
		Node	   *key = NULL;

		if (att <= 0)
			return NIL;
		foreach_ptr(Node, e, groups)
		{
			const Var  *v = row_column(e);

			if (v != NULL && v->varno == rel->relid && v->varattno == att && v->varcollid == ix->indexcollations[k])
			{
				key = e;
				break;
			}
		}
		if (key == NULL)
			return NIL;
		if (!nnd && !bms_is_member(att, rel->notnullattnums))
		{
			NullTest   *nn = makeNode(NullTest);

			nn->arg = (Expr *) row_column(key);
			nn->nulltesttype = IS_NOT_NULL;
			if (!predicate_implied_by(list_make1(nn), rel->baserestrictinfo, false))
				return NIL;
		}
		id = lappend(id, key);
	}
	return id;
}

List *
sift_two_row_id(PlannerInfo *sub)
{
	const Query *q = sub->parse;
	List	   *groups = NIL;
	List	   *best = NIL;

	foreach_node(SortGroupClause, sgc, q->groupClause)
		groups = lappend(groups, get_sortgroupclause_expr(sgc, q->targetList));
	for (int i = 1; i < sub->simple_rel_array_size; i++)
	{
		const RelOptInfo *rel = sub->simple_rel_array[i];

		if (rel == NULL || rel->reloptkind != RELOPT_BASEREL)
			continue;
		foreach_node(IndexOptInfo, ix, rel->indexlist)
		{
			List	   *id = index_id(rel, ix, groups);

			if (id != NIL && (best == NIL || list_length(id) < list_length(best)))
				best = id;
		}
	}
	return best;
}

static const Node *
strip_relabel(const Node *n)
{
	while (n != NULL && IsA(n, RelabelType))
		n = (const Node *) ((const RelabelType *) n)->arg;
	return n;
}

static Node *
strip_nulling_mutator(Node *n, void *ctx)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, RelabelType))
		return strip_nulling_mutator((Node *) ((RelabelType *) n)->arg, ctx);
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		v->varnullingrels = NULL;
		return (Node *) v;
	}
	if (IsA(n, PlaceHolderVar))
	{
		PlaceHolderVar *phv = copyObject((PlaceHolderVar *) n);

		phv->phnullingrels = NULL;
		phv->phexpr = (Expr *) strip_nulling_mutator((Node *) phv->phexpr, ctx);
		return (Node *) phv;
	}
	return expression_tree_mutator(n, strip_nulling_mutator, ctx);
}

static List *
quals_list(Node *quals)
{
	if (quals == NULL)
		return NIL;
	return IsA(quals, List) ? list_copy((List *) quals) : list_copy(make_ands_implicit((Expr *) quals));
}

static void
collect_uncond_quals(const Node *jt, List **out)
{
	if (jt == NULL || IsA(jt, RangeTblRef))
		return;
	if (IsA(jt, FromExpr))
	{
		const FromExpr *fe = (const FromExpr *) jt;

		*out = list_concat(*out, quals_list(fe->quals));
		foreach_ptr(Node, item, fe->fromlist)
			collect_uncond_quals(item, out);
	}
	else if (IsA(jt, JoinExpr))
	{
		const JoinExpr *je = (const JoinExpr *) jt;

		if (je->jointype == JOIN_INNER)
		{
			*out = list_concat(*out, quals_list(je->quals));
			collect_uncond_quals(je->larg, out);
			collect_uncond_quals(je->rarg, out);
		}
		else if (je->jointype == JOIN_LEFT)
			collect_uncond_quals(je->larg, out);
	}
}

static bool
qual_proves_notnull(const Node *q, const Node *norm_expr)
{
	q = strip_relabel(q);
	if (q == NULL)
		return false;
	if (IsA(q, NullTest))
	{
		const NullTest *nt = (const NullTest *) q;

		return !nt->argisrow && nt->nulltesttype == IS_NOT_NULL &&
			equal(strip_nulling_mutator((Node *) nt->arg, NULL), norm_expr);
	}
	if (is_notclause((Node *) q))
	{
		const Node *inner = strip_relabel((const Node *) get_notclausearg((Expr *) q));

		if (inner != NULL && IsA(inner, NullTest))
		{
			const NullTest *nt = (const NullTest *) inner;

			return !nt->argisrow && nt->nulltesttype == IS_NULL &&
				equal(strip_nulling_mutator((Node *) nt->arg, NULL), norm_expr);
		}
	}
	if (IsA(q, OpExpr))
	{
		const OpExpr *op = (const OpExpr *) q;

		if (!op_strict(op->opno))
			return false;
		foreach_ptr(Node, arg, op->args)
			if (equal(strip_nulling_mutator(arg, NULL), norm_expr))
				return true;
	}
	if (IsA(q, ScalarArrayOpExpr))
	{
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) q;

		return sa->useOr && list_length(sa->args) == 2 && op_strict(sa->opno) &&
			equal(strip_nulling_mutator(linitial(sa->args), NULL), norm_expr);
	}
	return false;
}

static bool
expr_proven_notnull(PlannerInfo *sub, Node *e)
{
	const Node *s;
	List	   *quals = NIL;
	Node	   *norm;

	if (e == NULL || contain_volatile_functions(e) || contain_subplans(e))
		return false;
	s = strip_relabel((const Node *) e);
	if (s == NULL)
		return false;
	if (IsA(s, Const))
		return !((const Const *) s)->constisnull;
	if (IsA(s, Var))
	{
		const Var  *v = (const Var *) s;

		if (v->varlevelsup == 0 && v->varattno > 0 && bms_is_empty(v->varnullingrels) &&
			v->varno >= 1 && v->varno < sub->simple_rel_array_size)
		{
			const RelOptInfo *rel = sub->simple_rel_array[v->varno];

			if (rel != NULL && rel->reloptkind == RELOPT_BASEREL)
			{
				NullTest   *nn;

				if (bms_is_member(v->varattno, rel->notnullattnums))
					return true;
				nn = makeNode(NullTest);
				nn->arg = (Expr *) v;
				nn->nulltesttype = IS_NOT_NULL;
				if (predicate_implied_by(list_make1(nn), rel->baserestrictinfo, false))
					return true;
			}
		}
	}
	collect_uncond_quals((const Node *) sub->parse->jointree, &quals);
	quals = list_concat(quals, quals_list(sub->parse->havingQual));
	if (quals == NIL)
		return false;
	norm = strip_nulling_mutator(eval_const_expressions(sub, (Node *) e), NULL);
	foreach_ptr(Node, q, quals)
	{
		Node	   *folded = eval_const_expressions(sub, q);

		foreach_ptr(Node, conj, quals_list(folded))
			if (qual_proves_notnull(conj, norm))
				return true;
	}
	return false;
}

static bool
const_bitwise_ok(const Const *c, Oid collid)
{
	switch (c->consttype)
	{
		case INT2OID:
		case INT4OID:
		case INT8OID:
		case BOOLOID:
			return true;
		case TEXTOID:
		case VARCHAROID:
			return sift_text_bytes_equal(collid);
		default:
			return false;
	}
}

static bool
const_int_val(const Const *c, int64 *out)
{
	switch (c->consttype)
	{
		case INT2OID:
			*out = DatumGetInt16(c->constvalue);
			return true;
		case INT4OID:
			*out = DatumGetInt32(c->constvalue);
			return true;
		case INT8OID:
			*out = DatumGetInt64(c->constvalue);
			return true;
		default:
			return false;
	}
}

static bool
texts_differ(Datum a, Datum b)
{
	struct varlena *x = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(a));
	struct varlena *y = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(b));
	const Size	lx = VARSIZE_ANY_EXHDR(x);
	const Size	ly = VARSIZE_ANY_EXHDR(y);
	const bool	diff = lx != ly || (lx > 0 && memcmp(VARDATA_ANY(x), VARDATA_ANY(y), lx) != 0);

	if ((Pointer) x != DatumGetPointer(a))
		pfree(x);
	if ((Pointer) y != DatumGetPointer(b))
		pfree(y);
	return diff;
}

static bool
consts_differ(const Const *a, const Const *b, Oid collid)
{
	int64		va,
				vb;

	if (const_int_val(a, &va) && const_int_val(b, &vb))
		return va != vb;
	if (a->consttype == BOOLOID && b->consttype == BOOLOID)
		return DatumGetBool(a->constvalue) != DatumGetBool(b->constvalue);
	if ((a->consttype == TEXTOID || a->consttype == VARCHAROID) &&
		(b->consttype == TEXTOID || b->consttype == VARCHAROID))
		return sift_text_bytes_equal(collid) && texts_differ(a->constvalue, b->constvalue);
	return false;
}

static bool
spine_join_keys_in_common(const TwoPlan *t, const TwoDim *d, uint32 common_mask)
{
	if (d->match_quals != NIL || t->post_quals != NIL || d->spine_keys == NIL)
		return false;
	for (int s = 0; s < list_length(d->spine_keys); s++)
	{
		const Node *sk = (const Node *) list_nth(d->spine_keys, s);
		const Oid	sk_type = getBaseType(exprType(sk));
		const Oid	sk_coll = list_nth_oid(d->colls, s);
		const Oid	op = list_nth_oid(d->ops, s);
		Oid			rhs_eq = InvalidOid;
		const Node *sk_norm;
		bool		found = false;

		if (list_nth_int(d->null_safe, s) != 0 ||
			!get_compatible_hash_operators(op, NULL, &rhs_eq) ||
			rhs_eq != lookup_type_cache(sk_type, TYPECACHE_EQ_OPR)->eq_opr ||
			(OidIsValid(sk_coll) && !get_collation_isdeterministic(sk_coll)))
			return false;
		sk_norm = strip_nulling_mutator((Node *) sk, NULL);
		for (int k = 0; k < t->spec->nkeys; k++)
		{
			const SiftAggCol *ck = &t->spec->key[k];
			const Node *ke;

			if (!((common_mask >> k) & 1) || ck->attno < 1 || ck->attno > list_length(t->inputs))
				continue;
			ke = (const Node *) list_nth(t->inputs, ck->attno - 1);
			if (getBaseType(exprType(ke)) != sk_type)
				continue;
			if (OidIsValid(ck->collid) != OidIsValid(sk_coll) ||
				(OidIsValid(ck->collid) && ck->collid != sk_coll))
				continue;
			if (OidIsValid(ck->collid) && !get_collation_isdeterministic(ck->collid))
				continue;
			if (equal(strip_nulling_mutator((Node *) ke, NULL), sk_norm))
			{
				found = true;
				break;
			}
		}
		if (!found)
			return false;
	}
	return true;
}

static bool
arm_pair_disjoint_via_key(const TwoPlan *t, int a, int b, AttrNumber att, Oid collid, bool allow_null_disjoint)
{
	Node	   *ea = (Node *) list_nth(t->arm[a].cols, att - 1);
	Node	   *eb = (Node *) list_nth(t->arm[b].cols, att - 1);
	const Node *sa = strip_relabel(ea);
	const Node *sb = strip_relabel(eb);
	const Const *ca = (sa != NULL && IsA(sa, Const)) ? (const Const *) sa : NULL;
	const Const *cb = (sb != NULL && IsA(sb, Const)) ? (const Const *) sb : NULL;

	/* Only arm a being NULL can collide with a null-extended spine-left row;
	 * when arm b is NULL and arm a is proven non-null, arm a is disjoint from both. */
	if (ca != NULL && ca->constisnull)
		return allow_null_disjoint && expr_proven_notnull(t->arm[b].sub, eb);
	if (cb != NULL && cb->constisnull)
		return expr_proven_notnull(t->arm[a].sub, ea);
	if (ca != NULL && cb != NULL)
		return const_bitwise_ok(ca, collid) && consts_differ(ca, cb, collid);
	return false;
}

static int
sift_two_arm_id_attno(const TwoPlan *t, int arm_idx)
{
	const TwoArm *a;
	const Node *id_expr;
	const Var  *v;
	const RelOptInfo *rel;

	if (arm_idx < 0 || arm_idx >= t->narms)
		return 0;
	if (t->arm[arm_idx].id == NIL)
		return -1;
	if (list_length(t->arm[arm_idx].id) != 1)
		return 0;
	a = &t->arm[arm_idx];
	id_expr = (const Node *) linitial(a->id);
	v = row_column((Node *) id_expr);
	if (v == NULL || v->varno < 1 || v->varno >= a->sub->simple_rel_array_size)
		return 0;
	rel = a->sub->simple_rel_array[v->varno];
	if (rel == NULL || rel->reloptkind != RELOPT_BASEREL)
		return 0;
	if (!bms_is_member(v->varattno, rel->notnullattnums))
	{
		NullTest   *nn = makeNode(NullTest);

		nn->arg = (Expr *) v;
		nn->nulltesttype = IS_NOT_NULL;
		if (!predicate_implied_by(list_make1(nn), rel->baserestrictinfo, false))
			return 0;
	}
	foreach_ptr(Node, col, a->cols)
		if (equal(col, id_expr))
			return foreach_current_index(col) + 1;
	return 0;
}

Bitmapset *
sift_two_disjoint_arms(const TwoPlan *t, List **arm_id_attnos)
{
	uint32		common_mask;
	Bitmapset  *disjoint = NULL;
	bool		has_spine_left = false;
	bool		allow_null_disjoint = true;

	*arm_id_attnos = NIL;
	for (int a = 0; a < t->narms; a++)
		*arm_id_attnos = lappend_int(*arm_id_attnos, sift_two_arm_id_attno(t, a));
	if (t->narms <= 1 || t->spec->nkeys == 0)
		return NULL;
	if (t->spec->nsets == 0)
		common_mask = t->spec->nkeys == 32 ? ~UINT32_C(0) : (UINT32_C(1) << t->spec->nkeys) - 1;
	else
	{
		common_mask = t->spec->set_mask[0];
		for (int s = 1; s < t->spec->nsets; s++)
			common_mask &= t->spec->set_mask[s];
	}
	if (common_mask == 0)
		return NULL;
	for (int d = 0; d < t->ndims; d++)
		if (t->dim[d].kind == TWO_DIM_SPINE_LEFT)
		{
			has_spine_left = true;
			allow_null_disjoint &= spine_join_keys_in_common(t, &t->dim[d], common_mask);
		}
	{
		AttrNumber	key_att[SIFT_AGG_MAX_KEYS];
		Oid			key_coll[SIFT_AGG_MAX_KEYS];
		int			nvalid = 0;

		for (int k = 0; k < t->spec->nkeys; k++)
		{
			const SiftAggCol *ok = &t->spec->key[k];
			const Node *ke;
			const Var  *kv;

			if (!((common_mask >> k) & 1) || ok->attno < 1 || ok->attno > list_length(t->inputs))
				continue;
			ke = strip_relabel((const Node *) list_nth(t->inputs, ok->attno - 1));
			if (ke == NULL || !IsA(ke, Var))
				continue;
			kv = (const Var *) ke;
			if (kv->varlevelsup != 0 || kv->varno != t->srti || kv->varattno < 1 || kv->varattno > t->ncols ||
				bms_num_members(kv->varnullingrels) > (has_spine_left ? 1 : 0))
				continue;
			key_att[nvalid] = kv->varattno;
			key_coll[nvalid] = ok->collid;
			nvalid++;
		}
		for (int a = 0; a < t->narms && nvalid > 0; a++)
		{
			bool		all_sep = true;

			for (int b = 0; b < t->narms && all_sep; b++)
			{
				bool		pair_sep = false;

				if (b == a)
					continue;
				for (int i = 0; i < nvalid && !pair_sep; i++)
					pair_sep = arm_pair_disjoint_via_key(t, a, b, key_att[i], key_coll[i], allow_null_disjoint);
				if (!pair_sep)
					all_sep = false;
			}
			if (all_sep)
				disjoint = bms_add_member(disjoint, a);
		}
	}
	return disjoint;
}

static bool
exec_spine_keys_in_common(const SiftAggSpec *spec, List *inputs, List *dims, int ndims, const int *dim_kind, uint32 common_mask)
{
	const List *dm;
	const List *spine_keys;
	const List *ops_list;
	const List *null_safe;

	if (ndims == 0)
		return true;
	if (ndims != 1 || dim_kind[0] == TWO_DIM_LEFT || dims == NIL)
		return false;
	if (dim_kind[0] == TWO_DIM_INNER)
		return true;
	dm = linitial(dims);
	spine_keys = (const List *) lthird(dm);
	ops_list = (const List *) lfourth(dm);
	null_safe = (const List *) lthird(ops_list);
	if (spine_keys == NIL)
		return false;
	for (int s = 0; s < list_length(spine_keys); s++)
	{
		const Node *sk = (const Node *) list_nth(spine_keys, s);
		const Node *sk_norm = strip_nulling_mutator((Node *) sk, NULL);
		bool		found = false;

		if (list_nth_int(null_safe, s) != 0)
			return false;
		for (int k = 0; k < spec->nkeys; k++)
		{
			const SiftAggCol *ck = &spec->key[k];
			const Node *ke;

			if (!((common_mask >> k) & 1) || ck->attno < 1 || ck->attno > list_length(inputs))
				continue;
			ke = (const Node *) list_nth(inputs, ck->attno - 1);
			if (getBaseType(exprType((Node *) ke)) != getBaseType(exprType((Node *) sk)))
				continue;
			if (equal(strip_nulling_mutator((Node *) ke, NULL), sk_norm))
			{
				found = true;
				break;
			}
		}
		if (!found)
			return false;
	}
	return true;
}

bool
sift_two_find_per_gran_pair(const SiftAggSpec *spec, List *inputs, List *dims, int ndims,
							const int *dim_kind, const Bitmapset *non_disjoint,
							const Bitmapset *eligible, const SiftTwoExtPlan *plans,
							int *a0_out, int *a1_out, int *sub_ecol_out)
{
	int			x0,
				x1;
	uint32		common_mask;

	if (bms_num_members(non_disjoint) != 2 || !bms_is_subset(non_disjoint, eligible) || spec->nkeys == 0)
		return false;
	x0 = bms_next_member(non_disjoint, -1);
	x1 = bms_next_member(non_disjoint, x0);
	/* Each arm already proves the id rewrite across every set.  The pair must also
	 * keep the non-null element vs NULL separator in every set, even on rollup. */
	if (spec->nsets == 0)
		common_mask = spec->nkeys == 32 ? ~UINT32_C(0) : (UINT32_C(1) << spec->nkeys) - 1;
	else
	{
		common_mask = spec->set_mask[0];
		for (int s = 1; s < spec->nsets; s++)
			common_mask &= spec->set_mask[s];
	}
	if (common_mask == 0 || !exec_spine_keys_in_common(spec, inputs, dims, ndims, dim_kind, common_mask))
		return false;
	for (int k = 0; k < spec->nkeys; k++)
	{
		if (!((common_mask >> k) & 1))
			continue;
		if (plans[x1].keys[k].kind == STWO_KEY_CONST && plans[x1].consts[plans[x1].keys[k].idx]->constisnull &&
			plans[x0].keys[k].kind == STWO_KEY_ELEM)
		{
			*a0_out = x0;
			*a1_out = x1;
			*sub_ecol_out = plans[x0].keys[k].idx;
			return true;
		}
		if (plans[x0].keys[k].kind == STWO_KEY_CONST && plans[x0].consts[plans[x0].keys[k].idx]->constisnull &&
			plans[x1].keys[k].kind == STWO_KEY_ELEM)
		{
			*a0_out = x1;
			*a1_out = x0;
			*sub_ecol_out = plans[x1].keys[k].idx;
			return true;
		}
	}
	return false;
}

TwoArmRead
sift_two_arm_read(const Path *arm_path, bool has_row_id, const CustomPath **group, SiftAggSpec **ispec)
{
	const Path *p = arm_path;
	const SiftStoreOps *ops;

	*group = NULL;
	*ispec = NULL;
	if (p != NULL && IsA(p, SubqueryScanPath))
		p = ((const SubqueryScanPath *) p)->subpath;
	if (p != NULL && IsA(p, ProjectionPath))
		p = ((const ProjectionPath *) p)->subpath;
	if (p == NULL || !IsA(p, CustomPath) || ((const CustomPath *) p)->methods != sift_agg_group_methods() ||
		((const CustomPath *) p)->custom_private == NIL)
		return TWO_ARM_PG;
	*group = (const CustomPath *) p;
	if (!has_row_id)
		return TWO_ARM_RAW;
	*ispec = sift_agg_spec_unpack(linitial(((const CustomPath *) p)->custom_private), NULL);
	ops = sift_store_ops_for_oid((*ispec)->relid, (*ispec)->is_table);
	if ((*ispec)->route != NULL && (*ispec)->route->keys != NULL && OidIsValid((*ispec)->route->summary_oid) &&
		(*ispec)->ext != NULL && (*ispec)->ext->unnest &&
		ops != NULL && ops->jsonb != NULL && ops->jsonb->two_scope_level != NULL &&
		ops->jsonb->two_scope_eligible != NULL && ops->jsonb->two_scope_eligible(*ispec))
		return TWO_ARM_SCOPE;
	if (OidIsValid((*ispec)->derived_list_preagg) || OidIsValid((*ispec)->derived_preagg) ||
		((*ispec)->ext != NULL && (*ispec)->ext->unnest && ops != NULL && ops->preagg != NULL &&
		 ops->preagg->keeps_cubes != NULL && ops->preagg->keeps_cubes((*ispec)->relid, (*ispec)->is_table)))
		return TWO_ARM_STORED;
	return TWO_ARM_RAW;
}

static Cost
two_arm_stored_blend(double stored, double stored_read_cost, const CustomPath *cp, bool include_children)
{
	Cost		children = 0.0;
	Cost		stream_cost = cp->path.total_cost;

	if (include_children)
		foreach_ptr(Path, ch, cp->custom_paths)
			children += ch->total_cost;
	return stored * (children + stored_read_cost) +
		(1.0 - stored) * stream_cost;
}

static Oid
arm_summary_oid(const SiftAggSpec *ispec)
{
	if (ispec->route != NULL && ispec->route->keys != NULL && OidIsValid(ispec->route->summary_oid))
		return ispec->route->summary_oid;
	if (OidIsValid(ispec->derived_list_preagg))
		return ispec->derived_list_preagg;
	if (OidIsValid(ispec->derived_preagg))
		return ispec->derived_preagg;
	return InvalidOid;
}

Cost
sift_two_arm_cost(const Path *arm_path, TwoArmRead read, const CustomPath *cp, const SiftAggSpec *ispec,
				  double *fold_cells, TwoSummaryMemo *memo, Oid *summary_oid_out, Cost *summary_read_out)
{
	const double base_stored_read = (SIFT_OPEN_F2_PART_OPS + 2.0 * SIFT_SCOPE_PAGE_OPS) * cpu_operator_cost;

	*fold_cells = arm_path->rows;
	if (summary_oid_out != NULL)
		*summary_oid_out = InvalidOid;
	if (summary_read_out != NULL)
		*summary_read_out = 0.0;
	switch (read)
	{
		case TWO_ARM_PG:
			return arm_path->total_cost;
		case TWO_ARM_SCOPE:
			{
				const SiftStoreOps *ops = sift_store_ops_for_oid(ispec->relid, ispec->is_table);
				const Oid	sum_oid = arm_summary_oid(ispec);
				double		stored = 0.0;
				Cost		read_cost = base_stored_read;
				int			found = -1;

				if (memo != NULL && OidIsValid(sum_oid))
					for (int j = 0; j < memo->n; j++)
						if (memo->oid[j] == sum_oid)
						{
							found = j;
							break;
						}
				if (found >= 0)
				{
					stored = memo->share[found];
					if (stored > 0.0 && memo->read_cost[found] > 0.0)
					{
						read_cost = memo->read_cost[found] / stored;
						if (summary_oid_out != NULL)
							*summary_oid_out = sum_oid;
						if (summary_read_out != NULL)
							*summary_read_out = memo->read_cost[found];
					}
				}
				else
				{
					Cost		c = 0.0;

					if (ops != NULL && ops->preagg != NULL && ops->preagg->stored_share != NULL)
						stored = ops->preagg->stored_share(ispec);
					if (stored > 0.0 && ops != NULL && ops->preagg != NULL && ops->preagg->stored_read_cost != NULL)
					{
						Oid			out_oid = InvalidOid;

						c = ops->preagg->stored_read_cost(ispec, arm_path->rows, stored, &out_oid);
						if (OidIsValid(out_oid))
						{
							read_cost = c / stored;
							if (summary_oid_out != NULL)
								*summary_oid_out = out_oid;
							if (summary_read_out != NULL)
								*summary_read_out = c;
						}
					}
					if (memo != NULL && OidIsValid(sum_oid) && memo->n < lengthof(memo->oid))
					{
						memo->oid[memo->n] = sum_oid;
						memo->share[memo->n] = stored;
						memo->read_cost[memo->n] = c;
						memo->n++;
					}
				}
				*fold_cells = stored + arm_path->rows * (1.0 - stored);
				return two_arm_stored_blend(stored, read_cost, cp, false);
			}
		case TWO_ARM_STORED:
			{
				const SiftStoreOps *ops = sift_store_ops_for_oid(ispec->relid, ispec->is_table);
				double		stored = 0.0;
				double		stored_cells = 0.0;

				if ((OidIsValid(ispec->derived_list_preagg) || OidIsValid(ispec->derived_preagg) || (ispec->ext != NULL && ispec->ext->unnest)) &&
					ops != NULL && ops->preagg != NULL && ops->preagg->stored_share != NULL)
					stored = ops->preagg->stored_share(ispec);
				if (stored > 0.0)
				{
					stored_cells = Max(arm_path->rows * stored / sift_f2_granule_rows(), 1.0);
					*fold_cells = arm_path->rows * (1.0 - stored) + stored_cells;
					if (ops != NULL && ops->preagg != NULL && ops->preagg->stored_read_cost != NULL)
					{
						Oid			sum_oid = InvalidOid;
						const Cost	c = ops->preagg->stored_read_cost(ispec, stored_cells, stored, &sum_oid);

						if (OidIsValid(sum_oid))
						{
							if (summary_oid_out != NULL)
								*summary_oid_out = sum_oid;
							if (summary_read_out != NULL)
								*summary_read_out = c;
							return two_arm_stored_blend(stored, c / stored, cp, false);
						}
					}
				}
				return Max(cp->path.total_cost - cp->path.rows * cpu_tuple_cost * (0.5 + 0.5 * stored), 0.0);
			}
		case TWO_ARM_RAW:
			break;
	}
	return Max(cp->path.total_cost - cp->path.rows * cpu_tuple_cost * 0.5, 0.0);
}

/*
 * arms with row ids over raw granules or stored preaggregates that one stream folds share its scan, unnest calls and lookup
 * probes (the stored ones stream whatever their preaggregates leave): they cost their richest arm once
 */
bool
sift_two_arms_stream(const SiftAggSpec *const *specs, int nspecs, int narms)
{
	const SiftStoreOps *ops = nspecs > 0 ? sift_store_ops_for_oid(specs[0]->relid, specs[0]->is_table) : NULL;

	return nspecs == narms && ops != NULL && ops->jsonb != NULL && ops->jsonb->two_stream_specs != NULL &&
		ops->jsonb->two_stream_specs(specs, nspecs);
}
