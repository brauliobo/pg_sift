/*
 * test/unit/col/f2/tier_cache.c - the reads of the directory the local cache of the tiered parts makes (col/f2/tier/cache.c): a miss fetches its chunks and writes their files, and the index
 * is made again from the whole directory only once a quarter of the budget was fetched since the last time, so that a read of many chunks below the budget lists the directory a bounded
 * number of times, not once for each miss, also once the cache is full; one backend at a time lists it, and the listing and the eviction take a cancel. The directory is opened through the fd.c
 * calls that the end of the transaction closes.
 */
#define SIFT_S49_STANDALONE 1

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

static int	dir_scans,
			dir_reads,
			null_reads,
			interrupts;

static size_t read_bytes;
static int checksum_calls;
static bool fail_next_mcxt_alloc;

static void *
test_mcxt_alloc_ext(MemoryContext c, Size n, int flags)
{
	if (fail_next_mcxt_alloc && (flags & MCXT_ALLOC_NO_OOM))
	{
		fail_next_mcxt_alloc = false;
		return NULL;
	}
	return MemoryContextAllocExtended(c, n, flags);
}

static ssize_t
counted_pread(int fd, void *dst, size_t bytes, off_t off)
{
	read_bytes += bytes;
	return pread(fd, dst, bytes, off);
}

static DIR *
counted_opendir(const char *path)
{
	dir_scans++;
	return opendir(path);
}

static int	flaky_writes,
			last_open_flags;

/* A write a signal cuts short: EINTR first, then a few bytes at a time */
static ssize_t
flaky_write(int fd, const void *src, size_t bytes)
{
	if (flaky_writes == 0)
		return write(fd, src, bytes);
	if (flaky_writes-- % 2 == 0)
	{
		errno = EINTR;
		return -1;
	}
	return write(fd, src, Min(bytes, 3));
}

static int
recorded_open(const char *path, int flags, ...)
{
	va_list		ap;
	int			mode;

	va_start(ap, flags);
	mode = (flags & O_CREAT) ? va_arg(ap, int) : 0;
	va_end(ap);
	last_open_flags = flags;
	return open(path, flags, mode);
}

#define opendir counted_opendir
#define pread counted_pread
#define write flaky_write
#define open recorded_open
#define MemoryContextAllocExtended test_mcxt_alloc_ext

#include "col/f2/tier/cache.c"
#include "col/f2/tier/cache_io.c"

#undef opendir
#undef pread
#undef write
#undef open
#undef MemoryContextAllocExtended

volatile sig_atomic_t InterruptPending = 0;

static int external_fds_live;

bool
AcquireExternalFD(void)
{
	external_fds_live++;
	return true;
}

void
ReleaseExternalFD(void)
{
	external_fds_live--;
}

void
ProcessInterrupts(void)
{
	interrupts++;
}

DIR *
AllocateDir(const char *dirname)
{
	dir_scans++;
	return opendir(dirname);
}

/* As fd.c's: a directory AllocateDir could not open is an error of the read, never a listing */
struct dirent *
ReadDir(DIR *dir, const char *dirname)
{
	dir_reads++;
	null_reads += dir == NULL;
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
	checksum_calls++;
	for (size_t i = 0; i < len; i++)
		crc = crc * 31 + ((const uint8 *) data)[i];
	return crc;
}

enum { CHUNK = 4096, NCHUNKS = 64, BUDGET_CHUNKS = 256 };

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

