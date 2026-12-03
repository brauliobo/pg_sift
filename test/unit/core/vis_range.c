/*
 * test/unit/core/vis_range.c - a range of heap pages is all-visible for a scan (core/visibility/visibility.c) only when every page of it has its bit in the map: a page past the heap the
 * scan began with has no bit the scan may trust, so a range that reaches it says no, though the pages before it are all-visible (R2-B4-08). The superblock mask and the bits of
 * listed blocks, which a scan asks when the range says no, keep the same rule.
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

/* The all-visible bit (the even one) of each of the 64 pages of 16 map bytes */
static void
vm_allvisible(uint64 *pagemask, const uint8 *vmbytes)
{
	for (int w = 0; w < SIFT_PAGEMASK_WORDS; w++)
	{
		pagemask[w] = 0;
		for (int p = 0; p < 64; p++)
			pagemask[w] |= (uint64) ((vmbytes[16 * w + p / 4] >> (p % 4 * 2)) & 1) << p;
	}
}

static const SiftKernels test_kern = {.vm_allvisible = vm_allvisible};
const SiftKernels *sift_kern = &test_kern;

typedef struct RangeCase
{
	BlockNumber lo;
	BlockNumber hi;
	bool		want;
} RangeCase;

/* The superblocks of a heap that ends inside the second one: the first all-visible, the second up to the end, the third none */
static void
check_sb_mask(SiftVis *v)
{
	uint64		mask[SIFT_PAGEMASK_WORDS];

	v->heap_nblocks = SIFT_SB_PAGES + 70;
	for (uint32 sb = 0; sb < 3; sb++)
	{
		uint64		pages = 0;

		sift_vis_sb_mask(v, sb, mask);
		for (int w = 0; w < SIFT_PAGEMASK_WORDS; w++)
			pages += __builtin_popcountll(mask[w]);
		SIFT_CHECKF(pages == (sb == 0 ? SIFT_SB_PAGES : sb == 1 ? 70 : 0), "superblock %u of a heap of %u pages: %llu all-visible pages", sb, v->heap_nblocks,
					(unsigned long long) pages);
	}
	SIFT_CHECKF(mask[0] == 0, "a page of superblock 2 past the heap is all-visible");
}

/* Listed blocks: those before the end of the heap all-visible, those past it not */
static void
check_blocks(SiftVis *v)
{
	static const BlockNumber blocks[] = {0, 3, 3, 9, 10, 10, 64, 700};
	uint64		bits[1];

	v->heap_nblocks = 10;
	sift_vis_blocks_allvisible(v, blocks, lengthof(blocks), bits);
	SIFT_CHECKF(bits[0] == 0xF, "blocks of a heap of 10 pages: all-visible bits %#llx, want 0xf", (unsigned long long) bits[0]);
}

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
	check_blocks(&v);
	check_sb_mask(&v);
	return sift_check_summary();
}
