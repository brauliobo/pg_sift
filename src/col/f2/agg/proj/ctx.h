/*
 * col/f2/agg/proj/ctx.h - what the executor of a sorted projection (col/f2/agg/proj/sort_exec.h) knows before it reads a part: the ready derived projection index, the base parts of the
 * relation, which of them the projection stands for under the snapshot, and the choice among the sources by cost.
 */
#ifndef SIFT_COL_F2_AGG_PROJ_CTX_H
#define SIFT_COL_F2_AGG_PROJ_CTX_H

#include "col/f2/agg/proj/proj.h"
#include "col/f2/agg/proj/host.h"

typedef struct SiftAggProjSource
{
	Relation    rel;
	char        name[SIFT_PROJ_NAME_LEN];
	SiftProjSpec spec;
	SiftProjParts parts;
	uint64      att_bloom;
	uint64      key_bloom;
	SiftProjPartServe *serve;	/* for each base part */
	int			nserved;
} SiftAggProjSource;

typedef struct SiftAggProjCtx
{
	const SiftAggProjHost *h;
	SiftProjColumns cols;
	const SiftPlanSnapshot *plan;
	SiftAggBaseParts base;
	SiftAggProjSource *src;
	int			nsrc;
} SiftAggProjCtx;

/* The cheapest source for the query: ch->cand indexes c->src, -1 for the relation */
extern SiftAggProjChoice sift_agg_proj_ctx_choose(const SiftAggProjCtx *c, const SiftAggProjQuery *q);

/* The generations of the base parts the source stands for, ascending */
extern uint64 *sift_agg_proj_served_gens(const SiftAggProjCtx *c, const SiftAggProjSource *s, int *n);

#endif							/* SIFT_COL_F2_AGG_PROJ_CTX_H */
