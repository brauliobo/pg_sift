#include "postgres.h"

#include "access/detoast.h"
#include "access/nbtree.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/pg_language_d.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "common/hashfn.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "storage/bufmgr.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"
#include "utils/syscache.h"

#include "col/f2/lookup/cache.h"
#include "core/catname.h"
#include "core/compat.h"
#include "core/errctx.h"
#include "core/subxact.h"

#define LOOKUP_CACHE_MAX_ENTRIES 262144
#define LOOKUP_CACHE_BYTES (DERIVED_DICT_BYTES + (UINT64CONST(2) << 20))
#define LOOKUP_HEAP_CACHE_BYTES (DERIVED_DICT_BYTES + (UINT64CONST(4) << 20))

typedef struct BtreeCand
{
	Relation	idx;
	unsigned	mask;
	int			nprobe;
	int			score;
	int8		dyn[DERIVED_LOOKUP_MAX_KEYS];
	ScanKeyData sk[DERIVED_LOOKUP_MAX_KEYS];
	int16		const_len[DERIVED_LOOKUP_MAX_KEYS];
	bool		const_byval[DERIVED_LOOKUP_MAX_KEYS];
} BtreeCand;

typedef struct LookupProbeKey
{
	AttrNumber	att;
	int8		dynamic;
	Oid			subtype;
	Oid			collation;
	RegProcedure proc;
} LookupProbeKey;

struct SiftDerivedLookupProbe
{
	Oid			index;
	unsigned	mask;
	int			nkeys;
	LookupProbeKey keys[DERIVED_LOOKUP_MAX_KEYS];
	char		args[FLEXIBLE_ARRAY_MEMBER];
};

static uint32
lookup_hash(const SiftDerivedLookupKey *key)
{
	uint32		h = 0;

	for (int i = 0; i < 3 && key->p[i]; i++)
		h = hash_combine(h, sift_derived_str_hash(key->p[i], key->len[i]));
	return h;
}

static bool
lookup_equal(const SiftDerivedLookupKey *a, const SiftDerivedLookupKey *b)
{
	for (int i = 0; i < 3; i++)
	{
		if (!a->p[i] || !b->p[i])
			return a->p[i] == b->p[i];
		if (a->len[i] != b->len[i] || memcmp(a->p[i], b->p[i], a->len[i]) != 0)
			return false;
	}
	return true;
}

typedef struct LookupBucket
{
	SiftDerivedLookupEntry *entry;
	uint32		hash;
	uint8		status;
} LookupBucket;

#define SH_PREFIX lookup_table
#define SH_ELEMENT_TYPE LookupBucket
#define SH_KEY_TYPE SiftDerivedLookupEntry *
#define SH_KEY entry
#define SH_HASH_KEY(tb, value) lookup_hash(&(value)->key)
#define SH_EQUAL(tb, a, b) lookup_equal(&(a)->key, &(b)->key)
#define SH_STORE_HASH
#define SH_GET_HASH(tb, bucket) ((bucket)->hash)
#define SH_FILLFACTOR 0.75
#define SH_GROW_MIN_FILLFACTOR SH_FILLFACTOR
#define SH_SCOPE static inline
#define SH_DECLARE
#define SH_DEFINE
#include "lib/simplehash.h"

static SiftDerivedLookupEntry *
lookup_find(SiftDerivedListCache *c, const SiftDerivedLookupKey *key)
{
	SiftDerivedLookupEntry probe = {.key = *key};
	LookupBucket *bucket = lookup_table_lookup(c->lookup, &probe);

	if (bucket && c->btree)
		dlist_move_head(&c->lookup_lru, &bucket->entry->lru);
	return bucket ? bucket->entry : NULL;
}

