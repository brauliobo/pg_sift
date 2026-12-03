/*
 * agg/group/compact.c - the compact group table of Sift Aggregate (agg/group/compact.h).
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "utils/builtins.h"
#include "utils/memutils.h"

#include "agg/kern/int.h"
#include "agg/kern/kern.h"
#include "agg/datum.h"
#include "agg/group/cmp.h"

#define CMP_AHEAD		16
#define CMP_FIRST_CAP	1024
#define CMP_ROWS_MAX	(UINT64CONST(1) << 31)	/* the rows at which a sum of 32-bit values, or a count of 32 bits, may pass its width */
#define CMP_MAX_KW		8

StaticAssertDecl(CMP_MAX_KW <= SIFT_PACK_MAX_KEYS && CMP_MAX_KW <= 32 && CMP_MAX_KW + 1 <= CMP_MAX_WORDS,
				 "compact multi-word keys must fit SiftPackSpec, 32 null flags, and CMP_MAX_WORDS");

static void compact_flush(SiftAggGroup *g, AggSet *set, bool spill);

static uint8
int_width(Oid t)
{
	return t == BOOLOID ? 1 : t == INT2OID ? 2 : (t == INT4OID || t == DATEOID) ? 4 : (t == INT8OID || t == TIMESTAMPOID || t == TIMESTAMPTZOID) ? 8 : 0;
}

static int
state_words(const SiftAggCall *a)
{
	const Oid	t = a->arg.typid;
	const SiftAggClass cls = sift_agg_col_class(&a->arg);

	if (a->fclause != 0 || a->nxcols != 0)
		return -1;
	switch (a->kind)
	{
		case SAGG_COUNT_STAR:
			return 0;
		case SAGG_COUNT_DISTINCT:
			return (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_BOOL) && t != NUMERICOID ? 0 : -1;
		case SAGG_COUNT:
			return t == BOOLOID || t == INT2OID || t == INT4OID || t == INT8OID ? 1 : -1;
		case SAGG_SUM:
		case SAGG_AVG:
			return t == INT2OID || t == INT4OID ? 2 : t == INT8OID ? 3 : cls == SAGG_C_F64 ? 4 : -1;
		case SAGG_MIN:
		case SAGG_MAX:
			return int_width(t) != 0 || cls == SAGG_C_F64 ? 2 : -1;
		default:
			return -1;
	}
}

static inline void
state_fold(SiftAggGroup *g, const SiftAggCall *a, uint64 *state, const SiftVec *v, uint16 r)
{
	if (v->type == SVEC_F64 && (a->kind == SAGG_SUM || a->kind == SAGG_AVG))
		fold_row(g, a, (AggAcc *) state, v, NULL, r);
	else if (is_valid(v, r))
	{
		if (a->kind == SAGG_SUM || a->kind == SAGG_AVG)
		{
			const int64 x = int_at(v, r);

			if (a->arg.typid == INT8OID)
			{
				SiftI128	sum = {state[1], state[2]};

				sift_i128_add(&sum, sift_i128_of_i64(x));
				state[1] = sum.lo;
				state[2] = sum.hi;
			}
			else
				state[1] += (uint64) x;
		}
		else if (a->kind == SAGG_MIN || a->kind == SAGG_MAX)
		{
			AggAcc		acc = {.n = (int64) state[0], .v0 = state[1]};

			fold_row(g, a, &acc, v, NULL, r);
			state[1] = acc.v0;
		}
		state[0]++;
	}
}

/* The numbers of the strings of the codes of the dictionary of a batch: kept while the batches are of the same part, else made again */
static void
codes_of_part(SiftCompact *c, const SiftAggGroup *g, const SiftKeyDict *kd)
{
	if (kd->gen != 0 && kd->gen == c->map_gen && kd->d.n == c->map_n)
		return;
	if (kd->d.n > c->code_cap)
	{
		c->code_cap = Max(Max(1024, kd->d.n), c->code_cap * 2);
		if (c->code_id != NULL)
			pfree(c->code_id);
		if (c->code_ent != NULL)
			pfree(c->code_ent);
		c->code_id = c->strm ? NULL : MemoryContextAlloc(g->cx, (Size) c->code_cap * sizeof(uint32));
		c->code_ent = c->strm ? MemoryContextAlloc(g->cx, (Size) c->code_cap * sizeof(uint64)) : NULL;
	}
	if (c->strm)
		memset(c->code_ent, 0, (Size) kd->d.n * sizeof(uint64));
	else
		memset(c->code_id, 0xFF, (Size) kd->d.n * sizeof(uint32));
	c->map_gen = kd->gen;
	c->map_n = kd->d.n;
	c->map_filled = 0;
}

