#ifndef SIFT_COL_F2_PREAGG_STORAGE_H
#define SIFT_COL_F2_PREAGG_STORAGE_H

#include "col/f2/preagg/v2.h"
#include "col/f2/derived/derived.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/ffi.h"
#include "core/f2/meta.h"
#include "core/sift.h"
#include "col/f2/part/format.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/compact/compact.h"
#include "col/f2/part/ffi.h"
#include "col/f2/rowbuf/rowbuf.h"
#include "core/f2/col_delta/col_delta.h"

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

#define SIFT_PREAGG_SYNOPSIS_MAGIC		UINT32_C(0x50435359)	/* "PCSY" */
#define SIFT_PREAGG_SYNOPSIS_VERSION_1	1
#define SIFT_PREAGG_SYNOPSIS_VERSION_2	2
#define SIFT_PREAGG_SYNOPSIS_VERSION	3

#define SIFT_PSYN_HAS_CUBE_STATS		(UINT32_C(1) << 0)
#define SIFT_PSYN_HAS_FAMILY_META		(UINT32_C(1) << 1)

typedef struct SiftPreaggCostSynopsisHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncubes;
	uint32		flags;					/* SIFT_PSYN_* */
	uint32		crc32c;					/* CRC32C from derived_link_gen through end of cube[ncubes] */
	uint64		derived_link_gen;		/* must match meta->derived_link_gen */
	BlockNumber derived_link_blk;		/* must match meta->derived_link_blk */
	uint32		nderived_links;			/* must match meta->nderived_links */
	SiftDerivedLinkHeader link_hdr;		/* 48 bytes: ledger header snapshot at derived_link_gen */
	uint64		sample_part_bytes;		/* sample derived part byte size */
	uint64		fm_total_stream_bytes;	/* total family-meta wire bytes across cubes */
	uint8		fm_grain;				/* SiftPreaggGranularity */
	uint8		pad0;
	uint16		fm_ncond_preds;			/* sparse conditional predicates count */
	uint32		fm_flags;				/* SiftPreaggFamilyMetaHdr.flags */
} SiftPreaggCostSynopsisHdr;

StaticAssertDecl(sizeof(SiftPreaggCostSynopsisHdr) == 104, "SiftPreaggCostSynopsisHdr must be 104 bytes");
StaticAssertDecl(offsetof(SiftPreaggCostSynopsisHdr, derived_link_gen) == 16, "synopsis CRC starts at derived_link_gen");

typedef struct SiftPreaggCostSynopsisCube
{
	uint64		cube_bytes;				/* sampled cube bytes */
	uint64		cube_cells;				/* sampled cube cells */
	uint64		fm_cell_count;			/* accumulated/scaled family-meta cell count */
	uint64		fm_stream_bytes;		/* accumulated/scaled family-meta stream bytes */
	uint32		fm_block_count;			/* accumulated/scaled family-meta block count */
	uint8		fm_ndims;				/* cube dimension count */
	uint8		fm_nmeasures;			/* cube measure count */
	uint16		fm_ncond_streams;		/* sparse conditional streams on this cube */
	uint32		soa_blocks;				/* decode blocks of the sampled granules, 0: unknown */
	uint32		lead_keys;				/* distinct leading-dimension keys per sampled block, summed */
	uint64		fm_elem_count;			/* accumulated/scaled family-meta element count */
	uint64		fm_member_row_count;	/* accumulated/scaled family-meta member row count */
} SiftPreaggCostSynopsisCube;

#define SIFT_PREAGG_SYNOPSIS_CUBE_VER1_SIZE	offsetof(SiftPreaggCostSynopsisCube, soa_blocks)
#define SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE	offsetof(SiftPreaggCostSynopsisCube, fm_elem_count)
StaticAssertDecl(SIFT_PREAGG_SYNOPSIS_CUBE_VER1_SIZE == 40, "SiftPreaggCostSynopsisCube version 1 prefix must be 40 bytes");
StaticAssertDecl(SIFT_PREAGG_SYNOPSIS_CUBE_VER2_SIZE == 48, "SiftPreaggCostSynopsisCube version 2 prefix must be 48 bytes");
StaticAssertDecl(sizeof(SiftPreaggCostSynopsisCube) == 64, "SiftPreaggCostSynopsisCube must be 64 bytes");

