/*
 * agg/order/rank.c - Sift Sort: hybrid direct scalar + value-rank LSD radix sort + tie-group tail sort
 *
 * Keys whose comparator is an integer/unsigned datum comparator (int4, date, int8, timestamp, oid) are stored directly as order-preserving unsigned bits in columnar arrays
 * without hash-interning. Low-cardinality keys of other types are hash-interned by bytes and mapped to distinct-value ranks. Any high-cardinality ranked key is individually
 * demoted to RK_RAW without aborting prefix keys; only if key[0] becomes RK_RAW (or rows exceed work_mem) does the node hand off to SiftBlockSort.
 */
/* check-memory: allow-allocs a rank sort keeps distinct key ranks up to work_mem, then streams into SiftBlockSort */
#include "postgres.h"

#include "common/hashfn.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/extensible.h"
#include "nodes/nodeFuncs.h"
#include "parser/parsetree.h"
#include "port/pg_bitutils.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/ruleutils.h"
#include "utils/sortsupport.h"

#include "agg/order/bsort.h"
#include "agg/order/order.h"
#include "agg/order/rank_int.h"
#include "agg/cscan.h"
#include "agg/rescan.h"
#include "core/cmp.h"
#include "core/host.h"
#include "core/memtrack.h"
#include "core/reads.h"

typedef struct IdVal
{
	uint32		id;
	Datum		val;
} IdVal;

#define PACKED_LESS(x, y) ((x)->key != (y)->key ? (x)->key < (y)->key : (x)->row < (y)->row)
SIFT_DEFINE_SORT(packed_cmp, PackedRow, PACKED_LESS)

static void *
packed_copy(size_t bytes)
{
	return bytes <= MaxAllocSize ? palloc_extended(bytes, MCXT_ALLOC_NO_OOM) : NULL;
}

/* the rows come in the order of their number, which the radix sort keeps among equal keys; the unsigned key is moved to the signed order the sort works in */
#define PACKED_KEY(x) ((int64) ((x)->key ^ UINT64CONST(0x8000000000000000)))
#define PACKED_ZERO(x) ((int64) 0)
#define PACKED_ROW(x) ((x)->row)
SIFT_DEFINE_RADIX_SORT(packed_sort, PackedRow, PACKED_KEY, PACKED_ZERO, PACKED_ROW, packed_copy, pfree, packed_cmp)

/* ---- the keys: direct scalar bits or distinct values by their bytes ---- */

static inline Datum
rank_mask(const RankKey *k, Datum d)
{
	return rank_mask_bits(k, d);
}

static void
rank_key_init(RankExec *ex, RankKey *k, TupleDesc desc, AttrNumber att, Oid sortop, Oid collation, bool nulls_first)
{
	k->att = att;
	k->sortop = sortop;
	k->collation = collation;
	k->nulls_first = nulls_first;
	get_typlenbyval(TupleDescAttr(desc, att - 1)->atttypid, &k->typlen, &k->byval);
	k->ssup.ssup_cxt = ex->pcxt;
	k->ssup.ssup_collation = collation;
	k->ssup.ssup_nulls_first = nulls_first;
	PrepareSortSupportFromOrderingOp(sortop, &k->ssup);
	if (k->byval && k->ssup.comparator == ssup_datum_int32_cmp)
		k->init_kind = RK_DIRECT_I32;
	else if (k->byval && k->ssup.comparator == ssup_datum_signed_cmp)
		k->init_kind = RK_DIRECT_I64;
	else if (k->byval && k->ssup.comparator == ssup_datum_unsigned_cmp)
		k->init_kind = RK_DIRECT_U64;
	else
		k->init_kind = RK_RANKED;
	k->kind = k->init_kind;
}

static void
rank_key_reset(RankKey *k)
{
	if (k->valcxt)
	{
		MemoryContextDelete(k->valcxt);
		k->valcxt = NULL;
	}
	k->kind = k->init_kind;
	k->slot = NULL;
	k->val = NULL;
	k->hash = NULL;
	k->ids = NULL;
	k->u32 = NULL;
	k->u64 = NULL;
	k->nullbits = NULL;
	k->nd = 0;
	k->cap = 0;
	k->mask = 0;
	k->min_u = 0;
	k->max_u = 0;
	k->has_null = false;
	k->has_val = false;
	k->row_bytes = 0;
	k->hash_bytes = 0;
}

