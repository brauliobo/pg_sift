/*
 * col/f2/del/delvec_v2.h - DV v2 dirty-granule coverage validation and O(1) negative granule lookup.
 */
#ifndef SIFT_DELVEC_V2_H
#define SIFT_DELVEC_V2_H

#include "core/host.h"
#include "col/f2/del/delvec.h"

#ifndef SIFT_HREF_STANDALONE
struct SiftPartDesc;
#endif

#ifdef SIFT_TESTING
extern uint64 sift_test_dv_v2_neg_hits;
extern uint64 sift_test_dv_full_loads;
#endif

#endif							/* SIFT_DELVEC_V2_H */
