#ifndef SIFT_COL_F2_TIER_FFI_H
#define SIFT_COL_F2_TIER_FFI_H
#include "core/host.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/meta.h"
#include <errno.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include "col/f2/store/store.h"
typedef enum SiftTierStatus
{
	SIFT_TIER_OK = 0,
	SIFT_TIER_E_ARG,			/* a name, size or option the call does not accept */
	SIFT_TIER_E_URI,			/* a location this build cannot use */
	SIFT_TIER_E_NO_CURL,		/* s3:// or r2:// without libcurl.so.4 on the host */
	SIFT_TIER_E_NO_CRED,		/* s3:// or r2:// without credentials in the environment */
	SIFT_TIER_E_IO,				/* the store failed (local I/O error, HTTP status, transfer) */
	SIFT_TIER_E_NOT_FOUND,
	SIFT_TIER_E_CORRUPT,		/* the object or a cached range does not hold what its checksum says */
	SIFT_TIER_E_MISMATCH,		/* the object is not the one the directory names */
	SIFT_TIER_E_TOO_LARGE
} SiftTierStatus;
typedef struct SiftTierErr
{
	SiftTierStatus code;
	char		msg[224];
} SiftTierErr;
#define SIFT_SHA256_LEN		32
/*
 * [SiftRemotePartHeader][image: the header page of the part, header_len bytes][stream: stream_len bytes][range table: nranges SiftRemoteRange][SiftRemoteFooter]
 * Every offset of a range is into the stream. The image carries no block number that means anything off the relation: a reader takes the extents out of it.
 */
