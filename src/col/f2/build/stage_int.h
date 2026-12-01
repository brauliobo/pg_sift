/*
 * col/f2/build/stage_int.h - private declarations shared between stage_slice.c and stage.c.
 */
#ifndef SIFT_F2_BUILD_STAGE_INT_H
#define SIFT_F2_BUILD_STAGE_INT_H

#include "col/f2/build/stage.h"

typedef struct StageSliceCursor StageSliceCursor;

extern StageSliceCursor *sift_f2_stage_cursor_open(MemoryContext merge_cx, const SiftF2StageSlice *slice,
												   const SiftPartSpec *spec, const void *mem_base, BufFile *spill_file);
extern void sift_f2_stage_cursor_close(StageSliceCursor *cur);
extern int	sift_f2_stage_cursor_cmp(const StageSliceCursor *a, const StageSliceCursor *b, bool keys_cover_order);
extern void sift_f2_stage_cursor_emit(StageSliceCursor *cur, SiftCell *cells, SiftCell **elem, uint32 *elem_cap,
									  MemoryContext scratch_cx, SiftRowBuf *dst_rb, SiftF2StageDel *del_out,
									  bool *has_del_out, SiftF2Build *bs);
extern bool sift_f2_stage_cursor_advance(StageSliceCursor *cur);
extern const SiftF2StageSlice *sift_f2_stage_cursor_slice(const StageSliceCursor *cur);

extern Size sift_f2_stage_stream_begin(BufFile *out, int *fileno, int64 *offset);
extern Size sift_f2_stage_stream_chunk(const SiftRowBuf *rb, const SiftF2StageDel *dels, int ndels, BufFile *out);
extern Size sift_f2_stage_stream_end(BufFile *out);

#endif							/* SIFT_F2_BUILD_STAGE_INT_H */
