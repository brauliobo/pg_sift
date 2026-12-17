/*
 * agg/star/lazy_probe.c - batched sorted B-tree point probing and EState-shared cache
 * for lazy star lookup dimensions (agg/star/lazy_int.h).
 */
/* check-memory: allow-allocs memo and cached rows are bounded by the star dimension budget */
#include "postgres.h"

#include "access/genam.h"
#include "access/nbtree.h"
#include "access/skey.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "executor/instrument.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/memutils.h"
#include "utils/sortsupport.h"

#include "agg/star/int.h"
#include "agg/star/lazy.h"
#include "agg/star/lazy_int.h"
#include "agg/star/row.h"
#include "agg/vec.h"
#include "agg/vexpr/str.h"
#include "core/compat.h"
#include "core/float4.h"
#include "core/int_key.h"

typedef struct LazySharedReg
{
	struct LazySharedReg *next;
	const EState *estate;
	MemoryContext cx;
	LazyShared *caches;
	MemoryContextCallback cb;
} LazySharedReg;

static LazySharedReg *lazy_shared_regs;

static void
lazy_shared_reg_gone(void *arg)
{
	LazySharedReg **pp = &lazy_shared_regs;

	for (; *pp != NULL; pp = &(*pp)->next)
		if (*pp == (LazySharedReg *) arg)
		{
			*pp = (*pp)->next;
			return;
		}
}

void
sift_star_lazy_shared_bind(SiftStarLazy *lz, const EState *estate, uint64 budget)
{
	LazySharedReg *reg = NULL;
	LazyShared *sh = NULL;

	if (estate == NULL || estate->es_query_cxt == NULL)
		return;
	for (LazySharedReg *r = lazy_shared_regs; r != NULL; r = r->next)
		if (r->estate == estate)
		{
			reg = r;
			break;
		}
	if (reg == NULL)
	{
		reg = MemoryContextAllocZero(estate->es_query_cxt, sizeof(LazySharedReg));
		reg->estate = estate;
		reg->cx = estate->es_query_cxt;
		reg->cb = (MemoryContextCallback) {.func = lazy_shared_reg_gone, .arg = reg};
		reg->next = lazy_shared_regs;
		lazy_shared_regs = reg;
		MemoryContextRegisterResetCallback(estate->es_query_cxt, &reg->cb);
	}
	for (LazyShared *c = reg->caches; c != NULL; c = c->next)
	{
		bool		same = c->heap_relid == lz->heap_relid && c->index_relid == lz->index_relid &&
			c->snapshot == lz->snapshot && c->dir == lz->dir &&
			c->nkeys == lz->nkeys && c->npay >= lz->npay && c->ntb == lz->ntb;
		int8		pay_map[SIFT_STAR_MAX_PAY];
		uint32		used_sp = 0;

		for (int k = 0; same && k < lz->nkeys; k++)
			same &= c->key_attnum[k] == lz->key_attnum[k] && c->key_typid[k] == lz->key_typid[k] &&
				c->key_coll[k] == lz->key_coll[k] && c->key_cls[k] == lz->rd.key[k].cls;
		for (int p = 0; same && p < lz->npay; p++)
		{
			int			sp = -1;

			for (int q = 0; q < c->npay; q++)
				if (!((used_sp >> q) & 1) && c->pay_attnum[q] == lz->pay_attnum[p] &&
					c->pay_cls[q] == lz->rd.pay[p].cls)
				{
					sp = q;
					break;
				}
			if (sp < 0)
				same = false;
			else
			{
				used_sp |= UINT32_C(1) << sp;
				pay_map[p] = (int8) sp;
			}
		}
		for (int i = 0; same && i < lz->ntb; i++)
			same &= c->tb_attnum[i] == lz->tb_attnum[i] && c->tb_op[i] == lz->tb_op[i] &&
				c->tb_coll[i] == lz->tb_coll[i] && c->tb_nulls_first[i] == lz->tb_nulls_first[i];
		if (same && equal(c->qual_nodes, lz->qual_nodes))
		{
			sh = c;
			for (int p = 0; p < lz->npay; p++)
				lz->shared_pay_map[p] = pay_map[p];
			lz->shared_can_store = c->npay == lz->npay;
			break;
		}
	}
	if (sh == NULL)
	{
		MemoryContext sh_old = MemoryContextSwitchTo(reg->cx);

		sh = palloc0(sizeof(LazyShared));
		sh->cx = reg->cx;
		sh->heap_relid = lz->heap_relid;
		sh->index_relid = lz->index_relid;
		sh->snapshot = lz->snapshot;
		sh->dir = lz->dir;
		sh->nkeys = lz->nkeys;
		sh->npay = lz->npay;
		sh->ntb = lz->ntb;
		memcpy(sh->key_attnum, lz->key_attnum, lz->nkeys * sizeof(*sh->key_attnum));
		memcpy(sh->key_typid, lz->key_typid, lz->nkeys * sizeof(*sh->key_typid));
		memcpy(sh->key_coll, lz->key_coll, lz->nkeys * sizeof(*sh->key_coll));
		for (int k = 0; k < lz->nkeys; k++)
			sh->key_cls[k] = lz->rd.key[k].cls;
		memcpy(sh->pay_attnum, lz->pay_attnum, lz->npay * sizeof(*sh->pay_attnum));
		for (int p = 0; p < lz->npay; p++)
		{
			sh->pay_cls[p] = lz->rd.pay[p].cls;
			lz->shared_pay_map[p] = (int8) p;
		}
		lz->shared_can_store = true;
		memcpy(sh->tb_attnum, lz->tb_attnum, lz->ntb * sizeof(*sh->tb_attnum));
		memcpy(sh->tb_op, lz->tb_op, lz->ntb * sizeof(*sh->tb_op));
		memcpy(sh->tb_coll, lz->tb_coll, lz->ntb * sizeof(*sh->tb_coll));
		memcpy(sh->tb_nulls_first, lz->tb_nulls_first, lz->ntb * sizeof(*sh->tb_nulls_first));
		sh->qual_nodes = copyObject(lz->qual_nodes);
		sh->cap = LAZY_MEMO_INIT;
		sh->ht = palloc0(sh->cap * sizeof(LazySharedEnt));
		sh->arena_cap = 1024;
		sh->arena = palloc(sh->arena_cap);
		sh->budget = Max(budget, (uint64) 65536);
		sh->next = reg->caches;
		reg->caches = sh;
		MemoryContextSwitchTo(sh_old);
	}
	lz->shared = sh;
}

