#ifndef SIFT_COL_F2_PREAGG_FFI_H
#define SIFT_COL_F2_PREAGG_FFI_H

#include "col/f2/preagg/v2.h"
#include "core/sift_rs_ffi.h"
#include "col/kll.h"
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

/* A zero count means unknown: cells built without SiftPreaggPlan.extrema_counts keep none. Saturation keeps a lower bound. */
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

/* -0.0 and +0.0 compare equal but are different results: the later rows' one is the extreme (sift_f8_takes), which counts only the rows with its bits */
static inline bool
sift_preagg_f8_same(double a, double b)
{
	return memcmp(&a, &b, sizeof(a)) == 0;
}

/* min and max of later values not NaN into a: a max under SIFT_PM_HAS_NAN, where max_f holds the NaN of the mean, is NaN */
static inline void
sift_preagg_extend_f8(SiftPreaggMeasure *a, double min, double max, uint32 nmin, uint32 nmax)
{
	const bool first = !(a->flags & SIFT_PM_HAS_NONNAN),
				nan = (a->flags & SIFT_PM_HAS_NAN) != 0,
				same_min = sift_preagg_f8_same(min, a->u.f.min_f),
				same_max = sift_preagg_f8_same(max, a->u.f.max_f),
				new_min = first || (!same_min && sift_f8_takes(min, a->u.f.min_f, true)),
				new_max = first || (!same_max && sift_f8_takes(max, a->u.f.max_f, false));

	sift_preagg_merge_extreme_count(a, SIFT_PM_COUNT_SHIFT_MIN, nmin, new_min, same_min);
	if (!nan)
		sift_preagg_merge_extreme_count(a, SIFT_PM_COUNT_SHIFT_MAX, nmax, new_max, same_max);
	if (new_min)
		a->u.f.min_f = min;
	if (new_max && !nan)
		a->u.f.max_f = max;
	a->flags |= SIFT_PM_HAS_NONNAN;
}

/* v of a float4 or float8 measure into a: a NaN after another by the server's addition of sum (sum_lo) and of avg (max_f), and as the last NaN (sum_hi) */
static inline void
sift_preagg_add_f8(SiftPreaggMeasure *a, double v, bool sum, bool float4)
{
	const bool	neg_zero = v == 0 && signbit(v) && (a->count_nonnull == 0 || (a->flags & SIFT_PM_SUM_NEG_ZERO));

	if (isnan(v) && (a->flags & SIFT_PM_HAS_NAN))
	{
		a->u.f.sum_lo = sift_nan_fold(sift_nan_op(false, float4), sift_pm_nan_sum(a), v);
		a->u.f.max_f = sift_nan_fold(sift_nan_op(true, float4), sift_pm_nan_avg(a), v);
	}
	else if (isnan(v))
		a->u.f.sum_lo = a->u.f.max_f = v;
	a->flags = neg_zero ? a->flags | SIFT_PM_SUM_NEG_ZERO : a->flags & ~SIFT_PM_SUM_NEG_ZERO;
	a->count_nonnull++;
	a->flags |= SIFT_PM_IS_FLOAT;
	if (!isfinite(v) || (v == 0 && signbit(v)))
		a->special++;
	if (isnan(v))
	{
		a->u.f.sum_hi = v;
		a->flags |= SIFT_PM_HAS_NAN;
		return;
	}
	if (isinf(v))
		a->flags |= v > 0 ? SIFT_PM_HAS_PINF : SIFT_PM_HAS_NINF;
	else if (sum)
		sift_preagg_add_finite(a, v);
	sift_preagg_extend_f8(a, v, v, 1, 1);
}

/* The sum of the later rows src folded into dst: a NaN is the sum and the mean (sift_nan_fold of the two) and src's last NaN the last, a sum past the range of a double its running mean */
static inline void
sift_preagg_merge_sum_f8(SiftPreaggMeasure *dst, const SiftPreaggMeasure *src, bool float4)
{
	if (src->flags & SIFT_PM_HAS_NAN)
	{
		const bool	nan = (dst->flags & SIFT_PM_HAS_NAN) != 0;

		dst->u.f.sum_lo = nan ? sift_nan_fold(sift_nan_op(false, float4), sift_pm_nan_sum(dst), sift_pm_nan_sum(src)) : sift_pm_nan_sum(src);
		dst->u.f.max_f = nan ? sift_nan_fold(sift_nan_op(true, float4), sift_pm_nan_avg(dst), sift_pm_nan_avg(src)) : sift_pm_nan_avg(src);
		dst->u.f.sum_hi = sift_pm_nan(src);
		dst->flags |= SIFT_PM_HAS_NAN;
	}
	else if (dst->flags & SIFT_PM_HAS_NAN)
		return;
	else if (src->flags & SIFT_PM_SUM_OVERFLOW)
	{
		if (!(dst->flags & SIFT_PM_SUM_OVERFLOW))
		{
			dst->u.f.sum_hi = src->u.f.sum_hi;
			dst->u.f.sum_lo = src->u.f.sum_lo;
		}
		else if (signbit(dst->u.f.sum_hi) != signbit(src->u.f.sum_hi))
			dst->u.f.sum_lo = NAN;
	}
	else if (!(dst->flags & SIFT_PM_SUM_OVERFLOW))
	{
		sift_preagg_add_finite(dst, src->u.f.sum_hi);
		sift_preagg_add_finite(dst, src->u.f.sum_lo);
	}
}

