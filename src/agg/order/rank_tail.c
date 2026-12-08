/*
 * agg/order/rank_tail.c - direct scalar encoding, key demotion, 128-bit LSD radix sort, and Phase 2 tie-group tail sort
 */
/* check-memory: allow-allocs rank_fill bounds nrows by the maximum allocation size and bytes + key_bytes <= work_mem */
#include "postgres.h"

#include "access/detoast.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "utils/memutils.h"
#include "utils/sortsupport.h"

#include "agg/order/rank_int.h"
#include "core/cmp.h"
#include "core/host.h"
#include "core/memtrack.h"

#define PACKED128_LESS(x, y) ((x)->hi != (y)->hi ? (x)->hi < (y)->hi : (x)->lo != (y)->lo ? (x)->lo < (y)->lo : (x)->row < (y)->row)
SIFT_DEFINE_SORT(packed128_cmp, PackedRow128, PACKED128_LESS)

static void *
packed128_copy(size_t bytes)
{
	return bytes <= MaxAllocSize ? palloc_extended(bytes, MCXT_ALLOC_NO_OOM) : NULL;
}

#define PACKED128_HI(x) ((int64) ((x)->hi ^ UINT64CONST(0x8000000000000000)))
#define PACKED128_LO(x) ((int64) ((x)->lo ^ UINT64CONST(0x8000000000000000)))
#define PACKED128_ROW(x) ((x)->row)
SIFT_DEFINE_RADIX_SORT(packed_sort128, PackedRow128, PACKED128_HI, PACKED128_LO, PACKED128_ROW, packed128_copy, pfree, packed128_cmp)

typedef struct TailRow
{
	uint32		row;
	Datum		val;
	bool		isnull;
} TailRow;

typedef struct TailCtx
{
	RankExec   *ex;
	int			p;
	TupleTableSlot *slot_a;
	TupleTableSlot *slot_b;
	uint32		cmp_count;
	uint32		prefix_cmp_count;
	bool		kp_pre;
} TailCtx;

void
rank_direct_put(RankExec *ex, RankKey *k, uint64 row, Datum d, bool isnull)
{
	uint64		u;

	if (isnull)
	{
		k->has_null = true;
		if (k->nullbits == NULL)
		{
			const uint64 words = (ex->cap + 63) / 64;
			const Size	sz = (Size) words * sizeof(uint64);

			k->nullbits = MemoryContextAllocZero(ex->cxt, sz);
			k->row_bytes += sz;
			ex->bytes += sz;
		}
		k->nullbits[row >> 6] |= UINT64CONST(1) << (row & 63);
		if (k->kind == RK_DIRECT_I32)
			k->u32[row] = 0;
		else
			k->u64[row] = 0;
		return;
	}
	if (k->kind == RK_DIRECT_I32)
	{
		uint32		v = (uint32) DatumGetInt32(d) ^ 0x80000000U;

		if (k->ssup.ssup_reverse)
			v = ~v;
		k->u32[row] = v;
		u = (uint64) v;
	}
	else if (k->kind == RK_DIRECT_I64)
	{
		u = (uint64) DatumGetInt64(d) ^ UINT64CONST(0x8000000000000000);
		if (k->ssup.ssup_reverse)
			u = ~u;
		k->u64[row] = u;
	}
	else
	{
		u = (uint64) rank_mask_bits(k, d);
		if (k->ssup.ssup_reverse)
			u = ~u;
		k->u64[row] = u;
	}
	if (!k->has_val)
	{
		k->min_u = k->max_u = u;
		k->has_val = true;
	}
	else
	{
		if (u < k->min_u)
			k->min_u = u;
		if (u > k->max_u)
			k->max_u = u;
	}
}

static void
rank_demote_key(RankExec *ex, RankKey *k)
{
	if (k->ids)
	{
		pfree(k->ids);
		k->ids = NULL;
	}
	if (k->slot)
	{
		pfree(k->slot);
		k->slot = NULL;
	}
	if (k->val)
	{
		pfree(k->val);
		k->val = NULL;
	}
	if (k->hash)
	{
		pfree(k->hash);
		k->hash = NULL;
	}
	if (k->valcxt)
	{
		MemoryContextDelete(k->valcxt);
		k->valcxt = NULL;
	}
	ex->bytes -= k->row_bytes;
	ex->key_bytes -= k->hash_bytes;
	k->row_bytes = 0;
	k->hash_bytes = 0;
	k->nd = 0;
	k->cap = 0;
	k->mask = 0;
	k->has_null = false;
	k->kind = RK_RAW;
}

