#ifndef SIFT_COL_F2_AGG_TWO_PREAGG_INT_H
#define SIFT_COL_F2_AGG_TWO_PREAGG_INT_H

#include "postgres.h"
#include "agg/group/ffi.h"
#include "agg/star/star.h"
#include "agg/unnest/ffi.h"
#include "nodes/nodeFuncs.h"
#include "port/pg_bitutils.h"
#include "agg/unnest/cells_two.h"
#include "col/f2/f2.h"
#include "col/f2/agg/ffi.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/pred/ffi.h"
#include "core/memtrack.h"
#include "col/f2/lookup/deps.h"
#include "agg/filter/ffi.h"
#include "agg/scope/ffi.h"
#include "col/f2/preagg/ffi.h"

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
	int			cov_miss;
	double		score;
	bool		usable;
	bool		is_list;
	bool		elem_only;
	bool		has_dist;
	bool		reads_lookup;
	struct SiftDerivedListPart *derived;
	struct SiftPreaggStored *stored;
	const struct SiftDerivedRecord *record;
	const SiftPreaggPart *pp;
	int			cube;
	int			key_dim;
	int			cdim[SIFT_AGG_XELEM_COLS];
	uint64		gran_nn_mask;	/* mapped_notnull_elem_mask verified per granule via nn_check_cube */
	int			nn_check_cube;	/* cube in pp checked for non-null dims (-1: none) */
	uint16		nn_check_dim_mask;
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

typedef union TwoKeyValue
{
	SiftStrView str;
	uint64		words[2];
} TwoKeyValue;

typedef struct TwoSharedComp
{
	uint32		refs;
	SiftPreaggGran gran;
	TwoCompIndex ix;
} TwoSharedComp;

typedef struct TwoPreaggBatch TwoPreaggBatch;
typedef struct TwoSharedScan TwoSharedScan;

typedef struct TwoSpineProbeEntry
{
	uint64		hash;
	uint32		valid;
	uint32		off;
	uint32		count;
	bool		used;
	TwoKeyValue vals[SIFT_STAR_MAX_KEYS];
} TwoSpineProbeEntry;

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
	bool		spine_depends_expand;
	bool		spine_cache_ok;
	uint8		spine_key_type[SIFT_STAR_MAX_KEYS];
	MemoryContext probe_cache_cx;
	TwoSpineProbeEntry *probe_cache;
	int64	   *probe_rows;
	uint32		probe_rows_n;
	uint32		probe_rows_cap;
} TwoSpineState;

typedef struct TwoPullProgress
{
	uint64		grans0;
	bool		used_fallback;
	bool		gran_bailed;
} TwoPullProgress;

/* The distinct values of one integer IN predicate in order, for the spans of a star read */
typedef struct TwoStarIn
{
	const void *src;
	int			nsrc;
	const int64 *vals;
	uint16		n;
} TwoStarIn;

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
	uint32		lookup_dim_mult[SIFT_STAR_MAX_DIMS];
	SiftPreaggFilterDim fdims[SIFT_STAR_MAX_DIMS];
	int			nfdims;
	uint64		lookup_mult;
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
	MemoryContext gcx;
	MemoryContext gran_scratch_cx;
	TwoStarIn  *star_in;
	TwoPreaggBatch *batch;
	TwoSharedScan *shared;
	uint64		part_gen;
	bool		bound;
	const SiftVariantExcSummary *exceptions;
	int			nexceptions;
	SiftDerivedRecord bound_record;
	SiftPreaggBindLayout layout;
	uint64		dict_gen;
	bool		layout_mapped;
	AttrNumber	layout_outputs[2];
	TwoPartBind pb;
	TwoPartBind *derived_cubes;
	List       *stored;
	bool		stored_shared;
	uint64		stored_rejected_mask;
	bool		permanent_no_cube;
	bool		gran_data_rejected;
	TwoPullProgress progress;
	bool		allow_partial_month;
	bool		gran_partial;
	bool		gran_no_months;
	bool		derived_shared;
	SiftPreaggMonthPlan mplan;
	bool		stored_granules;
	struct SiftDerivedListBindCtx *list_bind;
	TwoCompIndex comp_ix;
	TwoSharedComp *shared_comp;
	uint64	   *null_sub_zero_mask;
	TwoSpineState sp;
} TwoPreaggCtx;

