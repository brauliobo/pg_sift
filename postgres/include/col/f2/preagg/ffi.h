#ifndef SIFT_COL_F2_PREAGG_FFI_H
#define SIFT_COL_F2_PREAGG_FFI_H
extern void (*const sift_vtbl_f2_scope_host_pg[])(void);
extern void (*const sift_vtbl_f2_scope_host_pg_testing[])(void);
extern void (*const sift_vtbl_f2_scope_preagg[])(void);
extern void (*const sift_vtbl_f2_storage_host_pg[])(void);
#include "col/f2/preagg/v2.h"
#include "core/span.h"
#include "col/col.h"
#include "col/f2/meta.h"
#include "core/sift.h"
#include "core/span.h"
#include "col/f2/ffi.h"
#include "core/host.h"
#include "core/f2/ffi.h"
#include "col/f2/f2.h"
#include "col/f2/part/ffi.h"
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
#define sift_preagg_merge_dictionary ((bool (*)(const SiftPartDict *const *source, int n, SiftDictEnc **out)) sift_vtbl_f2_scope_host_pg[110])
extern SiftStatus sift_preagg_dist_read_try(void *ctx, const SiftPreaggDistRef *dref, const uint8 **out_ptr, bool *out_need_free, SiftErrBuf *err);
extern void sift_preagg_pfree_cb(void *ptr);
#define sift_preagg_merge_parts ((void *(*)(const SiftPreaggMergePart *parts, int nparts, SiftPreaggGranularity granularity, const SiftPreaggMergeDicts *dicts, uint64 *len)) sift_vtbl_f2_scope_host_pg[111])
struct SiftDerivedLedger;
struct SiftDerivedRecord;
struct SiftCompactLineageGran;
struct SiftTransformCorrection;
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
#define sift_preagg_dist_iter_init ((bool (*)(SiftPreaggDistIter *it, const SiftPreaggDistRef *ref, const uint8 *bytes)) sift_vtbl_f2_scope_host_pg[84])
#define sift_preagg_dist_iter_next ((bool (*)(SiftPreaggDistIter *it, int64 *value, uint32 *mult)) sift_vtbl_f2_scope_host_pg[85])
#define sift_preagg_distinct_add ((void (*)(SiftPreaggDistinct *set, int64 value, const SiftDictEnc *dict, uint32 count)) sift_vtbl_f2_scope_host_pg[89])
#define sift_preagg_distinct_unpack ((uint32 (*)(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *values, uint32 *mult, uint32 cap)) sift_vtbl_f2_scope_host_pg[91])
#define sift_preagg_dist_values ((uint32 (*)(const SiftPreaggDistRef *ref, const uint8 *bytes, int64 *out, uint32 cap)) sift_vtbl_f2_scope_host_pg[88])
#define sift_preagg_distinct_write ((SiftPreaggDistRef (*)(SiftPartBuf *dist, SiftPreaggDistinct *set, const SiftDictEnc *dict)) sift_vtbl_f2_scope_host_pg[92])
#define sift_preagg_distinct_retract ((bool (*)(SiftPartBuf *out, const SiftPreaggDistRef *ref, const uint8 *bytes, const int64 *taken, uint32 ntaken, SiftPreaggDistRef *kept, bool *saturated)) sift_vtbl_f2_scope_host_pg[90])
#define sift_pag_sample_distinct ((uint32 (*)(const SiftColIn *col, int n, uint32 cap)) sift_vtbl_f2_scope_host_pg[71])
struct SiftHll;
typedef union SiftPreaggSketch
{
	void	   *state;
	struct SiftHll *hll;
	SiftKll    *kll;
} SiftPreaggSketch;
#define sift_preagg_sketch_merge ((bool (*)(SiftPreaggSketch *sk, const SiftPreaggSketchSpec *spec, const uint8 *blob, uint32 len, MemoryContext cx)) sift_vtbl_f2_scope_host_pg[118])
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
#define sift_preagg_paths_validate ((const char *(*)(const SiftColSchema *base, const SiftPreaggPathSpec *spec, SiftPreaggPaths *out)) sift_vtbl_f2_scope_host_pg[116])
#define sift_preagg_sketch_path ((const char *(*)(const SiftColSchema *base, int group, const char *name, bool kll, uint16 k, SiftPreaggSketchSpec *out)) sift_vtbl_f2_scope_host_pg[119])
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
#define sift_preagg_v2_subtract ((bool (*)(const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran, const SiftGranuleView *v, const uint16 *rows, uint16 nrows, const SiftPreaggReads *reads)) sift_vtbl_f2_scope_host_pg[128])
#define sift_preagg_v2_repatch ((bool (*)(const SiftPreaggCubeDesc *cd, SiftPreaggGran *gran, const SiftGranuleView *v, int m, const uint16 *rows, const int64 *values, const bool *isnull, uint16 nrows)) sift_vtbl_f2_scope_host_pg[127])
struct SiftPreaggBuild;
#ifdef SIFT_TESTING
#include "fmgr.h"
#include "core/scan_types.h"
#include "utils/relcache.h"
extern Datum sift_test_return_i64_row(FunctionCallInfo fcinfo, const int64 *vals, int n);
#define sift_test_for_each_part ((void (*)(Relation rel, SiftDerivedPartFn fn, void *arg)) sift_vtbl_f2_scope_host_pg_testing[5])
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
#define sift_preagg_family_meta_decode ((bool (*)(const void *raw, uint64 len, SiftPreaggFamilyMeta *out)) sift_vtbl_f2_scope_host_pg[93])
#define sift_preagg_family_meta_read ((bool (*)(Relation rel, const SiftPart *part, SiftPreaggFamilyMeta *out)) sift_vtbl_f2_scope_host_pg[94])
#define sift_preagg_family_meta_accum ((void (*)(SiftPreaggFamilyMeta *dst, const SiftPreaggFamilyMeta *src)) sift_vtbl_f2_scope_preagg[16])
#define sift_preagg_family_meta_scale ((void (*)(SiftPreaggFamilyMeta *fm, double factor)) sift_vtbl_f2_scope_preagg[17])
struct SiftPreaggIndexSpec;
#include "table/f2/ffi.h"
#include "access/amapi.h"
#include "access/reloptions.h"
#include "access/transam.h"
#include "nodes/execnodes.h"
#include "core/maint/ffi.h"
#include "core/f2/ffi.h"
#include "core/scan_types.h"
#include "core/maint/ffi.h"
#include "core/ffi.h"
#ifdef SIFT_TESTING
extern uint64 sift_derived_request_keys;
extern uint64 sift_merge_width, sift_link_reused, sift_link_streamed, sift_retired_peak;
extern uint64 sift_test_dirty_plan_builds, sift_test_full_ledger_walks, sift_test_epoch_pages_read;
#endif
typedef enum SiftDerivedRefresh
{
	SIFT_DERIVED_ASYNC = 1,
	SIFT_DERIVED_VACUUM,
	SIFT_DERIVED_MANUAL
} SiftDerivedRefresh;
typedef struct SiftDerivedOptions
{
	SiftMaintOptions maintenance;
	int         delay;
	int         threshold;
	double      scale;
	int         base;
	int         populate;
	int         refresh;
} SiftDerivedOptions;
typedef struct SiftDerivedBase
{
	Relation    rel;
	SiftF2Store *store;
	int16      *leaf;
	Bitmapset  *required;
} SiftDerivedBase;
typedef struct SiftDerivedRecord
{
	SiftDerivedLinkEntry link;
	SiftPartDesc part;
	uint32      granule;
	uint32      payload_slice;	/* SIFT_DERIVED_PAYLOAD_SLICE: low 16 = slot_off, high 16 = span */
	SiftConnStamp lookup_stamp[2];
} SiftDerivedRecord;
static inline bool
sift_derived_is_slice(const SiftDerivedRecord *record)
{
	return (record->link.flags & SIFT_DERIVED_PAYLOAD_SLICE) != 0;
}
static inline uint32
sift_derived_slice_offset(const SiftDerivedRecord *record)
{
	return sift_derived_is_slice(record) ? (record->payload_slice & UINT32_C(0xFFFF)) : 0;
}
static inline uint32
sift_derived_granule_span(const SiftDerivedRecord *record)
{
	if (record->link.flags & SIFT_DERIVED_GRANULE_PAYLOAD)
		return 1;
	if (sift_derived_is_slice(record))
		return record->payload_slice >> 16;
	return record->part.ngranules;
}
typedef struct SiftDerivedPayloadRange
{
	uint64		source_gen;
	uint64		payload_id;
	uint32		logical_start;
	uint32		physical_start;
	uint32		len;
} SiftDerivedPayloadRange;
static inline SiftDerivedPayloadRange
sift_derived_payload_range(const SiftDerivedRecord *record)
{
	return (SiftDerivedPayloadRange) {
		.source_gen = record->link.src_gen,
		.payload_id = record->link.derived_gen,
		.logical_start = record->granule,
		.physical_start = sift_derived_slice_offset(record),
		.len = sift_derived_granule_span(record)
	};
}
typedef struct SiftDerivedEpoch
{
	uint64		src_gen;
	uint64		dv_gen;
	uint64		ndead;
	uint32		part_id;
	uint32		settled;
} SiftDerivedEpoch;
typedef struct SiftDerivedWatermark
{
	uint64		version;
	BlockNumber head;
	uint32		count;
} SiftDerivedWatermark;
typedef struct SiftDerivedResumeCursor
{
	uint64		src_gen;
	uint32		granule;
	uint32		flags;
} SiftDerivedResumeCursor;
StaticAssertDecl(sizeof(SiftDerivedEpoch) == 32, "SiftDerivedEpoch must be 32 bytes");
StaticAssertDecl(offsetof(SiftDerivedEpoch, src_gen) == 0, "SiftDerivedEpoch.src_gen at offset 0");
StaticAssertDecl(offsetof(SiftDerivedEpoch, dv_gen) == 8, "SiftDerivedEpoch.dv_gen at offset 8");
StaticAssertDecl(offsetof(SiftDerivedEpoch, ndead) == 16, "SiftDerivedEpoch.ndead at offset 16");
StaticAssertDecl(sizeof(SiftDerivedWatermark) == 16, "SiftDerivedWatermark must be 16 bytes");
StaticAssertDecl(offsetof(SiftDerivedWatermark, head) == 8, "SiftDerivedWatermark.head at offset 8");
StaticAssertDecl(sizeof(SiftDerivedResumeCursor) == 16, "SiftDerivedResumeCursor must be 16 bytes");
StaticAssertDecl(offsetof(SiftDerivedResumeCursor, granule) == 8, "SiftDerivedResumeCursor.granule at offset 8");
StaticAssertDecl(offsetof(SiftDerivedRecord, link) == 0, "SiftDerivedRecord.link at offset 0");
StaticAssertDecl(offsetof(SiftDerivedRecord, part) == 32, "SiftDerivedRecord.part at offset 32");
StaticAssertDecl(offsetof(SiftDerivedRecord, granule) == 344, "SiftDerivedRecord.granule at offset 344");
typedef struct SiftDerivedLedger
{
	SiftDerivedLinkHeader header;
	SiftDerivedRecord *records;
	struct SiftDerivedOutput *output;
	struct SiftSpool *input;
	int			legacy;
	bool directory;
	bool keyed;
	bool v3;
	bool v4;
	bool has_dv;
	bool has_batch_cd;
	bool lookup_certified;
	bool has_diag;
	bool gens_valid;
	bool links_base_rows;
	bool scope_absorbed;		/* the summary of the scope leaves out deleted rows and may count column delta cells (SIFT_F24_SCOPE_ABSORBED) */
	bool epochs_rev;			/* epoch chain uses EPOCH_REV_MAGIC (tail-to-head order) */
	uint16 diag_flags;
	uint16 epoch_levels;		/* V4 CoW B-tree EpochTree height (0 if inline or empty) */
	uint32 diag_dirty_granules;
	uint32 epoch_pages;			/* V4 EpochTree total pages (leaves + internal branches) */
	uint64 epoch_digest;		/* V4 rolling 64-bit hash over validated epochs for O(1) unchanged check */
	uint64 total_slack_bytes;
	BlockNumber root_blk;
	SiftConnStamp certified_lookup[2];
	SiftDerivedWatermark validated;
	SiftDerivedResumeCursor resume;
	uint64      corr_ack_seq;
	uint32      next_slice_id;
	SiftDerivedEpoch *epochs;
	int			epoch_nleaves;
	int		   *epoch_leaf_end;
	struct SiftJournalVerdict *verdict;
	int			nleaves;
	int		   *leaf_end;
	BlockNumber *blocks;
	int         n;
	int         gens;
	int         nblocks;
	int         hint_pos;
	uint64      hint_gen;
	bool        hint_valid;
} SiftDerivedLedger;
typedef struct SiftDerivedBuild
{
	SiftDerivedLedger ledger;
	const SiftDerivedLedger *previous;
	const SiftPlanSnapshot *plan;
	struct SiftDerivedListBuildView *lookup_view;
	void	   *am_state;
	int         capacity;
	uint64      budget;
	struct SiftMemTracker *mem;	/* the share of a participant of a parallel build: measured as each record is appended */
	uint64      publication_cost;
	bool        publication_admitted;
	bool        cow_clean;
	uint64      base_rows_rescanned;
	uint64      copied_rows;
	uint64      carried_rows;
	uint64      reused_batches;
	uint64      rebuilt_batches;
	uint64      written_bytes;
	uint64      source_written_bytes;
	struct SiftU64Set *seen_payloads;
	const struct SiftU64Set *unchanged;	/* the generations of the sources whose epoch did not change since the last complete refresh */
	SiftDerivedTrigger trigger;
	uint64      granules_read;
	uint64      scan_cap;
	uint64      scanned_bytes;
	uint64      progress_rows;
	const uint64 *plan_dirty_bits;
	SiftDerivedEpoch *settled;
	uint32      nsettled;
	uint32      resume_granule;
	uint32      yield_granule;
	bool        yielded;
	bool        no_yield;
	bool        report_progress;
	bool        partial_step;
	bool        global_member_invalidated;
	bool        checked_missing_prev;
	bool        has_missing_prev;
	int         repacked_global_delta;
	SiftUncommittedGuard guard;
} SiftDerivedBuild;
typedef struct SiftDerivedSourcePart
{
	SiftPartDesc part;
	uint32      part_id;
	bool        patched;
	bool        reuse;
	bool        unchanged;	/* its epoch is the one the last complete refresh validated */
} SiftDerivedSourcePart;
typedef struct SiftDerivedOps
{
	SiftAmKind	kind;
	amoptions_function options;
	bool        ordered;
	bool        include;
	bool        parallel;
	const char *(*base_error)(Relation heap, Relation index, const SiftDerivedBase *base);
	bool		(*allow_parallel)(const void *spec);
	bool        (*covers)(Relation index, const SiftDerivedBase *base);
	bool        (*validate)(Relation index, const SiftDerivedBase *base, bool creating);
	void        (*prepare_build)(Relation heap, Relation index, const IndexInfo *info);
	void        (*prepare_concurrent_scan)(Relation heap, Relation index);
	void	   *(*prepare)(Relation heap, Relation index, const SiftDerivedBase *base, bool creating);
	void		(*build_part)(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec,
							  const SiftDerivedSourcePart *source, SiftDerivedBuild *build);
	bool		(*reuse_part)(Relation index, const SiftDerivedSourcePart *source, const SiftDerivedRecord *old);
	bool		(*check_source)(Relation index, const SiftDerivedBase *base, const SiftDerivedRecord *old, struct SiftJournalVerdict *verdict);
	bool		(*merge_part)(Relation heap, Relation index, const SiftDerivedBase *base, const void *spec, const SiftDerivedSourcePart *part,
							  const SiftDerivedLedger *previous, SiftDerivedBuild *build);
	void		(*finish)(Relation index, const void *spec, const SiftDerivedLedger *previous, SiftDerivedBuild *build);
	bool        (*refresh_needed)(Relation base, Relation index, const SiftDerivedLedger *previous, bool for_refresh);
	SiftMaintStep (*build)(Relation heap, Relation index, const SiftDerivedBase *base, const SiftDerivedLedger *previous,
						 const SiftPlanSnapshot *plan, SiftDerivedBuild *build, const IndexInfo *info, uint64 cap);
	void		(*hash_options)(Relation index, StringInfo spec);
	uint64		(*col_delta_bloom)(const void *spec);
	bool		(*relocate_tail)(Relation index, const SiftDerivedLedger *previous, struct SiftUncommittedGuard *guard, uint64 skip_gen_from);
} SiftDerivedOps;
#define SIFT_DERIVED_RELOPTS(type, member) \
	SIFT_MAINT_RELOPTS, \
	{"refresh_delay", RELOPT_TYPE_INT, offsetof(type, member.delay)}, \
	{"refresh_threshold", RELOPT_TYPE_INT, offsetof(type, member.threshold)}, \
	{"refresh_scale_factor", RELOPT_TYPE_REAL, offsetof(type, member.scale)}, \
	{"base", RELOPT_TYPE_STRING, offsetof(type, member.base)}, \
	{"populate", RELOPT_TYPE_ENUM, offsetof(type, member.populate)}, \
	{"refresh", RELOPT_TYPE_ENUM, offsetof(type, member.refresh)}
