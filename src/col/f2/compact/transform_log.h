/*
 * col/f2/compact/transform_log.h - Format 2.3 unified durable transformation log.
 *
 * Replaces the bounded 64-event SLNG blob and duplicated per-output CLNG sections
 * with immutable per-compaction event parts (SEC_TRANSFORM_EVENT 0x0218 and optional
 * SEC_TRANSFORM_CORRECTIONS 0x0219) anchored by a COW TransformRoot directory under
 * SIFT_SCOPE_LINEAGE_ORD. Serves both sift_preagg and sift_scope consumers and
 * supports unbounded multi-hop compaction replay across restarts and standby replay.
 */
#ifndef SIFT_TRANSFORM_LOG_H
#define SIFT_TRANSFORM_LOG_H

#include "core/host.h"
#include "col/f2/compact/compact.h"
#include "col/f2/part/format.h"
#include "core/f2/manifest/manifest.h"

#define SIFT_TRANSFORM_ROOT_MAGIC	UINT32_C(0x54524D52)	/* "TRMR" */
#define SIFT_TRANSFORM_EVENT_MAGIC	UINT32_C(0x54524D45)	/* "TRME" */
#define SIFT_TRANSFORM_CORR_MAGIC	UINT32_C(0x54524D43)	/* "TRMC" */
#define SIFT_TRANSFORM_VERSION		1
#define SIFT_TRANSFORM_VERSION_V2	2
#define SIFT_TRANSFORM_DICT_CAP		(UINT64_C(2) << 20)

/* Event flags (dr2.md section 3) */
#define SIFT_XFORM_F_COMPLETE_SRC		(UINT16_C(1) << 0)
#define SIFT_XFORM_F_COMPLETE_DST		(UINT16_C(1) << 1)
#define SIFT_XFORM_F_WHOLE_UNION		(UINT16_C(1) << 2)
#define SIFT_XFORM_F_EXACT_RUNS			(UINT16_C(1) << 3)
#define SIFT_XFORM_F_DV_EXCISED			(UINT16_C(1) << 4)
#define SIFT_XFORM_F_DELTA_FOLDED		(UINT16_C(1) << 5)
#define SIFT_XFORM_F_COMPLETE_CORR		(UINT16_C(1) << 6)
#define SIFT_XFORM_F_ABORTED_REMOVED	(UINT16_C(1) << 7)
#define SIFT_XFORM_F_PARTIAL_RUNS		(UINT16_C(1) << 8)
#define SIFT_XFORM_F_COL_LINEAGE		(UINT16_C(1) << 9)	/* v2: per-granule attnum_bloom + per-column content digests */

/* Per-part flags */
#define SIFT_XFORM_PART_FOLDED			(UINT32_C(1) << 0)
#define SIFT_XFORM_PART_DICT_IDENTITY	(UINT32_C(1) << 1)
#define SIFT_XFORM_PART_DV_SETTLED		(UINT32_C(1) << 2)
#define SIFT_XFORM_PART_HAS_DV			(UINT32_C(1) << 3)

/* Per-run flags */
#define SIFT_XFORM_RUN_EXACT			(UINT32_C(1) << 0)
#define SIFT_XFORM_RUN_DV_EXCISED		(UINT32_C(1) << 1)
#define SIFT_XFORM_RUN_DELTA_FOLDED		(UINT32_C(1) << 2)
#define SIFT_XFORM_RUN_COL_LINEAGE		(UINT32_C(1) << 3)	/* rewritten granule matched 1:1 to source via per-column content digests */

/* Per-dict flags (explicitly distinguish identity, remapped, and unavailable) */
#define SIFT_XFORM_DICT_IDENTITY		(UINT16_C(1) << 0)
#define SIFT_XFORM_DICT_REMAPPED		(UINT16_C(1) << 1)
#define SIFT_XFORM_DICT_UNAVAILABLE		(UINT16_C(1) << 2)

/* Per-state flags */
#define SIFT_XFORM_STATE_PART_FOLD		(UINT32_C(1) << 0)
#define SIFT_XFORM_STATE_GRAN_FOLD		(UINT32_C(1) << 1)	/* v2: per-granule folded attnum_bloom (delta_hash_lo) + col_digests slice (delta_hash_hi) */
#define SIFT_XFORM_STATE_OVERFLOW		(UINT32_C(1) << 2)
#define SIFT_XFORM_STATE_COL_LINEAGE	(UINT32_C(1) << 3)	/* v2: rewritten granule attnum_bloom (delta_hash_lo) + per-column content digests (delta_hash_hi) */

