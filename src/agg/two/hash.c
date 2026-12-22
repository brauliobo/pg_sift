/*
 * agg/two/hash.c - the spine rows of a two-level aggregate by the hash of their keys (agg/two/hash.h). The hash of a key is the operator's hash function of its side; a NULL key
 * hashes to 0 and equals only the NULL of an IS NOT DISTINCT FROM. The spine's plan runs in the memory of its caller (the executor's), which outlives the rows kept here.
 */
/* check-memory: allow-allocs the rows of the spine, which the planner bounded to work_mem (agg/two/spine.c) or chunks to work_mem when spilled */
#include "postgres.h"

#include "access/htup_details.h"
#include "common/hashfn.h"
#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/typcache.h"

#include "agg/budget.h"
#include "agg/spill.h"
#include "agg/two/hash.h"
#include "agg/two/int.h"
#include "core/hash.h"
#include "core/host.h"
#include "core/memtrack.h"

#define TWO_HASH_MAX_LEVEL	4

typedef struct HashRow
{
	MinimalTuple tuple;
	uint64		hash;
	bool		matched;
	int64		next;
	Datum	   *key;
	bool	   *isnull;
} HashRow;

struct TwoHash
{
	int			nkeys;
	ExprState **cell_key;
	ExprState **spine_key;
	FmgrInfo   *eq;
	FmgrInfo   *spine_eq;
	FmgrInfo   *cell_hash;
	FmgrInfo   *spine_hash;
	Oid		   *coll;
	bool	   *null_safe;
	int16	   *key_len;		/* of the spine's side of each key */
	bool	   *key_byval;
	Oid		   *spine_typid;
	int16	   *cell_len;		/* of the cell's side of each key */
	bool	   *cell_byval;
	bool		left;
	bool		allow_spill;
	bool		unique_keys;
	ExprState  *match;			/* the other conditions of the join (NULL: none) */
	ExprContext *econtext;
	TupleTableSlot *slot;		/* the spine's tuple */
	HashRow    *row;
	int64		nrows;
	Size		bytes;
	uint64		budget;
	MemoryContext cx;
	MemoryContext rows_cx;
	MemoryContext eval_cx;
	MemoryContext probe_cx;
	SiftSpillSet *spill;
	SiftSpillSet *cell_spill;
	uint32		nparts;
	uint8	   *buf;
	uint32		buf_cap;
	uint8	   *cell_buf;
	uint32		cell_cap;
	uint8	   *record;
	Size		record_cap;
	Datum	   *keys;
	bool	   *key_nulls;
	int64	   *bucket;
	uint64		mask;
	Datum	   *probe;
	bool	   *probe_null;
	uint64		probe_hash;
	int64		at;				/* the next row of the probe's chain, or of the rows no cell matched */
};

static uint32
key_hash(FmgrInfo *fn, Oid coll, Datum d, bool isnull)
{
	return isnull ? 0 : DatumGetUInt32(FunctionCall1Coll(fn, coll, d));
}

static uint64
keys_hash(TwoHash *h, ExprState **keys, FmgrInfo *fns, Datum *out, bool *isnull)
{
	uint64		hash = 0;

	for (int k = 0; k < h->nkeys; k++)
	{
		out[k] = ExecEvalExpr(keys[k], h->econtext, &isnull[k]);
		hash = sift_fold64(hash, (uint64) key_hash(&fns[k], h->coll[k], out[k], isnull[k]));
	}
	return sift_fmix64(hash);
}

static bool
keys_can_match(const TwoHash *h, const bool *isnull)
{
	for (int k = 0; k < h->nkeys; k++)
		if (isnull[k] && !h->null_safe[k])
			return false;
	return true;
}