extern const SiftDerivedOps sift_proj_derived_ops;
extern const SiftDerivedOps sift_scope_derived_ops;
extern bytea *sift_derived_parse_options(Datum opts, bool validate, relopt_kind kind, int size, const relopt_parse_elt *tab, int n);
extern relopt_kind sift_derived_register_options(void);
extern uint32 sift_derived_part_id(Relation index);
typedef struct SiftDerivedPredicate
{
	EState     *estate;
	ExprContext *context;
	ExprState  *qual;
	TupleTableSlot *slot;
	Bitmapset  *attrs;
} SiftDerivedPredicate;
extern Datum sift_derived_scalar_datum(const SiftF2Store *store, Form_pg_attribute att, int leaf, SiftCell cell, MemoryContext cx);
extern SiftDerivedPredicate sift_derived_predicate_begin(Relation heap, List *quals);
extern bool sift_derived_predicate_pass(const SiftDerivedPredicate *p, const SiftDerivedBase *base, const SiftRowBuf *rows, int r, bool *unknown);
extern void sift_derived_predicate_end(SiftDerivedPredicate *p);
extern SiftAmKind sift_derived_kind(Oid am);
extern IndexAmRoutine *sift_derived_routine(const SiftDerivedOps *ops);
extern SiftDerivedBase sift_derived_base_of(Relation heap, Relation index, Relation rel, SiftF2Store *store);
extern void sift_derived_note_unusable(Relation index, const SiftDerivedBase *base, const SiftDerivedLinkHeader *header, const char *arm);
extern SiftDerivedBase sift_derived_bind(Relation heap, Relation index);
extern SiftDerivedBase sift_derived_bound(Relation heap, Relation index, Relation rel);
extern void sift_derived_base_close(SiftDerivedBase *base, Relation heap);
extern SiftDerivedLinkHeader sift_derived_identity(const SiftDerivedBase *base, Relation index);
#define sift_derived_same_base ((bool (*)(const SiftDerivedLinkHeader *a, const SiftDerivedLinkHeader *b)) sift_vtbl_f2_scope_host_pg[20])
#define sift_derived_ledger_read ((void (*)(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only)) sift_vtbl_f2_scope_host_pg[12])
#define sift_derived_ledger_write ((void (*)(Relation index, const SiftDerivedLedger *ledger, const SiftDerivedLedger *previous, SiftUncommittedGuard *parts)) sift_vtbl_f2_scope_host_pg[13])
#define sift_derived_move_idle_tail ((bool (*)(Relation index, const SiftDerivedLedger *previous, SiftUncommittedGuard *guard, uint64 skip_gen_from)) sift_vtbl_f2_scope_host_pg[14])
extern bool sift_derived_next_record(const SiftDerivedLedger *ledger, uint64 gen, int *pos, SiftDerivedRecord *record);
#define sift_derived_record ((const SiftDerivedRecord * (*)(const SiftDerivedLedger *ledger, uint64 src_gen)) sift_vtbl_f2_scope_host_pg[19])
#define sift_derived_get ((SiftDerivedRecord * (*)(const SiftDerivedLedger *ledger, int i, SiftDerivedRecord *r)) sift_vtbl_f2_scope_host_pg[11])
extern int sift_derived_lower(const SiftDerivedLedger *ledger, uint64 gen);
typedef struct SiftDerivedRangeIter
{
	const SiftDerivedLedger *ledger;
	uint64		source_gen;
	int			pos;
	SiftDerivedRecord record;
	SiftDerivedPayloadRange range;
} SiftDerivedRangeIter;
static inline void
sift_derived_range_iter_init(SiftDerivedRangeIter *it, const SiftDerivedLedger *ledger, uint64 source_gen)
{
	it->ledger = ledger;
	it->source_gen = source_gen;
	it->pos = ledger != NULL ? sift_derived_lower(ledger, source_gen) : 0;
}
static inline bool
sift_derived_range_iter_next(SiftDerivedRangeIter *it)
{
	if (it->ledger == NULL || !sift_derived_next_record(it->ledger, it->source_gen, &it->pos, &it->record))
		return false;
	it->range = sift_derived_payload_range(&it->record);
	return true;
}
#define SIFT_DERIVED_MAX_PAYLOAD_LEVELS 64
typedef struct SiftDerivedRepackSet
{
	uint64		pids[SIFT_DERIVED_MAX_PAYLOAD_LEVELS];
	int			n;
	bool		all;
} SiftDerivedRepackSet;
#ifdef SIFT_TESTING
extern PGDLLIMPORT bool sift_test_derived_change_audit;
#endif
extern bool sift_derived_quarantine_guard(Relation index, SiftSubxactFn fn, void *arg, MemoryContext run_cx, const char *what);
#include "core/f2/meta.h"
#include "col/f2/del/pend.h"
#include "col/granule/filter.h"
#define SIFT_PROJ_MAX_COLS		32
#define SIFT_PROJ_PART_ID		1
typedef struct SiftProjLink
{
	uint64		src_gen;
	uint64		proj_gen;
	uint64		src_dv_gen;
	uint32		src_ndead;
	uint32		flags;
} SiftProjLink;
typedef struct SiftProjColumn
{
	const char *name;
	SiftCellKind kind;
	uint8		scale;
	bool		numeric;
	bool		boolean;
	bool		usable;
} SiftProjColumn;
typedef struct SiftProjColumns
{
	int			n;
	const SiftProjColumn *col;
} SiftProjColumns;
typedef struct SiftProjSpec SiftProjSpec;
typedef enum SiftProjServe
{
	SPS_BASE = 0,
	SPS_EXACT,
	SPS_OVERLAY
} SiftProjServe;
typedef enum SiftProjWhy
{
	SPW_SERVED = 0,
	SPW_NO_LINK,
	SPW_NOT_SETTLED,
	SPW_DV_CHANGED,
	SPW_COL_DELTA,
	SPW_WHERE_EXC
} SiftProjWhy;
typedef enum SiftProjHostVis
{
	SPV_UNSETTLED = 0,
	SPV_CLEAN,
	SPV_SETTLED_DV,
	SPV_LIVE_DV,
	SPV_SORT_INS_SETTLED
} SiftProjHostVis;
typedef struct SiftProjServeIn
{
	const SiftPartDesc *base;
	const SiftProjLink *link;
	SiftProjHostVis vis;
	bool		part_has_pend;
	uint64		col_delta_bloom;
	uint64		proj_att_bloom;
	uint64		proj_key_bloom;	/* sort keys only: a patch of one of them sends the part to the base */
} SiftProjServeIn;
typedef struct SiftProjPartServe
{
	uint8		serve;
	uint8		why;
	uint64		proj_gen;
} SiftProjPartServe;
#define sift_proj_serve_part ((SiftProjPartServe (*)(const SiftProjServeIn *in)) sift_vtbl_f2_storage_host_pg[303])
struct SiftF2Store;
extern SiftProjColumns sift_proj_columns_of_store(Relation rel, const struct SiftF2Store *store);
typedef struct SiftProjPartSpec SiftProjPartSpec;
extern void sift_proj_part_spec(const struct SiftF2Store *store, const SiftProjSpec *s, const SiftProjColumns *cols, SiftProjPartSpec *out);
typedef struct SiftProjCursor SiftProjCursor;
typedef struct SiftProjRead SiftProjRead;
#define sift_proj_read_open ((SiftProjRead *(*)(Relation rel, const SiftPartDesc *d, uint32 part_id)) sift_vtbl_f2_storage_host_pg[302])
#define sift_proj_cursor_on ((SiftProjCursor *(*)(SiftProjRead *read, const SiftPartSpec *spec, bool dead_only)) sift_vtbl_f2_storage_host_pg[299])
#define sift_proj_cursor_next ((bool (*)(SiftProjCursor *c, const SiftRowBuf **rows, int *r)) sift_vtbl_f2_storage_host_pg[298])
#define sift_proj_cursor_close ((void (*)(SiftProjCursor *c)) sift_vtbl_f2_storage_host_pg[297])
struct SiftKeySpec;
struct SiftKeyPlan;
#define sift_proj_cursor_seek ((bool (*)(SiftProjCursor *c, const struct SiftKeySpec *ks, const struct SiftKeyPlan *plan)) sift_vtbl_f2_storage_host_pg[301])
#define sift_proj_cursor_progressive ((void (*)(SiftProjCursor *c)) sift_vtbl_f2_storage_host_pg[300])
typedef struct SiftProjVisIn
{
	bool		inserts_settled;	/* every inserter committed and older than the snapshot (sift_vis_part_inserts_settled) */
	bool		has_dv;
	bool		dv_settled;			/* every deleter of the vector committed and older than the snapshot */
	bool		heap_host;			/* a sift_col: the heap decides the rows the part cannot */
	bool		sort_kind;
	bool		has_envelope;		/* the part has an address range (tid_max != 0) */
	bool		dirty_vm;		/* heap_host and AGG: the address range includes a heap block that is not all-visible */
} SiftProjVisIn;
#define sift_proj_vis_class ((SiftProjHostVis (*)(const SiftProjVisIn *in)) sift_vtbl_f2_storage_host_pg[304])
#define sift_derived_cell_value ((SiftColValue (*)(const SiftCell *cell, int kind)) sift_vtbl_f2_scope_host_pg[6])
typedef struct SiftDerivedOutput
{
	struct SiftSpool *records;
	struct SiftBlockSort *sort;
	struct SiftSpool *pending;
	int			written;
	uint64 last_gen;
	bool lookup_refs;
	bool has_slices;
	bool has_contrib_nodes;
} SiftDerivedOutput;
typedef struct SiftDerivedCursor SiftDerivedCursor;
#define sift_derived_cursor_open ((SiftDerivedCursor * (*)(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger)) sift_vtbl_f2_scope_host_pg[9])
#define sift_derived_cursor_find ((const SiftDerivedRecord * (*)(SiftDerivedCursor *cursor, const SiftDerivedLedger *ledger, uint64 gen, uint32 granule, bool baseline)) sift_vtbl_f2_scope_host_pg[8])
#define sift_derived_dir_read ((void (*)(Relation index, const SiftColMetaPageData *meta, SiftDerivedLedger *ledger, bool header_only, SiftDerivedRecord *first)) sift_vtbl_f2_scope_host_pg[10])
struct SiftU64Set;
#define sift_derived_proj_spec ((bool (*)(Relation index, const SiftDerivedBase *base, const SiftProjColumns *cols, SiftProjSpec *spec, bool creating)) sift_vtbl_f2_storage_host_pg[52])
#define KEYED_LINK_MODE			0x80
#define HAS_DV_LINK_MODE		0x40
#define RESUME_LINK_MODE		0x20
#define HAS_LOOKUP_CERT_MODE	0x10
StaticAssertDecl((HAS_LOOKUP_CERT_MODE & (KEYED_LINK_MODE | HAS_DV_LINK_MODE | RESUME_LINK_MODE)) == 0,
				 "lookup certification requires a distinct directory flag");
