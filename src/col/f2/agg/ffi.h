#ifndef SIFT_COL_F2_AGG_FFI_H
#define SIFT_COL_F2_AGG_FFI_H

#include "postgres.h"
#include "access/skey.h"
#include "utils/rel.h"
#include "utils/snapshot.h"
#include "access/tupdesc.h"
#include "nodes/execnodes.h"
#include "agg/cost/card_est.h"
#include "col/f2/mstats.h"
#include "col/f2/stats.h"
#include "agg/engine.h"
#include "agg/star/ffi.h"
#include "agg/vexpr.h"
#include "agg/vet.h"
#include "col/f2/sink/sink.h"
#include "agg/acc.h"
#include "agg/scope/scope.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/preagg/v2.h"
#include "access/genam.h"
#include "access/heapam.h"
#include "access/tableam.h"
#include "access/visibilitymap.h"
#include "executor/tuptable.h"
#include "col/f2/f2.h"
#include "col/f2/cache.h"
#include "col/f2/col_delta/idx.h"
#include "col/f2/part/ffi.h"
#include "col/f2/del/delvec.h"
#include "col/f2/del/pend.h"
#include "col/granule/granule.h"
#include "agg/topn/topn.h"
#include "agg/cost/ffi.h"
#include "agg/star/star.h"
#include "col/f2/agg/preagg_elem.h"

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

/* The Top-N tournament source over the index (SiftAggTopNOpen of agg/topn/topn.h) */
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

#endif