static bool
func_is_builtin_internal(Oid fid)
{
	HeapTuple	tp;
	Form_pg_proc p;
	bool		ok;

	if (!OidIsValid(fid) || fid >= FirstNormalObjectId)
		return false;
	tp = SearchSysCache1(PROCOID, ObjectIdGetDatum(fid));
	if (!HeapTupleIsValid(tp))
		return false;
	p = (Form_pg_proc) GETSTRUCT(tp);
	ok = p->prolang == INTERNALlanguageId && !p->prosecdef && p->provolatile == PROVOLATILE_IMMUTABLE;
	ReleaseSysCache(tp);
	return ok;
}

static bool
qual_needs_sec_walker(Node *node, void *context)
{
	if (node == NULL)
		return false;
	if (IsA(node, Var) || IsA(node, Const) || IsA(node, RelabelType) || IsA(node, NullTest) ||
		IsA(node, BooleanTest) || IsA(node, BoolExpr) || IsA(node, CoalesceExpr) ||
		IsA(node, CaseExpr) || IsA(node, CaseWhen) || IsA(node, ArrayExpr) || IsA(node, List))
		return expression_tree_walker(node, qual_needs_sec_walker, context);
	if (IsA(node, FuncExpr))
		return !func_is_builtin_internal(((const FuncExpr *) node)->funcid) ||
			expression_tree_walker(node, qual_needs_sec_walker, context);
	if (IsA(node, OpExpr) || IsA(node, DistinctExpr) || IsA(node, NullIfExpr))
	{
		OpExpr	   *o = (OpExpr *) node;

		set_opfuncid(o);
		return !func_is_builtin_internal(o->opfuncid) || expression_tree_walker(node, qual_needs_sec_walker, context);
	}
	if (IsA(node, ScalarArrayOpExpr))
	{
		ScalarArrayOpExpr *sa = (ScalarArrayOpExpr *) node;

		set_sa_opfuncid(sa);
		return !func_is_builtin_internal(sa->opfuncid) || expression_tree_walker(node, qual_needs_sec_walker, context);
	}
	return true;
}

bool
sift_derived_qual_direct(List *qual)
{
	return qual == NIL || !qual_needs_sec_walker((Node *) qual, NULL);
}

static void
run_in_owner_ctx(SiftDerivedListCache *c, void (*fn)(void *), void *arg)
{
	Oid			uid;
	int			sec,
				nest;
	bool		pushed;

	if (c->qual_direct || !c->qual)
	{
		fn(arg);
		return;
	}
	pushed = !ActiveSnapshotSet();
	GetUserIdAndSecContext(&uid, &sec);
	SetUserIdAndSecContext(c->owner, sec | SECURITY_LOCAL_USERID_CHANGE | SECURITY_RESTRICTED_OPERATION);
	nest = NewGUCNestLevel();
	RestrictSearchPath();
	if (pushed)
		PushActiveSnapshot(c->snap);
	PG_TRY();
	{
		fn(arg);
	}
	PG_FINALLY();
	{
		if (pushed)
			PopActiveSnapshot();
		AtEOXact_GUC(false, nest);
		SetUserIdAndSecContext(uid, sec);
	}
	PG_END_TRY();
}

static bool
lookup_qual_fits(const SiftDerivedListCache *c)
{
	const Bitmapset *atts = c->r.where_value_atts;

	for (int att = -1; (att = bms_next_member(atts, att)) >= 0;)
	{
		bool		null;
		Datum		value = slot_getattr(c->slot, att, &null);

		if (!null && toast_raw_datum_size(value) > DERIVED_DICT_BYTES)
			return false;
	}
	return true;
}

static bool
lookup_qual_exec(SiftDerivedListCache *c)
{
	ExprContext *ec;

	if (!c->qual)
		return true;
	ec = GetPerTupleExprContext(c->estate);
	ResetExprContext(ec);
	ec->ecxt_scantuple = c->slot;
	return ExecQual(c->qual, ec);
}

static bool
slot_col_matches(TupleTableSlot *slot, AttrNumber att, const char *p, uint32 len)
{
	bool		null;
	Datum		v = slot_getattr(slot, att, &null);
	text	   *t;
	bool		eq;

	if (null || toast_raw_datum_size(v) - VARHDRSZ != len)
		return false;
	t = DatumGetTextPP(v);
	eq = len == 0 || memcmp(VARDATA_ANY(t), p, len) == 0;
	if ((Pointer) t != DatumGetPointer(v))
		pfree(t);
	return eq;
}

