/*
 * test/unit/col/f2/tier_s3.c - the abort of a multipart upload of the s3:// backend (col/f2/tier/s3.c): an error that unwinds the upload, a query cancel among them, still sends the
 * DELETE of the upload, which a pending interrupt does not stop, and the error raised afterwards is the one that unwound, even when the abort fails as well.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include <stdarg.h>

#include "test/common/bench.h"
#include "test/common/pgshim.h"

#include "col/f2/tier/hash.c"
#include "col/f2/tier/sigv4.c"
#include "col/f2/tier/curl.c"
#include "col/f2/tier/s3.c"

sigjmp_buf *PG_exception_stack = NULL;
ErrorContextCallback *error_context_stack = NULL;
volatile sig_atomic_t InterruptPending = false;
volatile uint32 InterruptHoldoffCount = 0;
int64_t		sift_limit_eff[SIFT_LIM_COUNT];

SiftTierStatus
sift_tier_fail(SiftTierErr *err, SiftTierStatus code, const char *fmt, ...)
{
	va_list		ap;

	err->code = code;
	va_start(ap, fmt);
	vsnprintf(err->msg, sizeof(err->msg), fmt, ap);
	va_end(ap);
	return code;
}

bool
sift_tier_key_ok(const char *key)
{
	return key != NULL && key[0] != '\0';
}

ErrorData *
CopyErrorData(void)
{
	ErrorData  *e = palloc0(sizeof(ErrorData));

	e->sqlerrcode = pgshim_sqlstate;
	e->message = pstrdup(pgshim_errmsg);
	return e;
}

void
FlushErrorState(void)
{
	InterruptHoldoffCount = 0;
}

/* An ERROR resets the holdoff and lands in the innermost PG_TRY, as elog.c does; outside one it ends the pgshim_try */
static void
throw_to_try(void)
{
	InterruptHoldoffCount = 0;
	if (PG_exception_stack != NULL)
		siglongjmp(*PG_exception_stack, 1);
}

void
pg_re_throw(void)
{
	throw_to_try();
	errfinish(__FILE__, __LINE__, __func__);
	pg_unreachable();
}

typedef struct Fake
{
	size_t		(*write_fn) (char *, size_t, size_t, void *);
	void	   *write_ud;
	int			(*progress_fn) (void *, curl_off_t, curl_off_t, curl_off_t, curl_off_t);
	void	   *progress_ud;
	const char *custom;
	long		timeout;
	bool		delete_fails;
	int			deletes_sent;
	int			deletes_done;
	long		delete_timeout;
} Fake;

static Fake fake;

static CURLcode
fake_setopt(CURL *h, int opt, ...)
{
	va_list		ap;

	va_start(ap, opt);
	if (opt == SC_WRITEFUNCTION)
		fake.write_fn = va_arg(ap, void *);
	else if (opt == SC_WRITEDATA)
		fake.write_ud = va_arg(ap, void *);
	else if (opt == SC_XFERINFOFUNCTION)
		fake.progress_fn = va_arg(ap, void *);
	else if (opt == SC_XFERINFODATA)
		fake.progress_ud = va_arg(ap, void *);
	else if (opt == SC_CUSTOMREQUEST)
		fake.custom = va_arg(ap, const char *);
	else if (opt == SC_TIMEOUT)
		fake.timeout = va_arg(ap, long);
	va_end(ap);
	return SC_OK;
}

static void
fake_reset(CURL *h)
{
	fake.custom = NULL;
}

static CURLcode
fake_perform(CURL *h)
{
	static char init[] = "<InitiateMultipartUploadResult><UploadId>up-1</UploadId></InitiateMultipartUploadResult>";

	if (fake.progress_fn(fake.progress_ud, 0, 0, 0, 0) != 0)
		return SC_ABORTED_BY_CALLBACK;
	if (fake.custom != NULL && strcmp(fake.custom, "POST") == 0)
		fake.write_fn(init, 1, strlen(init), fake.write_ud);
	return SC_OK;
}

