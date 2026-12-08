/*
 * agg/group/spill.c - the groups of Sift Aggregate that leave for the spill when the memory of the table is out, and come back one partition at a time.
 *
 * A group whose key is a value the table holds by a code (agg/datum.h) or whose text aggregate keeps its value in the arena of the groups stands for memory the record of its
 * slot does not carry. Its record is made of its values instead (own_flush): the keys as the serialized values of their codes (the hash of the group is that of the values, so that a
 * group meets its other records whatever the codes of the table that made each), the states, and the bytes of the text aggregates. A partition is merged into a table whose codes and arena
 * are its own (own_begin gives the ones of the partition before it back), and the groups of a spill that is read back are returned from that table, one partition after another
 * (group_spill_open, group_spill_next): what the groups hold is the memory of the table and of one partition.
 */
#include "postgres.h"

#include <stdalign.h>

#include "miscadmin.h"
#include "port/pg_bitutils.h"
#include "utils/datum.h"
#include "utils/memutils.h"

#include "agg/gpu/scan.h"
#include "agg/ht/ht.h"
#include "agg/kern/kern.h"
#include "agg/group/int.h"
#include "agg/group/compact.h"
#include "agg/datum.h"
#include "agg/gen/gen.h"
#include "agg/group/compact.h"
#include "agg/group/rows.h"

#define OWN_REC		SIFT_REC_OWN
#define OWN_HDR		24			/* len and kind, the hash, the nulls of the keys */

#define SET_OF(sh)	((AggSet *) ((char *) (sh) - offsetof(AggSet, shape)))

void
group_note_peak(SiftAggGroup *g)
{
	uint64		cur = group_bulk_bytes(g) + group_dist_bytes(g);

	for (int s = 0; s < g->nsets; s++)
		if (g->set[s].nk > 0)
			cur += agg_set_bytes(&g->set[s]) + group_compact_bytes(&g->set[s]);
	if (cur > g->peak_bytes)
		g->peak_bytes = cur;
}

uint64
group_group_bytes(const SiftAggGroup *g)
{
	const uint32 chunk = group_batch_chunk_cap(g);
	uint64		bytes = g->tx.cap + (uint64) g->code_cap * (sizeof(*g->code_slots) + sizeof(*g->code_epoch)) + (g->gkeys != NULL ? sift_agg_genkeys_bytes(g->gkeys) : 0) + g->wb.cap;

	if (g->gen != NULL)
		bytes += agg_gen_bytes(g->gen);
	for (int s = 0; s < g->nsets; s++)
	{
		const AggSet *set = &g->set[s];

		if (set->nk == 0)
			continue;
		if (set->tlht != NULL)
			bytes += sift_tlht_bytes(set->tlht);
		else
		{
			const SiftSaltedHT *ht = &set->ht;

			bytes += sift_ht_bytes(ht);
			if (ht->count + chunk > ht->grow_at)
				bytes += 2 * (uint64) ht->capacity * (sizeof(SiftAggSlot64) + 1);
		}
	}
	return bytes;
}

static uint64
dist_live_bytes(const SiftAggGroup *g)
{
	uint64		bytes = 0;

	for (int s = 0; s < g->nsets; s++)
	{
		const AggSet *set = &g->set[s];

		if (set->dstate.dist != NULL)
			bytes += Max(sift_distinct_bytes(set->dstate.dist), sift_distinct_stats(set->dstate.dist)->peak_bytes);
		for (int k = 0; set->dstate.flat != NULL && k < g->ndist; k++)
			if (set->dstate.flat[k] != NULL)
				bytes += sift_du64_bytes(set->dstate.flat[k]);
		for (int k = 0; set->dstate.gflat != NULL && k < g->ndist; k++)
			if (set->dstate.gflat[k] != NULL)
				bytes += sift_du64g_bytes(set->dstate.gflat[k]);
		for (int k = 0; set->dstate.dict != NULL && k < g->ndist; k++)
			if (set->dstate.dict[k].seen != NULL)
				bytes += sift_dictseen_bytes(set->dstate.dict[k].seen);
		bytes += group_dist_tiered_live_bytes(g, set);
	}
	return bytes;
}

uint64
group_dist_live_bytes(const SiftAggGroup *g)
{
	return dist_live_bytes(g);
}

void
group_dist_note_peak(SiftAggGroup *g)
{
	const uint64 cur = dist_live_bytes(g);

	if (cur > g->dist_peak_bytes)
		g->dist_peak_bytes = cur;
}

uint64
group_dist_bytes(const SiftAggGroup *g)
{
	const uint64 cur = dist_live_bytes(g);

	return Max(g->dist_peak_bytes, cur);
}

