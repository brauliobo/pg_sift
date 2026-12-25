/*
 * test/unit/col/f2/tier_cache.c - the local cache of the tiered parts through its C interface (col/f2/tier/cache.c, engine in sift-f2-tier): the index stays within the
 * budget, also while a peer holds the lock of the directory or the directory is gone, the listing and the eviction take a cancel, adjacent chunks share one request,
 * and the backends of one directory share one budget.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <dirent.h>
#include <sys/file.h>

#include "test/common/bench.h"
#include "test/common/pgshim.h"
#include "col/f2/tier/cache_int.h"
#include "core/shm/dsmreg.h"

volatile sig_atomic_t InterruptPending = 0;

static int	interrupts;

void
ProcessInterrupts(void)
{
	interrupts++;
}

/* No shared memory here: the file cache works from its directory alone, and the quota of a directory is one block of the process */
void *
sift_dsm_try(const char *name, Size size, SiftDsmInit init)
{
	static void *quota;

	if (strstr(name, "quota") == NULL)
		return NULL;
	if (quota == NULL)
	{
		quota = calloc(1, size);
		SIFT_DSM_INIT_CALL(init, quota);
	}
	return quota;
}

int
sift_tranche_shared(const char *name)
{
	return 1;
}

bool
AcquireExternalFD(void)
{
	return true;
}

void
ReleaseExternalFD(void)
{
}

enum { CHUNK = 4096, NCHUNKS = 64, BUDGET_CHUNKS = 256, TRAILER = 8 };

static int	gets;

static SiftTierStatus
fake_get(SiftTierBackend *be, const char *key, uint64 off, uint64 len, void *dst, SiftTierErr *err)
{
	gets++;
	for (uint64 i = 0; i < len; i++)
		((uint8 *) dst)[i] = (uint8) ((off + i) * 7);
	return SIFT_TIER_OK;
}

static int batches;

static SiftTierStatus
fake_get_batch(SiftTierBackend *be, const SiftTierRangeGet *batch, int n, SiftTierErr *err)
{
	batches++;
	for (int i = 0; i < n; i++)
		fake_get(be, batch[i].key, batch[i].off, batch[i].len, batch[i].dst, err);
	return SIFT_TIER_OK;
}

static const SiftTierBackendOps fake_ops = {.get = fake_get, .get_batch = fake_get_batch};

static SiftTierCache *
scratch_cache(char *dir, uint32 budget_chunks)
{
	SiftTierErr err = {0};
	SiftTierCache *c;

	SIFT_CHECKF(mkdtemp(dir) != NULL, "a scratch directory");
	c = sift_tier_cache_open_ext(dir, (uint64) budget_chunks * CHUNK, CHUNK, false, &err);
	SIFT_CHECKF(c != NULL, "the cache opens");
	return c;
}

static void
scratch_drop(SiftTierCache *c, const char *dir)
{
	char		cmd[64];

	sift_tier_cache_close(c);
	snprintf(cmd, sizeof(cmd), "rm -rf %s", dir);
	SIFT_CHECKF(system(cmd) == 0, "the scratch directory goes");
}

static void
read_chunks(SiftTierCache *c, int from, int n)
{
	SiftTierBackend be = {.ops = &fake_ops};
	SiftTierPartRef ref = {.byte_len = (uint64) 1024 * CHUNK,.obj_hash = {0x4321, 0x8765}};
	SiftTierErr err = {0};
	char		buf[CHUNK];

	for (int i = from; i < from + n; i++)
		SIFT_CHECKF(sift_tier_cache_read_staged(c, &be, "k", &ref, (uint64) i * CHUNK, CHUNK, buf, NULL, &err) == SIFT_TIER_OK, "a miss reads");
}

