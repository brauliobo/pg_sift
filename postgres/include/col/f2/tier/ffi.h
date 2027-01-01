#ifndef SIFT_COL_F2_TIER_FFI_H
#define SIFT_COL_F2_TIER_FFI_H
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
#include "access/tableam.h"
#include "col/f2/meta.h"
#include "col/f2/del/pend.h"
#include "col/f2/f2.h"
#include "col/f2/cube/int.h"
#include "col/f2/part/ffi.h"
#include "col/pg.h"
#include "core/ffi.h"
#include "common/hashfn.h"
#include "core/store/ops.h"
#include "core/limits.h"
#include "core/cachebudget.h"
#include "core/sift.h"
#include "col/hll.h"
#include "col/ffi.h"
#define SLOT_BATCH_MAX_GRANS 64
#define SLOT_BATCH_MAX_BYTES (128U << 10)
typedef struct SiftF2ScopeCfg
{
	int			ord;
	RelFileLocator summary;
	Relation	owner;
	const SiftScopeSpec *spec;
	struct SiftF2Mem *mem;		/* the codes of a text, varchar or uuid member, NULL for an integer member */
	int			member_leaf;
	int			time_leaf;
	int64		time_unit;
	int			topk;
	List	   *dims;
	List	   *measure_options;
	const SiftPreaggDecl *buckets;
	List	   *predicate;
	bool		explicit_dims;
	bool		explicit_measures;
	bool		explicit_rings;
	bool		store_l0;
	SiftScopeShape shape;
	int			nrings;			/* the rings of the summary: 0 without a time leaf, 1 the time leaf, up to SIFT_SCOPE_TOPK_RINGS_CAP with the order leaves below */
	int			ring_leaf[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int64		ring_unit[SIFT_SCOPE_TOPK_RINGS_CAP - 1];
	int			meas_leaf[SIFT_SCOPE_MEAS_CAP];
	SiftMeasMask path_meas;
	const SiftScopeMapMeasures *map_meas;
	const SiftScopeListMeasures *list_meas;
	SiftMeasMask list_slot_mask;
	int			dset_filter_meas;	/* -1: none, else measure slot filtering dset[1] */
	double		bin_cut[SIFT_SCOPE_MEAS_CAP][2];
	int			dim_leaf[SIFT_SCOPE_DIMS_CAP];
	SiftScopeDimDesc dim_desc[SIFT_SCOPE_DIMS_CAP];
	bool		report_progress;
	const struct SiftF2ScopeRun *run;	/* how an index build runs the build of the summary (NULL: alone, as a refresh does) */
} SiftF2ScopeCfg;
typedef struct SiftF2ScopeRun SiftF2ScopeRun;
static inline bool
sift_f2s_is_table(const SiftF2Store *store)
{
	return store->host->host_kind == SIFT_F2_HOST_TABLE;
}
#define sift_scope_validate_dims ((void (*)(const char *value)) sift_vtbl_f2_scope_host_pg[130])
#define sift_scope_validate_measures ((void (*)(const char *value)) sift_vtbl_f2_scope_host_pg[131])
#define sift_scope_validate_ring_cols ((void (*)(const char *value)) sift_vtbl_f2_scope_host_pg[132])
extern bool sift_f2s_cfg_options(Relation base, const SiftF2Store *store, int ord, const SiftScopeOptions *options, SiftF2ScopeCfg *cfg, bool missing_ok);
extern void sift_f2s_storage_cfg(const SiftScopeStorage *storage, const SiftF2Store *store, int ord, SiftF2ScopeCfg *cfg);
extern Bitmapset *sift_f2s_index_attrs(Relation base, const SiftF2Store *store, const SiftF2ScopeCfg *cfg);
#define sift_f2s_int_type ((bool (*)(Oid type)) sift_vtbl_f2_scope_host_pg[30])
struct SiftColDeltaGranMap;
enum { SIFT_F2S_NEED_MEMBER = 1, SIFT_F2S_NEED_TIME = 2, SIFT_F2S_NEED_DIMS = 4, SIFT_F2S_NEED_MEAS = 8, SIFT_F2S_NEED_ALL = 15 };
extern Snapshot sift_f2s_fresh_snapshot(void);
extern SiftScopeReadiness sift_f2s_readiness(Relation rel, Snapshot snap);
extern SiftScopeReadiness sift_f2_track_readiness(Relation index, Relation heap, Snapshot snap);
extern uint64 sift_f2s_overlay_rows(uint64 object_rows);
typedef struct SiftScopeMultiKeyList
{
	int64	   *keys;
	uint32	   *offs;
	uint32	   *cnts;
	uint32		nmulti;
	uint32		nkeys;
	uint32		cap_keys;
} SiftScopeMultiKeyList;
typedef struct SiftScopePck2Cursor
{
	const SiftScopeSection *s;
	SiftPairCkptV2Hdr h;
	bool		valid;
	uint64		bidx;
	SiftPairBlockV2 blk;
	bool		has_next_first;
	int64		next_first;
	const char *raw;
	char	   *owned;
	const char *cur_p;
	const char *cur_end;
	bool		cur_bad;
	uint16		mem_idx;
	int64		cur_mem;
	uint64		cur_nd;
	bool		peek_valid;
	bool		have_last;
	int64		last_mem;
	const char *last_val_p;
	uint64		last_nd;
	bool		have_prev_query;
	int64		prev_query_mem;
} SiftScopePck2Cursor;
extern bool sift_f2s_list_value_leaf(const SiftF2Store *store, int leaf);
extern bool sift_f2s_lists_possible(const SiftF2Store *store, const SiftF2ScopeCfg *cfg);
extern bool sift_f2s_lists_of(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta);
struct SiftScopeCursor;
struct SiftBuildSharedCodecs;
typedef struct MapDispatch
{
	SiftMeasMask bucket[2 * SIFT_SCOPE_MEAS_CAP];
} MapDispatch;
typedef struct SiftMapProjection
{
	const SiftScopeMapMeasure *m;
	int			val;
	int32		code;
	uint32		key_len;
	int64	   *out;
	uint8	   *out_null;
	const int64 *values;
	const bool *nulls;
} SiftMapProjection;
struct SiftPreaggPart;
typedef struct SiftScopeDimPlan SiftScopeDimPlan;
struct FileSet;
#define sift_f2s_dims_of ((void (*)(SiftF2ScopeCfg *cfg, const SiftF2Store *store, const SiftScopeMeta *meta)) sift_vtbl_f2_scope_host_pg[28])
#include "core/host.h"
#include "core/f2/meta.h"
#include <errno.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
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
#define sift_tier_ref_key ((int (*)(char *out, size_t cap, uint64 scope_id, const SiftTierPartRef *ref)) sift_vtbl_f2_storage_host[13])
#define SIFT_TIER_ETAG_LEN		64
typedef struct SiftTierBackend SiftTierBackend;
#define SIFT_TIER_FETCH_BATCH 8
typedef struct SiftTierCache SiftTierCache;
#define sift_tier_cache_prime ((SiftTierStatus (*)(SiftTierCache *c, SiftTierBackend *be, const char *const *keys, const SiftTierPartRef *refs, int n, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[329])
#define sift_tier_check_object ((SiftTierStatus (*)(SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[330])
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
#define sift_tier_remote_open ((SiftTierStatus (*)(const SiftTierVia *via, const char *key, const SiftTierPartRef *ref, SiftTierRemote **out, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[344])
#define sift_tier_remote_read ((SiftTierStatus (*)(const SiftTierVia *via, SiftTierRemote *r, uint64 off, uint64 len, void *dst, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[345])
struct SiftByteRange;
#define sift_tier_remote_read_ranges ((SiftTierStatus (*)(const SiftTierVia *via, SiftTierRemote *r, const struct SiftByteRange *reqs, int nreqs, char *dst, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[346])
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
#define sift_curl_perform ((SiftTierStatus (*)(SiftCurl *c, SiftCurlReq *r, SiftTierErr *err)) sift_vtbl_f2_storage_host_pg[44])
typedef struct SiftTierRawRange SiftTierRawRange;
#define sift_tier_pf_open ((SiftTierPrefetch *(*)(const SiftTierVia *via, SiftTierRemote *r)) sift_vtbl_f2_storage_host_pg[338])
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
#define sift_tier_policy_by_id ((void (*)(Relation rel, uint32 policy_id, SiftTierPolicy *out)) sift_vtbl_f2_storage_host_pg[339])
typedef struct SiftTierPolicyRow
{
	Oid			relid;
	char	   *uri;
	uint64		scope_id;
} SiftTierPolicyRow;
extern void sift_tier_define_gucs(void);
#define sift_tier_backend ((SiftTierBackend *(*)(const SiftTierPolicy *p)) sift_vtbl_f2_storage_host_pg[327])
#define sift_tier_cache ((SiftTierCache *(*)(const SiftTierPolicy *p)) sift_vtbl_f2_storage_host_pg[328])
#define sift_tier_raise ((void (*)(SiftTierStatus st, const SiftTierErr *err, const char *what)) sift_vtbl_f2_storage_host_pg[340])
extern void sift_tier_host_prime(Relation rel, const SiftPartDesc *const *parts, int n);
#define sift_tier_refs ((const SiftTierPartRef *(*)(Relation rel, int *n)) sift_vtbl_f2_storage_host_pg[342])
#define sift_tier_ref_find ((bool (*)(Relation rel, uint64 part_gen, SiftTierPartRef *out)) sift_vtbl_f2_storage_host_pg[341])
#define sift_tier_refs_forget ((void (*)(const RelFileLocator *locator)) sift_vtbl_f2_storage_host_pg[343])
#define sift_tier_cutoff ((int64 (*)(const SiftF2Store *store, int slot, TimestampTz now, int64 span_us)) sift_vtbl_f2_storage_host_pg[332])
extern void sift_tier_check_remote(Relation rel);
#ifndef CURLINC_CURL_H
typedef void CURL;
typedef int CURLcode;
typedef int64 curl_off_t;
struct curl_slist;
#endif
#define SC_OK						0
extern void sift_tier_phase_visit(int which);
#endif /* SIFT_COL_F2_TIER_FFI_H */