static bool
rank_same(const RankKey *k, Datum a, Datum b)
{
	if (k->byval)
		return a == b;
	if (k->typlen != -1)
		return memcmp(DatumGetPointer(a), DatumGetPointer(b), k->typlen) == 0;
	return rank_varlena_eq(a, b);
}

static uint32
rank_hash(const RankKey *k, Datum d)
{
	if (k->byval)
		return hash_bytes_uint32((uint32) d ^ (uint32) (d >> 32));
	if (k->typlen == -1)
		return hash_bytes((const unsigned char *) VARDATA_ANY(DatumGetPointer(d)), (int) VARSIZE_ANY_EXHDR(DatumGetPointer(d)));
	return hash_bytes((const unsigned char *) DatumGetPointer(d), k->typlen);
}

static void
rank_key_grow(RankExec *ex, RankKey *k)
{
	const uint32 ncap = k->cap ? k->cap * 2 : 64;
	const uint32 nmask = ncap * 2 - 1;
	MemoryContext old = MemoryContextSwitchTo(ex->cxt);
	uint32	   *nslot = palloc0((Size) (nmask + 1) * sizeof(uint32));
	const Size	added = (Size) (ncap - k->cap) * (sizeof(Datum) + 3 * sizeof(uint32));

	SIFT_REGROW(k->val, ncap * sizeof(Datum));
	SIFT_REGROW(k->hash, ncap * sizeof(uint32));
	for (uint32 i = 0; i < k->nd; i++)
	{
		uint32		at = k->hash[i] & nmask;

		while (nslot[at] != 0)
			at = (at + 1) & nmask;
		nslot[at] = i + 1;
	}
	if (k->slot)
		pfree(k->slot);
	k->slot = nslot;
	k->mask = nmask;
	k->hash_bytes += added;
	ex->key_bytes += added;
	k->cap = ncap;
	MemoryContextSwitchTo(old);
}

/* the id (from 1) of a value; a value met for the first time is kept */
static uint32
rank_intern(RankExec *ex, RankKey *k, Datum d)
{
	uint32		h,
				at;

	if (k->byval)
		d = rank_mask(k, d);
	else if (k->typlen == -1 && VARATT_IS_EXTENDED(DatumGetPointer(d)))
		d = PointerGetDatum(pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d)));
	h = rank_hash(k, d);
	if (k->nd * 2 >= k->cap)
		rank_key_grow(ex, k);
	for (at = h & k->mask; k->slot[at] != 0; at = (at + 1) & k->mask)
	{
		const uint32 i = k->slot[at] - 1;

		if (k->hash[i] == h && rank_same(k, k->val[i], d))
			return i + 1;
	}
	if (!k->byval)
	{
		const Size	len = k->typlen == -1 ? VARSIZE_ANY(DatumGetPointer(d)) : (Size) k->typlen;
		void	   *copy;

		if (k->valcxt == NULL)
			k->valcxt = sift_mem_allocset_create(ex->cxt, "sift rank key");
		copy = MemoryContextAlloc(k->valcxt, len);
		memcpy(copy, DatumGetPointer(d), len);
		d = PointerGetDatum(copy);
		k->hash_bytes += MAXALIGN(len);
		ex->key_bytes += MAXALIGN(len);
	}
	k->val[k->nd] = d;
	k->hash[k->nd] = h;
	k->slot[at] = ++k->nd;
	return k->nd;
}

static int
idval_cmp(const void *a, const void *b, void *arg)
{
	return ApplySortComparator(((const IdVal *) a)->val, false, ((const IdVal *) b)->val, false, (SortSupport) arg);
}

