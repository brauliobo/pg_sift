/*
 * agg/ht/twolevel.c - ClickHouse-style two-level (256-bucket) spillable hash table (agg/ht/twolevel.h).
 */
#include "core/host.h"

#include "port/pg_bitutils.h"

#include "agg/ht/twolevel.h"
#include "core/memtrack.h"

void
sift_tlht_init(SiftTwoLevelHT *tl, const SiftRadixShape *shape, uint32 min_slots)
{
	memset(tl, 0, sizeof(*tl));
	tl->shape = *shape;
	tl->cxt = CurrentMemoryContext;
	sift_rec_table_init(&tl->single, min_slots, &tl->shape);
}

void
sift_tlht_init_from_ht(SiftTwoLevelHT *tl, const SiftRadixShape *shape, SiftSaltedHT *src)
{
	memset(tl, 0, sizeof(*tl));
	tl->shape = *shape;
	tl->cxt = src->cxt != NULL ? src->cxt : CurrentMemoryContext;
	tl->single = *src;
	tl->count = src->count;
	memset(src, 0, sizeof(*src));
	sift_tlht_convert(tl);
}

static SiftSaltedHT *
ensure_bucket(SiftTwoLevelHT *tl, uint32 b, uint32 min_slots)
{
	if (!tl->bucket_init[b])
	{
		MemoryContext old = MemoryContextSwitchTo(tl->cxt);

		sift_rec_table_init(&tl->buckets[b], Max(min_slots, (uint32) SIFT_HT_MIN_SLOTS), &tl->shape);
		MemoryContextSwitchTo(old);
		tl->bucket_init[b] = true;
	}
	return &tl->buckets[b];
}

static void
copy_slot_into(SiftSaltedHT *dst, const SiftSaltedHT *src, const SiftAggSlot64 *s)
{
	SiftAggSlot64 *ns;
	bool		found;

	if (src->key_is_wide)
	{
		uint32		klen;
		const uint8 *kb = sift_ht_wide_key(src, s, &klen);

		ns = sift_ht_upsert_wide(dst, s->hash64, kb, klen, s->key.wide.key_nulls, &found);
	}
	else
		ns = sift_ht_upsert(dst, s->hash64, &s->key, &found);
	ns->flags = s->flags;
	if (dst->inline_ext || dst->ext_stride == 0)
		ns->agg = s->agg;
	else
		memcpy(sift_ht_ext(dst, ns), sift_ht_ext(src, s), dst->ext_stride);
	/* Transfer ownership of any distinct-set pointer so src destroy does not double-free */
	if (src->ext_dist_off != SIFT_HT_NO_EXT && !src->inline_ext)
	{
		SiftDistSet **src_set = (SiftDistSet **) (sift_ht_ext(src, s) + src->ext_dist_off);

		*src_set = NULL;
	}
}

void
sift_tlht_convert(SiftTwoLevelHT *tl)
{
	uint32		per_bucket[SIFT_TWOLEVEL_BUCKETS] = {0};
	const SiftAggSlot64 *s;

	if (tl->two_level)
		return;
	SIFT_HT_FOREACH(&tl->single, s)
		per_bucket[sift_tlht_bucket_of(s->hash64)]++;
	tl->epoch++;
	SIFT_HT_FOREACH(&tl->single, s)
	{
		const uint32 b = sift_tlht_bucket_of(s->hash64);
		const uint32 init_slots = per_bucket[b] > 0 ? pg_nextpower2_32(Max(SIFT_HT_MIN_SLOTS, (per_bucket[b] * 8) / 7 + 1)) : SIFT_HT_MIN_SLOTS;
		SiftSaltedHT *bht = ensure_bucket(tl, b, init_slots);

		copy_slot_into(bht, &tl->single, s);
		tl->bucket_epoch[b] = tl->epoch;
	}
	tl->count = tl->single.count;
	sift_ht_destroy(&tl->single);
	tl->two_level = true;
}

SiftAggSlot64 *
sift_tlht_upsert(SiftTwoLevelHT *tl, uint64 hash, const SiftInlineKey16 *key, bool *found)
{
	if (!tl->two_level && tl->single.count >= SIFT_TWOLEVEL_THRESHOLD)
		sift_tlht_convert(tl);
	if (!tl->two_level)
	{
		SiftAggSlot64 *s = sift_ht_upsert(&tl->single, hash, key, found);

		if (!*found)
			tl->count++;
		return s;
	}
	{
		const uint32 b = sift_tlht_bucket_of(hash);
		SiftSaltedHT *bht = ensure_bucket(tl, b, SIFT_HT_MIN_SLOTS);
		SiftAggSlot64 *s = sift_ht_upsert(bht, hash, key, found);

		tl->bucket_epoch[b] = ++tl->epoch;
		if (!*found)
			tl->count++;
		return s;
	}
}

SiftAggSlot64 *
sift_tlht_upsert_wide(SiftTwoLevelHT *tl, uint64 hash, const void *key, uint32 len,
					  uint64 nulls, bool *found)
{
	if (!tl->two_level && tl->single.count >= SIFT_TWOLEVEL_THRESHOLD)
		sift_tlht_convert(tl);
	if (!tl->two_level)
	{
		SiftAggSlot64 *s = sift_ht_upsert_wide(&tl->single, hash, key, len, nulls, found);

		if (!*found)
			tl->count++;
		return s;
	}
	{
		const uint32 b = sift_tlht_bucket_of(hash);
		SiftSaltedHT *bht = ensure_bucket(tl, b, SIFT_HT_MIN_SLOTS);
		SiftAggSlot64 *s = sift_ht_upsert_wide(bht, hash, key, len, nulls, found);

		tl->bucket_epoch[b] = ++tl->epoch;
		if (!*found)
			tl->count++;
		return s;
	}
}

