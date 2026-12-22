/*
 * col/f2/preagg/v2_soa.h - PAG2 v8 columnar (SoA) cube block format,
 * per-stream codecs, block zone maps, column projection, and block pruning.
 */
#ifndef SIFT_PREAGG_V2_SOA_H
#define SIFT_PREAGG_V2_SOA_H

#include "col/f2/preagg/v2.h"

/* Minimum granule cell count to emit SoA blocks; smaller granules stay compact row. */
#define SIFT_PAG_SOA_MIN_CELLS			32u
/* Adaptive SoA block size bounds (cells per block). */
#define SIFT_PAG_SOA_BLK_MIN			512u
#define SIFT_PAG_SOA_BLK_MAX			2048u
#define SIFT_PAG_SOA_BLK_TARGET_BYTES	4096u
/* Format 2.5 (PAG2 v9) adaptive micro-block bounds for sorted leading dims. */
#define SIFT_PAG_SOA_MICRO_MIN			64u
#define SIFT_PAG_SOA_MICRO_MAX			(SIFT_PAG_SOA_MICRO_MIN + SIFT_PAG_SOA_MICRO_MIN / 2u)
#define SIFT_PAG_SOA_SEEK_MIN_KEYS		64u

/* Granule slice framing tag in PAG2 v8/v9. */
#define SIFT_SOA_SLICE_ROW				UINT8_C(1)
#define SIFT_SOA_SLICE_BLOCKS			UINT8_C(2)
#define SIFT_SOA_SLICE_SEEK_BLOCKS		UINT8_C(3)

static inline bool
sift_soa_slice_is_blocks(uint8 slice_kind)
{
	return slice_kind == SIFT_SOA_SLICE_BLOCKS || slice_kind == SIFT_SOA_SLICE_SEEK_BLOCKS;
}

static inline uint64
sift_soa_lead_bloom_bits(int64 key)
{
	const uint64 h = sift_fmix64((uint64) key);

	return (UINT64_C(1) << (h & 63u)) | (UINT64_C(1) << ((h >> 32) & 63u));
}

/* Measure sub-stream flags shared between v2_soa_pack.c and v2_soa.c. */
#define SIFT_SOA_MEAS_CNT_ALIAS_ROWS	(UINT8_C(1) << 0)
#define SIFT_SOA_MEAS_SINGLETON			(UINT8_C(1) << 1)
#define SIFT_SOA_MEAS_HAS_SUM_HI		(UINT8_C(1) << 2)
#define SIFT_SOA_MEAS_IS_FLOAT			(UINT8_C(1) << 3)
#define SIFT_SOA_MEAS_HAS_SCALE			(UINT8_C(1) << 4)
#define SIFT_SOA_MEAS_HAS_SPECIAL		(UINT8_C(1) << 5)
#define SIFT_SOA_MEAS_FLOAT_SOA			(UINT8_C(1) << 6)
#define SIFT_SOA_MEAS_SPLIT_EXTREMA		(UINT8_C(1) << 7)

/* Columnar float measure sub-stream flags (when SIFT_SOA_MEAS_FLOAT_SOA is set). */
#define SIFT_SOA_FMEAS_ALL_PRESENT		(UINT8_C(1) << 0)
#define SIFT_SOA_FMEAS_HAS_SUM_LO		(UINT8_C(1) << 1)
#define SIFT_SOA_FMEAS_HAS_EXTREMA		(UINT8_C(1) << 2)
#define SIFT_SOA_FMEAS_ALL_NON_SING		(UINT8_C(1) << 3)
#define SIFT_SOA_FMEAS_MIN_IS_MAX		(UINT8_C(1) << 4)
#define SIFT_SOA_FMEAS_VALID_MASK		UINT8_C(0x1F)

/* Columnar float8 vector sub-codecs. */
#define SIFT_SOA_F8_OMIT				UINT8_C(0)
#define SIFT_SOA_F8_CONST				UINT8_C(1)
#define SIFT_SOA_F8_INT64				UINT8_C(2)
#define SIFT_SOA_F8_RAW					UINT8_C(3)
#define SIFT_SOA_F8_SCALED_I64			UINT8_C(4)
#define SIFT_SOA_F8_SCALE_SHIFTS		10

/* Columnar FACT stream flags (when SIFT_SOA_CODEC_FACT_SOA is used). */
#define SIFT_SOA_FACT_CNT_ALIAS_ROWS	(UINT8_C(1) << 0)
#define SIFT_SOA_FACT_HAS_MEAS			(UINT8_C(1) << 1)
#define SIFT_SOA_FACT_HAS_BINS			(UINT8_C(1) << 2)
#define SIFT_SOA_FACT_HAS_ENUM			(UINT8_C(1) << 3)
#define SIFT_SOA_FACT_VALID_MASK		UINT8_C(0x0F)