static void
test_misses_do_not_list_the_directory_each(void)
{
	char		dir[] = "/tmp/sift-unit-tier-cache-XXXXXX";
	SiftTierBackend be = {.ops = &fake_ops};
	SiftTierPartRef ref = {.byte_len = (uint64) NCHUNKS * CHUNK,.obj_hash = {0x1234, 0x5678}};
	SiftTierErr err = {0};
	SiftTierCache *c;
	char		buf[CHUNK];
	char		cmd[64];

	SIFT_CHECKF(mkdtemp(dir) != NULL, "a scratch directory");
	c = sift_tier_cache_open(dir, (uint64) BUDGET_CHUNKS * CHUNK, CHUNK, &err);
	SIFT_CHECKF(c != NULL, "the cache opens");
	dir_scans = 0;
	for (int i = 0; i < NCHUNKS; i++)
		SIFT_CHECKF(sift_tier_cache_read(c, &be, "k", &ref, (uint64) i * CHUNK, CHUNK, buf, &err) == SIFT_TIER_OK, "a miss reads");
	SIFT_CHECKF(gets == NCHUNKS, "each miss fetched once (%d)", gets);
	SIFT_CHECKF(dir_scans <= NCHUNKS * 8 / BUDGET_CHUNKS + 2, "%d misses below the budget listed the directory %d times", NCHUNKS, dir_scans);
	for (int i = 0; i < NCHUNKS; i++)
		SIFT_CHECKF(sift_tier_cache_read(c, &be, "k", &ref, (uint64) i * CHUNK, CHUNK, buf, &err) == SIFT_TIER_OK && buf[1] == (char) ((uint64) i * CHUNK * 7 + 7),
					"a second read is served from the cache");
	SIFT_CHECKF(gets == NCHUNKS, "the second read fetched nothing (%d)", gets);
	sift_tier_cache_close(c);
	snprintf(cmd, sizeof(cmd), "rm -rf %s", dir);
	SIFT_CHECKF(system(cmd) == 0, "the scratch directory goes");
}

static SiftTierCache *
scratch_cache(char *dir, uint32 budget_chunks)
{
	SiftTierErr err = {0};
	SiftTierCache *c;

	SIFT_CHECKF(mkdtemp(dir) != NULL, "a scratch directory");
	c = sift_tier_cache_open(dir, (uint64) budget_chunks * CHUNK, CHUNK, &err);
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
		SIFT_CHECKF(sift_tier_cache_read(c, &be, "k", &ref, (uint64) i * CHUNK, CHUNK, buf, &err) == SIFT_TIER_OK, "a miss reads");
}

/* A full cache evicts from its own index between the listings: the misses past the budget do not list the directory each */
static void
test_full_cache_misses_do_not_list_the_directory_each(void)
{
	char		dir[] = "/tmp/sift-unit-tier-cache-XXXXXX";
	SiftTierCache *c = scratch_cache(dir, 16);

	dir_scans = 0;
	read_chunks(c, 0, 128);
	SIFT_CHECKF(dir_scans <= 128 * 8 / 16 + 2, "128 misses of a cache of 16 chunks listed the directory %d times", dir_scans);
	SIFT_CHECKF(sift_tier_cache_stats(c)->resident_chunks <= 16, "the index holds %llu chunks, the budget 16", (unsigned long long) sift_tier_cache_stats(c)->resident_chunks);
	scratch_drop(c, dir);
}

/* While a peer lists the directory (it holds the lock of the directory), a backend does not list it too and keeps its own chunks to the budget */
static void
test_one_backend_lists_the_directory_at_a_time(void)
{
	char		dir[] = "/tmp/sift-unit-tier-cache-XXXXXX";
	SiftTierCache *c = scratch_cache(dir, 16);
	int			peer = open(dir, O_RDONLY | O_DIRECTORY);

	SIFT_CHECKF(peer >= 0 && flock(peer, LOCK_EX | LOCK_NB) == 0, "the peer holds the lock of the directory");
	dir_reads = 0;
	read_chunks(c, 0, 64);
	SIFT_CHECKF(dir_reads == 0, "the directory a peer lists was read %d times", dir_reads);
	SIFT_CHECKF(sift_tier_cache_stats(c)->resident_chunks <= 16, "the index holds %llu chunks, the budget 16", (unsigned long long) sift_tier_cache_stats(c)->resident_chunks);
	close(peer);
	dir_scans = 0;
	read_chunks(c, 64, 8);
	SIFT_CHECKF(dir_scans > 1, "maintenance checks a shard once the peer is done");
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
	c = sift_tier_cache_open(dir, (uint64) 16 * CHUNK, CHUNK, &err);
	InterruptPending = 0;
	SIFT_CHECKF(c != NULL, "the cache opens again");
	SIFT_CHECKF(interrupts >= 64 + 48, "a listing of 64 chunks and an eviction of 48 checked for a cancel %d times", interrupts);
	scratch_drop(c, dir);
}