void
rank_demote_varied(RankExec *ex)
{
	for (int i = 0; i < ex->nkeys; i++)
	{
		RankKey    *k = &ex->key[i];
		const uint64 mult = k->typlen == -1 ? 2 : 4;

		if (k->kind == RK_RANKED && (uint64) k->nd * mult > ex->nrows)
			rank_demote_key(ex, k);
	}
}

static inline void
pack128_push(uint64 *hi, uint64 *lo, int bits, uint64 val)
{
	if (bits == 0)
		return;
	if (bits == 64)
	{
		*hi = *lo;
		*lo = val;
	}
	else
	{
		*hi = (*hi << bits) | (*lo >> (64 - bits));
		*lo = (*lo << bits) | val;
	}
}

PackedRow128 *
rank_sort_pack128(RankExec *ex, int p, const KeyPackMeta *meta)
{
	const uint32 n = (uint32) ex->nrows;
	PackedRow128 *pk128 = palloc((Size) n * sizeof(PackedRow128));

	for (uint32 r = 0; r < n; r++)
	{
		uint64		hi = 0,
					lo = 0;

		CHECK_FOR_INTERRUPTS();
		for (int o = 0; o < p; o++)
		{
			uint64		nb = 0,
						v = rank_meta_val(&meta[o], r, &nb);

			pack128_push(&hi, &lo, meta[o].null_bits, nb);
			pack128_push(&hi, &lo, meta[o].val_bits, v);
		}
		pk128[r] = (PackedRow128) {hi, lo, r};
	}
	packed_sort128(pk128, n);
	for (uint32 i = 0; i < n; i++)
		ex->perm[i] = pk128[i].row;
	return pk128;
}

static int
prefix_cmp_rows(const RankExec *ex, int p, uint32 ra, uint32 rb)
{
	for (int o = 0; o < p; o++)
	{
		const RankKey *k = &ex->key[o];

		if (k->kind == RK_RANKED)
		{
			const uint32 a = k->ids[ra],
						b = k->ids[rb];

			if (a != b)
				return a < b ? -1 : 1;
		}
		else
		{
			const int	c = rank_cmp_direct(k, ra, rb);

			if (c != 0)
				return c;
		}
	}
	return 0;
}

static int
prefix_qsort_cmp(const void *a, const void *b, void *arg)
{
	TailCtx    *ctx = arg;
	const uint32 ra = *(const uint32 *) a,
				rb = *(const uint32 *) b;
	int			c;

	if ((++ctx->prefix_cmp_count & 4095U) == 0)
		CHECK_FOR_INTERRUPTS();
	c = prefix_cmp_rows(ctx->ex, ctx->p, ra, rb);
	return c != 0 ? c : (ra > rb) - (ra < rb);
}

void
rank_prefix_sort(RankExec *ex, int p)
{
	const uint32 n = (uint32) ex->nrows;
	TailCtx		pctx = {.ex = ex, .p = p};

	for (uint32 i = 0; i < n; i++)
	{
		if ((i & 4095U) == 0)
			CHECK_FOR_INTERRUPTS();
		ex->perm[i] = i;
	}
	qsort_arg(ex->perm, n, sizeof(uint32), prefix_qsort_cmp, &pctx);
}

static int
compare_raw_key(RankExec *ex, const RankKey *k, Datum da, bool na, Datum db, bool nb)
{
	int			cmp;

	if (na != nb)
		return (na ^ k->nulls_first) ? 1 : -1;
	if (na)
		return 0;
	if (k->byval)
	{
		if (rank_mask_bits(k, da) == rank_mask_bits(k, db))
			return 0;
		return ApplySortComparator(da, false, db, false, (SortSupport) &k->ssup);
	}
	if (k->typlen != -1)
	{
		if (memcmp(DatumGetPointer(da), DatumGetPointer(db), k->typlen) == 0)
			return 0;
		return ApplySortComparator(da, false, db, false, (SortSupport) &k->ssup);
	}
	else
	{
		Datum		pa = da,
					pb = db;

		if (VARATT_IS_EXTERNAL(DatumGetPointer(pa)))
		{
			MemoryContext old = MemoryContextSwitchTo(ex->rowcxt);

			pa = PointerGetDatum(pg_detoast_datum_packed((struct varlena *) DatumGetPointer(pa)));
			MemoryContextSwitchTo(old);
		}
		if (VARATT_IS_EXTERNAL(DatumGetPointer(pb)))
		{
			MemoryContext old = MemoryContextSwitchTo(ex->rowcxt);

			pb = PointerGetDatum(pg_detoast_datum_packed((struct varlena *) DatumGetPointer(pb)));
			MemoryContextSwitchTo(old);
		}
		if (rank_varlena_eq(pa, pb))
			cmp = 0;
		else
			cmp = ApplySortComparator(pa, false, pb, false, (SortSupport) &k->ssup);
		if (DatumGetPointer(pa) != DatumGetPointer(da))
			pfree(DatumGetPointer(pa));
		if (DatumGetPointer(pb) != DatumGetPointer(db))
			pfree(DatumGetPointer(pb));
		if (MemoryContextMemAllocated(ex->rowcxt, false) > 16384)
			MemoryContextReset(ex->rowcxt);
		return cmp;
	}
}

