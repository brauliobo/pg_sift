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
			c->nkeys == lz->nkeys && c->npay == lz->npay && c->ntb == lz->ntb;

		for (int k = 0; same && k < lz->nkeys; k++)
			same &= c->key_attnum[k] == lz->key_attnum[k] && c->key_typid[k] == lz->key_typid[k] &&
				c->key_coll[k] == lz->key_coll[k] && c->key_cls[k] == lz->rd.key[k].cls;
		for (int p = 0; same && p < lz->npay; p++)
			same &= c->pay_attnum[p] == lz->pay_attnum[p] && c->pay_cls[p] == lz->rd.pay[p].cls;
		for (int i = 0; same && i < lz->ntb; i++)
			same &= c->tb_attnum[i] == lz->tb_attnum[i] && c->tb_op[i] == lz->tb_op[i] &&
				c->tb_coll[i] == lz->tb_coll[i] && c->tb_nulls_first[i] == lz->tb_nulls_first[i];
		if (same && equal(c->qual_nodes, lz->qual_nodes))
		{
			sh = c;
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
		for (int k = 0; k < lz->nkeys; k++)
		{
			sh->key_attnum[k] = lz->key_attnum[k];
			sh->key_typid[k] = lz->key_typid[k];
			sh->key_coll[k] = lz->key_coll[k];
			sh->key_cls[k] = lz->rd.key[k].cls;
		}
		for (int p = 0; p < lz->npay; p++)
		{
			sh->pay_attnum[p] = lz->pay_attnum[p];
			sh->pay_cls[p] = lz->rd.pay[p].cls;
		}
		for (int i = 0; i < lz->ntb; i++)
		{
			sh->tb_attnum[i] = lz->tb_attnum[i];
			sh->tb_op[i] = lz->tb_op[i];
			sh->tb_coll[i] = lz->tb_coll[i];
			sh->tb_nulls_first[i] = lz->tb_nulls_first[i];
		}
		sh->qual_nodes = copyObject(lz->qual_nodes);
		sh->cap = LAZY_MEMO_INIT;
		sh->ht = palloc0(sh->cap * sizeof(LazySharedEnt));
		sh->arena_cap = 1024;
		sh->arena = palloc(sh->arena_cap);
		sh->budget = Max(budget, (uint64) 262144);
		sh->next = reg->caches;
		reg->caches = sh;
		MemoryContextSwitchTo(sh_old);
	}
	lz->shared = sh;
}

static uint32
memo_arena_put(SiftStarLazy *lz, const char *s, uint32 len)
{
	uint32		off;

	if (len == 0)
		return 0;
	if (lz->memo_arena_used + len > lz->memo_arena_cap)
	{
		MemoryContext old = MemoryContextSwitchTo(lz->cx);
		uint64		ncap = Max(lz->memo_arena_cap * 2, lz->memo_arena_used + len);

		lz->memo_arena = repalloc(lz->memo_arena, ncap);
		lz->memo_arena_cap = ncap;
		MemoryContextSwitchTo(old);
	}
	off = (uint32) lz->memo_arena_used;
	memcpy(lz->memo_arena + off, s, len);
	lz->memo_arena_used += len;
	return off;
}

