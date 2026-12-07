/*
 * col/f2/agg/preagg_internal.h - shared row and map cube bindings.
 */
#ifndef SIFT_COL_F2_AGG_PREAGG_INTERNAL_H
#define SIFT_COL_F2_AGG_PREAGG_INTERNAL_H

#include "agg/cube.h"
#include "agg/group/int.h"
#include "col/f2/agg/preagg.h"
#include "col/f2/preagg/delta.h"

typedef enum AggSrc
{
	ASRC_ROWS,					/* count(*) */
	ASRC_MEAS,					/* a measure of the cube */
	ASRC_DIM,					/* count(dimension): the rows whose dimension is not NULL */
	ASRC_DIST,					/* count(DISTINCT col): the set of the cube */
	ASRC_DIM_DIST,				/* count(DISTINCT dimension): the key of each cell */
	ASRC_NONE					/* GROUPING(..): the set a group is of tells it, not the cells */
} AggSrc;

typedef struct AggBind
{
	AggSrc		src;
	int			idx;
	int			leaf;			/* the column of the part the aggregate reads, -1 for count(*) */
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
} SiftPreaggQual;

/* What the statement makes of the cubes of one part: the cube that holds it and where each key, aggregate and predicate is in it */
typedef struct PartBind
{
	uint64		gen;
	bool		bound;
	bool		usable;
	const SiftPreaggPart *pp;
	int			cube;
	int			key_dim[SIFT_AGG_MAX_KEYS];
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
	const SiftVariantExcSummary *exc;
	int			nexc;
} PartBind;

extern bool sift_agg_preagg_row_dim(const SiftColDef *d);
extern bool sift_agg_preagg_path_count(const SiftAggCol *arg, const SiftColDef *d);
extern bool sift_agg_preagg_compile_qual(const Node *clause, SiftPreaggQual *q, int *nleaves);
extern int sift_agg_preagg_bind_preds(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, PartBind *pb);
extern bool sift_agg_preagg_preds_answerable(const PartBind *pb, const SiftF2GranOffer *o);
extern bool sift_agg_preagg_quals_exact(const PartBind *pb, const SiftF2GranOffer *o, const SiftGranuleHeader **hdr);
extern bool sift_agg_preagg_quals_patched(const PartBind *pb, const SiftF2GranOffer *o);
extern bool sift_agg_preagg_leaf_exact(const PartBind *pb, const SiftF2GranOffer *o, int leaf, const SiftGranuleHeader **hdr);
extern bool sift_agg_preagg_bind_map(const SiftAggSpec *spec, const int *agg_leaf, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, PartBind *pb);
extern bool sift_agg_preagg_fold_map(SiftAggPreagg *pa, const SiftAggSpec *spec, const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggGran *gran);
extern bool sift_agg_preagg_cell_passes(const PartBind *pb, const SiftPreaggCubeDesc *cd, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp);
/* preagg_filter.c: the vectors of the columns of the FILTER clauses for a batch of cells, NULL for a statement with no FILTER */
typedef struct SiftPreaggFcols SiftPreaggFcols;

/* Every column the clauses of spec read is a plain column a cube may hold */
extern bool sift_agg_preagg_fcols_cubeable(const SiftAggSpec *spec);
extern SiftPreaggFcols *sift_agg_preagg_fcols_begin(const SiftAggSpec *spec);
/* Each column the clauses read is a dimension of the cube, into fcol_dim_of; false when one is not */
extern bool sift_agg_preagg_fcols_bind(const SiftAggSpec *spec, const int *first, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, int *fcol_dim_of);
extern void sift_agg_preagg_fcols_reset(SiftPreaggFcols *f, const PartBind *pb);
/* The keys of the cell grp as row r of the vectors */
extern void sift_agg_preagg_fcols_put(SiftPreaggFcols *f, const PartBind *pb, const SiftPreaggGroupHdr *grp, int r);
/* n cells into the groups of g, whose FILTER clauses take the cells their columns pass */
extern void sift_agg_preagg_cells_to(SiftAggGroup *g, SiftPreaggFcols *f, SiftVec *const *keys, const AggAcc *acc, uint16 n);
/* n distinct values of aggregate agg, each of the cell of its row, into the groups of g */
extern void sift_agg_preagg_dist_to(SiftAggGroup *g, SiftPreaggFcols *f, int agg, SiftVec *const *keys, SiftVec *v, uint16 n);
/* The keys of v (the keys of cells) binned into out, which v then reads */
extern void sift_agg_preagg_bin_key(const SiftAggBin *bin, SiftVec *v, int64 *out);
extern void sift_agg_preagg_merge_cells(SiftAggPreagg *pa, const PartBind *pb, const SiftPreaggGran *gran, const int *cells, int ncells, const AggAcc *acc);

#endif
