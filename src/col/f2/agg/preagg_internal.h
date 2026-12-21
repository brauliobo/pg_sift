/*
 * col/f2/agg/preagg_internal.h - shared row and map cube bindings.
 */
#ifndef SIFT_COL_F2_AGG_PREAGG_INTERNAL_H
#define SIFT_COL_F2_AGG_PREAGG_INTERNAL_H

#include "agg/cube.h"
#include "agg/group/int.h"
#include "agg/scope/scope.h"
#include "agg/star/run.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/agg/preagg_scope.h"
#include "col/f2/agg/preagg_source.h"
#include "col/f2/preagg/cond_stream.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/family_meta.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/v2_soa.h"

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
extern bool sift_agg_preagg_row_dim(const SiftColDef *d);
extern bool sift_agg_preagg_path_count(const SiftAggCol *arg, const SiftColDef *d);
extern bool sift_agg_preagg_compile_qual(const Node *clause, SiftPreaggQual *q, int *nleaves);
extern bool sift_agg_preagg_time_bound_qual(const Node *clause, SiftPreaggQual *q, int *nleaves);
extern int sift_agg_preagg_bind_preds(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, PartBind *pb);
extern bool sift_agg_preagg_preds_answerable(const PartBind *pb, const SiftF2GranOffer *o);
extern bool sift_agg_preagg_quals_exact(const PartBind *pb, const SiftF2GranOffer *o, const SiftGranuleHeader **hdr);
extern bool sift_agg_preagg_quals_safe(const PartBind *pb, const SiftF2GranOffer *o);
extern bool sift_agg_preagg_quals_patched(const PartBind *pb, const SiftF2GranOffer *o);
extern bool sift_agg_preagg_patch_answerable(const SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o);
extern bool sift_agg_preagg_repatch_cells(const SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o, SiftPreaggGran *gran, const uint16 *dead, int ndead);
extern bool sift_agg_preagg_leaf_exact(const PartBind *pb, const SiftF2GranOffer *o, int leaf, const SiftGranuleHeader **hdr);
extern bool sift_agg_preagg_bind_map(const SiftAggSpec *spec, const int *agg_leaf, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, PartBind *pb);
extern bool sift_agg_preagg_fold_map(SiftAggPreagg *pa, const SiftAggSpec *spec, const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggGran *gran);
extern bool sift_agg_preagg_cell_passes(const PartBind *pb, const SiftPreaggCubeDesc *cd, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp);
extern void sift_agg_preagg_build_read_spec(const SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o,
											bool allow_soa_only, SiftPreaggReadSpec *spec);
extern bool sift_agg_preagg_fold_soa(SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o,
									 const SiftPreaggSoaGran *soa);

static inline uint32
sift_agg_preagg_scope_cell_weight(const SiftScopeWeights *w, const SiftPreaggCubeDesc *cd,
								  const SiftKeyDict *dicts, int scope_dim, const SiftPreaggGroupHdr *grp)
{
	if (w == NULL)
		return 1;
	if (scope_dim < 0 || ((grp->dim_null_mask >> scope_dim) & 1))
		return 0;
	if (cd->dim_kind[scope_dim] == SIFT_PDIM_DICT32)
	{
		const SiftGranuleDict *d = &dicts[scope_dim].d;
		const uint32 code = sift_granule_dict_code(grp->keys[scope_dim], d);

		return sift_agg_scope_weight_str(w, d->bytes + d->off[code], (int) (d->off[code + 1] - d->off[code]));
	}
	return sift_agg_scope_weight_i64(w, grp->keys[scope_dim]);
}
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

extern bool sift_agg_preagg_bind_part(SiftAggPreagg *pa, const SiftF2GranOffer *offer, const SiftDerivedRecord *record);
extern void sift_agg_preagg_tighten_bound(SiftPreaggReadSpec *spec, int d, bool uns, bool require_nonnull,
										  bool set_lo, int64 lo, bool set_hi, int64 hi);
