#include "core/host.h"

#include "core/f2/manifest/int.h"

SiftPartDesc *
sift_manifest_read_parts_bounded(Relation rel, const SiftPartitionEntry *entry, int *nparts, int *left, BlockNumber *highest)
{
	BlkVec		blocks = {0};
	SiftPartDesc *parts = sift_mf_read_parts(rel, entry, nparts, highest != NULL ? &blocks : NULL, NULL, NULL, left);

	if (highest != NULL)
	{
		*highest = 0;
		for (int i = 0; i < blocks.n; i++)
			*highest = Max(*highest, blocks.v[i]);
	}
	if (blocks.v != NULL)
		pfree(blocks.v);
	return parts;
}
