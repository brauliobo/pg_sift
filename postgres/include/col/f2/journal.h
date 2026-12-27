#ifndef SIFT_COL_F2_JOURNAL_H
#define SIFT_COL_F2_JOURNAL_H
extern void (*const sift_vtbl_f2_agg_host[])(void);
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
#include "col/f2/preagg/v2.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/meta.h"
#include "core/f2/meta.h"
#include "core/sift.h"
#include "col/f2/ffi.h"
#include "col/f2/f2.h"
#include "col/f2/part/ffi.h"
#include "core/f2/ffi.h"
#define SIFT_SOA_SLICE_BLOCKS			UINT8_C(2)
#define SIFT_SOA_MEAS_SINGLETON			(UINT8_C(1) << 1)
#define SIFT_SOA_MEAS_IS_FLOAT			(UINT8_C(1) << 3)
#define SIFT_SOA_MEAS_HAS_SPECIAL		(UINT8_C(1) << 5)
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
typedef struct SiftPreaggSoaGran SiftPreaggSoaGran;
#define sift_soa_encode_u64 ((uint8 (*)(const uint64 *vals, uint32 n, bool is_signed, bool allow_exc, SiftPartBuf *out)) sift_vtbl_f2_storage_host_pg[363])
#define sift_soa_decode_u64 ((bool (*)(uint8 codec, const uint8 *data, uint32 len, uint32 n, bool is_signed, uint64 *out)) sift_vtbl_f2_storage_host_pg[362])
#define sift_soa_put_bitmap ((void (*)(const uint8 *flags, uint32 n, SiftPartBuf *out)) sift_vtbl_f2_storage_host_pg[364])
#define sift_preagg_soa_gran_pack ((void (*)(const SiftPreaggCubeDesc *cd, const void *cells, uint32 ncells, SiftPartBuf *out)) sift_vtbl_f2_scope_host_pg[120])
#define sift_preagg_soa_gran_unpack_into ((bool (*)(const SiftPreaggCubeDesc *cd, const void *wire, uint64 wlen, SiftPartBuf *cells_buf, uint32 *ncells_out)) sift_vtbl_f2_scope_host_pg[121])
#define sift_preagg_soa_gran_unpack_projected ((bool (*)(const SiftPreaggCubeDesc *cd, const void *wire, uint64 wlen, const SiftPreaggReadSpec *spec, void **cells_out, SiftPreaggSoaGran *soa_out, uint32 *ncells_out, bool *pruned_all_out)) sift_vtbl_f2_scope_host_pg[122])
extern uint64 sift_preagg_gran_wire_len(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g);
extern bool sift_preagg_gran_exceeds_budget(Relation rel, const SiftPreaggPart *pp, int cube, uint32 g, const SiftPreaggReadSpec *spec);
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
SIFT_META_INLINE_MAX_PARTS * sizeof(SiftPartitionEntry) + sizeof(SiftPreaggCostSynopsisHdr) + SIFT_PREAGG_MAX_CUBES * sizeof(SiftPreaggCostSynopsisCube) <= SIFT_PAGE_PAYLOAD, "planner cost synopsis must fit on block 0");
#define sift_preagg_summary_open ((const SiftPreaggPart * (*)(Relation rel, const SiftPart *part)) sift_vtbl_f2_scope_host_pg[123])
#define sift_preagg_sample_soa_cube ((SiftPreaggSoaSample (*)(Relation index, const SiftPreaggPart *pp, int k, double fallback)) sift_vtbl_f2_scope_host_pg[117])
#define sift_preagg_cost_synopsis_decode ((bool (*)(const SiftColMetaPageData *meta, const void *tail, Size tail_len, SiftPreaggCostSynopsis *out)) sift_vtbl_f2_scope_host_pg[78])
extern SiftColMetaPageData sift_preagg_cost_synopsis_read_meta(Relation index, SiftPreaggCostSynopsis *syn_out, bool *has_syn_out);
#define sift_preagg_cost_synopsis_to_family_meta ((void (*)(const SiftPreaggCostSynopsis *syn, SiftPreaggFamilyMeta *out)) sift_vtbl_f2_scope_host_pg[80])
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
typedef struct SiftPreaggCondPart SiftPreaggCondPart;
extern bool sift_preagg_cond_parse_expr(const List *quals, const struct SiftColSchema *schema, const int *first, const int16 *phys_map, SiftPreaggCondPred *out);
struct SiftPreaggIndexSpec;
extern SiftPreaggCondPart *sift_preagg_cond_open(Relation rel, const SiftPart *part);
extern int sift_preagg_cond_find_stream(const SiftPreaggCondStreamDesc *streams, int nstreams, const SiftPreaggCondPred *pred, int meas_leaf, bool is_count_star);
extern const SiftPreaggCondEntry *sift_preagg_cond_lookup(const SiftPreaggCondPart *cp, uint16 cube_idx, uint32 granule, uint32 cell_idx, uint16 stream_idx);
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
typedef struct SiftPreaggIndexSpec SiftPreaggIndexSpec;
#define sift_preagg_validate_measures ((void (*)(const char *value)) sift_vtbl_f2_scope_host_pg[131])
#define sift_preagg_validate_sketches ((void (*)(const char *value)) sift_vtbl_f2_scope_host_pg[132])
#define sift_preagg_validate_unnest ((void (*)(const char *value)) sift_vtbl_f2_scope_host_pg[133])
#define sift_preagg_validate_dims ((void (*)(const char *value)) sift_vtbl_f2_scope_host_pg[129])
#define sift_preagg_validate_grouping_sets ((void (*)(const char *value)) sift_vtbl_f2_scope_host_pg[130])
extern const SiftDerivedOps sift_preagg_derived_ops;
extern SiftPreaggGranularity sift_preagg_index_granularity(Relation index);
extern const char *sift_preagg_index_base_error(Relation heap, Relation index, const SiftDerivedBase *base);
#define sift_preagg_index_prepare ((void *(*)(Relation heap, Relation index, const SiftDerivedBase *base, bool creating)) sift_vtbl_f2_scope_host_pg[108])
extern void sift_preagg_index_part(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec, const SiftDerivedSourcePart *source, SiftDerivedBuild *build);
#define sift_preagg_index_merge ((bool (*)(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec, const SiftDerivedSourcePart *source, const SiftDerivedLedger *previous, SiftDerivedBuild *build)) sift_vtbl_f2_scope_host_pg[107])
struct SiftDv;
struct SiftDvGran;
extern struct SiftDv *sift_preagg_packed_dv(Relation index, const SiftDerivedRecord *record, const SiftPart *part, uint32 ng, uint64 rows, const SiftGranuleDesc *dir);
struct SiftDerivedListBuildView;
#define sift_preagg_index_source_current ((bool (*)(Relation index, const SiftDerivedBase *base, const SiftDerivedRecord *old, struct SiftJournalVerdict *verdict)) sift_vtbl_f2_scope_host_pg[109])
#define sift_preagg_index_finish ((void (*)(Relation index, const void *spec, const SiftDerivedLedger *previous, SiftDerivedBuild *build)) sift_vtbl_f2_scope_host_pg[104])
typedef struct SiftPreaggCdDigest
{
	uint64		delta_cut;
	uint64		h0;
	uint64		h1;
} SiftPreaggCdDigest;
extern SiftPreaggCdDigest sift_preagg_cd_granule_digest(const SiftColDeltaGranMap *gm, uint64 att_bloom, const Bitmapset *inputs, const SiftF2Store *store);
extern SiftGranuleStateSec *sift_preagg_cd_read(Relation index, const SiftDerivedRecord *record, const SiftPart *part);
extern SiftColDeltaPartMap *sift_preagg_cd_prior_granule(Relation base, const SiftPartitionEntry *entry,
														 const SiftPartTailView *tail, uint64 version,
														 uint64 part_gen, uint32 ngranules, uint32 g, Snapshot snap,
														 uint64 att_bloom, const Bitmapset *inputs,
														 const SiftF2Store *store, SiftPreaggCdDigest applied);
