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

/* A window that holds a part of a month is read as the month's cube less the rest of the month when the rest is at most this part of the window */
#define SIFT_SCOPE_REST_RATIO				4

/* How a read is served: the summary as it is, or with the rows it lacks or counts too many (slabs, parts it does not name, deletes, inserters not settled) and the pair edits of the journal overlaid */
typedef enum SiftScopeServeMode
{
	SIFT_SERVE_CLEAN_CUBE,
	SIFT_SERVE_DELTA_CUBE
} SiftScopeServeMode;

/*
 * The members of a key whose pairs changed since the summary was written. The summary cannot say who was in the key before (a level-1 node keeps its members as a Bloom filter or, when few, as a
 * list), so a member is told added, removed or unchanged (exact) only when no node, or a node with a list, answers for it; else the read rebuilds the key from the nodes that may hold one.
 */
typedef struct SiftScopeEdit
{
	int64	   *changed;			/* ascending: the members the journal names, less those that kept their key */
	uint32		nchanged;
	int64	   *own;				/* ascending: of those, the ones the key holds now */
	uint32		nown;
	int64	   *added;				/* when exact: the ones that were not in the key and are */
	uint32		nadded;
	int64	   *removed;			/* when exact: the ones that were in the key and are not */
	uint32		nremoved;
	bool		exact;
} SiftScopeEdit;

#endif							/* SIFT_COL_SCOPE_OVERLAY_H */
