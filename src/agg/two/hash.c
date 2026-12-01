/*
 * agg/two/hash.c - the spine rows of a two-level aggregate by the hash of their keys (agg/two/hash.h). The hash of a key is the operator's hash function of its side; a NULL key
 * hashes to 0 and equals only the NULL of an IS NOT DISTINCT FROM. The spine's plan runs in the memory of its caller (the executor's), which outlives the rows kept here.
 */
/* check-memory: allow-allocs the rows of the spine, which the planner bounded to work_mem (agg/two/spine.c) */
#include "postgres.h"

#include "access/htup_details.h"
#include "common/hashfn.h"
#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"

#include "agg/gj_bits.h"
#include "agg/spill.h"
#include "agg/two/hash.h"
#include "core/host.h"
#include "core/memtrack.h"

typedef struct HashRow
{
	MinimalTuple tuple;
	uint32		hash;
	int			next;
	bool		matched;
	Datum	   *key;
	bool	   *isnull;
} HashRow;

struct TwoHash
{
	int			nkeys;
	ExprState **cell_key;
	ExprState **spine_key;
	FmgrInfo   *eq;
	FmgrInfo   *cell_hash;
	FmgrInfo   *spine_hash;
	Oid		   *coll;
	bool	   *null_safe;
	int16	   *key_len;		/* of the spine's side of each key */
	bool	   *key_byval;
	bool		left;
	ExprState  *match;			/* the other conditions of the join (NULL: none) */
	ExprContext *econtext;
	TupleTableSlot *slot;		/* the spine's tuple */
	HashRow    *row;
	int			nrows;
	Size		bytes;
	MemoryContext cx;
	MemoryContext rows_cx;
	MemoryContext eval_cx;
	MemoryContext probe_cx;
	SiftSpillSet *spill;
	SiftGjBits *matched;
	uint64	   *offset;
	uint32		part;
	uint32		nparts;
	uint64		ord;
	bool		unmatched_scan;
	uint8	   *buf;
	uint32		buf_cap;
	uint8	   *record;
	Size		record_cap;
	Datum	   *keys;
	bool	   *key_nulls;
	int		   *bucket;
	uint32		mask;
	Datum	   *probe;
	bool	   *probe_null;
	uint32		probe_hash;
	int			at;				/* the next row of the probe's chain, or of the rows no cell matched */
};

static uint32
key_hash(FmgrInfo *fn, Oid coll, Datum d, bool isnull)
{
	return isnull ? 0 : DatumGetUInt32(FunctionCall1Coll(fn, coll, d));
}

static uint32
keys_hash(TwoHash *h, ExprState **keys, FmgrInfo *fns, Datum *out, bool *isnull)
{
	uint32		hash = 0;

	for (int k = 0; k < h->nkeys; k++)
	{
		out[k] = ExecEvalExpr(keys[k], h->econtext, &isnull[k]);
		hash = hash_combine(hash, key_hash(&fns[k], h->coll[k], out[k], isnull[k]));
	}
	return hash;
}