static uint32
arena_put_bytes(MemoryContext cx, char **arena, uint64 *used, uint64 *cap, const char *s, uint32 len)
{
	uint32		off;

	if (len == 0)
		return 0;
	if (*used + len > *cap)
	{
		MemoryContext old = MemoryContextSwitchTo(cx);
		uint64		ncap = Max(*cap * 2, *used + len);

		*arena = repalloc(*arena, ncap);
		*cap = ncap;
		MemoryContextSwitchTo(old);
	}
	off = (uint32) *used;
	memcpy(*arena + off, s, len);
	*used += len;
	return off;
}

static void
ht_grow_slots(MemoryContext cx, void **ht, uint32 *cap, Size elem_sz, Size used_off, Size hash_off)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	const uint32 old_cap = *cap;
	const uint32 ncap = old_cap * 2;
	char	   *src = (char *) *ht;
	char	   *dst = palloc0((Size) ncap * elem_sz);

	for (uint32 i = 0; i < old_cap; i++)
	{
		const char *e = src + (Size) i * elem_sz;
		bool		used;

		memcpy(&used, e + used_off, sizeof(used));
		if (used)
		{
			uint64		h;
			uint32		at;

			memcpy(&h, e + hash_off, sizeof(h));
			at = (uint32) (h & (ncap - 1));
			for (uint32 probes = 0; probes < ncap; probes++)
			{
				bool		occ;

				memcpy(&occ, dst + (Size) at * elem_sz + used_off, sizeof(occ));
				if (!occ)
					break;
				at = (at + 1) & (ncap - 1);
			}
			memcpy(dst + (Size) at * elem_sz, e, elem_sz);
		}
	}
	pfree(src);
	*ht = dst;
	*cap = ncap;
	MemoryContextSwitchTo(old);
}

static void
memo_grow(SiftStarLazy *lz)
{
	void	   *ht = lz->memo;

	ht_grow_slots(lz->cx, &ht, &lz->memo_cap, sizeof(LazyMemoEntry),
				  offsetof(LazyMemoEntry, used), offsetof(LazyMemoEntry, hash));
	lz->memo = ht;
}

static void
fill_memo_key(const SiftStarLazy *lz, MemoryContext cx, char **arena, uint64 *used, uint64 *cap,
			  LazyMemoKey *mk, const int64 *ivals, const SiftStrView *svals)
{
	for (int k = 0; k < lz->nkeys; k++)
	{
		if (lz->rd.key[k].cls == SSC_STR)
		{
			mk->soff[k] = arena_put_bytes(cx, arena, used, cap, sift_vstr_bytes(&svals[k]), svals[k].len);
			mk->slen[k] = svals[k].len;
		}
		else
			mk->ival[k] = ivals[k];
	}
}

