/*
 * agg/fuse/keys.c - the lead key of arms that fuse with different scan keys (agg/fuse/keys.h).
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/stratnum.h"
#include "catalog/namespace.h"
#include "catalog/pg_type_d.h"
#include "common/hashfn.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/ext.h"
#include "agg/node_hash.h"
#include "agg/filter/eval.h"
#include "agg/filter/pg.h"
#include "agg/qual/qual.h"
#include "agg/scan_src.h"
#include "agg/vexpr.h"
#include "agg/fuse/keys.h"
#include "agg/safety.h"
#include "col/am.h"
#include "core/errctx.h"
#include "col/am/preds.h"
#include "executor/nodeIndexscan.h"

static bool
int_of(const Node *e, int64 *v)
{
	const Const *k = (const Const *) e;

	if (e == NULL || !IsA(e, Const) || k->constisnull)
		return false;
	switch (k->consttype)
	{
		case INT2OID:
			return (*v = DatumGetInt16(k->constvalue), true);
		case INT4OID:
		case DATEOID:
			return (*v = DatumGetInt32(k->constvalue), true);
		case INT8OID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			return (*v = DatumGetInt64(k->constvalue), true);
		default:
			return false;
	}
}

static bool
lead_var(const Node *n, int att)
{
	const Var  *v = (const Var *) n;

	return IsA(v, Var) && v->varno == INDEX_VAR && v->varattno == att;
}

static bool
add_value(SiftScanSpans *ks, int64 v)
{
	if (ks->n == SIFT_FUSE_MAX_SPANS || v == PG_INT64_MAX)
		return false;
	ks->span[ks->n++] = (SiftScanSpan) {.lo = v,.hi = v + 1};
	return true;
}

static bool
array_values(const ScalarArrayOpExpr *q, int att, Oid family, SiftScanSpans *ks)
{
	const Const *arr = lsecond(q->args);
	ArrayType  *a;
	int16		len;
	bool		byval;
	char		align;
	Datum	   *el;
	bool	   *nulls;
	int			n;

	if (!q->useOr || !lead_var(linitial(q->args), att) || get_op_opfamily_strategy(q->opno, family) != BTEqualStrategyNumber ||
		!IsA(arr, Const) || arr->constisnull || !OidIsValid(get_element_type(arr->consttype)))
		return false;
	a = DatumGetArrayTypeP(arr->constvalue);
	if (exprType(linitial(q->args)) != ARR_ELEMTYPE(a) && !sift_int_pair(exprType(linitial(q->args)), ARR_ELEMTYPE(a)))
		return false;
	get_typlenbyvalalign(ARR_ELEMTYPE(a), &len, &byval, &align);
	deconstruct_array(a, ARR_ELEMTYPE(a), len, byval, align, &el, &nulls, &n);
	for (int i = 0; i < n; i++)
	{
		const Const k = {.xpr.type = T_Const,.consttype = ARR_ELEMTYPE(a),.constvalue = el[i],.constisnull = nulls[i]};
		int64		v;

		if (!nulls[i] && (!int_of((const Node *) &k, &v) || !add_value(ks, v)))
			return false;
	}
	return true;
}

static bool
narrow(const OpExpr *q, int att, Oid family, int64 *lo, int64 *hi)
{
	int64		v;
	int			strategy;

	if (list_length(q->args) != 2 || !lead_var(linitial(q->args), att) || !int_of(lsecond(q->args), &v) ||
		(exprType(linitial(q->args)) != exprType(lsecond(q->args)) && !sift_int_pair(exprType(linitial(q->args)), exprType(lsecond(q->args)))))
		return false;
	strategy = get_op_opfamily_strategy(q->opno, family);
	if (strategy < BTLessStrategyNumber || strategy > BTGreaterStrategyNumber || (v == PG_INT64_MAX &&
		(strategy == BTEqualStrategyNumber || strategy == BTLessEqualStrategyNumber || strategy == BTGreaterStrategyNumber)))
		return false;
	if (strategy >= BTEqualStrategyNumber)
		*lo = Max(*lo, v + (strategy == BTGreaterStrategyNumber));
	if (strategy <= BTEqualStrategyNumber)
		*hi = Min(*hi, v + (strategy != BTLessStrategyNumber));
	return true;
}

static bool
bounded_keys(const List *quals, int att, Oid family, SiftScanSpans *ks)
{
	int64		lo = PG_INT64_MIN,
				hi = PG_INT64_MAX;
	bool		array = false;

	foreach_ptr(Node, q, quals)
		if (IsA(q, OpExpr))
		{
			if (!narrow((const OpExpr *) q, att, family, &lo, &hi))
				return false;
		}
		else if (!array && IsA(q, ScalarArrayOpExpr))
		{
			if (!array_values((const ScalarArrayOpExpr *) q, att, family, ks))
				return false;
			array = true;
		}
		else
			return false;
	if (array)
	{
		int			n = 0;

		for (int i = 0; i < ks->n; i++)
			if (ks->span[i].lo >= lo && ks->span[i].lo < hi)
				ks->span[n++] = ks->span[i];
		ks->n = n;
	}
	else if (lo > PG_INT64_MIN && hi < PG_INT64_MAX && lo < hi)
		ks->span[ks->n++] = (SiftScanSpan) {.lo = lo,.hi = hi};
	return true;
}

static int
lead_att_of(Relation rel, bool is_table)
{
	const SiftStoreOps *ops = sift_store_ops_for_oid(RelationGetRelid(rel), is_table);

	return ops != NULL && ops->order != NULL ? ops->order->lead_att(RelationGetRelid(rel), is_table) : 0;
}

static Oid
rel_opfamily(Relation rel, bool is_table, int att, Oid typid)
{
	const SiftStoreOps *ops;
	SiftStoreSchema sch;

	if (!is_table)
		return rel->rd_opfamily[att - 1];
	ops = sift_store_ops_for_oid(RelationGetRelid(rel), true);
	if (ops != NULL && ops->schema(RelationGetRelid(rel), true, &sch) && sch.att_opfamily != NULL && att <= sch.natts && OidIsValid(sch.att_opfamily[att]))
		return sch.att_opfamily[att];
	return lookup_type_cache(typid, TYPECACHE_BTREE_OPFAMILY)->btree_opf;
}

typedef struct QualEnt
{
	uint64		hash;
	const Node *q;
} QualEnt;

/* the quals of a list in its order, and the order of their hashes to find one by equal() in a binary search */
typedef struct SiftAggQualSet
{
	int			n;
	int		   *by_hash;
	QualEnt		ent[FLEXIBLE_ARRAY_MEMBER];
} SiftAggQualSet;