/* the rank of each id: the distinct values sorted by the comparator of the key, values it calls equal one rank, NULL before them or after */
static uint32 *
rank_of(RankExec *ex, RankKey *k, uint32 *max_rank)
{
	MemoryContext old;
	IdVal	   *vals;
	uint32	   *rank;
	uint32		r = 0;

	if (k->nd == 0)
	{
		*max_rank = 0;
		return NULL;
	}
	old = MemoryContextSwitchTo(ex->rowcxt);
	vals = palloc((Size) k->nd * sizeof(IdVal));
	for (uint32 i = 0; i < k->nd; i++)
		vals[i] = (IdVal) {i + 1, k->val[i]};
	qsort_arg(vals, k->nd, sizeof(IdVal), idval_cmp, &k->ssup);
	rank = MemoryContextAllocZero(ex->cxt, ((Size) k->nd + 1) * sizeof(uint32));
	for (uint32 i = 0; i < k->nd; i++)
	{
		if (i == 0 || ApplySortComparator(vals[i - 1].val, false, vals[i].val, false, &k->ssup) != 0)
			r++;
		rank[vals[i].id] = r;
	}
	rank[0] = k->nulls_first ? 0 : r + 1;
	MemoryContextSwitchTo(old);
	MemoryContextReset(ex->rowcxt);
	*max_rank = r;
	return rank;
}

static inline void
pack64_push(uint64 *k, int bits, uint64 val)
{
	if (bits == 0)
		return;
	if (bits == 64)
		*k = val;
	else
		*k = (*k << bits) | val;
}

static void
rank_sort(RankExec *ex)
{
	MemoryContext old = MemoryContextSwitchTo(ex->cxt);
	const uint32 n = (uint32) ex->nrows;
	KeyPackMeta meta[RANK_MAX_KEYS] = {{0}};
	int			p = 0;
	int			prefix_bits = 0;
	PackedRow  *pk = NULL;
	PackedRow128 *pk128 = NULL;

	while (p < ex->nkeys && ex->key[p].kind != RK_RAW)
		p++;
	ex->prefix_keys = p;
	ex->ntie_groups = 0;

	/* compute ranks for every remaining RK_RANKED key (including keys after an RK_RAW key) and remap ids in place */
	for (int i = 0; i < ex->nkeys; i++)
	{
		RankKey    *k = &ex->key[i];
		uint32		max_rank = 0;
		uint32	   *rank;

		if (k->kind != RK_RANKED)
			continue;
		rank = rank_of(ex, k, &max_rank);
		if (rank != NULL)
		{
			for (uint32 r = 0; r < n; r++)
			{
				CHECK_FOR_INTERRUPTS();
				k->ids[r] = rank[k->ids[r]];
			}
			pfree(rank);
		}
		rank_free_hash(ex, k);

		if (i < p)
		{
			uint32		min_r = 0,
						max_r = 0,
						span;

			if (max_rank > 0)
			{
				min_r = (k->has_null && k->nulls_first) ? 0 : 1;
				max_r = (k->has_null && !k->nulls_first) ? max_rank + 1 : max_rank;
			}
			span = max_r - min_r;
			meta[i].kind = RK_RANKED;
			meta[i].min_r = min_r;
			meta[i].val_bits = span == 0 ? 0 : pg_leftmost_one_pos32(span) + 1;
			meta[i].ids = k->ids;
			prefix_bits += meta[i].val_bits;
		}
	}

	for (int i = 0; i < p; i++)
	{
		const RankKey *k = &ex->key[i];

		if (k->kind == RK_RANKED)
			continue;
		meta[i].kind = k->kind;
		meta[i].has_null = k->has_null;
		meta[i].nulls_first = k->nulls_first;
		meta[i].min_u = k->min_u;
		meta[i].u32 = k->u32;
		meta[i].u64 = k->u64;
		meta[i].nullbits = k->nullbits;
		if (k->has_val)
		{
			const uint64 range = k->max_u - k->min_u;

			meta[i].null_bits = k->has_null ? 1 : 0;
			meta[i].val_bits = range == 0 ? 0 : pg_leftmost_one_pos64(range) + 1;
			prefix_bits += meta[i].null_bits + meta[i].val_bits;
		}
	}

	ex->perm = palloc((Size) n * sizeof(uint32));
	if (prefix_bits <= 64)
	{
		pk = palloc((Size) n * sizeof(PackedRow));
		for (uint32 r = 0; r < n; r++)
		{
			uint64		key = 0;

			CHECK_FOR_INTERRUPTS();
			for (int o = 0; o < p; o++)
			{
				uint64		nb = 0,
							v = rank_meta_val(&meta[o], r, &nb);

				pack64_push(&key, meta[o].null_bits, nb);
				pack64_push(&key, meta[o].val_bits, v);
			}
			pk[r] = (PackedRow) {key, r};
		}
		packed_sort(pk, n);
		for (uint32 i = 0; i < n; i++)
			ex->perm[i] = pk[i].row;
	}
	else if (prefix_bits <= 128)
		pk128 = rank_sort_pack128(ex, p, meta);
	else
		rank_prefix_sort(ex, p);

	if (p < ex->nkeys)
		rank_tie_sort(ex, p, pk, pk128);

	if (pk)
		pfree(pk);
	if (pk128)
		pfree(pk128);
	for (int i = 0; i < ex->nkeys; i++)
	{
		RankKey    *k = &ex->key[i];

		RANK_FREE(k->ids);
		RANK_FREE(k->u32);
		RANK_FREE(k->u64);
		RANK_FREE(k->nullbits);
		ex->bytes -= k->row_bytes;
		k->row_bytes = 0;
	}
	MemoryContextSwitchTo(old);
	ex->mem = ex->bytes + ex->key_bytes + (Size) n * sizeof(uint32);
	ex->current = 0;
	ex->eof = false;
}

