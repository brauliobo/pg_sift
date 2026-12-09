/*
 * col/f2/agg/proj/ctx.h - what both executors of the projections (col/f2/agg/proj/exec.h for the aggregates, col/f2/agg/proj/sort_exec.h for the rows) know before they read a part: the ready projections of one kind
 * that have a definition that still fits, the base parts of the relation, which of them each projection stands for under the snapshot, and the choice among the sources by cost. A projection
 * need not stand for every base part: the parts it does not stand for (a part written since, a part with a deletion vector it cannot take rows away for, a partition with deletes pending) and the
 * slabs are read from the relation as any scan does.
 */
#ifndef SIFT_COL_F2_AGG_PROJ_CTX_H
#define SIFT_COL_F2_AGG_PROJ_CTX_H

#include "col/f2/agg/proj/proj.h"
#include "col/f2/agg/proj/host.h"
#include "col/f2/meta.h"

typedef struct SiftAggProjSource
{
	Relation    rel;
	const SiftManifestProjRef *ref;
	const SiftProjDef *def;
	SiftProjParts parts;
	uint64      att_bloom;
	SiftProjPartServe *serve;	/* for each base part */
	int			nserved;
} SiftAggProjSource;

typedef struct SiftAggProjCtx
{
	const SiftAggProjHost *h;
	SiftProjColumns cols;
	const SiftPlanSnapshot *plan;	/* the one version of the manifest every read of the statement is of: the base parts, the projection directory's refs, the rest of the relation */
	SiftColMetaPageData meta;	/* of that version */
	SiftAggBaseParts base;
	SiftAggProjSource *src;
	int			nsrc;
} SiftAggProjCtx;

/*
 * The sources of the kind that stand for at least one base part; false when there are none. The stage is flushed first (never on a standby, which has none), then the plan and the
 * metapage are read until they are of one version: from there on a commit of any other backend cannot change what the statement reads, so nothing has to be checked after the scan.
 */
extern bool sift_agg_proj_ctx_open(SiftAggProjCtx *c, const SiftAggProjHost *h, SiftProjKind kind);
/* Read-only variant for the planner: skips stage/slab flushing and inspects current manifest metadata */
extern bool sift_agg_proj_ctx_open_ro(SiftAggProjCtx *c, const SiftAggProjHost *h, SiftProjKind kind);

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