/* The keys of a slot as group_slot_of takes them (what sift_agg_group_fold_rec is given): the integer or code of each, the strings of the text keys, and bit i of nulls for the i-th key of the set */
void
group_slot_keys(const SiftAggGroup *g, const AggSet *set, const SiftSaltedHT *ht, const SiftAggSlot64 *s, int64 *key, SiftAggStrIn *str, uint64 *nulls)
{
	*nulls = 0;
	for (int i = 0; i < set->nk; i++)
		str[set->kidx[i]] = (SiftAggStrIn) {0};
	if (set->packed)
		for (int i = 0; i < set->nk; i++)
		{
			int64		x = 0;

			if (!sift_pack_get(&set->pack, &s->key, i, &x))
				*nulls |= UINT64CONST(1) << i;
			key[set->kidx[i]] = x;
		}
	else if (!set->wide)
	{
		key[set->kidx[0]] = s->key.i64[0];
		*nulls = s->key.i64[1] != 0;
	}
	else
	{
		uint32		len;
		const uint8 *p = sift_ht_wide_key(ht, s, &len);

		*nulls = s->key.wide.key_nulls;
		for (int i = 0; i < set->nk; i++)
		{
			const int	k = set->kidx[i];

			if ((*nulls >> i) & 1)
				continue;
			if (sift_agg_class(g->spec->key[k].typid) == SAGG_C_TEXT)
			{
				uint32		n;

				memcpy(&n, p, sizeof(n));
				str[k] = (SiftAggStrIn) {(const char *) p + sizeof(n), n};
				p += sizeof(n) + n;
			}
			else
			{
				memcpy(&key[k], p, sizeof(int64));
				p += sizeof(int64);
			}
		}
	}
}

SiftAggSlot64 *
group_slot_of(SiftAggGroup *g, AggSet *set, SiftSaltedHT *ht, const int64 *key, const SiftAggStrIn *str, uint64 nulls)
{
	sift_ht_reserve(ht, 1);
	if (set->packed)
	{
		int64		x[SIFT_PACK_MAX_KEYS];

		for (int i = 0; i < set->nk; i++)
			x[i] = key[set->kidx[i]];
		g->hash[0] = sift_pack_key(&set->pack, x, nulls, &g->ikey[0]);
		sift_ht_upsert_batch(ht, g->hash, g->ikey, 1, g->slots);
		return g->slots[0];
	}
	if (set->wide)
	{
		bool		found;

		sift_hbytes_reset(&g->kbuf);
		for (int i = 0; i < set->nk; i++)
			if (!((nulls >> i) & 1))
			{
				const SiftAggStrIn *s = str != NULL ? &str[set->kidx[i]] : NULL;

				if (s != NULL && s->p != NULL)
					group_append_key_str(g, s->p, s->len);
				else
					sift_hbytes_put(&g->kbuf, &key[set->kidx[i]], sizeof(int64));
			}
		return sift_ht_upsert_wide(ht, sift_aggk_hash1(sift_aggk_hash_bytes(sift_hbytes_data(&g->kbuf), (uint32) g->kbuf.len) ^ nulls),
								   sift_hbytes_data(&g->kbuf), (uint32) g->kbuf.len, nulls, &found);
	}
	{
		const int64 x = (nulls & 1) ? 0 : key[set->kidx[0]];

		g->ikey[0].i64[0] = x;
		g->ikey[0].i64[1] = nulls & 1;
		g->hash[0] = sift_aggk_hash1((uint64) x);
		sift_ht_upsert_batch(ht, g->hash, g->ikey, 1, g->slots);
		return g->slots[0];
	}
}

static inline bool
is_generic(const SiftAggGroup *g, int k)
{
	return g->gkeys != NULL && sift_agg_genkeys_is(g->gkeys, k);
}

/* the bytes of the text aggregates of a state block: a winner that is not inline (a state of n values has its bytes in the arena of the groups) */
static inline bool
tx_external(const SiftAggCall *a, const AggAcc *acc)
{
	return group_is_text_slot(a) && acc->n > 0 && !(((const SiftTextSlot *) acc)->pad & SIFT_TSLOT_INLINE);
}

/* A record holds the bytes of a text winner once: the state of a winner equal to the one of an earlier aggregate (MIN and MAX of a group of one value) has that aggregate in its pad, from this bit, plus one */
#define TSLOT_SAME_SHIFT	1

/* the first aggregate before j whose text winner is the one of j, or -1 */
static int
same_text(const SiftAggGroup *g, const uint8 *ext, int j)
{
	const SiftAggCall *agg = g->spec->agg;
	const SiftTextSlot *a = (const SiftTextSlot *) (ext + g->off[j]);

	for (int i = 0; i < j; i++)
	{
		const SiftTextSlot *b = (const SiftTextSlot *) (ext + g->off[i]);

		if (tx_external(&agg[i], (const AggAcc *) b) && b->v1 == a->v1 && memcmp((const void *) (uintptr_t) b->v0, (const void *) (uintptr_t) a->v0, (uint32) a->v1) == 0)
			return i;
	}
	return -1;
}

