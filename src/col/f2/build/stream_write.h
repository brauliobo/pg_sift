/*
 * col/f2/build/stream_write.h - streaming granule-by-granule cold part writer (1 part/partition)
 * with adaptive SiftColCodecPlan and race-free atomic smgr_bulk_write extents.
 */
#ifndef SIFT_F2_BUILD_STREAM_WRITE_H
#define SIFT_F2_BUILD_STREAM_WRITE_H

#include "col/f2/build/p1_summary.h"
#include "col/f2/build/stage_int.h"

typedef struct SiftPartStreamWriter SiftPartStreamWriter;

extern void sift_part_stream_push_cursor_row(SiftPartStreamWriter *w, StageSliceCursor *cur);
extern void sift_part_stream_abort(SiftPartStreamWriter *w);

#endif							/* SIFT_F2_BUILD_STREAM_WRITE_H */
