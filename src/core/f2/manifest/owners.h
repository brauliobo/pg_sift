#ifndef SIFT_MANIFEST_OWNERS_H
#define SIFT_MANIFEST_OWNERS_H

#include "core/host.h"

typedef struct SiftOwnerStats
{
	uint64		probes;
	uint64		checks;
	uint64		reads;
	uint64		writes;
	uint64		staged;
	uint64		retired;
	uint64		conflicts;
	uint64		publications;
	uint64		list_pages;
	uint64		descriptors;
	uint64		locked_pages;
	uint64		spill_read;
	uint64		spill_written;
	uint64		alloc_pages;
	uint64		alloc_wal;
	uint64		queue_pages;
	uint64		queue_wal;
	uint64		node_wal;
	uint64		peak;
} SiftOwnerStats;

extern SiftOwnerStats sift_owner_stats;
extern bool sift_manifest_rehome_owners(Relation rel, BlockNumber cut, uint64 *cursor, int *moved);
extern void sift_manifest_require_owners(Relation rel);

#endif
