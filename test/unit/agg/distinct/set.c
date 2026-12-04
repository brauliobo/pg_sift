/*
 * test_distinct - the exact COUNT(DISTINCT) set (agg/distinct/distinct.c) past 1 GB: its table grows as far as its budget, a key of more than ~477 MB goes to its partition
 * file as one record of its bytes, with no scratch twice its size, a key whose chunk passes MaxAllocSize is kept, and a key too long for the record of a sorted partition
 * is refused when it spills, not when the partition is sorted.
 */
#include "postgres.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "agg/distinct/distinct.c"

#define WIDE_KEY	((uint32) 506 << 20)

static uint32 spilled_len;
static uint8 spilled_mark;

SiftSpillSet *
sift_spill_create(MemoryContext cx, uint32 nparts)
{
	return (SiftSpillSet *) palloc(1);
}

uint32
sift_spill_nparts_of(const SiftSpillSet *s)
{
	return SIFT_SPILL_MIN_PARTS;
}

void
sift_spill_put(SiftSpillSet *s, uint32 part, uint64 tag, const void *bytes, uint32 len)
{
	spilled_mark = *(const uint8 *) bytes;
	spilled_len = len;
}

static void
resize_past_1gb(void *arg)
{
	dist_tab_resize(arg, (uint32) 1 << 26);
}

static void
test_table_grows_past_1gb_within_its_budget(void)
{
	SiftDistinct *d = sift_distinct_create(CurrentMemoryContext, (uint64) 4 << 30);

	SIFT_CHECK(pgshim_try(resize_past_1gb, d));
	SIFT_CHECK(d->cap == (uint32) 1 << 26 && d->tab[d->cap - 1].key == NULL);
	pgshim_reset();
}

typedef struct Wide
{
	SiftDistinct *d;
	uint8	   *key;
} Wide;

static void
spill_wide(void *arg)
{
	Wide	   *w = arg;

	w->d->spill = sift_spill_create(w->d->cx, SIFT_SPILL_MIN_PARTS);
	dist_put_spill(w->d, 1, 7, 0, w->key, WIDE_KEY);
}

static void
test_wide_key_spills_as_one_whole_record(void)
{
	Wide		w = {.d = sift_distinct_create(CurrentMemoryContext, 64 * 1024),.key = calloc(1, WIDE_KEY)};

	SIFT_CHECK(pgshim_try(spill_wide, &w));
	SIFT_CHECK(spilled_mark == UINT8_MAX && spilled_len == WIDE_KEY + sizeof(uint32) + 1);
	SIFT_CHECK(w.d->scratch_cap == spilled_len);
	free(w.key);
	pgshim_reset();
}

#define HUGE_KEY	((uint32) (MaxAllocSize - 8))

static void
keep_huge(void *arg)
{
	Wide	   *w = arg;

	dist_arena_copy(w->d, w->key, HUGE_KEY);
}

static void
test_key_past_max_alloc_is_kept(void)
{
	Wide		w = {.d = sift_distinct_create(CurrentMemoryContext, 64 * 1024),.key = calloc(1, HUGE_KEY)};

	SIFT_CHECK(pgshim_try(keep_huge, &w));
	SIFT_CHECK(w.d->chunks != NULL && w.d->chunks->size >= HUGE_KEY && w.d->arena_bytes > MaxAllocSize);
	free(w.key);
	pgshim_reset();
}

static void
spill_unsortable(void *arg)
{
	Wide	   *w = arg;

	w->d->spill = sift_spill_create(w->d->cx, SIFT_SPILL_MIN_PARTS);
	dist_put_spill(w->d, 1, 7, 0, w->key, (uint32) (MaxAllocSize - DIST_SORT_EXTRA - sizeof(uint32) + 1));
}

static void
test_unsortable_key_refused_at_spill(void)
{
	Wide		w = {.d = sift_distinct_create(CurrentMemoryContext, 64 * 1024),.key = NULL};

	spilled_len = 0;
	SIFT_CHECK(!pgshim_try(spill_unsortable, &w));
	SIFT_CHECK(spilled_len == 0 && w.d->scratch_cap == 0);
	pgshim_reset();
}

static void
spill_wrapping(void *arg)
{
	Wide	   *w = arg;

	w->d->spill = sift_spill_create(w->d->cx, SIFT_SPILL_MIN_PARTS);
	dist_put_spill(w->d, 1, 7, 0, w->key, UINT32_MAX - 1);
}

/* A length whose record length wraps 32 bits is refused as over 1 GB, before a byte of it is read */
static void
test_wrapping_key_refused_at_spill(void)
{
	Wide		w = {.d = sift_distinct_create(CurrentMemoryContext, 64 * 1024),.key = NULL};

	spilled_len = 0;
	SIFT_CHECK(!pgshim_try(spill_wrapping, &w));
	SIFT_CHECKF(strstr(pgshim_errmsg, "over 1 GB") != NULL, "%s", pgshim_errmsg);
	SIFT_CHECK(spilled_len == 0 && w.d->scratch_cap == 0);
	pgshim_reset();
}

int
main(void)
{
	test_wrapping_key_refused_at_spill();
	test_table_grows_past_1gb_within_its_budget();
	test_wide_key_spills_as_one_whole_record();
	test_key_past_max_alloc_is_kept();
	test_unsortable_key_refused_at_spill();
	puts("test_distinct: ok");
	return 0;
}
