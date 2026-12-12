/*
 * test/unit/col/f2/check_and_build_caps.c - unit checks for:
 *   1) the heap TID set in col/f2/check.c retains whole heap blocks below the cut, even at large block numbers
 *   2) build_target_parts() in col/f2/build/build.c exceeding 1024 for a 512 GiB estimate
 *      and staying bounded by SIFT_BUILD_MAX_PARTS, capacity / 2, and MaxAllocSize / sizeof(SiftF2BuildRange).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/check.c"
#include "col/f2/build/build.c"

int64_t		sift_limit_eff[SIFT_LIM_COUNT];
int			temp_file_limit = -1;
bool		sift_test_build_gate = false;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return parent;
}

static void
test_heap_tid_cut(void)
{
	const uint64 lo = UINT64CONST(15000100) << 16;
	const uint64 hi = (uint64) MaxBlockNumber << 16;
	uint64		tids[] = {hi + 1, lo + 2, lo + 1, hi + 2};
	HeapTids	set = {.tids = tids,.n = lengthof(tids),.cap = lengthof(tids),.cut = InvalidBlockNumber};

	tids_cut(&set);
	SIFT_CHECK(set.cut == MaxBlockNumber);
	SIFT_CHECK(set.n == 2);
	SIFT_CHECK(set.tids[0] == lo + 1);
	SIFT_CHECK(set.tids[1] == lo + 2);
}

static void
test_build_target_parts_512g(void)
{
	double		est_512g = 512.0 * 1024.0 * 1024.0 * 1024.0;
	double		est_16t = 16.0 * 1024.0 * 1024.0 * 1024.0 * 1024.0;
	Size		budget = (Size) 256 << 20;
	int			target_512g;
	int			target_16t;
	int			alloc_cap = (int) (MaxAllocSize / sizeof(SiftF2BuildRange));

	target_512g = build_target_parts(est_512g, est_512g * 2.0, 4000000000.0, budget, 1, 100.0, SIFT_BUILD_SAMPLE_ROWS);
	SIFT_CHECKF(target_512g > 1024, "512 GiB estimate target=%d must exceed 1024", target_512g);
	SIFT_CHECKF(target_512g == 4096, "512 GiB estimate target=%d, expected 4096", target_512g);

	target_16t = build_target_parts(est_16t, est_16t * 2.0, 1e11, budget, 1, 100.0, 262144);
	SIFT_CHECKF(target_16t == Min(65536, alloc_cap), "16 TiB estimate target=%d must hit 65536 cap", target_16t);
}

int
main(void)
{
	sift_limit_eff[SIFT_LIM_f2_granule_rows] = SIFT_GRANULE_ROWS;
	sift_limit_eff[SIFT_LIM_rowbuf_rows] = ROWBUF_MAX_ROWS;
	sift_limit_eff[SIFT_LIM_rowbuf_elems] = ROWBUF_MAX_ELEMS;

	test_heap_tid_cut();
	test_build_target_parts_512g();
	return sift_check_summary();
}