static int
tail_row_cmp(const void *a, const void *b, void *arg)
{
	TailCtx    *ctx = arg;
	RankExec   *ex = ctx->ex;
	const TailRow *ta = a,
			   *tb = b;
	const uint32 ra = ta->row,
				rb = tb->row;
	const RankKey *kp = &ex->key[ctx->p];
	int			cmp;

	if ((++ctx->cmp_count & 1023U) == 0)
	{
		CHECK_FOR_INTERRUPTS();
		MemoryContextReset(ex->rowcxt);
	}

	if (!ctx->kp_pre)
	{
		bool		na,
					nb;
		Datum		da,
					db;

		ExecStoreMinimalTuple(ex->tup[ra], ctx->slot_a, false);
		ExecStoreMinimalTuple(ex->tup[rb], ctx->slot_b, false);
		da = slot_getattr(ctx->slot_a, kp->att, &na);
		db = slot_getattr(ctx->slot_b, kp->att, &nb);
		cmp = compare_raw_key(ex, kp, da, na, db, nb);
		if (cmp != 0)
			return cmp;
	}
	else
	{
		/* key[p] was pre-extracted and detoasted once per row in O(m) */
		if (ta->isnull != tb->isnull)
			return (ta->isnull ^ kp->nulls_first) ? 1 : -1;
		if (!ta->isnull)
		{
			if (kp->byval)
			{
				if (rank_mask_bits(kp, ta->val) != rank_mask_bits(kp, tb->val))
				{
					cmp = ApplySortComparator(ta->val, false, tb->val, false, (SortSupport) &kp->ssup);
					if (cmp != 0)
						return cmp;
				}
			}
			else if (kp->typlen != -1)
			{
				if (memcmp(DatumGetPointer(ta->val), DatumGetPointer(tb->val), kp->typlen) != 0)
				{
					cmp = ApplySortComparator(ta->val, false, tb->val, false, (SortSupport) &kp->ssup);
					if (cmp != 0)
						return cmp;
				}
			}
			else if (!rank_varlena_eq(ta->val, tb->val))
			{
				cmp = ApplySortComparator(ta->val, false, tb->val, false, (SortSupport) &kp->ssup);
				if (cmp != 0)
					return cmp;
			}
		}
	}

	for (int j = ctx->p + 1; j < ex->nkeys; j++)
	{
		const RankKey *kj = &ex->key[j];

		if (kj->kind == RK_RANKED)
		{
			const uint32 va = kj->ids[ra],
						vb = kj->ids[rb];

			if (va != vb)
				return va < vb ? -1 : 1;
		}
		else if (kj->kind != RK_RAW)
		{
			cmp = rank_cmp_direct(kj, ra, rb);
			if (cmp != 0)
				return cmp;
		}
		else
		{
			bool		na,
						nb;
			Datum		da,
						db;

			ExecStoreMinimalTuple(ex->tup[ra], ctx->slot_a, false);
			ExecStoreMinimalTuple(ex->tup[rb], ctx->slot_b, false);
			da = slot_getattr(ctx->slot_a, kj->att, &na);
			db = slot_getattr(ctx->slot_b, kj->att, &nb);
			cmp = compare_raw_key(ex, kj, da, na, db, nb);
			if (cmp != 0)
				return cmp;
		}
	}
	return (ra > rb) - (ra < rb);
}