static bool
probe_tuple_matches_keys(const SiftDerivedListCache *c, const SiftDerivedLookupKey *key)
{
	const AttrNumber atts[3] = {c->r.lk_attr, c->r.key[0], c->r.key[1]};

	for (int k = 0; k < 3; k++)
		if (atts[k] && !(c->btree_mask & (1U << k)) && !slot_col_matches(c->slot, atts[k], key->p[k], key->len[k]))
			return false;
	return true;
}

static void
lookup_add(SiftDerivedListCache *c, SiftDerivedLookupEntry *e)
{
	if (e->found)
	{
		e->invalid = true;
		return;
	}
	e->found = true;
	for (int i = 0; i < c->h.n_out; i++)
	{
		bool		null;
		Datum		v = slot_getattr(c->slot, c->r.out[i], &null);

		if (null)
			continue;
		e->out[i] = sift_derived_str_intern_datum(c, v, c->scratch_cx, 0);
		if (!e->out[i])
		{
			e->invalid = true;
			return;
		}
	}
}

void
sift_derived_lookup_cache_init(SiftDerivedListCache *c)
{
	c->lookup = lookup_table_create(c->lookup_cx, 128, NULL);
	dlist_init(&c->lookup_lru);
}

static void
lookup_evict(SiftDerivedListCache *c)
{
	SiftDerivedLookupEntry *victim = dlist_tail_element(SiftDerivedLookupEntry, lru, &c->lookup_lru);

	dlist_delete(&victim->lru);
	lookup_table_delete(c->lookup, victim);
	c->lookup_bytes -= victim->charge;
	pfree(victim);
}

static SiftDerivedLookupEntry *
lookup_entry_alloc(SiftDerivedListCache *c, Size need, Size budget)
{
	lookup_table_hash *lookup = c->lookup;
	const Size charge = MAXALIGN(need) + MAXIMUM_ALIGNOF;

	if (!sift_validation_room(c, sift_derived_cache_charge(need)))
		return NULL;
	if (c->btree)
	{
		while (!dlist_is_empty(&c->lookup_lru) &&
			   (lookup->members >= LOOKUP_CACHE_MAX_ENTRIES || (c->lookup_bytes + charge + sizeof(LookupBucket) * lookup->size > budget || !sift_derived_cache_room(c->lookup_cx, need, budget))))
			lookup_evict(c);
		if (!sift_derived_cache_room(c->lookup_cx, need, budget))
			return NULL;
	}
	else if (lookup->members >= LOOKUP_CACHE_MAX_ENTRIES || !sift_derived_cache_room(c->lookup_cx, need, budget))
		return NULL;
	if (lookup->members >= lookup->grow_threshold)
	{
		const uint64 newsize = lookup->size * 2;

		if (sift_derived_cache_room(c->lookup_cx, sizeof(LookupBucket) * newsize + need, budget) &&
			sift_validation_room(c, sift_derived_cache_charge(sizeof(LookupBucket) * newsize) + sift_derived_cache_charge(need)))
			lookup_table_grow(lookup, newsize);
		else if (c->btree)
			lookup_evict(c);
		else
			return NULL;
	}
	return MemoryContextAlloc(c->lookup_cx, need);
}

