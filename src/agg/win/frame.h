/*
 * agg/win/frame.h - partition-buffered window evaluator for general frames (ROWS, GROUPS, symbolic RANGE, EXCLUDE)
 * and whole-partition / navigation functions (LAST_VALUE, NTH_VALUE, NTILE, PERCENT_RANK, CUME_DIST).
 */
#ifndef SIFT_AGG_WIN_FRAME_H
#define SIFT_AGG_WIN_FRAME_H

#include "catalog/pg_type_d.h"

#include "agg/window.h"
#include "core/nan_fold.h"

typedef struct SiftWinFrameBuf SiftWinFrameBuf;

/* True when spec needs partition buffering (custom frame, EXCLUDE, new functions, or extended arg types). */
extern bool sift_win_needs_frame_buf(const SiftWindowSpec *spec);

extern SiftWinFrameBuf *sift_win_frame_create(MemoryContext cxt, const SiftWindowSpec *spec, uint64 max_bytes);
extern void sift_win_frame_free(SiftWinFrameBuf *fb);
extern void sift_win_frame_reset(SiftWinFrameBuf *fb);

/* Record row from batch b at raw slot orig_r (tag, peer_start from ORDER BY boundaries). */
extern void sift_win_frame_push(SiftWinFrameBuf *fb, const SiftWinBatch *b, uint32 orig_r, uint64 tag, bool peer_start);

/* Seal current partition (validates NTILE > 0, caches whole-partition aggregates if applicable). */
extern void sift_win_frame_finish(SiftWinFrameBuf *fb);

/* Populate next row (0-based in partition) into out_row; returns false once all partition rows emitted. */
extern bool sift_win_frame_next(SiftWinFrameBuf *fb, SiftWinRow *out_row);

extern bool sift_win_frame_draining(const SiftWinFrameBuf *fb);
extern void sift_win_frame_dict_stats(const SiftWinFrameBuf *fb, uint64 *hits, uint64 *entries);

/* the addition of a float SUM or AVG */
static inline SiftNanOp
sift_win_nan_op(const SiftWinFuncSpec *fn)
{
	return sift_nan_op(fn->kind == SWIN_AVG, fn->arg_typid == FLOAT4OID);
}

#endif							/* SIFT_AGG_WIN_FRAME_H */
