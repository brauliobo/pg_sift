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
	ASRC_DIM_DIST				/* count(DISTINCT dimension): the key of each cell */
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

typedef struct SiftPreaggQual
{
	SiftColPred pred;
	SiftColValue val;
	Oid			type;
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
	int		   *qual_dim;
	const SiftPreaggQual *quals;
	int			nquals;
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
extern bool sift_agg_preagg_compile_qual(const Node *clause, SiftPreaggQual *q);
extern int sift_agg_preagg_bind_preds(const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, PartBind *pb);
extern bool sift_agg_preagg_preds_answerable(const PartBind *pb, const SiftF2GranOffer *o);
extern bool sift_agg_preagg_leaf_exact(const PartBind *pb, const SiftF2GranOffer *o, int leaf, const SiftGranuleHeader **hdr);
extern bool sift_agg_preagg_bind_map(const SiftAggSpec *spec, const int *agg_leaf, const SiftF2GranOffer *o, const SiftPreaggCubeDesc *cd, PartBind *pb);
extern bool sift_agg_preagg_fold_map(SiftAggPreagg *pa, const SiftAggSpec *spec, const PartBind *pb, const SiftF2GranOffer *o, const SiftPreaggGran *gran);
extern bool sift_agg_preagg_cell_passes(const PartBind *pb, const SiftPreaggCubeDesc *cd, const SiftF2GranOffer *o, const SiftPreaggGroupHdr *grp);
extern void sift_agg_preagg_merge_cells(SiftAggPreagg *pa, const PartBind *pb, const SiftPreaggGran *gran, const int *cells, int ncells, const AggAcc *acc);

#endif