/* where the bytes of the text winner of aggregate i are in a record whose states start at states and whose winners at base */
static const char *
record_text(const SiftAggGroup *g, const uint8 *states, const char *base, int i)
{
	for (int j = 0; j < i; j++)
	{
		SiftTextSlot t;

		memcpy(&t, states + g->off[j], sizeof(t));
		if (tx_external(&g->spec->agg[j], (const AggAcc *) &t) && (t.pad >> TSLOT_SAME_SHIFT) == 0)
			base += (uint32) t.v1;
	}
	return base;
}

/* The record in out, padded, with its length, kind, hash and nulls, to put */
static void
own_put(SiftHugeBytes *out, uint64 hash, uint64 nulls, SiftRecPut put, void *arg)
{
	uint32		len;

	while (out->len % 8 != 0)
		sift_hbytes_put1(out, 0);
	if (out->len > UINT32_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("a group record of %zu bytes is over 4 GB", (size_t) out->len),
						errhint("Use shorter or fewer key and aggregate columns.")));
	len = (uint32) out->len;
	memcpy(out->buf, &len, sizeof(len));
	len = OWN_REC;
	memcpy(out->buf + sizeof(uint32), &len, sizeof(len));
	memcpy(out->buf + 8, &hash, sizeof(hash));
	memcpy(out->buf + 16, &nulls, sizeof(nulls));
	put(arg, hash, out->buf, (uint32) out->len);
}

uint64
group_keys_put(const SiftAggGroup *g, const AggSet *set, const int64 *key, const SiftAggStrIn *str, uint64 nulls, SiftHugeBytes *out)
{
	uint64		hash = sift_aggk_hash1(nulls);

	for (int i = 0; i < set->nk; i++)
	{
		const int	k = set->kidx[i];
		uint64		kh;

		if ((nulls >> i) & 1)
			continue;
		if (is_generic(g, k))
		{
			kh = sift_agg_genkeys_hash(g->gkeys, k, key[k]);
			sift_agg_genkeys_put(g->gkeys, k, key[k], out);
		}
		else if (str[k].p != NULL)
		{
			kh = sift_aggk_hash_bytes(str[k].p, str[k].len);
			sift_hbytes_put(out, &str[k].len, sizeof(uint32));
			sift_hbytes_put(out, str[k].p, str[k].len);
		}
		else
		{
			kh = sift_aggk_hash1((uint64) key[k]);
			sift_hbytes_put(out, &key[k], sizeof(int64));
		}
		hash = sift_aggk_hash1(hash ^ kh);
	}
	return hash;
}

SiftAggSlot64 *
group_keys_take(SiftAggGroup *g, AggSet *set, SiftSaltedHT *ht, uint64 nulls, const char **p)
{
	const char *at = *p;
	int64		key[SIFT_AGG_MAX_KEYS];
	SiftAggStrIn str[SIFT_AGG_MAX_KEYS];

	for (int i = 0; i < set->nk; i++)
	{
		const int	k = set->kidx[i];

		str[k] = (SiftAggStrIn) {0};
		key[k] = 0;
		if ((nulls >> i) & 1)
			continue;
		if (is_generic(g, k))
			key[k] = sift_agg_genkeys_get(g->gkeys, k, &at);
		else if (sift_agg_class(g->spec->key[k].typid) == SAGG_C_TEXT)
		{
			uint32		n;

			memcpy(&n, at, sizeof(n));
			str[k] = (SiftAggStrIn) {at + sizeof(n), n};
			at += sizeof(n) + n;
		}
		else
		{
			memcpy(&key[k], at, sizeof(int64));
			at += sizeof(int64);
		}
	}
	*p = at;
	return group_slot_of(g, set, ht, key, str, nulls);
}

/* The records of every group, hashed by its keys. */
static void
own_flush(const SiftRadixShape *sh, const SiftSaltedHT *ht, SiftRecBuf *buf, SiftRecPut put, void *arg)
{
	AggSet	   *set = SET_OF(sh);
	SiftAggGroup *g = set->owner;
	const SiftAggSpec *spec = g->spec;
	SiftHugeBytes out;
	const SiftAggSlot64 *s;
	int64		key[SIFT_AGG_MAX_KEYS];
	SiftAggStrIn str[SIFT_AGG_MAX_KEYS];

	sift_hbytes_init(&out, CurrentMemoryContext);
	SIFT_HT_FOREACH(ht, s)
	{
		const uint8 *ext = sift_ht_ext(ht, s);
		uint64		nulls,
					hash;

		CHECK_FOR_INTERRUPTS();
		group_slot_keys(g, set, ht, s, key, str, &nulls);
		sift_hbytes_reset(&out);
		memset(sift_hbytes_room(&out, OWN_HDR), 0, OWN_HDR);
		out.len = OWN_HDR;
		sift_hbytes_put(&out, ext, g->stride);
		hash = group_keys_put(g, set, key, str, nulls, &out);
		for (int j = 0; j < spec->naggs; j++)
		{
			const AggAcc *acc = (const AggAcc *) (ext + g->off[j]);
			int			same;

			if (!tx_external(&spec->agg[j], acc))
				continue;
			same = same_text(g, ext, j);
			((SiftTextSlot *) (out.buf + OWN_HDR + g->off[j]))->pad = (int64) (same + 1) << TSLOT_SAME_SHIFT;
			((SiftTextSlot *) (out.buf + OWN_HDR + g->off[j]))->v0 = 0;
			if (same < 0)
				sift_hbytes_put(&out, (const void *) (uintptr_t) acc->v0, (uint32) acc->v1);
		}
		for (int j = 0; j < spec->naggs; j++)
			if (g->gen != NULL && g->gen->agg[j] != NULL)
				agg_gen_state_put(g->gen, j, (const AggAcc *) (ext + g->off[j]), &out);
		own_put(&out, hash, nulls, put, arg);
	}
	sift_hbytes_free(&out);
}