struct SiftDerivedListBuild;
#include "agg/engine.h"
typedef struct SiftPreaggVisibleParts
{
	const SiftPartDesc **clean;
	uint64	   *cd_bloom;
	int         nclean;
	int         nparts;
} SiftPreaggVisibleParts;
extern SiftPreaggVisibleParts sift_agg_preagg_visible_parts(Relation heap, Relation base, Snapshot snap, const SiftPlanSnapshot **plan_p, uint64 att_bloom);
typedef struct SiftPreaggBindLayout
{
	int			ncubes;
	SiftPreaggCubeDesc cube[SIFT_PREAGG_MAX_CUBES];
} SiftPreaggBindLayout;
typedef enum SiftPreaggRecordUnit
{
	SIFT_PREAGG_UNIT_NONE = 0,
	SIFT_PREAGG_UNIT_WHOLE_PART,
	SIFT_PREAGG_UNIT_PER_GRANULE,
	SIFT_PREAGG_UNIT_SINGLE_GRAN
} SiftPreaggRecordUnit;
typedef struct SiftPreaggStored
{
	Relation	index;
	Relation	heap;
	SiftDerivedLedger ledger;
	struct SiftDerivedCursor *cursor;
	uint64		att_bloom;
	const Bitmapset *inputs;
	bool		live;
	SiftDerivedBase binding;
	SiftPreaggGranularity granularity;
	bool		has_lookup;
	uint8		ndims;
	uint32		cell_size;
	uint64		derived_bytes;
	BlockNumber nblocks;
	SiftPreaggBindLayout plan_layout;
	bool		guarded;
	bool		scanned;
	bool		rejected;
	bool		ledger_loaded;
	bool		ledger_ready;
	bool		open_noted;
	bool		attached;
	MemoryContext open_cx;
	MemoryContext dv_cx;
	const SiftDv *dv;
	uint64		dv_part_gen;
	MemoryContext cd_cx;
	const struct SiftGranuleStateSec *cd;
	uint64		cd_part_gen;
} SiftPreaggStored;
static inline const char *
sift_preagg_veto_reason(const List *veto, Oid oid)
{
	foreach_node(List, entry, veto)
	{
		if ((Oid) intVal(linitial(entry)) == oid)
			return strVal(lsecond(entry));
	}
	return NULL;
}
extern List *sift_preagg_stored_candidates(Relation heap, Oid preferred, const List *veto);
extern bool sift_preagg_stored_can_open(Relation heap, Relation base, Relation derived, const List *fact_quals, int group_leaf, SiftDerivedBase *binding, const SiftPreaggIndexSpec **spec);
extern List *sift_preagg_stored_open_shared(Relation heap, Relation base, const List *fact_quals, int group_leaf, const List *const *vetos, int nvetos);
extern void sift_preagg_stored_close_list(List *stored);
typedef struct SiftPreaggCovReq
{
	const SiftColPred *preds;
	int			npred;
	const int  *req_leaves;
	const bool *req_is_str;
	const bool *req_month_inv;
	int			nreq;
	int			range_leaf;
	bool		range_month_aligned;
	int			month_leaf;
	int64		cal_stride;
	bool		cal_date_source;
} SiftPreaggCovReq;
extern bool sift_preagg_stored_open(SiftPreaggStored *stored, Relation heap, Relation base, Oid indexoid, const List *fact_quals, int group_leaf);
extern void sift_preagg_stored_note_open(SiftPreaggStored *stored);
extern void sift_preagg_stored_sort(List *stored, Oid preferred, Relation heap, Relation base, const SiftPreaggCovReq *req);
#define sift_preagg_stored_implied_preds ((Bitmapset *(*)(const SiftPreaggStored *stored, Relation base, const SiftColSchema *schema, const SiftColPred *pred, int npred)) sift_vtbl_f2_agg_host[58])
extern void sift_preagg_stored_close(SiftPreaggStored *stored);
static inline bool
sift_preagg_dv_current(const SiftDerivedRecord *record, const SiftPartDesc *desc)
{
	return !(record->link.flags & SIFT_DERIVED_UNSETTLED_DV) &&
		record->link.src_dv_gen == (desc->dv_blk == InvalidBlockNumber ? 0 : desc->dv_gen) &&
		record->link.src_ndead == desc->ndead;
}
extern const SiftDerivedRecord *sift_preagg_stored_part(SiftPreaggStored *stored, const SiftPartDesc *desc);
extern SiftPreaggPart *sift_preagg_record_open(const SiftPreaggStored *stored, Relation rel, const SiftPart *part, const SiftDerivedRecord *record, const SiftF2GranOffer *o);
extern const SiftDerivedRecord *sift_preagg_elem_granule(SiftPreaggStored *stored, const SiftF2GranOffer *o);
static inline SiftPreaggRecordUnit
sift_preagg_record_unit(const SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftPartDesc *desc)
{
	if (stored == NULL || record == NULL || desc == NULL)
		return SIFT_PREAGG_UNIT_NONE;
	if (stored->granularity == SIFT_PREAGG_GRANULE || stored->has_lookup)
		return SIFT_PREAGG_UNIT_PER_GRANULE;
	if (stored->granularity != SIFT_PREAGG_PART)
		return SIFT_PREAGG_UNIT_NONE;
	if (sift_derived_is_slice(record))
		return SIFT_PREAGG_UNIT_PER_GRANULE;
	if (((record->link.flags & SIFT_DERIVED_PART_PARTIALS) || !(record->link.flags & SIFT_DERIVED_BATCH_DV)) &&
		record->granule == 0 && sift_derived_granule_span(record) == desc->ngranules)
		return desc->ngranules == 1 ? SIFT_PREAGG_UNIT_SINGLE_GRAN : SIFT_PREAGG_UNIT_WHOLE_PART;
	if (stored->ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS)
		return (record->part.ngranules == 1 && desc->ngranules == 1) ?
			SIFT_PREAGG_UNIT_SINGLE_GRAN : SIFT_PREAGG_UNIT_PER_GRANULE;
	if (record->part.ngranules == 1 && desc->ngranules == 1)
		return SIFT_PREAGG_UNIT_SINGLE_GRAN;
	if (record->part.ngranules == 1)
		return SIFT_PREAGG_UNIT_WHOLE_PART;
	if (record->part.ngranules == desc->ngranules)
		return SIFT_PREAGG_UNIT_PER_GRANULE;
	return SIFT_PREAGG_UNIT_NONE;
}
static inline bool
sift_preagg_offer_reads_partials(const SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o)
{
	if (o->gd == NULL || stored->has_lookup || !(record->link.flags & SIFT_DERIVED_PART_PARTIALS))
		return false;
	if (sift_derived_is_slice(record))
		return true;
	return sift_preagg_record_unit(stored, record, o->desc) == SIFT_PREAGG_UNIT_WHOLE_PART &&
		(stored->ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS ||
		 !sift_preagg_dv_current(record, o->desc) || (record->link.flags & SIFT_DERIVED_BATCH_CD) != 0);
}
struct SiftKeyDict;
struct SiftPreaggReads;
#define sift_preagg_elem_live_subtract ((bool (*)(SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const struct SiftKeyDict *dicts, const struct SiftPreaggReads *reads_in, uint64 rel_att_bloom, const Bitmapset *rel_inputs, SiftPreaggGran *gran)) sift_vtbl_f2_agg_host[56])
struct SiftScopeRouter;
typedef bool (*SiftPreaggPartFoldFn) (void *arg, const SiftF2GranOffer *o);
#define sift_preagg_cover_parts ((const SiftPlanSnapshot *(*)(Relation heap, Relation base, Snapshot snap, const struct SiftScopeRouter *router, List *stored, const uint64 **skip_out, int *nskip_out, SiftPreaggPartFoldFn fold_fn, void *arg)) sift_vtbl_f2_agg_host[55])
extern bool sift_preagg_gran_live_dirty(SiftPreaggStored *stored, const SiftDerivedRecord *record, const SiftF2GranOffer *o, uint64 att_bloom, const Bitmapset *inputs);
extern void sift_preagg_stored_scan(SiftPreaggStored *stored);
struct SiftPredSet;
#include "col/pg.h"
#include "col/granule/granule.h"
#include "postgres.h"
#include "postgres/ffi.h"
#include "access/transam.h"
#include "catalog/pg_am_d.h"
#include "catalog/pg_index.h"
#include "executor/executor.h"
#include "utils/hsearch.h"
#include "lib/ilist.h"
#include "core/cachebudget.h"
typedef struct SiftDerivedListBuild SiftDerivedListBuild;
typedef struct SiftDerivedListCache SiftDerivedListCache;
typedef struct SiftDerivedLookupProbe SiftDerivedLookupProbe;
typedef struct SiftDerivedListStamps
{
	Oid			journal[2];
	Oid			entity;
	SiftConnStamp stamp[2];
} SiftDerivedListStamps;
typedef struct SiftDerivedListBuildView
{
	SiftLookupStatus status;
	Snapshot	snapshot;
	SiftDerivedListStamps stamps;
	const SiftDerivedLookupProbe *probe;
	Size		probe_bytes;
	SiftDerivedListHdr header;
	char	   *where;
	MemoryContext cx;
	SiftDerivedListCache *cache;
	bool		owns_snapshot;
	bool		cache_failed;
} SiftDerivedListBuildView;
extern void sift_derived_list_view_end(SiftDerivedListBuildView *view);
extern SiftDerivedListBuild *sift_derived_list_begin(Relation index, int ncols, const struct SiftPreaggDecl *decl, SiftDerivedListBuildView *view, const uint8 *int_card, const SiftRows *rows);
extern bool sift_derived_list_matches_view(const SiftDerivedListPart *part, const SiftDerivedListBuildView *view);
extern bool sift_derived_list_add(SiftDerivedListBuild *b, uint32 g, const SiftColIn *cols, int nrows, const SiftDictEnc *const *dicts, uint64 bytes, const bool *selected);
extern void *sift_derived_list_finish(SiftDerivedListBuild *b, uint32 ng, const SiftDictEnc *const *images, uint64 *len);
#ifdef SIFT_TESTING
extern int sift_test_derived_entity_batches;
extern PGDLLIMPORT bool sift_test_lookup_reverse_dims;
#endif
typedef struct SiftLookupRawHdr
{
	uint32		magic;
	uint16		version;
	uint16		flags;
	uint32		ngranules;
	uint16		ncubes;
	uint16		n_raw;
	uint32		dict_off[2];
	uint32		dict_len[2];
	uint32		preagg_off;
	uint32		preagg_len;
} SiftLookupRawHdr;
StaticAssertDecl(sizeof(SiftLookupRawHdr) == 40, "SiftLookupRawHdr must be 40 bytes");
typedef struct SiftLookupRawCubePart SiftLookupRawCubePart;
struct SiftDerivedListCache;
struct SiftLookupDirtyView;
#define DERIVED_LOOKUP_MAX_KEYS 8
#define DERIVED_DICT_BYTES (UINT64CONST(32) << 20)
typedef struct SiftDerivedStr SiftDerivedStr;
struct SiftDerivedListCache
{
	SiftMemTracker *validation;
	MemoryContext cx;
	MemoryContextCallback rs_cb;
	void	   *rs_cache;
	MemoryContext str_cx;
	MemoryContext lookup_cx;
	MemoryContext scan_cx;
	MemoryContext scratch_cx;
	SiftListLookupResolved r;
	SiftDerivedListHdr h;
	MemoryContext dirty_cx;
	int			ncols;
	Snapshot	snap;
	Oid			owner;
	Bitmapset  *fact_pk;
	MemoryContext entity_wide_cx;
	Relation	entity_idx;
	Oid			entity_pk_type;
	RegProcedure entity_pk_eq;
	int16		entity_pk_typlen;
	bool		entity_pk_byval;
	char		entity_pk_align;
	SiftIxScan	entity_scan;
	bool		entity_scan_init;
	HTAB	   *entity_full;
	int64		last_fk;
	const SiftDerivedStr *last_attr;
	bool		last_fk_valid;
	Relation	btree;
	unsigned	btree_mask;
	int			nprobe;
	int8		probe_dyn[DERIVED_LOOKUP_MAX_KEYS];
	ScanKeyData probe_sk[DERIVED_LOOKUP_MAX_KEYS];
	IndexScanDesc lookup_scan;
	EState	   *estate;
	ExprState  *qual;
	TupleTableSlot *slot;
	bool		qual_direct;
	bool		published;
	uint32		next_part_id;
};
extern SiftDerivedListCache *sift_derived_cache_open(const SiftListLookupSource *source, int ncols, const SiftDerivedListBuildView *view, Snapshot snap, MemoryContext parent_cx, SiftMemTracker *validation);
#define sift_derived_cache_close ((void (*)(SiftDerivedListCache *c, LOCKMODE lock)) sift_vtbl_f2_scope_host_pg[5])
#include "core/host.h"
#include "core/f2/meta.h"
#include "col/f2/portable.h"
#include "col/granule/filter.h"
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
#define SIFT_TRANSFORM_CORR_PAYLOAD_ALIGN 8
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
typedef struct SiftTransformRootView SiftTransformRootView;
struct SiftDerivedLedger;
struct SiftLineageLog;
struct SiftU64Set;
struct SiftColMetaPageData;
#define sift_transform_find_lineage_ref ((bool (*)(Relation rel, const struct SiftColMetaPageData *meta, SiftManifestScopeRef *out)) sift_vtbl_f2_storage_host_pg[415])
extern bool sift_transform_read_root(Relation rel, SiftTransformRootView *out);
extern void sift_transform_root_free(SiftTransformRootView *v);
#define sift_transform_move_event ((bool (*)(Relation rel, uint32 slot, uint64 gen, BlockNumber header, BlockNumber cut, const SiftExtent *to, int nto)) sift_vtbl_f2_storage_host_pg[416])
struct SiftPartCodecs;
struct SiftTransformColDigest;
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
#define sift_hyb_class_close ((void (*)(SiftHybClassItem *items, uint32 n, uint8 kb)) sift_vtbl_f2_storage_host_pg[232])
#include "access/htup.h"
#include "utils/rel.h"
#include "col/ffi.h"
#include "core/sift.h"
#define SIFT_KJ_SLOTS		16
#define SIFT_KJ_SPEC_ENC_TAG			UINT64CONST(1)
typedef struct SiftJournalDirty SiftJournalDirty;
typedef struct SiftKeyJrnlHeader
{
	uint32		magic;
	uint16		version;
	uint16		nslots;
	uint32		crc32c;
	uint32		flags;
	TransactionId trim;			/* the records of the transactions from this id on are complete */
	uint32		witness[2];		/* the identities of the triggers (core/track_hear.h) the journal was made under */
	TransactionId baseline_xid;
	uint64		lineage;
	BlockNumber slot_blk[SIFT_KJ_SLOTS];
} SiftKeyJrnlHeader;
typedef struct SiftKeyJrnlRec
{
	int64		key;
	TransactionId xid;
	uint32		kind;
} SiftKeyJrnlRec;
typedef struct SiftKeyJrnlEdit
{
	TransactionId xid;
	uint16		flags;
	uint8		operation;
	uint8		domain;
	uint64		spec;
	int64		before_key;
	int64		after_key;
} SiftKeyJrnlEdit;
typedef struct SiftKeyJrnlPage
{
	uint32		magic;
	uint16		version;
	uint16		nrec;
	uint32		crc32c;
	TransactionId trim;			/* the records of the transactions before it were dropped from this page */
	uint64		lineage;
	SiftKeyJrnlRec rec[FLEXIBLE_ARRAY_MEMBER];
} SiftKeyJrnlPage;
typedef struct SiftKeyJrnlSummary
{
	TransactionId min_xid;
	TransactionId max_xid;
	uint64		attrs;
} SiftKeyJrnlSummary;
StaticAssertDecl(sizeof(SiftKeyJrnlSummary) == sizeof(SiftKeyJrnlRec), "one journal record reserves the slot summary");
StaticAssertDecl(sizeof(SiftKeyJrnlEdit) == 32, "a KJRN v2 LookupEdit record is 32 bytes");
extern bool sift_f2_journal_unaffected(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint64 attrs);
StaticAssertDecl(offsetof(SiftKeyJrnlPage, crc32c) == 8, "the checksum of a page sits where sift_page_seal puts it");
StaticAssertDecl(offsetof(SiftKeyJrnlHeader, crc32c) == 8, "the checksum of a page sits where sift_page_seal puts it");
StaticAssertDecl(sizeof(SiftKeyJrnlRec) == 16, "a journal record is 16 bytes");
extern const SiftColJournalOps sift_f2_journal_ops;
extern bool sift_f2_journal_on(Relation index);
extern bool sift_f2_journal_ready(Relation heap, Relation index);
extern void sift_f2_journal_enable(Relation heap, Relation index, AttrNumber referenced_key);
extern Oid sift_f2_journal_key(Relation heap, Relation index, AttrNumber *key);
extern void sift_f2_journal_added(Relation index, Relation heap, const Datum *values, const bool *isnull, ItemPointer heap_tid);
extern SiftConnWhy sift_f2_journal_take(Relation heap, Relation index, Snapshot snap, bool latest, SiftConnStamp *stamp);
extern SiftConnWhy sift_f2_journal_dirty(Relation heap, Relation index, const SiftConnStamp *stamp, Snapshot snap, uint64 attrs, uint32 spec_sig, uint64 spec64, SiftJournalDirty *out);
extern void sift_f2_journal_check(Relation index);
#define SIFT_TAIL_MOVE_BLOCKS	((UINT64_C(64) << 20) / BLCKSZ)
typedef struct TailItem TailItem;
typedef struct SiftRehomeStats
{
	uint64		requests, windows, holders, peak_holders, pages, peak_pages, peak_bytes, peak_writes;
	uint64		changes, advances, before, after, moved, cut, used, reusable;
	uint64		key_advances, offset_advances, checkpoints, checkpoint_pages;
	uint64		hits, reads, dirtied, written, wal, temp_read, temp_written;
	const char *reason;
} SiftRehomeStats;
extern SiftRehomeStats sift_rehome_stats;
typedef struct TailResume TailResume;
typedef struct TailList TailList;
typedef struct Tail
{
	TailResume *resume;
	TailList   *lists;
	int			nlists;
	bool		complete;
	MemoryContext cx;
	MemoryContext scan;
	BlockNumber high_water;
	BlockNumber slab_lo;		/* the first block of the metadata slabs that end the file, high_water when none does */
	bool		slab_pins;		/* slabs end the file and their pages in use do not fit in the free pages of the slabs below */
	SiftTailSpan *span;
	TailItem   *item;
	SiftTailPart *part;			/* of each holder: what a move of the pieces of its stream needs */
	int			n;
	int			cap;
} Tail;
extern BlockNumber sift_tail_slab_run_start(Relation rel, BlockNumber high_water);
extern Tail sift_tail_collect(Relation rel, const SiftColMetaPageData *meta, BlockNumber slab_lo, uint8 *key, TailResume *resume);
#ifdef SIFT_TESTING
#include "access/genam.h"
#include "access/relation.h"
#include "access/transam.h"
#include "access/xact.h"
#include "fmgr.h"
#include "funcapi.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"
#include "utils/numeric.h"
#include "utils/snapmgr.h"
#include "utils/tuplestore.h"
#include "col/f2/meta.h"
#include "col/f2/f2.h"
#include "col/f2/f2.h"
#include "col/f2/f2.h"
#include "col/pg.h"
#include "col/f2/f2.h"
#include "col/f2/part/ffi.h"
#include "col/f2/preagg/ffi.h"
#include "core/runtime.h"
#include "core/ffi.h"
#include "core/f2/meta.h"
#include "core/ffi.h"
#define F2_NCOLS 4
extern Relation f2t_open_index(FunctionCallInfo fcinfo, int lockmode);
extern Relation f2t_open_col_index(FunctionCallInfo fcinfo, int lockmode);
extern Datum f2t_record_result(FunctionCallInfo fcinfo, Datum *values, bool *nulls);
extern ReturnSetInfo *f2t_srf_begin(FunctionCallInfo fcinfo);
extern void f2t_srf_put(ReturnSetInfo *rsi, Datum *values, bool *nulls);
extern const uint8 *f2t_arg_bound(FunctionCallInfo fcinfo, int n, uint8 *buf);
extern uint64 *f2t_arg_gens(FunctionCallInfo fcinfo, int argno, int *ng);
static inline void
f2t_require_nonnull(FunctionCallInfo fcinfo, int argno, const char *what)
{
	if (PG_ARGISNULL(argno))
		ereport(ERROR, (errcode(ERRCODE_NULL_VALUE_NOT_ALLOWED), errmsg("sift: %s must not be null", what)));
}
static inline uint64 *
f2t_compact_gens(Relation rel, FunctionCallInfo fcinfo, int *ng)
{
	if (sift_col_is_index(rel) && sift_col_format_major(rel) != SIFT_FORMAT2_MAJOR)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("sift_col index \"%s\" is not in format major 2", RelationGetRelationName(rel)),
						errhint("Run REINDEX INDEX to rebuild it in format major 2.")));
	f2t_require_nonnull(fcinfo, 1, "part_id");
	return f2t_arg_gens(fcinfo, 3, ng);
}
#endif							/* SIFT_TESTING */
#endif /* SIFT_COL_F2_JOURNAL_H */
