#ifndef SIFT_COL_GPU_H
#define SIFT_COL_GPU_H

#include "col/chunk_hint.h"
#include "core/scan_types.h"

static inline bool
sift_gpu_dict_leaf_ok(SiftCellKind kind, uint8 hint)
{
	return kind == SIFT_CELL_STR && hint == SIFT_CHINT_AUTO;
}

#endif