/* Correction kinds */
#define SIFT_XFORM_CORR_SIGNED			1
#define SIFT_XFORM_CORR_DELETE			3
#define SIFT_XFORM_CORR_PREAGG_SUB		4
#define SIFT_XFORM_CORR_PREAGG_ADD		5

/* Correction flags for Format 2.4 row-delta contributions */
#define SIFT_XFORM_CORR_F_DV			(UINT16_C(1) << 0)
#define SIFT_XFORM_CORR_F_CD			(UINT16_C(1) << 1)
#define SIFT_TRANSFORM_CORR_CAP			(UINT64_C(2) << 20)

typedef struct SiftTransformRoot
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint64		next_seq;
	uint64		first_seq;
	uint64		last_seq;
	uint32		by_output_blk;
	uint32		by_sequence_blk;
	uint64		directory_gen;
} SiftTransformRoot;

StaticAssertDecl(sizeof(SiftTransformRoot) == 48, "SiftTransformRoot must be 48 bytes");

typedef struct SiftTransformEvent
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		bytes;
	uint32		crc32c;
	uint64		seq;
	uint64		manifest_before;
	uint64		manifest_after;
	uint64		part_id;
	uint32		nsrc;
	uint32		nout;
	uint32		nruns;
	uint32		nstates;
	uint32		ndicts;
	uint32		ncodes;
	uint32		ncorrections;
	uint32		ncol_digests;	/* v1: 0; v2: trailing SiftTransformColDigest count (8-byte aligned after codes[]) */
} SiftTransformEvent;

StaticAssertDecl(sizeof(SiftTransformEvent) == 80, "SiftTransformEvent must be 80 bytes");

typedef struct SiftTransformPart
{
	uint64		gen;
	uint64		rows;
	uint64		ndead;
	uint64		dv_gen;
	uint64		delta_digest;	/* of a source the compaction folds: the digest of the cells its column deltas leave (SiftCompactFold.folded_part_digest) */
	uint32		ngranules;
	uint32		flags;
} SiftTransformPart;

StaticAssertDecl(sizeof(SiftTransformPart) == 48, "SiftTransformPart must be 48 bytes");

typedef struct SiftTransformRun
{
	uint32		src_idx;
	uint32		src_first;
	uint32		dst_idx;
	uint32		dst_first;
	uint32		count;
	uint32		flags;
} SiftTransformRun;

StaticAssertDecl(sizeof(SiftTransformRun) == 24, "SiftTransformRun must be 24 bytes");

typedef struct SiftTransformDict
{
	uint32		src_idx;
	uint32		dst_idx;
	uint16		leaf;
	uint16		flags;
	uint32		ncodes;
	uint32		code_off;
	uint32		reserved;
} SiftTransformDict;

StaticAssertDecl(sizeof(SiftTransformDict) == 24, "SiftTransformDict must be 24 bytes");

typedef struct SiftTransformState
{
	uint32		src_idx;
	uint32		granule;
	uint64		dv_gen;
	uint64		delta_cut;
	uint64		delta_hash_lo;
	uint64		delta_hash_hi;
	uint32		ndead;
	uint32		flags;
} SiftTransformState;

StaticAssertDecl(sizeof(SiftTransformState) == 48, "SiftTransformState must be 48 bytes");

/* Per-column 128-bit content or folded-delta digest stored in SEC_TRANSFORM_EVENT v2 tail */
typedef struct SiftTransformColDigest
{
	int16		attnum;
	uint16		reserved[3];
	uint64		hash_lo;
	uint64		hash_hi;
} SiftTransformColDigest;

StaticAssertDecl(sizeof(SiftTransformColDigest) == 24, "SiftTransformColDigest must be 24 bytes");

static inline uint64
sift_xform_state_pack_cols(uint32 col_off, uint32 col_count)
{
	return ((uint64) col_count << 32) | (uint64) col_off;
}

static inline void
sift_xform_state_unpack_cols(uint64 packed, uint32 *col_off, uint32 *col_count)
{
	*col_off = (uint32) (packed & UINT32_MAX);
	*col_count = (uint32) (packed >> 32);
}

