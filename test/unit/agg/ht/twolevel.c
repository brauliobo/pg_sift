/*
 * agg/ht/twolevel.c - unit tests for ClickHouse-style two-level (256-bucket) spillable hash
 * table: auto-conversion at ~100K groups, cold-bucket eviction to single partitioned spill file,
 * and exact merge parity across all buckets.
 */
#include "postgres.h"

#include "miscadmin.h"

#include "agg/planning.h"
#include "core/cachebudget.h"
#include "test/common/pgshim.h"
#include "test/common/check.h"

static inline uint32
sift_tlht_bucket_of(uint64 hash)
{
	return SIFT_HASH_RADIX(hash, SIFT_TWOLEVEL_BITS);
}


static inline uint8 *
sift_tlht_ext(const SiftTwoLevelHT *tl, const SiftAggSlot64 *slot)
{
	if (!tl->two_level)
		return sift_ht_ext(&tl->single, slot);
	return sift_ht_ext(&tl->buckets[sift_tlht_bucket_of(slot->hash64)], slot);
}


static inline uint64
mix64(uint64 x)
{
	x += UINT64CONST(0x9E3779B97F4A7C15);
	x = (x ^ (x >> 30)) * UINT64CONST(0xBF58476D1CE4E5B9);
	x = (x ^ (x >> 27)) * UINT64CONST(0x94D049BB133111EB);
	return x ^ (x >> 31);
}

volatile sig_atomic_t InterruptPending = false;

void
ProcessInterrupts(void)
{
}

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	(void) name;
	return parent;
}

void
sift_mem_release_os(Size freed_bytes)
{
	(void) freed_bytes;
}

static void
ext_init(const SiftRadixShape *sh, SiftAggSlot64 *slot, uint8 *ext)
{
	(void) sh;
	(void) slot;
	memset(ext, 0, sizeof(uint64));
}

static void
ext_merge(const SiftRadixShape *sh, SiftAggSlot64 *dst, uint8 *dext, const SiftAggSlot64 *src, const uint8 *sext)
{
	uint64		a,
				b;

	(void) sh;
	(void) dst;
	(void) src;
	memcpy(&a, dext, sizeof(a));
	memcpy(&b, sext, sizeof(b));
	a += b;
	memcpy(dext, &a, sizeof(a));
}

static const SiftRadixShape tl_shape = {
	.ext_stride = sizeof(uint64),
	.ext_dist_off = SIFT_HT_NO_EXT,
	.init = ext_init,
	.merge = ext_merge,
};