/* A directory that is gone (or that the server may not open) is not read: the cache evicts from the index it has, and a miss is fetched and served */
static void
test_directory_that_cannot_be_opened_is_not_read(void)
{
	char		dir[] = "/tmp/sift-unit-tier-cache-XXXXXX";
	SiftTierCache *c = scratch_cache(dir, 16);
	char		cmd[64];

	read_chunks(c, 0, 8);
	snprintf(cmd, sizeof(cmd), "rm -rf %s", dir);
	SIFT_CHECKF(system(cmd) == 0, "the directory goes");
	null_reads = 0;
	read_chunks(c, 8, 32);
	SIFT_CHECKF(null_reads == 0, "a directory that could not be opened was read %d times", null_reads);
	SIFT_CHECKF(sift_tier_cache_stats(c)->resident_chunks <= 16, "the index holds %llu chunks, the budget 16", (unsigned long long) sift_tier_cache_stats(c)->resident_chunks);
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

	SIFT_CHECKF(sift_tier_cache_read(c, &be, "k", &ref, 0, sizeof(out), out, &err) == SIFT_TIER_OK, "a cold range reads");
	SIFT_CHECKF(gets - before == 1, "four adjacent chunks share a range request");
	for (size_t i = 0; i < sizeof(out); i++)
		SIFT_CHECKF((uint8) out[i] == (uint8) (i * 7), "byte %zu matches", i);
	read_bytes = checksum_calls = 0;
	for (int i = 1; i <= 8; i++)
	{
		SIFT_CHECKF(sift_tier_cache_read(c, &be, "k", &ref, i, 1, out, &err) == SIFT_TIER_OK, "a warm slice reads");
		SIFT_CHECKF((uint8) out[0] == i * 7, "slice %d matches", i);
	}
	SIFT_CHECKF(read_bytes == 8, "eight slice hits pread %zu bytes", read_bytes);
	SIFT_CHECKF(checksum_calls == 0, "eight slice hits computed %d checksums", checksum_calls);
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
		SIFT_CHECKF(sift_tier_cache_read(c, &be, keys[i], &refs[i], 11, 1, &out, &err) == SIFT_TIER_OK && out == 77,
					"part %d is served from its primed chunk", i);
	SIFT_CHECKF(sift_tier_cache_prime(c, &be, keys, refs, lengthof(refs), &err) == SIFT_TIER_OK && batches == 1 && gets - before == 3,
				"a warm batch performs no requests");
	scratch_drop(c, dir);
}

/* Error paths in chunk_fd() must close the opened fd before returning NULL, and context cleanup must release open FDs. */
typedef struct OomCall
{
	SiftTierCache *c;
	Chunk	   *e;
	char	  **scratch;
} OomCall;

static void
call_chunk_fd_oom(void *arg)
{
	OomCall    *o = arg;

	(void) chunk_fd(o->c, o->e, o->scratch);
}