/* ---- the rows ---- */

static void
rank_free(RankExec *ex)
{
	for (int i = 0; i < ex->nkeys; i++)
		rank_key_reset(&ex->key[i]);
	if (ex->tupcxt)
		MemoryContextReset(ex->tupcxt);
	MemoryContextReset(ex->cxt);
	ex->tup = NULL;
	ex->perm = NULL;
	ex->nrows = 0;
	ex->cap = 0;
	ex->bytes = 0;
	ex->key_bytes = 0;
	ex->prefix_keys = 0;
	ex->ntie_groups = 0;
}

static void
rank_to_bsort(RankExec *ex, const char *why)
{
	TupleTableSlot *slot = ex->css.ss.ss_ScanTupleSlot;
	AttrNumber *att = MemoryContextAlloc(ex->cxt, ex->nkeys * sizeof(AttrNumber));
	Oid		   *op = MemoryContextAlloc(ex->cxt, ex->nkeys * sizeof(Oid));
	Oid		   *coll = MemoryContextAlloc(ex->cxt, ex->nkeys * sizeof(Oid));
	bool	   *nf = MemoryContextAlloc(ex->cxt, ex->nkeys * sizeof(bool));
	MemoryContext old = MemoryContextSwitchTo(ex->pcxt);

	for (int i = 0; i < ex->nkeys; i++)
	{
		att[i] = ex->key[i].att;
		op[i] = ex->key[i].sortop;
		coll[i] = ex->key[i].collation;
		nf[i] = ex->key[i].nulls_first;
	}
	ex->ts = sift_bsort_begin_tuple(ex->pcxt, slot->tts_tupleDescriptor, ex->nkeys, att, op, coll, nf,
									(uint64) work_mem * 1024, -1, ex->random);
	MemoryContextSwitchTo(old);
	ex->why = why;
	for (uint64 i = 0; i < ex->nrows; i++)
	{
		ExecStoreMinimalTuple(ex->tup[i], slot, false);
		sift_bsort_put_slot(ex->ts, slot);
	}
	ExecClearTuple(slot);
	rank_free(ex);
}

