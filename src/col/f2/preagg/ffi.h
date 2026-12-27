#ifndef SIFT_COL_F2_PREAGG_FFI_H
#define SIFT_COL_F2_PREAGG_FFI_H
#include "col/f2/preagg/v2.h"
#include "core/sift_rs_ffi.h"
#include "col/col.h"
#include "col/f2/part/format.h"
#include "core/sift.h"
#include "core/span.h"
#include "col/f2/lookup/deps.h"
#include "core/host.h"
#include "core/f2/col_delta/col_delta.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/sink/ext.h"
typedef enum SiftPreaggMeasureFn
{
	SPM_COUNT_STAR = 0,
	SPM_COUNT,
	SPM_SUM,
	SPM_AVG,
	SPM_MIN,
	SPM_MAX,
	SPM_COUNT_DISTINCT
} SiftPreaggMeasureFn;
#define SIFT_PM_COUNT_SHIFT_MIN 8
#define SIFT_PM_COUNT_SHIFT_MAX 20
#define SIFT_PM_COUNT_MASK UINT32_C(0xfff)
#define SIFT_PM_EXTREMA_MASK (UINT32_MAX << SIFT_PM_COUNT_SHIFT_MIN)
static inline uint32
sift_preagg_extreme_count(const SiftPreaggMeasure *a, unsigned shift)
{
	return (a->flags >> shift) & SIFT_PM_COUNT_MASK;
}
static inline void
sift_preagg_set_extreme_count(SiftPreaggMeasure *a, unsigned shift, uint32 count)
{
	a->flags = (a->flags & ~(SIFT_PM_COUNT_MASK << shift)) | (Min(count, SIFT_PM_COUNT_MASK) << shift);
}
static inline void
sift_preagg_merge_extreme_count(SiftPreaggMeasure *a, unsigned shift, uint32 count, bool better, bool equal)
{
	if (better)
		sift_preagg_set_extreme_count(a, shift, count);
	else if (equal)
		sift_preagg_set_extreme_count(a, shift, sift_preagg_extreme_count(a, shift) + count);
}
static inline void
sift_preagg_add_finite(SiftPreaggMeasure *a, double v)
{
	const double prev = a->u.f.sum_hi;
	const double sum = prev + v;
	if (a->flags & SIFT_PM_HAS_NAN)
		return;
	a->u.f.sum_lo += fabs(prev) >= fabs(v) ? (prev - sum) + v : (v - sum) + prev;
	a->u.f.sum_hi = sum;
	if (!isfinite(sum) || !isfinite(a->u.f.sum_lo))
		a->flags |= SIFT_PM_SUM_OVERFLOW;
}
static inline bool
sift_preagg_f8_same(double a, double b)
{
	return memcmp(&a, &b, sizeof(a)) == 0;
}
typedef enum SiftPreaggGranularity
{
	SIFT_PREAGG_PART,
	SIFT_PREAGG_GRANULE,
	SIFT_PREAGG_GLOBAL
} SiftPreaggGranularity;
typedef uint32 (*SiftPreaggRemapCode)(const void *arg, uint16 leaf, uint32 code);
typedef struct SiftPreaggMergePart
{
	Relation	rel;
	const SiftPreaggPart *part;
	int			cube;
	uint32		first_gran;
	uint32		ngrans;
	SiftPreaggRemapCode remap;
	const void *remap_arg;
} SiftPreaggMergePart;
typedef struct SiftPreaggMergeDicts
{
	const SiftDictEnc *const *base;
	const SiftDictEnc *const *derived;
	int			ncols;
	int			nderived;
} SiftPreaggMergeDicts;
extern bool sift_preagg_merge_dictionary(const SiftPartDict *const *source, int n, SiftDictEnc **out);
extern SiftStatus sift_preagg_dist_read_try(void *ctx, const SiftPreaggDistRef *dref,
											const uint8 **out_ptr, bool *out_need_free, SiftErrBuf *err);
extern void sift_preagg_pfree_cb(void *ptr);
extern void *sift_preagg_merge_parts(const SiftPreaggMergePart *parts, int nparts,
									SiftPreaggGranularity granularity, const SiftPreaggMergeDicts *dicts,
									uint64 *len);
struct SiftDerivedLedger;
struct SiftDerivedRecord;
struct SiftCompactLineageGran;
struct SiftPreaggRange;
struct SiftTransformCorrection;
struct SiftPreaggCorrFilter;
struct SiftPreaggCostSynopsis;
struct SiftPreaggFamilyMeta;
extern bool sift_preagg_index_kll(Relation heap, Oid indexoid, AttrNumber att, Snapshot snap, SiftKll *sketch);
typedef struct SiftPreaggCellCountsHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncubes;
	uint32		ngranules;
	uint32		flags;
} SiftPreaggCellCountsHdr;
StaticAssertDecl(sizeof(SiftPreaggCellCountsHdr) == 16,
				 "SiftPreaggCellCountsHdr must be 16 bytes");