static void
memo_grow(SiftStarLazy *lz)
{
	MemoryContext old = MemoryContextSwitchTo(lz->cx);
	const uint32 ncap = lz->memo_cap * 2;
	LazyMemoEntry *n = palloc0(ncap * sizeof(LazyMemoEntry));

	for (uint32 i = 0; i < lz->memo_cap; i++)
		if (lz->memo[i].used)
		{
			uint32		at = (uint32) (lz->memo[i].hash & (ncap - 1));

			while (n[at].used)
				at = (at + 1) & (ncap - 1);
			n[at] = lz->memo[i];
		}
	pfree(lz->memo);
	lz->memo = n;
	lz->memo_cap = ncap;
	MemoryContextSwitchTo(old);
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
	MemoryContextSwitchTo(old);
	memset(lz->memo, 0, lz->memo_cap * sizeof(LazyMemoEntry));
	lz->memo_used = 0; lz->memo_arena_used = 0;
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
	uint32		off;

	if (len == 0)
		return 0;
	if (sh->arena_used + len > sh->arena_cap)
	{
		MemoryContext old = MemoryContextSwitchTo(sh->cx);
		uint64		ncap = Max(sh->arena_cap * 2, sh->arena_used + len);

		sh->arena = repalloc(sh->arena, ncap);
		sh->arena_cap = ncap;
		MemoryContextSwitchTo(old);
	}
	off = (uint32) sh->arena_used;
	memcpy(sh->arena + off, s, len);
	sh->arena_used += len;
	return off;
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
	MemoryContext old = MemoryContextSwitchTo(sh->cx);
	const uint32 ncap = sh->cap * 2;
	LazySharedEnt *n = palloc0(ncap * sizeof(LazySharedEnt));

	for (uint32 i = 0; i < sh->cap; i++)
		if (sh->ht[i].used)
		{
			uint32		at = (uint32) (sh->ht[i].hash & (ncap - 1));

			while (n[at].used)
				at = (at + 1) & (ncap - 1);
			n[at] = sh->ht[i];
		}
	pfree(sh->ht);
	sh->ht = n;
	sh->cap = ncap;
	MemoryContextSwitchTo(old);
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

static uint32
probe_btree_one(SiftStarLazy *lz, SiftStarDim *d, uint64 hash, const int64 *ivals, const SiftStrView *svals)
{
	ScanKeyData skeys[SIFT_STAR_MAX_KEYS];
	MemoryContext old;
	TupleTableSlot *winner = NULL;
	uint32		row_id = 0;
	LazyShared *sh = lz->shared;
	SiftStarRow row = {0};

	if (sh != NULL)
	{
		uint32		at = (uint32) (hash & (sh->cap - 1));

		while (sh->ht[at].used &&
			   (sh->ht[at].hash != hash || !shared_key_eq(sh, &sh->ht[at].key, ivals, svals)))
			at = (at + 1) & (sh->cap - 1);
		if (sh->ht[at].used)
		{
			const LazySharedEnt *ent = &sh->ht[at];

			if (!ent->found)
				return 0;
			for (int k = 0; k < lz->nkeys; k++)
			{
				row.key_null[k] = false;
				if (lz->rd.key[k].cls == SSC_STR)
				{
					row.key_p[k] = sift_vstr_bytes(&svals[k]);
					row.key_len[k] = svals[k].len;
				}
				else
					row.key_i[k] = ivals[k];
			}
			for (int p = 0; p < lz->npay; p++)
			{
				row.pay_null[p] = ent->pay_null[p];
				if (ent->pay_null[p])
					continue;
				if (lz->rd.pay[p].cls == SSC_STR)
				{
					row.pay_p[p] = ent->pay_len[p] > 0 ? sh->arena + ent->pay_off[p] : "";
					row.pay_len[p] = ent->pay_len[p];
				}
				else
					row.pay_i[p] = ent->pay_i[p];
			}
			return add_star_row(lz, d, &row);
		}
	}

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
	if (winner != NULL)
	{
		for (int k = 0; k < lz->nkeys; k++)
		{
			row.key_null[k] = false;
			if (lz->rd.key[k].cls == SSC_STR)
			{
				row.key_p[k] = sift_vstr_bytes(&svals[k]);
				row.key_len[k] = svals[k].len;
			}
			else
				row.key_i[k] = ivals[k];
		}
		for (int p = 0; p < lz->npay; p++)
		{
			bool		isnull;
			Datum		v = slot_getattr(winner, lz->pay_attnum[p], &isnull);

			fill_star_cell(&lz->rd.pay[p], v, isnull, &row.pay_i[p], &row.pay_p[p], &row.pay_len[p], &row.pay_null[p]);
		}
		row_id = add_star_row(lz, d, &row);
	}
	if (sh != NULL && sh->arena_used < sh->budget && (uint64) sh->cap * sizeof(LazySharedEnt) < sh->budget)
	{
		uint32		at;

		if (sh->used * 10 >= sh->cap * 7)
			shared_grow(sh);
		at = (uint32) (hash & (sh->cap - 1));
		while (sh->ht[at].used)
			at = (at + 1) & (sh->cap - 1);
		sh->ht[at].used = true;
		sh->ht[at].hash = hash;
		sh->ht[at].found = winner != NULL;
		for (int k = 0; k < lz->nkeys; k++)
		{
			if (lz->rd.key[k].cls == SSC_STR)
			{
				sh->ht[at].key.soff[k] = shared_arena_put(sh, sift_vstr_bytes(&svals[k]), svals[k].len);
				sh->ht[at].key.slen[k] = svals[k].len;
			}
			else
				sh->ht[at].key.ival[k] = ivals[k];
		}
		if (winner != NULL)
		{
			for (int p = 0; p < lz->npay; p++)
			{
				sh->ht[at].pay_null[p] = row.pay_null[p];
				if (row.pay_null[p])
					continue;
				if (lz->rd.pay[p].cls == SSC_STR)
				{
					sh->ht[at].pay_off[p] = shared_arena_put(sh, row.pay_p[p], row.pay_len[p]);
					sh->ht[at].pay_len[p] = row.pay_len[p];
				}
				else
					sh->ht[at].pay_i[p] = row.pay_i[p];
			}
		}
		sh->used++;
	}
	MemoryContextSwitchTo(old);
	return row_id;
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

	if (d->bytes >= lz->orig_budget / 2)
		memo_reset(lz, d);

	for (uint32 base = 0; base < p->n; base += SIFT_VEC_LEN)
	{
		const uint32 chunk = Min(p->n - base, (uint32) SIFT_VEC_LEN);
		uint32		npending = 0, nunique = 0;

		while ((uint64) (lz->memo_used + chunk) * 10 >= (uint64) lz->memo_cap * 7)
			memo_grow(lz);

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
					svals[k] = vec_str_at(v, r);
					hash = sift_star_mix64(hash * 31 + sift_star_hash_bytes64(sift_vstr_bytes(&svals[k]), svals[k].len));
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
			for (int k = 0; k < lz->nkeys; k++)
			{
				if (lz->rd.key[k].cls == SSC_STR)
				{
					lz->memo[at].key.soff[k] = memo_arena_put(lz, sift_vstr_bytes(&svals[k]), svals[k].len);
					lz->memo[at].key.slen[k] = svals[k].len;
				}
				else
					lz->memo[at].key.ival[k] = ivals[k];
			}
			lz->memo_used++;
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

			for (int k = 0; k < lz->nkeys; k++)
			{
				if (lz->rd.key[k].cls == SSC_STR)
					svals[k] = sift_vstr_make(ent->key.slen[k] > 0 ? lz->memo_arena + ent->key.soff[k] : "", ent->key.slen[k]);
				else
					ivals[k] = ent->key.ival[k];
			}
			lz->memo[slot].row = probe_btree_one(lz, d, ent->hash, ivals, svals);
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