static inline bool
sift_preagg_measure_merge(SiftPreaggMeasure *dst, const SiftPreaggMeasure *src, bool float4)
{
	if (dst->count_nonnull == 0)
	{
		*dst = *src;
		return true;
	}
	if (src->count_nonnull == 0)
		return true;
	if ((dst->flags & (SIFT_PM_IS_NUM64 | SIFT_PM_IS_FLOAT)) != (src->flags & (SIFT_PM_IS_NUM64 | SIFT_PM_IS_FLOAT)) ||
		((dst->flags & SIFT_PM_IS_NUM64) && dst->scale != src->scale) ||
		PG_UINT64_MAX - dst->count_nonnull < src->count_nonnull)
		return false;
	if (dst->flags & SIFT_PM_IS_FLOAT)
	{
		if (PG_UINT32_MAX - dst->special < src->special)
			return false;
		dst->special += src->special;
		sift_preagg_merge_sum_f8(dst, src, float4);
		if (src->flags & SIFT_PM_HAS_NONNAN)
			sift_preagg_extend_f8(dst, src->u.f.min_f, src->u.f.max_f,
								 sift_preagg_extreme_count(src, SIFT_PM_COUNT_SHIFT_MIN), sift_preagg_extreme_count(src, SIFT_PM_COUNT_SHIFT_MAX));
	}
	else
	{
		const uint64 lo = (uint64) dst->u.i.sum_lo + (uint64) src->u.i.sum_lo;
		const int64 hi = (int64) ((uint64) dst->u.i.sum_hi + (uint64) src->u.i.sum_hi + (lo < (uint64) dst->u.i.sum_lo));

		if ((dst->u.i.sum_hi < 0) == (src->u.i.sum_hi < 0) && (hi < 0) != (dst->u.i.sum_hi < 0))
			return false;
		dst->u.i.sum_hi = hi;
		dst->u.i.sum_lo = (int64) lo;
		sift_preagg_merge_extreme_count(dst, SIFT_PM_COUNT_SHIFT_MIN, sift_preagg_extreme_count(src, SIFT_PM_COUNT_SHIFT_MIN),
									   src->u.i.min_i < dst->u.i.min_i, src->u.i.min_i == dst->u.i.min_i);
		sift_preagg_merge_extreme_count(dst, SIFT_PM_COUNT_SHIFT_MAX, sift_preagg_extreme_count(src, SIFT_PM_COUNT_SHIFT_MAX),
									   src->u.i.max_i > dst->u.i.max_i, src->u.i.max_i == dst->u.i.max_i);
		dst->u.i.min_i = Min(dst->u.i.min_i, src->u.i.min_i);
		dst->u.i.max_i = Max(dst->u.i.max_i, src->u.i.max_i);
	}
	dst->count_nonnull += src->count_nonnull;
	dst->flags = ((dst->flags | (src->flags & ~SIFT_PM_EXTREMA_MASK)) & ~SIFT_PM_SUM_NEG_ZERO) | (dst->flags & src->flags & SIFT_PM_SUM_NEG_ZERO);
	return true;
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

/* A missing remap means the source and output use the same dictionary codes. */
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

static inline bool
sift_preagg_cell_counts_get(const SiftPreaggCellCounts *cc, int cube, uint32 g,
							SiftPreaggGranCount *out)
{
	if (cc == NULL || cube < 0 || (uint32) cube >= cc->hdr.ncubes || g >= cc->hdr.ngranules)
		return false;
	*out = cc->entries[(uint64) cube * cc->hdr.ngranules + g];
	return true;
}

/* exact cells of the granule whose directory entries are span[0..1] */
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

/* A packed integer set read in order, value by value, without unpacking it */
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
/* The values of the set: the codes (U32_LIST, DICT_BM) or the integers (I64_LIST), ascending; at most cap of them, else cap + 1 */
/* The same decoder on a compute thread: UINT32_MAX for a malformed list. */
extern uint32 sift_preagg_dist_values(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *out, uint32 cap);
extern SiftPreaggDistRef sift_preagg_distinct_write(SiftPartBuf *dist, SiftPreaggDistinct *set, const SiftDictEnc *dict);
/*
 * The integer set less the values taken, written to out as *kept: taken is ascending, a value once for each row that leaves it. A
 * stream merge, in scratch constant past out. False when a value taken is not in the set or is taken more often than it holds. A
 * multiplicity of SIFT_PDIST_MULT_SAT (sets written before multiplicities were exact) means three or more: up to two can be taken
 * and leave the value in; *saturated is then set, as the multiplicity left is not known.
 */
extern bool sift_preagg_distinct_retract(SiftPartBuf *out, const SiftPreaggDistRef *ref, const uint8 *bytes, const int64 *taken,
										 uint32 ntaken, SiftPreaggDistRef *kept, bool *saturated);

/* plan.c: the distinct values of a sample of the n values of an integer column, at most cap + 1; the codes of a string column in the dictionary of the part are kept */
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

/* Indexed names and canonical paths come from the base relation's schema. */
extern const char *sift_preagg_paths_validate(const SiftColSchema *base, const SiftPreaggPathSpec *spec, SiftPreaggPaths *out);
extern const char *sift_preagg_sketch_path(const SiftColSchema *base, int group, const char *name, bool kll, uint16 k,
										  SiftPreaggSketchSpec *out);

#define SIFT_PREAGG_DEAD_PCT	15

struct SiftPartDict;
struct SiftColDeltaGranMap;

/* What a query reads of the measures and distinct sets of a cube, a bit for each */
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

/*
 * The groups of a cube of a granule after a column delta gave the rows of an ascending list new values of the integer measure m: each row leaves the sum and the count of the values that are
 * not NULL of its group with the value the granule stores (read at the rows, with the dimensions that find the group) and enters them with values[i], or none when isnull[i]. The caller
 * reads neither the minimum nor the maximum of m. False, with the cells untouched, when m is not an integer measure or the group of a row is not in the cube.
 */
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

#endif	/* SIFT_COL_F2_PREAGG_FFI_H */
