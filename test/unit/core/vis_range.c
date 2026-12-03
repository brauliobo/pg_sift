/*
 * test/unit/core/vis_range.c - a range of heap pages is all-visible for a scan (core/visibility/visibility.c) only when every page of it has its bit in the map: a page past the heap the
 * scan began with has no bit the scan may trust, so a range that reaches it says no, though the pages before it are all-visible (R2-B4-08).
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"

#include "core/visibility/visibility.c"

static PGAlignedBlock map_page;
char	   *BufferBlocks = map_page.data;
int			NBuffers = 1;

Buffer
ReadBufferExtended(Relation reln, ForkNumber forkNum, BlockNumber blockNum, ReadBufferMode mode, BufferAccessStrategy strategy)
{
	return 1;
}

BlockNumber
BufferGetBlockNumber(Buffer buffer)
{
	return 0;
}

void
ReleaseBuffer(Buffer buffer)
{
}

typedef struct RangeCase
{
	BlockNumber lo;
	BlockNumber hi;
	bool		want;
} RangeCase;

int
main(void)
{
	static const RangeCase cases[] = {
		{0, 9, true}, {3, 7, true}, {9, 9, true},
		{0, 10, false}, {5, 40, false}, {10, 10, false}, {12, 20, false}, {7, 3, false},
	};
	SiftVis		v = {.use_vm = true,.vm_nblocks = 1,.heap_nblocks = 10,.vmbuf = InvalidBuffer};

	memset(PageGetContents(map_page.data), VM_BYTE_VISIBLE, VM_MAPSIZE);
	for (size_t i = 0; i < lengthof(cases); i++)
		SIFT_CHECKF(sift_vis_range_allvisible(&v, cases[i].lo, cases[i].hi) == cases[i].want, "pages [%u, %u] of a heap of 10 all-visible pages: %s, want %s", cases[i].lo, cases[i].hi,
					cases[i].want ? "no" : "yes", cases[i].want ? "yes" : "no");
	return sift_check_summary();
}