static CURLcode
fake_perform_counting(CURL *h)
{
	bool		del = fake.custom != NULL && strcmp(fake.custom, "DELETE") == 0;
	CURLcode	rc;

	if (del)
	{
		fake.deletes_sent++;
		fake.delete_timeout = fake.timeout;
		if (fake.delete_fails)
			ereport(ERROR, (errmsg("the abort failed")));
	}
	rc = fake_perform(h);
	if (del && rc == SC_OK)
		fake.deletes_done++;
	return rc;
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

static char fake_list;

/* A list that is never empty: curl's NULL is an append that had no memory */
static struct curl_slist *
fake_append(struct curl_slist *l, const char *s)
{
	return (struct curl_slist *) &fake_list;
}

static void
fake_free_all(struct curl_slist *l)
{
}

/* The first part cannot be read: the upload unwinds with this error, a cancel pending since it began */
static void
read_cancelled(void *arg, uint64 off, uint64 n, void *dst)
{
	InterruptPending = true;
	ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("canceling statement due to user request")));
}

typedef struct Upload
{
	S3Be	   *b;
	SiftTierSrc *src;
} Upload;

static void
upload(void *arg)
{
	Upload	   *u = arg;
	uint32		crc;
	uint8		sha[SIFT_SHA256_LEN];
	SiftTierObjInfo info;
	SiftTierErr err = {0};
	sigjmp_buf	jb;
	sigjmp_buf *saved = PG_exception_stack;

	if (sigsetjmp(jb, 0) != 0)
	{
		PG_exception_stack = saved;
		errfinish(__FILE__, __LINE__, __func__);
	}
	PG_exception_stack = &jb;
	s3_multipart(&u->b->base, "r1/n1-p1-g1.siftpart", u->src, &crc, sha, &info, &err);
	PG_exception_stack = saved;
}

static void
run_cancelled_upload(bool delete_fails)
{
	SiftCurl	c = {.easy_setopt = fake_setopt,.easy_perform = fake_perform_counting,.easy_getinfo = fake_getinfo,.easy_reset = fake_reset,
	.slist_append = fake_append,.slist_free_all = fake_free_all};
	S3Be		b = {.curl = &c,.path_style = true,.scheme = "http",.host = "192.0.2.1",.bucket = "bucket",.region = "us-east-1",.access = "AKIDEXAMPLE",
	.secret = "secret"};
	SiftTierSrc src = {.len = 4096,.read = read_cancelled};
	Upload		u = {&b, &src};

	memset(&fake, 0, sizeof(fake));
	fake.delete_fails = delete_fails;
	InterruptPending = false;
	sift_limit_eff[SIFT_LIM_s3_part_min] = 1024;
	SIFT_CHECKF(!pgshim_try(upload, &u), "the cancelled upload raises");
	SIFT_CHECKF(pgshim_sqlstate == ERRCODE_QUERY_CANCELED && strstr(pgshim_errmsg, "canceling statement") != NULL,
				"the cancel is the error raised, not what the abort said (%s)", pgshim_errmsg);
	SIFT_CHECKF(fake.deletes_sent == 1, "the abort is sent once (%d)", fake.deletes_sent);
	SIFT_CHECKF(delete_fails || fake.deletes_done == 1, "the pending cancel does not stop the DELETE of the upload");
	SIFT_CHECKF(fake.delete_timeout == CLEANUP_SECS, "the abort may take %d seconds, not %ld", CLEANUP_SECS, fake.delete_timeout);
	SIFT_CHECKF(InterruptHoldoffCount == 0, "the interrupts held for the abort are resumed");
	InterruptPending = false;
}

static void
test_a_cancelled_upload_is_aborted(void)
{
	run_cancelled_upload(false);
}

static void
test_a_failed_abort_gives_way_to_the_cancel(void)
{
	run_cancelled_upload(true);
}

int
main(void)
{
	pgshim_error_hook = throw_to_try;
	test_a_cancelled_upload_is_aborted();
	test_a_failed_abort_gives_way_to_the_cancel();
	return sift_check_summary();
}

/* Explicit unreached in-tree test doubles (not autostubbed) */
void sift_tier_list_close(SiftTierBackend *be, SiftTierListing *page) { pgshim_unreached("sift_tier_list_close"); }