/* A record of own_flush merged into the table of m: its keys are interned in the codes of the partition, its text winners are in the arena of the partition */
static void
own_merge(const SiftRadixShape *sh, SiftRecMerge *m, const uint8 *rec)
{
	AggSet	   *set = SET_OF(sh);
	SiftAggGroup *g = set->owner;
	const SiftAggSpec *spec = g->spec;
	uint64		nulls;
	const char *at = (const char *) rec + OWN_HDR + g->stride;
	const char *first;
	AggAcc	   *src;
	uint8	   *dst;

	memcpy(&nulls, rec + 16, sizeof(nulls));
	if (m->ext_copy == NULL)
		m->ext_copy = MemoryContextAllocAligned(m->ht->cxt, g->stride, alignof(SiftI128), 0);
	src = (AggAcc *) m->ext_copy;
	memcpy(src, rec + OWN_HDR, g->stride);
	dst = sift_ht_ext(m->ht, group_keys_take(g, set, m->ht, nulls, &at));
	first = at;
	for (int j = 0; j < spec->naggs; j++)
		if (group_is_text_slot(&spec->agg[j]) && src[j].n > 0)
		{
			const SiftTextSlot *t = (const SiftTextSlot *) &src[j];
			const bool inl = (t->pad & SIFT_TSLOT_INLINE) != 0;
			const int64 same = t->pad >> TSLOT_SAME_SHIFT;
			const char *bytes = inl ? (const char *) &t->v0 : same > 0 ? record_text(g, rec + OWN_HDR, first, (int) same - 1) : at;

			group_ext_merge_text(g, &spec->agg[j], (AggAcc *) (dst + g->off[j]), &src[j], bytes);
			if (!inl && same == 0)
				at += (uint32) t->v1;
		}
	for (int j = 0; j < spec->naggs; j++)
		if (g->gen != NULL && g->gen->agg[j] != NULL)
			at = agg_gen_state_take(g->gen, j, (AggAcc *) (dst + g->off[j]), &src[j], at);
		else if (!group_is_text_slot(&spec->agg[j]))
			group_merge_acc(g, &spec->agg[j], (AggAcc *) (dst + g->off[j]), &src[j]);
	group_mem_check(g, false);
}

/* Text states of ungrouped aggregates outlive the arena. Copy their values before clearing it. */
static void
tx_reset(SiftAggGroup *g)
{
	const SiftAggSpec *spec = g->spec;
	MemoryContext tmp = AllocSetContextCreate(g->cx, "sift agg text winners", ALLOCSET_SMALL_SIZES);
	char	  **keep = MemoryContextAllocZero(tmp, Max(g->nsets * spec->naggs, 1) * sizeof(char *));

	for (int s = 0; s < g->nsets; s++)
		for (int j = 0; j < spec->naggs && g->set[s].nk == 0; j++)
		{
			AggAcc	   *acc = &g->set[s].plain[j];

			if (tx_external(&spec->agg[j], acc))
				keep[s * spec->naggs + j] = memcpy(MemoryContextAlloc(tmp, (uint32) acc->v1), (const void *) (uintptr_t) acc->v0, (uint32) acc->v1);
		}
	sift_tarena_reset(&g->tx);
	for (int s = 0; s < g->nsets; s++)
		for (int j = 0; j < spec->naggs && g->set[s].nk == 0; j++)
			if (keep[s * spec->naggs + j] != NULL)
			{
				SiftTextSlot *t = (SiftTextSlot *) &g->set[s].plain[j];
				const int64 n = t->n;

				t->pad = 0;
				sift_tslot_set(&g->tx, t, keep[s * spec->naggs + j], (uint32) t->v1);
				t->n = n;
			}
	MemoryContextDelete(tmp);
}

