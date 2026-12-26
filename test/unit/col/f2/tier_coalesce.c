/*
 * test/unit/col/f2/tier_coalesce.c - verifies coalesced async batched range reads (sift_tier_cache_read_batch_staged)
 * and warm cache reuse in col/f2/tier/cache_io.c (engine in sift-f2-tier).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <dirent.h>
#include <signal.h>
#include <sys/file.h>

#include "test/common/bench.h"
#include "test/common/pgshim.h"
#include "col/f2/tier/cache_int.h"
#include "core/shm/dsmreg.h"

static int	g_get_calls;
static int	g_batch_calls;
static int	g_batch_ranges;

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

volatile sig_atomic_t InterruptPending = 0;

bool
AcquireExternalFD(void)
{
	return true;
}

void
ReleaseExternalFD(void)
{
}

void
ProcessInterrupts(void)
{
}

DIR *
AllocateDir(const char *dirname)
{
	return opendir(dirname);
}

struct dirent *
ReadDir(DIR *dir, const char *dirname)
{
	return dir != NULL ? readdir(dir) : NULL;
}

int
FreeDir(DIR *dir)
{
	return dir != NULL ? closedir(dir) : 0;
}

uint32
sift_tier_crc32c_extend(uint32 crc, const void *data, size_t len)
{
	for (size_t i = 0; i < len; i++)
		crc = crc * 31 + ((const uint8 *) data)[i];
	return crc;
}

static inline uint8
byte_at(uint64 off)
{
	return (uint8) ((off * 131 + (off >> 8) * 17) & 0xFF);
}

static SiftTierStatus
fake_get(SiftTierBackend *be, const char *key, uint64 off, uint64 len, void *dst, SiftTierErr *err)
{
	g_get_calls++;
	for (uint64 i = 0; i < len; i++)
		((uint8 *) dst)[i] = byte_at(off + i);
	return SIFT_TIER_OK;
}

static SiftTierStatus
fake_get_batch(SiftTierBackend *be, const SiftTierRangeGet *batch, int n, SiftTierErr *err)
{
	g_batch_calls++;
	g_batch_ranges += n;
	for (int j = 0; j < n; j++)
		for (uint64 i = 0; i < batch[j].len; i++)
			((uint8 *) batch[j].dst)[i] = byte_at(batch[j].off + i);
	return SIFT_TIER_OK;
}

static const SiftTierBackendOps fake_ops = {
	.get = fake_get,
	.get_batch = fake_get_batch,
};

int
main(void)
{
	enum
	{
		CHUNK = 4096,
		NCHUNKS = 128,
		OBJ_BYTES = CHUNK * NCHUNKS
	};
	char		dir[] = "/tmp/sift-unit-tier-coalesce-XXXXXX";
	char		cmd[128];
	SiftTierBackend be = {.ops = &fake_ops};
	SiftTierErr err = {0};
	SiftTierCache *c;
	SiftTierPartRef ref = {.byte_len = OBJ_BYTES, .obj_hash = {0xABCD1234, 0x5678EF90}};
	SiftTierReadReq reqs[48];
	char		bufs[48][256];
	int			nreqs = 0;
	SiftTierStatus st;
	uint64		hits_before_warm;

	SIFT_CHECKF(mkdtemp(dir) != NULL, "scratch directory created");
	c = sift_tier_cache_open_ext(dir, (uint64) CHUNK * 256, CHUNK, false, &err);
	SIFT_CHECKF(c != NULL, "FileCache opened");

	/*
	 * 17 scattered range requests across 4 disjoint clusters of adjacent/1-gap chunks:
	 *   Cluster 0: chunks 0, 1, 3, 4, 5, 7 -> coalesces into 1 run
	 *   Cluster 1: chunks 20, 21, 22, 24   -> coalesces into 1 run
	 *   Cluster 2: chunks 50, 52, 53       -> coalesces into 1 run
	 *   Cluster 3: chunks 90, 91, 93, 94   -> coalesces into 1 run
	 * Dispatched as 1 async get_batch() call of 4 range GETs!
	 */
	const uint32 chunks[] = {0, 1, 3, 4, 5, 7, 20, 21, 22, 24, 50, 52, 53, 90, 91, 93, 94};
	int			nc = (int) (sizeof(chunks) / sizeof(chunks[0]));

	for (int i = 0; i < nc; i++)
	{
		reqs[nreqs++] = (SiftTierReadReq) {
			.off = (uint64) chunks[i] * CHUNK + 123,
			.len = 256,
			.dst = bufs[i]
		};
	}

	g_get_calls = 0;
	g_batch_calls = 0;
	g_batch_ranges = 0;
	st = sift_tier_cache_read_batch_staged(c, &be, "obj/p1.siftpart", &ref, reqs, nreqs, NULL, &err);
	SIFT_CHECKF(st == SIFT_TIER_OK, "coalesced batch read succeeded");
	SIFT_CHECKF(g_batch_calls == 1, "4 disjoint coalesced runs dispatched in 1 get_batch call (got %d)", g_batch_calls);
	SIFT_CHECKF(g_batch_ranges == 4, "17 adjacent/1-gap chunks coalesced into 4 range GETs (got %d)", g_batch_ranges);
	SIFT_CHECKF(g_get_calls == 0, "no unbatched sequential get() calls used (got %d)", g_get_calls);
	SIFT_CHECKF(sift_tier_cache_stats(c)->coalesced_batches == 1, "coalesced_batches stat incremented");

	for (int i = 0; i < nc; i++)
		for (uint32 b = 0; b < 256; b++)
			SIFT_CHECKF((uint8) bufs[i][b] == byte_at(reqs[i].off + b), "coalesced batch payload byte exact");

	/*
	 * Warm hit across 48 distinct cached chunks: served from local FileCache with zero remote fetches.
	 */
	SiftTierReadReq warm_reqs[48];
	char		warm_bufs[48][64];

	for (int i = 0; i < 48; i++)
	{
		warm_reqs[i] = (SiftTierReadReq) {
			.off = (uint64) (i * 2) * CHUNK + 16,
			.len = 64,
			.dst = warm_bufs[i]
		};
	}
	st = sift_tier_cache_read_batch_staged(c, &be, "obj/p1.siftpart", &ref, warm_reqs, 48, NULL, &err);
	SIFT_CHECKF(st == SIFT_TIER_OK, "48-chunk warm population succeeded");
	hits_before_warm = sift_tier_cache_stats(c)->hits;

	g_batch_calls = 0;
	g_get_calls = 0;
	st = sift_tier_cache_read_batch_staged(c, &be, "obj/p1.siftpart", &ref, warm_reqs, 48, NULL, &err);
	SIFT_CHECKF(st == SIFT_TIER_OK, "48-chunk second warm pass succeeded");
	SIFT_CHECKF(g_batch_calls == 0 && g_get_calls == 0, "second warm pass made zero remote fetches (batch=%d get=%d evictions=%llu resident=%llu)",
				g_batch_calls, g_get_calls, (unsigned long long) sift_tier_cache_stats(c)->evictions,
				(unsigned long long) sift_tier_cache_stats(c)->resident_chunks);
	SIFT_CHECKF(sift_tier_cache_stats(c)->hits == hits_before_warm + 48, "48 warm hits recorded (delta=%llu)",
				(unsigned long long) (sift_tier_cache_stats(c)->hits - hits_before_warm));
	for (int i = 0; i < 48; i++)
		for (uint32 b = 0; b < 64; b++)
			SIFT_CHECKF((uint8) warm_bufs[i][b] == byte_at(warm_reqs[i].off + b), "warm payload exact");

	sift_tier_cache_close(c);
	snprintf(cmd, sizeof(cmd), "rm -rf %s", dir);
	SIFT_CHECKF(system(cmd) == 0, "scratch directory removed");
	return sift_check_summary();
}
