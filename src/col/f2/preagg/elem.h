/*
 * col/f2/preagg/elem.h - the cubes of the elements of the maps and arrays of a part (SIFT_PCUBE_ELEMENTS, SIFT_PCUBE_LIST: col/f2/preagg/v2.h), which the plan of its cubes (plan.c) ends with.
 */
#ifndef SIFT_PREAGG_ELEM_H
#define SIFT_PREAGG_ELEM_H

#include "col/f2/preagg/v2.h"

/* plan.c: the distinct values of a sample of the n values of an integer column, at most cap + 1; the codes of a string column in the dictionary of the part are kept */
extern uint32 sift_pag_sample_distinct(const SiftColIn *col, int n, uint32 cap);

#define SIFT_PAG_DERIVED_CARD 64

#endif							/* SIFT_PREAGG_ELEM_H */
