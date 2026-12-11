#include "postgres.h"

#include "core/memtrack.h"
#include "core/spool_cases.h"
#include "test/common/check.h"

#include "core/spool.c"

static Size test_maint_budget = 1024 * 1024;

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	SIFT_CHECK(cls == SIFT_BUDGET_MAINT_MEM && nparticipants == 1 && noperators == 1);
	return test_maint_budget;
}

/* A spool past its share keeps the share in memory and writes only the bytes beyond it to its file, and reads all of them back in order */
static void
spills_the_excess(SiftSpool *sp, Size share, int writes)
{
	uint8		buf[1000];

	for (int w = 0; w < writes; w++)
	{
		for (size_t i = 0; i < sizeof(buf); i++)
			buf[i] = w * 7 + i;
		sift_spool_write(sp, buf, sizeof(buf));
	}
	SIFT_CHECK(sp->ref.mem == Min((Size) writes * sizeof(buf), share) && (sp->file != NULL) == ((Size) writes * sizeof(buf) > share));
	sift_spool_rewind(sp);
	for (int w = 0; w < writes; w++)
	{
		sift_spool_read(sp, buf, sizeof(buf));
		for (size_t i = 0; i < sizeof(buf); i++)
			SIFT_CHECK(buf[i] == (uint8) (w * 7 + i));
	}
}

int
main(void)
{
	static const uint64 counts[] = {0, 1, 4095, 4096, 32768, 32769, 1000000};
	SiftSpool  *sp;

	for (size_t i = 0; i < lengthof(counts); i++)
		SIFT_CHECK(spool_roundtrip(counts[i]));

	sp = sift_spool_budget(4096);
	spills_the_excess(sp, 4096, 10);
	sift_spool_close(sp);
	{
		SiftSpoolPool pool = {.budget = 6000};
		SiftSpool  *first = sift_spool_pool(&pool);
		SiftSpool  *second;

		spills_the_excess(first, 6000, 4);
		second = sift_spool_pool(&pool);
		spills_the_excess(second, 6000 - 4096, 3);
		sift_spool_close(first);
		sift_spool_close(second);
		SIFT_CHECK(pool.used == 0);
	}

	test_maint_budget = (Size) 64ULL * 1024 * 1024 * 1024;
	sp = sift_spool_begin();
	SIFT_CHECK(sp->max <= MaxAllocSize);
	sift_spool_close(sp);
	return 0;
}