extern SiftVec two_preagg_scratch_vec(SiftVecType type);
extern void two_preagg_alloc_key_vec(TwoPreaggCtx *ctx, int i, Oid typid);
extern bool two_preagg_spine_init(TwoPreaggCtx *ctx);
extern void two_preagg_spine_close(TwoPreaggCtx *ctx);
extern void two_preagg_batch_flush(void *arg);
extern bool two_preagg_try_granule(void *arg, const SiftF2GranOffer *o);
extern void two_preagg_const_keys(TwoPreaggCtx *ctx);

static inline void
two_preagg_sort_stored(TwoPreaggCtx *ctx)
{
	const SiftStarDim *rdim = ctx->range_dim >= 0 ? ctx->u->pipe->dim[ctx->range_dim] : NULL;
	int			req_leaves[SIFT_AGG_MAX_KEYS + SIFT_STAR_MAX_KEYS + SIFT_STAR_MAX_DIMS + 1];
	bool		req_is_str[SIFT_AGG_MAX_KEYS + SIFT_STAR_MAX_KEYS + SIFT_STAR_MAX_DIMS + 1];
	int			nreq = 0;

	if (ctx->ext != NULL)
	{
		for (int i = 0; i < ctx->outer_spec->nkeys && nreq < (int) lengthof(req_leaves); i++)
			if (ctx->ext->keys[i].kind == STWO_KEY_ATTR && ctx->sp.attr_raw_leaf[i] >= 0)
			{
				req_leaves[nreq] = ctx->sp.attr_raw_leaf[i];
				req_is_str[nreq++] = sift_agg_class(ctx->outer_spec->key[i].typid) == SAGG_C_TEXT;
			}
		for (int s = 0; s < ctx->ext->n_spine_keys && nreq < (int) lengthof(req_leaves); s++)
			if (ctx->ext->spine_keys[s].kind == STWO_KEY_ATTR && ctx->sp.spine_attr_raw_leaf[s] >= 0)
			{
				req_leaves[nreq] = ctx->sp.spine_attr_raw_leaf[s];
				req_is_str[nreq++] = sift_agg_class(exprType(list_nth((List *) ctx->ext->spine_cell_keys, s))) == SAGG_C_TEXT;
			}
		for (uint32 m = ctx->ext->lookup_dims; m != 0 && nreq < (int) lengthof(req_leaves); m &= m - 1)
		{
			const int	d = pg_rightmost_one_pos32(m);

			if (ctx->sp.lookup_leaf[d] >= 0)
			{
				req_leaves[nreq] = ctx->sp.lookup_leaf[d];
				req_is_str[nreq++] = false;
			}
		}
		if (ctx->ext->mapping_entity_dim >= 0 && ctx->sp.entity_raw_leaf >= 0 && nreq < (int) lengthof(req_leaves))
		{
			req_leaves[nreq] = ctx->sp.entity_raw_leaf;
			req_is_str[nreq++] = false;
		}
	}
	sift_preagg_stored_sort(ctx->stored, ctx->inner_spec->derived_list_preagg, ctx->u->vet.heap, ctx->u->host,
							&(SiftPreaggCovReq) {
								ctx->u->ps.pred, ctx->u->ps.npred, req_leaves, req_is_str, NULL, nreq,
								ctx->range_leaf, sift_agg_preagg_range_month_aligned(rdim),
								ctx->month_leaf, ctx->cal_stride, ctx->cal_date_source
							});
}

typedef struct SiftDerivedListBindCtx
{
	const UnRun *u;
	const SiftTwoExtPlan *ext;
	MemoryContext cache_cx;
	List	   *qual_cache;
	List	   *mvcc_cache;
	bool		static_quals_ready;
	List	   *static_quals_canon;
	List	   *validations;
	SiftMemTracker *validation_mem;
} SiftDerivedListBindCtx;

extern SiftDerivedListPart *sift_derived_list_bind_part(SiftDerivedListBindCtx *lctx, const SiftF2GranOffer *o,
														Relation source, const SiftPart *part,
														const SiftPreaggStored *stored, const SiftDerivedRecord *record);
extern bool sift_derived_list_gran_ok(const SiftDerivedListPart *derived, const SiftPreaggPredBind *pbind,
									  const SiftF2GranOffer *o);
extern bool sift_derived_list_granule_current(SiftDerivedListBindCtx *lctx, SiftDerivedListPart *lookup,
											  const SiftF2GranOffer *o, const SiftDerivedRecord *record);
extern void sift_derived_list_close_validations(List *validations);

