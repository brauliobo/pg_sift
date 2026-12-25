/*
 * col/f2/cube/extrema.h - exact scalar and time extrema multiplicity helpers.
 * Count 0 on a non-empty cell means unknown/saturated (never promoted to exact).
 * Private to col/f2/cube/. Portable.
 */
#ifndef SIFT_COL_SCOPE_EXTREMA_H
#define SIFT_COL_SCOPE_EXTREMA_H

#include "core/cmp.h"
#include "col/f2/cube/meta.h"


#define SIFT_EXT_TOP2_DELTA_MAX	UINT32_C(0x00FFFFFF)
#define SIFT_EXT_TOP2_CNT_SAT	UINT8_MAX


#endif							/* SIFT_COL_SCOPE_EXTREMA_H */