static void
init_keys(TwoHash *h, List *cell_keys, List *spine_keys, List *ops, List *colls, List *null_safe)
{
	h->nkeys = list_length(cell_keys);
	h->cell_key = palloc(h->nkeys * sizeof(ExprState *));
	h->spine_key = palloc(h->nkeys * sizeof(ExprState *));
	h->eq = palloc0(h->nkeys * sizeof(FmgrInfo));
	h->spine_eq = palloc0(h->nkeys * sizeof(FmgrInfo));
	h->cell_hash = palloc(h->nkeys * sizeof(FmgrInfo));
	h->spine_hash = palloc(h->nkeys * sizeof(FmgrInfo));
	h->coll = palloc(h->nkeys * sizeof(Oid));
	h->null_safe = palloc(h->nkeys * sizeof(bool));
	h->key_len = palloc(h->nkeys * sizeof(int16));
	h->key_byval = palloc(h->nkeys * sizeof(bool));
	h->spine_typid = palloc(h->nkeys * sizeof(Oid));
	h->cell_len = palloc(h->nkeys * sizeof(int16));
	h->cell_byval = palloc(h->nkeys * sizeof(bool));
	h->probe = palloc(h->nkeys * sizeof(Datum));
	h->probe_null = palloc(h->nkeys * sizeof(bool));
	for (int k = 0; k < h->nkeys; k++)
	{
		const Oid	op = list_nth_oid(ops, k);
		Oid			lhs,
					rhs,
					rhs_eq = InvalidOid;

		h->cell_key[k] = ExecInitExpr(list_nth(cell_keys, k), NULL);
		h->spine_key[k] = ExecInitExpr(list_nth(spine_keys, k), NULL);
		h->spine_typid[k] = exprType(list_nth(spine_keys, k));
		get_typlenbyval(h->spine_typid[k], &h->key_len[k], &h->key_byval[k]);
		get_typlenbyval(exprType(list_nth(cell_keys, k)), &h->cell_len[k], &h->cell_byval[k]);
		fmgr_info(get_opcode(op), &h->eq[k]);
		if (get_compatible_hash_operators(op, NULL, &rhs_eq))
			fmgr_info(get_opcode(rhs_eq), &h->spine_eq[k]);
		else
			h->spine_eq[k].fn_oid = InvalidOid;
		SIFT_INVARIANT(get_op_hash_functions(op, &lhs, &rhs), "an equality of the spine of a two-level aggregate has no hash function");
		fmgr_info(lhs, &h->cell_hash[k]);
		fmgr_info(rhs, &h->spine_hash[k]);
		h->coll[k] = list_nth_oid(colls, k);
		h->null_safe[k] = list_nth_int(null_safe, k) != 0;
	}
}

static void
spill_row(TwoHash *h, const HashRow *r)
{
	const uint32 part = sift_spill_level_part(r->hash, 0, h->nparts);
	Size		size = r->tuple->t_len;
	char	   *at;

	for (int k = 0; k < h->nkeys; k++)
		size = add_size(size, datumEstimateSpace(r->key[k], r->isnull[k], h->key_byval[k], h->key_len[k]));
	if (size > h->record_cap)
	{
		/* check-memory: allow bounded by spill record size */
		h->record = h->record == NULL ? MemoryContextAllocHuge(h->cx, size) : repalloc_huge(h->record, size);
		h->record_cap = size;
	}
	memcpy(h->record, r->tuple, r->tuple->t_len);
	at = (char *) h->record + r->tuple->t_len;
	for (int k = 0; k < h->nkeys; k++)
		datumSerialize(r->key[k], r->isnull[k], h->key_byval[k], h->key_len[k], &at);
	sift_spill_put(h->spill, part, r->hash, h->record, size);
}

static uint32
two_spill_nparts(uint64 expect, uint64 budget)
{
	const uint32 n = sift_spill_nparts(expect, budget);
	const uint32 cap = (uint32) Max((uint64) SIFT_SPILL_MIN_PARTS, budget / (2 * 8192));

	return Min(n, cap);
}

static void
spill_begin(TwoHash *h, uint64 budget, const PlanState *ps)
{
	const uint64 row_bytes = h->nrows > 0 ? Max(h->bytes / (uint64) h->nrows, 64) : 128;
	const double plan_rows = ps != NULL && ps->plan != NULL ? Max(ps->plan->plan_rows, 0.0) : 0.0;
	const uint64 expect = Max(h->bytes * 2, (uint64) Min(plan_rows * (double) row_bytes, (double) (UINT64_MAX / 2)));

	h->nparts = two_spill_nparts(expect, budget);
	h->spill = sift_spill_create(h->cx, h->nparts);
	for (int64 i = 0; i < h->nrows; i++)
		spill_row(h, &h->row[i]);
	MemoryContextReset(h->rows_cx);
	h->row = NULL;
	h->nrows = 0;
	h->bytes = 0;
}

