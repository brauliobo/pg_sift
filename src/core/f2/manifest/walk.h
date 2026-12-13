#ifndef SIFT_CORE_F2_MANIFEST_WALK_H
#define SIFT_CORE_F2_MANIFEST_WALK_H

#include "core/f2/manifest/manifest.h"

/* One directory root and its inline entries. Hold the structural read until the walk and its callbacks finish. */
typedef struct SiftManifestWalk
{
	Relation	rel;
	SiftPartitionEntry *inl;
	int			ninl;
	BlockNumber root;
	int			level;
	uint64		version;
	uint32		npartitions;
} SiftManifestWalk;

typedef bool (*SiftManifestPartVisit)(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tail, uint64 version, void *arg);

extern SiftManifestWalk sift_manifest_walk_open(const SiftStructRead *read);
extern bool sift_manifest_walk_partitions(const SiftManifestWalk *walk, SiftManifestPartVisit visit, void *arg);
extern bool sift_manifest_walk_matching_partitions(const SiftManifestWalk *walk, SiftPlanPartMatch match, SiftManifestPartVisit visit, void *arg);
extern void sift_manifest_walk_close(SiftManifestWalk *walk);

/* Read the tail named by an entry under the structural read that captured it. */
extern void sift_part_tail_read_captured(Relation rel, const struct SiftPartitionEntry *entry, uint64 version, SiftPartTailView *out);

#endif
