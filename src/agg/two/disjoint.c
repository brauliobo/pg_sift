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
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "port/pg_bitutils.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/typcache.h"

#include "agg/ht/ht.h"
#include "agg/two/plan_int.h"
#include "agg/unnest/cells_two.h"
#include "core/compat.h"
#include "core/hash.h"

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
spine_join_keys_in_common(const TwoPlan *t, uint32 common_mask)
{
	const TwoDim *d;
	bool		ok = true;

	if (t->ndims != 1 || t->dim[0].kind != TWO_DIM_SPINE_LEFT ||
		t->dim[0].match_quals != NIL || t->post_quals != NIL ||
		t->dim[0].spine_keys == NIL)
		return ok = false;
	d = &t->dim[0];
	for (int s = 0; ok && s < list_length(d->spine_keys); s++)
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
		{
			ok = false;
			break;
		}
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
		ok = found;
	}
	return ok;
}

static bool
arm_disjoint_via_key(const TwoPlan *t, int arm_idx, AttrNumber att, Oid collid, bool allow_null_disjoint)
{
	const Node *sa = strip_relabel((const Node *) list_nth(t->arm[arm_idx].cols, att - 1));
	const Const *ca;

	if (sa == NULL || !IsA(sa, Const))
		return false;
	ca = (const Const *) sa;
	if (ca->constisnull)
	{
		if (!allow_null_disjoint)
			return false;
		for (int b = 0; b < t->narms; b++)
			if (b != arm_idx && !expr_proven_notnull(t->arm[b].sub, (Node *) list_nth(t->arm[b].cols, att - 1)))
				return false;
		return true;
	}
	if (!const_bitwise_ok(ca, collid))
		return false;
	for (int b = 0; b < t->narms; b++)
	{
		const Node *sb;
		const Const *cb;

		if (b == arm_idx)
			continue;
		sb = strip_relabel((const Node *) list_nth(t->arm[b].cols, att - 1));
		if (sb == NULL || !IsA(sb, Const))
			return false;
		cb = (const Const *) sb;
		if (!cb->constisnull && !consts_differ(ca, cb, collid))
			return false;
	}
	return true;
}

int
sift_two_arm_id_attno(const TwoPlan *t, int arm_idx)
{
	const TwoArm *a;
	const Node *id_expr;
	const Var  *v;
	const RelOptInfo *rel;

	if (arm_idx < 0 || arm_idx >= t->narms || list_length(t->arm[arm_idx].id) != 1)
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

uint32
sift_two_disjoint_arms(const TwoPlan *t, List **arm_id_attnos)
{
	uint32		common_mask;
	uint32		disjoint_mask = 0;
	bool		has_spine_left = false;

	*arm_id_attnos = NIL;
	for (int a = 0; a < t->narms; a++)
		*arm_id_attnos = lappend_int(*arm_id_attnos, sift_two_arm_id_attno(t, a));
	if (t->narms <= 1 || t->spec->nkeys == 0)
		return 0;
	if (t->spec->nsets == 0)
		common_mask = t->spec->nkeys == 32 ? ~UINT32_C(0) : (UINT32_C(1) << t->spec->nkeys) - 1;
	else
	{
		common_mask = t->spec->set_mask[0];
		for (int s = 1; s < t->spec->nsets; s++)
			common_mask &= t->spec->set_mask[s];
	}
	if (common_mask == 0)
		return 0;
	for (int d = 0; d < t->ndims; d++)
		has_spine_left |= (t->dim[d].kind == TWO_DIM_SPINE_LEFT);
	{
		const bool	allow_null_disjoint = !has_spine_left || spine_join_keys_in_common(t, common_mask);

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
			if (kv->varlevelsup != 0 || kv->varno != t->srti || kv->varattno < 1 || kv->varattno > t->ncols)
				continue;
			if (has_spine_left ? bms_num_members(kv->varnullingrels) > 1 : !bms_is_empty(kv->varnullingrels))
				continue;
			for (int a = 0; a < t->narms; a++)
			{
				if (((disjoint_mask >> a) & 1))
					continue;
				if (arm_disjoint_via_key(t, a, kv->varattno, ok->collid, allow_null_disjoint))
					disjoint_mask |= UINT32_C(1) << a;
			}
		}
	}
	return disjoint_mask;
}

typedef struct TwoIdEnt
{
	bool		used;
	Datum	   *keys;
	bool	   *isnull;
	int64	   *adds;
} TwoIdEnt;

typedef struct TwoIdMap
{
	int			nkeys;
	int			naggs;
	uint64		rewrite_mask;
	uint32		cap;
	TwoIdEnt   *slots;
	Oid		   *typid;
	int16	   *typlen;
	bool	   *typbyval;
} TwoIdMap;

static uint64
id_key_hash(const TwoIdMap *m, const Datum *vals, const bool *isnull)
{
	uint64		h = 1;

	for (int i = 0; i < m->nkeys; i++)
	{
		if (isnull[i])
			h = sift_fold64(h, 0x9e37);
		else if (m->typbyval[i])
			h = sift_fold64(h, (uint64) vals[i]);
		else if (m->typlen[i] == -1)
		{
			struct varlena *p = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(vals[i]));

			h = sift_fold64(h, DatumGetUInt32(hash_any((const unsigned char *) VARDATA_ANY(p), VARSIZE_ANY_EXHDR(p))));
			if ((Pointer) p != DatumGetPointer(vals[i]))
				pfree(p);
		}
		else
			h = sift_fold64(h, DatumGetUInt32(hash_any((const unsigned char *) DatumGetPointer(vals[i]), m->typlen[i])));
	}
	return sift_fmix64(h);
}