typedef struct SiftTransformCorrection
{
	uint64		consumer_identity;
	uint64		source_gen;
	uint32		src_granule;
	uint32		dst_idx;
	uint32		dst_granule;
	uint16		kind;
	uint16		flags;
	uint32		payload_off;
	uint32		payload_len;
} SiftTransformCorrection;

StaticAssertDecl(sizeof(SiftTransformCorrection) == 40, "SiftTransformCorrection must be 40 bytes");

/* Each correction payload starts at this alignment so its readers view the fixed-size records in place */
#define SIFT_TRANSFORM_CORR_PAYLOAD_ALIGN 8

static inline uint32
sift_transform_corr_payload_stride(uint32 len)
{
	return (uint32) TYPEALIGN(SIFT_TRANSFORM_CORR_PAYLOAD_ALIGN, len);
}

/* Compact payload for folded row deletions / delta updates inside SEC_TRANSFORM_CORRECTIONS */
typedef struct SiftTransformFoldPayload
{
	uint64		tid;
	uint16		old_row;
	uint16		row_flags;
	uint32		reserved;
} SiftTransformFoldPayload;

StaticAssertDecl(sizeof(SiftTransformFoldPayload) == 16, "SiftTransformFoldPayload must be 16 bytes");
StaticAssertDecl(sizeof(SiftTransformFoldPayload) % SIFT_TRANSFORM_CORR_PAYLOAD_ALIGN == 0,
				 "folded row payloads keep the next correction payload aligned");

typedef struct SiftTransformCorrHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		ncorrections;
	uint32		payload_bytes;
} SiftTransformCorrHdr;

StaticAssertDecl(sizeof(SiftTransformCorrHdr) == 16, "SiftTransformCorrHdr must be 16 bytes");
StaticAssertDecl((sizeof(SiftTransformCorrHdr) | sizeof(SiftTransformCorrection)) % SIFT_TRANSFORM_CORR_PAYLOAD_ALIGN == 0,
				 "the correction payloads of a section start aligned");

/* Directory index stored inside the root part after SiftTransformRoot */
typedef struct SiftTransformDirHdr
{
	uint32		ndir;
	uint32		nout_idx;
	uint64		retired_seq;
} SiftTransformDirHdr;

StaticAssertDecl(sizeof(SiftTransformDirHdr) == 16, "SiftTransformDirHdr must be 16 bytes");

typedef struct SiftTransformDirEntry
{
	uint64		seq;
	uint64		event_gen;
	BlockNumber header_blk;
	uint32		flags;
	uint64		manifest_after;
} SiftTransformDirEntry;

StaticAssertDecl(sizeof(SiftTransformDirEntry) == 32, "SiftTransformDirEntry must be 32 bytes");

typedef struct SiftTransformOutEntry
{
	uint64		out_gen;
	uint32		dir_idx;
	uint32		dst_idx;
} SiftTransformOutEntry;

StaticAssertDecl(sizeof(SiftTransformOutEntry) == 16, "SiftTransformOutEntry must be 16 bytes");

typedef struct SiftTransformEventView
{
	SiftTransformEvent hdr;
	const SiftTransformPart *srcs;
	const SiftTransformPart *outs;
	const SiftTransformRun *runs;
	const SiftTransformState *states;
	const SiftTransformDict *dicts;
	const uint32 *codes;
	const SiftTransformColDigest *col_digests;
	uint32		ncol_digests;
	void	   *backing;
	const SiftTransformCorrection *corrs;
	const uint8 *corr_payload;
	uint32		corr_payload_bytes;
	void	   *corr_backing;
} SiftTransformEventView;

typedef struct SiftTransformRootView
{
	SiftTransformRoot root;
	SiftTransformDirHdr dir_hdr;
	const SiftTransformDirEntry *dir;
	const SiftTransformOutEntry *out_idx;
	void	   *backing;
	void	   *cache_pin;
} SiftTransformRootView;

