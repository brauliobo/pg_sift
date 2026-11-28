/*
 * agg/plan/key_push.h - the keys of a filtered table joined to a grouped sub-select, looked up in that sub-select before its groups are made (agg/plan/key_push.c)
 */
#ifndef SIFT_AGG_PLAN_KEY_PUSH_H
#define SIFT_AGG_PLAN_KEY_PUSH_H

#include "nodes/parsenodes.h"

/* whether a grouped sub-select of the inner joins of q is joined on a group key to a table of keys filtered by constants; apply: it asks for those keys (`key IN (SELECT ..)`) */
extern bool sift_agg_key_push(Query *q, bool apply);

#endif							/* SIFT_AGG_PLAN_KEY_PUSH_H */
