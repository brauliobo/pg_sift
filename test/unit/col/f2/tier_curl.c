/*
 * test/unit/col/f2/tier_curl.c - the bound of a transfer of the s3:// backend: a store that answers one byte a second never trips the low-speed limit, so every request
 * carries a total timeout, a minute and one second more for each 256 KiB of its body. The body of a listing grows by doubling.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <stdarg.h>

#include "col/f2/tier/curlabi.h"
#include "col/f2/tier/int.h"
#include "test/common/bench.h"

typedef struct Xfer
{
	SiftCurlReq *r;
	uint64		sent;
	ErrorData  *held;
	long		hdr_status;
	long		retry_after_s;
	uint64		grow_cap;
	bool		overflow;
} Xfer;

struct SiftCurl
{
	MemoryContext cx;
	void	   *lib;
	CURL	   *easy;
	void	   *multi;
	void	   *rs;
	CURLcode	(*global_init) (long flags);
	CURL	   *(*easy_init) (void);
	CURLcode	(*easy_setopt) (CURL *h, int opt, ...);
	CURLcode	(*easy_perform) (CURL *h);
	CURLcode	(*easy_getinfo) (CURL *h, int info, ...);
	void		(*easy_reset) (CURL *h);
	void		(*easy_cleanup) (CURL *h);
	const char *(*easy_strerror) (CURLcode c);
	struct curl_slist *(*slist_append) (struct curl_slist *l, const char *s);
	void	   *(*multi_init) (void);
	int			(*multi_add) (void *, CURL *);
	int			(*multi_remove) (void *, CURL *);
	int			(*multi_perform) (void *, int *);
	int			(*multi_poll) (void *, void *, unsigned, int, int *);
	int			(*multi_cleanup) (void *);
	void	   *(*multi_info) (void *, int *);
	void		(*slist_free_all) (struct curl_slist *l);
};

extern size_t sift_tier_curl_write_cb(char *ptr, size_t size, size_t nmemb, void *ud);

sigjmp_buf *PG_exception_stack = NULL;
ErrorContextCallback *error_context_stack = NULL;

static long timeout_s = -1;

static CURLcode
fake_setopt(CURL *h, int opt, ...)
{
	va_list		ap;

	va_start(ap, opt);
	if (opt == 13)
		timeout_s = va_arg(ap, long);
	va_end(ap);
	return SC_OK;
}

static CURLcode fake_perform(CURL *h) { return SC_OK; }

static CURLcode
fake_getinfo(CURL *h, int info, ...)
{
	va_list		ap;

	va_start(ap, info);
	*va_arg(ap, long *) = 200;
	va_end(ap);
	return SC_OK;
}

static void fake_reset(CURL *h) {}
static char fake_list;
static struct curl_slist *fake_append(struct curl_slist *l, const char *s) { return (struct curl_slist *) &fake_list; }
static void fake_free_all(struct curl_slist *l) {}
static void src_read(void *arg, uint64 off, uint64 n, void *dst) {}

static long
timeout_of(const char *method, uint64 body)
{
	SiftCurl	c = {.easy_setopt = fake_setopt, .easy_perform = fake_perform, .easy_getinfo = fake_getinfo, .easy_reset = fake_reset, .slist_append = fake_append, .slist_free_all = fake_free_all};
	SiftTierSrc src = {.len = body, .read = src_read};
	char		dst[16];
	SiftCurlReq r = {.method = method, .url = "http://192.0.2.1/bucket/key", .upload = strcmp(method, "PUT") == 0 ? &src : NULL, .dst = dst, .dst_cap = strcmp(method, "GET") == 0 ? body : 0};
	SiftTierErr err = {0};

	timeout_s = -1;
	SIFT_CHECKF(sift_curl_perform(&c, &r, &err) == SIFT_TIER_OK, "the %s goes through", method);
	return timeout_s;
}

static void
test_every_transfer_has_a_total_timeout(void)
{
	SIFT_CHECKF(timeout_of("HEAD", 0) == 60, "a HEAD may take a minute (%ld)", timeout_of("HEAD", 0));
	SIFT_CHECKF(timeout_of("GET", UINT64_C(16) << 20) == 60 + 64, "a GET of 16 MiB may take a minute and 64 seconds (%ld)", timeout_of("GET", UINT64_C(16) << 20));
	SIFT_CHECKF(timeout_of("PUT", UINT64_C(256) << 20) == 60 + 1024, "a PUT of 256 MiB may take a minute and 1024 seconds (%ld)", timeout_of("PUT", UINT64_C(256) << 20));
}

enum { GROW_CHUNK = 16 << 10, GROW_CHUNKS = 1024 };

static void
test_listing_grows_geometrically(void)
{
	char	   *body = NULL;
	SiftCurlReq r = {.grow = &body};
	Xfer		x = {.r = &r};
	char	   *chunk = palloc(GROW_CHUNK);
	bool		same = true;

	for (int i = 0; i < GROW_CHUNKS; i++)
	{
		memset(chunk, 'a' + i % 26, GROW_CHUNK);
		SIFT_CHECKF(sift_tier_curl_write_cb(chunk, 1, GROW_CHUNK, &x) == GROW_CHUNK, "chunk %d is taken", i);
	}
	for (int i = 0; i < GROW_CHUNKS && same; i++)
		same = body[(size_t) i * GROW_CHUNK] == 'a' + i % 26 && body[(size_t) (i + 1) * GROW_CHUNK - 1] == 'a' + i % 26;
	SIFT_CHECKF(r.grow_len == (uint64) GROW_CHUNK * GROW_CHUNKS && body[r.grow_len] == '\0' && same, "the listing holds every chunk in order");
	SIFT_CHECKF(x.grow_cap >= r.grow_len + 1 && x.grow_cap <= (uint64) GROW_CHUNK * GROW_CHUNKS * 2, "listing capacity grew geometrically");
	pfree(chunk);
	pfree(body);
}

int
main(void)
{
	test_every_transfer_has_a_total_timeout();
	test_listing_grows_geometrically();
	return sift_check_summary();
}
