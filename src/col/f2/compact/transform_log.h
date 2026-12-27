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

struct SiftCompactLineageView;
struct SiftDerivedLedger;
struct SiftHybridCtx;
struct SiftHybridOutGran;
struct SiftLineageFoldBuf;
struct SiftLineageLog;
struct SiftU64Set;

struct SiftColMetaPageData;
extern bool sift_transform_find_lineage_ref(Relation rel, const struct SiftColMetaPageData *meta, SiftManifestScopeRef *out);

extern bool sift_transform_read_root(Relation rel, SiftTransformRootView *out);
extern void sift_transform_root_free(SiftTransformRootView *v);

extern bool sift_transform_move_event(Relation rel, uint32 slot, uint64 gen, BlockNumber header,
									  BlockNumber cut, const SiftExtent *to, int nto);
typedef struct SiftTransformPreaggCorrs
{
	bool		complete;
	uint64		max_seq;
	uint32		ncorrs;
	SiftTransformCorrection *corrs;
	uint8	   *payload;
	uint32		payload_bytes;
} SiftTransformPreaggCorrs;

#endif