/* Mutable draft built during compaction before manifest commit */
typedef struct SiftTransformDraft
{
	bool		populated;
	bool		inline_ok;
	bool		embedded;
	uint64		part_id;
	uint16		flags;
	uint32		nsrc;
	uint32		nout;
	uint32		nruns;
	uint32		nstates;
	uint32		ndicts;
	uint32		ncodes;
	uint32		ncol_digests;
	uint32		ncorrections;
	uint32		nfolded_del;
	uint32		nfolded_upd;
	bool		fold_overflow;
	SiftTransformPart *srcs;
	SiftTransformPart *outs;
	SiftTransformRun *runs;
	SiftTransformState *states;
	SiftTransformDict *dicts;
	uint32	   *codes;
	SiftTransformColDigest *col_digests;
	SiftTransformCorrection *corrs;
	uint8	   *corr_payload;
	uint32		corr_payload_bytes;
} SiftTransformDraft;

typedef struct SiftTransformPrepared
{
	bool		active;
	SiftManifestScopeRef ref;
	SiftManifestScopeRef *new_events;
	int			nnew_events;
	SiftExtent *old_ext;
	int			nold_ext;
	void	   *root_raw;
	uint64		root_raw_len;
} SiftTransformPrepared;

struct SiftCompactLineageView;
struct SiftDerivedLedger;
struct SiftHybridCtx;
struct SiftHybridOutGran;
struct SiftLineageFoldBuf;
struct SiftLineageLog;
struct SiftU64Set;

extern bool sift_transform_needed(Relation rel);
extern bool sift_transform_has_preagg(Relation rel);
extern void sift_transform_preagg_caps(Relation rel, bool *need_str_dicts, bool *granule_only);
extern bool sift_transform_inline_ok(Relation rel, bool need_bridge, const char *inputs, Size stride, int nold);
extern void *sift_transform_encode_inline(SiftTransformDraft *d, uint32 ngranules, uint64 *len_out);
extern bool sift_transform_read_part_event(Relation rel, const SiftPart *part, SiftTransformEventView *out);
extern bool sift_transform_read_cached_part_event(Relation rel, uint64 part_gen, BlockNumber header_blk,
												  SiftTransformEventView *out);
extern int	sift_transform_collect_inline_inputs(Relation rel, const char *inputs, Size stride, int nold, SiftTransformDraft **out_drafts);
struct SiftColMetaPageData;
extern bool sift_transform_find_lineage_ref(Relation rel, const struct SiftColMetaPageData *meta, SiftManifestScopeRef *out);
extern uint64 sift_transform_folded_bloom_cut(Relation rel, void *fold, uint64 *delta_cut);
extern bool sift_compact_code_map_is_identity(const uint32 *map, uint32 n);

extern void sift_transform_draft_capture_hybrid(SiftTransformDraft *d, const struct SiftHybridCtx *hx,
												const struct SiftHybridOutGran *grans, uint32 ng, uint64 nrows,
												bool concat, const SiftCompactResult *res, const SiftPartDesc *out_desc);
extern void sift_transform_draft_capture_full(SiftTransformDraft *d, Relation rel, const SiftPartSpec *spec,
											  const SiftPartDesc *const *at, const uint32 *src_ngranules, int ngens,
											  const SiftDictMerge *dm, void *fold, bool whole_parts, bool concat,
											  const SiftPartDesc *out_desc, uint64 out_nrows);
extern void *sift_transform_capture_inline_full(SiftTransformDraft *d, MemoryContext cx, Relation rel,
												const SiftPartSpec *spec, const SiftPartDesc *const *at,
												const uint32 *src_ngranules, int ngens, const SiftDictMerge *dm,
												void *fold, bool whole_parts, bool concat, uint64 part_gen,
												uint64 out_nrows, uint64 *len_out);
extern void sift_transform_draft_capture_generic(SiftTransformDraft *d, Relation rel, uint64 part_id,
												 const char *inputs, Size stride, int nold,
												 const SiftPartDesc *outputs, int nnew,
												 bool pure_granule_order, uint64 dead_dropped,
												 uint64 aborted_dropped, bool folded_deltas,
												 const struct SiftLineageFoldBuf *fold_buf);
extern void sift_transform_draft_add_folds(SiftTransformDraft *d, const struct SiftLineageFoldBuf *fold_buf);
extern SiftTransformDraft sift_transform_draft_clone(const SiftTransformDraft *src);
extern void sift_transform_draft_free(SiftTransformDraft *d);