static int
qual_cmp(const void *x, const void *y, void *arg)
{
	const QualEnt *ent = arg;
	const uint64 a = ent[*(const int *) x].hash,
				b = ent[*(const int *) y].hash;

	return a < b ? -1 : a > b;
}

static SiftAggQualSet *
qual_set(const List *quals)
{
	const int	n = list_length(quals);
	SiftAggQualSet *s = palloc(offsetof(SiftAggQualSet, ent) + n * sizeof(QualEnt) + n * sizeof(int));
	int			i = 0;

	s->n = n;
	s->by_hash = (int *) &s->ent[n];
	foreach_ptr(Node, q, quals)
	{
		s->ent[i] = (QualEnt) {.hash = sift_node_hash(q),.q = q};
		s->by_hash[i] = i;
		i++;
	}
	qsort_arg(s->by_hash, n, sizeof(int), qual_cmp, s->ent);
	return s;
}

static bool
qual_has(const SiftAggQualSet *s, const QualEnt *e)
{
	int			lo = 0,
				hi = s->n;

	while (lo < hi)
	{
		const int	mid = lo + (hi - lo) / 2;

		if (s->ent[s->by_hash[mid]].hash < e->hash)
			lo = mid + 1;
		else
			hi = mid;
	}
	for (; lo < s->n && s->ent[s->by_hash[lo]].hash == e->hash; lo++)
		if (equal(s->ent[s->by_hash[lo]].q, e->q))
			return true;
	return false;
}