/* ---- the table ---- */

static uint64
cap_for(const SiftAggGroup *g, int sw)
{
	const uint64 slot_bytes = (uint64) sw * sizeof(uint64);
	const uint64 room = g->budget / 4 / slot_bytes;
	const uint64 est = g->spec->groups_est;
	uint64		cap = CMP_FIRST_CAP;

	while (est >= 4 * SIFT_VEC_LEN && cap * 5 < Min(est, room) * 8)
		cap *= 2;
	return cap;
}

/* The layout of the key in the table: one integer, or the packed key of the set, or a word for each key column (the integers as they are, the text as its number) */
static bool
key_plan(const SiftAggSpec *spec, const AggSet *set, SiftCompact *c)
{
	c->strk = -1;
	if (set->packed)
	{
		c->pack = set->pack;
		c->kw = 2;
		return true;
	}
	if (!set->wide)
	{
		c->kw = 1;
		return int_width(spec->key[set->kidx[0]].typid) != 0;
	}
	if (set->nk == 1)
	{
		c->kw = 1;
		c->strk = 0;
		return true;
	}
	if (set->nk > CMP_MAX_KW)
		return false;
	for (int i = 0; i < set->nk; i++)
	{
		const Oid	t = spec->key[set->kidx[i]].typid;

		if (sift_agg_class(t) == SAGG_C_TEXT && c->strk < 0)
			c->strk = i;
		else if (int_width(t) == 0 && t != NUMERICOID)
			return false;
	}
	c->kw = set->nk;
	return c->strk >= 0;
}

/* Whether the set has a compact table, whatever the state of the scan: what the table would be, in c */
static bool
compact_plan(const SiftAggGroup *g, const AggSet *set, SiftCompact *c)
{
	const SiftAggSpec *spec = g->spec;

	if (spec->nsets != 0 || g->nfilters != 0 || g->ndist > 0 || set->nk == 0 || set->ht.lock_at != 0 || g->gkeys != NULL)
		return false;
	for (int j = 0; j < spec->naggs; j++)
	{
		const SiftAggCall *a = &spec->agg[j];
		const int	words = state_words(a);

		if (words < 0)
			return false;
		c->nsum += words;
		c->sum32 |= words == 2 && (a->kind == SAGG_SUM || a->kind == SAGG_AVG);
	}
	c->has_gid = g->ndist > 0;
	if (!key_plan(spec, set, c) || !cmp_layout(c, false))
		return false;
	const uint64 avail = g->budget > g->dist_budget ? g->budget - g->dist_budget : 0;

	return (uint64) CMP_FIRST_CAP * c->sw * sizeof(uint64) <= avail &&
		(uint64) spec->groups_est * c->sw * sizeof(uint64) * 12 / 5 <= avail;
}

bool
group_compact_eligible(const SiftAggGroup *g, const AggSet *set)
{
	SiftCompact c = {0};

	return compact_plan(g, set, &c);
}

static SiftCompact *
compact_new(const SiftAggGroup *g, const AggSet *set)
{
	const SiftAggSpec *spec = g->spec;
	SiftCompact *c;

	if ((g->dist_put != NULL && g->ndist > 0) || g->spilled || set->ht.count != 0 || set->tlht != NULL || set->spill != NULL)
		return NULL;
	c = MemoryContextAllocZero(g->cx, sizeof(SiftCompact));
	c->cx = g->cx;
	if (!compact_plan(g, set, c))
	{
		pfree(c);
		return NULL;
	}
	c->word = MemoryContextAlloc(g->cx, Max(spec->naggs, 1) * sizeof(int8));
	for (int j = 0, w = c->sum0; j < spec->naggs; j++)
	{
		const int words = state_words(&spec->agg[j]);

		c->word[j] = words > 0 ? w : -1;
		w += words;
	}
	if (c->strk >= 0 && c->kw >= 2)
		c->rowk = MemoryContextAlloc(g->cx, (Size) SIFT_VEC_LEN * c->kw * sizeof(uint64));
	cmp_init(c, cap_for(g, c->sw));
	return c;
}

