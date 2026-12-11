#include "postgres.h"

#include "core/part_lock.h"
#include "test/common/check.h"

static int
compare_tags(const void *a, const void *b)
{
	return memcmp(a, b, sizeof(LOCKTAG));
}

int
main(void)
{
	const Oid			dbs[] = {1, 2, 0x80000000U, PG_UINT32_MAX};
	const Oid			rels[] = {1, 2, 0xFFFF, 0x10000, 0x80000000U, PG_UINT32_MAX};
	const uint32		parts[] = {0, 1, 1023, 1024, 4095, 4096, 4097, 0xFFFF, 0x10000, 0x7FFFFFFF,
		0x80000000U, 0xFFFF6000U, PG_UINT32_MAX - 1, PG_UINT32_MAX};
	const uint64		gens[] = {1, 4097, PG_UINT32_MAX, UINT64CONST(1) << 32, (UINT64CONST(1) << 32) + 1,
		(UINT64CONST(1) << 48) - 2, (UINT64CONST(1) << 48) - 1};
	const SiftPartLockKind kinds[] = {SIFT_PART_CHANGE, SIFT_PART_FLUSH, SIFT_PART_COMPACT};
	LOCKTAG				tags[lengthof(dbs) * lengthof(rels) * (lengthof(parts) * lengthof(kinds) + lengthof(gens) + 6)];
	int					n = 0;

	for (int d = 0; d < lengthof(dbs); d++)
		for (int r = 0; r < lengthof(rels); r++)
		{
			LockRelId	rel = {.dbId = dbs[d], .relId = rels[r]};

			for (int p = 0; p < lengthof(parts); p++)
				for (int k = 0; k < lengthof(kinds); k++)
					tags[n++] = sift_part_lock_tag(rel, parts[p], kinds[k]);
			for (int g = 0; g < lengthof(gens); g++)
			{
				SET_LOCKTAG_OBJECT(tags[n], rel.dbId, rel.relId, (uint32) gens[g], (uint16) (gens[g] >> 32));
				n++;
			}
			SET_LOCKTAG_RELATION(tags[n], rel.dbId, rel.relId);
			n++;
			SET_LOCKTAG_PAGE(tags[n], rel.dbId, rel.relId, 0xFFFF6000U);
			n++;
			for (uint16 k = 1; k <= 4; k++)
			{
				SET_LOCKTAG_ADVISORY(tags[n], rel.dbId, rel.relId, 1, k);
				n++;
			}
		}
	SIFT_CHECK(n == lengthof(tags));
	qsort(tags, n, sizeof(*tags), compare_tags);
	for (int i = 1; i < n; i++)
		SIFT_CHECK(compare_tags(&tags[i - 1], &tags[i]) != 0);
	printf("part_lock: %d distinct tags\n", n);
	return 0;
}
