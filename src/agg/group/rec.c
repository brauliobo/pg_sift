/*
 * agg/group/rec.c - the groups of Sift Aggregate that come as records, a key and the states of its aggregates (sift_agg_group_fold_rec). A record goes into the group table, which finds the group of its
 * key and merges the states. The records of a parallel run have no two of one key, so they need no table: sift_agg_group_bulk_begin keeps them as they come, and when the groups are read they are
 * the groups, at the price of the pass that reads them (a table of them costs a probe and a state block for each, and a second pass over the table to read them out). A group table that has groups
 * of its own by then takes them in (group_bulk_settle).
 */
#include "postgres.h"

#include "agg/gpu/scan.h"
#include "agg/group/int.h"
#include "agg/group/cmp.h"
#include "agg/group/compact.h"

typedef struct AggBulk
{
	bool		open;			/* sift_agg_group_fold_rec adds to it */
	uint64		n;
	uint64		cap;
	uint64		at;				/* the next record to read */
	int64	   *key;			/* spec->nkeys of each record */
	uint64	   *nulls;
	AggAcc	   *acc;			/* spec->naggs of each */
} AggBulk;

static AggAcc
acc_of_in(const SiftAggCall *a, const SiftAggAccIn *in)
{
	AggAcc		acc = {.n = in->n,.v0 = in->v0,.v1 = in->v1};
	double		sum;

	if (in->fsum)
		acc.aux = in->aux;
	if (in->fsum || group_acc_op(a) != AGGA_SUM_F64)
		return acc;
	memcpy(&sum, &in->v0, sizeof(sum));
	return fsum_of_double(sum, in->n);
}

/* ---- the group table ---- */

/* The state of the group of the key, made when it is new (the one state of a set of no keys) */
static uint8 *
rec_state(SiftAggGroup *g, const int64 *key, const SiftAggStrIn *str, uint64 key_nulls)
{
	AggSet	   *set = &g->set[0];
	SiftAggSlot64 *slot;

	if (set->nk == 0)
		return (uint8 *) set->plain;
	group_table_only(g, set);
	if (set->tlht != NULL)
	{
		if (set->packed)
		{
			int64		x[SIFT_PACK_MAX_KEYS];

			for (int i = 0; i < set->nk; i++)
				x[i] = key[set->kidx[i]];
			g->hash[0] = sift_pack_key(&set->pack, x, key_nulls, &g->ikey[0]);
		}
		else
		{
			const int64 x = (key_nulls & 1) ? 0 : key[set->kidx[0]];

			g->ikey[0].i64[0] = x;
			g->ikey[0].i64[1] = key_nulls & 1;
			g->hash[0] = sift_aggk_hash1((uint64) x);
		}
		sift_tlht_upsert_batch(set->tlht, g->hash, g->ikey, 1, g->slots);
		return sift_tlht_ext(set->tlht, g->slots[0]);
	}
	sift_ht_reserve(&set->ht, 1);
	if (set->packed)
	{
		int64		x[SIFT_PACK_MAX_KEYS];

		for (int i = 0; i < set->nk; i++)
			x[i] = key[set->kidx[i]];
		g->hash[0] = sift_pack_key(&set->pack, x, key_nulls, &g->ikey[0]);
		sift_ht_upsert_batch(&set->ht, g->hash, g->ikey, 1, g->slots);
		slot = g->slots[0];
	}
	else if (set->wide)
	{
		bool		found;

		sift_hbytes_reset(&g->kbuf);
		for (int i = 0; i < set->nk; i++)
			if (!((key_nulls >> i) & 1))
			{
				const SiftAggStrIn *s = str != NULL ? &str[set->kidx[i]] : NULL;

				if (s != NULL && s->p != NULL)
					group_append_key_str(g, s->p, s->len);
				else
					sift_hbytes_put(&g->kbuf, &key[set->kidx[i]], sizeof(int64));
			}
		slot = sift_ht_upsert_wide(&set->ht, sift_aggk_hash1(sift_aggk_hash_bytes(sift_hbytes_data(&g->kbuf), (uint32) g->kbuf.len) ^ key_nulls),
								   sift_hbytes_data(&g->kbuf), (uint32) g->kbuf.len, key_nulls, &found);
	}
	else
	{
		const int64 x = (key_nulls & 1) ? 0 : key[set->kidx[0]];

		g->ikey[0].i64[0] = x;
		g->ikey[0].i64[1] = key_nulls & 1;
		g->hash[0] = sift_aggk_hash1((uint64) x);
		sift_ht_upsert_batch(&set->ht, g->hash, g->ikey, 1, g->slots);
		slot = g->slots[0];
	}
	return sift_ht_ext(&set->ht, slot);
}

/* ---- the bulk records ---- */

static uint64
bulk_bytes(const SiftAggSpec *spec, uint64 n)
{
	return n * (spec->nkeys * sizeof(int64) + sizeof(uint64) + spec->naggs * sizeof(AggAcc));
}