void
sift_tlht_upsert_batch(SiftTwoLevelHT *tl, const uint64 *hashes, const SiftInlineKey16 *keys,
					   uint32 n, SiftAggSlot64 **slots)
{
	if (!tl->two_level && tl->single.count + n >= SIFT_TWOLEVEL_THRESHOLD)
		sift_tlht_convert(tl);
	if (!tl->two_level)
	{
		sift_ht_upsert_batch(&tl->single, hashes, keys, n, slots);
		tl->count = tl->single.count;
		return;
	}
	tl->epoch++;
	for (uint32 i = 0; i < n; i++)
	{
		const uint32 b = sift_tlht_bucket_of(hashes[i]);
		SiftSaltedHT *bht = ensure_bucket(tl, b, SIFT_HT_MIN_SLOTS);
		const uint32 gen = bht->gen;
		bool		found;

		slots[i] = sift_ht_upsert(bht, hashes[i], &keys[i], &found);
		if (bht->gen != gen)
			for (uint32 j = 0; j < i; j++)
				if (sift_tlht_bucket_of(hashes[j]) == b)
					slots[j] = sift_ht_find(bht, hashes[j], &keys[j]);
		tl->bucket_epoch[b] = tl->epoch;
		if (!found)
			tl->count++;
	}
}

uint64
sift_tlht_bytes(const SiftTwoLevelHT *tl)
{
	uint64		total = 0;

	if (!tl->two_level)
		return sift_ht_bytes(&tl->single);
	for (uint32 b = 0; b < SIFT_TWOLEVEL_BUCKETS; b++)
		if (tl->bucket_init[b])
			total += sift_ht_bytes(&tl->buckets[b]);
	return total;
}

typedef struct BucketCand
{
	uint32		b;
	uint64		epoch;
	uint64		bytes;
} BucketCand;

static int
cand_cmp(const void *a, const void *b)
{
	const BucketCand *ca = a;
	const BucketCand *cb = b;

	/* Coldest (smallest last-access epoch) first; break ties by largest memory footprint */
	if (ca->epoch != cb->epoch)
		return ca->epoch < cb->epoch ? -1 : 1;
	return ca->bytes > cb->bytes ? -1 : (ca->bytes < cb->bytes ? 1 : 0);
}

uint32
sift_tlht_evict_coldest(SiftTwoLevelHT *tl, SiftGroupSpill *sp, uint64 target_bytes)
{
	BucketCand	cands[SIFT_TWOLEVEL_BUCKETS];
	uint32		ncand = 0;
	uint64		cur_bytes;
	uint32		evicted = 0;

	if (!tl->two_level)
		sift_tlht_convert(tl);
	cur_bytes = sift_tlht_bytes(tl);
	if (cur_bytes <= target_bytes)
		return 0;
	for (uint32 b = 0; b < SIFT_TWOLEVEL_BUCKETS; b++)
	{
		if (tl->bucket_init[b] && tl->buckets[b].count > 0 && ncand < SIFT_TWOLEVEL_BUCKETS)
			cands[ncand++] = (BucketCand) {
				.b = b,
				.epoch = tl->bucket_epoch[b],
				.bytes = sift_ht_bytes(&tl->buckets[b])
			};
	}
	if (ncand == 0)
		return 0;
	qsort(cands, ncand, sizeof(BucketCand), cand_cmp);
	for (uint32 i = 0; i < ncand && cur_bytes > target_bytes; i++)
	{
		const uint32 b = cands[i].b;
		SiftSaltedHT *bht = &tl->buckets[b];

		sift_gspill_put_bucket_ht(sp, b, bht);
		tl->count -= bht->count;
		cur_bytes -= cands[i].bytes;
		sift_ht_destroy(bht);
		tl->bucket_init[b] = false;
		tl->spilled_mask[b >> 6] |= UINT64CONST(1) << (b & 63);
		evicted++;
		tl->evictions++;
	}
	return evicted;
}

void
sift_tlht_flush_to_spill(SiftTwoLevelHT *tl, SiftGroupSpill *sp, bool only_spilled)
{
	if (!tl->two_level)
	{
		if (!only_spilled && tl->single.count > 0)
		{
			sift_gspill_put_ht(sp, &tl->single);
			sift_ht_clear(&tl->single);
			tl->count = 0;
		}
		return;
	}
	for (uint32 b = 0; b < SIFT_TWOLEVEL_BUCKETS; b++)
	{
		if (!tl->bucket_init[b])
			continue;
		if (only_spilled && !sift_tlht_bucket_spilled(tl, b))
			continue;
		if (tl->buckets[b].count > 0)
		{
			sift_gspill_put_bucket_ht(sp, b, &tl->buckets[b]);
			tl->count -= tl->buckets[b].count;
			tl->spilled_mask[b >> 6] |= UINT64CONST(1) << (b & 63);
		}
		sift_ht_destroy(&tl->buckets[b]);
		tl->bucket_init[b] = false;
	}
}

void
sift_tlht_destroy(SiftTwoLevelHT *tl)
{
	if (!tl->two_level)
		sift_ht_destroy(&tl->single);
	else
		for (uint32 b = 0; b < SIFT_TWOLEVEL_BUCKETS; b++)
			if (tl->bucket_init[b])
				sift_ht_destroy(&tl->buckets[b]);
	memset(tl, 0, sizeof(*tl));
}