static void
add_row(TwoHash *h, TupleTableSlot *s, int64 *cap, uint64 budget, const PlanState *ps)
{
	MemoryContext old = MemoryContextSwitchTo(h->eval_cx);
	HashRow		row = {.key = h->keys, .isnull = h->key_nulls};
	Size		bytes;

	h->econtext->ecxt_outertuple = s;
	row.hash = keys_hash(h, h->spine_key, h->spine_hash, row.key, row.isnull);
	if (!h->left && !keys_can_match(h, row.isnull))
	{
		MemoryContextSwitchTo(old);
		MemoryContextReset(h->eval_cx);
		ResetExprContext(h->econtext);
		return;
	}
	row.tuple = ExecCopySlotMinimalTuple(s);
	bytes = sizeof(row) + row.tuple->t_len + h->nkeys * (sizeof(Datum) + sizeof(bool)) + 4 * sizeof(*h->bucket);
	for (int k = 0; k < h->nkeys; k++)
		if (!row.isnull[k] && !h->key_byval[k])
			bytes = add_size(bytes, datumGetSize(row.key[k], false, h->key_len[k]));

	MemoryContextSwitchTo(h->cx);
	{
		const Size	grow = h->nrows == *cap ? (Size) (*cap) * sizeof(HashRow) : 0;

		if (h->allow_spill && h->spill == NULL && h->bytes + bytes + grow > budget)
			spill_begin(h, budget, ps);
	}
	if (h->spill != NULL)
		spill_row(h, &row);
	else
	{
		MemoryContextSwitchTo(h->rows_cx);
		if (h->nrows == *cap)
			/* check-memory: allow bounded by work_mem budget */
			h->row = repalloc_huge(h->row, (Size) (*cap *= 2) * sizeof(HashRow));
		HashRow    *saved = &h->row[h->nrows++];

		*saved = row;
		saved->tuple = palloc(row.tuple->t_len);
		memcpy(saved->tuple, row.tuple, row.tuple->t_len);
		saved->key = palloc(h->nkeys * sizeof(Datum));
		saved->isnull = palloc(h->nkeys * sizeof(bool));
		memcpy(saved->isnull, row.isnull, h->nkeys * sizeof(bool));
		for (int k = 0; k < h->nkeys; k++)
			saved->key[k] = row.isnull[k] ? (Datum) 0 : datumCopy(row.key[k], h->key_byval[k], h->key_len[k]);
		h->bytes += bytes;
	}
	MemoryContextSwitchTo(old);
	MemoryContextReset(h->eval_cx);
	ResetExprContext(h->econtext);
}

static bool
spine_rows_eq(const TwoHash *h, const HashRow *r0, const HashRow *r1)
{
	if (r0->hash != r1->hash)
		return false;
	for (int k = 0; k < h->nkeys; k++)
	{
		if (r0->isnull[k] || r1->isnull[k])
		{
			if (!(h->null_safe[k] && r0->isnull[k] && r1->isnull[k]))
				return false;
			continue;
		}
		if (h->spine_eq == NULL || !OidIsValid(h->spine_eq[k].fn_oid))
			continue;
		if (!DatumGetBool(FunctionCall2Coll(&h->spine_eq[k], h->coll[k], r0->key[k], r1->key[k])))
			return false;
	}
	return true;
}

static void
build_buckets(TwoHash *h)
{
	const uint64 nb = pg_nextpower2_64((uint64) Max(h->nrows, (int64) 1) * 2);

	h->mask = nb - 1;
	h->unique_keys = true;
	/* check-memory: allow bounded by work_mem budget */
	h->bucket = MemoryContextAllocHuge(h->rows_cx, (Size) nb * sizeof(*h->bucket));
	memset(h->bucket, -1, (Size) nb * sizeof(*h->bucket));
	for (int64 i = 0; i < h->nrows; i++)
	{
		const uint64 b = h->row[i].hash & h->mask;

		for (int64 j = h->bucket[b]; h->unique_keys && j >= 0; j = h->row[j].next)
			if (spine_rows_eq(h, &h->row[i], &h->row[j]))
				h->unique_keys = false;
		h->row[i].next = h->bucket[b];
		h->bucket[b] = i;
	}
	h->at = -1;
}

TwoHash *
sift_two_hash_new(List *dim, PlanState *ps, ExprContext *econtext, MemoryContext cx, bool allow_spill)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	TwoHash    *h = palloc0(sizeof(TwoHash));
	int64		cap = 64;
	const uint64 budget = sift_hash_budget();
	List	   *ops_list = lfourth(dim);

	h->left = intVal(linitial(dim)) == TWO_DIM_SPINE_LEFT;
	h->allow_spill = allow_spill;
	h->budget = budget;
	h->cx = cx;
	h->rows_cx = sift_mem_allocset_create(cx, "sift spine rows");
	h->eval_cx = AllocSetContextCreate(cx, "sift spine keys", ALLOCSET_SMALL_SIZES);
	h->probe_cx = AllocSetContextCreate(cx, "sift spine probe", ALLOCSET_SMALL_SIZES);
	h->econtext = econtext;
	init_keys(h, lsecond(dim), lthird(dim), linitial(ops_list), lsecond(ops_list), lthird(ops_list));
	h->match = ExecInitQual(lfourth(ops_list), NULL);
	h->slot = MakeSingleTupleTableSlot(ExecGetResultType(ps), &TTSOpsMinimalTuple);
	h->keys = palloc0(h->nkeys * sizeof(Datum));
	h->key_nulls = palloc(h->nkeys * sizeof(bool));
	/* check-memory: allow bounded by work_mem budget */
	h->row = MemoryContextAllocHuge(h->rows_cx, (Size) cap * sizeof(HashRow));
	MemoryContextSwitchTo(old);
	for (TupleTableSlot *s = ExecProcNode(ps); !TupIsNull(s); s = ExecProcNode(ps))
	{
		CHECK_FOR_INTERRUPTS();
		add_row(h, s, &cap, budget, ps);
	}
	if (h->spill != NULL)
		return h;
	MemoryContextSwitchTo(h->rows_cx);
	build_buckets(h);
	MemoryContextSwitchTo(old);
	return h;
}