#define LOOKUP_CERT_BYTES		(2 * sizeof(SiftConnStamp))
typedef struct GranuleDirPage
{
	uint32		magic;
	uint16		level;
	uint16		n;
	uint32		crc32c;
	uint32		ordinal;
	SiftDerivedLinkHeader root;
	char		entries[FLEXIBLE_ARRAY_MEMBER];
} GranuleDirPage;
typedef struct DerivedBranchEntry
{
	uint64		max_src_gen;
	uint64		max_subkey;
	BlockNumber child_blk;
	uint32		subtree_records;
} DerivedBranchEntry;
typedef struct DerivedRootV3
{
	SiftDerivedWatermark	validated;
	SiftDerivedResumeCursor resume;
	SiftConnStamp			certified_lookup[2];
	uint32					flags;
	uint32					next_slice_id;
	uint64					corr_ack_seq;
	uint64					total_slack_bytes;
	uint32					diag_version;
	uint32					diag_dirty_granules;
} DerivedRootV3;
typedef struct DerivedRootV4
{
	DerivedRootV3			v3;
	uint64					epoch_digest;
	uint16					epoch_levels;
	uint16					v4_flags;
	uint32					epoch_pages;
} DerivedRootV4;
typedef struct DerivedV4LeafHeader
{
	uint16					ncompact;
	uint16					nfull;
	uint16					nstamps;
	uint16					flags;
} DerivedV4LeafHeader;
typedef struct SiftDerivedSliceRecord
{
	uint64					src_gen;
	uint64					derived_gen;
	uint64					src_dv_gen;
	uint32					src_ndead;
	uint32					flags;
	uint32					granule;
	uint32					payload_slice;
	uint32					nrows_lo;
	uint16					part_slot;
	uint16					slice_flags;
} SiftDerivedSliceRecord;
typedef struct DerivedCompactPart
{
	BlockNumber				header_blk;
	uint32					nbytes;
	uint16					ngranules;
	uint16					section_flags;
	uint16					flags;
	uint8					level;
	uint8					ext_flags;
} DerivedCompactPart;
StaticAssertDecl(sizeof(SiftDerivedRecord) == 384, "granule directory record must be 384 bytes");
StaticAssertDecl(sizeof(DerivedBranchEntry) == 24, "DerivedBranchEntry must be 24 bytes");
StaticAssertDecl(sizeof(DerivedRootV3) == 96, "DerivedRootV3 must be 96 bytes");
StaticAssertDecl(sizeof(DerivedRootV4) == 112, "DerivedRootV4 must be 112 bytes");
StaticAssertDecl(sizeof(DerivedV4LeafHeader) == 8, "DerivedV4LeafHeader must be 8 bytes");
StaticAssertDecl(sizeof(SiftDerivedSliceRecord) == 48, "SiftDerivedSliceRecord must be 48 bytes");
StaticAssertDecl(sizeof(DerivedCompactPart) == 16, "DerivedCompactPart must be 16 bytes");
StaticAssertDecl(offsetof(GranuleDirPage, crc32c) == SIFT_PAGE_CRC_OFF, "granule directory CRC offset");
#define DIR_HEADER			offsetof(GranuleDirPage, entries)
#define LEAF_CAP			((SIFT_PAGE_PAYLOAD - DIR_HEADER) / sizeof(SiftDerivedRecord))
#define V4_LEAF_PAYLOAD		(SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedV4LeafHeader))
#define V4_LEAF_CAP			(V4_LEAF_PAYLOAD / sizeof(SiftDerivedSliceRecord))
#define CERT_ROOT_LEAF_CAP	((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(SiftDerivedWatermark) - LOOKUP_CERT_BYTES) / sizeof(SiftDerivedRecord))
#define V3_ROOT_LEAF_CAP	((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedRootV3)) / sizeof(SiftDerivedRecord))
#define V3_BRANCH_CAP		((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedRootV3)) / sizeof(DerivedBranchEntry))
#define V4_BRANCH_CAP		((SIFT_PAGE_PAYLOAD - DIR_HEADER - sizeof(DerivedRootV4)) / sizeof(DerivedBranchEntry))
StaticAssertDecl(V4_LEAF_CAP >= 168, "V4 leaf capacity must be at least 168 48-byte slice records");
StaticAssertDecl(V4_BRANCH_CAP <= V3_BRANCH_CAP, "V4 branch fanout fits V3 cursor branch array");
StaticAssertDecl(DIR_HEADER + LEAF_CAP * sizeof(SiftDerivedRecord) + sizeof(SiftDerivedWatermark) <= SIFT_PAGE_PAYLOAD,
				 "the validation watermark fits the directory root");