static void
recycle_sets(SiftAggGroup *g)
{
	SIFT_INVARIANT(!g->spilled, "a state whose tables went to the spill was recycled");
	SIFT_INVARIANT(!g->fold_owed, "a state was recycled before its grouping sets were summed");
	for (int s = 0; s < g->nsets; s++)
	{
		AggSet	   *set = &g->set[s];

		group_compact_free(set);
		if (set->nk == 0)
			memset(set->plain, 0, Max(g->spec->naggs, 1) * sizeof(AggAcc));
		else
			sift_ht_clear(&set->ht);
		set->plain_row = false;
		set->emitted = false;
		set->last_ng = set->last_n = set->gid_skip = 0;
	}
	g->fold_off = false;
	group_dist_recycle(g);
	group_bulk_free(g);
}

void
group_reset_state(SiftAggGroup *g, AggResetMode mode)
{
	SIFT_INVARIANT(mode == AGG_RESET_SPILL || !g->codes_in_flight, "the values of the groups were given back while a batch holds their codes");
	if (mode == AGG_RESET_RECYCLE)
		recycle_sets(g);
	else if (mode == AGG_RESET_EXPORT)
		for (int s = 0; s < g->nsets; s++)
			if (g->set[s].nk > 0)
				sift_ht_shrink_to(&g->set[s].ht, SIFT_SPILL_LOCAL_CAP);
	if (g->gkeys != NULL && !g->codes_in_flight)
		sift_agg_genkeys_reset(g->gkeys);
	if (g->gen != NULL && mode == AGG_RESET_RECYCLE)
		agg_gen_restart(g->gen);
	else if (g->gen != NULL)
		agg_gen_release(g->gen);
	if (mode == AGG_RESET_SPILL)
		tx_reset(g);
	else
		sift_tarena_reset(&g->tx);
}

/* The values the groups of the tables point to are given back when no table of the state holds a code or an offset into them (a compact table holds codes, a locked one does not spill) */
static void
values_reset(SiftAggGroup *g)
{
	for (int s = 0; s < g->nsets; s++)
		if (g->set[s].cmp != NULL || (g->set[s].nk > 0 && g->set[s].ht.count > 0))
			return;
	group_reset_state(g, AGG_RESET_SPILL);
}

static void
own_begin(const SiftRadixShape *sh)
{
	values_reset(SET_OF(sh)->owner);
}

/* The bytes of the values the groups point to: the strings of MIN and MAX, the keys of generic types, the states of generic aggregates */
static uint64
values_held(const SiftAggGroup *g)
{
	return g->tx.cap + (g->gkeys != NULL ? sift_agg_genkeys_bytes(g->gkeys) : 0) + (g->gen != NULL ? agg_gen_bytes(g->gen) : 0);
}

static uint64
own_held(const SiftRadixShape *sh)
{
	return values_held(SET_OF(sh)->owner);
}

/* every group is in a table that spills */
static bool
all_keyed(const SiftAggGroup *g)
{
	for (int s = 0; s < g->nsets; s++)
		if (g->set[s].nk == 0 || g->set[s].ht.lock_at != 0)
			return false;
	return true;
}

bool
group_states_spill(const SiftAggGroup *g)
{
	return all_keyed(g) && (g->gen == NULL || agg_gen_can_spill(g->gen));
}

uint64
group_presize_room(const SiftAggGroup *g, const AggSet *set, uint64 max_presize)
{
	const uint64 sbytes = sizeof(SiftAggSlot64) + 1;
	const uint64 per_group = sbytes + (set->ht.inline_ext ? 0 : g->stride);
	const uint64 avail = g->budget > g->dist_budget ? g->budget - g->dist_budget : 0;
	const uint64 nsets = Max((uint64) g->nsets, 1);
	const uint64 cap_bytes = g->budget == UINT64_MAX ? UINT64_MAX :
		(group_states_spill(g) && avail >= 1024 * 1024 ? avail * 9 / 16 : avail / 4) / nsets;
	const uint64 fit = cap_bytes == UINT64_MAX ? max_presize * 2 : cap_bytes / per_group;
	const uint64 max_cap = fit <= SIFT_HT_MIN_SLOTS ? 0 :
		pg_prevpower2_32((uint32) Min(fit, max_presize * 2));

	return max_cap * SIFT_HT_MAX_LOAD_NUM / SIFT_HT_MAX_LOAD_DEN;
}

void
group_mem_begin(SiftAggGroup *g)
{
	sift_mem_init_sub(&g->mt, group_states_spill(g) ? "agg_group" : "agg_group_nospill", g->cx, false, g->budget);
}

/* A participant of a parallel run holds what it may before it hands its groups over (sift_agg_group_scan_sink): no budget of its own to check */
void
group_mem_check(SiftAggGroup *g, bool exact)
{
	if (g->budget == UINT64_MAX)
		return;
	if (exact)
		sift_mem_assert_within(&g->mt);
	else
		sift_mem_assert_sampled(&g->mt);
}

