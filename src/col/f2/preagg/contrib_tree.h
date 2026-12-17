#ifndef SIFT_PREAGG_CONTRIB_TREE_H
#define SIFT_PREAGG_CONTRIB_TREE_H

#include "col/f2/derived/derived.h"
#include "col/f2/preagg/v2.h"

#define SIFT_CONTRIB_FANOUT			16
#define SIFT_CONTRIB_MAX_LEVELS		5
#define SIFT_CONTRIB_META_MAGIC		UINT32_C(0x50435431)	/* "PCT1" */
#define SIFT_CONTRIB_META_VER		1

/* Per-state-stream maintenance capability flags */
#define SIFT_PSTREAM_ADDITIVE		(UINT32_C(1) << 0)
#define SIFT_PSTREAM_EXTREMA		(UINT32_C(1) << 1)
#define SIFT_PSTREAM_MERGE_ONLY		(UINT32_C(1) << 2)

typedef struct SiftPreaggStreamCaps
{
	uint32		summary_flags;
	uint32		meas_flags[SIFT_PREAGG_MAX_MEAS];
	uint32		bins_flags;
	uint32		distinct_flags;
	uint32		sketch_flags;
} SiftPreaggStreamCaps;

typedef struct SiftPreaggKeyBound
{
	uint32		dim_null_mask;
	uint32		ndims;
	int64		keys[SIFT_PREAGG_MAX_DIMS];
} SiftPreaggKeyBound;

typedef struct SiftPreaggContribDesc
{
	uint64		logical_id;
	uint64		derived_gen;
	uint64		src_gen_lo;
	uint64		src_gen_hi;
	uint32		cube_mask;
	uint32		stream_caps;
	uint32		child_count;
	uint32		level;
	BlockNumber block_ref;
	uint32		nbytes;
	SiftPreaggKeyBound key_lo;
	SiftPreaggKeyBound key_hi;
} SiftPreaggContribDesc;

typedef struct SiftPreaggContribChild
{
	uint64		logical_id;
	uint64		derived_gen;
	uint64		src_gen_lo;
	uint64		src_gen_hi;
	BlockNumber block_ref;
	uint32		stream_caps;
	SiftPreaggKeyBound key_lo;
	SiftPreaggKeyBound key_hi;
} SiftPreaggContribChild;

typedef struct SiftPreaggContribSecHdr
{
	uint32		magic;
	uint16		version;
	uint16		fanout;
	uint32		level;
	uint32		nchildren;
	uint32		ncubes;
	uint32		nmeasures;
	uint32		stream_caps;
	uint32		meas_caps[SIFT_PREAGG_MAX_MEAS];
	SiftPreaggContribDesc self;
} SiftPreaggContribSecHdr;

static inline uint64
sift_contrib_node_gen(uint32 level, uint32 ordinal)
{
	return SIFT_DERIVED_CONTRIB_GEN_BASE | ((uint64) level << 48) | (uint64) ordinal;
}

static inline uint32
sift_contrib_node_level(const SiftDerivedRecord *r)
{
	return r->link.src_ndead >> 16;
}

static inline uint32
sift_contrib_node_nchildren(const SiftDerivedRecord *r)
{
	return r->link.src_ndead & UINT32_C(0xFFFF);
}

struct SiftPreaggIndexSpec;

typedef struct SiftContribTreeOut
{
	SiftDerivedRecord *nodes;
	bool	   *carried;
	int			nnodes;
	int			cap;
} SiftContribTreeOut;

extern bool sift_preagg_record_mergeable(const SiftDerivedRecord *r);

extern void sift_preagg_mark_global_members(SiftDerivedBuild *build, bool mark_members, bool skip_synthetic);

extern bool sift_preagg_contrib_tree_build(Relation index, const struct SiftPreaggIndexSpec *spec,
										   const SiftDerivedLedger *previous, SiftDerivedBuild *build,
										   const SiftDerivedRecord *leaves, int nleaves,
										   SiftContribTreeOut *out);

extern bool sift_preagg_contrib_tree_finish(Relation index, const struct SiftPreaggIndexSpec *spec,
											const SiftDerivedLedger *previous, SiftDerivedBuild *build);

extern void *sift_preagg_contrib_patch_parts(Relation index, const SiftPart *prior_part,
											 const SiftPart *const *retired_parts, int nretired,
											 const SiftPart *const *added_parts, int nadded,
											 uint64 *out_len);

#ifdef SIFT_TESTING
extern int	sift_test_fail_contrib_level;
extern int	sift_test_fail_relink_rewrite;
#endif

#endif							/* SIFT_PREAGG_CONTRIB_TREE_H */