static inline uint64
lazy_memo_bytes(const SiftStarLazy *lz)
{
	return (uint64) lz->memo_cap * sizeof(LazyMemoEntry) + lz->memo_arena_cap;
}

static void
memo_reset(SiftStarLazy *lz, SiftStarDim *d)
{
	MemoryContext old = MemoryContextSwitchTo(lz->dim_cx);
	SiftStarShape sh = d->shape;

	sh.budget = lz->orig_budget;
	d->lazy = NULL;
	sift_star_dim_free(d);
	sift_star_dim_init(d, &sh);
	d->dense = false; d->unique_keys = d->finished = true; d->lazy = lz;
	MemoryContextSwitchTo(lz->cx);
	if (lz->memo_cap > LAZY_MEMO_INIT)
	{
		LazyMemoEntry *nm = palloc0(LAZY_MEMO_INIT * sizeof(LazyMemoEntry));

		pfree(lz->memo);
		lz->memo_cap = LAZY_MEMO_INIT;
		lz->memo = nm;
	}
	else
		memset(lz->memo, 0, lz->memo_cap * sizeof(LazyMemoEntry));
	if (lz->memo_arena_cap > 1024)
	{
		char	   *na = palloc(1024);

		pfree(lz->memo_arena);
		lz->memo_arena_cap = 1024;
		lz->memo_arena = na;
	}
	lz->memo_used = 0; lz->memo_arena_used = 0;
	MemoryContextSwitchTo(old);
}

static bool
memo_key_eq(const SiftStarLazy *lz, const LazyMemoKey *mk,
			const int64 *ivals, const SiftStrView *svals)
{
	for (int k = 0; k < lz->nkeys; k++)
	{
		if (lz->rd.key[k].cls == SSC_STR)
		{
			if (mk->slen[k] != svals[k].len ||
				(mk->slen[k] > 0 && memcmp(lz->memo_arena + mk->soff[k], sift_vstr_bytes(&svals[k]), mk->slen[k]) != 0))
				return false;
		}
		else if (mk->ival[k] != ivals[k])
			return false;
	}
	return true;
}

static Datum
probe_key_datum(Oid typid, int64 ival, SiftStrView sv)
{
	switch (typid)
	{
		case INT2OID:
			return Int16GetDatum((int16) ival);
		case INT4OID:
			return Int32GetDatum((int32) ival);
		case INT8OID:
			return Int64GetDatum(ival);
		case TEXTOID:
		case VARCHAROID:
		case BPCHAROID:
			return PointerGetDatum(cstring_to_text_with_len(sift_vstr_bytes(&sv), sv.len));
		default:
			return Int64GetDatum(ival);
	}
}

static bool
slot_better(SiftStarLazy *lz, TupleTableSlot *cand, TupleTableSlot *best)
{
	for (int i = 0; i < lz->ntb; i++)
	{
		bool		na, nb;
		Datum		da = slot_getattr(cand, lz->tb_attnum[i], &na);
		Datum		db = slot_getattr(best, lz->tb_attnum[i], &nb);
		int			cmp = ApplySortComparator(da, na, db, nb, &lz->tb_ssup[i]);

		if (cmp != 0)
			return cmp < 0;
	}
	return false;
}

static void
fill_star_cell(const StarCell *c, Datum v, bool isnull, int64 *ival, const char **p, uint32 *len, bool *null)
{
	*null = isnull;
	if (isnull)
		return;
	switch (c->cls)
	{
		case SSC_STR:
			if (!c->native && c->typlen != -1)
			{
				*p = DatumGetPointer(v);
				*len = (uint32) c->typlen;
			}
			else if (!c->native)
			{
				struct varlena *raw = pg_detoast_datum((struct varlena *) DatumGetPointer(v));

				*p = (const char *) raw;
				*len = VARSIZE(raw);
			}
			else
			{
				struct varlena *packed = pg_detoast_datum_packed((struct varlena *) DatumGetPointer(v));

				*p = VARDATA_ANY(packed);
				*len = VARSIZE_ANY_EXHDR(packed);
			}
			break;
		case SSC_F64:
			{
				const double dbl = c->typid == FLOAT4OID ? sift_f4_datum_wide(v) : DatumGetFloat8(v);

				memcpy(ival, &dbl, sizeof(dbl));
			}
			break;
		default:
			*ival = sift_int_key(c->typid, v);
			break;
	}
}

static uint32
shared_arena_put(LazyShared *sh, const char *s, uint32 len)
{
	return arena_put_bytes(sh->cx, &sh->arena, &sh->arena_used, &sh->arena_cap, s, len);
}