typedef struct SiftPreaggGranCount
{
	uint32		ncells;				/* exact total cells in (cube, granule) */
	uint16		min_block_cells;	/* minimum cells in any SoA block (saturated at UINT16_MAX) */
	uint16		prunable_dim_mask;	/* bit d: SoA block zone maps differ across blocks on dim d */
} SiftPreaggGranCount;
StaticAssertDecl(sizeof(SiftPreaggGranCount) == 8,
				 "SiftPreaggGranCount must be 8 bytes");
typedef struct SiftPreaggCellCounts
{
	SiftPreaggCellCountsHdr hdr;
	SiftPreaggGranCount entries[FLEXIBLE_ARRAY_MEMBER];
} SiftPreaggCellCounts;
extern void sift_preagg_cell_counts_build_sec(uint16 hdr_ver, SiftSecInput *secs, int *nsec);
extern SiftPreaggCellCounts *sift_preagg_cell_counts_read(Relation rel, const SiftPart *part);
typedef struct SiftPreaggDistinct
{
	uint16		n;
	uint16		cap;
	bool		packed;
	bool		over;
	uint16		bm_bytes;
	int64	   *vals;
	uint8	   *bm;
} SiftPreaggDistinct;
#define SIFT_PDIST_MULT_SAT	UINT32_MAX	/* the multiplicity a 2-bit code of 3 reads as: three or more, not known */
typedef struct SiftPreaggDistIter
{
	SiftSpan	span;			/* the values not read yet */
	const uint8 *counts;		/* 2-bit multiplicities (1, 2, >= 3), NULL when each is `one` or follows its value */
	uint32		n;
	uint32		i;
	int64		last;
	uint8		mode;
	uint8		one;
	bool		fixed;
	bool		bad;
} SiftPreaggDistIter;
extern bool sift_preagg_dist_iter_init(SiftPreaggDistIter *it, const SiftPreaggDistRef *ref, const uint8 *bytes);
extern bool sift_preagg_dist_iter_next(SiftPreaggDistIter *it, int64 *value, uint32 *mult);
extern void sift_preagg_distinct_add(SiftPreaggDistinct *set, int64 value, const SiftDictEnc *dict, uint32 count);
extern uint32 sift_preagg_distinct_unpack(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *values,
										  uint32 *mult, uint32 cap);
extern uint32 sift_preagg_dist_values(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *out, uint32 cap);
extern SiftPreaggDistRef sift_preagg_distinct_write(SiftPartBuf *dist, SiftPreaggDistinct *set, const SiftDictEnc *dict);
extern bool sift_preagg_distinct_retract(SiftPartBuf *out, const SiftPreaggDistRef *ref, const uint8 *bytes, const int64 *taken,
										 uint32 ntaken, SiftPreaggDistRef *kept, bool *saturated);
extern uint32 sift_pag_sample_distinct(const SiftColIn *col, int n, uint32 cap);
struct SiftHll;
typedef union SiftPreaggSketch
{
	void	   *state;
	struct SiftHll *hll;
	SiftKll    *kll;
} SiftPreaggSketch;
extern bool sift_preagg_sketch_merge(SiftPreaggSketch *sk, const SiftPreaggSketchSpec *spec, const uint8 *blob,
									 uint32 len, MemoryContext cx);
typedef struct SiftPreaggStream SiftPreaggStream;
extern int	sift_test_preagg_cancel_runs;
typedef struct SiftPreaggPathMeasure
{
	const char *name;
	SiftPreaggMeasureFn fn;
	bool		fact;
} SiftPreaggPathMeasure;
typedef struct SiftPreaggPathSpec
{
	const char *unnest;
	const char *const *dims;
	int			ndims;
	const SiftPreaggPathMeasure *measures;
	int			nmeasures;
	const char *bucket;
	const char *element_enum;
	double		cuts[2];
	bool		per_fact;
	const SiftListLookupDecl *list_lookup;
} SiftPreaggPathSpec;
typedef struct SiftPreaggPaths
{
	int			group;
	int			dim[SIFT_PREAGG_MAX_DIMS];
	int		   *measure;
	int			bucket;
	int			enum_leaf;
	int			fk, raw[2], bypass;
} SiftPreaggPaths;
extern const char *sift_preagg_paths_validate(const SiftColSchema *base, const SiftPreaggPathSpec *spec, SiftPreaggPaths *out);
extern const char *sift_preagg_sketch_path(const SiftColSchema *base, int group, const char *name, bool kll, uint16 k,
										  SiftPreaggSketchSpec *out);