/* one row of the child kept with direct scalar bits or the interned ids of its keys */
static void
rank_put(RankExec *ex, TupleTableSlot *in, uint64 max_rows)
{
	MemoryContext old = MemoryContextSwitchTo(ex->cxt);
	MinimalTuple tup;

	if (ex->nrows == ex->cap)
	{
		const uint64 old_cap = ex->cap;
		const uint64 ncap = Min(max_rows, old_cap ? old_cap * 2 : 1024);
		const Size	delta_rows = (Size) (ncap - old_cap);

		SIFT_REGROW(ex->tup, (Size) ncap * sizeof(MinimalTuple));
		ex->bytes += delta_rows * sizeof(MinimalTuple);
		for (int i = 0; i < ex->nkeys; i++)
		{
			RankKey    *k = &ex->key[i];

			if (k->kind == RK_RANKED)
			{
				SIFT_REGROW(k->ids, (Size) ncap * sizeof(uint32));
				k->row_bytes += delta_rows * sizeof(uint32);
				ex->bytes += delta_rows * sizeof(uint32);
			}
			else if (k->kind == RK_DIRECT_I32)
			{
				SIFT_REGROW(k->u32, (Size) ncap * sizeof(uint32));
				k->row_bytes += delta_rows * sizeof(uint32);
				ex->bytes += delta_rows * sizeof(uint32);
			}
			else if (k->kind == RK_DIRECT_I64 || k->kind == RK_DIRECT_U64)
			{
				SIFT_REGROW(k->u64, (Size) ncap * sizeof(uint64));
				k->row_bytes += delta_rows * sizeof(uint64);
				ex->bytes += delta_rows * sizeof(uint64);
			}
			if (k->nullbits != NULL)
			{
				const uint64 old_w = (old_cap + 63) / 64;
				const uint64 new_w = (ncap + 63) / 64;

				if (new_w > old_w)
				{
					SIFT_REGROW(k->nullbits, (Size) new_w * sizeof(uint64));
					memset(k->nullbits + old_w, 0, (Size) (new_w - old_w) * sizeof(uint64));
					k->row_bytes += (Size) (new_w - old_w) * sizeof(uint64);
					ex->bytes += (Size) (new_w - old_w) * sizeof(uint64);
				}
			}
		}
		ex->cap = ncap;
	}
	MemoryContextSwitchTo(ex->tupcxt);
	tup = ExecCopySlotMinimalTuple(in);
	ex->tup[ex->nrows] = tup;
	ex->bytes += MAXALIGN(tup->t_len);
	MemoryContextSwitchTo(ex->rowcxt);
	for (int i = 0; i < ex->nkeys; i++)
	{
		RankKey    *k = &ex->key[i];
		const bool	isnull = in->tts_isnull[k->att - 1];
		const Datum d = in->tts_values[k->att - 1];

		if (k->kind == RK_RANKED)
		{
			if (isnull)
			{
				k->has_null = true;
				k->ids[ex->nrows] = 0;
			}
			else
				k->ids[ex->nrows] = rank_intern(ex, k, d);
		}
		else if (k->kind != RK_RAW)
			rank_direct_put(ex, k, ex->nrows, d, isnull);
	}
	ex->nrows++;
	MemoryContextSwitchTo(old);
	MemoryContextReset(ex->rowcxt);
}

static bool
rank_is_sorted(const RankExec *ex)
{
	for (int k = 0; k < ex->nkeys; k++)
		if (ex->key[k].kind == RK_RAW)
			return false;
	for (uint32 r = 1; r < ex->nrows; r++)
	{
		for (int i = 0; i < ex->nkeys; i++)
		{
			const RankKey *k = &ex->key[i];
			int			c;

			if (k->kind == RK_RANKED)
			{
				const uint32 ia = k->ids[r - 1],
							ib = k->ids[r];

				if (ia == ib)
					continue;
				if (ia == 0)
					c = k->nulls_first ? -1 : 1;
				else if (ib == 0)
					c = k->nulls_first ? 1 : -1;
				else
					c = ApplySortComparator(k->val[ia - 1], false, k->val[ib - 1], false, (SortSupport) &k->ssup);
			}
			else
				c = rank_cmp_direct(k, r - 1, r);
			if (c < 0)
				break;
			if (c > 0)
				return false;
		}
	}
	return true;
}

