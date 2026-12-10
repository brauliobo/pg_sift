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

/*
 * The sources of h->derived that stand for at least one base part; false when there are none.
 */
extern bool sift_agg_proj_ctx_open(SiftAggProjCtx *c, const SiftAggProjHost *h);
/* Read-only variant for the planner: skips stage/slab flushing */
extern bool sift_agg_proj_ctx_open_ro(SiftAggProjCtx *c, const SiftAggProjHost *h);

/* The cheapest source for the query: ch->cand indexes c->src, -1 for the relation */
extern SiftAggProjChoice sift_agg_proj_ctx_choose(const SiftAggProjCtx *c, const SiftAggProjQuery *q);

/* The rows and the on-disk bytes the source leaves to the relation: the base parts it does not stand for, the L0 slabs and the stage */
extern void sift_agg_proj_rest_size(const SiftAggProjCtx *c, const SiftAggProjSource *s, double *rows, double *bytes);

/* Planner: the rows a scan by the sort projection of the name reads from the relation, by the manifest as it is now under the snapshot of the statement (h.snap is set here: a PREPARE
 * plans with no active snapshot); all when the projection stands for no part */
extern double sift_agg_proj_plan_rest_rows(SiftAggProjHost h, const char *name, double all);

/* The projection part a link names; the part must be there */
extern const SiftPartDesc *sift_agg_proj_part_of(const SiftAggProjSource *s, uint64 gen);

/* The generations of the base parts the source stands for, ascending */
extern uint64 *sift_agg_proj_served_gens(const SiftAggProjCtx *c, const SiftAggProjSource *s, int *n);

/* The predicate of the statement as the choice sees it */
extern SiftAggProjPred sift_agg_proj_query_pred(const SiftProjPred *p);

#endif							/* SIFT_COL_F2_AGG_PROJ_CTX_H */