/* Per-measure / per-bins mode inside SIFT_SOA_CODEC_FACT_SOA. */
#define SIFT_SOA_FACT_MODE_OMIT			UINT8_C(0)
#define SIFT_SOA_FACT_MODE_ALIAS_ELEM	UINT8_C(1)
#define SIFT_SOA_FACT_MODE_MIXED		UINT8_C(2)
#define SIFT_SOA_FACT_MODE_FULL			UINT8_C(3)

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
#define SIFT_SOA_STR_FLAGS			1u
#define SIFT_SOA_STR_DIM_BASE		2u
#define SIFT_SOA_STR_DIM(d)			(SIFT_SOA_STR_DIM_BASE + (uint32) (d))
#define SIFT_SOA_STR_MEAS_BASE		(SIFT_SOA_STR_DIM_BASE + SIFT_PREAGG_MAX_DIMS)
#define SIFT_SOA_STR_MEAS(m)		(SIFT_SOA_STR_MEAS_BASE + (uint32) (m))
#define SIFT_SOA_STR_BINS			(SIFT_SOA_STR_MEAS_BASE + SIFT_PREAGG_MAX_MEAS)
#define SIFT_SOA_STR_FACT			(SIFT_SOA_STR_BINS + 1u)
#define SIFT_SOA_STR_SKETCH			(SIFT_SOA_STR_FACT + 1u)
#define SIFT_SOA_STR_DIST_BASE		(SIFT_SOA_STR_SKETCH + 1u)
#define SIFT_SOA_STR_DIST(s)		(SIFT_SOA_STR_DIST_BASE + (uint32) (s))
#define SIFT_SOA_MAX_STREAMS		(SIFT_SOA_STR_DIST_BASE + SIFT_PREAGG_MAX_DIST * (SIFT_PAG_NBINS + 1))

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

typedef struct SiftPreaggSoaBlockMeta
{
	uint32		ncells;
	uint32		block_off;
	uint32		block_len;
	uint16		has_null_mask;
	uint16		all_null_mask;
	uint64		lead_bloom;
	uint32		nlead_keys;
	uint32		seek_off;
	uint32		seek_len;
	bool		has_lead_bloom;
	int64		min_key[SIFT_PREAGG_MAX_DIMS];
	int64		max_key[SIFT_PREAGG_MAX_DIMS];
} SiftPreaggSoaBlockMeta;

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
extern bool sift_soa_vec_equal_u64(const uint64 *a, const uint64 *b, uint32 n);
extern void sift_soa_put_bitmap(const uint8 *flags, uint32 n, SiftPartBuf *out);
extern bool sift_soa_get_bitmap(SiftSpan *sp, uint32 n, uint8 *flags);

/* SoA block pack / unpack / pruning / inspection (v2_soa.c) */
extern bool sift_preagg_soa_should_use(int ncubes, uint32 ng, uint32 *const *first);
extern void sift_preagg_soa_gran_pack(const SiftPreaggCubeDesc *cd, const void *cells,
									  uint32 ncells, SiftPartBuf *out);
extern void sift_preagg_soa_cube_pack(const SiftPreaggCubeDesc *cd, uint32 ng,
									  const uint32 *first, const SiftPartBuf *cells,
									  uint32 *wdir, SiftPartBuf *packed);
extern bool sift_preagg_soa_block_matches(const SiftPreaggCubeDesc *cd,
										  const SiftPreaggSoaBlockMeta *bm,
										  const uint8 *dir_buf,
										  const SiftPreaggReadSpec *spec);
extern void sift_preagg_soa_filter_blocks(const SiftPreaggCubeDesc *cd,
										  const SiftPreaggSoaBlockMeta *metas,
										  uint32 nblocks,
										  const uint8 *dir_buf,
										  const SiftPreaggReadSpec *spec,
										  bool *keep);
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
extern bool sift_preagg_soa_try_skip(const SiftPreaggCubeDesc *cd,
									 const uint8 *hdr_buf, size_t hdr_len, uint64 wlen,
									 const SiftPreaggReadSpec *spec, uint32 *need_bytes_out,
									 bool *pruned_all_out, bool *budget_exceeded_out);
extern uint64 sift_preagg_gran_wire_len(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g);
extern bool sift_preagg_soa_gran_inspect(const SiftPreaggCubeDesc *cd,
										 const void *wire, uint64 wlen,
										 uint32 *nblocks_out, uint32 *ncells_out,
										 uint64 *soa_bytes_out, uint64 *row_bytes_out);
extern bool sift_preagg_soa_gran_lead_keys(const SiftPreaggCubeDesc *cd, const void *wire, uint64 wlen,
										   uint64 *nblocks_out, uint64 *lead_keys_out);
extern bool sift_preagg_soa_parse_block_dir(const SiftPreaggCubeDesc *cd,
											const uint8 *dir_buf, uint32 dir_len,
											uint8 slice_kind, uint32 nblocks,
											uint32 payload_len,
											SiftPreaggSoaBlockMeta *metas);
extern void sift_preagg_ensure_granule_dir(Relation rel, const SiftPreaggPart *pp, const SiftPreaggCubeDesc *cd, SiftPreaggRead *r);
extern bool sift_preagg_gran_exceeds_budget(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g,
											const SiftPreaggReadSpec *spec);

#endif							/* SIFT_PREAGG_V2_SOA_H */
