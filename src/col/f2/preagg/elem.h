/*
 * col/f2/preagg/elem.h - the cubes of the elements of the maps and arrays of a part (SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_LIST: col/f2/preagg/v2.h), which the plan of its cubes (plan.c) ends with.
 */
#ifndef SIFT_PREAGG_ELEM_H
#define SIFT_PREAGG_ELEM_H

#include "col/f2/preagg/v2.h"

/* plan.c: the distinct values of a sample of the n values of an integer column, at most cap + 1; the codes of a string column in the dictionary of the part are kept */
extern uint32 sift_pag_sample_distinct(const SiftColIn *col, int n, uint32 cap);
extern int64 sift_pag_plan_key(const SiftColIn *col, const SiftDictEnc *dict, SiftPreaggDimKind kind, int r);
extern bool sift_pag_dict_codes_kept(const SiftColIn *c, const struct SiftDictEnc *d);

/*
 * Primary element cubes for maps and lists: pass explicit_only = true for groups named by buckets or
 * preagg = 'rollup(...)', then explicit_only = false for all remaining paths element groups.
 */
extern void sift_pag_add_elem_cubes(const SiftRows *rows, const struct SiftDictEnc *const *dicts, SiftPreaggPlan *plan, const int *dist, int ndist, bool explicit_only);

/*
 * Opportunistic 2-dim (row_dim, map_key) cubes pairing each 1-dim map cube with the lowest-cardinality
 * fitting row dimension in [row_first, row_last), plus entity/month/row_dim cubes for primary bucketed
 * maps and 0-elem-dim per-fact lists.
 */
extern void sift_pag_add_map_row_cubes(const SiftRows *rows, const struct SiftDictEnc *const *dicts, SiftPreaggPlan *plan, int row_first, int row_last, const uint32 *rank, const int *cand_dims, const uint8 *cand_kinds, int ncand, const int *dist, int ndist);

#define SIFT_PAG_DERIVED_CARD 64

extern int sift_pag_derived_dist(const SiftRows *rows, const SiftDictEnc *const *dicts, int ncols, int *dist);
extern bool sift_pag_plan_derived(const SiftRows *rows, const SiftDictEnc *const *dicts, SiftPreaggPlan *plan, int fk, int month, int nout, const int *raw, const uint8 *row_card);

#endif							/* SIFT_PREAGG_ELEM_H */
