/*
 * col/f2/build/p1_int.h - internal helpers shared between p1_summary.c and p1_codecs.c.
 */
#ifndef SIFT_F2_BUILD_P1_INT_H
#define SIFT_F2_BUILD_P1_INT_H

#include "lib/stringinfo.h"

#include "col/f2/build/p1_summary.h"

#define P1_SUM_MAGIC	UINT32_C(0x50315332)
#define P1_SC_MAGIC		UINT32_C(0x53433230)
#define P1_HLL_REGS		512
#define P1_DICT_ENTRY_MAX	1024

extern uint64 sift_p1_hll_estimate(const uint64 hll[64]);
extern void sift_p1_dict_set_free(SiftP1ColSummary *cs);
extern void sift_p1_dict_set_insert(SiftP1ColSummary *cs, const char *s, uint32 len, uint32 hash, uint64 freq);

extern void sift_p1_sb_put_u32(StringInfo s, uint32 v);
extern void sift_p1_sb_put_u64(StringInfo s, uint64 v);
extern uint32 sift_p1_rd_u32(const char **p, const char *end);
extern uint64 sift_p1_rd_u64(const char **p, const char *end);
extern void sift_p1_rd_bytes(const char **p, const char *end, void *dst, Size n);

#endif							/* SIFT_F2_BUILD_P1_INT_H */
