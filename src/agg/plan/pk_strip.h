/*
 * agg/plan/pk_strip.h - 1:1 FK-verified PK entity-table stripping (agg/plan/pk_strip.c).
 */
#ifndef SIFT_AGG_PLAN_PK_STRIP_H
#define SIFT_AGG_PLAN_PK_STRIP_H

#include "nodes/parsenodes.h"

/*
 * Strips pass-through inner-joined PK/UNIQUE entity tables whose only referenced column is the bridged join key,
 * proven via validated non-deferrable pg_constraint FK + PK/UNIQUE constraints with matching opclass and collation.
 * Returns whether any table can be (apply=false) or was (apply=true) stripped.
 */
extern bool sift_agg_pk_strip(Query *q, bool apply);

#endif							/* SIFT_AGG_PLAN_PK_STRIP_H */
