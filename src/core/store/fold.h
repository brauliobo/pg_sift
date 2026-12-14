#ifndef SIFT_STORE_FOLD_H
#define SIFT_STORE_FOLD_H

#include "core/host.h"

static const char SIFT_DELTA_UNSUBTRACTABLE_CELL[] = "unsubtractable_cell";
static const char SIFT_DELTA_EXTREMUM_INVALIDATED[] = "extremum_invalidated";
static const char SIFT_DELTA_UNSUPPORTED_PATCH[] = "unsupported_patch";
static const char SIFT_DELTA_ROW_LIMIT_SLUG[] = "delta_row_limit";
static const char SIFT_DELTA_OVERLAY_MEMORY_LIMIT_SLUG[] = "overlay_memory_limit";
static const char SIFT_DELTA_SCHEMA_CONVERSION[] = "schema_conversion";

typedef struct SiftDeltaFoldOps
{
	Size		size;
	const char *(*apply) (void *work, const void *batch, int sign, void *ctx);
	void		(*release) (void *summary);
} SiftDeltaFoldOps;

/* Work owns a private copy. Publish only after both sides of the change succeed. */
static inline const char *
sift_delta_fold(const SiftDeltaFoldOps *ops, void *summary, void *work, const void *before, const void *after, void *ctx)
{
	const char *reason = before ? ops->apply(work, before, -1, ctx) : NULL;

	if (!reason && after)
		reason = ops->apply(work, after, 1, ctx);
	if (reason)
		ops->release(work);
	else
	{
		ops->release(summary);
		memcpy(summary, work, ops->size);
	}
	return reason;
}

#endif