extern void two_preagg_open_stored(TwoPreaggCtx *ctx);
extern void two_preagg_close_stored(TwoPreaggCtx *ctx);

typedef struct MapReqLeaf
{
	int			raw_leaf;
	bool		is_str;
	bool		month_inv;
} MapReqLeaf;

typedef struct MapReqBind
{
	int			dim;			/* cube dim index, -1: zone-const */
	int			phys_leaf;		/* phys leaf in part for zone-const */
	bool		is_month;		/* true: dim is SIFT_PDIM_MONTH for a month-invariant DATE expr */
} MapReqBind;

typedef struct MapAttrKey
{
	int			req_idx;
	int			slot;			/* u->pipe->key_slot[key_idx] (< u->ncols) */
} MapAttrKey;

typedef struct MapJExpr
{
	bool		is_jexpr;		/* true: x->jexpr[idx], false: spec->derive[idx] */
	bool		owned;			/* true when mj->pg was opened per-scan and must be closed */
	int			idx;
	SiftAggPgExpr *pg;
	int			nin;
	uint8		src_kind[SIFT_AGG_MAX_COLS];
	int			pay[SIFT_AGG_MAX_COLS];
	SiftVxOut	out;
} MapJExpr;

typedef struct MapResidExpr
{
	bool		owned;			/* true when mr->pg was opened per-scan and must be closed */
	SiftAggPgExpr *pg;
	int			nin;
	uint8		src_kind[SIFT_AGG_MAX_COLS];
	int			pay[SIFT_AGG_MAX_COLS];
} MapResidExpr;

typedef struct MapDimCtx
{
	int			ldim;			/* entity-keyed inner lookup dim index, -1: none */
	int			ldim_req;		/* req_leaves[] index for ldim join key, -1: none */
	bool		ldim_has_bounds;
	int64		ldim_min;
	int64		ldim_max;
	uint32		ldim_nkeys;		/* count of non-null keys in ldim */
	bool		has_mem_filter;	/* true when ldim or folded/IN integer membership prices cubes */
	int			mem_leaf;		/* raw leaf of integer membership key, -1: none */
	int			mem_in_pred;	/* index in u->ps.pred[] for SIFT_COLOP_IN, -1: none */
	bool		mem_has_bounds;
	int64		mem_min;
	int64		mem_max;
	uint32		mem_nkeys;		/* count of distinct/non-null keys in membership filter */
	int64	   *mem_in_vals;	/* sorted unique values of mem_in_pred, NULL if none */
	uint32		mem_in_nvals;
	uint32		ldim_row;		/* current 1-based matched dim row */
	uint32		ldim_pay_used;	/* bitmask of ldim payload cols gathered */
	SiftVec		lvec[SIFT_STAR_MAX_PAY];
	uint64	   *lvalid[SIFT_STAR_MAX_PAY];
	int			kdim;			/* map-key LEFT JOIN lookup dim index, -1: none */
	int			kdim_elem_key;	/* join key index (0 or 1) for SAGG_SRC_ELEM(slot=0) */
	int			kdim_attr_key;	/* join key index (0 or 1) for SAGG_SRC_ATTR, -1 if 1-key */
	int			kdim_req;		/* req[] index for kdim SAGG_SRC_ATTR join key, -1 if 1-key */
	uint32		kdim_row;		/* current 1-based matched kdim row (0 = unmatched LEFT JOIN) */
	uint32		kdim_pay_used;	/* bitmask of kdim payload cols gathered */
	SiftVec		kvec[SIFT_STAR_MAX_PAY];
	uint64	   *kvalid[SIFT_STAR_MAX_PAY];
	int			nreq;
	MapReqLeaf	req[SIFT_AGG_MAX_KEYS * 2 + 1];
	int			nattr;
	MapAttrKey	attr[SIFT_AGG_MAX_KEYS * 2 + 1];
	bool		month_shifted;
	bool		month_in_jexpr;
	SiftMonthUnit month_unit;
	int			month_derive_idx;
	int			month_jexpr_idx;
	int			month_date_slot;
	int			month_iv_pay;	/* >= 0 on rdim, -1: const_iv */
	Interval	month_const_iv;
	int64	   *shift_data;
	uint64	   *shift_valid;
	SiftVec		shift_vec;
	int			njexpr;
	MapJExpr	jexpr[SIFT_AGG_MAX_KEYS];
	int			key_jexpr[SIFT_AGG_MAX_KEYS];
	int			nresid;
	MapResidExpr resid[SIFT_AGG_MAX_KEYS];
	bool		resid_uses_elem0;
	bool		has_ldim_derive;
	bool		derive_on[SIFT_AGG_MAX_DERIVE];
} MapDimCtx;

