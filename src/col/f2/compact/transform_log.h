#ifndef SIFT_TRANSFORM_LOG_H
#define SIFT_TRANSFORM_LOG_H

#include "core/host.h"
#include "col/f2/compact/compact.h"
#include "col/f2/part/format.h"
#include "core/f2/manifest/manifest.h"
#include "core/extent.h"
#include "col/f2/key/marks.h"
#include "col/f2/lookup/ffi.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/tid/hash.h"
#include "col/granule/part/int.h"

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

struct SiftPartCodecs;
struct SiftTransformColDigest;

typedef struct SiftHybridIn
{
	SiftPartDesc d;
	SiftPart   *part;
	MemoryContext cx;
	SiftGranuleDesc *dir;
	uint32		ngranules;
	uint16	   *grows;
	SiftCompactDead dead;
	SiftKeyMarks km;
	bool		km_ok;
	const SiftZone *zones;
	const SiftTidIndexEntry *tix;
	const uint32 *tid_end;		/* SEC_TID_OFFSETS */
	SiftPreaggPart *pp;
	SiftDerivedListPart *derived;
	const char *derived_pa;
	void	   *km_blob;
	uint64		km_len;
	void	   *pa_blob;
	uint64		pa_len;
	void	   *cs_blob;
	uint64		cs_len;
	void	   *ms_blob;
	uint64		ms_len;
	void	   *skip_blob;
	uint64		skip_len;
	const SiftRangeZone *rz;
	int			nrz;
	const SiftVariantExcSummary *excs;
	int			nexcs;
	const char *tstride_sec;
	uint64		tstride_len;
	bool		force_rewrite;
} SiftHybridIn;

typedef struct SiftHybridDictPlan
{
	SiftDictEnc **dicts;		/* ncols: NULL if column has no part STR dict */
	struct SiftPartCodecs *codecs;	/* adopted FSST / ZSTD codec dictionaries */
	const void **fsst_raw;		/* raw SEC_DICTS bytes for adopted FSST/ZSTD entries */
	uint32	   *fsst_rawlen;
	bool	   *is_zstd;
	uint32	  **code_map;		/* nparts * ncols */
	uint32	   *map_n;			/* nparts * ncols: the codes of the part's dictionary code_map maps */
	bool	   *map_identity;	/* nparts * ncols */
	bool	   *col_remap_needed;	/* ncols: any pass-through part has non-identity map */
	int			dominant;
	int			nparts;
	int			ncols;
} SiftHybridDictPlan;

typedef struct SiftHybridOutGran
{
	bool		is_pass;
	bool		has_lineage_src;
	bool		has_col_lineage;	/* Format 2.5 Bit 58: matched 1:1 to source via per-column content digests */
	bool		remapped;
	bool		key_cut;
	bool		km_broken;		/* a key row is NaN or a variant exception: the marks cannot order the granule */
	uint16		src_part;		/* input index when is_pass, has_lineage_src, or has_col_lineage */
	uint32		src_g;			/* input granule index when is_pass, has_lineage_src, or has_col_lineage */
	uint64		col_diff_bloom;	/* attnum bloom of columns whose content digest differed from (src_part, src_g) */
	struct SiftTransformColDigest *out_col_digests;	/* ncols per-column content digests when !is_pass */
	int64		epoch_id;
	SiftGranuleDesc gd;
	SiftTidIndexEntry tix;
	uint32		tid_end;
	uint8		key_lo[SIFT_KEY_BYTES_MAX];
	uint8		key_hi[SIFT_KEY_BYTES_MAX];
	char	   *rec;			/* non-NULL when !is_pass (re-encoded); pass-through remaps lazily in hyb_fill_cb */
	SiftZone   *zones;			/* ncols when !is_pass (pass-through reads in[src_part].zones) */
	uint64	   *tids;			/* nrows when !is_pass (avoids re-reading _tid for SEC_TID_HASH) */
	SiftRowVer *vers;			/* non-NULL when !is_pass && !(gd.flags & ALL_FROZEN/SINGLE_XACT) */
	SiftTimeStride *tstrides;	/* non-NULL when !is_pass && spec->time_col > 0 */
	uint32		ntstrides;
	SiftRangeZone *rz;			/* non-NULL when !is_pass */
	int			nrz;
	SiftVariantExcSummary *excs;
	int			nexcs;
	void	   *rew_pa_sec;		/* 1-granule serialized SEC_PREAGG when !is_pass */
	uint64		rew_pa_len;
	void	   *rew_skip_sec;	/* 1-granule serialized SEC_SKIP_INDEX when !is_pass */
	uint64		rew_skip_len;
	const void *derived_sec;
	uint64		derived_len;
} SiftHybridOutGran;

typedef struct SiftHybridCtx
{
	Relation	rel;
	uint64		part_id;
	const SiftPartSpec *spec;
	const SiftCompactCut *cut;
	bool		split;
	bool		single_out;
	bool		bounds_hold;
	SiftXidHorizonCache *hc;
	SiftMemTracker *mem;
	uint64		slack;
	SiftKeySpec km_spec;
	SiftHybridIn *in;
	int			ngens;
	SiftHybridDictPlan dp;
	const Oid  *range_types;
	SiftPreaggPlan pa_plan;
	bool		has_preagg;
	SiftDerivedListBuildView *derived;
	const SiftPreaggPart *derived_cubes;
	bool		has_tstride;
	bool		any_tid_hash;
	void	   *fold;
	SiftExtent *fold_release;
	int			nfold_release;
	SiftExtVec	wide;			/* the extents of the wide values of the rows the rewrites drop, released with the inputs */
	MemoryContext out_cx;
	int			out_cap;
	struct SiftTransformDraft *draft;
	struct SiftCorrRowBuf *corr_buf;
} SiftHybridCtx;

/* A granule of an input of a hybrid compaction: rewritten (decoded and encoded again) or passed through as it is (hybrid_class.c) */
typedef struct SiftHybClassItem
{
	uint16		p;
	uint32		g;
	bool		rewrite;
	bool		epoch_ok;
	bool		small;			/* under a quarter of the granule rows of its part */
	uint32		live_rows;		/* live rows surviving decode_rewrites (when rewrite) */
	uint32		src_nrows;		/* pre-DV row count of rewritten source granule */
	bool		rows_in_epoch;	/* every live row falls in epoch_id (when rewrite) */
	int64		epoch_id;
	struct SiftTransformColDigest *src_col_digests;	/* pre-DV ncols per-column content digests (level > 0) */
	uint8		lo[SIFT_KEY_BYTES_MAX];
	uint8		hi[SIFT_KEY_BYTES_MAX];
} SiftHybClassItem;

extern void sift_hyb_class_close(SiftHybClassItem *items, uint32 n, uint8 kb);

#endif	/* SIFT_TRANSFORM_LOG_H */
