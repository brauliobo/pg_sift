/*
 * col/f2/build/stream_write.h - streaming granule-by-granule cold part writer (1 part/partition)
 * with adaptive SiftColCodecPlan and race-free atomic smgr_bulk_write extents.
 */
#ifndef SIFT_F2_BUILD_STREAM_WRITE_H
#define SIFT_F2_BUILD_STREAM_WRITE_H

#include "col/f2/build/p1_summary.h"
#include "col/f2/build/stage_int.h"

#define SIFT_STREAM_EXTENT_BLKS		1024	/* 8 MiB = SIFT_FSM_MAX_EXTENT */
#define SIFT_STREAM_STAGE_BYTES		(512 * 1024)

typedef struct SiftPartStreamWriter SiftPartStreamWriter;

extern void sift_part_stream_push_cursor_row(SiftPartStreamWriter *w, StageSliceCursor *cur);
extern void sift_part_stream_abort(SiftPartStreamWriter *w);

/* Build accessors used by stream_write.c */
extern Relation sift_f2_build_index(const SiftF2Build *bs);
extern const SiftF2Rel *sift_f2_build_rel(const SiftF2Build *bs);
extern uint64 sift_f2_build_part_id(const SiftF2Build *bs, int range);
extern Size sift_f2_build_worker_budget(const SiftF2Build *bs);
extern void sift_f2_build_note_tiny(SiftF2Build *bs, bool tiny);

#endif							/* SIFT_F2_BUILD_STREAM_WRITE_H */
