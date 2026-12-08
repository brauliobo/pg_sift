/*
 * test/unit/col/f2/tier_io_curl_safety.c - the edges of the object store engine where the host or libcurl fails half way (col/f2/tier): a header list that libcurl cannot grow is freed
 * whole and the request fails, a batch of ranges outside the bounds of one never reaches curl, a read of a cached chunk that a signal cuts short still serves the chunk, a cache
 * directory whose files have names too long for a path never has the cut name unlinked, a failed read of a stored object hashes nothing, and an empty update of a digest reads no
 * memory.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <dirent.h>
#include <stdarg.h>
#include <unistd.h>
#include <sys/stat.h>

#include "test/common/bench.h"
#include "test/common/pgshim.h"

static int	eintr_reads;

/* A read a signal cuts short once in two, and then a few bytes at a time */
static ssize_t
eintr_pread(int fd, void *dst, size_t bytes, off_t off)
{
	if (eintr_reads > 0 && eintr_reads-- % 2 == 0)
	{
		errno = EINTR;
		return -1;
	}
	return pread(fd, dst, eintr_reads > 0 ? Min(bytes, 7) : bytes, off);
}

#define pread eintr_pread

#include "col/f2/tier/cache.c"
#include "col/f2/tier/cache_io.c"

#undef pread

#include "col/f2/tier/hash.c"
#include "col/f2/tier/io.c"
#include "col/f2/tier/sigv4.c"
#include "col/f2/tier/curl.c"
#include "col/f2/tier/s3.c"
#include "col/f2/tier/tier.c"

sigjmp_buf *PG_exception_stack = NULL;
ErrorContextCallback *error_context_stack = NULL;
volatile sig_atomic_t InterruptPending = false;
volatile uint32 InterruptHoldoffCount = 0;
int64_t		sift_limit_eff[SIFT_LIM_COUNT];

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

/* ---- the header list of a request ---- */

typedef struct FakeNode
{
	struct FakeNode *next;
} FakeNode;

static int	appends,
			fail_append_at,
			nodes_live,
			performs;

static struct curl_slist *
oom_append(struct curl_slist *l, const char *s)
{
	FakeNode   *n;

	if (++appends == fail_append_at)
		return NULL;
	n = malloc(sizeof(FakeNode));
	n->next = (FakeNode *) l;
	nodes_live++;
	return (struct curl_slist *) n;
}

static void
fake_free_all(struct curl_slist *l)
{
	for (FakeNode *n = (FakeNode *) l, *next; n != NULL; n = next)
	{
		next = n->next;
		free(n);
		nodes_live--;
	}
}

static CURLcode
fake_setopt(CURL *h, int opt, ...)
{
	return SC_OK;
}

static void
fake_reset(CURL *h)
{
}

static CURLcode
fake_perform(CURL *h)
{
	performs++;
	return SC_OK;
}

static CURLcode
fake_getinfo(CURL *h, int info, ...)
{
	va_list		ap;

	va_start(ap, info);
	*va_arg(ap, long *) = 200;
	va_end(ap);
	return SC_OK;
}

static CURL *
no_easy_init(void)
{
	SIFT_CHECKF(false, "a batch out of bounds reaches curl");
	return NULL;
}

static SiftCurl fake_curl = {.easy_setopt = fake_setopt,.easy_perform = fake_perform,.easy_getinfo = fake_getinfo,.easy_reset = fake_reset,
.easy_init = no_easy_init,.slist_append = oom_append,.slist_free_all = fake_free_all};

static void
test_header_append_oom_frees_the_list(void)
{
	const char *const headers[] = {"Host: example.com", "X-Amz-Date: 20260101T000000Z", "Authorization: x"};
	SiftCurlReq r = {.method = "GET",.url = "http://192.0.2.1/b/k",.headers = headers,.nheaders = lengthof(headers)};
	SiftTierErr err = {0};

	appends = performs = nodes_live = 0;
	fail_append_at = 2;
	SIFT_CHECKF(sift_curl_perform(&fake_curl, &r, &err) == SIFT_TIER_E_IO, "a header libcurl has no memory for fails the request");
	SIFT_CHECKF(strstr(err.msg, "headers") != NULL, "the error names the headers (%s)", err.msg);
	SIFT_CHECKF(performs == 0, "a request without all its headers is not sent");
	SIFT_CHECKF(nodes_live == 0, "the headers appended before the failure are freed (%d left)", nodes_live);
	fail_append_at = 0;
	SIFT_CHECKF(sift_curl_perform(&fake_curl, &r, &err) == SIFT_TIER_OK && performs == 1, "the same request goes when curl has the memory");
	SIFT_CHECKF(nodes_live == 0, "the headers of a request that went are freed (%d left)", nodes_live);
}

