#ifndef SIFT_COL_F2_TIER_FFI_H
#define SIFT_COL_F2_TIER_FFI_H

#include <errno.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include "col/f2/tier/tier.h"
#include "core/host.h"
#include "col/f2/store/store.h"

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

#define SIFT_TIER_PF_WINDOW_GRANULES	32

typedef struct SiftTierRawRange
{
	uint64		off;
	uint64		len;
} SiftTierRawRange;

/* Per-scan async prefetch pipeline attached to an open SiftTierRemote; returns NULL when backend has no async ops or remote already has an active pipeline. */
extern SiftTierPrefetch *sift_tier_pf_open(const SiftTierVia *via, SiftTierRemote *r);
extern void sift_tier_pf_close(SiftTierPrefetch *pf);

/* Enqueue desired stream ranges for lookahead and dispatch up to MAX_CONCURRENT / MAX_OUTSTANDING onto the persistent multi handle. */
extern void sift_tier_pf_enqueue(SiftTierPrefetch *pf, const SiftTierRawRange *raw, int nraw);

/* Advance cursor_off (freeing consumed buffers strictly behind it), reap any ready completions individually, and refill the multi handle. */
extern void sift_tier_pf_advance(SiftTierPrefetch *pf, uint64 cursor_off);

/* TableAM sequential-scan helper: opens/refills a 32-granule survivor-driven remote prefetch window and registers abort cleanup on owner_cx. */
struct SiftF2PartPin;

typedef struct SiftTierPolicy
{
	uint32		policy_id;
	char	   *uri;
	char	   *endpoint;		/* NULL: none */
	int64		move_after_us;
	uint32		cache_mb;
	uint64		scope_id;		/* the namespace of the objects of the relation: r<scope_id>/ */
	Oid			db_oid;			/* the database the objects belong to: a copy of it (CREATE DATABASE ... TEMPLATE) reads them and never writes or deletes one */
} SiftTierPolicy;

typedef struct SiftTtlPolicy
{
	char	   *col;
	int64		retention_us;
} SiftTtlPolicy;

/* The policy of the relation (filed under its OID, so a rename keeps it), or of a policy id (the ref of a part names it); false when there is none. Allocated in the current memory context */
extern void sift_tier_policy_by_id(Relation rel, uint32 policy_id, SiftTierPolicy *out);

typedef struct SiftTierPolicyRow
{
	Oid			relid;
	char	   *uri;
	uint64		scope_id;
} SiftTierPolicyRow;

/* The backend and the cache of a policy, opened once per session. An ERROR names what failed, never a secret; the _try forms return NULL and the reason in err (a store that cannot be reached) */
extern void sift_tier_define_gucs(void);
extern SiftTierBackend *sift_tier_backend(const SiftTierPolicy *p);
extern SiftTierCache *sift_tier_cache(const SiftTierPolicy *p);

/* ERROR for a status that is not SIFT_TIER_OK */
extern void sift_tier_raise(SiftTierStatus st, const SiftTierErr *err, const char *what);

/* The refs of the tier directory as of the metapage now, kept for the next call of the session while tier_dir_gen is the same */
extern void sift_tier_host_prime(Relation rel, const SiftPartDesc *const *parts, int n);
extern SiftTierPrefetch *sift_tier_host_pf_open(Relation rel, SiftTierRemote *remote);
extern const SiftTierPartRef *sift_tier_refs(Relation rel, int *n);
/* O(log N) point and batch lookup without copying the entire tier directory on generation change */
extern bool sift_tier_ref_find(Relation rel, uint64 part_gen, SiftTierPartRef *out);
/* The tiered parts read of the file go: a file truncated in place numbers its tier directory again from the start */
extern void sift_tier_refs_forget(const RelFileLocator *locator);

/* The least time that is inside the window (now - span), in the unit of the slot */
extern int64 sift_tier_cutoff(const SiftF2Store *store, int slot, TimestampTz now, int64 span_us);

/*
 * The check of every part of the relation that is in object storage (sift.check): its object is in the store, a .siftpart header of this version that names the part, of the size and with the
 * SHA-256 and CRC32C of the tier directory. Damage (an object that is missing or not the one named) is SIFT_CORRUPT; a store that cannot be reached is an ERROR. Reads each object whole.
 */
extern void sift_tier_check_remote(Relation rel);

#endif
