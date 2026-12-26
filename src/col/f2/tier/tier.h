/*
 * col/f2/tier/tier.h - cold object storage for the parts of a Format 2.0 relation: the self-contained .siftpart object, the storage backends (file:// always, s3:// and r2:// over a libcurl found at run
 * time), the bounded local cache of ranges and the upload and read of a part. Nothing here raises: every call returns a SiftTierStatus and says why in a SiftTierErr, so that the caller decides
 * between ERROR and retry (f2_tier_host.c). No secret is ever written to a SiftTierErr, a log line or a page.
 */
#ifndef SIFT_F2_TIER_H
#define SIFT_F2_TIER_H

#include "core/host.h"

#include "core/f2/manifest/manifest.h"
#include "core/f2/tier.h"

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

/* ---- the .siftpart object (f2_tier_obj.c) ---- */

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

/* A range of the stream a reader may ask for alone (a column chunk of a granule), with the checksum of its bytes */
typedef struct SiftRemoteRange
{
	uint32		col;
	uint32		granule;
	uint64		off;
	uint32		len;
	uint32		crc32c;
} SiftRemoteRange;

StaticAssertDecl(sizeof(SiftRemoteRange) == 24, "SiftRemoteRange must be 24 bytes");

/* Remote Object v2 (Format 2.4, SIFT_F24_REMOTE_OBJECT_V2) hierarchical index + bounded metadata root */
typedef struct SiftRemoteIdxEntry
{
	uint64		first_off;		/* stream offset of first range in child subtree */
	uint64		last_end;		/* stream end offset of last range in child subtree */
	uint64		blk_off;		/* object byte offset of child index block */
	uint32		blk_len;		/* byte length of child index block */
	uint32		blk_crc32c;		/* CRC32C of child index block */
} SiftRemoteIdxEntry;

StaticAssertDecl(sizeof(SiftRemoteIdxEntry) == 32, "SiftRemoteIdxEntry must be 32 bytes");

/* The bytes of an object, read by offset: what a backend puts and the digest runs over */
typedef struct SiftTierSrc
{
	uint64		len;
	void		(*read) (void *arg, uint64 off, uint64 n, void *dst);
	void	   *arg;
} SiftTierSrc;

/* What the host gives for one part: its header page image, its stream by offset and the ranges its columns have in the stream (ascending off) */
typedef struct SiftTierPartSrc
{
	uint64		part_gen;
	uint32		part_id;
	const void *image;
	uint32		image_len;
	uint64		stream_len;
	void		(*read_stream) (void *arg, uint64 off, uint64 n, void *dst);
	void	   *arg;
	const SiftRemoteRange *ranges;
	uint32		nranges;
} SiftTierPartSrc;

/* The object of a part as bytes: a SiftTierSrc over the header, the image, the stream (through the callback) and the footer */
typedef struct SiftTierObj
{
	SiftRemotePartHeader hdr;
	const SiftTierPartSrc *part;
	uint8	   *tail;			/* v1: range table and footer; v2: index blocks + metadata root + trailer */
	uint64		tail_len;
	SiftTierSrc src;
	bool		is_v2;
	bool		tail_ready;		/* true once range CRCs and tail bytes have been finalized */
	SiftRemoteRange *work_ranges;
	uint64		stream_hashed;
	uint32		range_cursor;
	uint64		root_off;
	uint32		root_len;
	uint32		root_crc32c;
	uint64		root_digest;
} SiftTierObj;

/* The object name relative to the policy location: one directory per relation (scope_id), one object per part generation of one relfilenumber, which TRUNCATE, REINDEX and VACUUM FULL change */
extern int	sift_tier_ref_key(char *out, size_t cap, uint64 scope_id, const SiftTierPartRef *ref);

/* ---- storage backends (f2_tier_io.c, f2_tier_curl.c, f2_tier_s3.c) ---- */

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
	/* the object whole from src, atomically visible once it returns; sha256_hex is its digest, which a store may check */
	SiftTierStatus (*put) (SiftTierBackend *be, const char *key, const SiftTierSrc *src, const char *sha256_hex, SiftTierObjInfo *info, SiftTierErr *err);
	SiftTierStatus (*head) (SiftTierBackend *be, const char *key, SiftTierObjInfo *info, SiftTierErr *err);
	/* exactly len bytes from off; an object that ends sooner is SIFT_TIER_E_CORRUPT */
	SiftTierStatus (*get) (SiftTierBackend *be, const char *key, uint64 off, uint64 len, void *dst, SiftTierErr *err);
	/* deleting an object that is not there succeeds */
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

