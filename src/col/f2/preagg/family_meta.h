/*
 * col/f2/preagg/family_meta.h - Format 2.4 persisted per-cube semantic and cost metadata
 * (SEC_PREAGG_FAMILY_META) and unified cube cost-routing model.
 */
#ifndef SIFT_PREAGG_FAMILY_META_H
#define SIFT_PREAGG_FAMILY_META_H

#include "col/f2/part/format.h"
#include "col/f2/preagg/v2.h"

#define SIFT_PAG_FAMILY_META_MAGIC		UINT32_C(0x4D464150)	/* "PAFM" */
#define SIFT_PAG_FAMILY_META_VERSION_1	1
#define SIFT_PAG_FAMILY_META_VERSION	2

/* Per-cube semantic state capability flags */
#define SIFT_CFAM_CAP_ROW_COUNT			(UINT32_C(1) << 0)
#define SIFT_CFAM_CAP_ELEMENTS			(UINT32_C(1) << 4)

#define SIFT_CFAM_CAL_MONTH				(UINT16_C(1) << 2)

#define SIFT_CFAM_DICT_OWN				(UINT16_C(1) << 1)

typedef struct SiftPreaggFamilyMetaHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncubes;
	uint8		grain;				/* SiftPreaggGranularity */
	uint8		pad0;
	uint16		ncond_preds;		/* sparse conditional predicates in SEC_PREAGG_COND_STREAMS */
	uint32		flags;
	uint64		predicate_hash;		/* canonical index predicate identity (0 if none) */
	uint64		total_stream_bytes;	/* total wire bytes across all cubes */
} SiftPreaggFamilyMetaHdr;

StaticAssertDecl(sizeof(SiftPreaggFamilyMetaHdr) == 32, "SiftPreaggFamilyMetaHdr must be 32 bytes");

typedef struct SiftPreaggCubeMeta
{
	uint8		cube_idx;
	uint8		ndims;
	uint8		nmeasures;
	uint8		ndistinct;
	uint8		nsketches;
	uint8		cube_flags;			/* SIFT_PCUBE_* */
	uint16		cal_transforms;		/* SIFT_CFAM_CAL_* */
	uint16		dict_domains;		/* SIFT_CFAM_DICT_* */
	uint16		ncond_streams;		/* sparse conditional streams on this cube */
	uint32		state_caps;			/* SIFT_CFAM_CAP_* */
	uint64		dims_hash;			/* canonical hash of (dim_leaf, dim_kind) set */
	uint64		predicate_hash;		/* canonical index predicate identity */
	uint64		cell_count;			/* persisted cell count in this cube */
	uint64		stream_bytes;		/* wire bytes of this cube (dir + sketches + cells + dist share) */
	uint32		block_count;		/* 8 KB blocks covered by this cube */
	uint32		avg_cells_per_gran;	/* mean cells per granule */
	uint64		elem_count;			/* total raw elements/members aggregated into this cube */
	uint64		member_row_count;	/* base rows corresponding to elem_count */
} SiftPreaggCubeMeta;

#define SIFT_PAG_CUBE_META_VER1_SIZE		offsetof(SiftPreaggCubeMeta, elem_count)
StaticAssertDecl(SIFT_PAG_CUBE_META_VER1_SIZE == 56, "SiftPreaggCubeMeta version 1 prefix must be 56 bytes");
StaticAssertDecl(sizeof(SiftPreaggCubeMeta) == 72, "SiftPreaggCubeMeta must be 72 bytes");

static inline double
sift_preagg_cube_meta_row_elems(const SiftPreaggCubeMeta *cm)
{
	return (cm != NULL && cm->elem_count > 0 && cm->member_row_count > 0)
		? (double) cm->elem_count / (double) cm->member_row_count
		: 0.0;
}

typedef struct SiftPreaggFamilyMeta
{
	SiftPreaggFamilyMetaHdr hdr;
	SiftPreaggCubeMeta cube[SIFT_PREAGG_MAX_CUBES];
} SiftPreaggFamilyMeta;

extern bool sift_preagg_family_meta_decode(const void *raw, uint64 len, SiftPreaggFamilyMeta *out);
extern bool sift_preagg_family_meta_read(Relation rel, const SiftPart *part, SiftPreaggFamilyMeta *out);
extern void sift_preagg_family_meta_accum(SiftPreaggFamilyMeta *dst, const SiftPreaggFamilyMeta *src);
extern void sift_preagg_family_meta_scale(SiftPreaggFamilyMeta *fm, double factor);

struct SiftPreaggIndexSpec;
struct SiftPreaggPartInput;

#endif							/* SIFT_PREAGG_FAMILY_META_H */