typedef struct MapDimBind
{
	MapReqBind	req[SIFT_AGG_MAX_KEYS * 2 + 1];
	const SiftZone **req_zones;
	bool	   *req_zones_done;
} MapDimBind;

/* What the statement makes of the cubes of one part: the cube of the elements and where each dimension and aggregate is in it */
typedef struct MapBind
{
	bool		usable;
	bool		has_dist;
	bool		is_per_fact;
	const SiftPreaggPart *pp;
	struct SiftDerivedListPart *derived;
	SiftPreaggStored *stored;
	int			stored_idx;
	const SiftDerivedRecord *record;
	int			cube;
	int			nn_dim;
	int			nn_meas;
	SiftPreaggScopeBind scope;	/* common scope composition binding */
	int			key_dim;		/* dimension of #key (elem col 0), -1: none */
	int			cdim[SIFT_AGG_XELEM_COLS];	/* of each element column the statement reads as a dimension, the dimension of the cube */
	int		   *meas;			/* of each aggregate the measure of the cube it reads, MAP_ROWS_ONLY, MAP_ROWS_COUNT, MAP_DIST_ONLY, MAP_DIM_COUNT or MAP_BIN_COUNT */
	uint8	   *dist_mode;		/* DistSrc per aggregate */
	int		   *dist;			/* of each COUNT(DISTINCT) aggregate: cube dim, part phys leaf, or dist column (-1: none) */
	bool	   *dist_str;		/* whether dist[j] holds dictionary-coded strings */
	int		   *dist_nn_meas;	/* cube measure index whose count_nonnull > 0 gates COUNT(DISTINCT), or -1 */
	const SiftZone **dist_zones;
	bool	   *dist_zones_done;
	SiftPreaggPredBind pbind;
	SiftPreaggElemBind eb;
	MapDimBind	db;
	int			bcol;			/* the element column only FILTER clauses read that is the bin measure of the cube: each cell goes on as one cell a bin, -1: none */
	bool		bin_direct;		/* true: all FILTER/WHERE clauses compiled into bin_mask[] (no synthetic bin rows) */
	uint8		where_bin_mask;	/* 6-bit mask from elem_where when bin_direct (0x3F: none) */
	uint8	   *bin_mask;		/* [naggs]: 6-bit mask of bins (0..4 value bins, 5 NULL) when bin_direct */
	bool		enum_direct;	/* true: FILTER/WHERE/GROUP BY answered from SIFT_PCUBE_ELEM_ENUM */
	bool		enum_where;		/* true: elem_where equality answered from enum_where_hash */
	bool		enum_nn;		/* true: enum counts must use sift_pag_fact_enum_nn */
	int			enum_group_col;	/* element column grouped via SIFT_PCUBE_ELEM_ENUM, -1: none */
	const SiftPartDict *enum_dict;	/* dictionary for enum_group_col */
	uint64		enum_where_hash;/* sift_pag_enum_hash(const) when enum_where */
	uint64	   *enum_hash;		/* [naggs]: sift_pag_enum_hash(const) when enum_direct */
	SiftKeyDict dict[SIFT_PREAGG_MAX_DIMS];	/* of each dimension of strings */
	SiftKeyDict ddict[SIFT_PREAGG_MAX_DIST];	/* of each distinct column of strings */
	uint64		cd_att_bloom;
	const Bitmapset *cd_inputs;
} MapBind;

typedef struct MapStoredPartCache
{
	SiftPreaggStored *stored;
	MemoryContext cx;
	uint64		derived_gen;
	SiftDerivedRecord rec;
	MapBind		pb;
	bool		usable;
	bool		has_budget_rej;
	uint64		rej_part_nbytes;
	uint64		rej_wlen;
	double		rej_work;
	double		rej_time_frac;
	uint16		rej_bound_mask;
	bool		rej_all_blocks;
	bool		rej_has_dist;
	uint64		part_gen_cached;
	const SiftPart *part;
	struct SiftDerivedListPart *derived;
	SiftPreaggCellCounts *counts;
	int			rej_cube;
	uint64		row_elems_gen;
	double		row_elems;
} MapStoredPartCache;

