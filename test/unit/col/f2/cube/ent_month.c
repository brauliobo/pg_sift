#define SIFT_S49_STANDALONE 1

#include "postgres.h"
#include "storage/buffile.h"

#include "core/memtrack.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/cube/ent_month.c"

volatile sig_atomic_t InterruptPending = false;
int			temp_file_limit = -1;

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return (Size) (64 << 20) / Max(nparticipants * noperators, 1);
}

static uint64
spill_case(uint32 nspills)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "entity month spill test", ALLOCSET_DEFAULT_SIZES);
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftScopeShape shape = {.nmeas = 1};
	SiftEntityMonthAcc *a = sift_em_begin(cx, shape, NULL, 2 * 1024 * 1024, 0);
	SiftScopePool pool;
	SiftScopeWrite out = {.append = sift_scpool_write_cb,.arg = &pool};
	SiftScopeMeta m = {0};
	SiftScopeCubeAcc c;
	int64		value = 1;
	SiftScopeRows r = {.meas = {&value}};
	uint64		bytes;

	pgshim_buffile_reset_stats();
	for (uint32 s = 0; s < nspills; s++)
	{
		value = s + 1;
		sift_em_add_row(a, 0, &r, 0, 0);
		if ((s & 1) == 0)
			sift_em_add_row(a, 1, &r, 0, 1);
		for (uint32 i = 0; i < 64; i++)
			sift_em_add_row(a, 2 + s * 64 + i, &r, 0, 0);
		em_spill(a);
		SIFT_CHECK(pgshim_buffile_live() <= (EM_FAN_IN - 1) * 4);
	}
	value = 7;
	sift_em_add_row(a, 0, &r, 0, 0);
	bytes = pgshim_buffile_bytes_written();
	sift_scpool_init(&pool, cx, 64 * 1024);
	SIFT_CHECK(sift_em_finish(a, &out));
	m.entity_month = sift_scpool_section(&pool);
	SIFT_CHECK(sift_em_nentries(&m.entity_month) == nspills * 64 + 2);
	SIFT_CHECK(sift_scope_entity_month_cube(&m, 0, SIFT_SCOPE_NO_MONTH, 0, true, false, shape, &c));
	SIFT_CHECK(c.row_count == nspills + 1 && c.leaf[0].sum == (int64) nspills * (nspills + 1) / 2 + 7);
	sift_scube_free(&c);
	SIFT_CHECK(sift_scope_entity_month_cube(&m, 1, SIFT_SCOPE_NO_MONTH, 0, false, true, shape, &c));
	SIFT_CHECK(c.row_count == (nspills + 1) / 2 && c.leaf[0].sum == (int64) c.row_count * c.row_count);
	sift_scube_free(&c);
	sift_scpool_close(&pool);
	SIFT_CHECK(pgshim_buffile_live() == 0);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return bytes;
}

static void
check_slot_budget(void)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "entity month budget test", ALLOCSET_DEFAULT_SIZES);
	SiftEntityMonthAcc *a = sift_em_begin(cx, (SiftScopeShape) {.nmeas = 1}, NULL, 2 * 1024 * 1024, 0);
	SiftScopeRows r = {0};
	uint32		n = 0;

	while (a->nruns == 0 && n < 25000)
		sift_em_add_row(a, ++n, &r, 0, 0);
	SIFT_CHECKF(a->nruns == 1 && n > 19000 && em_mem_used(a) <= a->budget,
				"first spill at %u rows with %zu of %zu bytes reserved", n, em_mem_used(a), a->budget);
	sift_em_drop(a);
	MemoryContextDelete(cx);
}

static void
check_dim_budget(void)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "entity month dimension test", ALLOCSET_DEFAULT_SIZES);
	SiftScopeShape shape = {.nmeas = 1,.ndims = 1};
	SiftEntityMonthAcc *a = sift_em_begin(cx, shape, NULL, 2 * 1024 * 1024, 0);
	SiftScopeCubeAcc c;
	int64		value = 10, key = 0;
	SiftScopeRows r = {.meas = {&value},.dim = {&key}};
	Size		one = sift_rec_size(&shape, 1);
	uint32		limit;

	sift_scube_init(&c, shape);
	sift_scube_add_row(&c, &r, 0, NULL, NULL);
	sift_em_add_cube(a, 0, SIFT_SCOPE_NO_MONTH, 0, &c);
	sift_em_add_cube(a, 0, SIFT_SCOPE_NO_MONTH, 0, &c);
	SIFT_CHECKF(a->dim_bytes == one, "two cubes with one shared dimension key reserve %zu bytes, expected %zu", a->dim_bytes, one);
	limit = sift_dim_limit(&em_slot_dims(a, 0)[0]);
	for (key = 1; key <= limit; key++)
		sift_em_add_row(a, 0, &r, 0, 0);
	SIFT_CHECK(em_slot_dims(a, 0)[0].overflow);
	SIFT_CHECKF(a->dim_bytes == 0, "overflowed dimensions reserve %zu bytes", a->dim_bytes);
	sift_scube_free(&c);
	sift_em_drop(a);
	MemoryContextDelete(cx);
}

int
main(void)
{
	const uint64 small = spill_case(35);
	const uint64 large = spill_case(515);

	printf("entity-month spill writes: 35 spills=%llu bytes, 515 spills=%llu bytes\n",
		   (unsigned long long) small, (unsigned long long) large);
	SIFT_CHECKF(large <= 30 * small, "15x more spills must write at most 30x the bytes");
	check_slot_budget();
	check_dim_budget();
	return sift_check_summary();
}
