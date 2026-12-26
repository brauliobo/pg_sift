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
extern bool sift_agg_preagg_compile_qual(const Node *clause, SiftPreaggQual *q, int *nleaves);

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

extern const char *sift_agg_preagg_live(SiftAggPreagg *pa, const SiftF2GranOffer *o, const SiftDvGran *baseline,
									 const SiftColDeltaGranMap *prior_patch, SiftPreaggGran *gran, uint32 base_cells,
									 uint32 *work_cap, SiftDeltaStats *cost);

/* Every column the clauses of spec read is a plain column a cube may hold */
extern bool sift_agg_preagg_fcols_cubeable(const SiftAggSpec *spec);
/* n cells into the groups of g, using per-measure provenance from pb */
extern void sift_agg_preagg_cells_to(SiftAggGroup *g, SiftPreaggFcols *f, const PartBind *pb, SiftVec *const *keys, const AggAcc *acc, uint16 n);
/* The keys of v (the keys of cells) binned into out, which v then reads */
extern void sift_agg_preagg_merge_cells(SiftAggPreagg *pa, const PartBind *pb, const SiftPreaggGran *gran, const int *cells, int ncells, const AggAcc *acc);

#endif
