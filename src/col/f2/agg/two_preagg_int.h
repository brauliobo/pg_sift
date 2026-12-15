/*
 * col/f2/agg/two_preagg_int.h - shared state and spine/companion/dim helpers between two_preagg.c and two_preagg_spine.c.
 */
#ifndef SIFT_COL_F2_AGG_TWO_PREAGG_INT_H
#define SIFT_COL_F2_AGG_TWO_PREAGG_INT_H

#include "postgres.h"

#include "agg/group/int.h"
#include "agg/star/star.h"
#include "agg/unnest/cells.h"
#include "agg/unnest/cells_two.h"
#include "col/f2/f2.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/pred/pred.h"
#include "core/memtrack.h"

typedef struct TwoReqAttr
{
	int			raw_leaf;
	bool		is_str;
	Oid			typid;
} TwoReqAttr;

typedef struct TwoJExpr
{
	bool		is_jexpr;
	bool		pg_owned;
	int			idx;
	SiftAggPgExpr *pg;
	int			nin;
	int			in_dim[SIFT_AGG_MAX_COLS];
	int			in_idx[SIFT_AGG_MAX_COLS];
	Oid			in_typid[SIFT_AGG_MAX_COLS];
} TwoJExpr;

typedef struct TwoLookupKey
{
	int			dim;
	int			zleaf;
	const SiftZone *zones;
	bool		zones_done;
} TwoLookupKey;

typedef struct TwoPartBind
{
	struct TwoPartBind *next;
	int			score;
	bool		usable;
	bool		is_list;
	bool		has_dist;
	struct SiftDerivedListPart *derived;
	struct SiftPreaggStored *stored;
	const struct SiftDerivedRecord *record;
	const SiftPreaggPart *pp;
	int			cube;
	int			key_dim;
	int			cdim[SIFT_AGG_XELEM_COLS];
	int			nn_meas;		/* >= 0: measure index for elem_notnull_cols, -1: none */
	int			attr_dim[SIFT_AGG_MAX_KEYS];	/* cube dim for STWO_KEY_ATTR, -1: zone/none */
	int			attr_zleaf[SIFT_AGG_MAX_KEYS];	/* physical leaf for zone-const STWO_KEY_ATTR */
	const SiftZone *attr_zones[SIFT_AGG_MAX_KEYS];
	bool		attr_zones_done[SIFT_AGG_MAX_KEYS];
	int			spine_attr_dim[SIFT_STAR_MAX_KEYS];
	int			spine_attr_zleaf[SIFT_STAR_MAX_KEYS];
	const SiftZone *spine_attr_zones[SIFT_STAR_MAX_KEYS];
	bool		spine_attr_zones_done[SIFT_STAR_MAX_KEYS];
	int			jattr_dim[SIFT_AGG_MAX_KEYS * 2];
	int			jattr_zleaf[SIFT_AGG_MAX_KEYS * 2];
	const SiftZone *jattr_zones[SIFT_AGG_MAX_KEYS * 2];
	bool		jattr_zones_done[SIFT_AGG_MAX_KEYS * 2];
	TwoLookupKey lookup[SIFT_STAR_MAX_DIMS];
	TwoLookupKey entity_key;
	int			mapped_zleaf;	/* physical leaf for mapped_raw_leaf, -1: none */
	const SiftZone *mapped_zones;
	bool		mapped_zones_done;
	bool		enum_used;		/* true when filter_ecol uses SIFT_PCUBE_ELEM_ENUM */
	uint64		enum_hash[SIFT_TWO_CELLS_MAX_AGGS];
	int			comp_cube;		/* companion filter cube index, -1: none */
	int			comp_filter_dim;
	int			comp_nn_meas;
	int			comp_dim_map[SIFT_PREAGG_MAX_DIMS];
	bool		comp_is_str;
	int64		filter_code[SIFT_TWO_CELLS_MAX_AGGS];	/* -1: unused, -2: absent from dict when comp_is_str */
	int			meas[SIFT_TWO_CELLS_MAX_AGGS];
	uint8		dist_mode[SIFT_TWO_CELLS_MAX_AGGS];
	int			dist[SIFT_TWO_CELLS_MAX_AGGS];
	bool		dist_str[SIFT_TWO_CELLS_MAX_AGGS];
	uint8		bin_mask[SIFT_TWO_CELLS_MAX_AGGS];
	const SiftZone *dist_zones[SIFT_TWO_CELLS_MAX_AGGS];
	bool		dist_zones_done[SIFT_TWO_CELLS_MAX_AGGS];
	SiftPreaggPredBind pbind;
	SiftPreaggElemBind eb;
	SiftKeyDict dict[SIFT_PREAGG_MAX_DIMS];
	SiftKeyDict ddict[SIFT_PREAGG_MAX_DIST];
} TwoPartBind;

