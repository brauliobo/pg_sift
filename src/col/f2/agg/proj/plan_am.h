#ifndef SIFT_F2_PROJ_PLAN_AM_H
#define SIFT_F2_PROJ_PLAN_AM_H

#include "commands/explain.h"
#include "nodes/pathnodes.h"

#include "col/f2/agg/proj/ctx.h"
#include "col/f2/derived/proj.h"

extern bool sift_agg_proj_legacy_pick(const SiftAggProjHost *host, const SiftProjColumns *cols,
									 const SiftAggProjQuery *q, char *name, double all, double *rest);
extern IndexOptInfo *sift_agg_proj_am_base_index(const RelOptInfo *rel, Relation heap, Relation base);
extern List *sift_agg_proj_am_indexes(const RelOptInfo *rel);
extern bool sift_agg_proj_am_pick(Relation index, const SiftDerivedBase *base, const SiftProjColumns *cols, SiftProjSpec *spec, double all, double *rest);
extern bool sift_agg_proj_am_source(SiftAggProjCtx *ctx, SiftAggProjSource *source);

extern void sift_agg_proj_am_explain(Relation index, ExplainState *es, int used);

#endif