/* The number of the string of row r of a text key vector */
static uint32
text_id(SiftCompact *c, const SiftAggGroup *g, const SiftVec *kv, uint16 r)
{
	if (kv->type == SVEC_DICT32)
	{
		const SiftGranuleDict *d = kv->dict;
		const uint32 code = ((const uint32 *) kv->data)[r];

		if (c->code_id[code] == CMP_NO_ID)
		{
			c->code_id[code] = cmp_intern(c, d->bytes + d->off[code], d->off[code + 1] - d->off[code]);
			c->map_filled++;
		}
		return c->code_id[code];
	}
	return cmp_intern(c, (const char *) sift_strview_bytes(&((const SiftStrView *) kv->data)[r]), ((const SiftStrView *) kv->data)[r].len);
}

/* The key words and hash of the rows of the batch (g->ikey, g->hash). */
static void
key_rows(SiftCompact *c, SiftAggGroup *g, const AggSet *set, SiftVec *const *keyvec, uint16 n)
{
	SiftVec    *kvs[SIFT_PACK_MAX_KEYS];

	if (c->kw == 1)
	{
		const SiftVec *kv = keyvec[set->kidx[0]];

		for (uint16 k = 0; k < n; k++)
		{
			const bool	valid = is_valid(kv, g->sel[k]);
			const int64 x = !valid ? 0 : c->strk == 0 ? (int64) text_id(c, g, kv, g->sel[k]) : int_at(kv, g->sel[k]);

			g->ikey[k].i64[0] = x;
			g->ikey[k].i64[1] = !valid;
			g->hash[k] = sift_aggk_hash1((uint64) x);
		}
		return;
	}
	for (int i = 0; i < set->nk; i++)
		kvs[i] = keyvec[set->kidx[i]];
	if (c->strk < 0)
	{
		sift_pack_batch(&c->pack, kvs, g->sel, n, g->hash, g->ikey);
		return;
	}
	for (uint16 k = 0; k < n; k++)
	{
		uint64	   *w = c->rowk + (size_t) k * c->kw;
		uint64		nulls = 0;

		for (int i = 0; i < c->kw; i++)
		{
			const bool	valid = is_valid(kvs[i], g->sel[k]);

			nulls |= (uint64) !valid << i;
			w[i] = !valid ? 0 : i == c->strk ? text_id(c, g, kvs[i], g->sel[k]) : (uint64) int_at(kvs[i], g->sel[k]);
		}
		w[c->strk] |= nulls << 32;
		g->hash[k] = cmp_key_hash(c, w);
	}
}

/* Whether the strings of a batch fit the budget of the table, at the peak of the arrays that grow to take them; the budget is never more than the key arena a group table spills at, which takes them in a flush */
static bool
compact_str_fits(SiftCompact *c, const SiftAggGroup *g, const SiftVec *kv, uint16 n, uint64 budget)
{
	const SiftGranuleDict *d = kv->type == SVEC_DICT32 ? kv->dict : NULL;
	Size		added = 0;
	uint32		nstr = 0;

	if (d != NULL)
	{
		codes_of_part(c, g, (const SiftKeyDict *) d);
		if (c->map_filled == d->n)
			return true;
		if (cmp_grow_peak(c, d->off[d->n], c->strm ? 0 : d->n - c->map_filled) <= budget)
			return true;
	}
	for (uint16 k = 0; k < n; k++)
	{
		const uint16 r = g->sel[k];

		if (!is_valid(kv, r))
			continue;
		if (d != NULL)
		{
			const uint32 code = ((const uint32 *) kv->data)[r];

			if (c->strm ? c->code_ent[code] >> 32 != 0 : c->code_id[code] != CMP_NO_ID)
				continue;
			added += d->off[code + 1] - d->off[code];
		}
		else
			added += ((const SiftStrView *) kv->data)[r].len;
		nstr++;
	}
	return cmp_grow_peak(c, added, c->strm ? 0 : nstr) <= budget;
}