bool
sift_two_hash_left(const TwoHash *h)
{
	return h->left;
}

bool
sift_two_hash_spilled(const TwoHash *h)
{
	return h->spill != NULL;
}

bool
sift_two_hash_unique_keys(const TwoHash *h)
{
	return h->spill == NULL && h->unique_keys;
}

static bool
extra_rows_eq(int nv, FmgrInfo *eq, const Oid *coll,
			  const Datum *v0, const bool *n0, const Datum *v1, const bool *n1)
{
	for (int k = 0; k < nv; k++)
	{
		if (n0[k] || n1[k])
		{
			if (n0[k] != n1[k])
				return false;
			continue;
		}
		if (!DatumGetBool(FunctionCall2Coll(&eq[k], coll[k], v0[k], v1[k])))
			return false;
	}
	return true;
}

bool
sift_two_hash_unique_for_exprs(TwoHash *h, List *exprs, const Oid *colls)
{
	const int	n = list_length(exprs);
	int			nv = 0;
	MemoryContext tmp_cx,
				old;
	ExprState **es;
	FmgrInfo   *eq,
			   *hfn;
	Oid		   *coll;
	int16	   *len;
	bool	   *byval;
	int64	   *brows = NULL;
	int64		bcap = 0;
	bool		unique = true;

	if (h->spill != NULL)
		return false;
	if (h->unique_keys)
		return true;
	if (n <= 0)
		return false;

	tmp_cx = AllocSetContextCreate(h->cx, "sift spine unique", ALLOCSET_SMALL_SIZES);
	old = MemoryContextSwitchTo(h->eval_cx);
	es = palloc_array(ExprState *, n);
	eq = palloc_array(FmgrInfo, n);
	hfn = palloc_array(FmgrInfo, n);
	coll = palloc_array(Oid, n);
	len = palloc_array(int16, n);
	byval = palloc_array(bool, n);
	for (int k = 0; k < n; k++)
	{
		Expr	   *e = (Expr *) list_nth(exprs, k);
		const Oid	typid = exprType((Node *) e);
		TypeCacheEntry *tc = lookup_type_cache(typid, TYPECACHE_EQ_OPR_FINFO | TYPECACHE_HASH_PROC_FINFO);

		if (!OidIsValid(tc->eq_opr_finfo.fn_oid) || !OidIsValid(tc->hash_proc_finfo.fn_oid))
			continue;
		es[nv] = ExecInitExpr(e, NULL);
		eq[nv] = tc->eq_opr_finfo;
		hfn[nv] = tc->hash_proc_finfo;
		coll[nv] = colls[k];
		get_typlenbyval(typid, &len[nv], &byval[nv]);
		nv++;
	}
	if (nv == 0)
		unique = false;
	for (uint64 b = 0; unique && b <= h->mask; b++)
	{
		int64		m = 0;

		if (h->bucket[b] < 0 || h->row[h->bucket[b]].next < 0)
			continue;
		for (int64 i = h->bucket[b]; i >= 0; i = h->row[i].next)
		{
			if (m == bcap)
			{
				bcap = Max(bcap * 2, (int64) 16);
				brows = brows != NULL ? repalloc_array(brows, int64, bcap) : palloc_array(int64, bcap);
			}
			brows[m++] = i;
		}
		if (m == 2 && !spine_rows_eq(h, &h->row[brows[0]], &h->row[brows[1]]))
			continue;
		MemoryContextSwitchTo(tmp_cx);
		{
			const uint64 hnb = pg_nextpower2_64((uint64) m * 2);
			const uint64 hmask = hnb - 1;
			int64	   *ht = palloc_array(int64, hnb);
			int64	   *next = palloc_array(int64, m);
			uint64	   *chash = palloc_array(uint64, m);
			Datum	   *vals = palloc_array(Datum, (Size) m * nv);
			bool	   *nulls = palloc_array(bool, (Size) m * nv);

			memset(ht, -1, (Size) hnb * sizeof(*ht));
			for (int64 p = 0; unique && p < m; p++)
			{
				const HashRow *r = &h->row[brows[p]];
				Datum	   *vp = &vals[(Size) p * nv];
				bool	   *np = &nulls[(Size) p * nv];
				uint64		eh = 0;

				h->econtext->ecxt_outertuple = ExecStoreMinimalTuple(r->tuple, h->slot, false);
				for (int k = 0; k < nv; k++)
				{
					Datum		d = ExecEvalExpr(es[k], h->econtext, &np[k]);

					vp[k] = np[k] ? (Datum) 0 : (byval[k] ? d : datumCopy(d, false, len[k]));
					eh = sift_fold64(eh, (uint64) key_hash(&hfn[k], coll[k], vp[k], np[k]));
				}
				ResetExprContext(h->econtext);
				chash[p] = sift_fmix64(sift_fold64(r->hash, eh));
				for (int64 q = ht[chash[p] & hmask]; q >= 0; q = next[q])
					if (chash[q] == chash[p] &&
						spine_rows_eq(h, r, &h->row[brows[q]]) &&
						extra_rows_eq(nv, eq, coll, vp, np, &vals[(Size) q * nv], &nulls[(Size) q * nv]))
					{
						unique = false;
						break;
					}
				next[p] = ht[chash[p] & hmask];
				ht[chash[p] & hmask] = p;
			}
		}
		MemoryContextReset(tmp_cx);
		MemoryContextSwitchTo(h->eval_cx);
	}
	ExecClearTuple(h->slot);
	MemoryContextSwitchTo(old);
	MemoryContextReset(h->eval_cx);
	MemoryContextDelete(tmp_cx);
	return unique;
}

