/*
 * col/f2/compact/hybrid.h - granule-level hybrid zero-decode compaction (Engine 3):
 * classifies granules against incoming/dirty key intervals, inherits the dominant L2 SEC_DICTS
 * (append-compatible / sorted union with dict-code-only remap for secondary parts), copies clean
 * frozen key-disjoint granules verbatim, re-encodes only dirty/overlapping granules, splices all
 * granule metadata sections, and emits <= 2 key-disjoint SIFT_PART_FLAG_BUILT L2 parts per tier.
 */
#ifndef SIFT_COMPACT_HYBRID_H
#define SIFT_COMPACT_HYBRID_H

#include "core/host.h"

#include "col/f2/compact/compact.h"
#include "col/f2/compact/dead.h"
#include "core/extent.h"
#include "col/f2/key/marks.h"
#include "col/f2/lookup/build.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/tid/hash.h"
#include "col/granule/part/range_zone.h"

struct SiftPartCodecs;
struct SiftAuxBudget;
struct SiftTransformColDigest;
struct SiftTransformEventView;
struct SiftCompactLineageSrc;
struct SiftGranuleStateSec;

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
extern bool sift_compact_hybrid_parts_disjoint(const SiftPartDesc *const *at, int ngens);
extern void sift_hybrid_row_key_bytes(const SiftHybridCtx *hx, const SiftRowBuf *rb, int r, uint8 *out, bool *cut_out);
extern void sift_hybrid_encode_slice(SiftHybridCtx *hx, SiftRowBuf *rb, int from, int to, int64 epoch_id, SiftHybridOutGran *og);
extern void sift_hybrid_granule_key_bounds(const SiftHybridCtx *hx, const SiftHybridIn *in, uint32 g, uint8 *lo, uint8 *hi);

extern bool sift_compact_hybrid_write(Relation rel, uint64 part_id, const SiftPartDesc *const *at, SiftPart *const *parts_in,
									  const SiftColRemap *const *remaps, const SiftCompactDead *deads, int ngens,
									  const SiftPartSpec *spec, const SiftCompactCut *cut, bool bounds_hold,
									  SiftXidHorizonCache *hc, uint64 slack, SiftMemTracker *mem, void *fold, SiftDerivedListBuildView *derived, bool copy_only,
									  struct SiftTransformDraft *draft,
									  SiftCompactResult *res, SiftExtent **rel_ext, int *nrel,
									  SiftPartDesc **out, int *nout);

extern bool sift_hybrid_granule_xid_passable(const SiftHybridCtx *hx, const SiftGranuleDesc *gd);
extern void sift_hybrid_pass_freeze_gd(const SiftHybridCtx *hx, SiftGranuleDesc *gd, SiftCompactResult *res);
extern void sift_hybrid_emit_side(SiftHybridCtx *hx, SiftHybridOutGran *grans, uint32 ng, int64 epoch_id,
								  SiftCompactResult *res, SiftPartDesc **out, int *nout);

extern uint32 *sift_hybrid_encode_col_dcodes(const SiftDictEnc *d, const SiftColIn *sl, int nv);
extern bool sift_hybrid_build_dict_plan(SiftHybridCtx *hx, const SiftHybEpochs *he, bool dom_has_pass,
										const bool *part_has_pass);
extern uint32 sift_hybrid_union_code(const SiftHybridCtx *hx, int p, int c, uint64 code);
extern bool sift_hybrid_granule_codec_bad(Relation rel, const SiftPart *part, const SiftGranuleDesc *gd,
										  const uint8 *codec_diff, int ncols);
extern bool sift_hybrid_remap_pass_granule(const SiftHybridCtx *hx, int p, uint32 g,
										   SiftGranuleDesc *gd_out, uint32 *tid_end_out,
										   char **rec_out, SiftCompactResult *res);

extern SiftPartBuf sift_dicts_section(const SiftDictEnc *const *dicts, int nc, int compress_alg, const SiftHybridDictPlan *codecs);
extern SiftPartBuf sift_hybrid_build_dicts_section(const SiftHybridCtx *hx);
extern char *sift_hybrid_tid_hash_single_pass(const SiftHybridCtx *hx, const SiftHybridOutGran *grans,
											  const SiftGranuleDesc *dir, uint32 ng, uint64 nrows, uint64 *len);
extern bool sift_hybrid_same_cubes(const SiftPreaggPart *a, const SiftPreaggPart *b);
extern void sift_hybrid_lookup_open(SiftHybridCtx *hx, SiftHybridIn *in);
extern void sift_hybrid_lookup_encode(const SiftHybridCtx *hx, const SiftColIn *cols, SiftHybridOutGran *og);
extern void *sift_hybrid_lookup_splice(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, uint64 *len);
extern bool sift_derived_list_assemble(SiftDerivedListHdr hdr, const char *where, SiftDictEnc *const *derived_dicts,
									   const void *pa, uint64 pa_len, SiftSecInput *sec_out);

typedef struct SiftHybridCellSource
{
	const char *sec;
	uint64		len;
	int			part;
	uint32		granule;
	const uint32 *derived_codes[2];
	uint32		derived_count[2];
} SiftHybridCellSource;

extern void sift_hybrid_splice_cells(const SiftHybridCtx *hx, const SiftHybridCellSource *src, const SiftPreaggCubeDesc *cubes, int k,
									 SiftPartBuf *cells, SiftPartBuf *dist);
extern void *sift_hybrid_splice_preagg(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, SiftGranuleDesc *dir, uint64 *len);
extern void *sift_hybrid_splice_marks(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, uint64 *len);
extern void *sift_hybrid_splice_col_stats(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng, uint64 *len);
extern bool sift_hybrid_splice_skip_index(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng,
										  const struct SiftAuxBudget *aux, SiftPartBuf *out);
extern bool sift_hybrid_rebuild_point_dir(const SiftHybridCtx *hx, const SiftHybridOutGran *grans, uint32 ng,
										  uint64 nrows, uint64 part_bytes, SiftPartBuf *out);

static inline bool
sift_compact_all_grans_mapped(const SiftHybridOutGran *grans, uint32 ng)
{
	if (ng == 0)
		return false;
	for (uint32 g = 0; g < ng; g++)
		if (!grans[g].is_pass && !grans[g].has_lineage_src && !grans[g].has_col_lineage)
			return false;
	return true;
}

extern bool sift_col_lineage_write_allowed(Relation rel);
extern struct SiftTransformColDigest *sift_col_digest_cols(Relation rel, const SiftColIn *cols, int ncols, int nrows);
extern struct SiftTransformColDigest *sift_col_digest_rowbuf(Relation rel, SiftRowBuf *rb, const SiftPartSpec *spec);
extern void sift_hybrid_match_col_lineage(const SiftHybridCtx *hx, const SiftHybClassItem *items, uint32 total,
										  int64 epoch_id, SiftHybridOutGran *out, uint32 ng);
extern struct SiftGranuleStateSec *sift_xform_build_folded_gs(const struct SiftTransformEventView *ev,
															  uint32 nsrcs, const struct SiftCompactLineageSrc *srcs);
struct SiftCompactLineageGran;
extern uint64 sift_xform_event_gran_bloom(const struct SiftTransformEventView *ev, uint32 src_idx,
										  uint32 src_granule, bool *found_out);
extern uint64 *sift_xform_init_gran_blooms(const struct SiftTransformEventView *ev,
										   struct SiftCompactLineageGran *gmap, uint32 ng);

#endif							/* SIFT_COMPACT_HYBRID_H */