#define SIFT_TIER_SINGLE_PUT_MAX	(UINT64CONST(5) << 30)
typedef struct SiftRemotePartHeader
{
	uint32		magic;
	uint16		version;
	uint16		hdr_size;		/* sizeof(SiftRemotePartHeader) */
	uint32		flags;			/* 0 */
	uint32		header_len;
	uint64		part_gen;
	uint32		part_id;
	uint32		nranges;
	uint64		stream_len;
	uint64		footer_off;		/* where the range table starts */
	uint64		total_len;
	uint32		image_crc32c;
	uint32		hdr_crc32c;		/* of this header with the field zero */
} SiftRemotePartHeader;
StaticAssertDecl(sizeof(SiftRemotePartHeader) == 64, "SiftRemotePartHeader must be 64 bytes");
typedef struct SiftRemoteRange
{
	uint32		col;
	uint32		granule;
	uint64		off;
	uint32		len;
	uint32		crc32c;
} SiftRemoteRange;
StaticAssertDecl(sizeof(SiftRemoteRange) == 24, "SiftRemoteRange must be 24 bytes");
typedef struct SiftRemoteIdxEntry
{
	uint64		first_off;		/* stream offset of first range in child subtree */
	uint64		last_end;		/* stream end offset of last range in child subtree */
	uint64		blk_off;		/* object byte offset of child index block */
	uint32		blk_len;		/* byte length of child index block */
	uint32		blk_crc32c;		/* CRC32C of child index block */
} SiftRemoteIdxEntry;
StaticAssertDecl(sizeof(SiftRemoteIdxEntry) == 32, "SiftRemoteIdxEntry must be 32 bytes");
typedef struct SiftTierSrc
{
	uint64		len;
	void		(*read) (void *arg, uint64 off, uint64 n, void *dst);
	void	   *arg;
} SiftTierSrc;
extern int	sift_tier_ref_key(char *out, size_t cap, uint64 scope_id, const SiftTierPartRef *ref);
#define SIFT_TIER_ETAG_LEN		64
typedef struct SiftTierObjInfo
{
	uint64		len;
	char		etag[SIFT_TIER_ETAG_LEN];
} SiftTierObjInfo;
typedef struct SiftTierBackend SiftTierBackend;
#define SIFT_TIER_FETCH_BATCH 8
typedef struct SiftTierRangeGet
{
	const char *key;
	uint64		off;
	uint64		len;
	void	   *dst;
} SiftTierRangeGet;
typedef struct SiftTierAsyncReq SiftTierAsyncReq;
typedef struct SiftTierAsyncDone
{
	void	   *ud;
	SiftTierStatus status;
	SiftTierErr err;
} SiftTierAsyncDone;
typedef struct SiftTierListing
{
	void	   *cursor;
	int			n;
	char		keys[128][160];
} SiftTierListing;
typedef struct SiftTierBackendOps
{
	SiftTierStatus (*put) (SiftTierBackend *be, const char *key, const SiftTierSrc *src, const char *sha256_hex, SiftTierObjInfo *info, SiftTierErr *err);
	SiftTierStatus (*head) (SiftTierBackend *be, const char *key, SiftTierObjInfo *info, SiftTierErr *err);
	SiftTierStatus (*get) (SiftTierBackend *be, const char *key, uint64 off, uint64 len, void *dst, SiftTierErr *err);
	SiftTierStatus (*del) (SiftTierBackend *be, const char *key, SiftTierErr *err);
	SiftTierStatus (*list) (SiftTierBackend *be, const char *prefix, SiftTierListing *page, SiftTierErr *err);
	void		(*close) (SiftTierBackend *be);
	SiftTierStatus (*multipart) (SiftTierBackend *be, const char *key, const SiftTierSrc *src,
								 uint32 *crc, uint8 sha[SIFT_SHA256_LEN], SiftTierObjInfo *info, SiftTierErr *err);
	SiftTierStatus (*get_batch) (SiftTierBackend *be, const SiftTierRangeGet *gets, int n, SiftTierErr *err);
	/* Optional non-blocking async Range GET pipeline over the backend's persistent multi handle */
	SiftTierStatus (*async_submit) (SiftTierBackend *be, void *owner, const SiftTierRangeGet *get, void *ud, SiftTierAsyncReq **out, SiftTierErr *err);
	SiftTierStatus (*async_step) (SiftTierBackend *be, void *owner, int wait_ms, int *inflight, SiftTierErr *err);
	bool		(*async_pop) (SiftTierBackend *be, void *owner, SiftTierAsyncDone *done);
	void		(*async_cancel) (SiftTierBackend *be, SiftTierAsyncReq *req);
} SiftTierBackendOps;
struct SiftTierBackend
{
	const SiftTierBackendOps *ops;
	bool		is_local;		/* a directory of this host: an upload is read back whole to verify it, where a remote store checks the digest of the PUT itself */
};
typedef struct SiftTierCache SiftTierCache;
typedef struct SiftTierCacheStats
{
	uint64		hits;			/* chunks served from the directory */
	uint64		misses;			/* chunks fetched */
	uint64		fetches;		/* range requests the misses made (adjacent misses share one) */
	uint64		fetched_bytes;
	uint64		evictions;
	uint64		resident_bytes;
	uint64		resident_chunks;
	uint64		coalesced_batches;	/* async batched range GETs dispatched */
	uint64		shared_hits;	/* hits resolved directly from DSM shared FileCache index */
} SiftTierCacheStats;
typedef struct SiftTierReadReq
{
	uint64		off;
	uint64		len;
	void	   *dst;
} SiftTierReadReq;
extern SiftTierCache *sift_tier_cache_open_ext(const char *dir, uint64 budget_bytes, uint32 chunk_bytes, bool persistent, SiftTierErr *err);
extern void sift_tier_cache_close(SiftTierCache *c);
extern const SiftTierCacheStats *sift_tier_cache_stats(const SiftTierCache *c);
extern SiftTierStatus sift_tier_cache_prime(SiftTierCache *c, SiftTierBackend *be, const char *const *keys, const SiftTierPartRef *refs, int n, SiftTierErr *err);
typedef struct SiftTierStagedChunk
{
	uint32		idx;
	uint32		bytes;
	char	   *data;
} SiftTierStagedChunk;
typedef struct SiftTierReadStage
{
	SiftTierStagedChunk *chunks;
	int			nchunks;
	int			cap;
	bool		had_miss;
} SiftTierReadStage;
extern SiftTierStatus sift_tier_cache_read_staged(SiftTierCache *c, SiftTierBackend *be, const char *key,
												  const SiftTierPartRef *ref, uint64 off, uint64 len,
												  void *dst, SiftTierReadStage *stage, SiftTierErr *err);
extern SiftTierStatus sift_tier_cache_read_batch_staged(SiftTierCache *c, SiftTierBackend *be, const char *key,
														const SiftTierPartRef *ref, const SiftTierReadReq *reqs,
														int nreqs, SiftTierReadStage *stage, SiftTierErr *err);