void
rank_tie_sort(RankExec *ex, int p, const PackedRow *pk, const PackedRow128 *pk128)
{
	const uint32 n = (uint32) ex->nrows;
	const RankKey *kp = &ex->key[p];
	TupleDesc	desc = ex->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor;
	MemoryContext groupcxt = sift_mem_allocset_create(ex->cxt, "sift rank tie group");
	TailCtx		ctx = {
		.ex = ex,
		.p = p,
		.slot_a = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple),
		.slot_b = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple),
		.cmp_count = 0
	};
	TailRow    *tr = NULL;
	uint32		tr_cap = 0;
	uint32		lo = 0;
	const Size	work_bytes = (Size) work_mem * 1024L;
	const Size	used_bytes = MemoryContextMemAllocated(ex->cxt, false) +
							 MemoryContextMemAllocated(ex->tupcxt, false);
	const Size	group_budget = work_bytes > used_bytes ? work_bytes - used_bytes : 0;

	while (lo < n)
	{
		uint32		hi = lo + 1;
		uint32		m;

		CHECK_FOR_INTERRUPTS();
		if (pk != NULL)
		{
			const uint64 k = pk[lo].key;

			while (hi < n && pk[hi].key == k)
			{
				if (((hi - lo) & 1023U) == 0)
					CHECK_FOR_INTERRUPTS();
				hi++;
			}
		}
		else if (pk128 != NULL)
		{
			const uint64 h = pk128[lo].hi,
						l = pk128[lo].lo;

			while (hi < n && pk128[hi].hi == h && pk128[hi].lo == l)
			{
				if (((hi - lo) & 1023U) == 0)
					CHECK_FOR_INTERRUPTS();
				hi++;
			}
		}
		else
		{
			const uint32 rlo = ex->perm[lo];

			while (hi < n && prefix_cmp_rows(ex, p, rlo, ex->perm[hi]) == 0)
			{
				if (((hi - lo) & 1023U) == 0)
					CHECK_FOR_INTERRUPTS();
				hi++;
			}
		}
		m = hi - lo;
		if (m > 1)
		{
			ex->ntie_groups++;
			if (m > tr_cap)
			{
				uint32		ncap = tr_cap ? tr_cap * 2 : 64;

				while (ncap < m)
					ncap *= 2;
				SIFT_REGROW(tr, (Size) ncap * sizeof(TailRow));
				tr_cap = ncap;
			}
			Size		detoast_bytes = 0;
			uint32		t;

			ctx.kp_pre = true;
			for (t = 0; t < m; t++)
			{
				const uint32 r = ex->perm[lo + t];
				bool		isnull;
				Datum		d;

				if ((t & 1023U) == 0)
					CHECK_FOR_INTERRUPTS();
				ExecStoreMinimalTuple(ex->tup[r], ctx.slot_a, false);
				d = slot_getattr(ctx.slot_a, kp->att, &isnull);
				if (!isnull && !kp->byval && kp->typlen == -1 && VARATT_IS_EXTENDED(DatumGetPointer(d)))
				{
					const Size	raw_sz = toast_raw_datum_size(d);
					MemoryContext old;

					if (detoast_bytes >= group_budget || raw_sz > group_budget - detoast_bytes)
					{
						MemoryContextReset(groupcxt);
						ctx.kp_pre = false;
						break;
					}
					old = MemoryContextSwitchTo(groupcxt);
					d = PointerGetDatum(pg_detoast_datum_packed((struct varlena *) DatumGetPointer(d)));
					MemoryContextSwitchTo(old);
					detoast_bytes += MAXALIGN(VARSIZE_ANY(DatumGetPointer(d)));
					if (detoast_bytes > group_budget)
					{
						MemoryContextReset(groupcxt);
						ctx.kp_pre = false;
						tr[t] = (TailRow) {r, 0, false};
						t++;
						break;
					}
				}
				tr[t] = (TailRow) {r, d, isnull};
			}
			for (; t < m; t++)
			{
				if ((t & 1023U) == 0)
					CHECK_FOR_INTERRUPTS();
				tr[t] = (TailRow) {ex->perm[lo + t], 0, false};
			}
			{
				MemoryContext old = MemoryContextSwitchTo(ex->rowcxt);

				/* check-complexity: allow qsort-in-loop: each tie-group [lo, hi) is a disjoint slice of perm, total elements <= nrows */
				qsort_arg(tr, m, sizeof(TailRow), tail_row_cmp, &ctx);
				MemoryContextSwitchTo(old);
			}
			for (uint32 i = 0; i < m; i++)
			{
				if ((i & 1023U) == 0)
					CHECK_FOR_INTERRUPTS();
				ex->perm[lo + i] = tr[i].row;
			}
			MemoryContextReset(groupcxt);
			MemoryContextReset(ex->rowcxt);
		}
		lo = hi;
	}
	if (tr)
		pfree(tr);
	ExecDropSingleTupleTableSlot(ctx.slot_a);
	ExecDropSingleTupleTableSlot(ctx.slot_b);
	MemoryContextDelete(groupcxt);
}