bool
group_compact_batch(SiftAggGroup *g, AggSet *set, const SiftBatchSel *bs, SiftVec *const *keyvec, SiftVec *const *argvec)
{
	SiftCompact *c = set->cmp;
	uint64		budget;
	uint16		n;
	uint64	   *cslots[SIFT_VEC_LEN];

	if (c == NULL)
	{
		if (set->cmp_off)
			return false;
		c = compact_new(g, set);
		set->cmp_off = c == NULL;
		set->cmp = c;
		if (c == NULL)
			return false;
	}
	n = sift_aggk->mask_to_sel16(g->sel, bs->mask, bs->n_raw);
	if ((c->sum32 || c->cnt_hi) && c->rows + n >= CMP_ROWS_MAX)
	{
		compact_flush(g, set, false);
		return false;
	}
	budget = g->budget == UINT64_MAX ? UINT64_MAX : g->budget - g->dist_budget;
	if (!cmp_reserve(c, n, budget) || (c->strk >= 0 && !compact_str_fits(c, g, keyvec[set->kidx[c->strk]], n, Min(budget, sift_spill_arena_limit()))))
	{
		compact_flush(g, set, true);
		return false;
	}
	if (c->strm)
	{
		sstr_batch(c, g, keyvec[set->kidx[0]], n);
		c->rows += n;
		return true;
	}
	key_rows(c, g, set, keyvec, n);
	/* Only batch slot pointers when cmp_find cannot grow and relocate c->tab mid-batch */
	if (n >= 16 && !c->has_gid && c->nsum > 0 && c->count + n < c->cap / 2)
	{
		for (uint16 k = 0; k < n; k++)
		{
			const uint64 *key = c->rowk != NULL ? c->rowk + (size_t) k * c->kw : g->ikey[k].u64;

			if (k + CMP_AHEAD < n)
				__builtin_prefetch(c->tab + (g->hash[k + CMP_AHEAD] & c->mask) * c->sw, 1);
			cslots[k] = c->kw == 1 && g->ikey[k].i64[1] != 0 ? c->null_group : cmp_find(c, g->hash[k], key);
			/* Mark slot occupied immediately so subsequent cmp_find probes see newly inserted keys */
			cmp_count_up(c, cslots[k]);
		}
		group_compact_gid_fold(c, g, cslots, n, argvec);
	}
	else
	{
		for (uint16 k = 0; k < n; k++)
		{
			const uint64 *key = c->rowk != NULL ? c->rowk + (size_t) k * c->kw : g->ikey[k].u64;
			uint64	   *s;

			if (k + CMP_AHEAD < n)
				__builtin_prefetch(c->tab + (g->hash[k + CMP_AHEAD] & c->mask) * c->sw, 1);
			s = c->kw == 1 && g->ikey[k].i64[1] != 0 ? c->null_group : cmp_find(c, g->hash[k], key);
			if (c->has_gid)
			{
				if (cmp_count(c, s) == 0)
					s[c->gidw] = c->ngid++;
				g->gid[k] = (uint32) s[c->gidw];
			}
			cmp_count_up(c, s);
			for (int j = 0; j < g->spec->naggs; j++)
				if (c->word[j] >= 0)
					state_fold(g, &g->spec->agg[j], s + c->word[j], argvec[j], g->sel[k]);
		}
	}
	c->rows += n;
	if (c->has_gid)
	{
		g->gid_direct = true;
		for (int d = 0; d < g->ndist; d++)
			group_dist_group_rows(g, set, g->dagg[d], argvec, n);
		g->gid_direct = false;
		if (c->flush_after)
			compact_flush(g, set, false);
	}
	return true;
}

/* ---- the groups ---- */

uint64
group_compact_count(const AggSet *set, const uint64 *slot)
{
	return cmp_count(set->cmp, slot);
}