static bool
shared_key_eq(const LazyShared *sh, const LazyMemoKey *mk,
			  const int64 *ivals, const SiftStrView *svals)
{
	for (int k = 0; k < sh->nkeys; k++)
	{
		if (sh->key_cls[k] == SSC_STR)
		{
			if (mk->slen[k] != svals[k].len ||
				(mk->slen[k] > 0 && memcmp(sh->arena + mk->soff[k], sift_vstr_bytes(&svals[k]), mk->slen[k]) != 0))
				return false;
		}
		else if (mk->ival[k] != ivals[k])
			return false;
	}
	return true;
}

static void
shared_grow(LazyShared *sh)
{
	void	   *ht = sh->ht;

	ht_grow_slots(sh->cx, &ht, &sh->cap, sizeof(LazySharedEnt),
				  offsetof(LazySharedEnt, used), offsetof(LazySharedEnt, hash));
	sh->ht = ht;
}

static uint32
add_star_row(SiftStarLazy *lz, SiftStarDim *d, const SiftStarRow *row)
{
	MemoryContext old = MemoryContextSwitchTo(lz->dim_cx);

	if (!sift_star_dim_add(d, row))
	{
		d->shape.budget = Max(d->shape.budget * 2, d->bytes + 65536);
		if (!sift_star_dim_add(d, row))
			ereport(ERROR, (errcode(ERRCODE_OUT_OF_MEMORY), errmsg("sift lazy lookup row exceeds memory limit")));
	}
	MemoryContextSwitchTo(old);
	return d->nrows;
}

static void
fill_row_keys(const SiftStarLazy *lz, const int64 *ivals, const SiftStrView *svals, SiftStarRow *row)
{
	for (int k = 0; k < lz->nkeys; k++)
	{
		row->key_null[k] = false;
		if (lz->rd.key[k].cls == SSC_STR)
		{
			row->key_p[k] = sift_vstr_bytes(&svals[k]);
			row->key_len[k] = svals[k].len;
		}
		else
			row->key_i[k] = ivals[k];
	}
}

static void
extract_slot_keys(const SiftStarLazy *lz, const LazyMemoEntry *ent, int64 *ivals, SiftStrView *svals)
{
	for (int k = 0; k < lz->nkeys; k++)
	{
		if (lz->rd.key[k].cls == SSC_STR)
			svals[k] = sift_vstr_make(ent->key.slen[k] > 0 ? lz->memo_arena + ent->key.soff[k] : "", ent->key.slen[k]);
		else
			ivals[k] = ent->key.ival[k];
	}
}

static bool
shared_lookup(SiftStarLazy *lz, SiftStarDim *d, uint64 hash, const int64 *ivals, const SiftStrView *svals, uint32 *row_out)
{
	LazyShared *sh = lz->shared;
	uint32		at;

	if (sh == NULL)
		return false;
	at = (uint32) (hash & (sh->cap - 1));
	while (sh->ht[at].used &&
		   (sh->ht[at].hash != hash || !shared_key_eq(sh, &sh->ht[at].key, ivals, svals)))
		at = (at + 1) & (sh->cap - 1);
	if (!sh->ht[at].used)
		return false;
	if (!sh->ht[at].found)
	{
		*row_out = 0;
		return true;
	}
	{
		const LazySharedEnt *ent = &sh->ht[at];
		SiftStarRow row = {0};

		fill_row_keys(lz, ivals, svals, &row);
		for (int p = 0; p < lz->npay; p++)
		{
			const int	sp = lz->shared_pay_map[p];

			row.pay_null[p] = ent->pay_null[sp];
			if (ent->pay_null[sp])
				continue;
			if (lz->rd.pay[p].cls == SSC_STR)
			{
				row.pay_p[p] = ent->pay_len[sp] > 0 ? sh->arena + ent->pay_off[sp] : "";
				row.pay_len[p] = ent->pay_len[sp];
			}
			else
				row.pay_i[p] = ent->pay_i[sp];
		}
		*row_out = add_star_row(lz, d, &row);
		return true;
	}
}