typedef struct TwoCompIndex
{
	const SiftPreaggCubeDesc *cd;
	const SiftPreaggGran *gran;
	uint32		mask;
	int32	   *slots;
} TwoCompIndex;

#define TWO_DIST_BINS (SIFT_PAG_NBINS + 1)

typedef struct TwoDistSet
{
	uint32		offset;
	uint32		count;
} TwoDistSet;

typedef struct TwoDistInput
{
	uint32		cap;
	uint8		dim;
	uint8		bin;
} TwoDistInput;

typedef union TwoKeyValue
{
	SiftStrView str;
	uint64		words[2];
} TwoKeyValue;

typedef struct TwoFoldGran
{
	MemoryContext cx;
	TwoPartBind bind;
	TwoCompIndex comp;
	SiftPreaggGran gran;
	SiftGranuleDesc gd;
	uint32		g;
	uint32		nmatch;
	uint32	   *matches;
	bool		use_month_cells;
	bool		has_const_month;
	int64		const_month;
	bool	   *pass;
	uint64		dist_off;
	const uint8 *dist_bytes;
	AggAcc	   *acc;
	bool	   *acc_ok;
	uint32	   (*lookup)[SIFT_STAR_MAX_DIMS];
	uint32	   *month_rows;
	uint32	   *month_count;
	uint32		month_stride;
	uint32		key_mask;
	int			nkeys;
	uint32	   *key_valid;
	bool	   *key_ok;
	TwoKeyValue *keys;
	TwoDistSet *sets;
	int64	   *values;
	int			nsets;
	int8		set_slot[SIFT_PREAGG_MAX_DIST][TWO_DIST_BINS];
	TwoDistInput input[SIFT_PREAGG_MAX_DIST * TWO_DIST_BINS];
} TwoFoldGran;

typedef struct TwoPreaggBatch TwoPreaggBatch;
typedef struct TwoSharedScan TwoSharedScan;

typedef struct TwoQualCacheEntry
{
	Oid			index_oid;
	Oid			lookup_relid;
	char	   *where_str;
	bool		matched;
} TwoQualCacheEntry;

typedef struct TwoSpineState
{
	struct TwoHash *hash;
	TupleTableSlot *probe_slot;
	ExprContext *spine_cx;
	ExprState  *spine_expr[SIFT_AGG_MAX_KEYS];
	int			lookup_leaf[SIFT_STAR_MAX_DIMS];
	uint32		lookup_expand;
	const SiftStarDim *entity_star;
	int			entity_raw_leaf;
	int			attr_raw_leaf[SIFT_AGG_MAX_KEYS];
	int			spine_attr_raw_leaf[SIFT_STAR_MAX_KEYS];
	bool		filter_is_str[SIFT_TWO_CELLS_MAX_AGGS];
	const char *filter_str[SIFT_TWO_CELLS_MAX_AGGS];
	uint32		filter_len[SIFT_TWO_CELLS_MAX_AGGS];
	int64		filter_int[SIFT_TWO_CELLS_MAX_AGGS];
	MemoryContext batch_cx;
	TwoKeyValue const_key[SIFT_AGG_MAX_KEYS];
	uint32		const_valid;
	int			njexpr;
	TwoJExpr	jexpr[SIFT_AGG_MAX_KEYS];
	int			key_jexpr[SIFT_AGG_MAX_KEYS];
	int			spine_jexpr[SIFT_STAR_MAX_KEYS];
	int			njattr;
	TwoReqAttr	jattr[SIFT_AGG_MAX_KEYS * 2];
} TwoSpineState;