void
sift_two_hash_put_cell(TwoHash *h, TupleTableSlot *cell)
{
	MemoryContext old;
	bool		should_free = false;
	MinimalTuple mtup;

	MemoryContextReset(h->probe_cx);
	old = MemoryContextSwitchTo(h->probe_cx);
	h->econtext->ecxt_scantuple = cell;
	h->probe_hash = keys_hash(h, h->cell_key, h->cell_hash, h->probe, h->probe_null);
	if (!keys_can_match(h, h->probe_null))
	{
		MemoryContextSwitchTo(old);
		ResetExprContext(h->econtext);
		return;
	}
	mtup = ExecFetchSlotMinimalTuple(cell, &should_free);
	MemoryContextSwitchTo(h->cx);
	if (h->cell_spill == NULL)
		h->cell_spill = sift_spill_create(h->cx, h->nparts);
	sift_spill_put(h->cell_spill, sift_spill_level_part(h->probe_hash, 0, h->nparts), h->probe_hash, mtup, mtup->t_len);
	MemoryContextSwitchTo(old);
	ResetExprContext(h->econtext);
	if (should_free)
		pfree(mtup);
}

void
sift_two_hash_probe(TwoHash *h, TupleTableSlot *cell)
{
	MemoryContext old;

	MemoryContextReset(h->probe_cx);
	old = MemoryContextSwitchTo(h->probe_cx);
	h->econtext->ecxt_scantuple = cell;
	h->probe_hash = keys_hash(h, h->cell_key, h->cell_hash, h->probe, h->probe_null);
	for (int k = 0; k < h->nkeys; k++)
		if (!h->probe_null[k] && !h->cell_byval[k])
			h->probe[k] = datumCopy(h->probe[k], false, h->cell_len[k]);
	MemoryContextSwitchTo(old);
	ResetExprContext(h->econtext);
	h->at = (h->nrows == 0 || !keys_can_match(h, h->probe_null)) ? -1 : h->bucket[h->probe_hash & h->mask];
}

static bool
row_equals(const TwoHash *h, const HashRow *r)
{
	if (r->hash != h->probe_hash)
		return false;
	for (int k = 0; k < h->nkeys; k++)
	{
		if (h->probe_null[k] || r->isnull[k])
		{
			if (!(h->null_safe[k] && h->probe_null[k] && r->isnull[k]))
				return false;
			continue;
		}
		if (!DatumGetBool(FunctionCall2Coll(&h->eq[k], h->coll[k], h->probe[k], r->key[k])))
			return false;
	}
	return true;
}