typedef struct SiftPreaggSoaSample
{
	double		cells;					/* estimated cells of the cube in the part */
	uint32		blocks;					/* decode blocks of the sampled granules, 0: unknown */
	uint32		lead_keys;				/* distinct leading-dimension keys per sampled block, summed */
} SiftPreaggSoaSample;

typedef struct SiftPreaggCostSynopsis
{
	SiftPreaggCostSynopsisHdr hdr;
	SiftPreaggCostSynopsisCube cube[SIFT_PREAGG_MAX_CUBES];
} SiftPreaggCostSynopsis;

StaticAssertDecl(sizeof(SiftColMetaPageData) + sizeof(SiftOwnerRoot) + sizeof(SiftMetaInlineHeader) +
				 SIFT_META_INLINE_MAX_PARTS * sizeof(SiftPartitionEntry) +
				 sizeof(SiftPreaggCostSynopsisHdr) +
				 SIFT_PREAGG_MAX_CUBES * sizeof(SiftPreaggCostSynopsisCube) <= SIFT_PAGE_PAYLOAD,
				 "planner cost synopsis must fit on block 0");

static inline bool
sift_f24_cost_synopsis_write_allowed(void)
{
	return sift_f24_ext_write_allowed();
}

extern const SiftPreaggPart *sift_preagg_summary_open(Relation rel, const SiftPart *part);
extern SiftPreaggSoaSample sift_preagg_sample_soa_cube(Relation index, const SiftPreaggPart *pp, int k, double fallback);
extern bool sift_preagg_cost_synopsis_decode(const SiftColMetaPageData *meta, const void *tail, Size tail_len,
											 SiftPreaggCostSynopsis *out);
extern SiftColMetaPageData sift_preagg_cost_synopsis_read_meta(Relation index, SiftPreaggCostSynopsis *syn_out,
															   bool *has_syn_out);
extern void sift_preagg_cost_synopsis_to_family_meta(const SiftPreaggCostSynopsis *syn, SiftPreaggFamilyMeta *out);

struct SiftColSchema;

#define SIFT_PREAGG_COND_MAX_TERMS		4
#define SIFT_PREAGG_COND_MAX_STREAMS	16
#define SIFT_PREAGG_COND_STR_MAX		64

typedef struct SiftPreaggCondTerm
{
	uint16		leaf;
	uint8		op;					/* SiftPreaggCondOp */
	uint8		val_kind;			/* SiftPreaggCondValKind */
	uint32		str_len;
	int64		val_i64;			/* int64 value or bitcast float8 */
	char		str_val[SIFT_PREAGG_COND_STR_MAX];
} SiftPreaggCondTerm;

StaticAssertDecl(sizeof(SiftPreaggCondTerm) == 80, "SiftPreaggCondTerm must be 80 bytes");

typedef struct SiftPreaggCondPred
{
	uint64		pred_hash;
	uint8		nterms;
	uint8		pad[7];
	SiftPreaggCondTerm terms[SIFT_PREAGG_COND_MAX_TERMS];
} SiftPreaggCondPred;

StaticAssertDecl(sizeof(SiftPreaggCondPred) == 336, "SiftPreaggCondPred must be 336 bytes");

typedef struct SiftPreaggCondStreamDesc
{
	SiftPreaggCondPred pred;
	uint16		meas_leaf;			/* SIFT_PREAGG_COND_COUNT_STAR for count(*) */
	uint8		meas_kind;			/* 0 for count(*), else SiftPreaggMeasKind */
	uint8		pad[5];
} SiftPreaggCondStreamDesc;

StaticAssertDecl(sizeof(SiftPreaggCondStreamDesc) == 344, "SiftPreaggCondStreamDesc must be 344 bytes");