static SiftDerivedLookupEntry *
cache_key_insert(SiftDerivedListCache *c, const SiftDerivedLookupKey *key, const SiftDerivedLookupEntry *value)
{
	uint64		need = MAXALIGN(sizeof(SiftDerivedLookupEntry));
	Size		budget = c->btree ? LOOKUP_CACHE_BYTES : LOOKUP_HEAP_CACHE_BYTES;
	Size		out_size[2] = {0};
	SiftDerivedLookupEntry *e;
	char	   *data;
	bool		found;

	for (int i = 0; i < 3 && key->p[i]; i++)
		need += (Size) key->len[i] + 1;
	for (int i = 0; i < c->h.n_out; i++)
	{
		const SiftDerivedStr *out = value->out[i];

		if (out && GetMemoryChunkContext((void *) out) == c->scratch_cx)
		{
			out_size[i] = sift_derived_str_size(out->len);
			need += MAXALIGN(out_size[i]);
		}
	}
	if (need > budget)
		return NULL;
	e = lookup_entry_alloc(c, need, budget);
	if (!e)
		return NULL;
	*e = *value;
	e->charge = MAXALIGN(need) + MAXIMUM_ALIGNOF;
	data = (char *) e + MAXALIGN(sizeof(*e));
	for (int i = 0; i < c->h.n_out; i++)
		if (out_size[i])
		{
			memcpy(data, value->out[i], out_size[i]);
			e->out[i] = (SiftDerivedStr *) data;
			data += MAXALIGN(out_size[i]);
		}
	for (int i = 0; i < 3 && key->p[i]; i++)
	{
		memcpy(data, key->p[i], key->len[i]);
		data[key->len[i]] = '\0';
		e->key.p[i] = data;
		e->key.len[i] = key->len[i];
		data += key->len[i] + 1;
	}
	lookup_table_insert(c->lookup, e, &found);
	Assert(!found);
	Assert(MemoryContextMemAllocated(c->lookup_cx, true) <= budget);
	if (c->btree)
	{
		dlist_push_head(&c->lookup_lru, &e->lru);
		c->lookup_bytes += e->charge;
	}
	return e;
}

typedef struct ScanLookupArg
{
	SiftDerivedListCache *c;
	TableScanDesc scan;
	bool		ok;
} ScanLookupArg;

static void
scan_lookup_cb(void *raw)
{
	ScanLookupArg *arg = raw;
	SiftDerivedListCache *c = arg->c;
	bool		skip = false;
	const AttrNumber atts[3] = {c->r.lk_attr, c->r.key[0], c->r.key[1]};
	int			nk = c->r.key[1] ? 3 : 2;

	Assert(c->lookup_cx->firstchild == NULL);
	while (!skip && table_scan_getnextslot(arg->scan, ForwardScanDirection, c->slot))
	{
		SiftDerivedLookupKey key = {0};
		bool		nulls[3] = {0};
		Datum		vals[3] = {0};
		text	   *texts[3] = {0};
		Size		need = MAXALIGN(sizeof(SiftDerivedLookupEntry));
		SiftDerivedLookupEntry value = {0};
		SiftDerivedLookupEntry *e;

		MemoryContextReset(c->scratch_cx);
		for (int i = 0; i < nk; i++)
			vals[i] = slot_getattr(c->slot, atts[i], &nulls[i]);
		if (nulls[0] || nulls[1] || nulls[2])
			continue;
		for (int i = 0; i < nk; i++)
		{
			key.len[i] = toast_raw_datum_size(vals[i]) - VARHDRSZ;
			need += (Size) key.len[i] + 1;
		}
		if (need > DERIVED_DICT_BYTES || !lookup_qual_fits(c))
		{
			skip = true;
			break;
		}
		if (!lookup_qual_exec(c))
			continue;
		if (!sift_derived_cache_room(c->lookup_cx, need, LOOKUP_HEAP_CACHE_BYTES))
		{
			skip = true;
			break;
		}
		for (int i = 0; i < nk; i++)
		{
			texts[i] = DatumGetTextPP(vals[i]);
			key.p[i] = VARDATA_ANY(texts[i]);
		}
		e = lookup_find(c, &key);
		if (e)
			e->invalid = true;
		else
		{
			lookup_add(c, &value);
			skip = value.invalid || !cache_key_insert(c, &key, &value);
		}
		for (int i = 0; i < nk; i++)
			if ((Pointer) texts[i] != DatumGetPointer(vals[i]))
				pfree(texts[i]);
	}
	arg->ok = !skip;
}

