/*
 * col/f2/agg/map_preagg_int.h - internal state and dimension/lookup/shifted-month helpers shared between map_preagg.c and map_preagg_dim.c.
 */
#ifndef SIFT_COL_F2_AGG_MAP_PREAGG_INT_H
#define SIFT_COL_F2_AGG_MAP_PREAGG_INT_H

#include "agg/filter/pg.h"
#include "agg/group/int.h"
#include "agg/scope/scope.h"
#include "agg/unnest/cells.h"
#include "col/f2/agg/map_preagg.h"
#include "col/f2/agg/preagg_internal.h"
#include "col/f2/agg/preagg_scope.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/agg/preagg_dist.h"
#include "col/f2/agg/preagg_elem.h"
#include "col/f2/agg/two_preagg_derived.h"
#include "col/f2/agg/unnest/int.h"
#include "col/f2/preagg/cell_counts.h"
#include "col/f2/pred/pred.h"

#define MAP_ROWS_ONLY	(-1)
#define MAP_DIST_ONLY	(-100)	/* COUNT(DISTINCT): folded separately via SiftPreaggDistRef */
#define MAP_ROWS_COUNT	(-101)	/* SAGG_COUNT_ROWS: COUNT(DISTINCT pk) on injective map keys */
#define MAP_BIN_COUNT	SIFT_PREAGG_MAX_MEAS	/* the count of the elements whose value of the bin measure is not NULL */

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

typedef enum MapJExprSrc
{
	MJ_SRC_ATTR = 0,			/* em->out[pay[c]] */
	MJ_SRC_LDIM,				/* &dc->lvec[pay[c]] */
	MJ_SRC_KDIM,				/* &dc->kvec[pay[c]] */
	MJ_SRC_ELEM0				/* &m->ev[0] */
} MapJExprSrc;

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

typedef struct MapCellPlan
{
	uint32	   *cells, *mult, *ldim_first, *moff, *mrows;
	uint32		ncells;
	uint64		reserved;
} MapCellPlan;

typedef struct MapCombineSpan
{
	MapBind		pb;
	SiftDerivedRecord record;
	SiftPreaggGran gran;
	MapCellPlan	plan;
	uint32	   *match_rows;
	uint32		nmatch;
	bool		has_record;
	bool		pruned;
	bool		need_live;
	bool		whole;
	bool		done;
	bool		has_plan;
	bool		use_vq_cells;
	bool		use_month_cells;
	bool		has_const_month;
	int64		const_month;
} MapCombineSpan;

/* map_preagg_dim.c */
extern SiftAggPgExpr *sift_agg_map_dim_open_rcol_expr(SiftAggMapPreagg *m, Expr *e, List *vars,
													  uint8 *src_kind, int *pay, int *nin_out,
													  bool *uses_elem0, SiftAggPgExpr ***cache_slot,
													  int ncache, int idx, bool *owned_out);

typedef uint32 (*MapFoldCellFn) (SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp,
								 uint32 cmatch, uint32 n);

extern bool sift_agg_map_month_start_of_cell(const SiftAggMapPreagg *m, const SiftPreaggCubeDesc *cd, const SiftPreaggGroupHdr *grp, int32 *d0_out, bool *ok_out);

#endif							/* SIFT_COL_F2_AGG_MAP_PREAGG_INT_H */