void
group_spill_own(SiftAggGroup *g)
{
	const SiftAggSpec *spec = g->spec;
	bool		values = g->gkeys != NULL || g->gen != NULL;

	for (int j = 0; j < spec->naggs; j++)
		values |= group_is_text_slot(&spec->agg[j]);
	if (!values || (g->gen != NULL && !group_states_spill(g)))
		return;
	g->own_recs = true;
	for (int s = 0; s < g->nsets; s++)
	{
		g->set[s].shape.flush = own_flush;
		g->set[s].shape.merge_rec = own_merge;
		g->set[s].shape.part_begin = own_begin;
		g->set[s].shape.held = own_held;
	}
}

/*
 * Per-set buffer budget passed to the single-BufFile SiftGroupSpill (actual staging RAM is
 * Max(buffer_budget / 2, 64KB) + BLCKSZ, bounded to ~264KB per set).
 */
static inline int
spill_active_sets(const SiftAggGroup *g)
{
	return (g->fold >= 0 && !g->fold_off) ? 1 : g->nsets;
}

static uint64
spill_io_budget(const SiftAggGroup *g)
{
	const int	active = spill_active_sets(g);
	const uint64 avail = g->budget > g->dist_budget ? g->budget - g->dist_budget : 0;
	const uint64 io_per_set = Min((avail / 2) / active,
								  (uint64) SIFT_SPILL_PARTS * (SIFT_SPILL_STAGE_BYTES + BLCKSZ));

	return (uint64) active * io_per_set;
}

/*
 * Memory budget reserved for the resident combining hash tables once spilling starts:
 * keep the work_mem budget minus the single-file spill staging buffer active instead
 * of shrinking to a fixed 4K-slot cliff, while preserving tight_work_mem ceilings.
 */
static uint64
spill_cache_budget(const SiftAggGroup *g)
{
	const uint64 avail = g->budget > g->dist_budget ? g->budget - g->dist_budget : 0;
	const uint64 total_io = spill_io_budget(g);

	return avail > total_io + (avail / 4) ? avail - total_io : avail / 2;
}

static uint32
spill_local_cap(const SiftAggGroup *g)
{
	const int	active = spill_active_sets(g);
	const uint64 per_slot = sizeof(SiftAggSlot64) + 1 + g->stride;
	const uint64 avail = g->budget > g->dist_budget ? g->budget - g->dist_budget : 0;
	const uint64 total_io = spill_io_budget(g);
	const uint64 bytes = avail > total_io + (avail / 4) ? (avail - total_io) / active : avail / active / 4;
	const uint64 floor = active == 1 || bytes / per_slot >= SIFT_SPILL_LOCAL_CAP ? SIFT_SPILL_LOCAL_CAP : SIFT_HT_MIN_SLOTS;
	const uint64 slots = Max(floor, Min(bytes / per_slot, (uint64) 1 << 30));

	return pg_prevpower2_32((uint32) slots);
}

uint16
group_batch_chunk_cap(const SiftAggGroup *g)
{
	const uint32 cap = spill_local_cap(g);

	return (uint16) Min((uint32) SIFT_VEC_LEN, Max(cap / 2, (uint32) SIFT_HT_MIN_SLOTS / 2));
}

static bool
tlht_eligible(const SiftAggGroup *g, const AggSet *set)
{
	const uint64 avail = g->budget > g->dist_budget ? g->budget - g->dist_budget : 0;
	const uint64 per_slot = sizeof(SiftAggSlot64) + 1 + (set->shape.inline_ext ? 0 : g->stride);
	const uint64 min_bytes = (uint64) SIFT_TWOLEVEL_BUCKETS * SIFT_HT_MIN_SLOTS * per_slot + sizeof(SiftTwoLevelHT);

	return g->nsets == 1 && set->nk > 0 && !set->wide && set->ht.lock_at == 0 &&
		set->cmp == NULL && !g->own_recs && g->ndist == 0 && g->gen == NULL &&
		!g->frozen && g->gkeys == NULL && !g->may_overflow && !g->merge_raises &&
		g->spec->par_strategy == 0 && set->shape.flush == NULL && g->budget != UINT64_MAX && avail >= min_bytes * 2;
}

static void
group_try_twolevel(SiftAggGroup *g, AggSet *set)
{
	const uint64 avail = g->budget > g->dist_budget ? g->budget - g->dist_budget : 0;

	if (set->tlht != NULL || !tlht_eligible(g, set))
		return;
	if (set->ht.count < 4096)
		return;
	if (set->ht.count < SIFT_TWOLEVEL_THRESHOLD && sift_ht_bytes(&set->ht) < avail / 3)
		return;
	{
		MemoryContext old = MemoryContextSwitchTo(g->cx);

		set->tlht = MemoryContextAllocZero(g->cx, sizeof(SiftTwoLevelHT));
		sift_tlht_init_from_ht(set->tlht, &set->shape, &set->ht);
		g->used_twolevel = true;
		MemoryContextSwitchTo(old);
	}
	group_note_peak(g);
}

