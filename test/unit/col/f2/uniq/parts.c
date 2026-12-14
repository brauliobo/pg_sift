/*
 * test/unit/col/f2/uniq/parts.c - the filter of the index of the unique parts made again (col/f2/uniq/parts.c): the parts whose tags it cannot take are no longer covered, so the scan reads them,
 * and a refresh an error cuts short leaves no covered part whose tags the filter of the index lost.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/prune.c"
#include "col/f2/uniq/parts.c"

static bool cache_room = true;

Size
sift_cache_limit_bytes(void)
{
	return (Size) sift_backend_cache_kb * 1024;
}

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

MemoryContext
sift_cache_create_context(const char *name)
{
	return AllocSetContextCreate(CurrentMemoryContext, "sift cache unique part keys", ALLOCSET_DEFAULT_SIZES);
}

SiftF2PartPin *
sift_f2_scan_pin(Relation rel, const SiftPartDesc *d, uint32 part_id)
{
	ereport(ERROR, (errcode(ERRCODE_QUERY_CANCELED), errmsg("canceling statement due to user request")));
	pg_unreachable();
}

static SiftPartDesc
desc_of(uint64 gen)
{
	return (SiftPartDesc) {.part_gen = gen,.header_blk = (BlockNumber) gen,.nrows = 1};
}

static Covered
covered_of(uint64 gen, uint32 ntags, uint32 first, int part_idx)
{
	Covered		c = part_of(ntags, first);
	SiftPartDesc d = desc_of(gen);

	c.id = part_id(&d);
	c.desc = d;
	c.part_idx = part_idx;
	c.bloom = bloom_make(&(Filter) {.cx = CurrentMemoryContext}, c.tags, c.ntags, 0, &c.mask);
	return c;
}

static bool
holds_its_covered(const Filter *f)
{
	for (int i = 0; i < f->ncovered; i++)
		for (uint32 t = 0; t < f->covered[i].ntags; t++)
			if (f->ubits == NULL || !union_has(f, f->covered[i].tags[t]))
				return false;
	return true;
}

typedef struct RefreshArg
{
	Filter	   *f;
	SiftPlanSnapshot *plan;
} RefreshArg;

static void
run_refresh(void *arg)
{
	RefreshArg *a = arg;

	refresh(a->f, NULL, NULL, a->plan, &(ProbeRange) {.count = a->plan->npartitions,.keys = {.n = 1}}, 2, true, NULL, NULL);
}

static void
test_a_failed_refresh_leaves_no_lost_covered_part(void)
{
	FilterEntry e = {.filter = filter_make()};
	Filter	   *f = e.filter;
	Covered		old[2] = {covered_of(1, STALE_SLACK + 100, 1, 0), covered_of(2, 4, 900000, 1)};
	SiftPartDesc parts[2] = {desc_of(2), desc_of(3)};
	SiftPartitionEntry partition = {0};
	SiftPlanPartList list = {.parts = parts,.nparts = 2};
	SiftPlanSnapshot plan = {.npartitions = 1,.partitions = &partition,.partlists = &list};
	RefreshArg	a = {f, &plan};

	SIFT_CHECK(union_reset(f, UNION_BLOCKS_MIN, old, 2) == 2);
	f->covered = old;
	f->ncovered = 2;
	f->parts_fp = 1;
	f->parts_fp_valid = true;
	SIFT_CHECK(holds_its_covered(f));
	SIFT_CHECKF(!pgshim_try(run_refresh, &a), "the refresh that reads a part not covered yet is cancelled");
	f = filter_whole(&e);
	SIFT_CHECKF(holds_its_covered(f), "every part the filter still covers is in the filter of the index after the cancel");
	SIFT_CHECKF(!f->parts_fp_valid && !f->torn, "the next probe refreshes the filter again");
}

int
main(void)
{
	pgshim_reset();
	test_union_keeps_the_parts_it_holds();
	test_a_failed_refresh_leaves_no_lost_covered_part();
	return sift_check_summary();
}