typedef struct TwoPreaggCtx
{
	struct TwoGranSet *served;
	UnRun	   *u;
	const SiftAggSpec *outer_spec;
	SiftAggGroup *outer_group;
	const SiftTwoCellsPlan *plan;
	const SiftTwoExtPlan *ext;
	const SiftAggSpec *inner_spec;
	SiftAggElemEval *eev;
	uint64		eev_cols;
	int			range_dim;
	int			range_leaf;
	int			month_leaf;
	int64		cal_stride;
	Oid			cal_typid;
	bool		cal_date_source;
	bool		use_vq_cells;
	bool		use_month_cells;
	bool		has_const_month;
	int64		const_month;
	bool		has_period_row;
	uint32		period_row;
	uint32		lookup_row[SIFT_STAR_MAX_DIMS];
	int			rpay[SIFT_AGG_MAX_KEYS];
	SiftVec		rvec[SIFT_AGG_MAX_KEYS];
	uint64	   *rvalid[SIFT_AGG_MAX_KEYS];
	SiftPredSet *psets;
	uint32	   *match_rows;
	uint32		match_cap;
	SiftVec		ev[SIFT_AGG_XELEM_COLS];
	SiftVec		kv_buf[SIFT_AGG_MAX_KEYS];
	SiftVec	   *keyvec[SIFT_AGG_MAX_KEYS];
	SiftVec		dv;
	SiftVec	  **argvec;
	int64	   *dvals;
	uint32		dvals_cap;
	AggAcc	   *acc;
	MemoryContext pcx;
	MemoryContext part_cx;
	MemoryContext payload_cx;
	SiftMemTracker validation_mem;
	List	   *validations;
	MemoryContext gcx;
	MemoryContext gran_scratch_cx;
	TwoPreaggBatch *batch;
	TwoSharedScan *shared;
	uint64		part_gen;
	bool		bound;
	const SiftVariantExcSummary *exceptions;
	int			nexceptions;
	uint64 dict_gen;
	SiftDerivedRecord bound_record;
	SiftPreaggBindLayout layout;
	bool		layout_mapped;
	AttrNumber	layout_outputs[2];
	TwoPartBind pb;
	TwoPartBind *derived_cubes;
	List       *stored;
	bool		stored_shared;
	uint64		stored_rejected_mask;
	bool		permanent_no_cube;
	bool		stored_granules;
	List	   *static_quals_canon;
	bool		static_quals_ready;
	List	   *qual_cache;
	TwoCompIndex comp_ix;
	TwoSpineState sp;
} TwoPreaggCtx;

static inline uint64
two_preagg_cell_fcnt(const SiftPreaggCubeDesc *cd, const TwoPartBind *pb, const SiftPreaggGroupHdr *grp)
{
	if (pb->nn_meas >= 0)
		return (pb->is_list ? sift_pag_fact_meas(cd, grp, pb->nn_meas)
							: sift_pag_measure(cd, grp, pb->nn_meas))->count_nonnull;
	return pb->is_list ? *sift_pag_fact_count(cd, grp) : grp->row_count;
}

extern void two_preagg_alloc_key_vec(TwoPreaggCtx *ctx, int i, Oid typid);
extern bool two_preagg_joins_ok(const UnRun *u, const SiftTwoExtPlan *ext);
extern bool two_preagg_spine_init(TwoPreaggCtx *ctx);
extern void two_preagg_spine_close(TwoPreaggCtx *ctx);
extern int	two_preagg_find_month_leaf(const UnRun *u, const SiftTwoExtPlan *ext);
extern bool two_preagg_bind_ext_part(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, TwoPartBind *pb, int *score_io);
extern bool two_preagg_verify_ext_gran(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
									   const SiftPreaggGran *gran, uint32 nmatch);
extern bool two_preagg_entity_present(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp);
extern bool two_preagg_lookup_rows(const TwoPreaggCtx *ctx, const TwoPartBind *pb, const SiftF2GranOffer *o,
								   const SiftPreaggGroupHdr *grp, uint32 *first);
extern bool two_preagg_lookup_next(TwoPreaggCtx *ctx, const uint32 *first);
extern uint64 two_preagg_comp_count(const TwoPartBind *pb, const TwoCompIndex *ix,
									 const SiftPreaggGroupHdr *grp, int agg);
extern bool two_preagg_cell_accs(const TwoPreaggCtx *ctx, const TwoPartBind *pb, const TwoCompIndex *comp,
								 const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, AggAcc *out);