static void
shared_store(SiftStarLazy *lz, uint64 hash, const int64 *ivals, const SiftStrView *svals,
			 bool found, const SiftStarRow *row)
{
	LazyShared *sh = lz->shared;
	uint32		at;

	if (sh == NULL || !lz->shared_can_store || sh->arena_cap + (uint64) sh->cap * sizeof(LazySharedEnt) >= sh->budget)
		return;
	if (sh->used * 10 >= sh->cap * 7)
	{
		if (sh->arena_cap + (uint64) sh->cap * 2 * sizeof(LazySharedEnt) > sh->budget)
			return;
		shared_grow(sh);
	}
	at = (uint32) (hash & (sh->cap - 1));
	while (sh->ht[at].used)
		at = (at + 1) & (sh->cap - 1);
	sh->ht[at].used = true;
	sh->ht[at].hash = hash;
	sh->ht[at].found = found;
	fill_memo_key(lz, sh->cx, &sh->arena, &sh->arena_used, &sh->arena_cap, &sh->ht[at].key, ivals, svals);
	if (found)
	{
		for (int p = 0; p < lz->npay; p++)
		{
			const int	sp = lz->shared_pay_map[p];

			sh->ht[at].pay_null[sp] = row->pay_null[p];
			if (row->pay_null[p])
				continue;
			if (lz->rd.pay[p].cls == SSC_STR)
			{
				sh->ht[at].pay_off[sp] = shared_arena_put(sh, row->pay_p[p], row->pay_len[p]);
				sh->ht[at].pay_len[sp] = row->pay_len[p];
			}
			else
				sh->ht[at].pay_i[sp] = row->pay_i[p];
		}
	}
	sh->used++;
}

static uint32
finish_winner(SiftStarLazy *lz, SiftStarDim *d, uint64 hash, const int64 *ivals, const SiftStrView *svals, TupleTableSlot *winner)
{
	SiftStarRow row = {0};
	uint32		row_id = 0;

	if (winner != NULL)
	{
		fill_row_keys(lz, ivals, svals, &row);
		for (int p = 0; p < lz->npay; p++)
		{
			bool		isnull;
			Datum		v = slot_getattr(winner, lz->pay_attnum[p], &isnull);

			fill_star_cell(&lz->rd.pay[p], v, isnull, &row.pay_i[p], &row.pay_p[p], &row.pay_len[p], &row.pay_null[p]);
		}
		row_id = add_star_row(lz, d, &row);
	}
	shared_store(lz, hash, ivals, svals, winner != NULL, &row);
	return row_id;
}

static uint32
probe_btree_one(SiftStarLazy *lz, SiftStarDim *d, uint64 hash, const int64 *ivals, const SiftStrView *svals)
{
	ScanKeyData skeys[SIFT_STAR_MAX_KEYS];
	MemoryContext old;
	TupleTableSlot *winner = NULL;
	uint32		row_id;

	MemoryContextReset(lz->probe_cx);
	old = MemoryContextSwitchTo(lz->probe_cx);
	for (int k = 0; k < lz->nkeys; k++)
	{
		Datum		val = probe_key_datum(lz->key_typid[k], ivals[k], svals[k]);
		const int	pos = lz->idx_col[k] - 1;

		Assert(pos >= 0 && pos < lz->nkeys);
		ScanKeyInit(&skeys[pos], lz->idx_col[k], BTEqualStrategyNumber, lz->key_eq_proc[k], val);
		skeys[pos].sk_collation = lz->key_coll[k];
	}
	if (lz->iscan == NULL)
	{
		MemoryContext scan_old = MemoryContextSwitchTo(lz->cx);

		lz->iscan = sift_index_beginscan(lz->heap, lz->index, lz->snapshot, lz->nkeys);
		MemoryContextSwitchTo(scan_old);
	}
	index_rescan(lz->iscan, skeys, lz->nkeys, NULL, 0);
	if (lz->iss_ps != NULL && lz->iss_ps->instrument != NULL)
		lz->iss_ps->instrument->nloops += 1.0;
	if (lz->limit_ps != NULL && lz->limit_ps->instrument != NULL)
		lz->limit_ps->instrument->nloops += 1.0;
	if (lz->best_slot != NULL)
		ExecClearTuple(lz->best_slot);
	while (index_getnext_slot(lz->iscan, lz->dir, lz->slot))
	{
		if (lz->qual != NULL)
		{
			ResetExprContext(lz->econtext);
			if (!ExecQual(lz->qual, lz->econtext))
				continue;
		}
		if (lz->ntb == 0)
		{
			winner = lz->slot;
			break;
		}
		if (winner == NULL || slot_better(lz, lz->slot, lz->best_slot))
		{
			ExecCopySlot(lz->best_slot, lz->slot);
			winner = lz->best_slot;
		}
	}
	row_id = finish_winner(lz, d, hash, ivals, svals, winner);
	MemoryContextSwitchTo(old);
	return row_id;
}

#define LAZY_RANGE_MAX_GAP 32
#define LAZY_RANGE_MAX_SPAN 512