extern SiftTierStatus sift_tier_check_object(SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, SiftTierErr *err);
typedef struct SiftTierVia
{
	SiftTierBackend *be;
	SiftTierCache *cache;
} SiftTierVia;
typedef struct SiftTierIdxLeafCache
{
	uint64		blk_off;
	uint32		nranges;
	SiftRemoteRange *ranges;
	uint64		used;
} SiftTierIdxLeafCache;
typedef struct SiftTierPrefetch SiftTierPrefetch;
typedef struct SiftTierRemote
{
	char		key[160];
	SiftTierPartRef ref;
	SiftRemotePartHeader hdr;
	uint8	   *image;
	SiftRemoteRange *ranges;		/* v1 or v2 inline (index_levels == 0) */
	uint64	   *verified_gen;		/* cache generation bound to each range when verified (0 = unverified) */
	uint16		index_levels;		/* v2: 0 = inline ranges, 1..3 = hierarchical index */
	uint32		root_nentries;
	SiftRemoteIdxEntry *root_entries;
	SiftTierIdxLeafCache leaf_cache[4];
	uint64		leaf_clock;
	SiftTierPrefetch *pf;			/* active scan's async prefetch pipeline, or NULL */
} SiftTierRemote;
extern SiftTierStatus sift_tier_remote_open(const SiftTierVia *via, const char *key, const SiftTierPartRef *ref, SiftTierRemote **out, SiftTierErr *err);
extern SiftTierStatus sift_tier_remote_read(const SiftTierVia *via, SiftTierRemote *r, uint64 off, uint64 len, void *dst, SiftTierErr *err);
struct SiftByteRange;
extern SiftTierStatus sift_tier_remote_read_ranges(const SiftTierVia *via, SiftTierRemote *r,
												  const struct SiftByteRange *reqs, int nreqs, char *dst, SiftTierErr *err);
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
extern SiftTierStatus sift_curl_perform(SiftCurl *c, SiftCurlReq *r, SiftTierErr *err);
#define SIFT_TIER_PF_WINDOW_GRANULES	32
typedef struct SiftTierRawRange
{
	uint64		off;
	uint64		len;
} SiftTierRawRange;
extern SiftTierPrefetch *sift_tier_pf_open(const SiftTierVia *via, SiftTierRemote *r);
extern void sift_tier_pf_close(SiftTierPrefetch *pf);
extern void sift_tier_pf_enqueue(SiftTierPrefetch *pf, const SiftTierRawRange *raw, int nraw);
extern void sift_tier_pf_advance(SiftTierPrefetch *pf, uint64 cursor_off);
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
extern void sift_tier_policy_by_id(Relation rel, uint32 policy_id, SiftTierPolicy *out);
typedef struct SiftTierPolicyRow
{
	Oid			relid;
	char	   *uri;
	uint64		scope_id;
} SiftTierPolicyRow;
extern void sift_tier_define_gucs(void);
extern SiftTierBackend *sift_tier_backend(const SiftTierPolicy *p);
extern SiftTierCache *sift_tier_cache(const SiftTierPolicy *p);
extern void sift_tier_raise(SiftTierStatus st, const SiftTierErr *err, const char *what);
extern void sift_tier_host_prime(Relation rel, const SiftPartDesc *const *parts, int n);
extern SiftTierPrefetch *sift_tier_host_pf_open(Relation rel, SiftTierRemote *remote);
extern const SiftTierPartRef *sift_tier_refs(Relation rel, int *n);
extern bool sift_tier_ref_find(Relation rel, uint64 part_gen, SiftTierPartRef *out);
extern void sift_tier_refs_forget(const RelFileLocator *locator);
extern int64 sift_tier_cutoff(const SiftF2Store *store, int slot, TimestampTz now, int64 span_us);
extern void sift_tier_check_remote(Relation rel);
#ifndef CURLINC_CURL_H
typedef void CURL;
typedef int CURLcode;
typedef int64 curl_off_t;
struct curl_slist;
#endif
#define SC_OK						0
#ifndef SIFT_S49_STANDALONE
#endif
typedef struct TierCacheCleanup
{
	MemoryContextCallback cb;
	SiftTierCache *cache;
} TierCacheCleanup;
struct SiftTierCache
{
	MemoryContext cx;
	TierCacheCleanup *cleanup;
	void	   *engine;
	char		dir[480];
	uint64		dir_hash;
	uint64		budget;
	uint32		chunk_bytes;
	uint32		nvme_active_seg;
	uint32		nvme_next_seg;
	bool		use_shm;
	bool		persistent;
	uint8		pad[2];
	SiftTierCacheStats st;
};
extern void sift_tier_phase_visit(int which);
extern void sift_tier_quota_recalibrate(const SiftTierCache *c, uint64 bytes);
#endif	/* SIFT_COL_F2_TIER_FFI_H */