bool
sift_agg_group_bulk_begin(SiftAggGroup *g, uint64 records)
{
	const SiftAggSpec *spec = g->spec;
	AggBulk	   *b;
	MemoryContext old;

	if (g->bulk != NULL || spec->nsets != 0 || g->set[0].nk != spec->nkeys || spec->nkeys == 0 || spec->topk != 0 || g->gkeys != NULL || g->ndist != 0 || g->nfilters != 0 ||
		g->gen != NULL || bulk_bytes(spec, records) > Min(g->budget, MaxAllocSize))
		return false;
	for (int k = 0; k < spec->nkeys; k++)
		if (sift_agg_class(spec->key[k].typid) != SAGG_C_I32 && sift_agg_class(spec->key[k].typid) != SAGG_C_I64)
			return false;
	old = MemoryContextSwitchTo(g->cx);
	g->bulk = b = palloc0(sizeof(AggBulk));
	b->cap = records;
	/* check-memory: allow the records fit the budget of the group, which is under the largest allocation */
	b->key = palloc(Max(records, 1) * spec->nkeys * sizeof(int64));
	b->nulls = palloc(Max(records, 1) * sizeof(uint64));
	b->acc = palloc(Max(records, 1) * spec->naggs * sizeof(AggAcc));
	b->open = true;
	MemoryContextSwitchTo(old);
	return true;
}

void
sift_agg_group_bulk_end(SiftAggGroup *g)
{
	if (g->bulk != NULL)
		g->bulk->open = false;
}

static void
bulk_put(SiftAggGroup *g, const int64 *key, uint64 key_nulls, const SiftAggAccIn *acc)
{
	AggBulk	   *b = g->bulk;
	const SiftAggSpec *spec = g->spec;
	AggAcc	   *d = b->acc + b->n * spec->naggs;

	Assert(b->n < b->cap);
	memcpy(b->key + b->n * spec->nkeys, key, spec->nkeys * sizeof(int64));
	b->nulls[b->n++] = key_nulls;
	for (int j = 0; j < spec->naggs; j++)
	{
		const AggAcc in = acc_of_in(&spec->agg[j], &acc[j]);

		d[j] = (AggAcc) {0};
		group_merge_acc(g, &spec->agg[j], &d[j], &in);
	}
}

uint64
group_bulk_bytes(const SiftAggGroup *g)
{
	return g->bulk == NULL ? 0 : bulk_bytes(g->spec, g->bulk->cap);
}

void
group_bulk_free(SiftAggGroup *g)
{
	if (g->bulk == NULL)
		return;
	pfree(g->bulk->key);
	pfree(g->bulk->nulls);
	pfree(g->bulk->acc);
	pfree(g->bulk);
	g->bulk = NULL;
}

/* The records into the group table */
static void
bulk_flush(SiftAggGroup *g)
{
	const AggBulk *b = g->bulk;
	const SiftAggSpec *spec = g->spec;
	MemoryContext old = MemoryContextSwitchTo(g->cx);

	for (uint64 r = 0; r < b->n; r++)
	{
		uint8	   *state = rec_state(g, b->key + r * spec->nkeys, NULL, b->nulls[r]);

		for (int j = 0; j < spec->naggs; j++)
			group_merge_acc(g, &spec->agg[j], (AggAcc *) (state + g->off[j]), &b->acc[r * spec->naggs + j]);
		group_spill_if_over(g);
	}
	MemoryContextSwitchTo(old);
	group_bulk_free(g);
}

void
group_bulk_settle(SiftAggGroup *g)
{
	const AggSet *set = &g->set[0];

	if (g->bulk != NULL && (agg_set_count(set) != 0 || (set->cmp != NULL && set->cmp->count != 0) || g->spilled))
		bulk_flush(g);
}

bool
group_bulk_next(SiftAggGroup *g, Datum *values, bool *isnull)
{
	AggBulk	   *b = g->bulk;
	const SiftAggSpec *spec = g->spec;
	const AggSet *set = &g->set[0];
	const int64 *key;
	const AggAcc *acc;
	uint64		nulls;

	if (b->at == b->n)
		return false;
	key = b->key + b->at * spec->nkeys;
	acc = b->acc + b->at * spec->naggs;
	nulls = b->nulls[b->at++];
	for (int i = 0; i < set->nk; i++)
	{
		const int	k = set->kidx[i];

		isnull[k] = (nulls >> i) & 1;
		values[k] = isnull[k] ? (Datum) 0 : group_int_datum(spec->key[k].typid, key[k]);
	}
	for (int j = 0; j < spec->naggs; j++)
		values[spec->nkeys + j] = group_agg_datum(g, &spec->agg[j], &acc[j], set->mask, &isnull[spec->nkeys + j]);
	return true;
}

