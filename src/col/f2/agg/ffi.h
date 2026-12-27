#ifndef SIFT_COL_F2_AGG_FFI_H
#define SIFT_COL_F2_AGG_FFI_H

#include "agg/engine.h"
#include "agg/accumulator.h"
#include "agg/ext.h"
#include "agg/group/ffi.h"
#include "agg/ffi.h"
#include "col/f2/sink/ext.h"
#include "col/f2/preagg/v2.h"
#include "col/f2/store/scan.h"
#include <float.h>
#include <math.h>
#include "col/api/predicate.h"
#include "col/f2/preagg/ffi.h"
#include "col/f2/preagg/v2_compat.h"
#include "agg/star/star.h"
#include "col/f2/f2.h"
#include "postgres.h"
#include "access/skey.h"
#include "utils/rel.h"
#include "utils/snapshot.h"
#include "access/tupdesc.h"
#include "nodes/execnodes.h"
#include "agg/cost/ffi.h"
#include "col/f2/portable.h"
#include "agg/star/ffi.h"
#include "agg/scope/ffi.h"
#include "col/f2/agg/preagg_source.h"
#include "access/genam.h"
#include "access/heapam.h"
#include "access/tableam.h"
#include "access/visibilitymap.h"
#include "executor/tuptable.h"
#include "col/f2/meta.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/part/ffi.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/del/pend.h"
#include "col/granule/granule.h"
#include "agg/topn/ffi.h"
#include "utils/jsonb.h"
#include "core/f2/meta.h"
#include "core/sift.h"
#include "col/f2/vacuum/ffi.h"
#include "core/f2/ffi.h"
#include "storage/buf.h"
#include "col/f2/preagg/storage.h"
#include "nodes/extensible.h"
#include "col/f2/scope/ffi.h"
#include "utils/relcache.h"

typedef struct AggVisMap AggVisMap;
typedef struct SiftAggPreagg SiftAggPreagg;

/* The preagg misses of one scan, by slug, for sift.col_rollup_misses() */
typedef struct SiftPreaggMisses
{
	Oid			relid;
	int			n;
	struct
	{
		const char *slug;
		bool		fixable;
		int64		units;
	}			at[8];
} SiftPreaggMisses;

/* The state for one scan of the index or table into g (first: the leaf of each attribute; vet: the heap of an index, NULL for a table); NULL when the statement is not one the cubes can answer */
extern SiftAggPreagg *sift_agg_preagg_begin(const SiftAggSpec *spec, SiftAggGroup *g, const int *first, SiftAggVet *vet, AggVisMap *vis, SiftAggScanStats *stats);
struct SiftAggStarRun;
extern void sift_agg_preagg_set_star(SiftAggPreagg *pa, const struct SiftAggStarRun *star);
/* A SiftF2GranSink: true when the granule was answered and is not to be read */
struct SiftPlanSnapshot;
struct SiftScopeRouter;
extern const struct SiftPlanSnapshot *sift_agg_preagg_cover(SiftAggPreagg *pa, Relation heap, Relation base, Snapshot snap,
														   const struct SiftScopeRouter *router,
														   const SiftColPred *preds, int npreds, const uint64 **skip, int *nskip);
extern const struct SiftPlanSnapshot *sift_agg_preagg_index_cover(SiftAggPreagg *pa, Relation heap, Relation index, Snapshot snap,
														 const struct SiftScopeRouter *router,
														 const ScanKeyData *keys, int nkeys, const uint64 **skip, int *nskip);
extern void sift_agg_preagg_attach(SiftAggPreagg *pa, Relation heap, Relation base);
extern bool sift_agg_preagg_try_part(SiftAggPreagg *pa, const SiftPartDesc *part, const struct SiftColSchema *schema, bool visible);
extern bool sift_agg_preagg_try_granule(void *arg, const SiftF2GranOffer *offer);
/* The groups the cells of the granules go into from now on: a participant of a parallel run folds into the state of the morsel it takes */
extern void sift_agg_preagg_set_group(SiftAggPreagg *pa, SiftAggGroup *g);
extern void sift_agg_preagg_end(SiftAggPreagg *pa);
extern void sift_agg_preagg_finish(SiftAggPreagg *pa, const SiftAggSpec *spec, Relation index, bool elig, uint64 scanned);
/* Whether every row of the granule is known to the snapshot without a look at the row: the heap pages of a sift_col index are all-visible, the inserters of a sift_table are settled */
extern bool sift_agg_preagg_rows_known(const SiftAggVet *vet, AggVisMap *vis, const SiftF2GranOffer *o);
/* The state of the aggregate a from the measure of a cell */
extern bool sift_agg_preagg_try_meas_acc(const SiftAggCall *a, const SiftPreaggMeasure *pm, AggAcc *out);
extern void sift_agg_preagg_meas_acc(const SiftAggCall *a, const SiftPreaggMeasure *pm, AggAcc *out);