static const uint64 *
compact_next_slot(const SiftCompact *c, uint64 *at)
{
	while (*at < c->cap)
	{
		const uint64 *slot = c->tab + (*at)++ * c->sw;

		if (cmp_count(c, slot) != 0)
			return slot;
	}
	if (*at == c->cap && c->kw == 1 && cmp_count(c, c->null_group) != 0)
	{
		(*at)++;
		return c->null_group;
	}
	return NULL;
}

void
group_compact_each(const AggSet *set, AggCompactFn fn, void *arg)
{
	uint64		at = 0;
	const uint64 *slot;

	while ((slot = compact_next_slot(set->cmp, &at)) != NULL)
		fn(arg, slot);
}

const AggAcc *
group_compact_next(SiftAggGroup *g, AggSet *set, Datum *values, bool *isnull)
{
	SiftCompact *c = set->cmp;
	const uint64 *slot = compact_next_slot(c, &set->emit_at);

	if (slot == NULL)
		return NULL;
	if (c->emit_acc == NULL)
		c->emit_acc = MemoryContextAlloc(g->cx, Max(g->spec->naggs, 1) * sizeof(AggAcc));
	group_compact_key_datums(g, set, slot, values, isnull, AGG_KEYS_ALL);
	group_compact_acc(g, set, slot, c->emit_acc);
	return c->emit_acc;
}

void
group_compact_acc(const SiftAggGroup *g, const AggSet *set, const uint64 *slot, AggAcc *acc)
{
	const SiftCompact *c = set->cmp;

	for (int j = 0; j < g->spec->naggs; j++)
	{
		acc[j] = (AggAcc) {.n = (int64) cmp_count(c, slot)};
		if (g->spec->agg[j].kind == SAGG_COUNT_DISTINCT)
			acc[j] = (AggAcc) {.v0 = c->dv == NULL ? 0 : c->dv[(uint64) g->dslot[j] * c->ngid + slot[c->gidw]]};
		else if (c->word[j] >= 0)
		{
			const SiftAggCall *a = &g->spec->agg[j];
			const int	words = state_words(a);
			const uint64 *state = slot + c->word[j];

			acc[j] = (AggAcc) {0};
			memcpy(&acc[j], state, words * sizeof(uint64));
			if (words == 2 && (a->kind == SAGG_SUM || a->kind == SAGG_AVG))
				acc[j].v1 = (int64) acc[j].v0 < 0 ? -1 : 0;
		}
	}
}

/* The value of key column i of the group of a slot: false when it is NULL */
static bool
slot_key(const SiftCompact *c, const uint64 *slot, int i, int64 *x)
{
	if (c->kw == 1)
	{
		*x = (int64) slot[0];
		return slot != c->null_group;
	}
	if (c->strk >= 0)
	{
		*x = i == c->strk ? (int64) (slot[i] & UINT32_MAX) : (int64) slot[i];
		return !((slot[c->strk] >> (32 + i)) & 1);
	}
	return sift_pack_get(&c->pack, &(SiftInlineKey16) {.u64 = {slot[0], c->cnt_hi ? (uint32) slot[1] : slot[1]}}, i, x);
}

/* The string of the group of a slot of a text key whose number is id (the slot is not the NULL group) */
static void
slot_text(const SiftCompact *c, const uint64 *slot, int64 id, const char **p, uint32 *len)
{
	if (c->strm)
		sstr_slot_str(c, slot, p, len);
	else
	{
		*p = c->in.arena + c->in.str[id].off;
		*len = c->in.str[id].len;
	}
}

void
group_compact_key_datums(const SiftAggGroup *g, const AggSet *set, const uint64 *slot, Datum *values, bool *isnull, uint32 want)
{
	const SiftCompact *c = set->cmp;

	for (int i = 0; i < set->nk; i++)
	{
		const int	k = set->kidx[i];
		int64		x = 0;

		if (!((want >> k) & 1))
			continue;
		isnull[k] = !slot_key(c, slot, i, &x);
		if (isnull[k])
			values[k] = (Datum) 0;
		else if (i == c->strk)
		{
			const char *p;
			uint32		len;

			slot_text(c, slot, x, &p, &len);
			values[k] = PointerGetDatum(cstring_to_text_with_len(p, len));
		}
		else
			values[k] = group_int_datum(g->spec->key[k].typid, x);
	}
	if (g->gkeys != NULL)
		sift_agg_genkeys_resolve(g->gkeys, values, isnull, want);
}

