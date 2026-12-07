/*
 * agg/jsonb_check.h - validated table CHECK constraints proving a JSONB map or path read cannot raise a syntax error.
 */
#ifndef SIFT_AGG_JSONB_CHECK_H
#define SIFT_AGG_JSONB_CHECK_H

#include "agg/plan/int.h"

/*
 * True when col reads a JSONB member/leaf as float4/float8, a validated enforced CHECK constraint guarantees every value at that key/map is a JSON number or null, and the store confirms zero unheld exceptions on that leaf.
 */
extern bool sift_agg_json_check_safe(const AggPlan *p, const SiftAggCol *c);
extern bool sift_agg_json_check_vatt_safe(const AggPlan *p, int attno);

/* Returns a copy of node with CHECK+paths_exact-safe JSONB casts replaced by null constants of the same type, preserving all other potential errors. */
extern Node *sift_agg_strip_safe_json_casts(AggPlan *p, Node *node);

#endif							/* SIFT_AGG_JSONB_CHECK_H */