static void
group_spill_twolevel(SiftAggGroup *g, AggSet *set)
{
	const uint64 target = spill_cache_budget(g) / 2;

	group_note_peak(g);
	if (set->spill == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(g->cx);

		set->spill = sift_gspill_new(&set->shape, spill_io_budget(g) / spill_active_sets(g));
		MemoryContextSwitchTo(old);
	}
	sift_tlht_evict_coldest(set->tlht, set->spill, target);
	g->spilled = true;
}

static void
release_set_text(SiftAggGroup *g, const SiftSaltedHT *ht)
{
	for (int j = 0; j < g->spec->naggs; j++)
	{
		if (!group_is_text_slot(&g->spec->agg[j]))
			continue;
		for (uint32 i = sift_ht_next_occupied(ht, 0); i < ht->capacity; i = sift_ht_next_occupied(ht, i + 1))
		{
			const SiftTextSlot *slot = (const SiftTextSlot *) (sift_ht_ext(ht, &ht->slots[i]) + g->off[j]);

			if (slot->n > 0 && !(slot->pad & SIFT_TSLOT_INLINE))
				sift_tarena_resize(&g->tx, (void *) (uintptr_t) slot->v0, (Size) slot->pad >> 8, 0);
		}
	}
}

void
group_spill_set(SiftAggGroup *g, AggSet *set)
{
	const uint32 cap = spill_local_cap(g);

	group_note_peak(g);
	if (set->tlht != NULL)
	{
		if (set->tlht->count == 0)
			return;
		if (set->spill == NULL)
		{
			MemoryContext old = MemoryContextSwitchTo(g->cx);

			set->spill = sift_gspill_new(&set->shape, spill_io_budget(g) / spill_active_sets(g));
			MemoryContextSwitchTo(old);
		}
		sift_tlht_flush_to_spill(set->tlht, set->spill, false);
		g->spilled = true;
		return;
	}
	if (set->nk == 0 || set->ht.lock_at != 0)
		return;
	if (set->ht.count == 0)
	{
		if (set->ht.capacity > cap)
			sift_ht_shrink_to(&set->ht, cap);
		return;
	}
	group_dist_enter_spill(g, set);
	if (set->spill == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(g->cx);

		set->spill = sift_gspill_new(&set->shape, spill_io_budget(g) / spill_active_sets(g));
		MemoryContextSwitchTo(old);
	}
	g->spill_overflow |= g->may_overflow && group_ht_any(g, set->mask, &set->ht, group_acc_may_overflow);
	sift_gspill_put_ht(set->spill, &set->ht);
	release_set_text(g, &set->ht);
	sift_ht_clear(&set->ht);
	sift_ht_shrink_to(&set->ht, cap);
	g->spilled = true;
}

void
group_spill_sets(SiftAggGroup *g)
{
	if (g->fold_owed && !g->fold_off)
	{
		const uint32 cap = spill_local_cap(g);

		group_spill_set(g, &g->set[g->fold]);
		for (int s = 0; s < g->nsets; s++)
			if (s != g->fold && g->set[s].nk > 0 && g->set[s].ht.lock_at == 0 &&
				g->set[s].ht.count == 0 && g->set[s].ht.capacity > cap)
				sift_ht_shrink_to(&g->set[s].ht, cap);
	}
	else
		for (int s = 0; s < g->nsets; s++)
			group_spill_set(g, &g->set[s]);
}

void
group_spill_all(SiftAggGroup *g)
{
	group_spill_sets(g);
	if (g->own_recs)
		values_reset(g);
}

/* The bytes that grow with the groups and leave with them: the wide keys and the state blocks of the tables, and the values of the groups when they spill too */
static uint64
group_payload(const SiftAggGroup *g)
{
	uint64		bytes = g->own_recs ? values_held(g) : 0;

	for (int s = 0; s < g->nsets; s++)
		if (g->set[s].nk > 0)
			bytes += (uint64) g->set[s].ht.ext_cap * g->set[s].ht.ext_stride + g->set[s].ht.arena_cap;
	return bytes;
}

/* The lowered allocation limit lets tests exercise wide-key spills with small inputs. */
static bool
arena_full(const SiftAggGroup *g)
{
	const uint64 limit = sift_spill_arena_limit();

	if (limit < MaxAllocSize / 2)
		for (int s = 0; s < g->nsets; s++)
			if (g->set[s].nk > 0 && g->set[s].ht.arena_cap >= limit)
				return true;
	return false;
}

/*
 * Once spilling has begun, the resident hash tables act as work_mem-sized combining caches
 * (spill_local_cap(g) slots each): flush them as soon as a table fills up or tables+payload
 * outgrow the combining cache budget, avoiding both thrashing on small tables and unbounded
 * per-set slot growth across many grouping sets.
 */
static bool
in_local_tables(const SiftAggGroup *g)
{
	const uint32 cap = spill_local_cap(g);
	const uint32 chunk = group_batch_chunk_cap(g);

	for (int s = 0; s < g->nsets; s++)
	{
		const AggSet *set = &g->set[s];

		if (set->nk == 0)
			continue;
		if (set->tlht != NULL)
		{
			if (sift_tlht_bytes(set->tlht) > spill_cache_budget(g))
				return false;
			continue;
		}
		if (set->ht.capacity > cap || (set->ht.capacity >= cap && set->ht.count + chunk > set->ht.grow_at))
			return false;
	}
	return group_payload(g) <= spill_cache_budget(g) && !arena_full(g);
}