StaticAssertDecl(sizeof(SiftDerivedResumeCursor) == sizeof(SiftDerivedWatermark),
				 "the resume cursor fits the validation watermark slot");
StaticAssertDecl(DIR_HEADER + CERT_ROOT_LEAF_CAP * sizeof(SiftDerivedRecord) + sizeof(SiftDerivedWatermark) + LOOKUP_CERT_BYTES <= SIFT_PAGE_PAYLOAD,
				 "the validation watermark and lookup certification fit a certified directory root");
StaticAssertDecl(DIR_HEADER + sizeof(DerivedRootV3) + V3_ROOT_LEAF_CAP * sizeof(SiftDerivedRecord) <= SIFT_PAGE_PAYLOAD,
				 "DerivedRootV3 fits a single-page root leaf");
StaticAssertDecl(DIR_HEADER + sizeof(DerivedRootV3) + V3_BRANCH_CAP * sizeof(DerivedBranchEntry) <= SIFT_PAGE_PAYLOAD,
				 "DerivedRootV3 fits a V3 branch root");
typedef SiftStatus (*SiftPageReadTryFn) (void *ctx, BlockNumber blk, uint8 *out, SiftErrBuf *err);
typedef SiftStatus (*SiftMetaAllocTryFn) (void *ctx, BlockNumber *out, SiftErrBuf *err);
typedef SiftStatus (*SiftPagesWriteTryFn) (void *ctx, const BlockNumber *blks, const uint8 *imgs, int n, SiftErrBuf *err);
typedef struct SiftDerivedIoHostC
{
	void	   *ctx;
	SiftPageReadTryFn read_page;
	SiftMetaAllocTryFn alloc_meta;
	SiftPagesWriteTryFn write_pages;
} SiftDerivedIoHostC;
typedef struct SiftDerivedPgIoCtx
{
	Relation	index;
	SiftUncommittedGuard *guard;
} SiftDerivedPgIoCtx;
extern SiftDerivedIoHostC sift_derived_io_host_make(SiftDerivedPgIoCtx *ctx, Relation index, SiftUncommittedGuard *guard);
#endif /* SIFT_COL_F2_PREAGG_FFI_H */