static void
init_keys(TwoHash *h, List *cell_keys, List *spine_keys, List *ops, List *colls, List *null_safe)
{
	h->nkeys = list_length(cell_keys);
	h->cell_key = palloc(h->nkeys * sizeof(ExprState *));
	h->spine_key = palloc(h->nkeys * sizeof(ExprState *));
	h->eq = palloc(h->nkeys * sizeof(FmgrInfo));
	h->cell_hash = palloc(h->nkeys * sizeof(FmgrInfo));
	h->spine_hash = palloc(h->nkeys * sizeof(FmgrInfo));
	h->coll = palloc(h->nkeys * sizeof(Oid));
	h->null_safe = palloc(h->nkeys * sizeof(bool));
	h->key_len = palloc(h->nkeys * sizeof(int16));
	h->key_byval = palloc(h->nkeys * sizeof(bool));
	h->probe = palloc(h->nkeys * sizeof(Datum));
	h->probe_null = palloc(h->nkeys * sizeof(bool));
	for (int k = 0; k < h->nkeys; k++)
	{
		const Oid	op = list_nth_oid(ops, k);
		Oid			lhs,
					rhs;

		h->cell_key[k] = ExecInitExpr(list_nth(cell_keys, k), NULL);
		h->spine_key[k] = ExecInitExpr(list_nth(spine_keys, k), NULL);
		get_typlenbyval(exprType(list_nth(spine_keys, k)), &h->key_len[k], &h->key_byval[k]);
		fmgr_info(get_opcode(op), &h->eq[k]);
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
	const uint32 part = r->hash & (h->nparts - 1);
	Size		size = r->tuple->t_len;
	char	   *at;

	for (int k = 0; k < h->nkeys; k++)
		size = add_size(size, datumEstimateSpace(r->key[k], r->isnull[k], h->key_byval[k], h->key_len[k]));
	if (size > h->record_cap)
	{
		h->record = h->record == NULL ? palloc(size) : repalloc(h->record, size);
		h->record_cap = size;
	}
	memcpy(h->record, r->tuple, r->tuple->t_len);
	at = (char *) h->record + r->tuple->t_len;
	for (int k = 0; k < h->nkeys; k++)
		datumSerialize(r->key[k], r->isnull[k], h->key_byval[k], h->key_len[k], &at);
	sift_spill_put(h->spill, part, r->hash, h->record, size);
}

static void
spill_begin(TwoHash *h, uint64 budget)
{
	h->nparts = sift_spill_nparts(h->bytes, budget);
	h->spill = sift_spill_create(h->cx, h->nparts);
	for (int i = 0; i < h->nrows; i++)
		spill_row(h, &h->row[i]);
	MemoryContextReset(h->rows_cx);
	h->row = NULL;
	h->nrows = 0;
}

static void
add_row(TwoHash *h, TupleTableSlot *s, int *cap, uint64 budget)
{
	MemoryContext old = MemoryContextSwitchTo(h->eval_cx);
	HashRow row = {.key = h->keys, .isnull = h->key_nulls};
	Size bytes;

	h->econtext->ecxt_outertuple = s;
	row.hash = keys_hash(h, h->spine_key, h->spine_hash, row.key, row.isnull);
	row.tuple = ExecCopySlotMinimalTuple(s);
	bytes = sizeof(row) + row.tuple->t_len + h->nkeys * (sizeof(Datum) + sizeof(bool)) + 4 * sizeof(int);
	for (int k = 0; k < h->nkeys; k++)
		if (!row.isnull[k] && !h->key_byval[k])
			bytes = add_size(bytes, datumGetSize(row.key[k], false, h->key_len[k]));

	MemoryContextSwitchTo(h->cx);
	if (h->spill == NULL && h->bytes + bytes > budget)
		spill_begin(h, budget);
	if (h->spill != NULL)
		spill_row(h, &row);
	else
	{
		MemoryContextSwitchTo(h->rows_cx);
		if (h->nrows == *cap)
			h->row = repalloc(h->row, (*cap *= 2) * sizeof(HashRow));
		HashRow *saved = &h->row[h->nrows++];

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
}

TwoHash *
sift_two_hash_new(List *spine, PlanState *ps, ExprContext *econtext, MemoryContext cx)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	TwoHash    *h = palloc0(sizeof(TwoHash));
	int			cap = 64;
	uint32		nb = 1;

	const uint64 budget = (uint64) work_mem * 1024;

	h->left = linitial_int(linitial(spine)) != 0;
	h->cx = cx;
	h->rows_cx = sift_mem_allocset_create(cx, "sift spine rows");
	h->eval_cx = AllocSetContextCreate(cx, "sift spine keys", ALLOCSET_SMALL_SIZES);
	h->probe_cx = AllocSetContextCreate(cx, "sift spine probe", ALLOCSET_SMALL_SIZES);
	h->econtext = econtext;
	init_keys(h, lsecond(spine), lthird(spine), linitial(lfourth(spine)), lsecond(lfourth(spine)), lthird(lfourth(spine)));
	h->match = ExecInitQual(linitial(list_nth(spine, 4)), NULL);
	h->slot = MakeSingleTupleTableSlot(ExecGetResultType(ps), &TTSOpsMinimalTuple);
	h->keys = palloc0(h->nkeys * sizeof(Datum));
	h->key_nulls = palloc(h->nkeys * sizeof(bool));
	h->row = MemoryContextAlloc(h->rows_cx, cap * sizeof(HashRow));
	MemoryContextSwitchTo(old);
	for (TupleTableSlot *s = ExecProcNode(ps); !TupIsNull(s); s = ExecProcNode(ps))
	{
		CHECK_FOR_INTERRUPTS();
		add_row(h, s, &cap, budget);
	}
	if (h->spill != NULL)
	{
		if (h->left)
		{
			h->offset = MemoryContextAllocZero(cx, (h->nparts + 1) * sizeof(uint64));
			for (uint32 p = 0; p < h->nparts; p++)
				h->offset[p + 1] = h->offset[p] + sift_spill_part_records(h->spill, p);
		}
		return h;
	}
	MemoryContextSwitchTo(cx);
	while (nb < (uint32) h->nrows * 2)
		nb <<= 1;
	h->mask = nb - 1;
	h->bucket = palloc(nb * sizeof(int));
	memset(h->bucket, -1, nb * sizeof(int));
	for (int i = 0; i < h->nrows; i++)
	{
		h->row[i].next = h->bucket[h->row[i].hash & h->mask];
		h->bucket[h->row[i].hash & h->mask] = i;
	}
	h->at = -1;
	MemoryContextSwitchTo(old);
	return h;
}

bool
sift_two_hash_left(const TwoHash *h)
{
	return h->left;
}

void
sift_two_hash_probe(TwoHash *h, TupleTableSlot *cell)
{
	MemoryContext old;

	MemoryContextReset(h->probe_cx);
	old = MemoryContextSwitchTo(h->probe_cx);
	h->econtext->ecxt_scantuple = cell;
	h->probe_hash = keys_hash(h, h->cell_key, h->cell_hash, h->probe, h->probe_null);
	MemoryContextSwitchTo(old);
	if (h->spill == NULL)
		h->at = h->nrows == 0 ? -1 : h->bucket[h->probe_hash & h->mask];
	else
	{
		h->part = h->probe_hash & (h->nparts - 1);
		h->ord = h->left ? h->offset[h->part] : 0;
		sift_spill_rewind(h->spill, h->part);
	}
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
spill_next(TwoHash *h, uint64 *hash)
{
	MemoryContext old = MemoryContextSwitchTo(h->cx);
	uint32 len;
	const bool found = sift_spill_get(h->spill, h->part, hash, &h->buf, &h->buf_cap, &len);

	MemoryContextSwitchTo(old);
	return found;
}

static TupleTableSlot *
matching_spilled(TwoHash *h)
{
	uint64		hash;

	while (spill_next(h, &hash))
	{
		const uint64 ord = h->ord++;
		const MinimalTuple tuple = (MinimalTuple) h->buf;
		char	   *at = (char *) h->buf + tuple->t_len;
		HashRow		row = {.hash = (uint32) hash, .key = h->keys, .isnull = h->key_nulls};
		MemoryContext old;
		bool		matched;

		if (hash != h->probe_hash)
			continue;
		old = MemoryContextSwitchTo(h->eval_cx);
		for (int k = 0; k < h->nkeys; k++)
			row.key[k] = datumRestore(&at, &row.isnull[k]);
		matched = row_equals(h, &row);
		if (matched)
		{
			h->econtext->ecxt_outertuple = ExecStoreMinimalTuple(tuple, h->slot, false);
			matched = ExecQual(h->match, h->econtext);
			ResetExprContext(h->econtext);
		}
		MemoryContextSwitchTo(old);
		MemoryContextReset(h->eval_cx);
		if (matched)
		{
			if (h->left)
			{
				if (h->matched == NULL)
					h->matched = sift_gj_bits_open(h->cx);
				sift_gj_bits_set(h->matched, ord);
			}
			return h->slot;
		}
	}
	return NULL;
}

TupleTableSlot *
sift_two_hash_next(TwoHash *h)
{
	if (h->spill != NULL)
		return matching_spilled(h);
	while (h->at >= 0)
	{
		HashRow    *r = &h->row[h->at];

		h->at = r->next;
		if (!row_equals(h, r))
			continue;
		h->econtext->ecxt_outertuple = ExecStoreMinimalTuple(r->tuple, h->slot, false);
		const bool match = ExecQual(h->match, h->econtext);

		ResetExprContext(h->econtext);
		if (!match)
			continue;
		r->matched = true;
		return h->slot;
	}
	return NULL;
}

static TupleTableSlot *
unmatched_spilled(TwoHash *h)
{
	uint64 hash;

	if (!h->unmatched_scan)
	{
		h->unmatched_scan = true;
		h->part = 0;
		h->ord = 0;
		sift_spill_rewind(h->spill, h->part);
	}
	while (h->part < h->nparts)
	{
		while (spill_next(h, &hash))
		{
			const uint64 ord = h->ord++;

			if (h->matched == NULL || !sift_gj_bits_get(h->matched, ord))
				return ExecStoreMinimalTuple((MinimalTuple) h->buf, h->slot, false);
		}
		if (++h->part < h->nparts)
			sift_spill_rewind(h->spill, h->part);
	}
	return NULL;
}

TupleTableSlot *
sift_two_hash_unmatched(TwoHash *h)
{
	if (h->spill != NULL)
		return unmatched_spilled(h);
	for (h->at++; h->at < h->nrows; h->at++)
		if (!h->row[h->at].matched)
			return ExecStoreMinimalTuple(h->row[h->at].tuple, h->slot, false);
	return NULL;
}

void
sift_two_hash_close(TwoHash *h)
{
	ExecDropSingleTupleTableSlot(h->slot);
	FreeExprContext(h->econtext, true);
	if (h->matched != NULL)
		sift_gj_bits_close(h->matched);
	if (h->spill != NULL)
		sift_spill_free(h->spill);
	MemoryContextDelete(h->rows_cx);
	MemoryContextDelete(h->eval_cx);
	MemoryContextDelete(h->probe_cx);
}