typedef struct SiftPreaggCondSecHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncubes;
	uint16		nstreams;
	uint16		pad0;
	uint32		ngranules;
	uint32		nentries;
	uint32		flags;
} SiftPreaggCondSecHdr;

StaticAssertDecl(sizeof(SiftPreaggCondSecHdr) == 24, "SiftPreaggCondSecHdr must be 24 bytes");

typedef struct SiftPreaggCondEntry
{
	uint16		cube_idx;
	uint16		stream_idx;
	uint32		granule;
	uint32		cell_idx;
	uint32		pad0;
	uint64		row_count;
	SiftPreaggMeasure meas;
} SiftPreaggCondEntry;

StaticAssertDecl(sizeof(SiftPreaggCondEntry) == 72, "SiftPreaggCondEntry must be 72 bytes");

typedef struct SiftPreaggCondPart
{
	SiftPreaggCondSecHdr hdr;
	SiftPreaggCondStreamDesc *streams;
	SiftPreaggCondEntry *entries;
} SiftPreaggCondPart;

extern bool sift_preagg_cond_parse_expr(const List *quals, const struct SiftColSchema *schema,
										const int *first, const int16 *phys_map,
										SiftPreaggCondPred *out);

struct SiftPreaggIndexSpec;
struct SiftPreaggPartInput;

extern SiftPreaggCondPart *sift_preagg_cond_open(Relation rel, const SiftPart *part);
extern int sift_preagg_cond_find_stream(const SiftPreaggCondStreamDesc *streams, int nstreams,
										const SiftPreaggCondPred *pred, int meas_leaf,
										bool is_count_star);
extern const SiftPreaggCondEntry *sift_preagg_cond_lookup(const SiftPreaggCondPart *cp,
														  uint16 cube_idx, uint32 granule,
														  uint32 cell_idx, uint16 stream_idx);

typedef enum SiftCondLiteralKind
{
	SIFT_LIT_NONE = 0,
	SIFT_LIT_INT,
	SIFT_LIT_BOOL,
	SIFT_LIT_TEMPORAL,
	SIFT_LIT_NUMERAL,
	SIFT_LIT_FLOAT,
	SIFT_LIT_TEXT
} SiftCondLiteralKind;

typedef struct SiftCondLiteral
{
	int			kind;			/* SiftCondLiteralKind */
	int64		i;
	double		f;
	const char *s;
	size_t		len;
} SiftCondLiteral;

typedef struct SiftPreaggStreamCaps
{
	uint32		summary_flags;
	uint32		meas_flags[SIFT_PREAGG_MAX_MEAS];
	uint32		bins_flags;
	uint32		distinct_flags;
	uint32		sketch_flags;
} SiftPreaggStreamCaps;

struct SiftPreaggIndexSpec;

#ifdef SIFT_TESTING
extern int	sift_test_fail_contrib_level;
extern int	sift_test_fail_relink_rewrite;
#endif

#define SIFT_DERIVED_BATCH_DV (UINT32_C(1) << 8)
#define SIFT_DERIVED_BATCH_CD (UINT32_C(1) << 12)
#define SIFT_DERIVED_PART_PARTIALS (UINT32_C(1) << 11)

typedef struct SiftPreaggIndexOptions
{
	SiftDerivedOptions common;
	int         measures;
	int         sketches;
	int         unnest;
	int         dims;
	int         list_lookup;
	int         element_enum;
	int         grouping_sets;
	int         granularity;
} SiftPreaggIndexOptions;

typedef struct SiftPreaggIndexSpec
{
	SiftPreaggGranularity granularity;
	SiftPreaggPlan plan;
	int         group_leaf;
	Bitmapset  *dict_leaves;
	Bitmapset  *image_leaves;
	Bitmapset  *input_leaves;
	List       *predicate;
	uint64      att_bloom;
	SiftPreaggStreamCaps stream_caps;
	SiftListLookupSource lookup;
	int         ncond_streams;
	SiftPreaggCondStreamDesc cond_streams[SIFT_PREAGG_COND_MAX_STREAMS];
} SiftPreaggIndexSpec;

