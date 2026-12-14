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

extern bool sift_agg_win_frame(const WindowClause *wc, int *range, bool *has_frame, SiftWinFrame *fr);
extern bool sift_agg_win_rolling_frame(const WindowClause *wc, SiftWinFrameSpec *out);
extern bool sift_agg_win_compatible_order(const List *wcs, const List *target_exprs, const WindowClause **best_out);

/* The spec of function f of the window, its argument added to the input; false when the engine does not run the function */
extern bool sift_agg_win_func_spec(SiftAggInput *in, const WindowFunc *wf, const SiftWinFrameSpec *fr, SiftAggWindowSpec *s, int f);

/* Whether the results of the window are those of any order of the rows of a partition: with no ORDER BY every row is a peer, so only RANGE frames, rank and dense_rank qualify
 * (a window of the whole set, OVER (), is the top-N scan's: agg/topn) */
extern bool sift_agg_win_order_free(const SiftWindowSpec *w);

#endif							/* SIFT_AGG_WIN_FUNC_H */