bool
sift_derived_scan_lookup(SiftDerivedListCache *c)
{
	ScanLookupArg arg = {.c = c,.scan = sift_table_beginscan(c->r.heap[1], c->snap, 0, NULL)};
	MemoryContext old = MemoryContextSwitchTo(c->scratch_cx);

	run_in_owner_ctx(c, scan_lookup_cb, &arg);
	ExecClearTuple(c->slot);
	table_endscan(arg.scan);
	MemoryContextSwitchTo(old);
	MemoryContextReset(c->scratch_cx);
	return arg.ok;
}

static Node *
strip_relabel(Node *n)
{
	while (n && IsA(n, RelabelType))
		n = (Node *) ((RelabelType *) n)->arg;
	return n;
}

static bool
index_col_matches(Node *arg, AttrNumber att, Node *expr)
{
	Node	   *a = strip_relabel(arg);

	if (att > 0)
		return a && IsA(a, Var) && ((const Var *) a)->varno == 1 &&
			((const Var *) a)->varlevelsup == 0 && ((const Var *) a)->varattno == att;
	return expr != NULL && (equal(arg, expr) || equal(a, strip_relabel(expr)));
}

static bool
match_const_scankey(Relation idx, int col, AttrNumber att, Node *expr, List *qual,
					ScanKeyData *sk, int16 *clen, bool *cbyval)
{
	Oid			opfamily = idx->rd_opfamily[col];
	Oid			opcintype = idx->rd_opcintype[col];
	Oid			coll = idx->rd_indcollation[col];

	foreach_ptr(Node, clause, qual)
	{
		if (IsA(clause, OpExpr))
		{
			const OpExpr *op = (const OpExpr *) clause;
			Node	   *lhs,
					   *rhs;
			const Const *con = NULL;
			Oid			use_op = InvalidOid;
			Oid			ltype,
						rtype;
			RegProcedure proc;

			if (list_length(op->args) != 2)
				continue;
			lhs = linitial(op->args);
			rhs = lsecond(op->args);
			if (index_col_matches(lhs, att, expr) && IsA(rhs, Const))
			{
				con = (const Const *) rhs;
				use_op = op->opno;
			}
			else if (index_col_matches(rhs, att, expr) && IsA(lhs, Const))
			{
				con = (const Const *) lhs;
				use_op = get_commutator(op->opno);
			}
			if (!con || con->constisnull || !OidIsValid(use_op))
				continue;
			if (get_op_opfamily_strategy(use_op, opfamily) != BTEqualStrategyNumber)
				continue;
			if (OidIsValid(coll) && (op->inputcollid != coll || !get_collation_isdeterministic(coll)))
				continue;
			op_input_types(use_op, &ltype, &rtype);
			if (ltype != opcintype || !OidIsValid(get_opfamily_proc(opfamily, opcintype, rtype, BTORDER_PROC)))
				continue;
			proc = get_opcode(use_op);
			if (!OidIsValid(proc))
				continue;
			ScanKeyEntryInitialize(sk, 0, col + 1, BTEqualStrategyNumber, rtype, coll, proc, con->constvalue);
			*clen = con->constlen;
			*cbyval = con->constbyval;
			return true;
		}
		else if (opcintype == BOOLOID && (IsA(clause, Var) || is_notclause(clause)))
		{
			bool		neg = is_notclause(clause);
			Node	   *inner = neg ? (Node *) get_notclausearg((Expr *) clause) : clause;
			Oid			eq_op;
			RegProcedure proc;

			if (!index_col_matches(inner, att, expr))
				continue;
			eq_op = get_opfamily_member(opfamily, BOOLOID, BOOLOID, BTEqualStrategyNumber);
			if (!OidIsValid(eq_op) || !OidIsValid(proc = get_opcode(eq_op)))
				continue;
			ScanKeyEntryInitialize(sk, 0, col + 1, BTEqualStrategyNumber, BOOLOID, InvalidOid, proc, BoolGetDatum(!neg));
			*clen = 1;
			*cbyval = true;
			return true;
		}
	}
	return false;
}