static void
test_fd_hygiene_on_error_and_context_reset(void)
{
	char		dir[] = "/tmp/sift-unit-tier-cache-XXXXXX";
	SiftTierCache *c = scratch_cache(dir, 32);
	SiftTierBackend be = {.ops = &fake_ops};
	SiftTierPartRef ref = {.byte_len = 2 * CHUNK, .obj_hash = {0x99, 0xaa}};
	SiftTierErr err = {0};
	char		buf[CHUNK];
	char		path[600];
	char	   *scratch = NULL;
	Chunk	   *e;
	int			fd;

	external_fds_live = 0;
	SIFT_CHECKF(sift_tier_cache_read(c, &be, "k", &ref, 0, CHUNK, buf, &err) == SIFT_TIER_OK, "prime chunk");
	e = sift_tier_cache_find(c, ref.obj_hash[0], ref.obj_hash[1], 0);
	SIFT_CHECK(e != NULL);

	/* OOM while allocating verification scratch must close fd and release external FD before ereport(ERROR). */
	close_chunk(c, e);
	e->fresh = false;
	fail_next_mcxt_alloc = true;
	{
		OomCall		call = {c, e, &scratch};

		SIFT_CHECKF(!pgshim_try(call_chunk_fd_oom, &call), "OOM in chunk_fd raises ERROR");
		SIFT_CHECKF(pgshim_sqlstate == ERRCODE_OUT_OF_MEMORY, "OOM sqlstate matches");
	}
	SIFT_CHECKF(external_fds_live == 0,
				"OOM in chunk_fd() must not leak external FD (live=%d)", external_fds_live);
	for (int i = 0; i < CACHE_FDS; i++)
		SIFT_CHECKF(c->fds[i].chunk == NULL, "OOM in chunk_fd() must not leave slot populated");

	/* Damage the cached chunk file on disk, which was read whole before: chunk_fd() checks it again each time it opens it and fails the CRC. */
	close_chunk(c, e);
	SIFT_CHECKF(external_fds_live == 0, "closing chunk releases external fd (live=%d)", external_fds_live);
	sift_tier_cache_chunk_path(c, e, path, sizeof(path));
	fd = open(path, O_WRONLY);
	SIFT_CHECK(fd >= 0);
	buf[0] ^= 0xff;
	SIFT_CHECK(pwrite(fd, buf, 1, 0) == 1);
	close(fd);

	SIFT_CHECKF(chunk_fd(c, e, &scratch) == NULL, "a chunk damaged in place after its first read fails verification");
	SIFT_CHECKF(external_fds_live == 0,
				"failed chunk_fd() CRC must not leak external FD (live=%d)", external_fds_live);
	for (int i = 0; i < CACHE_FDS; i++)
		SIFT_CHECKF(c->fds[i].chunk == NULL, "failed chunk_fd() must not leave slot populated");
	if (scratch != NULL)
		pfree(scratch);

	/* Truncate chunk file so fstat size check fails. */
	SIFT_CHECK(truncate(path, 16) == 0);
	scratch = NULL;
	SIFT_CHECKF(chunk_fd(c, e, &scratch) == NULL, "truncated chunk fails fstat size check");
	SIFT_CHECKF(external_fds_live == 0,
				"failed chunk_fd() fstat must not leak external FD (live=%d)", external_fds_live);
	if (scratch != NULL)
		pfree(scratch);

	/* Re-populate chunk 1 and verify warm hit holds an external FD, then reset context without close(). */
	SIFT_CHECK(sift_tier_cache_read(c, &be, "k", &ref, CHUNK, CHUNK, buf, &err) == SIFT_TIER_OK);
	SIFT_CHECK(sift_tier_cache_read(c, &be, "k", &ref, CHUNK, CHUNK, buf, &err) == SIFT_TIER_OK);
	SIFT_CHECKF(external_fds_live > 0, "warm hit keeps cached fd open (live=%d)", external_fds_live);

	/* Simulate context reset/delete unwind without sift_tier_cache_close(). */
	pgshim_reset();
	SIFT_CHECKF(external_fds_live == 0,
				"MemoryContextCallback must close all cached FDs on context reset/unwind (live=%d)", external_fds_live);
	{
		char		cmd[64];

		snprintf(cmd, sizeof(cmd), "rm -rf %s", dir);
		SIFT_CHECKF(system(cmd) == 0, "the scratch directory goes");
	}
}

