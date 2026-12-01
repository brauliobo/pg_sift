#include "postgres.h"

#include "core/memtrack.h"
#include "core/spool_cases.h"
#include "test/common/check.h"

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	SIFT_CHECK(cls == SIFT_BUDGET_MAINT_MEM && nparticipants == 1 && noperators == 1);
	return 1024 * 1024;
}

int
main(void)
{
	static const uint64 counts[] = {0, 1, 4095, 4096, 32768, 32769, 1000000};

	for (size_t i = 0; i < lengthof(counts); i++)
		SIFT_CHECK(spool_roundtrip(counts[i]));
	return 0;
}
