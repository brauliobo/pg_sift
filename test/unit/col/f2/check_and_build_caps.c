/*
 * test/unit/col/f2/check_and_build_caps.c - unit checks for:
 *   1) window_bit() in col/f2/check.c at blk - from = 15,000,000 (past 2^32 bits)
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
test_window_bit_wide(void)
{
	HeapWindow	w = {.from = 100,.nblocks = 20000000};
	ItemPointerData tid;
	uint64		bit = 0;

	ItemPointerSet(&tid, 15000100, FirstOffsetNumber);
	SIFT_CHECK(window_bit(&w, &tid, &bit));
	SIFT_CHECKF(bit == (uint64) 15000000 * SIFT_MAX_OFFSET,
				"window_bit at blk-from=15M returned %llu, expected %llu",
				(unsigned long long) bit, (unsigned long long) ((uint64) 15000000 * SIFT_MAX_OFFSET));
	SIFT_CHECK(bit > PG_UINT32_MAX);

	ItemPointerSet(&tid, 15000100, SIFT_MAX_OFFSET);
	SIFT_CHECK(window_bit(&w, &tid, &bit));
	SIFT_CHECK(bit == (uint64) 15000000 * SIFT_MAX_OFFSET + SIFT_MAX_OFFSET - FirstOffsetNumber);

	w.from = MaxBlockNumber - 5;
	w.nblocks = 100;
	ItemPointerSet(&tid, MaxBlockNumber, FirstOffsetNumber);
	SIFT_CHECK(window_bit(&w, &tid, &bit));
	SIFT_CHECK(bit == (uint64) 5 * SIFT_MAX_OFFSET);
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

	test_window_bit_wide();
	test_build_target_parts_512g();
	return sift_check_summary();
}