/* read the child, sort what it gave */
static void
rank_fill(RankExec *ex)
{
	PlanState  *child = outerPlanState(ex);
	const Size	row_width = Max(Max(sizeof(PackedRow128), sizeof(IdVal)), (Size) ex->nkeys * sizeof(uint32));
	const uint64 max_rows = MaxAllocSize / row_width - 1;
	uint64		sample = RANK_SAMPLE;
	int			maxatt = 0;

	for (int i = 0; i < ex->nkeys; i++)
		maxatt = Max(maxatt, ex->key[i].att);
	for (;;)
	{
		TupleTableSlot *in = ExecProcNode(child);

		if (TupIsNull(in))
			break;
		CHECK_FOR_INTERRUPTS();
		if (ex->ts)
		{
			sift_bsort_put_slot(ex->ts, in);
			continue;
		}
		slot_getsomeattrs(in, maxatt);
		rank_put(ex, in, max_rows);
		if (ex->bytes + ex->key_bytes > (Size) work_mem * 1024L || ex->nrows >= max_rows)
			rank_to_bsort(ex, "memory");
		else if (ex->nrows == sample)
		{
			rank_demote_varied(ex);
			if (ex->key[0].kind == RK_RAW)
				rank_to_bsort(ex, "distinct values");
			sample *= 2;
		}
	}
	if (ex->ts)
		sift_bsort_finish(ex->ts);
	else if (ex->nrows <= 1)
	{
		if (ex->nrows == 1)
		{
			ex->perm = MemoryContextAlloc(ex->cxt, sizeof(uint32));
			ex->perm[0] = 0;
		}
		ex->prefix_keys = ex->nkeys;
		ex->ntie_groups = 0;
		ex->mem = ex->bytes + ex->key_bytes + (ex->nrows ? sizeof(uint32) : 0);
		ex->current = 0;
		ex->eof = false;
	}
	else if (rank_is_sorted(ex))
	{
		ex->perm = MemoryContextAlloc(ex->cxt, ex->nrows * sizeof(uint32));
		for (uint32 i = 0; i < ex->nrows; i++)
			ex->perm[i] = i;
		ex->prefix_keys = ex->nkeys;
		ex->ntie_groups = 0;
		ex->mem = ex->bytes + ex->key_bytes + (Size) ex->nrows * sizeof(uint32);
		ex->current = 0;
		ex->eof = false;
		SIFT_PREAGG_RSTAT(rank_sort_skips);
	}
	else
	{
		rank_demote_varied(ex);
		if (ex->key[0].kind == RK_RAW)
		{
			rank_to_bsort(ex, "distinct values");
			sift_bsort_finish(ex->ts);
		}
		else
			rank_sort(ex);
	}
	ex->done = true;
}

static TupleTableSlot *
rank_exec(CustomScanState *node)
{
	RankExec   *ex = (RankExec *) node;
	TupleTableSlot *slot = node->ss.ss_ScanTupleSlot;
	const bool	forward = ScanDirectionIsForward(node->ss.ps.state->es_direction);

	if (!ex->done)
		rank_fill(ex);
	if (ex->ts)
	{
		(void) sift_bsort_get_slot(ex->ts, forward, slot);
		return slot;
	}
	ExecClearTuple(slot);
	/* what tuplesort does at the ends: backward after the last row gives the last, else the one before the last given */
	if (forward)
	{
		if (ex->current >= ex->nrows)
		{
			ex->eof = true;
			return slot;
		}
		if (ex->current + RANK_AHEAD < ex->nrows)
			__builtin_prefetch(ex->tup[ex->perm[ex->current + RANK_AHEAD]]);
		ExecStoreMinimalTuple(ex->tup[ex->perm[ex->current++]], slot, false);
		return slot;
	}
	if (ex->current == 0)
		return slot;
	if (ex->eof)
		ex->eof = false;
	else if (--ex->current == 0)
		return slot;
	ExecStoreMinimalTuple(ex->tup[ex->perm[ex->current - 1]], slot, false);
	return slot;
}