static bool
range_prefix_eq(const SiftStarLazy *lz, const LazyMemoKey *ka, const LazyMemoKey *kb)
{
	for (int c = 0; c + 1 < lz->nkeys; c++)
	{
		const int	k = lz->col_to_key[c];

		if (lz->rd.key[k].cls == SSC_STR)
		{
			if (ka->slen[k] != kb->slen[k] ||
				(ka->slen[k] > 0 && memcmp(lz->memo_arena + ka->soff[k], lz->memo_arena + kb->soff[k], ka->slen[k]) != 0))
				return false;
		}
		else if (ka->ival[k] != kb->ival[k])
			return false;
	}
	return true;
}

static void
probe_btree_range(SiftStarLazy *lz, SiftStarDim *d, const uint32 *slots, uint32 count)
{
	ScanKeyData skeys[SIFT_STAR_MAX_KEYS + 1];
	const int	last_col = lz->nkeys - 1;
	const int	last_k = lz->col_to_key[last_col];
	int64		ivals_lo[SIFT_STAR_MAX_KEYS] = {0},
				ivals_cur[SIFT_STAR_MAX_KEYS] = {0};
	SiftStrView svals_lo[SIFT_STAR_MAX_KEYS] = {0},
				svals_cur[SIFT_STAR_MAX_KEYS] = {0};
	const int64 hi_key = lz->memo[slots[count - 1]].key.ival[last_k];
	MemoryContext old;
	uint32		cur = 0;
	bool		cur_has_winner = false;

	MemoryContextReset(lz->probe_cx);
	old = MemoryContextSwitchTo(lz->probe_cx);
	extract_slot_keys(lz, &lz->memo[slots[0]], ivals_lo, svals_lo);
	for (int c = 0; c < last_col; c++)
	{
		const int	k = lz->col_to_key[c];
		Datum		val = probe_key_datum(lz->key_typid[k], ivals_lo[k], svals_lo[k]);

		ScanKeyInit(&skeys[c], (AttrNumber) (c + 1), BTEqualStrategyNumber, lz->key_eq_proc[k], val);
		skeys[c].sk_collation = lz->key_coll[k];
	}
	ScanKeyInit(&skeys[last_col], (AttrNumber) (last_col + 1), BTGreaterEqualStrategyNumber,
				lz->range_ge_proc, probe_key_datum(lz->key_typid[last_k], ivals_lo[last_k], (SiftStrView) {0}));
	ScanKeyInit(&skeys[last_col + 1], (AttrNumber) (last_col + 1), BTLessEqualStrategyNumber,
				lz->range_le_proc, probe_key_datum(lz->key_typid[last_k], hi_key, (SiftStrView) {0}));
	if (lz->range_iscan == NULL)
	{
		MemoryContext scan_old = MemoryContextSwitchTo(lz->cx);

		lz->range_iscan = sift_index_beginscan(lz->heap, lz->index, lz->snapshot, lz->nkeys + 1);
		MemoryContextSwitchTo(scan_old);
	}
	index_rescan(lz->range_iscan, skeys, lz->nkeys + 1, NULL, 0);
	if (lz->iss_ps != NULL && lz->iss_ps->instrument != NULL)
		lz->iss_ps->instrument->nloops += 1.0;
	if (lz->limit_ps != NULL && lz->limit_ps->instrument != NULL)
		lz->limit_ps->instrument->nloops += 1.0;
	if (lz->best_slot != NULL)
		ExecClearTuple(lz->best_slot);

	while (cur < count && index_getnext_slot(lz->range_iscan, ForwardScanDirection, lz->slot))
	{
		bool		isnull;
		Datum		kd = slot_getattr(lz->slot, lz->key_attnum[last_k], &isnull);
		int64		kv;

		if (isnull)
			continue;
		kv = sift_int_key(lz->key_typid[last_k], kd);
		while (cur < count && lz->memo[slots[cur]].key.ival[last_k] < kv)
		{
			const LazyMemoEntry *ent = &lz->memo[slots[cur]];

			extract_slot_keys(lz, ent, ivals_cur, svals_cur);
			lz->memo[slots[cur]].row = finish_winner(lz, d, ent->hash, ivals_cur, svals_cur, cur_has_winner ? lz->best_slot : NULL);
			cur++;
			cur_has_winner = false;
			if (lz->best_slot != NULL)
				ExecClearTuple(lz->best_slot);
		}
		if (cur >= count)
			break;
		if (lz->memo[slots[cur]].key.ival[last_k] > kv)
			continue;
		if (lz->qual != NULL)
		{
			ResetExprContext(lz->econtext);
			if (!ExecQual(lz->qual, lz->econtext))
				continue;
		}
		if (lz->ntb == 0)
		{
			const LazyMemoEntry *ent = &lz->memo[slots[cur]];

			extract_slot_keys(lz, ent, ivals_cur, svals_cur);
			lz->memo[slots[cur]].row = finish_winner(lz, d, ent->hash, ivals_cur, svals_cur, lz->slot);
			cur++;
		}
		else if (!cur_has_winner || slot_better(lz, lz->slot, lz->best_slot))
		{
			ExecCopySlot(lz->best_slot, lz->slot);
			cur_has_winner = true;
		}
	}
	while (cur < count)
	{
		const LazyMemoEntry *ent = &lz->memo[slots[cur]];

		extract_slot_keys(lz, ent, ivals_cur, svals_cur);
		lz->memo[slots[cur]].row = finish_winner(lz, d, ent->hash, ivals_cur, svals_cur, cur_has_winner ? lz->best_slot : NULL);
		cur++;
		cur_has_winner = false;
	}
	MemoryContextSwitchTo(old);
}