static bool
load_spilled_chunk(TwoHash *h, SiftSpillSet *sp, uint32 part, bool *pending, uint64 *pending_hash, uint32 *pending_len)
{
	MemoryContext old = MemoryContextSwitchTo(h->rows_cx);
	int64		cap = 64;

	/* check-memory: allow bounded by work_mem budget */
	h->row = MemoryContextAllocHuge(h->rows_cx, (Size) cap * sizeof(HashRow));
	h->nrows = 0;
	h->bytes = 0;
	h->bucket = NULL;
	for (;;)
	{
		uint64		hash;
		uint32		len;
		Size		bytes;
		MinimalTuple mtup;
		char	   *at;
		HashRow    *saved;

		if (*pending)
		{
			hash = *pending_hash;
			len = *pending_len;
			*pending = false;
		}
		else if (!sift_spill_get_in(sp, part, &hash, &h->buf, &h->buf_cap, &len))
			break;

		bytes = sizeof(HashRow) + len + h->nkeys * (sizeof(Datum) + sizeof(bool)) + 4 * sizeof(*h->bucket);
		if (h->nrows > 0 && h->bytes + bytes + (h->nrows == cap ? (Size) cap * sizeof(HashRow) : 0) > h->budget)
		{
			*pending = true;
			*pending_hash = hash;
			*pending_len = len;
			break;
		}
		if (h->nrows == cap)
			/* check-memory: allow bounded by work_mem budget */
			h->row = repalloc_huge(h->row, (Size) (cap *= 2) * sizeof(HashRow));
		saved = &h->row[h->nrows++];
		mtup = (MinimalTuple) h->buf;
		saved->hash = hash;
		saved->matched = false;
		saved->tuple = palloc(mtup->t_len);
		memcpy(saved->tuple, mtup, mtup->t_len);
		saved->key = palloc(h->nkeys * sizeof(Datum));
		saved->isnull = palloc(h->nkeys * sizeof(bool));
		at = (char *) h->buf + mtup->t_len;
		for (int k = 0; k < h->nkeys; k++)
			saved->key[k] = datumRestore(&at, &saved->isnull[k]);
		h->bytes += bytes;
	}
	if (h->nrows > 0)
		build_buckets(h);
	MemoryContextSwitchTo(old);
	return h->nrows > 0;
}

static uint64
part_est_bytes(const TwoHash *h, const SiftSpillSet *sp, uint32 p)
{
	const uint64 n = sift_spill_part_records(sp, p);
	const uint64 per = sizeof(HashRow) + (uint64) h->nkeys * (sizeof(Datum) + sizeof(bool)) + 4 * sizeof(*h->bucket);

	return sift_spill_part_bytes(sp, p) + n * per;
}

static void join_spilled_set(TwoHash *h, SiftSpillSet *sp, SiftSpillSet *cell_sp, uint32 level,
							 TupleTableSlot *cell_slot, TupleTableSlot *none_slot, SiftTwoPairFn emit, void *arg);

static void
emit_unmatched_spilled(TwoHash *h, SiftSpillSet *sp, uint32 p, TupleTableSlot *none_slot, SiftTwoPairFn emit, void *arg)
{
	uint64		hash;
	uint32		len;

	if (!h->left)
		return;
	sift_spill_rewind(sp, p);
	while (sift_spill_get_in(sp, p, &hash, &h->buf, &h->buf_cap, &len))
	{
		ExecStoreMinimalTuple((MinimalTuple) h->buf, h->slot, false);
		emit(arg, none_slot, h->slot);
	}
}

static void
join_spilled_part_chunks(TwoHash *h, SiftSpillSet *sp, SiftSpillSet *cell_sp, uint32 p,
						 TupleTableSlot *cell_slot, TupleTableSlot *none_slot, SiftTwoPairFn emit, void *arg)
{
	bool		pending = false;
	uint64		pending_hash = 0;
	uint32		pending_len = 0;

	sift_spill_rewind(sp, p);
	while (load_spilled_chunk(h, sp, p, &pending, &pending_hash, &pending_len))
	{
		uint64		chash;
		uint32		clen;

		sift_spill_rewind(cell_sp, p);
		while (sift_spill_get_in(cell_sp, p, &chash, &h->cell_buf, &h->cell_cap, &clen))
		{
			TupleTableSlot *sr;

			CHECK_FOR_INTERRUPTS();
			ExecStoreMinimalTuple((MinimalTuple) h->cell_buf, cell_slot, false);
			sift_two_hash_probe(h, cell_slot);
			while ((sr = sift_two_hash_next(h)) != NULL)
				emit(arg, cell_slot, sr);
		}
		if (h->left)
			for (int64 i = 0; i < h->nrows; i++)
				if (!h->row[i].matched)
					emit(arg, none_slot, ExecStoreMinimalTuple(h->row[i].tuple, h->slot, false));
		MemoryContextReset(h->rows_cx);
		h->row = NULL;
		h->nrows = 0;
		h->bucket = NULL;
		h->bytes = 0;
	}
	sift_spill_drop(sp, p);
	sift_spill_drop(cell_sp, p);
}

