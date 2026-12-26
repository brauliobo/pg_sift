#ifndef SIFT_F2_PROJ_PLAN_AM_H
#define SIFT_F2_PROJ_PLAN_AM_H

#include "commands/explain.h"
#include "nodes/pathnodes.h"

#include "col/f2/agg/proj/ctx.h"
#include "col/f2/derived/proj.h"

extern void sift_agg_proj_am_explain(Relation index, ExplainState *es, int used);

#endif
