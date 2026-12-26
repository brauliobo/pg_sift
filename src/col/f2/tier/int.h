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

/* ---- libcurl, opened with dlopen ---- */

typedef struct SiftCurl SiftCurl;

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

/*
 * One request or a synchronous batch over the persistent multi handle. A host error raised by the upload source (a part that cannot be read) is held back until curl is out of the way and then raised
 * again; a pending interrupt stops the transfer and is raised the same way. Any other failure is a status.
 */
extern SiftTierStatus sift_curl_perform(SiftCurl *c, SiftCurlReq *r, SiftTierErr *err);

#endif							/* SIFT_F2_TIER_INT_H */