extern bool two_preagg_month_matches(const TwoPreaggCtx *ctx, const TwoPartBind *pb, const SiftPreaggGroupHdr *grp,
									  uint32 *rows, uint32 *nmatch);
extern void two_preagg_fold_cells(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
								  const TwoFoldGran *f);
extern void two_preagg_fold_dist(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
								 const TwoFoldGran *f);
extern const SiftPreaggDistRef *two_preagg_dist_ref(const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int d, int b);
extern uint32 two_preagg_dist_cap(const TwoPartBind *pb, int j);
extern void two_preagg_batch_init(TwoPreaggCtx *ctx);
extern bool two_preagg_batch_is_sync(const TwoPreaggCtx *ctx);
extern void two_preagg_batch_flush(void *arg);
extern bool two_preagg_batch_add(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGran *gran, uint32 nmatch);
extern bool two_preagg_try_granule(void *arg, const SiftF2GranOffer *o);
extern bool two_preagg_has_viable_stored(const TwoPreaggCtx *ctx);
extern bool two_preagg_ctx_init(TwoPreaggCtx *ctx, UnRun *u, const SiftAggSpec *outer_spec, SiftAggGroup *outer_group,
								const SiftTwoCellsPlan *plan, const SiftTwoExtPlan *ext, const SiftAggSpec *inner_spec,
								SiftAggGroup *inner_group, Relation heap, Relation index, ScanKey keys, int nkeys,
								Snapshot snap, const struct SiftScopeRouter *router, SiftAggScanStats *stats,
								struct SiftAggStarRun *star, List *shared_stored, TwoSharedScan *shared);
extern void two_preagg_ctx_finish(TwoPreaggCtx *ctx);
extern void two_preagg_shared_read_gran(TwoSharedScan *shared, Relation rel, uint64 part_gen,
										const SiftPreaggPart *pp, int cube, uint32 slot, SiftPreaggGran *out);
extern void two_preagg_const_keys(TwoPreaggCtx *ctx);
extern void two_preagg_put_ext_keys(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp,
									TupleTableSlot *sp_slot, uint32 n, uint32 staged);
extern void two_preagg_probe_spine(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp);
extern bool two_preagg_shifted_month_safe(int32 d0, const Interval *iv);
extern const Interval *two_preagg_rdim_interval_at(const SiftStarDim *rdim, int pay, uint32 row, bool *isnull);
extern void two_preagg_put_attr_val(const SiftF2GranOffer *o, const TwoPartBind *pb, const SiftPreaggGroupHdr *grp,
									int dim, int zleaf, const SiftZone *zones, SiftVec *v, uint32 n);
extern void two_preagg_put_month_key(const TwoPreaggCtx *ctx, const SiftPreaggGroupHdr *grp, SiftVec *v, uint32 n);
extern bool two_preagg_bind_jexpr_part(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd,
									   TwoPartBind *pb, int *score_io);
extern bool two_preagg_verify_jexpr_gran(TwoPreaggCtx *ctx, const SiftF2GranOffer *o);
extern bool two_preagg_verify_month_unit(TwoPreaggCtx *ctx, const SiftPreaggCubeDesc *cd,
										 const SiftPreaggGran *gran, uint32 nmatch);
extern int32 two_preagg_month_unit_id(int32 month_id, SiftMonthUnit unit);
extern bool two_preagg_compile_bin_mask(const SiftPreaggCubeDesc *cd, const SiftTwoBinPred *bp, uint8 *mask_out);
extern bool two_preagg_cell_passes(TwoPreaggCtx *ctx, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp);
extern bool two_preagg_pull(TwoPreaggCtx *ctx, Snapshot snap, bool *used_fallback);
extern bool two_preagg_pair_gran_ok(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o);
extern void two_preagg_pair_note_gran(const TwoPreaggCtx *ctx, const SiftF2GranOffer *o);
extern struct TwoGranSet *two_preagg_gran_set_new(MemoryContext cx);
extern void two_preagg_gran_set_add(struct TwoGranSet *s, const SiftF2GranOffer *o);
extern bool two_preagg_gran_set_skip(void *arg, const SiftF2GranOffer *o);

#endif							/* SIFT_COL_F2_AGG_TWO_PREAGG_INT_H */