static void
repartition_spilled_part(TwoHash *h, SiftSpillSet *sp, SiftSpillSet *cell_sp, uint32 p, uint32 level, uint64 est,
						 TupleTableSlot *cell_slot, TupleTableSlot *none_slot, SiftTwoPairFn emit, void *arg)
{
	const uint32 nsub = two_spill_nparts(est, h->budget);
	SiftSpillSet *sp_sub = sift_spill_create(h->cx, nsub);
	SiftSpillSet *cell_sub = sift_spill_create(h->cx, nsub);
	uint64		hash;
	uint32		len;
	uint32		nonempty = 0;
	uint32		only_q = 0;

	sift_spill_rewind(sp, p);
	while (sift_spill_get_in(sp, p, &hash, &h->buf, &h->buf_cap, &len))
		sift_spill_put(sp_sub, sift_spill_level_part(hash, level + 1, nsub), hash, h->buf, len);
	sift_spill_drop(sp, p);

	for (uint32 q = 0; q < nsub; q++)
		if (sift_spill_part_records(sp_sub, q) > 0)
		{
			nonempty++;
			only_q = q;
		}

	sift_spill_rewind(cell_sp, p);
	while (sift_spill_get_in(cell_sp, p, &hash, &h->cell_buf, &h->cell_cap, &len))
	{
		const uint32 q = sift_spill_level_part(hash, level + 1, nsub);

		if (sift_spill_part_records(sp_sub, q) > 0)
			sift_spill_put(cell_sub, q, hash, h->cell_buf, len);
	}
	sift_spill_drop(cell_sp, p);

	/* All spine rows landed in one sub-partition (identical-hash skew): fall back to chunked join */
	if (nonempty <= 1)
	{
		if (nonempty == 1)
		{
			if (sift_spill_part_records(cell_sub, only_q) == 0)
			{
				emit_unmatched_spilled(h, sp_sub, only_q, none_slot, emit, arg);
				sift_spill_drop(sp_sub, only_q);
			}
			else
				join_spilled_part_chunks(h, sp_sub, cell_sub, only_q, cell_slot, none_slot, emit, arg);
		}
	}
	else
		join_spilled_set(h, sp_sub, cell_sub, level + 1, cell_slot, none_slot, emit, arg);

	sift_spill_free(sp_sub);
	sift_spill_free(cell_sub);
}

static void
join_spilled_set(TwoHash *h, SiftSpillSet *sp, SiftSpillSet *cell_sp, uint32 level,
				 TupleTableSlot *cell_slot, TupleTableSlot *none_slot, SiftTwoPairFn emit, void *arg)
{
	const uint32 nparts = sift_spill_nparts_of(sp);

	for (uint32 p = 0; p < nparts; p++)
	{
		const uint64 nsp = sift_spill_part_records(sp, p);
		const uint64 ncell = cell_sp != NULL ? sift_spill_part_records(cell_sp, p) : 0;

		CHECK_FOR_INTERRUPTS();
		if (nsp == 0)
		{
			sift_spill_drop(sp, p);
			if (cell_sp != NULL)
				sift_spill_drop(cell_sp, p);
			continue;
		}
		if (ncell == 0)
		{
			emit_unmatched_spilled(h, sp, p, none_slot, emit, arg);
			sift_spill_drop(sp, p);
			if (cell_sp != NULL)
				sift_spill_drop(cell_sp, p);
			continue;
		}
		if (level < TWO_HASH_MAX_LEVEL && nsp > 1)
		{
			const uint64 est = part_est_bytes(h, sp, p);

			if (est > h->budget)
			{
				repartition_spilled_part(h, sp, cell_sp, p, level, est, cell_slot, none_slot, emit, arg);
				continue;
			}
		}
		join_spilled_part_chunks(h, sp, cell_sp, p, cell_slot, none_slot, emit, arg);
	}
}