static int
lookup_btree_key(const SiftListLookupResolved *r, Relation idx, int col)
{
	AttrNumber	att = idx->rd_index->indkey.values[col];
	int			key = att <= 0 ? -1 : att == r->lk_attr ? 0 : att == r->key[0] ? 1 : att == r->key[1] ? 2 : -1;
	Oid			opfamily = idx->rd_opfamily[col];
	Oid			op;

	if (key < 0)
		return -1;
	op = get_opfamily_member(opfamily, TEXTOID, TEXTOID, BTEqualStrategyNumber);
	if (!OidIsValid(op) || get_opcode(op) != F_TEXTEQ ||
		!get_collation_isdeterministic(idx->rd_indcollation[col]) ||
		!OidIsValid(get_opfamily_proc(opfamily, idx->rd_opcintype[col], TEXTOID, BTORDER_PROC)) ||
		!OidIsValid(get_opfamily_proc(opfamily, TEXTOID, TEXTOID, BTORDER_PROC)))
		return -1;
	return key;
}

static bool
eval_lookup_btree(const SiftListLookupResolved *r, Relation idx, BtreeCand *cand)
{
	int			nind = IndexRelationGetNumberOfKeyAttributes(idx);
	int			nprefix = Min(nind, DERIVED_LOOKUP_MAX_KEYS);
	int			last_key = -1;
	int			keys[DERIVED_LOOKUP_MAX_KEYS];
	unsigned	seen_mask = 0;
	unsigned	want = r->key[1] ? 7U : 3U;
	bool		partial = sift_derived_has_index_predicate(idx);
	List	   *indexprs = NIL;
	ListCell   *expr_lc = NULL;
	int			nconst = 0;

	for (int i = 0; i < nprefix; i++)
	{
		int			k = lookup_btree_key(r, idx, i);

		keys[i] = k;
		if (k >= 0 && !(seen_mask & (1U << k)))
		{
			seen_mask |= 1U << k;
			last_key = i;
		}
	}
	if (last_key < 0 || (partial && r->qual == NIL))
		return false;
	*cand = (BtreeCand) {.idx = idx};
	for (int i = 0; i < nprefix; i++)
	{
		AttrNumber	a = idx->rd_index->indkey.values[i];
		Node	   *expr = NULL;
		int			k = keys[i];

		if (a == 0)
		{
			if (r->qual == NIL || i > last_key)
				break;
			if (indexprs == NIL)
			{
				indexprs = castNode(List, sift_list_lookup_raw_index_expr(idx, Anum_pg_index_indexprs));
				expr_lc = list_head(indexprs);
			}
			expr = lfirst(expr_lc);
			expr = eval_const_expressions(NULL, expr);
			fix_opfuncids(expr);
			expr_lc = lnext(indexprs, expr_lc);
		}

		if (k >= 0 && !(cand->mask & (1U << k)))
		{
			cand->mask |= 1U << k;
			cand->dyn[cand->nprobe] = (int8) k;
			ScanKeyEntryInitialize(&cand->sk[cand->nprobe], 0, i + 1, BTEqualStrategyNumber, TEXTOID,
								   idx->rd_indcollation[i], F_TEXTEQ, (Datum) 0);
			cand->nprobe++;
			if (cand->mask == want)
				break;
			continue;
		}
		if (r->qual != NIL && match_const_scankey(idx, i, a, expr, r->qual,
													&cand->sk[cand->nprobe],
													&cand->const_len[cand->nprobe], &cand->const_byval[cand->nprobe]))
		{
			cand->dyn[cand->nprobe] = -1;
			cand->nprobe++;
			nconst++;
			continue;
		}
		break;
	}
	/* Require all lookup keys or at least one selective element key (key[0] or key[1]). */
	if (cand->mask != want && (cand->mask & 6U) == 0)
		return false;
	if (partial && !predicate_implied_by(RelationGetIndexPredicate(idx), r->qual, false))
		return false;
	cand->score = (cand->mask == want ? 1000 : 0) + pg_popcount32(cand->mask) * 100 +
		(idx->rd_index->indisunique ? 20 : 0) + (partial ? 15 : 0) + nconst * 5 - nind;
	return true;
}