#define SIFT_PREAGG_DEAD_PCT	15
struct SiftPartDict;
struct SiftColDeltaGranMap;
typedef struct SiftPreaggReads
{
	uint32		meas;
	uint32		minmax;
	uint32		float_sum;
	uint32		dist;
	bool		per_fact;
	bool		sketches;
	const struct SiftPartDict *const *cell_dict;	/* optional per-dim dictionary of gran->cells */
	const struct SiftColDeltaGranMap *prior_patch;	/* optional col-delta state baked into gran */
	Size       *peak_bytes;
} SiftPreaggReads;
extern bool sift_preagg_v2_subtract(const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran, const SiftGranuleView *v, const uint16 *rows, uint16 nrows, const SiftPreaggReads *reads);
extern bool sift_preagg_v2_repatch(const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran, const SiftGranuleView *v, int m, const uint16 *rows, const int64 *values, const bool *isnull, uint16 nrows);
struct SiftPreaggBuild
{
	MemoryContext cx;
	MemoryContext gcx;
	SiftPreaggPlan plan;
	uint32		ng;
	SiftPreaggBudget own;
	SiftPreaggBudget *budget;
	SiftPartBuf cells[SIFT_PREAGG_MAX_CUBES];
	uint32	   *first[SIFT_PREAGG_MAX_CUBES];
	uint32		ncells[SIFT_PREAGG_MAX_CUBES];
	uint64		cube_elems[SIFT_PREAGG_MAX_CUBES];
	uint64		member_rows;
	SiftPartBuf dist;
	uint32		flags;
	uint8		cube_flags[SIFT_PREAGG_MAX_CUBES];
	int			stage_alg;		/* SIFT_CC_ALG_NONE: the cells stay as they are built */
	uint32		sealed;			/* the cells of granules [0, sealed) are staged; cells[k] holds those from first[k][sealed] on */
	SiftPartBuf staged[SIFT_PREAGG_MAX_CUBES];	/* the cells of each sealed granule, compressed one granule at a time */
	uint64	   *staged_at[SIFT_PREAGG_MAX_CUBES];	/* granule g is staged[k] bytes [staged_at[k][g], staged_at[k][g + 1]) */
	uint32	   *const *rank;	/* at finish, the dimension leaves rank_base + i map their codes through rank[i] (sift_preagg_v2_rank_leaves) */
	uint32		rank_n[2];
	int			rank_base;
	int8		rank_dim[SIFT_PREAGG_MAX_CUBES][SIFT_PREAGG_MAX_DIMS];
#ifdef SIFT_TESTING
	bool		reverse_dims;
#endif
};
#ifdef SIFT_TESTING
#include "fmgr.h"
#include "core/scan_types.h"
#include "utils/relcache.h"
extern Datum sift_test_return_i64_row(FunctionCallInfo fcinfo, const int64 *vals, int n);
extern void sift_test_for_each_part(Relation rel, SiftDerivedPartFn fn, void *arg);
typedef struct SiftPreaggRefreshStats
{
	int64		base_granules_decoded;
	int64		summary_granules_reused;
	int64		lookup_exact_matches;
	int64		summary_only_compaction_merges;
	int64		payload_bytes_written;
	int64		dict_reverse_lookups;
	int64		pred_measure_decodes_skipped;
	int64		pred_measure_decodes_unnecessary;
	int64		prior_payload_opens;
	int64		base_rows_rescanned;
	int64		dep_postings_decoded;
	int64		logical_slices_changed;
	int64		intermediate_cube_remaps;
	int64		contrib_children_merged;
	int64		contrib_tree_fallbacks;
	int64		unchanged_payload_bytes_rewritten;
	int64		blocks_read;
	int64		blocks_pruned;
	int64		stream_bytes_decoded;
	int64		svec_dict32_batches;
	int64		raw_cube_reads;
	int64		deps_sec_validations;
	int64		rdep_payload_evals;
	int64		rdep_parts_written;
} SiftPreaggRefreshStats;
extern SiftPreaggRefreshStats sift_preagg_refresh_stats;
#define SIFT_PREAGG_STAT_ADD(field, n) (sift_preagg_refresh_stats.field += (int64) (n))
#else
#define SIFT_PREAGG_STAT_ADD(field, n) ((void) 0)
#endif							/* SIFT_TESTING */
#define SIFT_PAG_FAMILY_META_MAGIC		UINT32_C(0x4D464150)	/* "PAFM" */
#define SIFT_PAG_FAMILY_META_VERSION_1	1
#define SIFT_PAG_FAMILY_META_VERSION	2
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
#endif	/* SIFT_COL_F2_PREAGG_FFI_H */
