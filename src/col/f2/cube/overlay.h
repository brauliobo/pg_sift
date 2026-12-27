/*
 * col/f2/cube/overlay.h - a summary served while the pairs move under it: the cube of a key after pair edits, the rows the summary does
 * not hold folded in, and the rows of a slice of a time window read from the key's own rows. Portable: the entity side (granules, deletion vectors, ownership) is SiftScopeEntity.
 */
#ifndef SIFT_COL_SCOPE_OVERLAY_H
#define SIFT_COL_SCOPE_OVERLAY_H

#include "core/host.h"

#include "col/f2/cube/meta.h"

#define SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS	2048U
#define SIFT_SCOPE_DUE_PAIR_EDITS			1024U

/* How a read is served: the summary as it is, or with the rows it lacks or counts too many (slabs, parts it does not name, deletes, inserters not settled) and the pair edits of the journal overlaid */
typedef enum SiftScopeServeMode
{
	SIFT_SERVE_CLEAN_CUBE,
	SIFT_SERVE_DELTA_CUBE
} SiftScopeServeMode;

#endif							/* SIFT_COL_SCOPE_OVERLAY_H */
