/*
 * test/unit/bm25/kernels/attr_window.c - the bytes the SIMD kernels may touch past their inputs: an INCLUDE column table of exactly unk + 1 +
 * SIFT_KERN_PAD bytes, against a page no access may touch (a gather is not seen by ASan), read by attr_mask under codes up to the lane width (the
 * lanes past nslots included), and tf_decode writing a group into a sift_simd_window of the group's size, which ASan watches.
 */
#include "postgres.h"

#include <sys/mman.h>
#include <unistd.h>

#include "common/pg_prng.h"

#include "bm25/kernels/kernels.h"

#include "test/common/check.h"

static inline uint8 *
sift_simd_window(MemoryContext cx, uint8 **buf, Size *cap, Size n)
{
	if (n + SIFT_KERN_PAD > *cap)
	{
		const Size	grown = Max(2 * *cap, n + SIFT_KERN_PAD);

		sift_regrow_safe(cx, *buf, *cap, grown, 1);
	}
	memset(*buf + n, 0, SIFT_KERN_PAD);
	return *buf;
}


#define ROW_BYTES	(512 * 16 / 8 + SIFT_KERN_PAD)

/* n bytes that end where 64 kB no access may touch (more than any code of 16 bits reaches) start */
static uint8 *
guarded(Size n, uint8 **map, Size *maplen)
{
	Size		page = (Size) sysconf(_SC_PAGESIZE),
				guard = 65536 + page;

	*maplen = page + guard;
	*map = mmap(NULL, *maplen, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	SIFT_CHECK(*map != MAP_FAILED && n <= page && mprotect(*map + page, guard, PROT_NONE) == 0);
	return *map + page - n;
}

static void
attr_table_tight(const SiftKernels *k, pg_prng_state *rs)
{
	for (int round = 0; round < 200; round++)
	{
		int			width = 12 + round % 5,
					nslots = 1 + pg_prng_uint32(rs) % 512;
		uint64		unk = 1 + pg_prng_uint32(rs) % 64;
		uint8	   *map,
				   *table,
				   *row = malloc(ROW_BYTES);
		Size		maplen;
		SiftAttrCodes c = {unk + 1, unk + 1, unk + 1, unk + 1, unk, NULL};
		uint64		want[SIFT_OFFMASK_WORDS],
					got[SIFT_OFFMASK_WORDS];

		c.table = table = guarded(unk + 1 + SIFT_KERN_PAD, &map, &maplen);
		for (uint64 i = 0; i <= unk + SIFT_KERN_PAD; i++)
			table[i] = i <= unk && pg_prng_uint32(rs) % 2;
		table[unk] = 1;
		for (int i = 0; i < ROW_BYTES; i++)
			row[i] = 0xFF;
		for (int s = 0; s < nslots; s++)
		{
			uint64		code = pg_prng_uint32(rs) % (unk + 1),
						bit = (uint64) s * width;

			for (int b = 0; b < width; b++, bit++)
				row[bit >> 3] = (row[bit >> 3] & ~(1 << (bit & 7))) | ((code >> b & 1) << (bit & 7));
		}
		memset(want, 0xFF, sizeof(want));
		memset(got, 0xFF, sizeof(got));
		sift_kernels_scalar.attr_mask(want, row, width, nslots, &c);
		k->attr_mask(got, row, width, nslots, &c);
		SIFT_CHECKF(memcmp(want, got, sizeof(got)) == 0, "attr_mask differs from scalar: width %d nslots %d unk %lu", width, nslots,
					(unsigned long) unk);
		munmap(map, maplen);
		free(row);
	}
}

static void
tf_decode_in_window(const SiftKernels *k)
{
	MemoryContext cx = AllocSetContextCreate(CurrentMemoryContext, "window", ALLOCSET_DEFAULT_SIZES);
	uint8	   *buf = NULL;
	Size		cap = 0;
	uint8		l1[64] = {0},
				nib[SIFT_KERN_PAD] = {0},
				esc[SIFT_KERN_PAD] = {0};

	for (uint32 n = 1; n <= 200; n += 7)
	{
		SiftTfPos	pos = {0};
		uint8	   *tf = sift_simd_window(cx, &buf, &cap, n);

		SIFT_CHECKF(cap >= n + SIFT_KERN_PAD, "window of %u bytes holds %zu", n, cap);
		for (int i = 0; i < SIFT_KERN_PAD; i++)
			SIFT_CHECKF(tf[n + i] == 0, "window pad byte %d of %u is %d", i, n, tf[n + i]);
		k->tf_decode(tf, l1, nib, esc, &pos, n);
		SIFT_CHECKF(tf[0] == 1 && tf[n - 1] == 1 && pos.rank == n, "tf_decode of %u ones gave %d..%d rank %u", n, tf[0], tf[n - 1], pos.rank);
	}
	MemoryContextDelete(cx);
}

int
main(void)
{
	const SiftKernels *tabs[3];
	pg_prng_state rs;

	sift_cpu_init();
	sift_kernels_init();
	tabs[0] = &sift_kernels_scalar;
	tabs[1] = sift_kernels_for(SIFT_SIMD_AVX2);
	tabs[2] = sift_kernels_for(SIFT_SIMD_AVX512);
	pg_prng_seed(&rs, 7);
	for (int t = 0; t < lengthof(tabs); t++)
		if (tabs[t])
		{
			attr_table_tight(tabs[t], &rs);
			tf_decode_in_window(tabs[t]);
		}
	return sift_check_summary();
}
