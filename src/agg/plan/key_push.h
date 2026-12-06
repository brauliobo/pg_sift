/*
 * agg/plan/key_push.h - the keys of a filtered table joined to a grouped sub-select, looked up in that sub-select before its groups are made (agg/plan/key_push.c)
 */
#ifndef SIFT_AGG_PLAN_KEY_PUSH_H
#define SIFT_AGG_PLAN_KEY_PUSH_H

#include "nodes/parsenodes.h"

/* whether a grouped sub-select of the inner joins of q is joined on a group key to a table of keys filtered by constants; apply: it asks for those keys (`key IN (SELECT ..)`) */
extern bool sift_agg_key_push(Query *q, bool apply);

/* `key = ANY (SELECT d.col FROM d WHERE dconds)` for a sub-select of q: d is entry d of q (dv its column, eq the equality of dv and key), dconds its conditions */
extern SubLink *sift_agg_key_sublink(Query *q, RangeTblEntry *drte, Index d, Var *dv, Node *key, OpExpr *eq, List *dconds);

#endif							/* SIFT_AGG_PLAN_KEY_PUSH_H */