static bool
over_budget(const SiftAggGroup *g)
{
	return arena_full(g) || group_group_bytes(g) > g->budget - g->dist_budget;
}

/* MEM[MEM-AGG-02]: SiftAggGroup spill budget check (group_bytes of allocated memory against budget - dist_budget; a spill retains a work_mem-proportional combining cache minus spill I/O buffers) */
void
group_spill_if_over(SiftAggGroup *g)
{
	bool		has_ht = false;

	group_note_peak(g);
	group_mem_check(g, false);
	if (g->frozen || group_rows_sorting(g))
		return;
	if (g->nsets == 1)
		group_try_twolevel(g, &g->set[0]);
	if (g->nsets == 1 && g->set[0].tlht != NULL)
	{
		if (sift_tlht_bytes(g->set[0].tlht) > spill_cache_budget(g))
			group_spill_twolevel(g, &g->set[0]);
		return;
	}
	if (g->spilled)
	{
		if (in_local_tables(g))
			return;
	}
	else if (!over_budget(g))
		return;
	for (int s = 0; s < g->nsets; s++)
		has_ht |= g->set[s].nk > 0;
	if (!has_ht)
		return;
	if (g->gen != NULL && !group_states_spill(g))
	{
		if (!group_can_freeze(g))
			agg_gen_no_spill(g->gen);
		group_freeze(g);
		return;
	}
	if (g->fold_owed && !g->fold_off)
		group_spill_set(g, &g->set[g->fold]);
	else
		group_spill_all(g);
}

void
group_rows_if_over(SiftAggGroup *g, uint64 arena_cap)
{
	const uint64 lim = g->budget - g->dist_budget;
	uint64		bytes,
				growth;

	if (g->frozen)
	{
		group_rows_spill_if_grown(g);
		group_mem_check(g, false);
		return;
	}
	if (g->nsets == 1 && !group_rows_sorting(g))
		group_try_twolevel(g, &g->set[0]);
	group_note_peak(g);
	bytes = group_group_bytes(g);
	growth = g->tx.cap - Min(g->tx.cap, arena_cap);
	/* Freezing stops new groups; an overage from growing values or an active two-level HT needs a state spill. */
	if (!group_rows_sorting(g) && g->set[0].tlht == NULL && bytes - growth > lim && bytes <= lim + lim / 2 && !arena_full(g) && group_rows_cheaper(g))
		group_freeze(g);
	else
		group_spill_if_over(g);
}

void
group_spill_open(SiftAggGroup *g)
{
	group_note_peak(g);
	for (int s = 0; s < g->nsets; s++)
		if (g->set[s].nk > 0)
		{
			if (g->set[s].tlht != NULL)
			{
				sift_tlht_destroy(g->set[s].tlht);
				pfree(g->set[s].tlht);
				g->set[s].tlht = NULL;
			}
			else
				sift_ht_destroy(&g->set[s].ht);
			if (g->set[s].spill != NULL)
				g->set[s].it = sift_gspill_iter_begin(g->set[s].spill, g->budget / 4 * 3, true);
		}
}

static uint64
vec_row_bytes(const SiftVec *v, uint16 r)
{
	if (v == NULL || !is_valid(v, r))
		return 0;
	if (v->type == SVEC_STRVIEW)
		return sizeof(uint32) + ((const SiftStrView *) v->data)[r].len;
	if (v->type == SVEC_DICT32)
	{
		const SiftGranuleDict *d = v->dict;
		const uint32 c = ((const uint32 *) v->data)[r];

		return sizeof(uint32) + (d->off[c + 1] - d->off[c]);
	}
	if (v->type == SVEC_DATUM && !v->typbyval)
		return datumGetSize(((const Datum *) v->data)[r], false, v->typlen);
	return sizeof(int64);
}

uint64
group_wide_row_bytes(const SiftAggGroup *g, const AggSet *set, SiftVec *const *keyvec, SiftVec *const *argvec, uint16 r)
{
	uint64		bytes = 0;

	if (set->wide)
		for (int i = 0; i < set->nk; i++)
			bytes += vec_row_bytes(keyvec[set->kidx[i]], r);
	if (g->own_recs)
		for (int j = 0; j < g->spec->naggs; j++)
			if (group_is_text_slot(&g->spec->agg[j]) || group_is_gen(&g->spec->agg[j]))
				bytes += vec_row_bytes(argvec[j], r);
	return bytes;
}

const SiftSaltedHT *
group_spill_next(AggSet *set)
{
	set->emit_at = 0;
	set->out = set->it != NULL ? sift_gspill_iter_next(set->it) : NULL;
	return set->out;
}