typedef struct BtreeEval
{
	const SiftListLookupResolved *r;
	Relation	idx;
	BtreeCand  *cand;
	bool		matched;
} BtreeEval;

static void
eval_lookup_btree_cb(void *arg)
{
	BtreeEval  *eval = arg;

	eval->matched = eval_lookup_btree(eval->r, eval->idx, eval->cand);
}

static bool
lookup_btree_candidate(const SiftListLookupResolved *r, Snapshot snap, Relation idx, BtreeCand *cand)
{
	BtreeEval	eval = {.r = r,.idx = idx,.cand = cand};
	ErrorData  *e;

	if (!sift_derived_btree_usable(idx, snap))
		return false;
	if (!sift_derived_has_index_predicate(idx) && heap_attisnull(idx->rd_indextuple, Anum_pg_index_indexprs, NULL))
		return eval_lookup_btree(r, idx, cand);
	/* Normalization can execute immutable functions that throw. */
	e = sift_run_in_subxact(eval_lookup_btree_cb, &eval, NULL, NULL, SIFT_SUBXACT_ROLLBACK);
	if (e == NULL)
		return eval.matched;
	if (!sift_list_lookup_prepare_error(e->sqlerrcode))
		sift_error_rethrow(e);
	FreeErrorData(e);
	return false;
}

static SiftDerivedLookupProbe *
pack_lookup_probe(const BtreeCand *cand, MemoryContext cx, Size *size)
{
	SiftDerivedLookupProbe *probe;
	Size		bytes = offsetof(SiftDerivedLookupProbe, args);
	char	   *args;

	for (int i = 0; i < cand->nprobe; i++)
		if (cand->dyn[i] < 0)
			bytes = add_size(bytes, datumEstimateSpace(cand->sk[i].sk_argument, false, cand->const_byval[i], cand->const_len[i]));
	probe = MemoryContextAllocZero(cx, bytes);
	*size = bytes;
	probe->index = cand->idx != NULL ? RelationGetRelid(cand->idx) : InvalidOid;
	probe->mask = cand->mask;
	probe->nkeys = cand->nprobe;
	args = probe->args;
	for (int i = 0; i < cand->nprobe; i++)
	{
		const ScanKeyData *sk = &cand->sk[i];

		probe->keys[i] = (LookupProbeKey) {.att = sk->sk_attno,.dynamic = cand->dyn[i],.subtype = sk->sk_subtype,
			.collation = sk->sk_collation,.proc = sk->sk_func.fn_oid};
		if (cand->dyn[i] < 0)
			datumSerialize(sk->sk_argument, false, cand->const_byval[i], cand->const_len[i], &args);
	}
	return probe;
}

SiftDerivedLookupProbe *
sift_derived_lookup_plan(const SiftListLookupResolved *r, Snapshot snap, MemoryContext cx, Size *size, SiftLookupStatus *status)
{
	List	   *oids = RelationGetIndexList(r->heap[1]);
	BtreeCand	best = {0};
	bool		blocked = false;
	SiftDerivedLookupProbe *probe;

	foreach_oid(oid, oids)
	{
		Relation	idx;
		BtreeCand	cand;

		if (!sift_list_lookup_open_index(oid, false, &idx))
		{
			blocked = true;
			continue;
		}
		if (sift_derived_btree_xmin_pending(idx, snap))
			blocked = true;
		if (lookup_btree_candidate(r, snap, idx, &cand) && (!best.idx || cand.score > best.score))
		{
			if (best.idx)
				index_close(best.idx, AccessShareLock);
			best = cand;
		}
		else if (idx)
			index_close(idx, AccessShareLock);
	}
	list_free(oids);
	if (!best.idx && (blocked || RelationGetNumberOfBlocks(r->heap[1]) > DERIVED_LOOKUP_HEAP_PAGES))
	{
		*status = blocked ? SIFT_LOOKUP_BUSY : SIFT_LOOKUP_PROBE;
		return NULL;
	}
	probe = pack_lookup_probe(&best, cx, size);
	if (best.idx)
		index_close(best.idx, NoLock);
	return probe;
}