extern SiftTransformPrepared sift_transform_prepare_batch(Relation rel, const SiftTransformDraft *drafts, int ndrafts);
extern void sift_transform_dep_hint_begin(Relation rel);
extern void sift_transform_dep_hint_end(void);
extern void sift_transform_commit(Relation rel, SiftTransformPrepared *prep);
extern void sift_transform_abort(Relation rel, SiftTransformPrepared *prep);

extern bool sift_transform_read_root(Relation rel, SiftTransformRootView *out);
extern void sift_transform_root_free(SiftTransformRootView *v);
extern bool sift_transform_parse_root_bytes(Relation rel, uint64 gen, void *raw, uint64 len, SiftTransformRootView *out);
extern bool sift_transform_root_cache_lookup(Relation rel, const struct SiftColMetaPageData *meta,
											 SiftManifestScopeRef *ref_out, SiftTransformRootView *out,
											 SiftExtent **ext_out, int *next_out, bool *found_ref_out);
extern bool sift_transform_root_cache_lookup_part(Relation rel, BlockNumber header_blk, uint64 meta_gen,
												  SiftTransformRootView *out);
extern bool sift_transform_root_cache_install(Relation rel, uint64 scope_dir_gen, BlockNumber scope_dir_blk,
											  const SiftManifestScopeRef *ref, const void *raw, uint64 raw_len,
											  const SiftExtent *root_ext, int nroot_ext, SiftTransformRootView *pin_out);
extern void sift_transform_root_cache_invalidate(const RelFileLocator *locator);
extern void sift_transform_root_cache_repoint(Relation rel, const SiftManifestScopeRef *old_ref,
											  const SiftManifestScopeRef *new_ref);
extern void sift_transform_root_pin_release(void *cache_pin);
#ifdef SIFT_TESTING
extern uint64 sift_xform_test_root_reads;
extern uint64 sift_xform_test_root_hits;
extern uint64 sift_xform_test_root_writes;
extern uint64 sift_xform_test_full_sorts;
#endif
extern bool sift_transform_read_event(Relation rel, const SiftTransformDirEntry *e, bool load_corrs,
									  SiftTransformEventView *out);
extern void sift_transform_event_free(SiftTransformEventView *v);
extern int	sift_transform_find_output(const SiftTransformRootView *rv, uint64 out_gen, uint32 *dst_idx_out);

extern bool sift_transform_part_blocks(Relation rel, const SiftPart *part, const SiftPart *keep,
									   SiftExtent **out_ext, int *out_n);
extern bool sift_transform_move_event(Relation rel, uint32 slot, uint64 gen, BlockNumber header,
									  BlockNumber cut, const SiftExtent *to, int nto);
extern void sift_transform_verify(Relation rel, const SiftPart *root_part);
typedef struct SiftTransformPreaggCorrs
{
	bool		complete;
	uint64		max_seq;
	uint32		ncorrs;
	SiftTransformCorrection *corrs;
	uint8	   *payload;
	uint32		payload_bytes;
} SiftTransformPreaggCorrs;

extern void sift_transform_prune(Relation rel, struct SiftU64Set *named_gens, uint64 min_preagg_version, uint64 min_corr_ack_seq);
extern uint64 sift_transform_max_seq_at_version(Relation rel, uint64 max_manifest_version);

/* Consumer adapters (transform_resolve.c) */
extern bool sift_transform_resolve_preagg(Relation base_rel, const SiftPart *part,
										  const struct SiftDerivedLedger *previous,
										  struct SiftCompactLineageView *out);
extern bool sift_transform_resolve_preagg_desc(Relation base_rel, const SiftPartDesc *desc,
											   const struct SiftDerivedLedger *previous,
											   struct SiftCompactLineageView *out);
extern bool sift_transform_read_preagg_corrs(Relation base_rel, const SiftPart *part,
											 const struct SiftDerivedLedger *previous,
											 SiftTransformPreaggCorrs *out);
extern void sift_transform_preagg_corrs_free(SiftTransformPreaggCorrs *c);
extern bool sift_transform_source_gens(Relation base_rel, const SiftPart *part, struct SiftU64Set *gens);
extern bool sift_transform_to_scope_log(Relation rel, struct SiftLineageLog *log);
extern bool sift_transform_has_folded(Relation rel, const uint64 *retired, uint32 nretired, bool deltas_only, uint64 *rows);

#endif