/* ---- a batch of ranges ---- */

static void
test_batch_out_of_bounds_never_reaches_curl(void)
{
	S3Be		b = {.curl = &fake_curl,.path_style = true,.scheme = "http",.host = "192.0.2.1",.bucket = "bucket",.region = "us-east-1",.access = "AKIDEXAMPLE",
	.secret = "secret"};
	char		dst[16];
	SiftTierRangeGet gets[SIFT_TIER_FETCH_BATCH + 1];
	SiftTierErr err = {0};

	for (int i = 0; i < lengthof(gets); i++)
		gets[i] = (SiftTierRangeGet) {"r1/n1-p1-g1.siftpart", 0, sizeof(dst), dst};
	SIFT_CHECKF(s3_get_batch(&b.base, gets, lengthof(gets), &err) == SIFT_TIER_E_ARG, "%d ranges in one batch are refused", (int) lengthof(gets));
	gets[1].len = 0;
	SIFT_CHECKF(s3_get_batch(&b.base, gets, 2, &err) == SIFT_TIER_E_ARG, "an empty range is refused");
	gets[1] = (SiftTierRangeGet) {"../escape", 0, sizeof(dst), dst};
	SIFT_CHECKF(s3_get_batch(&b.base, gets, 2, &err) == SIFT_TIER_E_ARG, "a key that is not an object name is refused");
}

/* ---- the cache ---- */

enum { CHUNK = 4096 };

static int	gets_done;

static SiftTierStatus
fill_get(SiftTierBackend *be, const char *key, uint64 off, uint64 len, void *dst, SiftTierErr *err)
{
	gets_done++;
	for (uint64 i = 0; i < len; i++)
		((uint8 *) dst)[i] = (uint8) ((off + i) * 7);
	return SIFT_TIER_OK;
}

static const SiftTierBackendOps fill_ops = {.get = fill_get};

static void
remove_tree(const char *dir)
{
	char		cmd[1100];

	snprintf(cmd, sizeof(cmd), "rm -rf '%s'", dir);
	SIFT_CHECKF(system(cmd) == 0, "the scratch directory is removed");
}

static void
test_interrupted_read_keeps_the_cached_chunk(void)
{
	char		dir[] = "/tmp/sift-unit-tier-safety-XXXXXX";
	SiftTierBackend be = {.ops = &fill_ops};
	SiftTierPartRef ref = {.byte_len = 4 * CHUNK,.obj_hash = {0x1111, 0x2222}};
	SiftTierErr err = {0};
	SiftTierCache *c;
	char		buf[CHUNK];
	bool		same = true;

	SIFT_CHECKF(mkdtemp(dir) != NULL, "a scratch directory");
	c = sift_tier_cache_open(dir, 16 * CHUNK, CHUNK, &err);
	SIFT_CHECKF(c != NULL, "the cache opens");
	gets_done = 0;
	SIFT_CHECKF(sift_tier_cache_read(c, &be, "k", &ref, 0, CHUNK, buf, &err) == SIFT_TIER_OK && gets_done == 1, "a miss fetches the chunk");
	sift_tier_cache_close(c);
	c = sift_tier_cache_open(dir, 16 * CHUNK, CHUNK, &err);
	eintr_reads = 1000;
	SIFT_CHECKF(sift_tier_cache_read(c, &be, "k", &ref, 0, CHUNK, buf, &err) == SIFT_TIER_OK, "the chunk reads through the interrupted reads");
	eintr_reads = 0;
	for (int i = 0; i < CHUNK; i++)
		same &= (uint8) buf[i] == (uint8) (i * 7);
	SIFT_CHECKF(same, "the bytes read are the chunk's");
	SIFT_CHECKF(gets_done == 1, "the chunk is served from the cache, not fetched again (%d fetches)", gets_done);
	sift_tier_cache_close(c);
	remove_tree(dir);
}

static void
touch(const char *dir, const char *name)
{
	char		path[2048];
	FILE	   *f;

	snprintf(path, sizeof(path), "%s/%s", dir, name);
	f = fopen(path, "w");
	SIFT_CHECKF(f != NULL, "%s is made", path);
	fclose(f);
}