extern void sift_preagg_validate_measures(const char *value);
extern void sift_preagg_validate_sketches(const char *value);
extern void sift_preagg_validate_unnest(const char *value);
extern void sift_preagg_validate_dims(const char *value);
extern void sift_preagg_validate_grouping_sets(const char *value);

extern const SiftDerivedOps sift_preagg_derived_ops;
extern SiftPreaggGranularity sift_preagg_index_granularity(Relation index);
extern const char *sift_preagg_index_base_error(Relation heap, Relation index, const SiftDerivedBase *base);
extern void *sift_preagg_index_prepare(Relation heap, Relation index, const SiftDerivedBase *base, bool creating);
extern void sift_preagg_index_part(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec,
								  const SiftDerivedSourcePart *source, SiftDerivedBuild *build);

typedef struct SiftPreaggCorrFilter
{
	uint64		src_gen;
	uint32		gran_lo;
	uint32		gran_hi;
	uint32		out_base;
	bool		apply_dv;
	bool		apply_cd;
	bool		reject_dv;
} SiftPreaggCorrFilter;
struct SiftTransformPreaggCorrs;
extern bool sift_preagg_index_merge(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec,
								   const SiftDerivedSourcePart *source, const SiftDerivedLedger *previous, SiftDerivedBuild *build);
struct SiftDv;
struct SiftDvGran;
extern struct SiftDv *sift_preagg_packed_dv(Relation index, const SiftDerivedRecord *record, const SiftPart *part,
											uint32 ng, uint64 rows, const SiftGranuleDesc *dir);
struct SiftLookupPartImpact;
struct SiftLookupPlanCtx;
struct SiftDerivedListBuildView;
extern bool sift_preagg_index_source_current(Relation index, const SiftDerivedBase *base, const SiftDerivedRecord *old, struct SiftJournalVerdict *verdict);
extern void sift_preagg_index_finish(Relation index, const void *spec, const SiftDerivedLedger *previous, SiftDerivedBuild *build);

typedef struct SiftPreaggCdDigest
{
	uint64		delta_cut;
	uint64		h0;
	uint64		h1;
} SiftPreaggCdDigest;

static inline bool
sift_preagg_cd_equal(SiftPreaggCdDigest a, SiftPreaggCdDigest b)
{
	return a.h0 == b.h0 && a.h1 == b.h1;
}

static inline uint64
sift_preagg_inputs_att_bloom(const Bitmapset *inputs, const SiftF2Store *store)
{
	uint64		bloom = 0;

	for (int leaf = -1; (leaf = bms_next_member(inputs, leaf)) >= 0;)
	{
		bloom |= sift_cd_att_bit(sift_f2_delta_attnum(store, leaf));
		bloom |= sift_cd_att_bit(sift_f2_delta_attnum(store, store->att_first[store->leaf_attno[leaf]]));
	}
	return bloom;
}

extern SiftPreaggCdDigest sift_preagg_cd_granule_digest(const SiftColDeltaGranMap *gm, uint64 att_bloom,
														const Bitmapset *inputs, const SiftF2Store *store);
extern SiftGranuleStateSec *sift_preagg_cd_read(Relation index, const SiftDerivedRecord *record, const SiftPart *part);
extern SiftColDeltaPartMap *sift_preagg_cd_prior_granule(Relation base, const SiftPartitionEntry *entry,
														 const SiftPartTailView *tail, uint64 version,
														 uint64 part_gen, uint32 ngranules, uint32 g, Snapshot snap,
														 uint64 att_bloom, const Bitmapset *inputs,
														 const SiftF2Store *store, SiftPreaggCdDigest applied);

typedef struct SiftPreaggPartInput
{
	const SiftDerivedBase *base;
	const SiftPart *part;
	const SiftColRemap *remap;
	const SiftDerivedPredicate *predicate;
	const SiftDv *dv;
	SiftColDeltaPartMap *cd_map;
	Bitmapset  *local_dicts;
} SiftPreaggPartInput;

struct SiftDerivedListBuild;
struct SiftPreaggStream;

#endif	/* SIFT_COL_F2_PREAGG_STORAGE_H */