static void
test_chunk_files_are_written_whole(void)
{
	char		dir[] = "/tmp/sift-unit-tier-chunk-XXXXXX";
	char		tmp[600],
				path[600],
				back[64];
	const char	payload[] = "the bytes of one chunk, written a few at a time";
	ChunkTrailer t = {.crc32c = 7,.magic = 9};
	struct stat st;
	int			fd;

	SIFT_CHECK(mkdtemp(dir) != NULL);
	snprintf(tmp, sizeof(tmp), "%s/c.tmp", dir);
	snprintf(path, sizeof(path), "%s/c", dir);
	flaky_writes = 40;
	SIFT_CHECKF(write_chunk_file(tmp, path, payload, sizeof(payload), &t), "a chunk file is written although writes are cut short and interrupted");
	flaky_writes = 0;
	SIFT_CHECK(stat(path, &st) == 0);
	SIFT_CHECKF(st.st_size == (off_t) (sizeof(payload) + sizeof(t)), "the file holds the payload and its trailer (%lld bytes)", (long long) st.st_size);
	SIFT_CHECKF((last_open_flags & O_CLOEXEC) != 0, "a chunk file is never inherited by a child process");
	fd = open(path, O_RDONLY);
	SIFT_CHECK(fd >= 0 && read(fd, back, sizeof(back)) == (ssize_t) (sizeof(payload) + sizeof(t)));
	close(fd);
	SIFT_CHECKF(memcmp(back, payload, sizeof(payload)) == 0 && memcmp(back + sizeof(payload), &t, sizeof(t)) == 0, "the bytes are the ones written, in order");
	SIFT_CHECK(unlink(path) == 0 && rmdir(dir) == 0);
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
	const uint64 disk_per_chunk = CHUNK + sizeof(ChunkTrailer);
	const uint64 budget_bytes = (uint64) budget_chunks * disk_per_chunk;
	SiftTierCache *be[4];
	SiftTierBackend s3 = {.ops = &fake_ops};
	SiftTierErr err = {0};
	uint8		out = 0;
	uint64		k1_bytes,
				k4_bytes;

	SIFT_CHECK(mkdtemp(dir) != NULL);

	/* K=1 backend at_limit (8 chunks == budget) vs over_limit (10 chunks evicted down to <= budget) */
	be[0] = sift_tier_cache_open(dir, budget_bytes, CHUNK, &err);
	SIFT_CHECK(be[0] != NULL);
	for (int i = 0; i < budget_chunks; i++)
	{
		SiftTierPartRef ref = {.byte_len = CHUNK, .obj_hash = {10, (uint64) i + 1}};
		SIFT_CHECK(sift_tier_cache_read(be[0], &s3, "k", &ref, 0, 1, &out, &err) == SIFT_TIER_OK);
	}
	SIFT_CHECKF(dir_chunk_bytes(dir) == budget_bytes,
				"at_limit under quota must keep all 8 chunks (got %llu)", (unsigned long long) dir_chunk_bytes(dir));
	for (int i = budget_chunks; i < budget_chunks + 2; i++)
	{
		SiftTierPartRef ref = {.byte_len = CHUNK, .obj_hash = {10, (uint64) i + 1}};
		SIFT_CHECK(sift_tier_cache_read(be[0], &s3, "k", &ref, 0, 1, &out, &err) == SIFT_TIER_OK);
	}
	k1_bytes = dir_chunk_bytes(dir);
	SIFT_CHECKF(k1_bytes <= budget_bytes,
				"K=1 over_limit must stay within budget (got %llu)", (unsigned long long) k1_bytes);
	sift_tier_cache_close(be[0]);

	/* K=4 independent backends sharing the same cache dir must bound aggregate disk <= 1x budget (not 4x budget) */
	quota_recalibrate(&(SiftTierCache) {.dir_hash = hash_dir_path(dir)}, 0);
	for (int k = 0; k < 4; k++)
		SIFT_CHECK((be[k] = sift_tier_cache_open(dir, budget_bytes, CHUNK, &err)) != NULL);
	for (int round = 0; round < 4; round++)
		for (int k = 0; k < 4; k++)
		{
			SiftTierPartRef ref = {.byte_len = CHUNK, .obj_hash = {20 + (uint64) k, (uint64) round + 1}};
			SIFT_CHECK(sift_tier_cache_read(be[k], &s3, "k", &ref, 0, 1, &out, &err) == SIFT_TIER_OK);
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
	test_chunk_files_are_written_whole();
	test_misses_do_not_list_the_directory_each();
	test_full_cache_misses_do_not_list_the_directory_each();
	test_one_backend_lists_the_directory_at_a_time();
	test_listing_and_eviction_take_a_cancel();
	test_directory_that_cannot_be_opened_is_not_read();
	test_adjacent_fill_and_slice_hits();
	test_multi_part_prime();
	test_fd_hygiene_on_error_and_context_reset();
	test_multi_backend_shared_quota();
	return sift_check_summary();
}