/* preagg_elem.c: the dictionaries of the part a cube's string dimensions are codes of; the one of the distinct set of a leaf, which a string set has and no other: false when the part says otherwise */
extern void sift_agg_preagg_dict_str_vec(SiftVec *v, const SiftKeyDict *dict, int64 code_key, uint32 n);

/* preagg_elem.c: shared nullflag predicate binding, zone/period-range matching, and map-key injectivity check */
struct SiftUnEmit;
struct SiftAggElemEval;
struct SiftAggPipe;

typedef struct SiftPreaggPredBind
{
	const Bitmapset *implied;
	int			nf_dim;			/* extra SIFT_PDIM_NULLFLAG dim, -1: none */
	uint8		nf_want;		/* 0: IS NULL, 1: IS NOT NULL, 2: unset, 3: contradictory */
	int		   *pred_nf_dim;	/* [npred] */
	uint8	   *pred_nf_want;	/* [npred] */
	uint8	   *pred_class;		/* [npred]: SiftPreaggPredClass */
	const SiftZone **pred_zones;	/* [npred] */
	bool	   *pred_zones_done;	/* [npred] */
	const SiftZone *range_zones;
	bool		range_zones_done;
	const SiftVariantExcSummary *exc;
	int			nexc;
} SiftPreaggPredBind;

extern bool sift_agg_preagg_map_injective(const SiftAggSpec *spec, struct SiftUnEmit *em, struct SiftAggElemEval *eev,
										  const struct SiftAggPipe *pipe, const SiftGranuleDict *dict, MemoryContext pcx,
										  uint64 *keep);

typedef struct SiftPreaggCubeStats
{
	uint64		bytes;			/* persisted on-disk cell bytes for this cube */
	double		est_cells;		/* estimated cell count for this cube */
	uint32		cell_size;		/* unpacked in-memory cell width */
	uint8		ndims;			/* cube dimensionality */
} SiftPreaggCubeStats;

static inline SiftPreaggCubeStats
sift_preagg_part_cube_stats(const SiftPreaggPart *pp, int k)
{
	const SiftPreaggCubeDesc *cd = &pp->cube[k];
	const uint64 start = cd->cells_off;
	const uint64 end = (k + 1 < pp->hdr.ncubes)
		? (uint64) pp->cube[k + 1].gran_dir_off
		: (pp->hdr.dist_off > 0 ? pp->hdr.dist_off : pp->sec_len);
	const uint64 bytes = end > start ? end - start : 0;
	const uint32 mem_cell = (uint32) sift_pag_cell_size(cd);
	double		est_cells;

	if (sift_pag_layout_is_byte_dir(pp->wire_layout))
	{
		const double wire_est = Max((double) mem_cell * 0.5, 16.0);

		est_cells = bytes > 0 ? Max((double) bytes / wire_est, 1.0) : 0.0;
	}
	else
	{
		const uint32 wsize = sift_pag_layout_wire_cell_size(cd, pp->wire_layout);

		est_cells = wsize > 0 ? (double) bytes / (double) wsize : 0.0;
	}
	return (SiftPreaggCubeStats) {
		.bytes = bytes,
		.est_cells = est_cells,
		.cell_size = mem_cell,
		.ndims = cd->ndims
	};
}

static inline SiftPreaggReads
sift_agg_preagg_reads_for_aggs(const SiftPreaggCubeDesc *cd, const SiftAggCall *aggs, int naggs,
							   const int *meas_idx, int nn_meas, bool has_bin, bool has_dist, bool per_fact)
{
	SiftPreaggReads reads = {.dist = has_dist ? ~UINT32_C(0) : 0,.per_fact = per_fact};

	for (int j = 0; j < naggs; j++)
	{
		const int	meas = meas_idx[j];
		const SiftAggCall *a = &aggs[j];

		if (meas >= 0 && meas < SIFT_PREAGG_MAX_MEAS)
		{
			const uint32 bit = UINT32_C(1) << meas;

			reads.meas |= bit;
			if (a->kind == SAGG_MIN || a->kind == SAGG_MAX || a->kind == SAGG_BOOL_OR || a->kind == SAGG_BOOL_AND)
				reads.minmax |= bit;
			if ((a->kind == SAGG_SUM || a->kind == SAGG_AVG) && sift_agg_class(a->arg.typid) == SAGG_C_F64)
				reads.float_sum |= bit;
		}
	}
	if (nn_meas >= 0 && nn_meas < SIFT_PREAGG_MAX_MEAS)
		reads.meas |= UINT32_C(1) << nn_meas;
	if (has_bin && cd->bin_meas > 0)
		reads.meas |= UINT32_C(1) << (cd->bin_meas - 1);
	return reads;
}

#define SIFT_PREAGG_VQUAL_MAX_SPANS 32

typedef struct SiftPreaggFilterDim
{
	const struct SiftStarDim *dim;
	int			raw_leaf;
} SiftPreaggFilterDim;