static bool
id_key_eq(const TwoIdMap *m, const Datum *a, const bool *anull, const Datum *b, const bool *bnull)
{
	for (int i = 0; i < m->nkeys; i++)
	{
		if (anull[i] != bnull[i])
			return false;
		if (!anull[i] && !datumIsEqual(a[i], b[i], m->typbyval[i], m->typlen[i]))
			return false;
	}
	return true;
}

static void
id_map_insert(TwoIdMap *m, TwoIdEnt ent)
{
	uint32		at = (uint32) id_key_hash(m, ent.keys, ent.isnull) & (m->cap - 1);

	while (m->slots[at].used)
		at = (at + 1) & (m->cap - 1);
	m->slots[at] = ent;
}

struct TwoIdMap *
sift_two_id_map_drain(MemoryContext cx, const SiftAggSpec *spec, TupleTableSlot *slot,
					  struct SiftAggGroup *id_group, uint64 rewrite_mask)
{
	const int	nk = spec->nkeys,
				na = spec->naggs;
	TwoIdMap   *m;
	uint32		cnt = 0;

	sift_agg_group_finish(id_group);
	m = MemoryContextAllocZero(cx, sizeof(TwoIdMap));
	m->nkeys = nk;
	m->naggs = na;
	m->rewrite_mask = rewrite_mask;
	m->cap = 64;
	m->slots = MemoryContextAllocZero(cx, m->cap * sizeof(TwoIdEnt));
	m->typid = MemoryContextAlloc(cx, Max(nk, 1) * sizeof(Oid));
	m->typlen = MemoryContextAlloc(cx, Max(nk, 1) * sizeof(int16));
	m->typbyval = MemoryContextAlloc(cx, Max(nk, 1) * sizeof(bool));
	for (int i = 0; i < nk; i++)
	{
		m->typid[i] = TupleDescAttr(slot->tts_tupleDescriptor, i)->atttypid;
		get_typlenbyval(m->typid[i], &m->typlen[i], &m->typbyval[i]);
	}
	for (ExecClearTuple(slot); sift_agg_group_next(id_group, slot->tts_values, slot->tts_isnull); ExecClearTuple(slot))
	{
		TwoIdEnt	ent = {.used = true};
		MemoryContext old = MemoryContextSwitchTo(cx);

		if (cnt * 10 >= m->cap * 7)
		{
			const uint32 ncap = m->cap * 2;
			TwoIdEnt   *ns = MemoryContextAllocZero(cx, ncap * sizeof(TwoIdEnt));

			for (uint32 i = 0; i < m->cap; i++)
				if (m->slots[i].used)
				{
					uint32		at = (uint32) id_key_hash(m, m->slots[i].keys, m->slots[i].isnull) & (ncap - 1);

					while (ns[at].used)
						at = (at + 1) & (ncap - 1);
					ns[at] = m->slots[i];
				}
			pfree(m->slots);
			m->slots = ns;
			m->cap = ncap;
		}
		ent.keys = palloc(Max(nk, 1) * sizeof(Datum));
		ent.isnull = palloc(Max(nk, 1) * sizeof(bool));
		ent.adds = palloc0(na * sizeof(int64));
		for (int i = 0; i < nk; i++)
		{
			ent.isnull[i] = slot->tts_isnull[i];
			ent.keys[i] = ent.isnull[i] ? (Datum) 0 : datumCopy(slot->tts_values[i], m->typbyval[i], m->typlen[i]);
		}
		for (int j = 0; j < na; j++)
			if (((rewrite_mask >> j) & 1) && !slot->tts_isnull[nk + j])
				ent.adds[j] = DatumGetInt64(slot->tts_values[nk + j]);
		id_map_insert(m, ent);
		cnt++;
		MemoryContextSwitchTo(old);
	}
	return cnt > 0 ? m : NULL;
}

void
sift_two_id_map_apply(const struct TwoIdMap *m, Datum *vals, bool *isnull)
{
	uint32		at;

	if (m == NULL)
		return;
	at = (uint32) id_key_hash(m, vals, isnull) & (m->cap - 1);
	while (m->slots[at].used)
	{
		if (id_key_eq(m, m->slots[at].keys, m->slots[at].isnull, vals, isnull))
		{
			for (int j = 0; j < m->naggs; j++)
				if ((m->rewrite_mask >> j) & 1)
				{
					const int64 cur = isnull[m->nkeys + j] ? 0 : DatumGetInt64(vals[m->nkeys + j]);

					vals[m->nkeys + j] = Int64GetDatum(cur + m->slots[at].adds[j]);
					isnull[m->nkeys + j] = false;
				}
			return;
		}
		at = (at + 1) & (m->cap - 1);
	}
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
	if (ndims != 1 || dim_kind[0] != 1 || dims == NIL)
		return false;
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
							const int *dim_kind, int narms, uint32 disjoint_mask,
							uint32 eligible_mask, const SiftTwoExtPlan *plans,
							int *a0_out, int *a1_out, int *sub_ecol_out)
{
	const uint32 all_mask = narms == 32 ? ~UINT32_C(0) : (UINT32_C(1) << narms) - 1;
	const uint32 non_disj = all_mask & ~disjoint_mask;
	int			x0,
				x1;
	uint32		common_mask;

	if (pg_popcount32(non_disj) != 2 || (eligible_mask & non_disj) != non_disj || spec->nkeys == 0)
		return false;
	x0 = pg_rightmost_one_pos32(non_disj);
	x1 = pg_rightmost_one_pos32(non_disj & ~(UINT32_C(1) << x0));
	if (spec->nsets > 1 && (plans[x0].base.rewrite_dist_id != 0 || plans[x1].base.rewrite_dist_id != 0))
		return false;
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