static void
test_auto_convert_and_evict(void)
{
	const uint32 NGROUPS = SIFT_TWOLEVEL_THRESHOLD + 6000;
	SiftTwoLevelHT tl;
	SiftGroupSpill *sp;
	SiftGroupSpillIter *it;
	const SiftSaltedHT *bht;
	uint64		expected_sum = 0;
	uint64		got_groups = 0;
	uint64		got_sum = 0;
	uint32		evicted;

	sift_tlht_init(&tl, &tl_shape, 1024);
	SIFT_CHECK(!tl.two_level);

	/* Insert NGROUPS distinct keys, crossing SIFT_TWOLEVEL_THRESHOLD */
	for (uint32 i = 1; i <= NGROUPS; i++)
	{
		const SiftInlineKey16 k = {.u64 = {i, 0}};
		const uint64 h = mix64(i);
		bool		found = false;
		SiftAggSlot64 *s = sift_tlht_upsert(&tl, h, &k, &found);
		uint64		v = 0;

		SIFT_CHECK(!found);
		v = i;
		memcpy(sift_tlht_ext(&tl, s), &v, sizeof(v));
		expected_sum += i;
	}
	SIFT_CHECK(tl.two_level);
	SIFT_CHECK(tl.count == NGROUPS);

	/* Update a hot subset (first 1000 keys) so they get fresh LRU epochs */
	for (uint32 i = 1; i <= 1000; i++)
	{
		const SiftInlineKey16 k = {.u64 = {i, 0}};
		const uint64 h = mix64(i);
		bool		found = false;
		SiftAggSlot64 *s = sift_tlht_upsert(&tl, h, &k, &found);
		uint64		v = 0;

		SIFT_CHECK(found);
		memcpy(&v, sift_tlht_ext(&tl, s), sizeof(v));
		v += 10;
		memcpy(sift_tlht_ext(&tl, s), &v, sizeof(v));
		expected_sum += 10;
	}

	/* Evict coldest buckets into a single 256-bucket partitioned spill file */
	sp = sift_gspill_new(&tl_shape, UINT64_MAX);
	SIFT_CHECK(sift_gspill_nparts(sp) == SIFT_TWOLEVEL_BUCKETS);
	evicted = sift_tlht_evict_coldest(&tl, sp, sift_tlht_bytes(&tl) / 3);
	SIFT_CHECK(evicted > 0 && evicted < SIFT_TWOLEVEL_BUCKETS);

	/* Re-insert into both resident and evicted buckets, then flush all to spill and verify exact merge */
	for (uint32 i = 1; i <= 5000; i++)
	{
		const SiftInlineKey16 k = {.u64 = {i, 0}};
		const uint64 h = mix64(i);
		bool		found = false;
		SiftAggSlot64 *s = sift_tlht_upsert(&tl, h, &k, &found);
		uint64		v = 0;

		memcpy(&v, sift_tlht_ext(&tl, s), sizeof(v));
		v += 5;
		memcpy(sift_tlht_ext(&tl, s), &v, sizeof(v));
		expected_sum += 5;
	}
	sift_tlht_flush_to_spill(&tl, sp, false);
	sift_tlht_destroy(&tl);

	it = sift_gspill_iter_begin(sp, 1u << 20, true);
	while ((bht = sift_gspill_iter_next(it)) != NULL)
	{
		const SiftAggSlot64 *slot;

		SIFT_HT_FOREACH(bht, slot)
		{
			uint64		v = 0;

			memcpy(&v, sift_ht_ext(bht, slot), sizeof(v));
			got_groups++;
			got_sum += v;
		}
	}
	sift_gspill_iter_end(it);
	sift_gspill_free(sp);

	SIFT_CHECK(got_groups == NGROUPS);
	SIFT_CHECK(got_sum == expected_sum);
}

static void
test_upsert_batch_bucket_growth(void)
{
	const uint32 N = 512;
	SiftTwoLevelHT tl;
	uint64		hashes[512];
	SiftInlineKey16 keys[512];
	SiftAggSlot64 *slots[512];

	sift_tlht_init(&tl, &tl_shape, 64);
	sift_tlht_convert(&tl);
	SIFT_CHECK(tl.two_level);

	/* All keys map to bucket 7, forcing multiple bucket table growths mid-batch */
	for (uint32 i = 0; i < N; i++)
	{
		hashes[i] = (UINT64CONST(7) << 56) | (mix64(i + 1) & ((UINT64CONST(1) << 56) - 1));
		keys[i] = (SiftInlineKey16) {.u64 = {i + 1, 0}};
	}
	sift_tlht_upsert_batch(&tl, hashes, keys, N, slots);
	SIFT_CHECK(tl.count == N);
	for (uint32 i = 0; i < N; i++)
	{
		uint64		v = i + 1;

		SIFT_CHECK(slots[i] != NULL);
		SIFT_CHECK(slots[i]->key.u64[0] == i + 1);
		memcpy(sift_tlht_ext(&tl, slots[i]), &v, sizeof(v));
	}
	for (uint32 i = 0; i < N; i++)
	{
		SiftAggSlot64 *s = sift_ht_find(&tl.buckets[7], hashes[i], &keys[i]);
		uint64		v = 0;

		SIFT_CHECK(s != NULL);
		memcpy(&v, sift_ht_ext(&tl.buckets[7], s), sizeof(v));
		SIFT_CHECK(v == i + 1);
	}
	sift_tlht_destroy(&tl);
}

int
main(void)
{
	pgshim_xact_begin();
	test_auto_convert_and_evict();
	test_upsert_batch_bucket_growth();
	pgshim_xact_end();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
extern void pgshim_unreached(const char *what) __attribute__((noreturn));
void sift_par_pool_start(void) { pgshim_unreached("sift_par_pool_start"); }
void sift_par_pool_threads(void) { pgshim_unreached("sift_par_pool_threads"); }
void sift_par_pool_usable(void) { pgshim_unreached("sift_par_pool_usable"); }
void sift_par_pool_wait(void) { pgshim_unreached("sift_par_pool_wait"); }