static void
test_cached_chunks_are_not_fetched_again(void)
{
	char		dir[] = "/tmp/sift-unit-tier-cache-XXXXXX";
	SiftTierCache *c = scratch_cache(dir, BUDGET_CHUNKS);
	int			before = gets;

	read_chunks(c, 0, NCHUNKS);
	SIFT_CHECKF(gets - before == NCHUNKS, "each miss fetched once (%d)", gets - before);
	read_chunks(c, 0, NCHUNKS);
	SIFT_CHECKF(gets - before == NCHUNKS, "the second read fetched nothing (%d)", gets - before);
	scratch_drop(c, dir);
}

static void
check_within_budget(SiftTierCache *c, uint64 budget)
{
	uint64		held = sift_tier_cache_stats(c)->resident_chunks;

	SIFT_CHECKF(held <= budget, "the index holds %llu chunks, the budget %llu", (unsigned long long) held, (unsigned long long) budget);
}

static void
test_full_cache_stays_within_budget(void)
{
	char		dir[] = "/tmp/sift-unit-tier-cache-XXXXXX";
	SiftTierCache *c = scratch_cache(dir, 16);

	read_chunks(c, 0, 128);
	check_within_budget(c, 16);
	scratch_drop(c, dir);
}

/* While a peer holds the lock of the directory, a backend does not wait for it and keeps its own chunks to the budget */
static void
test_peer_lock_keeps_budget(void)
{
	char		dir[] = "/tmp/sift-unit-tier-cache-XXXXXX";
	SiftTierCache *c = scratch_cache(dir, 16);
	int			peer = open(dir, O_RDONLY | O_DIRECTORY);

	SIFT_CHECKF(peer >= 0 && flock(peer, LOCK_EX | LOCK_NB) == 0, "the peer holds the lock of the directory");
	read_chunks(c, 0, 64);
	check_within_budget(c, 16);
	close(peer);
	scratch_drop(c, dir);
}

/* The listing of a directory of many chunks and the eviction that follows take a cancel */
static void
test_listing_and_eviction_take_a_cancel(void)
{
	char		dir[] = "/tmp/sift-unit-tier-cache-XXXXXX";
	SiftTierCache *c = scratch_cache(dir, 64);
	SiftTierErr err = {0};

	read_chunks(c, 0, 64);
	sift_tier_cache_close(c);
	interrupts = 0;
	InterruptPending = 1;
	c = sift_tier_cache_open_ext(dir, (uint64) 16 * CHUNK, CHUNK, false, &err);
	InterruptPending = 0;
	SIFT_CHECKF(c != NULL, "the cache opens again");
	SIFT_CHECKF(interrupts >= 64 + 48, "a listing of 64 chunks and an eviction of 48 checked for a cancel %d times", interrupts);
	scratch_drop(c, dir);
}

/* A directory that is gone (or that the server may not open) does not stop the reads: the cache evicts from the index it has */
static void
test_directory_that_is_gone_keeps_budget(void)
{
	char		dir[] = "/tmp/sift-unit-tier-cache-XXXXXX";
	SiftTierCache *c = scratch_cache(dir, 16);
	char		cmd[64];

	read_chunks(c, 0, 8);
	snprintf(cmd, sizeof(cmd), "rm -rf %s", dir);
	SIFT_CHECKF(system(cmd) == 0, "the directory goes");
	read_chunks(c, 8, 32);
	check_within_budget(c, 16);
	SIFT_CHECKF(mkdir(dir, 0700) == 0, "the directory is made again");
	scratch_drop(c, dir);
}

