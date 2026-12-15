/*
 * agg/unnest/test_dim_exec.h - runtime execution of test_dim lookup probes, match predicates (ON), and residual predicates.
 */
#ifndef SIFT_AGG_UNNEST_TEST_DIM_EXEC_H
#define SIFT_AGG_UNNEST_TEST_DIM_EXEC_H

#include "postgres.h"

#include "nodes/execnodes.h"
#include "nodes/pg_list.h"

#include "agg/ext.h"
#include "agg/unnest/test.h"
#include "agg/vec.h"

struct SiftAggStarRun;
typedef struct DimTestRes DimTestRes;

extern DimTestRes *sift_agg_dim_test_open(MemoryContext cx, const SiftAggExt *x, int xt_dim, int nlookups,
										  const List *res, const List *on_list, ParamListInfo params);
extern void sift_agg_dim_test_bind(MemoryContext cx, const SiftAggExt *x, DimTestRes *dr, int xt_dim,
								   SiftAggTestColumnSlot slot, void *arg, int *rcol_slot,
								   int main_key_slot[][SIFT_STAR_MAX_KEYS]);
extern void sift_agg_dim_test_eval(const SiftAggExt *x, const struct SiftAggStarRun *star, DimTestRes *dr,
								   const int *rcol_slot, int main_key_slot[][SIFT_STAR_MAX_KEYS],
								   uint32 *row_idx, uint64 *keep, const SiftVec *ev, const SiftVec *col,
								   const uint32 *par, uint32 row, uint32 lo, uint32 hi);

#endif							/* SIFT_AGG_UNNEST_TEST_DIM_EXEC_H */