void
group_compact_dist(AggSet *set, int dk, uint32 gid, uint64 count)
{
	SiftCompact *c = set->cmp;

	if (c->dv == NULL)
		c->dv = MemoryContextAllocZero(set->owner->cx, Max((uint64) c->ngid * set->owner->ndist, 1) * sizeof(uint64));
	c->dv[(uint64) dk * c->ngid + gid] += count;
}

void
group_compact_defer_flush(AggSet *set)
{
	set->cmp->flush_after = true;
}

/* The slots of the groups by number */
static void
by_gid_make(SiftCompact *c, const AggSet *set)
{
	if (c->by_n == c->ngid && c->by_gid != NULL)
		return;
	if (c->by_gid != NULL)
		pfree(c->by_gid);
	c->by_gid = MemoryContextAlloc(set->owner->cx, Max(c->ngid, 1) * sizeof(uint64 *));
	for (uint64 i = 0; i < c->cap; i++)
		if (cmp_count(c, c->tab + i * c->sw) != 0)
			c->by_gid[c->tab[i * c->sw + c->gidw]] = c->tab + i * c->sw;
	if (c->kw == 1 && cmp_count(c, c->null_group) != 0)
		c->by_gid[c->null_group[c->gidw]] = c->null_group;
	c->by_n = c->ngid;
}

static void
key_bytes(const SiftCompact *c, const AggSet *set, const uint64 *slot, SiftHugeBytes *buf, uint64 *nulls)
{
	*nulls = 0;
	for (int i = 0; i < set->nk; i++)
	{
		int64		x;

		if (!slot_key(c, slot, i, &x))
			*nulls |= UINT64CONST(1) << i;
		else if (i == c->strk)
		{
			const char *p;
			uint32		len;

			slot_text(c, slot, x, &p, &len);
			sift_hbytes_put(buf, &len, sizeof(uint32));
			sift_hbytes_put(buf, p, len);
		}
		else
			sift_hbytes_put(buf, &x, sizeof(x));
	}
}

void
group_compact_rowkey(AggSet *set, uint32 gid, AggRowKey *rk)
{
	SiftCompact *c = set->cmp;
	const uint64 *slot;

	by_gid_make(c, set);
	slot = c->by_gid[gid];
	if (c->strk >= 0)
	{
		sift_hbytes_reset(&set->owner->kbuf);
		key_bytes(c, set, slot, &set->owner->kbuf, &rk->nulls);
		rk->p = sift_hbytes_data(&set->owner->kbuf);
		rk->len = (uint32) set->owner->kbuf.len;
	}
	else if (c->kw == 1)
		*rk = (AggRowKey) {slot, sizeof(int64), slot == c->null_group};
	else
		*rk = (AggRowKey) {slot, sizeof(SiftInlineKey16), 0};
}

/* ---- the groups to the group table ---- */

/* The slot of a group in the group table, made with its key: an integer, a packed key, or the bytes of its columns */
static SiftAggSlot64 *
compact_upsert(SiftAggGroup *g, AggSet *set, const SiftCompact *c, const uint64 *slot)
{
	SiftAggSlot64 *s;

	sift_ht_reserve(&set->ht, 1);
	if (c->strk < 0)
	{
		SiftInlineKey16 key;
		uint64		h;

		if (c->kw == 1)
		{
			key = (SiftInlineKey16) {.i64 = {slot == c->null_group ? 0 : (int64) slot[0], slot == c->null_group}};
			h = sift_aggk_hash1((uint64) key.i64[0]);
		}
		else
		{
			key = (SiftInlineKey16) {.u64 = {slot[0], c->cnt_hi ? (uint32) slot[1] : slot[1]}};
			h = sift_pack_hash(&key);
		}
		sift_ht_upsert_batch(&set->ht, &h, &key, 1, &s);
		return s;
	}
	{
		uint64		nulls;
		bool		found;

		sift_hbytes_reset(&g->kbuf);
		key_bytes(c, set, slot, &g->kbuf, &nulls);
		return sift_ht_upsert_wide(&set->ht, sift_aggk_hash1(sift_aggk_hash_bytes(sift_hbytes_data(&g->kbuf), (uint32) g->kbuf.len) ^ nulls),
								   sift_hbytes_data(&g->kbuf), (uint32) g->kbuf.len, nulls, &found);
	}
}