typedef struct SiftPreaggDictPred
{
	Node	   *expr;
	AttrNumber	attno;
	Oid			vartype;
	int32		typmod;
	Oid			collid;
	int			col;
} SiftPreaggDictPred;

typedef struct SiftPreaggDictMask
{
	const SiftGranuleDict *dict;
	uint32		n;
	bool		null_pass;
	uint64	   *bits;
} SiftPreaggDictMask;

typedef struct SiftPreaggVqual
{
	bool		always_true;
	bool		key_absent;
	Oid			vartype;
	int			attno;
	int			leaf;
	List	   *absent_zones;
	SiftColPred excl[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int			nexcl;
	SiftPreaggDictPred dpred[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int			ndpred;
	int			nspans;
	int64		lo[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int64		hi[SIFT_PREAGG_VQUAL_MAX_SPANS];
} SiftPreaggVqual;

struct SiftPredSet;

typedef struct SiftPreaggElemBind
{
	int		   *pred_dim;
	int			excl_dim[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int			dpred_dim[SIFT_PREAGG_VQUAL_MAX_SPANS];
	SiftPreaggDictMask *dpred_masks;
	struct SiftPredSet *excl_psets;
	SiftPreaggVqual *vq;
	bool		vq_implied;
	const SiftZone *vq_zones;
	bool		vq_zones_done;
	int			vq_month_dim;
	int			range_month_dim;
	bool		range_day_only;
	int			month_key_dim;
	int64		cal_stride;
	Oid			cal_typid;
	bool		cal_date_source;
	const SiftZone *month_zones;
	bool		month_zones_done;
	const SiftPreaggFilterDim *fdims;
	int			nfdims;
	int			fdim_cube[SIFT_STAR_MAX_DIMS];
} SiftPreaggElemBind;

struct SiftPredSet;
struct SiftStarDim;

typedef struct SiftPreaggMonthPlan
{
	bool		partial;
	bool		any_boundary;
	int			month_dim;
	int			date_leaf;
	int			nmonths;
	int32	   *months;
} SiftPreaggMonthPlan;

/* preagg_elem.c: month-bucket period range matching and DateADT timezone/month helpers */
extern bool sift_agg_preagg_range_month_aligned(const struct SiftStarDim *dim);

extern bool sift_agg_preagg_map_vqual_bind(SiftPreaggElemBind *eb, const SiftAggSpec *spec, const SiftF2GranOffer *o,
										  const struct SiftStarDim *rdim, int range_leaf, int npred,
										  const List *vqual_exact, MemoryContext pcx);
extern ZoneVerdict sift_agg_preagg_vqual_absence(const SiftPreaggVqual *vq, const SiftF2GranOffer *o);

struct SiftAggGroup;
struct SiftAggScanStats;
struct SiftAggSpec;
struct SiftScopeRouter;
struct SiftAggStarRun;
struct SiftTwoCellsPlan;
struct SiftTwoExtPlan;
struct TwoGranSet;

struct SiftTwoSharedArm;

extern bool sift_agg_unnest_two_level(const struct SiftAggSpec *outer_spec, struct SiftAggGroup *outer_group,
									  const struct SiftTwoCellsPlan *plan, const struct SiftAggSpec *inner_spec,
									  struct SiftAggGroup *inner_group, Relation heap, Relation index,
									  ScanKey keys, int nkeys, Snapshot snap,
									  const struct SiftScopeRouter *router, struct SiftAggScanStats *stats,
									  struct SiftAggStarRun *star, bool *used_fallback);
extern bool sift_agg_unnest_two_level_multi(struct SiftTwoSharedArm *arms, int narms,
											Relation heap, Relation index, ScanKey keys, int nkeys,
											Snapshot snap, const struct SiftScopeRouter *router);
extern bool two_preagg_lookup_distinct_ok(const struct SiftAggStarRun *star, const struct SiftTwoExtPlan *ext);
extern struct TwoGranSet *two_preagg_gran_set_new(MemoryContext cx);

struct SiftAggGroup;
struct SiftAggSpec;
struct SiftAggStarRun;
struct SiftTwoExtPlan;
struct TwoHash;

extern bool sift_agg_two_scope_eligible(const struct SiftAggSpec *inner_spec);
extern bool sift_agg_two_scope_level(const struct SiftAggSpec *outer_spec, struct SiftAggGroup *outer_group,
									 const struct SiftTwoExtPlan *ext, const struct SiftAggSpec *inner_spec,
									 PlanState *inner_ps, Relation heap, Relation index, ScanKey keys, int nkeys,
									 Snapshot snap, struct SiftAggStarRun *star, struct TwoHash *spine_hash,
									 TupleDesc arm_desc, bool *delta_mode_out);

typedef struct F2CardMStatsSrc
{
	SiftColStats cs;
	bool		has_cs;
	SiftMStats	ms;
	bool		has_ms;
	double		weight;			/* stratum_rows / Max(part_rows, 1) */
	uint64		part_rows;
	const int16 *phys;			/* NULL when part columns == relation leaves */
} F2CardMStatsSrc;

/* Fold per-column NDV sketch, MCVs, equi-depth histogram, bytes, and nulls into cs. */
extern void sift_f2_card_fill_col_stats(SiftColCardStats *cs, const F2CardMStatsSrc *srcs, int nparts,
										int leaf, uint64 read_rows, uint64 represented_rows, uint64 total_rows);

extern SiftAggScan *sift_agg_scan_begin(const SiftAggSpec *spec, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals, Snapshot snap,
									  SiftAggScanStats *stats, struct SiftAggStarRun *star, struct SiftAggRows *rows, SiftAggBatchFn emit, void *emit_arg);
extern void sift_agg_scan_run_ext(const SiftAggSpec *spec, SiftAggGroup *g, Relation heap, Relation index, ScanKey keys, int nkeys, Snapshot snap, const uint64 *skip, int nskip,
								 const struct SiftScopeRouter *router, SiftAggScanStats *stats, struct SiftAggStarRun *star, SiftAggChunkFn next_chunk, void *chunk_arg);
extern void sift_agg_scan_plan_stream(SiftAggScan *s, const struct SiftScopeRouter *router, Size bytes, void (*emit) (void *, const struct SiftParPlan *), void *arg);
extern void sift_agg_scan_morsel_stream(SiftAggScan *s, bool (*lookup) (void *, uint64), void *arg);
extern void sift_agg_scan_morsel(SiftAggScan *s, struct SiftAggGroup *into, const SiftParPartHdr *ref, uint32 first, uint32 n);
extern void sift_agg_scan_unmatched(SiftAggScan *s);
extern void sift_agg_scan_end(SiftAggScan *s);
/* The zones of index attribute attno in the units of plan (col/f2/agg/unit_zones.c); false for a scan of a sift_table */
extern void sift_agg_scan_rows(const SiftAggSpec *spec, SiftAggRows *rows, SiftAggGroup *totals, struct SiftAggStarRun *star, Relation heap, Relation index, ScanKey keys, int nkeys, const struct SiftStoreQuals *quals, Snapshot snap,
							   const struct SiftScopeRouter *router, SiftAggScanStats *stats, SiftAggChunkFn next_chunk, void *chunk_arg, SiftRowsKeep *keep);

extern bool sift_two_payload_equal(const SiftStarDim *dim, uint32 left, uint32 right, uint32 pay_mask);

/* Registers the format at load, so that the operators of Sift Aggregate that read through it (the joins among them) are offered */
extern void sift_f2_agg_format_init(void);

/* The batches of the input over the relation (SiftStoreOps.open); the source is closed by its close */
extern SiftAggSource *sift_f2_agg_source_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted);

typedef struct SiftAggMapPreagg SiftAggMapPreagg;

struct UnRun;

/* A SiftF2GranSink: true when the granule was answered and is not to be read */
extern bool sift_agg_map_preagg_try_granule(void *arg, const SiftF2GranOffer *offer);

typedef enum SiftPreaggScopeMode
{
	SIFT_PSCOPE_NONE = 0,		/* unscoped query */
	SIFT_PSCOPE_MEMBERSHIP = 1,	/* Boolean inclusion: weight in {0, 1} */
	SIFT_PSCOPE_MULTIPLICITY = 2	/* exact join multiplicity: weight >= 0 */
} SiftPreaggScopeMode;

typedef struct SiftPreaggScopeBind
{
	SiftPreaggScopeMode mode;
	int			scope_dim;		/* dimension index in cube, -1 if unscoped */
	const SiftScopeWeights *weights;
} SiftPreaggScopeBind;

extern uint32 sift_agg_preagg_scope_cell_mult(const SiftPreaggScopeBind *sb,
											  const SiftPreaggCubeDesc *cd,
											  const SiftKeyDict *dicts,
											  const SiftPreaggGroupHdr *grp);
extern bool sift_agg_preagg_scope_scale_cell(const SiftPreaggScopeBind *sb,
											 const SiftAggSpec *spec,
											 AggAcc *acc, uint32 mult);

typedef struct F2AggCtx
{
	MemoryContext cx;
	Relation	index;
	Relation	heap;
	const SiftF2Rel *f;
	const SiftColSchema *schema;
	const SiftColRel *rel;
	const SiftPlanSnapshot *plan;
	Snapshot	snap;
	const SiftPendDelIndex *staged_px;	/* the rows its transaction deleted, as a set the pending deletes of each partition add to */
	SiftAggVet	vet;			/* the rows of a batch against the heap: the map is trusted while vm_trusted holds, asked once a batch */
	SiftAggScanStats stats;
	bool		vm_untrusted;	/* a part was opened whose deletion vector can take delta tails (they change it without a new manifest), or the manifest moved on from the plan's */
	uint64		dirty_rows;
	SiftXidCache xc;			/* the snapshot, for the column deltas of the partitions */
} F2AggCtx;

/* The batches of the input over a sift_col index (SiftStoreOps.open of an index): the partitions and parts the bounds of the quals leave, in the order of the keys when sorted */
extern SiftAggSource *sift_f2_agg_index_open(EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals, bool sorted);

/* The Top-N tournament source over the index (SiftAggTopNOpen of agg/topn/ffi.h) */
extern bool sift_f2_agg_topn_open(EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst);

/* The statistics of the index or the sift_table folded when its parts were written, cached with the plan snapshot of the relation; NULL when it has none (col/f2/agg/card.c) */
extern double sift_f2_agg_range_prune(Oid indexoid, const List *quals);
extern const SiftCardStatsView *sift_f2_agg_card_view(Oid relid, bool is_table);

enum
{
	MAP_RANGE_MD_PERIODS = SIFT_PREAGG_VQUAL_MAX_SPANS / 2,
	MAP_RANGE_MD_BOUNDARY = SIFT_PREAGG_VQUAL_MAX_SPANS,
	MAP_RANGE_MD_TREE = SIFT_PREAGG_VQUAL_MAX_SPANS * 2
};

/*
 * When a window has interior full calendar months plus partial edge days and
 * both a month-grain cube (vetoed as derived_shape) and a day-grain cube
 * (vetoed as cube_cost_exceeds_raw) exist, remove both from *veto_io and
 * return the month cube OID so bind-time stitching can combine them.
 */
extern Oid sift_agg_map_month_day_pair(PlannerInfo *root, RelOptInfo *rel,
									   Relation heap, Relation base,
									   const SiftAggSpec *spec,
									   List *indexes,
									   double rows,
									   List **veto_io,
									   double *cover_share_out);

#ifdef SIFT_TESTING
typedef struct PreaggLookupPlanStats
{
	int64		lookup_rel_walks;
	int64		lookup_rel_nodes;
	int64		lookup_rel_hits;
	int64		cand_loads;
	int64		cand_hits;
} PreaggLookupPlanStats;

extern PreaggLookupPlanStats sift_preagg_lookup_plan_stats;
#endif

typedef enum SiftExecLateStatId
{
	SIFT_EL_PAYLOAD_GRANULE_DECODES = 0,
	SIFT_EL_PAYLOAD_COL_FILLS,
	SIFT_EL_REJECTED_GRANULES_SKIPPED,
	SIFT_EL_FILTER_GATED_SKIPS,
	SIFT_EL_MAP_DICT_RESOLUTIONS,
	SIFT_EL_MAP_ELEM_VALUE_DECODES,
	SIFT_EL_PARENT_DETOASTS,
	SIFT_EL_DOC_REREADS,
	SIFT_EL_DOC_REREAD_CACHE_HITS,
	SIFT_EL_COUNT
} SiftExecLateStatId;

#ifdef SIFT_TESTING
extern void sift_exec_late_stat_add(SiftExecLateStatId id, uint64 n);
#define SIFT_EL_ADD(id, n) sift_exec_late_stat_add((id), (uint64) (n))
#else
#define SIFT_EL_ADD(id, n) ((void) 0)
#endif

struct Jsonb;
struct SiftAggVet;

typedef struct SiftAggDocCacheEntry
{
	uint64		tid;
	AttrNumber	att;
	bool		isnull;
	Jsonb	   *jb;
} SiftAggDocCacheEntry;

struct SiftAggVet;
struct SiftAggScanStats;
extern Jsonb *sift_f2_agg_doc_cache_get(struct SiftAggVet *vet, struct SiftAggScanStats *stats,
										MemoryContext batch_cx, SiftAggDocCacheEntry **cache,
										int *cache_n, int *cache_cap,
										bool *has_tid, uint64 *last_tid,
										AttrNumber att, uint64 tid);

typedef struct SiftColPlanSynopsisHdr
{
	uint32		magic;
	uint16		version;
	uint16		ncols;
	uint16		njoints;
	uint16		flags;					/* SIFT_CSYN_* */
	uint32		crc32c;					/* CRC32C from manifest_version through end */
	uint64		manifest_version;		/* must match meta->manifest_version */
	uint32		schema_hash;			/* must match relation schema hash */
	uint32		nfiles;
	uint64		total_live_rows;
	uint64		total_granules;
	uint64		column_bytes;
	uint64		reserved;
} SiftColPlanSynopsisHdr;

StaticAssertDecl(sizeof(SiftColPlanSynopsisHdr) == 64, "SiftColPlanSynopsisHdr must be 64 bytes");
StaticAssertDecl(offsetof(SiftColPlanSynopsisHdr, manifest_version) == 16, "col synopsis CRC starts at manifest_version");

typedef struct SiftColPlanSynopsisCol
{
	uint16		flags;					/* SIFT_CSTAT_* */
	uint16		pad0;
	float4		ndv_est;
	float4		avg_comp_bytes_row;
	float4		zone_overlap_ratio;
	float4		zone_monotonicity;
	float4		null_frac;
	float4		key_present_frac;
	float4		unheld_frac;
	float4		skip_cover;
	float4		skip_keys;
	float4		mean;
	uint32		pad1;
	int64		min_i64;
	int64		max_i64;
} SiftColPlanSynopsisCol;

StaticAssertDecl(sizeof(SiftColPlanSynopsisCol) == 64, "SiftColPlanSynopsisCol must be 64 bytes");

extern bool sift_col_plan_synopsis_stats(Relation rel, uint64 *live_rows_out);
extern void sift_col_plan_synopsis_refresh(Relation rel, bool is_table, bool local_only);

/* The all-visible heap blocks of a relation, read once for a scan (or lazily per block on sparse routed scans) */
typedef struct AggVisMap
{
	SiftVmDirtySet dirty;
	MemoryContext cx;
	Buffer		vmbuf;
	bool		built;
	bool		sparse;
	bool		fenced;			/* sift_agg_vis_fence: a page the map has all-visible is trusted for the rows of the part of the guard while the part is current */
	bool		mvcc;
	SiftVisF2Guard guard;
} AggVisMap;

extern void sift_agg_vis_init(AggVisMap *m, MemoryContext cx);
/*
 * The map is trusted for an MVCC snapshot only, and for the rows of a part only while the manifest the scan reads holds the part as it did (core/f2/ffi.h): a VACUUM removes rows from the
 * index before it marks their pages all-visible. manifest_ver: the version of the manifest the scan reads (sift_vis_f2_manifest_now before it reads it).
 */
extern void sift_agg_vis_fence(AggVisMap *m, Relation index, Snapshot snap, uint64 manifest_ver);
/* A map begun for the vet of the rows of index (sift_agg_vet_begin first): fenced and asked by the vet; never trusted without an index or a heap (a sift_table) */
extern void sift_agg_vis_open(AggVisMap *m, SiftAggVet *v, Relation index);
/* The part the next rows are of (NULL: the slab of a partition) */
extern void sift_agg_vis_part(AggVisMap *m, const SiftPartDesc *d);
extern void sift_agg_vis_set_sparse(AggVisMap *m, bool sparse);
/* Whether every heap block of the addresses [tid_min, tid_max] of rows of part d is all-visible; never for a part whose rows a column delta moved off its addresses */
extern bool sift_agg_vis_range_all_visible(AggVisMap *m, Relation heap, const SiftPartDesc *d, uint64 tid_min, uint64 tid_max, BlockNumber sparse_max);
/* Whether every heap block of the addresses of the part is all-visible: then no row of it needs the heap */
extern bool sift_agg_vis_part_all_visible(AggVisMap *m, Relation heap, const SiftPartDesc *d);
/* No row of the part needs a look at the heap: its inserts settled before the snapshot, or the visibility map has every page of its rows all-visible */
extern bool sift_agg_vis_part_visible(AggVisMap *m, const SiftAggVet *v, const SiftPartDesc *d);
extern void sift_agg_vis_free(AggVisMap *m);
extern uint64 sift_agg_vis_ask_index_ver(SiftAggVet *v, Relation index);
/* The rows of the part (NULL: a slab, which has none to say) are as the heap shows them to the snapshot, but for the deletes the index holds: its inserters ended before the snapshot and every delete was told to the index */
extern bool sift_agg_vis_part_settled(const SiftAggVet *v, const SiftPartDesc *d);
/* Whether the row at addr of a fenced part is visible on an all-visible VM page of v->heap (cached in *vm_blk and *vm_visible) or fetched live through v->fetch */
extern bool sift_agg_vet_f2_row(SiftAggVet *v, SiftVisF2Guard *guard, BlockNumber *vm_blk, bool *vm_visible, uint64 addr);

typedef struct AggColStat AggColStat;

/* The totals kept of the parts of the file go: a file truncated in place names its new parts by the generations and blocks of the old ones */
extern void sift_agg_colstat_forget(const RelFileLocator *rel);

typedef enum AggSrc
{
	ASRC_ROWS,					/* count(*) */
	ASRC_MEAS,					/* a measure of the cube */
	ASRC_DIM,					/* count(dimension): the rows whose dimension is not NULL */
	ASRC_DIST,					/* count(DISTINCT col): the set of the cube */
	ASRC_HLL,
	ASRC_DIM_DIST,				/* count(DISTINCT dimension): the key of each cell */
	ASRC_COND_STREAM,			/* FILTER (WHERE ...): sparse conditional state stream */
	ASRC_RESIDUAL,				/* FILTER (WHERE ...): uncovered measure answered only when granule zone proves filter empty */
	ASRC_NONE					/* GROUPING(..): the set a group is of tells it, not the cells */
} AggSrc;

typedef struct AggBind
{
	AggSrc		src;
	int			idx;
	int			leaf;			/* the column of the part the aggregate reads, -1 for count(*) */
	SiftPreaggDimKind dist_kind;
	bool		linear;			/* the sum or average of a line of the measure */
	SiftAggLinear lin;
	const char *member;
} AggBind;

typedef enum PreaggQualKind
{
	PQ_PRED = 0,
	PQ_AND,
	PQ_OR
} PreaggQualKind;

typedef struct SiftPreaggQual
{
	PreaggQualKind kind;
	SiftColPred pred;
	SiftColValue val;
	SiftColValue *vals;
	Oid			type;
	int			attno;			/* > 0: plain table/index column; <= 0: JSONB path */
	bool		is_jint;
	int			leaf_id;		/* index in PartBind.qual_dim for PQ_PRED */
	struct SiftPreaggQual *kids;
	int			nkids;
	bool		may_raise;
	bool		safe_allow_inf;
	int64		safe_lo;
	int64		safe_hi;
} SiftPreaggQual;

/* What the statement makes of the cubes of one part: the cube that holds it and where each key, aggregate and predicate is in it */
typedef struct PartBind
{
	uint64		gen;
	bool		bound;
	bool		derived;
	bool		usable;
	const SiftPreaggPart *pp;
	int			cube;
	int			key_dim[SIFT_AGG_MAX_KEYS];
	int			key_scale[SIFT_AGG_MAX_KEYS];
	int			star_key_dim[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS];
	AggBind    *agg;
	int		   *pred_dim;		/* the dimension a predicate is on, -1: none, or the cube cannot test it */
	int		   *qual_dim;		/* per qual leaf: dimension in the cube, -1: none */
	int		   *fcol_dim;		/* [nfcols]: the dimension a column of the FILTER clauses is, -1: one no clause reads */
	const SiftPreaggQual *quals;
	int			nquals;
	int			nqual_leaves;
	const int  *first;			/* attno -> first leaf in host schema */
	SiftKeyDict dict[SIFT_PREAGG_MAX_DIMS];
	SiftKeyDict *dist_dict;		/* [naggs]: of a distinct count of strings, the dictionary of the part that names its set */
	Relation	rel;
	const SiftPart *part;
	SiftPreaggReads reads;		/* what the aggregates read of the measures */
	bool		has_dist;
	int			map_dim;
	SiftPreaggScopeBind scope;
	SiftPreaggFamilyMeta family_meta;
	const SiftPreaggCondStreamDesc *cond_streams;
	int			ncond_streams;
	SiftPreaggCondPart *cond;
	uint64		eval_fclause_mask;		/* FILTER clauses (0-based bits) evaluated on cell keys via pa->fc */
	uint64		residual_fclause_mask;	/* FILTER clauses (0-based bits) that must be zone-proven Z_NONE per granule */
	uint8	   *agg_cell_mode;			/* [naggs]: SiftCellAggMode per aggregate */
	bool		has_cond_stream;		/* true when any aggregate is bound to ASRC_COND_STREAM */
	const SiftVariantExcSummary *exc;
	int			nexc;
	const struct SiftGranuleStateSec *cd;
} PartBind;

extern SiftGranuleView sift_agg_correction_view(const SiftF2GranOffer *o, const bool *want);

/* preagg_filter.c: the vectors of the columns of the FILTER clauses for a batch of cells, NULL for a statement with no FILTER */
typedef struct SiftPreaggFcols SiftPreaggFcols;

typedef struct KeyBatch
{
	int			n;
	SiftVec		vec[SIFT_AGG_MAX_KEYS];
	SiftVec    *vp[SIFT_AGG_MAX_KEYS];
	void	   *data[SIFT_AGG_MAX_KEYS];
	uint64		valid[SIFT_AGG_MAX_KEYS][SIFT_VEC_WORDS];
	bool		any_null[SIFT_AGG_MAX_KEYS];
} KeyBatch;

struct SiftAggPreagg
{
	const SiftAggSpec *spec;
	const SiftAggStarRun *star;
	SiftAggGroup *group;		/* the cells of a granule fold into it; NULL: a morsel with no group, whose rows all go to the emit of the scan */
	SiftAggVet  *vet;
	AggVisMap  *vis;
	SiftAggScanStats *stats;
	int			key_leaf[SIFT_AGG_MAX_KEYS];
	SiftVecType key_type[SIFT_AGG_MAX_KEYS];
	SiftPreaggQual *quals;
	int			nquals;
	int			nqual_leaves;
	bool		quals_unusable;
	SiftPreaggQual *stored_quals;
	int			stored_nquals;
	int			stored_nqual_leaves;
	bool		stored_quals_unusable;
	SiftPreaggFcols *fc;		/* the columns of the FILTER clauses, NULL for none */
	const int  *first;
	int64	   *bin_out[SIFT_AGG_MAX_KEYS];	/* of a binned key, its bins */
	int		   *agg_leaf;		/* of each aggregate, -1 for count(*) */
	MemoryContext pcx;			/* what the part in hand is bound to */
	MemoryContext pcx_alt;		/* secondary bound-part slot for sliced derived scans */
	MemoryContext gcx;			/* what a granule reads */
	PartBind	pb;
	PartBind	pb_alt;
	Relation    base;
	SiftPreaggStored stored;
	SiftPreaggStored month_stored;
	bool		month_stored_tried;
	uint64		month_part_gen;
	bool		month_part_ok;
	uint64		last_corrected_gen;
	uint64		emb_unusable_gen;
	KeyBatch   *kb;
	SiftVec		dvec;
	void	   *ddata;
	int64	   *scratch;
	int		   *fold_cells;
	AggAcc	   *fold_acc;
	uint32		fold_cap;
	SiftPreaggMisses misses;
	struct SiftAggTotals *totals;
};

/* n cells into the groups of g, using per-measure provenance from pb */
extern void sift_agg_preagg_cells_to(SiftAggGroup *g, SiftPreaggFcols *f, const PartBind *pb, SiftVec *const *keys, const AggAcc *acc, uint16 n);
/* The keys of v (the keys of cells) binned into out, which v then reads */
extern void sift_agg_preagg_merge_cells(SiftAggPreagg *pa, const PartBind *pb, const SiftPreaggGran *gran, const int *cells, int ncells, const AggAcc *acc);

bool		sift_preagg_elem_patch_matches_group(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
												 const SiftColDeltaPatch *p);

typedef struct SiftScopeMerge SiftScopeMerge;

typedef struct SiftScopeMonthWindow
{
	bool		ranged;
	bool		empty;
	bool		has_lo;
	bool		hi_max;
	int64		lo;
	int64		hi;
	int32		first;
	int32		last;
} SiftScopeMonthWindow;

/* The values of an SDFLT_IN_SET array (dim_set.c): sorted, each once; missing: a text the dictionary does not hold; empty: the array has no element */
typedef struct SiftScopeDimSet
{
	int64	   *vals;
	int			n;
	bool		has_null;
	bool		missing;
	bool		empty;
} SiftScopeDimSet;

typedef struct SiftScopeJoinKeys
{
	int			nkeys;
	int64	   *keys;
} SiftScopeJoinKeys;

typedef struct SiftScopeFilterExec
{
	int64		str_code;
	bool		str_missing;
	SiftScopeDimSet set;
} SiftScopeFilterExec;

typedef struct SiftScopeDimExec
{
	SiftScopeJoinKeys *joins;
	SiftScopeFilterExec *filters;
} SiftScopeDimExec;

extern PGDLLIMPORT const CustomScanMethods sift_agg_scope_plan_methods;

/* cover.c: Top-N window reach check and live member coverage proofs */
extern bool sift_f2_scope_members_covered(Oid base_oid, Oid summary_oid, int ord, int64 key, const int64 *vals, int nvals);

typedef struct SiftScopeJoinExt
{
	int64	   *active_fks;
	int			n_active_fks;
	int			n_out;
	uint32		pk_mask;
	int64	   *pk_keys;
	uint8	   *pk_used;
	Datum	   *pk_vals;
	bool	   *pk_nulls;
	int64	  **filter_keys;
	int		   *filter_nkeys;
	bool	   *filter_nulls;
} SiftScopeJoinExt;

typedef struct SiftScopeDimGroupExec
{
	Oid			coll;
	int16		typlen;
	bool		typbyval;
	FmgrInfo   *eq;
	FmgrInfo   *hash;
	Datum		null_val;
	bool		null_isnull;
} SiftScopeDimGroupExec;

typedef struct SiftScopeDerivedInput
{
	int			dim;
	Oid			in_type;
	int32		in_typmod;
	Oid			in_collid;
} SiftScopeDerivedInput;

typedef struct SiftScopeDerivedDim
{
	ExprState  *state;
	TupleTableSlot *slot;
	ExprContext *ectx;
	int			ninputs;
	SiftScopeDerivedInput *inputs;
} SiftScopeDerivedDim;

typedef struct SiftScopeDimExt
{
	bool		use_ext;
	SiftScopeJoinExt *joins;
	SiftScopeDimGroupExec *groups;
	SiftScopeDerivedDim *derived;
	int64	   *fclause_code;
	bool	   *fclause_missing;
	Datum	   *cur_kr_vals;
	bool	   *cur_kr_nulls;
	const SiftScopeMonthWindow *w_cur;
	struct SiftScopeLookupState *lookup;
} SiftScopeDimExt;

struct ScopeAggAcc;

#endif	/* SIFT_COL_F2_AGG_FFI_H */
