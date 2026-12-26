/*
 * col/f2/agg/two_preagg_int.h - shared state and spine/companion/dim helpers between two_preagg.c and two_preagg_spine.c.
 */
#ifndef SIFT_COL_F2_AGG_TWO_PREAGG_INT_H
#define SIFT_COL_F2_AGG_TWO_PREAGG_INT_H

#include "postgres.h"

#include "agg/group/int.h"
#include "agg/star/star.h"
#include "agg/unnest/cells.h"
#include "nodes/nodeFuncs.h"
#include "port/pg_bitutils.h"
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

typedef struct TwoSharedSel
{
	uint32		refs;
	uint32		ncells;
	uint32		nsel;
	bool	   *pass;
	uint32	   *sel;
} TwoSharedSel;

typedef struct TwoSharedComp
{
	uint32		refs;
	SiftPreaggGran gran;
	TwoCompIndex ix;
} TwoSharedComp;

typedef struct TwoSharedDim
{
	uint32		refs;
	uint32		ncells;
	bool		ok;
	TwoKeyValue *vals;
	uint8	   *valid;
} TwoSharedDim;

typedef struct TwoSharedDist
{
	uint32		refs;
	uint32		ncells;
	TwoDistSet *sets;
	int64	   *values;
} TwoSharedDist;

static inline void
two_shared_sel_ref(TwoSharedSel *s)
{
	if (s != NULL)
		s->refs++;
}

static inline void
two_pfree_pair(void *a, void *b, void *obj)
{
	if (a != NULL)
		pfree(a);
	if (b != NULL)
		pfree(b);
	pfree(obj);
}

static inline uint64
two_bin_count_sum(const SiftPreaggBins *bins, uint8 mask, uint64 fcnt)
{
	uint64		sum = 0,
				tot = 0;

	for (int b = 0; b < SIFT_PAG_NBINS; b++)
	{
		tot += bins->n[b];
		if ((mask >> b) & 1)
			sum += bins->n[b];
	}
	if (mask & 32)
		sum += fcnt - tot;
	return sum;
}

static inline void
two_shared_sel_unref(TwoSharedSel *s)
{
	if (s != NULL && --s->refs == 0)
		two_pfree_pair(s->pass, s->sel, s);
}

static inline void
two_shared_comp_ref(TwoSharedComp *c)
{
	if (c != NULL)
		c->refs++;
}

static inline void
two_shared_comp_unref(TwoSharedComp *c)
{
	if (c != NULL && --c->refs == 0)
	{
		sift_preagg_span_unref(c->gran.span);
		if (c->ix.slots != NULL)
			pfree(c->ix.slots);
		pfree(c);
	}
}

static inline void
two_shared_dim_ref(TwoSharedDim *d)
{
	if (d != NULL)
		d->refs++;
}

static inline void
two_shared_dim_unref(TwoSharedDim *d)
{
	if (d != NULL && --d->refs == 0)
		two_pfree_pair(d->vals, d->valid, d);
}

static inline void
two_shared_dist_ref(TwoSharedDist *d)
{
	if (d != NULL)
		d->refs++;
}

static inline void
two_shared_dist_unref(TwoSharedDist *d)
{
	if (d != NULL && --d->refs == 0)
		two_pfree_pair(d->sets, d->values, d);
}

typedef struct TwoFoldGran
{
	MemoryContext cx;
	TwoPartBind bind;
	TwoCompIndex comp;
	TwoSharedComp *shared_comp;
	TwoSharedSel *shared_sel;
	SiftPreaggGran gran;
	SiftGranuleDesc gd;
	uint32		g;
	uint32		nmatch;
	uint32	   *matches;
	bool		use_month_cells;
	bool		has_const_month;
	int64		const_month;
	bool	   *pass;
	uint32	   *sel;
	uint32		nsel;
	uint64	   *null_sub_zero_mask;
	bool		reduced;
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
	TwoSharedDim *shared_dim[SIFT_AGG_MAX_KEYS];
	TwoDistSet *sets;
	int64	   *values;
	int			nsets;
	int8		set_slot[SIFT_PREAGG_MAX_DIST][TWO_DIST_BINS];
	TwoDistInput input[SIFT_PREAGG_MAX_DIST * TWO_DIST_BINS];
	TwoSharedDist *shared_dist[SIFT_PREAGG_MAX_DIST * TWO_DIST_BINS];
} TwoFoldGran;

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

static inline uint64
two_preagg_cell_fcnt(const SiftPreaggCubeDesc *cd, const TwoPartBind *pb, const SiftPreaggGroupHdr *grp)
{
	if (pb->nn_meas >= 0)
		return (pb->is_list ? sift_pag_fact_meas(cd, grp, pb->nn_meas)
							: sift_pag_measure(cd, grp, pb->nn_meas))->count_nonnull;
	if (pb->is_list && !(cd->flags & SIFT_PCUBE_PER_FACT))
		return grp->row_count;
	return pb->is_list ? *sift_pag_fact_count(cd, grp) : grp->row_count;
}

extern SiftVec two_preagg_scratch_vec(SiftVecType type);
extern void two_preagg_alloc_key_vec(TwoPreaggCtx *ctx, int i, Oid typid);
extern bool two_preagg_spine_init(TwoPreaggCtx *ctx);
extern void two_preagg_spine_close(TwoPreaggCtx *ctx);
extern void two_preagg_batch_flush(void *arg);
extern bool two_preagg_try_granule(void *arg, const SiftF2GranOffer *o);
extern void two_preagg_const_keys(TwoPreaggCtx *ctx);
extern struct TwoGranSet *two_preagg_gran_set_new(MemoryContext cx);

static inline bool
two_part_bind_worse(const TwoPartBind *a, const TwoPartBind *b)
{
	return a->cov_miss > b->cov_miss || (a->cov_miss == b->cov_miss && a->score >= b->score);
}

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

typedef struct TwoSlabArmMap
{
	int		   *col_idx;
	int		   *mask_idx;
	SiftVec	   *col;
	SiftVexprMaskIn *masks;
} TwoSlabArmMap;

#endif							/* SIFT_COL_F2_AGG_TWO_PREAGG_INT_H */