void
group_compact_absorb(AggSet *into, const AggSet *from)
{
	SiftAggGroup *g = into->owner;
	const SiftCompact *c = from->cmp;
	AggAcc	   *acc = palloc(Max(g->spec->naggs, 1) * sizeof(*acc));
	const uint64 *slot;
	uint64		at = 0;

	while ((slot = compact_next_slot(c, &at)) != NULL)
	{
		AggAcc	   *dst = (AggAcc *) sift_ht_ext(&into->ht, compact_upsert(g, into, c, slot));

		group_compact_acc(from->owner, from, slot, acc);
		for (int j = 0; j < g->spec->naggs; j++)
			group_merge_acc(g, &g->spec->agg[j], &dst[j], &acc[j]);
	}
	pfree(acc);
}

typedef struct Flush
{
	AggSet	   *set;
	bool		spill;			/* the groups leave for the spill as the table is flushed because the memory is out, each time the groups hold spill_at bytes */
	uint64		spill_at;
} Flush;

static void
flush_group(void *arg, const uint64 *slot)
{
	Flush	   *f = arg;
	AggSet	   *set = f->set;

	group_compact_acc(set->owner, set, slot, (AggAcc *) sift_ht_ext(&set->ht, compact_upsert(set->owner, set, set->cmp, slot)));
	if (f->spill && group_group_bytes(set->owner) >= f->spill_at)
		group_spill_sets(set->owner);
}

/* The groups of the table into the group table: with spill, a quarter of the budget of them at a time (and never a key arena past the one a table spills at), their keys counted, while the compact table holds its own */
static void
compact_flush(SiftAggGroup *g, AggSet *set, bool spill)
{
	Flush		f = {set, spill && !set->cmp->has_gid, Min((g->budget - g->dist_budget) / 4, sift_spill_arena_limit())};
	MemoryContext old;

	if (set->cmp == NULL)
		return;
	old = MemoryContextSwitchTo(g->cx);
	sift_ht_presize(&set->ht, (uint32) Min(set->cmp->count, f.spill ? Max(f.spill_at / (g->stride + sizeof(SiftAggSlot64) + 1), 1024) : UINT32_MAX));
	if (set->cmp->has_gid)
	{
		by_gid_make(set->cmp, set);
		for (uint32 gid = 0; gid < set->cmp->ngid; gid++)
			flush_group(&f, set->cmp->by_gid[gid]);
	}
	else
		group_compact_each(set, flush_group, &f);
	group_mem_check(g, true);
	group_compact_free(set);
	set->cmp_off = true;
	MemoryContextSwitchTo(old);
}

void
group_compact_flush(SiftAggGroup *g, AggSet *set)
{
	compact_flush(g, set, false);
}

uint64
group_compact_bytes(const AggSet *set)
{
	const SiftCompact *c = set->cmp;

	return c == NULL ? 0 : cmp_bytes(c);
}

void
group_compact_free(AggSet *set)
{
	SiftCompact *c = set->cmp;

	if (c == NULL)
		return;
	cmp_free_all(c);
	if (c->emit_acc != NULL)
		pfree(c->emit_acc);
	if (c->dv != NULL)
		pfree(c->dv);
	if (c->by_gid != NULL)
		pfree(c->by_gid);
	if (c->code_id != NULL)
		pfree(c->code_id);
	if (c->code_ent != NULL)
		pfree(c->code_ent);
	if (c->rowk != NULL)
		pfree(c->rowk);
	pfree(c->word);
	pfree(c);
	set->cmp = NULL;
}