static inline bool
vec_valid_at(const SiftVec *v, uint32 r)
{
	return v->all_valid || ((v->valid[r >> 6] >> (r & 63)) & 1);
}

static inline int64
vec_int_at(const SiftVec *v, uint32 r)
{
	switch (v->type)
	{
		case SVEC_I32:
			return ((const int32 *) v->data)[r];
		case SVEC_I64:
			return ((const int64 *) v->data)[r];
		default:
			return 0;
	}
}

static inline SiftStrView
vec_str_at(const SiftVec *v, uint32 r)
{
	if (v->type == SVEC_DICT32)
	{
		const SiftGranuleDict *gd = v->dict;
		const uint32 code = ((const uint32 *) v->data)[r];

		return sift_vstr_make(gd->bytes + gd->off[code], gd->off[code + 1] - gd->off[code]);
	}
	return ((const SiftStrView *) v->data)[r];
}

static int
cmp_miss_slot(const void *a, const void *b, void *arg)
{
	const SiftStarLazy *lz = (const SiftStarLazy *) arg;
	const LazyMemoKey *ka = &lz->memo[*(const uint32 *) a].key;
	const LazyMemoKey *kb = &lz->memo[*(const uint32 *) b].key;

	for (int c = 0; c < lz->nkeys; c++)
	{
		const int	k = lz->col_to_key[c];

		if (lz->rd.key[k].cls == SSC_STR)
		{
			const uint32 la = ka->slen[k], lb = kb->slen[k];
			const uint32 m = Min(la, lb);
			int			cmp = m > 0 ? memcmp(lz->memo_arena + ka->soff[k], lz->memo_arena + kb->soff[k], m) : 0;

			if (cmp != 0)
				return cmp;
			if (la != lb)
				return la < lb ? -1 : 1;
		}
		else if (ka->ival[k] != kb->ival[k])
			return ka->ival[k] < kb->ival[k] ? -1 : 1;
	}
	return 0;
}

