/*
 * col/f2/build/stream_write.h - streaming granule-by-granule cold part writer (1 part/partition)
 * with adaptive SiftColCodecPlan and race-free atomic smgr_bulk_write extents.
 */
#ifndef SIFT_F2_BUILD_STREAM_WRITE_H
#define SIFT_F2_BUILD_STREAM_WRITE_H

#include "col/f2/build/p1_summary.h"
#include "col/f2/build/stage_int.h"

#define SIFT_STREAM_EXTENT_BLKS		1024	/* 8 MiB = SIFT_FSM_MAX_EXTENT */
#define SIFT_STREAM_EXTENT_MIN_BLKS	8	/* the first extent of a part: the next ones double up to SIFT_STREAM_EXTENT_BLKS */
#define SIFT_STREAM_STAGE_BYTES		(512 * 1024)

static inline Size
sift_epoch_stream_target(Size budget)
{
	return Min((Size) SIFT_STREAM_STAGE_BYTES, budget / 4);
}

typedef struct SiftPartStreamWriter SiftPartStreamWriter;

extern SiftPartStreamWriter *sift_part_stream_begin(SiftF2Build *bs, int part_idx,
													const SiftBuildSharedCodecs *shared,
													uint64 est_rows);
extern void sift_part_stream_set_epoch(SiftPartStreamWriter *w, uint32 flags);
extern void sift_part_stream_push_cursor_row(SiftPartStreamWriter *w, StageSliceCursor *cur);
extern SiftPartDesc sift_part_stream_finish(SiftPartStreamWriter *w, const SiftPendDelRec **ended_out, int *nended_out);
extern void sift_part_stream_abort(SiftPartStreamWriter *w);
extern void sift_part_stream_free(SiftPartStreamWriter *w);
extern void sift_part_stream_release_parts(Relation rel, uint64 part_id, const SiftPartDesc *descs, int nparts);

/* Build accessors used by stream_write.c */
extern Relation sift_f2_build_index(const SiftF2Build *bs);
extern const SiftF2Rel *sift_f2_build_rel(const SiftF2Build *bs);
extern uint64 sift_f2_build_part_gen(SiftF2Build *bs, int range);
extern uint64 sift_f2_build_part_id(const SiftF2Build *bs, int range);
extern Size sift_f2_build_worker_budget(const SiftF2Build *bs);
extern void sift_f2_build_note_tiny(SiftF2Build *bs, bool tiny);
extern void sift_build_rowbuf_reset(SiftRowBuf *rb);

#endif							/* SIFT_F2_BUILD_STREAM_WRITE_H */
