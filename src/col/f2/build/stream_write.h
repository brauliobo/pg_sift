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

/* Learned codec plan per column (and _tid) within one partition */
typedef struct SiftColCodecPlan
{
	uint8		probe_count;
	uint8		int_leaf_mode;
	uint8		int_outer_mode;
	uint8		str_mode;
	uint8		tid_mode;
	uint8		tid_off_guessed;
	uint16		granules_since_probe;
	float		baseline_bpr;
} SiftColCodecPlan;

typedef struct SiftPartStreamWriter SiftPartStreamWriter;

extern SiftPartStreamWriter *sift_part_stream_begin(SiftF2Build *bs, int part_idx,
													const SiftBuildSharedCodecs *shared,
													uint64 est_rows, uint64 est_bytes);
extern void sift_part_stream_set_flags(SiftPartStreamWriter *w, uint32 flags);
extern uint64 sift_part_stream_bytes(const SiftPartStreamWriter *w);
extern uint64 sift_part_stream_rows(const SiftPartStreamWriter *w);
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

/* Adaptive codec plan hooks implemented in codec/write.c, granule/tid.c, granule/enc_str.c */
extern void sift_cc_plan_begin(uint8 outer_mode, uint8 leaf_mode);
extern void sift_cc_plan_end(uint8 *outer_out, uint8 *leaf_out);
extern void sift_tid_plan_begin(uint8 mode, uint8 guessed);
extern void sift_tid_plan_end(uint8 *mode_out, uint8 *guessed_out);
extern void sift_str_plan_begin(uint8 mode);
extern void sift_str_plan_end(uint8 *mode_out);

#endif							/* SIFT_F2_BUILD_STREAM_WRITE_H */