static bool
looks_up(const SiftAggFuseArm *a)
{
	return sift_agg_ext_piped(a->spec->ext);
}

/* A shared pass needs selective lead keys or common quals, unless both arms look up a table. */
static bool
may_union(const SiftAggFuseArm *a, const SiftAggFuseArm *b)
{
	if (looks_up(a) && looks_up(b))
		return true;
	if (a->lead_att > 0 && a->lead_att == b->lead_att && a->key_set.n > 0 && b->key_set.n > 0)
		return true;
	for (int i = 0; i < a->qset->n; i++)
		if (qual_has(b->qset, &a->qset->ent[i]))
			return true;
	return false;
}

static int
key_range_cmp(const void *x, const void *y)
{
	const int64 a = ((const SiftScanSpan *) x)->lo,
				b = ((const SiftScanSpan *) y)->lo;

	return a < b ? -1 : a > b;
}

bool
sift_agg_fuse_batch_quals_ok(const SiftAggSpec *spec)
{
	return !agg_node_may_raise((Node *) spec->vqual) && !contain_subplans((Node *) spec->vqual);
}

void
sift_agg_fuse_describe(SiftAggFuseArm *arm, Relation rel, bool is_table, const SiftAggSpec *spec)
{
	List	   *lead = NIL;

	arm->spec = (const struct SiftAggSpec *) spec;
	arm->lead_att = spec->nparts > 0 ? 0 : lead_att_of(rel, is_table);
	arm->quals = spec->indexqual;
	arm->jsonqual = spec->jsonqual;
	arm->qset = qual_set(spec->indexqual);
	arm->may_union = may_union;
	foreach_ptr(Node, q, spec->indexqual)
	{
		Bitmapset  *atts = NULL;

		pull_varattnos(q, INDEX_VAR, &atts);
		if (arm->lead_att > 0 && bms_is_member(arm->lead_att - FirstLowInvalidHeapAttributeNumber, atts))
			lead = lappend(lead, q);
	}
	arm->key_set = (SiftScanSpans) {0};
	if (arm->lead_att > 0 && lead != NIL)
	{
		const Oid	typid = TupleDescAttr(RelationGetDescr(rel), arm->lead_att - 1)->atttypid;
		const Oid	opf = rel_opfamily(rel, is_table, arm->lead_att, typid);

		if (!OidIsValid(opf) || !bounded_keys(lead, arm->lead_att, opf, &arm->key_set))
			arm->key_set = (SiftScanSpans) {0};
	}
	qsort(arm->key_set.span, arm->key_set.n, sizeof(SiftScanSpan), key_range_cmp);
}

/* the quals every arm of the cohort has: the pass applies them, and no gate does */
static List *
common_quals(const SiftAggFuseCohort *c)
{
	const SiftAggQualSet *first = c->arms[0]->qset;
	List	   *common = NIL;

	for (int e = 0; e < first->n; e++)
	{
		bool		all = true;

		for (int i = 1; i < c->narms && all; i++)
			all = qual_has(c->arms[i]->qset, &first->ent[e]);
		if (all)
			common = lappend(common, (void *) first->ent[e].q);
	}
	return common;
}

