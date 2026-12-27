/*
 * agg/win/func.h - the spec of a window function of a Sift Window plan (agg/win/window.h).
 */
#ifndef SIFT_AGG_WIN_FUNC_H
#define SIFT_AGG_WIN_FUNC_H

#include "postgres.h"

#include "nodes/primnodes.h"

#include "agg/win/window.h"

typedef struct SiftWinFrameSpec
{
	bool		range;
	bool		rows_frame;
	int32		frame_start;
	int32		frame_end;
} SiftWinFrameSpec;

#endif							/* SIFT_AGG_WIN_FUNC_H */