static void
test_adjacent_fill_and_slice_hits(void)
{
	char dir[] = "/tmp/sift-unit-tier-cache-XXXXXX";
	SiftTierCache *c = scratch_cache(dir, 32);
	SiftTierBackend be = {.ops = &fake_ops};
	SiftTierPartRef ref = {.byte_len = 4 * CHUNK, .obj_hash = {0x23, 0x45}};
	SiftTierErr err = {0};
	char out[4 * CHUNK];
	int before = gets;

	SIFT_CHECKF(sift_tier_cache_read_staged(c, &be, "k", &ref, 0, sizeof(out), out, NULL, &err) == SIFT_TIER_OK, "a cold range reads");
	SIFT_CHECKF(gets - before == 1, "four adjacent chunks share a range request");
	for (size_t i = 0; i < sizeof(out); i++)
		SIFT_CHECKF((uint8) out[i] == (uint8) (i * 7), "byte %zu matches", i);
	before = gets;
	for (int i = 1; i <= 8; i++)
	{
		SIFT_CHECKF(sift_tier_cache_read_staged(c, &be, "k", &ref, i, 1, out, NULL, &err) == SIFT_TIER_OK, "a warm slice reads");
		SIFT_CHECKF((uint8) out[0] == i * 7, "slice %d matches", i);
	}
	SIFT_CHECKF(gets == before, "eight slice hits fetched nothing (%d)", gets - before);
	DIR *d = opendir(dir);
	int shards = 0;
	struct dirent *entry;

	while ((entry = readdir(d)) != NULL)
		shards += strlen(entry->d_name) == 2 && strspn(entry->d_name, "0123456789abcdef") == 2;
	closedir(d);
	SIFT_CHECKF(shards >= 4 && shards <= 256, "the four pieces use hexadecimal shards (%d)", shards);
	scratch_drop(c, dir);
}

static void
test_multi_part_prime(void)
{
	char dir[] = "/tmp/sift-unit-tier-cache-XXXXXX";
	SiftTierCache *c = scratch_cache(dir, 32);
	SiftTierBackend be = {.ops = &fake_ops};
	SiftTierPartRef refs[3] = {
		{.byte_len = 2 * CHUNK, .obj_hash = {1, 7}},
		{.byte_len = 3 * CHUNK, .obj_hash = {2, 7}},
		{.byte_len = 4 * CHUNK, .obj_hash = {3, 7}},
	};
	const char *keys[] = {"1", "2", "3"};
	SiftTierErr err = {0};
	uint8	out = 0;
	int		before = gets;

	SIFT_CHECKF(sift_tier_cache_prime(c, &be, keys, refs, lengthof(refs), &err) == SIFT_TIER_OK, "a batch of cold parts primes");
	SIFT_CHECKF(batches == 1 && gets - before == 3, "three parts fetched in one batch");
	for (int i = 0; i < lengthof(refs); i++)
		SIFT_CHECKF(sift_tier_cache_read_staged(c, &be, keys[i], &refs[i], 11, 1, &out, NULL, &err) == SIFT_TIER_OK && out == 77,
					"part %d is served from its primed chunk", i);
	SIFT_CHECKF(sift_tier_cache_prime(c, &be, keys, refs, lengthof(refs), &err) == SIFT_TIER_OK && batches == 1 && gets - before == 3,
				"a warm batch performs no requests");
	scratch_drop(c, dir);
}

static uint64
dir_chunk_bytes(const char *dir)
{
	uint64		total = 0;

	for (int s = 0; s < 256; s++)
	{
		char		sub[600];
		DIR		   *d;
		struct dirent *de;

		snprintf(sub, sizeof(sub), "%s/%02x", dir, s);
		if ((d = opendir(sub)) == NULL)
			continue;
		while ((de = readdir(d)) != NULL)
		{
			char		path[700];
			struct stat st;

			if (strstr(de->d_name, ".chk") != NULL &&
				snprintf(path, sizeof(path), "%s/%s", sub, de->d_name) < (int) sizeof(path) &&
				stat(path, &st) == 0)
				total += (uint64) st.st_size;
		}
		closedir(d);
	}
	return total;
}

