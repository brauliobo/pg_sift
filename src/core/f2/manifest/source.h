#ifndef SIFT_MANIFEST_SOURCE_H
#define SIFT_MANIFEST_SOURCE_H

#include "core/f2/manifest/walk.h"
#include "core/f2/walk.h"

typedef struct SiftSourceDelta
{
	uint64		gen;
	uint64		low;
	uint64		high;
	BlockNumber block;
	uint16		drops;
	uint16		updates;
	uint16		adds;
} SiftSourceDelta;

typedef struct SiftSourceCursor
{
	BlockNumber next;
	uint64		gen;
	uint32		ordinal;
	SiftWalk	chain;
	uint64		reads;
	Size		peak;
	bool		checkpoint;
	Page		image;
	uint16		offset;
	int			depth;
	int			add;
	SiftSourceDelta deltas[SIFT_PARTLIST_DELTA_MAX_DEPTH + 4];
} SiftSourceCursor;

#define SIFT_SOURCE_PAGE_PARTS 16

typedef struct SiftSourcePage
{
	uint32		first;
	uint32		n;
	SiftPartDesc parts[SIFT_SOURCE_PAGE_PARTS];
} SiftSourcePage;

/* Keep the captured entry under its structural read. A partial window owns an unpinned page until close or exhaustion. */
extern void sift_source_begin(SiftSourceCursor *cursor, const SiftPartitionEntry *entry);
extern bool sift_source_next(Relation rel, const SiftPartitionEntry *entry, SiftSourceCursor *cursor, SiftSourcePage *page);
extern void sift_source_close(SiftSourceCursor *cursor);

#endif