uint32
sift_star_lazy_probe(SiftStarDim *d, const SiftStarProbe *p, uint32 *match)
{
	SiftStarLazy *lz = d->lazy;
	uint32		hits = 0;
	uint32		pending_row[SIFT_VEC_LEN];
	uint32		pending_slot[SIFT_VEC_LEN];
	uint32		unique_slots[SIFT_VEC_LEN];

	const uint64 budget_lim = Max(lz->orig_budget / 2, (uint64) LAZY_MEMO_INIT * sizeof(LazyMemoEntry) + 4096);
	uint32		uncached[SIFT_VEC_LEN];

	if (d->bytes + lazy_memo_bytes(lz) >= budget_lim)
		memo_reset(lz, d);

	for (uint32 base = 0; base < p->n; base += SIFT_VEC_LEN)
	{
		const uint32 chunk = Min(p->n - base, (uint32) SIFT_VEC_LEN);
		uint32		npending = 0, nunique = 0, nuncached = 0;

		if ((uint64) (lz->memo_used + chunk) * 10 >= (uint64) lz->memo_cap * 7)
		{
			if (d->bytes + (uint64) lz->memo_cap * 2 * sizeof(LazyMemoEntry) + lz->memo_arena_cap > lz->orig_budget)
				memo_reset(lz, d);
			while ((uint64) (lz->memo_used + chunk) * 10 >= (uint64) lz->memo_cap * 7)
				memo_grow(lz);
		}

		for (uint32 i = 0; i < chunk; i++)
		{
			const uint32 r = base + i;
			int64		ivals[SIFT_STAR_MAX_KEYS] = {0};
			SiftStrView svals[SIFT_STAR_MAX_KEYS] = {0};
			uint64		hash = 0;
			bool		any_null = false;
			uint32		at;

			match[r] = 0;
			if (!sift_star_bit_at(p->active, r))
				continue;
			for (int k = 0; k < lz->nkeys; k++)
			{
				const SiftVec *v = p->key[k];

				if (!vec_valid_at(v, r))
				{
					any_null = true;
					break;
				}
				if (lz->rd.key[k].cls == SSC_STR)
				{
					uint64		kh;

					svals[k] = vec_str_at(v, r);
					kh = v->type == SVEC_DICT32 ? sift_star_dict_hash(v->dict, ((const uint32 *) v->data)[r]) :
						sift_star_hash_bytes64(sift_vstr_bytes(&svals[k]), svals[k].len);
					hash = sift_star_mix64(hash * 31 + kh);
				}
				else
				{
					ivals[k] = vec_int_at(v, r);
					hash = sift_star_mix64(hash * 31 + sift_star_mix64((uint64) ivals[k]));
				}
			}
			if (any_null)
				continue;
			at = (uint32) (hash & (lz->memo_cap - 1));
			while (lz->memo[at].used &&
				   (lz->memo[at].hash != hash || !memo_key_eq(lz, &lz->memo[at].key, ivals, svals)))
				at = (at + 1) & (lz->memo_cap - 1);
			if (lz->memo[at].used)
			{
				if (lz->memo[at].row == UINT32_MAX)
				{
					Assert(npending < SIFT_VEC_LEN);
					pending_row[npending] = r;
					pending_slot[npending++] = at;
				}
				else
				{
					match[r] = lz->memo[at].row;
					hits += match[r] != 0;
				}
				continue;
			}
			lz->memo[at].used = true;
			lz->memo[at].hash = hash;
			lz->memo[at].row = UINT32_MAX;
			fill_memo_key(lz, lz->cx, &lz->memo_arena, &lz->memo_arena_used, &lz->memo_arena_cap,
						  &lz->memo[at].key, ivals, svals);
			lz->memo_used++;
			Assert(nunique < SIFT_VEC_LEN && npending < SIFT_VEC_LEN);
			unique_slots[nunique++] = at;
			pending_row[npending] = r;
			pending_slot[npending++] = at;
		}

		if (nunique > 1)
			qsort_arg(unique_slots, nunique, sizeof(uint32), cmp_miss_slot, lz);

		for (uint32 u = 0; u < nunique; u++)
		{
			const uint32 slot = unique_slots[u];
			const LazyMemoEntry *ent = &lz->memo[slot];
			int64		ivals[SIFT_STAR_MAX_KEYS] = {0};
			SiftStrView svals[SIFT_STAR_MAX_KEYS] = {0};
			uint32		row_id;

			extract_slot_keys(lz, ent, ivals, svals);
			if (shared_lookup(lz, d, ent->hash, ivals, svals, &row_id))
				lz->memo[slot].row = row_id;
			else
			{
				Assert(nuncached < SIFT_VEC_LEN);
				uncached[nuncached++] = slot;
			}
		}

		for (uint32 u = 0; u < nuncached; u++)
		{
			if (lz->can_range && u + 1 < nuncached)
			{
				const int	last_k = lz->col_to_key[lz->nkeys - 1];
				const LazyMemoKey *k0 = &lz->memo[uncached[u]].key;
				int64		prev_v = k0->ival[last_k];
				uint32		end = u;

				while (end + 1 < nuncached)
				{
					const LazyMemoKey *kn = &lz->memo[uncached[end + 1]].key;
					const int64 nv = kn->ival[last_k];

					if (!range_prefix_eq(lz, k0, kn) || nv < prev_v ||
						(uint64) nv - (uint64) prev_v > LAZY_RANGE_MAX_GAP ||
						(uint64) nv - (uint64) k0->ival[last_k] > LAZY_RANGE_MAX_SPAN)
						break;
					prev_v = nv;
					end++;
				}
				if (end > u)
				{
					probe_btree_range(lz, d, uncached + u, end - u + 1);
					u = end;
					continue;
				}
			}
			{
				const uint32 slot = uncached[u];
				const LazyMemoEntry *ent = &lz->memo[slot];
				int64		ivals[SIFT_STAR_MAX_KEYS] = {0};
				SiftStrView svals[SIFT_STAR_MAX_KEYS] = {0};

				extract_slot_keys(lz, ent, ivals, svals);
				lz->memo[slot].row = probe_btree_one(lz, d, ent->hash, ivals, svals);
			}
		}

		for (uint32 i = 0; i < npending; i++)
		{
			const uint32 row_id = lz->memo[pending_slot[i]].row;

			match[pending_row[i]] = row_id;
			hits += row_id != 0;
		}
	}
	return hits;
}
