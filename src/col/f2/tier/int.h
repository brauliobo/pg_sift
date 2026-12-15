/*
 * col/f2/tier/int.h - what the files of the object store engine share and the rest of the build does not see: the location parser and the libcurl that is opened at run time.
 */
#ifndef SIFT_F2_TIER_INT_H
#define SIFT_F2_TIER_INT_H

#include <errno.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#include "col/f2/tier/tier.h"

#define SIFT_TIER_MAX_RUN_BYTES (UINT32_C(16) << 20)

#define SIFT_TIER_CHUNK		(UINT32_C(1) << 20)

typedef struct SiftTierUri
{
	bool		is_file;
	bool		is_r2;
	char		bucket[64];
	char		path[480];		/* file: the absolute directory; s3 and r2: the key prefix without a leading or trailing slash, possibly empty */
} SiftTierUri;

/* An object name the backends accept: the alphabet of a location, no "..", no leading or doubled slash, at most 160 bytes */
extern bool sift_tier_key_ok(const char *key);

/* The n bytes at p written to fd whole, a write an interrupt cut short resumed; false with errno set */
static inline bool
sift_tier_write_all(int fd, const char *p, size_t n)
{
	while (n > 0)
	{
		ssize_t		w = write(fd, p, n);

		if (w < 0 && errno == EINTR)
			continue;
		if (w <= 0)
			return false;
		p += w;
		n -= w;
	}
	return true;
}

/* The n bytes at off of fd read into p, a read an interrupt or a short read cut resumed: the bytes read, fewer than n at the end of the file, or -1 with errno set */
static inline ssize_t
sift_tier_pread_all(int fd, void *p, size_t n, off_t off)
{
	size_t		got = 0;

	while (got < n)
	{
		ssize_t		r = pread(fd, (char *) p + got, n - got, off + (off_t) got);

		if (r < 0 && errno == EINTR)
			continue;
		if (r < 0)
			return -1;
		if (r == 0)
			break;
		got += r;
	}
	return (ssize_t) got;
}

/* dir "/" name into out; false when it does not fit in cap bytes */
static inline bool
sift_tier_join_path(char *out, size_t cap, const char *dir, const char *name)
{
	int			n = snprintf(out, cap, "%s/%s", dir, name);

	return n >= 0 && (size_t) n < cap;
}

static inline struct timespec
sift_stat_mtime(const struct stat *st)
{
#ifdef __APPLE__
	return st->st_mtimespec;
#else
	return st->st_mtim;
#endif
}

/* ---- libcurl, opened with dlopen ---- */

typedef struct SiftCurl SiftCurl;
typedef struct SiftCurlXfer SiftCurlXfer;

typedef struct SiftCurlReq
{
	const char *method;			/* GET, PUT, HEAD or DELETE */
	const char *url;
	const char *const *headers;	/* "Name: value" */
	int			nheaders;
	const SiftTierSrc *upload;	/* the body of a PUT */
	bool		cleanup;		/* sent while an error unwinds: one short attempt that a pending interrupt does not stop */
	char	   *dst;			/* the body of a response goes here, at most dst_cap bytes of it ... */
	uint64		dst_cap;
	char	  **grow;			/* ... or into a palloc'd NUL ended string that grows (a listing) */
	uint64		grow_len;
	/* what came back */
	long		status;
	uint64		received;
	uint64		content_length;	/* UINT64_MAX when the response has none */
	bool		has_content_range;
	bool		bad_content_range;
	uint64		cr_start;
	uint64		cr_end;
	uint64		cr_total;		/* UINT64_MAX when '*' */
	char		etag[SIFT_TIER_ETAG_LEN];
} SiftCurlReq;

/* ERROR free: SIFT_TIER_E_NO_CURL (and the dlerror text) when the library or one of the functions is not there */
extern SiftTierStatus sift_curl_open(const char *soname, SiftCurl **out, SiftTierErr *err);
extern void sift_curl_close(SiftCurl *c);

/*
 * Persistent multi-handle async interface: transfers are tagged with owner so multiple callers (batched reads, prefetch pipelines) can share one backend-owned CURLM without colliding.
 */
extern SiftTierStatus sift_curl_multi_submit(SiftCurl *c, void *owner, SiftCurlReq *r, void *ud, SiftCurlXfer **out, SiftTierErr *err);
extern SiftTierStatus sift_curl_multi_step(SiftCurl *c, void *owner, int wait_ms, int *owner_inflight, SiftTierErr *err);
extern bool sift_curl_multi_pop(SiftCurl *c, void *owner, SiftCurlReq **req_out, void **ud_out, SiftTierStatus *status_out, SiftTierErr *err);
extern void sift_curl_multi_cancel(SiftCurl *c, SiftCurlXfer *x);

/*
 * One request or a synchronous batch over the persistent multi handle. A host error raised by the upload source (a part that cannot be read) is held back until curl is out of the way and then raised
 * again; a pending interrupt stops the transfer and is raised the same way. Any other failure is a status.
 */
extern SiftTierStatus sift_curl_perform_batch(SiftCurl *c, SiftCurlReq *requests, int n, SiftTierErr *err);
extern SiftTierStatus sift_curl_perform(SiftCurl *c, SiftCurlReq *r, SiftTierErr *err);

#endif							/* SIFT_F2_TIER_INT_H */