void
sift_two_hash_join_spilled(TwoHash *h, TupleDesc cell_desc, SiftTwoPairFn emit, void *arg)
{
	TupleTableSlot *cell_slot = cell_desc != NULL ? MakeSingleTupleTableSlot(cell_desc, &TTSOpsMinimalTuple) : NULL;
	TupleTableSlot *none_slot = h->left && cell_desc != NULL ? ExecStoreAllNullTuple(MakeSingleTupleTableSlot(cell_desc, &TTSOpsVirtual)) : NULL;

	PG_TRY();
	{
		join_spilled_set(h, h->spill, h->cell_spill, 0, cell_slot, none_slot, emit, arg);
	}
	PG_FINALLY();
	{
		if (none_slot != NULL)
			ExecDropSingleTupleTableSlot(none_slot);
		if (cell_slot != NULL)
			ExecDropSingleTupleTableSlot(cell_slot);
	}
	PG_END_TRY();
}

TupleTableSlot *
sift_two_hash_next(TwoHash *h)
{
	while (h->at >= 0)
	{
		HashRow    *r = &h->row[h->at];

		h->at = r->next;
		if (!row_equals(h, r))
			continue;
		h->econtext->ecxt_outertuple = ExecStoreMinimalTuple(r->tuple, h->slot, false);
		const bool	match = ExecQual(h->match, h->econtext);

		ResetExprContext(h->econtext);
		if (!match)
			continue;
		r->matched = true;
		return h->slot;
	}
	return NULL;
}

bool
sift_two_hash_has_match(const TwoHash *h)
{
	return h->match != NULL;
}

uint32
sift_two_hash_collect(TwoHash *h, int64 **rows, uint32 *n_io, uint32 *cap_io, MemoryContext cx)
{
	uint32		found = 0;

	while (h->at >= 0)
	{
		const int64 idx = h->at;
		HashRow    *r = &h->row[idx];

		h->at = r->next;
		if (!row_equals(h, r))
			continue;
		if (h->match != NULL)
		{
			h->econtext->ecxt_outertuple = ExecStoreMinimalTuple(r->tuple, h->slot, false);
			const bool	match = ExecQual(h->match, h->econtext);

			ResetExprContext(h->econtext);
			if (!match)
				continue;
		}
		r->matched = true;
		if (*n_io == *cap_io)
		{
			const uint32 ncap = Max(*cap_io * 2, 64u);

			*rows = *rows != NULL
				? repalloc_array(*rows, int64, ncap)
				: MemoryContextAlloc(cx, (Size) ncap * sizeof(int64));
			*cap_io = ncap;
		}
		(*rows)[(*n_io)++] = idx;
		found++;
	}
	return found;
}

TupleTableSlot *
sift_two_hash_slot_at(TwoHash *h, int64 row)
{
	h->row[row].matched = true;
	return ExecStoreMinimalTuple(h->row[row].tuple, h->slot, false);
}

TupleTableSlot *
sift_two_hash_unmatched(TwoHash *h)
{
	for (h->at++; h->at < h->nrows; h->at++)
		if (!h->row[h->at].matched)
			return ExecStoreMinimalTuple(h->row[h->at].tuple, h->slot, false);
	return NULL;
}

int64
sift_two_hash_nrows(const TwoHash *h)
{
	return h->nrows;
}

int
sift_two_hash_nkeys(const TwoHash *h)
{
	return h->nkeys;
}

bool
sift_two_hash_null_safe(const TwoHash *h, int k)
{
	return h->null_safe[k];
}

Oid
sift_two_hash_spine_typid(const TwoHash *h, int k)
{
	return h->spine_typid[k];
}

Oid
sift_two_hash_collid(const TwoHash *h, int k)
{
	return h->coll[k];
}

TupleTableSlot *
sift_two_hash_row_at(TwoHash *h, int64 idx, const Datum **keys_out, const bool **nulls_out)
{
	const HashRow *r = &h->row[idx];

	if (keys_out != NULL)
		*keys_out = r->key;
	if (nulls_out != NULL)
		*nulls_out = r->isnull;
	return ExecStoreMinimalTuple(r->tuple, h->slot, false);
}

void
sift_two_hash_mark_matched(TwoHash *h, int64 idx)
{
	h->row[idx].matched = true;
}

void
sift_two_hash_close(TwoHash *h)
{
	ExecDropSingleTupleTableSlot(h->slot);
	ResetExprContext(h->econtext);
	if (h->spill != NULL)
		sift_spill_free(h->spill);
	if (h->cell_spill != NULL)
		sift_spill_free(h->cell_spill);
	if (h->buf != NULL)
		pfree(h->buf);
	if (h->cell_buf != NULL)
		pfree(h->cell_buf);
	if (h->record != NULL)
		pfree(h->record);
	MemoryContextDelete(h->rows_cx);
	MemoryContextDelete(h->eval_cx);
	MemoryContextDelete(h->probe_cx);
}
