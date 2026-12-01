/*
 * test/unit/agg/par/group.c - single-text-key 64-bit row-count bound and 128-bit wide_sums in agg/par/group.c.
 */
#include "postgres.h"

#include "agg/par/group.c"
#include "agg/par/host.h"
#include "core/par/pool.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static void
noop_emit(void *arg, int worker, const SiftParGroupRow *row)
{
}

static bool
noop_fill(void *arg, int worker, uint32 lo, uint32 hi, SiftArena *scratch, SiftParGroupBatch *out, SiftErr *err)
{
	out->n = 0;
	return true;
}

static void
test_single_text_key_64bit_count(void)
{
	const SiftParGroupSpec sp = {.nk = 1,.strs = 1,.nsum = 0};
	const SiftParGroupHooks hooks = {.fill = noop_fill,.emit = noop_emit};
	const uint64 big_count = (UINT64CONST(1) << 32) + 5;
	SiftParArenas *ar = sift_par_arenas_create(CurrentMemoryContext, 2, 64 << 10, 1 << 20, 64 << 10);
	SiftErr		err = {0};
	SiftParGroup *g = sift_par_group_create(ar, &sp, false, (UINT64CONST(1) << 32) + 10, &hooks, &err);
	const char *key = "alpha";
	SiftParGroupRow row = {.count = big_count};
	SiftParGroupRow got = {0};
	SiftCompact *c;

	SIFT_CHECK(g != NULL);
	SIFT_CHECK(!g->proto.strm);
	c = &g->w[0].local;
	row.str[0] = (SiftStrRef) {(const uint8 *) key, (uint32) strlen(key)};
	SIFT_CHECK(pgk_add(c, &sp, &row, NULL));

	/* Verify the slot in c->tab holds the exact 64-bit count. */
	for (uint64 i = 0; i < c->cap; i++)
	{
		const uint64 *s = c->tab + i * c->sw;

		if (cmp_count(c, s) != 0)
		{
			pgk_slot_row(c, &sp, s, &got);
			break;
		}
	}
	SIFT_CHECKF(got.count == big_count, "got count %llu, want %llu", (unsigned long long) got.count, (unsigned long long) big_count);
	SIFT_CHECKF(got.str[0].len == strlen(key) && memcmp(got.str[0].p, key, got.str[0].len) == 0, "key mismatch");
	pgshim_reset();
}

static void
test_wide_sums_128bit_carry(void)
{
	const SiftParGroupSpec sp = {.nk = 1,.nsum = 2,.wide_sums = 1};
	const SiftParGroupHooks hooks = {.fill = noop_fill,.emit = noop_emit};
	SiftParArenas *ar = sift_par_arenas_create(CurrentMemoryContext, 2, 64 << 10, 1 << 20, 64 << 10);
	SiftErr		err = {0};
	SiftParGroup *g = sift_par_group_create(ar, &sp, false, UINT64_MAX, &hooks, &err);
	SiftCompact *c;
	const uint64 big = UINT64CONST(0x7000000000000000);
	SiftParGroupRow r = {.key = {42},.count = 1,.sum = {big, 0}};
	SiftParGroupRow got = {0};

	SIFT_CHECK(g != NULL);
	c = &g->w[0].local;
	for (int i = 0; i < 4; i++)
		SIFT_CHECK(pgk_add(c, &sp, &r, NULL));
	for (uint64 i = 0; i < c->cap; i++)
	{
		const uint64 *s = c->tab + i * c->sw;

		if (cmp_count(c, s) != 0)
		{
			pgk_slot_row(c, &sp, s, &got);
			break;
		}
	}
	SIFT_CHECKF(got.count == 4, "got count %llu, want 4", (unsigned long long) got.count);
	SIFT_CHECKF(got.sum[0] == (big * 4) && got.sum[1] == 1, "got=(%llx, %llx), want=(%llx, 1)",
				(unsigned long long) got.sum[0], (unsigned long long) got.sum[1], (unsigned long long) (big * 4));
	pgshim_reset();
}

int
main(void)
{
	pgshim_keep();
	test_single_text_key_64bit_count();
	test_wide_sums_128bit_carry();
	par_host_before_shmem_exit();
	par_host_proc_exit();
	return sift_check_summary();
}