List *
sift_agg_fuse_union_quals(const SiftAggFuseCohort *c, Relation rel, bool is_table, List **common)
{
	const SiftAggFuseArm *lead = c->arms[0];
	const SiftScanSpans *u = &c->union_keys;
	List	   *quals = common_quals(c);
	Oid			typid;
	Datum		el[SIFT_FUSE_MAX_SPANS];
	ArrayType  *arr;
	ScalarArrayOpExpr *sa;
	int16		len;
	bool		byval;
	char		align;
	Oid			opf;
	Oid			opno;

	*common = quals;
	if (u->n == 0 || lead->lead_att <= 0)
		return quals;
	typid = TupleDescAttr(RelationGetDescr(rel), lead->lead_att - 1)->atttypid;
	for (int i = 0; i < u->n; i++)
	{
		if (u->span[i].hi - 1 != u->span[i].lo)
			return quals;
		el[i] = (typid == INT8OID || typid == TIMESTAMPOID || typid == TIMESTAMPTZOID) ? Int64GetDatum(u->span[i].lo) : typid == INT2OID ? Int16GetDatum((int16) u->span[i].lo) : Int32GetDatum((int32) u->span[i].lo);
	}
	opf = rel_opfamily(rel, is_table, lead->lead_att, typid);
	opno = OidIsValid(opf) ? get_opfamily_member(opf, typid, typid, BTEqualStrategyNumber) : InvalidOid;
	if (!OidIsValid(opno))
		return quals;
	get_typlenbyvalalign(typid, &len, &byval, &align);
	arr = construct_array(el, u->n, typid, len, byval, align);
	sa = makeNode(ScalarArrayOpExpr);
	sa->opno = opno;
	sa->opfuncid = get_opcode(opno);
	sa->useOr = true;
	sa->inputcollid = InvalidOid;
	sa->args = list_make2(makeVar(INDEX_VAR, lead->lead_att, typid, -1, InvalidOid, 0),
						  makeConst(get_array_type(typid), -1, InvalidOid, -1, PointerGetDatum(arr), false, false));
	sa->location = -1;
	return lappend(list_copy(quals), sa);
}

static List *
own_quals(const SiftAggQualSet *qset, const SiftAggQualSet *shared)
{
	List	   *own = NIL;

	for (int i = 0; i < qset->n; i++)
		if (!qual_has(shared, &qset->ent[i]))
			own = lappend(own, (void *) qset->ent[i].q);
	return own;
}

bool
sift_agg_fuse_gates_fit(const SiftAggFuseCohort *c)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "sift fuse gate check", ALLOCSET_SMALL_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cx);
	List	   *common = common_quals(c);
	const SiftAggQualSet *shared = qual_set(common);
	bool		all_lookup = true;
	bool		ok = true;

	for (int i = 0; i < c->narms; i++)
		all_lookup &= looks_up(c->arms[i]);
	if (c->narms > 1 && !c->same_keys && c->union_keys.n == 0 && common == NIL && !all_lookup)
		ok = false;
	for (int i = 0; i < c->narms && ok; i++)
	{
		SiftAggSpec spec = *c->arms[i]->spec;
		SiftClause gate;

		ok = sift_agg_clause_make(cx, own_quals(c->arms[i]->qset, shared), &spec, &gate, NULL);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return ok;
}

static List *
source_common(const List *const *arm_quals, int narms)
{
	const SiftAggQualSet *qsets[SIFT_AGG_FUSE_MAX_ARMS];
	List	   *common = NIL;

	for (int i = 0; i < narms; i++)
		qsets[i] = qual_set(arm_quals[i]);
	for (int e = 0; e < qsets[0]->n; e++)
	{
		bool		all = true;

		for (int i = 1; i < narms && all; i++)
			all = qual_has(qsets[i], &qsets[0]->ent[e]);
		if (all)
			common = lappend(common, (void *) qsets[0]->ent[e].q);
	}
	return common;
}

static bool
source_gate(MemoryContext cx, const List *arm_quals, const List *common, const SiftAggSpec *spec, SiftAggSpec **pass_spec, struct SiftClause **gate)
{
	List	   *own = own_quals(qual_set(arm_quals), qual_set(common));

	if (own == NIL)
		return false;
	*pass_spec = MemoryContextAlloc(cx, sizeof(SiftAggSpec));
	**pass_spec = *spec;
	*gate = MemoryContextAlloc(cx, sizeof(SiftClause));
	SIFT_INVARIANT(sift_agg_clause_make(cx, own, *pass_spec, *gate, NULL), "the quals of an arm of index %u are not compiled", spec->relid);
	return true;
}

