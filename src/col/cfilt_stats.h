/*
 * col/cfilt_stats.h - test-only counters for encoded column-filter kernels
 * (erased in release builds without SIFT_TESTING).
 */
#ifndef SIFT_COL_CFILT_STATS_H
#define SIFT_COL_CFILT_STATS_H

#include "core/host.h"

#ifdef SIFT_TESTING
typedef enum SiftCfiltStatId
{
	SIFT_CFSTAT_PACKED_PASSES = 0,
	SIFT_CFSTAT_FULL_DECODED_ARRAYS,
	SIFT_CFSTAT_BLOCKS_TOUCHED,
	SIFT_CFSTAT_BLOCKS_DECODED,
	SIFT_CFSTAT_BLOCKS_SKIPPED,
	SIFT_CFSTAT_EMPTY_MASK_EVALS,
	SIFT_CFSTAT_DICT_RECHECK_EMITTED,
	SIFT_CFSTAT_SIMD_VERT_SET,
	SIFT_CFSTAT_SIMD_VERT_BM,
	SIFT_CFSTAT_COUNT
} SiftCfiltStatId;

typedef void (*SiftCfiltStatHook) (SiftCfiltStatId id, uint64 delta);

extern void sift_cfilt_stat_add(SiftCfiltStatId id, uint64 delta);
extern void sift_cfilt_stat_set_hook(SiftCfiltStatHook hook);
extern void sift_cfilt_stat_read_local(uint64 out[SIFT_CFSTAT_COUNT], bool reset);
extern void sift_cfilt_stat_framed_begin(void);
extern void sift_cfilt_stat_framed_end(void);
#define SIFT_CFSTAT_ADD(id, n)	sift_cfilt_stat_add((id), (n))
#define SIFT_CFSTAT_FRAMED_BEGIN()	sift_cfilt_stat_framed_begin()
#define SIFT_CFSTAT_FRAMED_END()	sift_cfilt_stat_framed_end()
#else
#define SIFT_CFSTAT_ADD(id, n)	((void) (n))
#define SIFT_CFSTAT_FRAMED_BEGIN()	((void) 0)
#define SIFT_CFSTAT_FRAMED_END()	((void) 0)
#endif

#endif							/* SIFT_COL_CFILT_STATS_H */
