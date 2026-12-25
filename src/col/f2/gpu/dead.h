/*
 * col/f2/gpu/dead.h - the rows of a granule the snapshot sees deleted, as the mask of dead rows the device takes (SiftVkGranule.dead, 1024 bytes, a bit for each row).
 *
 * A deletion vector (col/f2/del/delvec.h) and the pending deletes of the partition (col/f2/del/pend.h) both end up in the one mask, so that a part that has either is read by the device with the
 * rows the snapshot sees deleted left out, exactly as the CPU scan leaves them out. Pure: no server call.
 */
#ifndef SIFT_COL_F2_GPU_DEAD_H
#define SIFT_COL_F2_GPU_DEAD_H

#include "postgres.h"

#include "col/f2/del/delvec.h"
#include "col/f2/del/pend.h"

/* The bits set in the mask of SIFT_DV_MASK_WORDS words */
extern uint32 sift_gpu_dead_count(const uint64 *mask);

#endif							/* SIFT_COL_F2_GPU_DEAD_H */
