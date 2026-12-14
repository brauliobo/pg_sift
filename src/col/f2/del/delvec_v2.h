/*
 * col/f2/del/delvec_v2.h - DV v2 dirty-granule coverage validation and O(1) negative granule lookup.
 */
#ifndef SIFT_DELVEC_V2_H
#define SIFT_DELVEC_V2_H

#include "core/host.h"
#include "col/f2/del/delvec.h"

extern const char *sift_dv_cov_check_stream(const char *bytes, uint32 base_len, uint32 *entries_off_out);

#ifndef SIFT_HREF_STANDALONE
struct SiftPartDesc;
extern bool sift_dv_read_coverage(Relation rel, const struct SiftPartDesc *d,
								  uint64 **bits_out, uint32 *nwords_out, uint32 *stream_len_out);
extern bool sift_dv_v2_dirty_granules(Relation rel, const struct SiftPartDesc *d,
									  uint32 ngranules, uint64 *dirty_bits, uint32 *ndirty_out);
#endif

#ifdef SIFT_TESTING
extern uint64 sift_test_dv_v2_neg_hits;
extern uint64 sift_test_dv_full_loads;
#endif

#endif							/* SIFT_DELVEC_V2_H */