bool
group_bulk_any(const SiftAggGroup *g, GroupAccFn fn)
{
	const AggBulk *b = g->bulk;

	for (uint64 r = 0; b != NULL && r < b->n; r++)
		if (fn(g, g->set[0].mask, b->acc + r * g->spec->naggs))
			return true;
	return false;
}

/* ---- the records ---- */

void
sift_agg_group_fold_rec(SiftAggGroup *g, const int64 *key, const SiftAggStrIn *str, uint64 key_nulls, const SiftAggAccIn *acc)
{
	MemoryContext old = MemoryContextSwitchTo(g->cx);
	uint8	   *state;

	Assert(g->spec->nsets == 0);
	SIFT_INVARIANT(!g->frozen, "a record of states reached a table that sends the rows of its other groups away");
	g->dist_done = true;		/* a record has the count of its distinct values: its group lives in the table, not in the set of pairs, and leaves with the table when it spills */
	if (g->bulk != NULL && g->bulk->open)
	{
		bulk_put(g, key, key_nulls, acc);
		MemoryContextSwitchTo(old);
		return;
	}
	state = rec_state(g, key, str, key_nulls);
	for (int j = 0; j < g->spec->naggs; j++)
	{
		const AggAcc in = acc_of_in(&g->spec->agg[j], &acc[j]);

		if (acc[j].str != NULL)
			sift_tslot_offer(&g->tx, (SiftTextSlot *) (state + g->off[j]), g->spec->agg[j].kind == SAGG_MIN, (const char *) acc[j].str, acc[j].len, NULL, NULL);
		else
			group_merge_acc(g, &g->spec->agg[j], (AggAcc *) (state + g->off[j]), &in);
	}
	group_spill_if_over(g);
	MemoryContextSwitchTo(old);
}

/* ---- the groups of another table ---- */

/* The groups of a table of set from, each into its group of set into */
static void
absorb_table(SiftAggGroup *into, AggSet *is, const SiftAggGroup *from, const AggSet *fs, const SiftSaltedHT *ht)
{
	int64		key[SIFT_AGG_MAX_KEYS];
	SiftAggStrIn str[SIFT_AGG_MAX_KEYS];
	uint64		nulls;

	for (uint32 i = 0; i < ht->capacity; i++)
	{
		const SiftAggSlot64 *s = &ht->slots[i];
		const AggAcc *acc;
		AggAcc	   *dst;

		if (!(ht->ctrl[i] & 0x80))
			continue;
		group_slot_keys(from, fs, ht, s, key, str, &nulls);
		acc = (const AggAcc *) sift_ht_ext(ht, s);
		dst = (AggAcc *) (is->tlht != NULL ? rec_state(into, key, str, nulls) : sift_ht_ext(&is->ht, group_slot_of(into, is, &is->ht, key, str, nulls)));
		for (int j = 0; j < into->spec->naggs; j++)
			group_merge_acc(into, &into->spec->agg[j], &dst[j], &acc[j]);
	}
}

bool
sift_agg_group_absorb(SiftAggGroup *into, SiftAggGroup *from)
{
	AggSet	   *is = &into->set[0];
	AggSet	   *fs = &from->set[0];
	MemoryContext old = MemoryContextSwitchTo(into->cx);

	SIFT_INVARIANT(into->nsets == 1 && (from->spec == into->spec ||
				   (from->spec->nkeys == into->spec->nkeys && from->spec->naggs == into->spec->naggs &&
					from->spec->key == into->spec->key && from->spec->agg == into->spec->agg)),
				   "a table takes the groups of a table of its own statement and one set of keys");
	SIFT_INVARIANT(into->gkeys == NULL && from->gkeys == NULL, "a table took the groups of another whose generic keys are codes of its own dictionary");
	into->dist_done = true;		/* the groups come with the counts of their distinct values, as records do */
	if (fs->nk == 0)
	{
		for (int j = 0; j < into->spec->naggs; j++)
			group_merge_acc(into, &into->spec->agg[j], &is->plain[j], &fs->plain[j]);
		is->plain_row |= fs->plain_row;
	}
	else
	{
		group_table_only(into, is);
		if (fs->cmp != NULL)
			group_compact_absorb(is, fs);
		else if (fs->tlht != NULL)
		{
			for (uint32 b = 0; b < SIFT_TWOLEVEL_BUCKETS; b++)
				if (fs->tlht->bucket_init[b])
					absorb_table(into, is, from, fs, &fs->tlht->buckets[b]);
		}
		else
			for (const SiftSaltedHT *ht = fs->it != NULL ? group_spill_next(fs) : &fs->ht; ht != NULL; ht = fs->it != NULL ? group_spill_next(fs) : NULL)
				absorb_table(into, is, from, fs, ht);
	}
	group_spill_if_over(into);
	MemoryContextSwitchTo(old);
	return !into->spilled;
}