static void
test_multi_backend_shared_quota(void)
{
	char		dir[] = "/tmp/sift-unit-tier-quota-XXXXXX";
	const int	budget_chunks = 8;
	const uint64 disk_per_chunk = CHUNK + TRAILER;
	const uint64 budget_bytes = (uint64) budget_chunks * disk_per_chunk;
	SiftTierCache *be[4];
	SiftTierBackend s3 = {.ops = &fake_ops};
	SiftTierErr err = {0};
	uint8		out = 0;
	uint64		k1_bytes,
				k4_bytes;

	SIFT_CHECK(mkdtemp(dir) != NULL);

	/* K=1 backend at_limit (8 chunks == budget) vs over_limit (10 chunks evicted down to <= budget) */
	be[0] = sift_tier_cache_open_ext(dir, budget_bytes, CHUNK, false, &err);
	SIFT_CHECK(be[0] != NULL);
	for (int i = 0; i < budget_chunks; i++)
	{
		SiftTierPartRef ref = {.byte_len = CHUNK, .obj_hash = {10, (uint64) i + 1}};
		SIFT_CHECK(sift_tier_cache_read_staged(be[0], &s3, "k", &ref, 0, 1, &out, NULL, &err) == SIFT_TIER_OK);
	}
	SIFT_CHECKF(dir_chunk_bytes(dir) == budget_bytes,
				"at_limit under quota must keep all 8 chunks (got %llu)", (unsigned long long) dir_chunk_bytes(dir));
	for (int i = budget_chunks; i < budget_chunks + 2; i++)
	{
		SiftTierPartRef ref = {.byte_len = CHUNK, .obj_hash = {10, (uint64) i + 1}};
		SIFT_CHECK(sift_tier_cache_read_staged(be[0], &s3, "k", &ref, 0, 1, &out, NULL, &err) == SIFT_TIER_OK);
	}
	k1_bytes = dir_chunk_bytes(dir);
	SIFT_CHECKF(k1_bytes <= budget_bytes,
				"K=1 over_limit must stay within budget (got %llu)", (unsigned long long) k1_bytes);
	sift_tier_cache_close(be[0]);

	/* K=4 independent backends sharing the same cache dir must bound aggregate disk <= 1x budget (not 4x budget) */
	SIFT_CHECK((be[0] = sift_tier_cache_open_ext(dir, budget_bytes, CHUNK, false, &err)) != NULL);
	sift_tier_quota_recalibrate(be[0], 0);
	sift_tier_cache_close(be[0]);
	for (int k = 0; k < 4; k++)
		SIFT_CHECK((be[k] = sift_tier_cache_open_ext(dir, budget_bytes, CHUNK, false, &err)) != NULL);
	for (int round = 0; round < 4; round++)
		for (int k = 0; k < 4; k++)
		{
			SiftTierPartRef ref = {.byte_len = CHUNK, .obj_hash = {20 + (uint64) k, (uint64) round + 1}};
			SIFT_CHECK(sift_tier_cache_read_staged(be[k], &s3, "k", &ref, 0, 1, &out, NULL, &err) == SIFT_TIER_OK);
		}
	k4_bytes = dir_chunk_bytes(dir);
	SIFT_CHECKF(k4_bytes <= budget_bytes,
				"K=4 shared tier quota must stay within 1x budget (got %llu vs k1=%llu, limit=%llu)",
				(unsigned long long) k4_bytes, (unsigned long long) k1_bytes,
				(unsigned long long) budget_bytes);
	for (int k = 0; k < 4; k++)
		sift_tier_cache_close(be[k]);
	{
		char		cmd[128];

		snprintf(cmd, sizeof(cmd), "rm -rf %s", dir);
		SIFT_CHECK(system(cmd) == 0);
	}
}

int
main(void)
{
	test_cached_chunks_are_not_fetched_again();
	test_full_cache_stays_within_budget();
	test_peer_lock_keeps_budget();
	test_listing_and_eviction_take_a_cancel();
	test_directory_that_is_gone_keeps_budget();
	test_adjacent_fill_and_slice_hits();
	test_multi_part_prime();
	test_multi_backend_shared_quota();
	return sift_check_summary();
}