extern bool sift_agg_preagg_fold_cells(SiftAggPreagg *pa, const PartBind *bind, const SiftF2GranOffer *offer, const SiftPreaggGran *gran);
extern bool sift_agg_preagg_granule_visible(const SiftAggPreagg *pa, const SiftF2GranOffer *offer);
extern const char *sift_agg_preagg_live(SiftAggPreagg *pa, const SiftF2GranOffer *o, const SiftDvGran *baseline,
									 const SiftColDeltaGranMap *prior_patch, SiftPreaggGran *gran, uint32 base_cells,
									 uint32 *work_cap, SiftDeltaStats *cost);
extern bool sift_agg_preagg_try_stored(SiftAggPreagg *pa, const SiftF2GranOffer *offer);
extern void sift_agg_preagg_close_stored(SiftAggPreagg *pa);

/* Every column the clauses of spec read is a plain column a cube may hold */
extern bool sift_agg_preagg_fcols_cubeable(const SiftAggSpec *spec);
extern SiftPreaggFcols *sift_agg_preagg_fcols_begin(const SiftAggSpec *spec);
/* Bind only the fcols read by 1-based FILTER clause fclause into fcol_dim_of; false when one is not a cube/star dim */
extern bool sift_agg_preagg_fcols_bind_clause(const SiftPreaggFcols *f, const int *first, const SiftF2GranOffer *o,
											  const SiftPreaggCubeDesc *cd, int fclause, int *fcol_dim_of);
/* True when 1-based FILTER clause fclause has a zone-testable conjunct or complete OR group */
extern bool sift_agg_preagg_clause_zone_provable(const SiftPreaggFcols *f, const int *first,
												 const SiftColSchema *schema, int fclause);
/* Bind a FILTER (WHERE ...) aggregate to a stored conditional stream when one matches */
extern bool sift_agg_preagg_bind_cond_agg(const SiftAggPreagg *pa, const SiftF2GranOffer *o,
										  const PartBind *pb, int j, AggBind *out);
/* Resolve per-measure FILTER provenance for aggregate j into pb; false when the cube cannot answer aggregate j */
extern bool sift_agg_preagg_bind_agg_filter(const SiftAggPreagg *pa, const SiftF2GranOffer *o,
											const SiftPreaggCubeDesc *cd, PartBind *pb, int j,
											bool bound, bool allow_residual);
/* True when every residual FILTER clause in pb->residual_fclause_mask is zone-proven Z_NONE on granule o */
extern bool sift_agg_preagg_residual_empty(const SiftAggPreagg *pa, const PartBind *pb, const SiftF2GranOffer *o);
/* Fraction of sampled granules in base where at least one residual FILTER clause is not zone-proven Z_NONE */
extern double sift_agg_preagg_residual_frac(const SiftAggPreagg *pa, Relation heap, Relation base,
											const struct SiftF2Store *store, uint64 residual_fclause_mask);
extern void sift_agg_preagg_fcols_reset(SiftPreaggFcols *f, const PartBind *pb);
/* The keys of the cell grp as row r of the vectors */
extern void sift_agg_preagg_fcols_put(SiftPreaggFcols *f, const PartBind *pb, const SiftPreaggGroupHdr *grp, int r);
extern void sift_agg_preagg_fcols_gather_star(SiftPreaggFcols *f, const PartBind *pb,
											  const SiftStarDim *const *dims,
											  const uint32 (*dim_rows)[SIFT_VEC_LEN], uint16 n);
/* n cells into the groups of g, using per-measure provenance from pb */
extern void sift_agg_preagg_cells_to(SiftAggGroup *g, SiftPreaggFcols *f, const PartBind *pb, SiftVec *const *keys, const AggAcc *acc, uint16 n);
/* n distinct values of aggregate agg, each of the cell of its row, into the groups of g */
extern void sift_agg_preagg_dist_to(SiftAggGroup *g, SiftPreaggFcols *f, const PartBind *pb, int agg, SiftVec *const *keys, SiftVec *v, uint16 n);
/* The keys of v (the keys of cells) binned into out, which v then reads */
extern void sift_agg_preagg_bin_key(const SiftAggBin *bin, bool truncated, bool out_date, SiftVec *v, int64 *out);
extern void sift_agg_preagg_merge_cells(SiftAggPreagg *pa, const PartBind *pb, const SiftPreaggGran *gran, const int *cells, int ncells, const AggAcc *acc);
extern int	sift_agg_preagg_qual_col(const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggQual *q);

#endif