static ScanKey
fuse_pass_keys(PlanState *ps, MemoryContext cx, const SiftAggScanSrc *src, const SiftAggSpec *spec, bool same_keys, List *quals, int *nkeys)
{
	IndexRuntimeKeyInfo *rtkeys = NULL;
	ScanKey		keys;
	int			nrt = 0;

	if (same_keys)
	{
		if (src->index != NULL)
			return (*nkeys = src->nkeys, src->keys);
		if (!src->ops->zone->table_json)
			return (*nkeys = 0, NULL);
		if (!src->ops->zone->quals_keys(src->quals, &keys, nkeys))
			*nkeys = -1;
		return keys;
	}
	if (src->index != NULL)
	{
		sift_agg_qual_scankeys(ps, spec->jsonqual, src->index, quals, 0, &keys, nkeys, &rtkeys, &nrt);
		if (nrt > 0)
			ExecIndexEvalRuntimeKeys(ps->ps_ExprContext, rtkeys, nrt);
		return keys;
	}
	if (!src->ops->zone->table_json)
		return (*nkeys = 0, NULL);
	{
		struct SiftStoreQuals *sq = src->ops->zone->compile_quals(src->heap, quals, spec->jsonqual, cx);

		src->ops->zone->bind_quals(src->heap, sq, ps->ps_ExprContext);
		if (!src->ops->zone->quals_keys(sq, &keys, nkeys))
			*nkeys = -1;
		return keys;
	}
}

static bool
fuse_gate(MemoryContext cx, const SiftAggFuseArm *arm, const List *common, const SiftAggSpec *spec, SiftAggSpec **pass_spec, struct SiftClause **gate)
{
	List	   *own = own_quals(arm->qset, qual_set(common));

	if (own == NIL)
		return false;
	*pass_spec = MemoryContextAlloc(cx, sizeof(SiftAggSpec));
	**pass_spec = *spec;
	*gate = MemoryContextAlloc(cx, sizeof(SiftClause));
	SIFT_INVARIANT(sift_agg_clause_make(cx, own, *pass_spec, *gate, NULL), "the quals of an arm of index %u are not compiled", spec->relid);
	return true;
}

ScanKey
sift_agg_fuse_prep_pass(SiftAggFuseCohort *c, SiftAggScanArm *arms, PlanState *ps, MemoryContext cx, const SiftAggScanSrc *src, bool is_part, int *nkeys)
{
	const List *arm_quals[SIFT_AGG_FUSE_MAX_ARMS];
	List	   *common = NIL,
			   *quals = NIL;
	ScanKey		keys;

	if (!c->same_keys)
	{
		if (!is_part)
			quals = sift_agg_fuse_union_quals(c, src->index != NULL ? src->index : src->heap, src->index == NULL, &common);
		else
		{
			for (int i = 0; i < c->narms; i++)
				arm_quals[i] = arms[i].spec->indexqual;
			quals = common = source_common(arm_quals, c->narms);
		}
	}
	keys = fuse_pass_keys(ps, cx, src, src->spec, c->same_keys, quals, nkeys);
	for (int i = 0; i < c->narms; i++)
	{
		const SiftAggSpec *sp = arms[i].spec;
		SiftAggSpec *pass_spec;
		struct SiftClause *gate;

		arms[i].gate = NULL;
		if (!c->same_keys && (!is_part ? fuse_gate(cx, c->arms[i], common, sp, &pass_spec, &gate)
									   : source_gate(cx, arm_quals[i], common, sp, &pass_spec, &gate)))
		{
			arms[i].spec = pass_spec;
			arms[i].gate = gate;
		}
	}
	return keys;
}
