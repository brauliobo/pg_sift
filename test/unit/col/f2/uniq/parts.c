/*
 * test/unit/col/f2/uniq/parts.c - the filter of the index of the unique parts made again (col/f2/uniq/parts.c): the parts whose tags it cannot take are no longer covered, so the scan reads them.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/uniq/parts.c"

static bool cache_room = true;

bool
sift_cache_room(Size bytes)
{
	return cache_room;
}

static Covered
part_of(uint32 ntags, uint32 first)
{
	uint32	   *tags = palloc(ntags * sizeof(uint32));

	for (uint32 i = 0; i < ntags; i++)
		tags[i] = first + i;
	return (Covered) {.tags = tags,.ntags = ntags};
}

static void
test_union_keeps_the_parts_it_holds(void)
{
	Filter		f = {.cx = CurrentMemoryContext};
	const uint32 cap = UNION_BLOCKS_MIN * UNION_BLOCK_WORDS * 64 / UNION_BITS_PER_KEY;
	Covered		keep[3] = {part_of(cap / 2, 1), part_of(cap / 2, cap), part_of(1, 2 * cap)};

	SIFT_CHECK(union_reset(&f, UNION_BLOCKS_MIN, keep, 2) == 2 && !f.full && f.count == cap);
	SIFT_CHECK(union_reset(&f, UNION_BLOCKS_MIN, keep, 3) == 2 && f.full);
	for (uint32 i = 0; i < keep[1].ntags; i++)
		SIFT_CHECK(union_has(&f, keep[1].tags[i]));
	cache_room = false;
	SIFT_CHECK(union_reset(&f, UNION_BLOCKS_MIN, keep, 3) == 0 && f.full && f.ubits == NULL);
	cache_room = true;
	SIFT_CHECK(union_fit(&f, 1, keep, 1) == 1 && f.ubits != NULL);
}

int
main(void)
{
	pgshim_reset();
	test_union_keeps_the_parts_it_holds();
	return sift_check_summary();
}