typedef struct SiftTierOpen
{
	const char *uri;			/* file:///abs/dir, s3://bucket/prefix or r2://bucket/prefix: no user, password or query */
	const char *endpoint;		/* http(s)://host[:port] of an S3 compatible store; required by r2:// */
	const char *(*getenv_fn) (const char *name);	/* credentials and region; NULL: getenv */
	const char *curl_soname;	/* NULL: the libcurl of the platform */
} SiftTierOpen;

/* ---- the bounded local cache (f2_tier_cache.c) ---- */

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

/* One byte range request into a tiered object or part stream */
typedef struct SiftTierReadReq
{
	uint64		off;
	uint64		len;
	void	   *dst;
} SiftTierReadReq;

/* dir exists and belongs to this instance; budget_bytes bounds the chunk files of it; chunk_bytes is the unit of a fetch (a multiple of 4096) */
extern SiftTierCache *sift_tier_cache_open_ext(const char *dir, uint64 budget_bytes, uint32 chunk_bytes, bool persistent, SiftTierErr *err);
extern void sift_tier_cache_close(SiftTierCache *c);
extern const SiftTierCacheStats *sift_tier_cache_stats(const SiftTierCache *c);

extern SiftTierStatus sift_tier_cache_prime(SiftTierCache *c, SiftTierBackend *be, const char *const *keys, const SiftTierPartRef *refs, int n, SiftTierErr *err);

/* Staged fetch: missing chunks stay in memory until the caller verifies their checksums and commits or aborts */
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

/* ---- upload and read of a part (f2_tier.c) ---- */

/* The whole object read back and compared with the ref: SHA-256, CRC32C and length (for sift.check and for the tests) */

/*
 * What sift.check asks of an object the directory names: it is in the store (NOT_FOUND), its header is a .siftpart header of this version for this very part (magic, version, header checksum,
 * offsets, generation, partition, lengths), its size is the directory's, and its SHA-256 and CRC32C are (MISMATCH, CORRUPT). Reads the whole object once.
 */
extern SiftTierStatus sift_tier_check_object(SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, SiftTierErr *err);

/* What a read of a remote part goes through: the backend and the cache the session has for the policy now, asked for at each read, as a part stays open longer than they may */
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

/* A part in the store, open: its header, image and range table (or v2 root entries) in memory, its stream through the cache */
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

/* Bytes [off, off + len) of the stream. Each range of the object that holds any of them is read whole and matched with its checksum once per open part: bytes of the store that differ are SIFT_TIER_E_CORRUPT and are not kept in the cache */
extern SiftTierStatus sift_tier_remote_read(const SiftTierVia *via, SiftTierRemote *r, uint64 off, uint64 len, void *dst, SiftTierErr *err);

/* Coalesced async batch read of multiple ranges of a remote part stream (verifies unverified checksums in coalesced runs) */
struct SiftByteRange;
extern SiftTierStatus sift_tier_remote_read_ranges(const SiftTierVia *via, SiftTierRemote *r,
												  const struct SiftByteRange *reqs, int nreqs, char *dst, SiftTierErr *err);

/* When the sweep may delete: clock, WAL position, standby grace, replication slot floor, physical standby replay floor, and active local readers */
typedef struct SiftTierSweepGate
{
	int64		now_s;
	int64		grace_s;
	uint64		lsn;
	uint64		slots_lsn;
	uint64		replay_lsn;		/* sift_standby_replay_floor(): PG_UINT64_MAX when no standby is connected */
	bool		readers_active; /* true when a local reader/snapshot may still read retired parts */
} SiftTierSweepGate;

typedef struct SiftTierSweepTally
{
	int			deleted;		/* objects (and the temporary files of a store that is a directory) that were deleted */
	int			marked;			/* objects no commit names that got their mark now */
	int			waiting;		/* objects with a mark whose grace is not over */
	bool		busy;
} SiftTierSweepTally;

extern SiftTierStatus sift_tier_mark_exists(SiftTierBackend *be, uint64 scope, const char *key, SiftTierListing *probe, SiftTierErr *err);

#endif