void
sift_derived_lookup_open_probe(SiftDerivedListCache *c, const SiftDerivedLookupProbe *probe)
{
	char	   *args = (char *) probe->args;

	if (!OidIsValid(probe->index))
		return;
	c->btree = index_open(sift_rel_must_exist(probe->index), AccessShareLock);
	c->btree_mask = probe->mask;
	c->nprobe = probe->nkeys;
	for (int i = 0; i < probe->nkeys; i++)
	{
		const LookupProbeKey *key = &probe->keys[i];
		bool		isnull;
		Datum		arg = key->dynamic < 0 ? datumRestore(&args, &isnull) : (Datum) 0;

		c->probe_dyn[i] = key->dynamic;
		ScanKeyEntryInitialize(&c->probe_sk[i], 0, key->att, BTEqualStrategyNumber, key->subtype, key->collation, key->proc, arg);
	}
}

typedef struct ProbeLoopArg
{
	SiftDerivedListCache *c;
	const SiftDerivedLookupKey *key;
	SiftDerivedLookupEntry *e;
} ProbeLoopArg;

static void
probe_scan_cb(void *raw)
{
	ProbeLoopArg *arg = raw;
	SiftDerivedListCache *c = arg->c;
	MemoryContext old = MemoryContextSwitchTo(c->scan_cx);

	index_rescan(c->lookup_scan, c->probe_sk, c->nprobe, NULL, 0);
	while (index_getnext_slot(c->lookup_scan, ForwardScanDirection, c->slot))
	{
		if (!probe_tuple_matches_keys(c, arg->key))
			continue;
		if (!lookup_qual_fits(c))
		{
			arg->e->invalid = true;
			break;
		}
		if (lookup_qual_exec(c))
		{
			lookup_add(c, arg->e);
			if (arg->e->invalid)
				break;
		}
	}
	ExecClearTuple(c->slot);
	if (arg->e->invalid)
	{
		index_endscan(c->lookup_scan);
		c->lookup_scan = NULL;
	}
	MemoryContextSwitchTo(old);
}

SiftDerivedLookupEntry *
sift_derived_cache_probe(SiftDerivedListCache *c, const SiftDerivedLookupKey *key, SiftDerivedLookupEntry *scratch)
{
	SiftDerivedLookupEntry *e = lookup_find(c, key);
	ProbeLoopArg arg = {.c = c,.key = key,.e = scratch};
	MemoryContext old;

	if (e || !c->btree)
		return e;
	*scratch = (SiftDerivedLookupEntry) {0};
	MemoryContextReset(c->scratch_cx);
	old = MemoryContextSwitchTo(c->scratch_cx);
	for (int i = 0; i < c->nprobe; i++)
		if (c->probe_dyn[i] >= 0)
		{
			int			k = c->probe_dyn[i];

			c->probe_sk[i].sk_argument = PointerGetDatum(cstring_to_text_with_len(key->p[k], key->len[k]));
		}
	MemoryContextSwitchTo(old);
	if (!c->lookup_scan)
	{
		old = MemoryContextSwitchTo(c->scan_cx);

		c->lookup_scan = sift_index_beginscan(c->r.heap[1], c->btree, c->snap, c->nprobe);
		MemoryContextSwitchTo(old);
	}
	run_in_owner_ctx(c, probe_scan_cb, &arg);
	if (scratch->invalid)
		return scratch;
	e = cache_key_insert(c, key, scratch);
	return e ? e : scratch;
}
