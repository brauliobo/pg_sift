#include "postgres.h"

#include "col/f1/setsum.h"
#include "test/common/check.h"

static int
summary_size(const int64 *keys, uint32 n, Size budget)
{
	uint64		none[SIFT_COL_NWORDS(2048)] = {0};
	SiftCPaggCol col = {.key = keys, .nulls = none, .ovf = none, .n = n, .ready = true};
	StringInfoData out;
	int			size;

	initStringInfo(&out);
	size = sift_cset_build_pres(&col, budget, &out) ? out.len : -1;
	pfree(out.data);
	return size;
}

int
main(void)
{
	int64		sparse[400], runs[2000];
	uint32		n = 0;

	for (int i = 1; i <= lengthof(sparse); i++)
		sparse[i - 1] = i * 100000;
	for (int i = 1; i <= 4000; i++)
		if (i % 100 < 50)
			runs[n++] = i;
	SIFT_CHECK(n == lengthof(runs));
	SIFT_CHECK(summary_size(sparse, lengthof(sparse), 0) == -1);
	SIFT_CHECK(summary_size(sparse, lengthof(sparse), 1) == -1);
	SIFT_CHECK(summary_size(sparse, lengthof(sparse), 16) == -1);
	SIFT_CHECK(summary_size(runs, n, 0) == -1);
	SIFT_CHECK(summary_size(runs, n, 16) == -1);
	SIFT_CHECK(summary_size(runs, n, 24) == -1);
	SIFT_CHECK(summary_size(runs, n, 4096) == 520);
	SIFT_CHECK(summary_size(NULL, 0, 4096) == -1);
	return 0;
}