static void
rank_begin(CustomScanState *node, EState *estate, int eflags)
{
	RankExec   *ex = (RankExec *) node;
	CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	TupleDesc	desc = node->ss.ss_ScanTupleSlot->tts_tupleDescriptor;
	List	   *att = linitial(cs->custom_private),
			   *op = lsecond(cs->custom_private),
			   *coll = lthird(cs->custom_private),
			   *nf = lfourth(cs->custom_private);

	ex->pcxt = CurrentMemoryContext;
	/* MEM[MEM-AGG-25]: the rows of a rank sort and the distinct values of its keys, up to work_mem (then a tuplesort takes them) */
	ex->cxt = sift_mem_allocset_create(ex->pcxt, "sift rank sort");
	ex->tupcxt = BumpContextCreate(ex->pcxt, "sift rank sort tuples",
								   ALLOCSET_DEFAULT_MINSIZE, SIFT_MEM_INIT_BLOCK, SIFT_MEM_MAX_BLOCK);
	ex->rowcxt = AllocSetContextCreate(ex->pcxt, "sift rank sort row", ALLOCSET_SMALL_SIZES);
	ex->nkeys = list_length(att);
	ex->key = palloc0(ex->nkeys * sizeof(RankKey));
	ex->random = (eflags & (EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK)) != 0;
	/* the child is read once, forward, whatever the parent asks of the node */
	outerPlanState(node) = ExecInitNode(outerPlan(cs), estate, eflags & ~(EXEC_FLAG_REWIND | EXEC_FLAG_BACKWARD | EXEC_FLAG_MARK));
	for (int i = 0; i < ex->nkeys; i++)
		rank_key_init(ex, &ex->key[i], desc, (AttrNumber) list_nth_int(att, i), list_nth_oid(op, i), list_nth_oid(coll, i), list_nth_int(nf, i) != 0);
}

static void
rank_end(CustomScanState *node)
{
	RankExec   *ex = (RankExec *) node;

	if (ex->ts)
		sift_bsort_end(ex->ts);
	ExecEndNode(outerPlanState(node));
	MemoryContextDelete(ex->cxt);
	MemoryContextDelete(ex->tupcxt);
	MemoryContextDelete(ex->rowcxt);
}

static void
rank_rescan(CustomScanState *node)
{
	RankExec   *ex = (RankExec *) node;
	PlanState  *child = outerPlanState(node);

	/* the slot may hold a row of the sort, which ends below */
	ExecScanReScan(&node->ss);
	/* the same rows, again: only a sort that can go back to the start can, and only when the child's rows are the same */
	if (ex->done && ex->random && child->chgParam == NULL && !bms_overlap(node->ss.ps.chgParam, child->plan->allParam))
	{
		if (ex->ts)
			sift_bsort_rescan(ex->ts);
		ex->current = 0;
		ex->eof = false;
		return;
	}
	if (ex->ts)
		sift_bsort_end(ex->ts);
	ex->ts = NULL;
	rank_free(ex);
	ex->done = false;
	ex->why = NULL;
	ex->mem = 0;
	sift_agg_rescan_child(&node->ss.ps, child);
}

static void
rank_mark(CustomScanState *node)
{
	RankExec   *ex = (RankExec *) node;

	if (ex->ts)
		sift_bsort_mark(ex->ts);
	ex->mark = ex->current;
	ex->mark_eof = ex->eof;
}

static void
rank_restore(CustomScanState *node)
{
	RankExec   *ex = (RankExec *) node;

	if (ex->ts)
		sift_bsort_restore(ex->ts);
	ex->current = ex->mark;
	ex->eof = ex->mark_eof;
}

