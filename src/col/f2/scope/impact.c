/*
 * col/f2/scope/impact.c - scope refresh key/chunk impact helpers.
 */
#include "postgres.h"

#include "col/f2/scope/impact.h"
#include "core/cmp.h"

uint32
sift_f2s_sorted_members(int64 *v, uint32 n)
{
	uint32		u = 0;

	qsort(v, n, sizeof(int64), sift_cmp_i64);
	for (uint32 i = 0; i < n; i++)
		if (u == 0 || v[u - 1] != v[i])
			v[u++] = v[i];
	return u;
}

bool
sift_f2s_chunk_has_dirty_key(const ScopeKeyRangeChunk *chunk, const int64 *part_keys,
							 const SiftScopeDirty *edits, uint32 nkeys)
{
	uint32		lo = 0,
				hi = nkeys;

	if (chunk->key_count == 0)
		return false;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		int64		key = part_keys != NULL ? part_keys[mid] : edits[mid].key;

		if (key < chunk->key_lo)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < nkeys && (part_keys != NULL ? part_keys[lo] : edits[lo].key) <= chunk->key_hi;
}
