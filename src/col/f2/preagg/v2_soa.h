/*
 * col/f2/preagg/v2_soa.h - PAG2 v8 columnar (SoA) cube block format,
 * per-stream codecs, block zone maps, column projection, and block pruning.
 */
#ifndef SIFT_PREAGG_V2_SOA_H
#define SIFT_PREAGG_V2_SOA_H

#include "col/f2/preagg/v2.h"

#define SIFT_SOA_SLICE_BLOCKS			UINT8_C(2)

#define SIFT_SOA_MEAS_SINGLETON			(UINT8_C(1) << 1)
#define SIFT_SOA_MEAS_IS_FLOAT			(UINT8_C(1) << 3)
#define SIFT_SOA_MEAS_HAS_SPECIAL		(UINT8_C(1) << 5)

/* Per-stream codecs for SoA vectors. */
typedef enum SiftSoaCodec
{
	SIFT_SOA_CODEC_OMIT = 0,		/* all zero / default (0 payload bytes) */
	SIFT_SOA_CODEC_CONST = 1,		/* single repeated value */
	SIFT_SOA_CODEC_ALIAS = 2,		/* identical to an earlier stream in this block */
	SIFT_SOA_CODEC_RLE = 3,			/* run-length encoded (value, run_len) pairs */
	SIFT_SOA_CODEC_FOR_BP = 4,		/* frame-of-reference + bitpacked */
	SIFT_SOA_CODEC_DELTA_FOR = 5,	/* delta + frame-of-reference + bitpacked */
	SIFT_SOA_CODEC_WIDTH_EXC = 6,	/* min lossless width + exception list */
	SIFT_SOA_CODEC_RAW = 7,			/* raw / structured stream bytes */
	SIFT_SOA_CODEC_FACT_SOA = 8,	/* columnar per-fact stream with elem aliasing + enum dict */
	SIFT_SOA_CODEC_BINS_ELIDE = 9	/* bins stream with 1-byte elided-bin index reconstructed from row_count - sum4 */
} SiftSoaCodec;

/* Logical stream identifiers within a single SoA block. */
#define SIFT_SOA_STR_ROWS			0u
#define SIFT_SOA_STR_DIM_BASE		2u
#define SIFT_SOA_STR_DIM(d)			(SIFT_SOA_STR_DIM_BASE + (uint32) (d))
#define SIFT_SOA_STR_MEAS_BASE		(SIFT_SOA_STR_DIM_BASE + SIFT_PREAGG_MAX_DIMS)
#define SIFT_SOA_STR_MEAS(m)		(SIFT_SOA_STR_MEAS_BASE + (uint32) (m))
#define SIFT_SOA_STR_BINS			(SIFT_SOA_STR_MEAS_BASE + SIFT_PREAGG_MAX_MEAS)
#define SIFT_SOA_STR_FACT			(SIFT_SOA_STR_BINS + 1u)

typedef struct SiftPreaggDimBound
{
	bool		has_lo;
	bool		has_hi;
	int64		lo;					/* inclusive lower bound */
	int64		hi;					/* inclusive upper bound */
	bool		require_nonnull;
	bool		require_null;
	uint16		nspans;				/* > 0: block must overlap at least one [span_lo[s], span_hi[s]] */
	const int64 *span_lo;
	const int64 *span_hi;
} SiftPreaggDimBound;

typedef struct SiftPreaggReadSpec
{
	uint16		dim_mask;			/* bit d: decode dimension d */
	uint16		meas_mask;			/* bit m: decode measure m */
	uint64		dist_mask;			/* bit s: decode distinct slot s */
	uint16		sketch_mask;		/* bit s: decode sketch s */
	bool		need_bins;
	bool		need_fact;
	bool		soa_only;			/* populate SiftPreaggSoaGran instead of AoS cells */
	uint16		bound_mask;			/* bit d: dim_bound[d] is active for block pruning */
	SiftPreaggDimBound dim_bound[SIFT_PREAGG_MAX_DIMS];
	double		max_stored_work;	/* > 0: reject pre-decode when kept_cells * cell_work >= max_stored_work */
	double		cell_work;
	bool	   *budget_exceeded;	/* optional output flag set true on pre-decode rejection */
	uint64	   *slice_wlen;			/* optional output: wire length of granule slice */
	double	   *budget_work;		/* optional output: rejected kept_cells * cell_work */
	bool	   *budget_all_blocks;	/* optional output: true if all SoA blocks survived pruning */
} SiftPreaggReadSpec;

typedef struct SiftPreaggSoaGran
{
	uint32		ncells;
	uint64	   *row_count;
	uint16	   *dim_null_mask;		/* NULL when no surviving cell has any NULL dimension */
	uint8	   *grp_flags;			/* NULL when all surviving cells have flags == 0 */
	uint16		dim_mask;
	int64	   *dim_i64[SIFT_PREAGG_MAX_DIMS];
	uint32	   *dim_u32[SIFT_PREAGG_MAX_DIMS];
	uint16		meas_mask;
	SiftPreaggMeasure *meas[SIFT_PREAGG_MAX_MEAS];
} SiftPreaggSoaGran;

/* Vector codecs (v2_soa_codec.c) */
extern uint8 sift_soa_encode_u64(const uint64 *vals, uint32 n, bool is_signed,
								 bool allow_exc, SiftPartBuf *out);
extern bool sift_soa_decode_u64(uint8 codec, const uint8 *data, uint32 len,
								uint32 n, bool is_signed, uint64 *out);
extern void sift_soa_put_bitmap(const uint8 *flags, uint32 n, SiftPartBuf *out);
/* SoA block pack / unpack / pruning / inspection (v2_soa.c) */
extern void sift_preagg_soa_gran_pack(const SiftPreaggCubeDesc *cd, const void *cells,
									  uint32 ncells, SiftPartBuf *out);
extern bool sift_preagg_soa_gran_unpack_into(const SiftPreaggCubeDesc *cd,
											 const void *wire, uint64 wlen,
											 SiftPartBuf *cells_buf, uint32 *ncells_out);
extern bool sift_preagg_soa_gran_unpack_projected(const SiftPreaggCubeDesc *cd,
												  const void *wire, uint64 wlen,
												  const SiftPreaggReadSpec *spec,
												  void **cells_out,
												  SiftPreaggSoaGran *soa_out,
												  uint32 *ncells_out,
												  bool *pruned_all_out);
extern uint64 sift_preagg_gran_wire_len(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g);
extern bool sift_preagg_gran_exceeds_budget(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g,
											const SiftPreaggReadSpec *spec);

#endif							/* SIFT_PREAGG_V2_SOA_H */