struct SiftAggMapPreagg
{
	UnRun	   *u;
	bool		stored_granules;
	const SiftAggSpec *spec;
	uint64		dims;			/* bit c: element column c is a dimension the statement reads */
	uint64		fonly;			/* bit c: element column c is read by FILTER clauses alone (sift_agg_elem_filter_only) */
	SiftAggElemEval *eev;
	SiftAggElemEval *mapped_eev;
	uint64		mapped_eev_cols;
	SiftTwoExtPlan *list_ext;
	SiftDerivedListBindCtx list_bind;
	SiftMemTracker validation_mem;
	struct SiftDerivedListPart *cur_derived;
	bool		layout_mapped;
	AttrNumber	layout_outputs[2];
	int			nn_col;
	bool		has_count_rows;
	uint64		rows_tag;
	int			range_dim;
	int			range_leaf;
	int			month_key_idx;
	int			month_leaf;
	SiftPreaggFilterDim fdims[SIFT_STAR_MAX_DIMS];
	int			nfdims;
	int64		cal_stride;
	Oid			cal_typid;
	bool		cal_date_source;
	bool		use_vq_cells;
	bool		use_month_cells;
	bool		has_const_month;
	int64		const_month;
	bool		has_period_row;
	uint32		period_row;
	uint32		scope_mult;		/* multiplicity of current cell from scope_weights (default 1) */
	int			rpay[SIFT_AGG_MAX_KEYS];	/* -1: element/derived key, >= 0: range_dim payload col */
	int			dist_rpay[SIFT_AGG_MAX_KEYS];	/* rpay masked by common_mask across grouping sets */
	SiftVec		rvec[SIFT_AGG_MAX_KEYS];
	uint64	   *rvalid[SIFT_AGG_MAX_KEYS];
	SiftVec   **keyvec;
	SiftVec   **argvec;
	SiftPredSet *psets;
	uint32	   *match_rows;
	uint32		match_cap;
	SiftVec		ev[SIFT_AGG_XELEM_COLS];	/* the element columns of a batch of cells */
	SiftVec		dv;				/* the values of one COUNT(DISTINCT) aggregate of a batch of cells */
	int64	   *dvals;
	int		   *dist_aggs;
	bool	   *dist_seen;
	uint32		dvals_cap;
	uint64		keep[SIFT_VEC_WORDS + 1];
	AggAcc	   *acc;
	MemoryContext pcx;			/* what the part in hand is bound to */
	MemoryContext bcx;
	MemoryContext payload_cx;
	MemoryContext gcx;			/* what a granule reads */
	uint64		part_gen;
	bool		part_bound;
	bool		part_exc_loaded;
	const SiftZone *zone_cache[2];
	int			zone_cache_leaf[2];
	bool		zone_cache_loaded[2];
	bool		bound;
	bool		emb_checked;
	bool		emb_unusable;
	bool		preds_checked;
	uint64 dict_gen;
	SiftDerivedRecord bound_record;
	SiftPreaggBindLayout layout;
	SiftPreaggPredBind part_preds;
	MapBind		pb;
	MapStoredPartCache *part_cache;
	int			part_cache_n;
	MapStoredPartCache *cur_cache;
	uint64		members_read;	/* members and parent rows of the whole granules this scan decoded */
	uint64		member_rows_read;	/* the rows of those granules */
	List       *stored;
	List       *lazy_stored;
	uint64		stored_rejected_mask;
	uint64		part_rejected_mask;
	bool		permanent_no_cube;
	bool		part_no_cube;
	MapDimCtx	dim_ctx;
	bool		req_const_null[SIFT_AGG_MAX_KEYS * 2 + 1];
	int64		req_const_val[SIFT_AGG_MAX_KEYS * 2 + 1];
	int64		span_lo[SIFT_PREAGG_VQUAL_MAX_SPANS];
	int64		span_hi[SIFT_PREAGG_VQUAL_MAX_SPANS];
	SiftPreaggMisses misses;
};

/* map_preagg_dim.c */
extern SiftAggPgExpr *sift_agg_map_dim_open_rcol_expr(SiftAggMapPreagg *m, Expr *e, List *vars,
													  uint8 *src_kind, int *pay, int *nin_out,
													  bool *uses_elem0, SiftAggPgExpr ***cache_slot,
													  int ncache, int idx, bool *owned_out);

extern bool sift_agg_map_month_start_of_cell(const SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int32 *d0_out, bool *ok_out);

#endif	/* SIFT_COL_F2_AGG_TWO_PREAGG_INT_H */