static void
rank_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	RankExec   *ex = (RankExec *) node;
	CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	Plan	   *child = outerPlan(cs);
	List	   *att = linitial(cs->custom_private),
			   *coll = lthird(cs->custom_private),
			   *nf = lfourth(cs->custom_private);
	List	   *context = set_deparse_context_plan(es->deparse_cxt, child, lcons(cs, ancestors));
	const bool	useprefix = list_length(es->rtable) > 1 || es->verbose;
	List	   *keys = NIL;
	StringInfoData buf;

	for (int i = 0; i < list_length(att); i++)
	{
		const TargetEntry *tle = get_tle_by_resno(child->targetlist, list_nth_int(att, i));

		initStringInfo(&buf);
		appendStringInfoString(&buf, deparse_expression((Node *) tle->expr, context, useprefix, true));
		if (OidIsValid(list_nth_oid(coll, i)) && list_nth_oid(coll, i) != exprCollation((Node *) tle->expr))
			appendStringInfo(&buf, " COLLATE %s", generate_collation_name(list_nth_oid(coll, i)));
		if (ex->key[i].ssup.ssup_reverse)
			appendStringInfoString(&buf, " DESC");
		if ((list_nth_int(nf, i) != 0) != ex->key[i].ssup.ssup_reverse)
			appendStringInfoString(&buf, list_nth_int(nf, i) != 0 ? " NULLS FIRST" : " NULLS LAST");
		keys = lappend(keys, buf.data);
	}
	ExplainPropertyList("Sort Key", keys, es);
	if (!es->analyze || !ex->done)
		return;
	if (ex->ts)
	{
		ExplainPropertyText("Sort Method", sift_bsort_spilled(ex->ts) ? "External block sort" : "Block sort", es);
		ExplainPropertyText("Sort Fallback", ex->why, es);
		ExplainPropertyUInteger("Sort Spill Bytes", NULL, sift_bsort_spilled_bytes(ex->ts), es);
		return;
	}
	if (ex->prefix_keys < ex->nkeys)
	{
		ExplainPropertyText("Sort Method", "Value ranks (prefix)", es);
		ExplainPropertyInteger("Prefix Sort Keys", NULL, ex->prefix_keys, es);
		ExplainPropertyUInteger("Tie Groups", NULL, ex->ntie_groups, es);
	}
	else
		ExplainPropertyText("Sort Method", "Value ranks", es);
	if (es->format == EXPLAIN_FORMAT_TEXT)
	{
		initStringInfo(&buf);
		for (int i = 0; i < ex->nkeys; i++)
		{
			const RankKey *k = &ex->key[i];

			if (k->kind == RK_RANKED)
				appendStringInfo(&buf, "%s%u", i ? ", " : "", k->nd);
			else if (k->kind == RK_RAW)
				appendStringInfo(&buf, "%sraw", i ? ", " : "");
			else
				appendStringInfo(&buf, "%sdirect", i ? ", " : "");
		}
		ExplainPropertyText("Distinct Values Per Sort Key", buf.data, es);
	}
	else
	{
		ExplainOpenGroup("Distinct Values Per Sort Key", "Distinct Values Per Sort Key", true, es);
		for (int i = 0; i < ex->nkeys; i++)
		{
			const RankKey *k = &ex->key[i];
			char	   *label = psprintf("Key %d", i + 1);

			if (k->kind == RK_RANKED)
				ExplainPropertyUInteger(label, NULL, k->nd, es);
			else if (k->kind == RK_RAW)
				ExplainPropertyText(label, "raw", es);
			else
				ExplainPropertyText(label, "direct", es);
		}
		ExplainCloseGroup("Distinct Values Per Sort Key", "Distinct Values Per Sort Key", true, es);
	}
	ExplainPropertyInteger("Sort Memory", "kB", (int64) ((ex->mem + 1023) / 1024), es);
}

static const CustomExecMethods rank_exec_methods = {
	.CustomName = "Sift Sort",
	.BeginCustomScan = rank_begin,
	.ExecCustomScan = rank_exec,
	.EndCustomScan = rank_end,
	.ReScanCustomScan = rank_rescan,
	.MarkPosCustomScan = rank_mark,
	.RestrPosCustomScan = rank_restore,
	.ExplainCustomScan = rank_explain,
};

SIFT_CSCAN_CREATE_STATE(rank_create_state, RankExec, rank_exec_methods, &TTSOpsMinimalTuple)

const CustomScanMethods sift_agg_rank_plan_methods = {"Sift Sort", rank_create_state};