static void
test_long_names_never_unlink_a_cut_path(void)
{
	char		root[] = "/tmp/sift-unit-tier-safety-XXXXXX";
	char		dir[480],
				shard[600],
				sentinel[256],
				victim[256],
				path[2048];
	SiftTierErr err = {0};
	SiftTierCache *c;
	size_t		keep;
	struct stat st;

	SIFT_CHECKF(mkdtemp(root) != NULL, "a scratch directory");
	snprintf(dir, sizeof(dir), "%s", root);
	while (strlen(dir) + 61 < sizeof(dir) - 4)
	{
		strcat(dir, "/");
		memset(dir + strlen(dir) + 60, 0, 1);
		memset(dir + strlen(dir), 'd', 60);
		SIFT_CHECKF(mkdir(dir, 0700) == 0, "%s is made", dir);
	}
	snprintf(shard, sizeof(shard), "%s/00", dir);
	SIFT_CHECKF(mkdir(shard, 0700) == 0, "the shard directory is made");
	keep = 599 - strlen(shard) - 1;
	memset(victim, 'a', 200);
	strcpy(victim + 200, ".tmp.2147483646");
	memcpy(sentinel, victim, keep);
	sentinel[keep] = '\0';
	touch(shard, victim);
	touch(shard, sentinel);
	SIFT_CHECKF(strlen(shard) + 1 + strlen(victim) >= 600, "the path of the dead temporary file does not fit (%zu bytes)", strlen(shard) + 1 + strlen(victim));
	c = sift_tier_cache_open(dir, 16 * CHUNK, CHUNK, &err);
	SIFT_CHECKF(c != NULL, "the cache opens a directory of %zu bytes (%s)", strlen(dir), err.msg);
	snprintf(path, sizeof(path), "%s/%s", shard, sentinel);
	SIFT_CHECKF(stat(path, &st) == 0, "the file the cut path names is not unlinked");
	sift_tier_cache_close(c);
	remove_tree(root);
}

/* ---- the digest of a stored object ---- */

static SiftTierStatus
failing_get(SiftTierBackend *be, const char *key, uint64 off, uint64 len, void *dst, SiftTierErr *err)
{
	memset(dst, 0xab, len);
	return sift_tier_fail(err, SIFT_TIER_E_IO, "the store is down");
}

static const SiftTierBackendOps failing_ops = {.get = failing_get};

static void
test_failed_get_hashes_nothing(void)
{
	SiftTierBackend be = {.ops = &failing_ops};
	SiftTierErr err = {0};
	uint8		sha[SIFT_SHA256_LEN],
				empty[SIFT_SHA256_LEN];
	uint32		crc = 1;
	SiftSha256	c;

	SIFT_CHECKF(digest_stored(&be, "r1/n1-p1-g1.siftpart", 3 * SIFT_TIER_CHUNK, &crc, sha, &err) == SIFT_TIER_E_IO, "the failure of the store is the status");
	SIFT_CHECKF(crc == 0, "the bytes of a failed read are not checksummed (%08x)", crc);
	sift_sha256_init(&c);
	sift_sha256_final(&c, empty);
	SIFT_CHECKF(memcmp(sha, empty, sizeof(sha)) == 0, "the bytes of a failed read are not hashed");
}

static void
test_empty_digest_update_reads_nothing(void)
{
	static const uint8 abc[SIFT_SHA256_LEN] = {0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae, 0x22, 0x23,
	0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61, 0xf2, 0x00, 0x15, 0xad};
	uint8		out[SIFT_SHA256_LEN],
				mac[SIFT_SHA256_LEN];
	SiftSha256	c;

	sift_sha256_init(&c);
	sift_sha256_update(&c, NULL, 0);
	sift_sha256_update(&c, "ab", 2);
	sift_sha256_update(&c, NULL, 0);
	sift_sha256_update(&c, "c", 1);
	sift_sha256_final(&c, out);
	SIFT_CHECKF(memcmp(out, abc, sizeof(out)) == 0, "empty updates leave the digest of \"abc\"");
	sift_hmac_sha256(NULL, 0, NULL, 0, mac);
	sift_hmac_sha256("", 0, "", 0, out);
	SIFT_CHECKF(memcmp(out, mac, sizeof(out)) == 0, "an empty key and message are no key and message");
}

int
main(void)
{
	test_header_append_oom_frees_the_list();
	test_batch_out_of_bounds_never_reaches_curl();
	test_interrupted_read_keeps_the_cached_chunk();
	test_long_names_never_unlink_a_cut_path();
	test_failed_get_hashes_nothing();
	test_empty_digest_update_reads_nothing();
	return sift_check_summary();
}
