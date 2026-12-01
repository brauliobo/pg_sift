/*
 * test/unit/bm25/post_bounds_huge.c - LIST sift_post_bounds (bm25/posting/posting.c):
 * when df >= 268.4M, sift_post_bounds computes sift_cur_gid_span first and allocates
 * <= Min(df, hi - lo + 1) with MemoryContextAllocHuge instead of palloc(df * 4).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/posting/posting.c"

static void
write_varint(uint8 **pp, uint64 v)
{
	uint8	   *p = *pp;

	while (v >= 0x80)
	{
		*p++ = (uint8) (v | 0x80);
		v >>= 7;
	}
	*p++ = (uint8) v;
	*pp = p;
}

/* Dense LIST blob with n postings (multiple of 256) starting at key 0 with step 1 (ob = 9) */
static uint8 *
make_dense_list_blob(uint32 n, Size *out_len)
{
	uint32		nblks = n / SIFT_LIST_BLOCK;
	/* Header (<= 10B) + per block: d(1B) + u1(2B) + 64B high bits + SIFT_KERN_PAD */
	Size		cap = 16 + (Size) nblks * 67 + SIFT_KERN_PAD;
	uint8	   *blob = MemoryContextAllocHuge(CurrentMemoryContext, cap);
	uint8	   *p = blob;

	*p++ = SIFT_LIST;
	*p++ = SIFT_LIST_OB_MAX;
	write_varint(&p, n);
	for (uint32 b = 0; b < nblks; b++)
	{
		*p++ = b == 0 ? 0 : 1;	/* d */
		*p++ = 0xFF;			/* u1 = 255 -> u = 256, l = 0 */
		*p++ = 0x01;
		/* 256 high bits: 1 bit per posting at offset 0..255 (32 bytes of 0xFF, 32 bytes of 0x00) */
		memset(p, 0xFF, 32);
		memset(p + 32, 0x00, 32);
		p += 64;
	}
	memset(p, 0, SIFT_KERN_PAD);
	*out_len = (Size) (p - blob);
	return blob;
}

static void
check_span_clamp(void *arg)
{
	uint32		df = 1050000u * SIFT_LIST_BLOCK;	/* 268,800,000 >= 268.4M: df * 4 > MaxAllocSize */
	Size		len;
	uint8	   *blob = make_dense_list_blob(df, &len);
	SiftTermInfo info = {.df = df, .flags = SIFT_TERM_SPARSE | SIFT_TERM_ALL_TF1,
						 .post_len = (uint32) len, .codec_len = (uint32) len, .max_bound = 200};
	SiftPostingCursor *c = sift_post_open_blob(&info, blob, CurrentMemoryContext);
	int			n = 0;
	const SiftGroupBounds *gb = sift_post_bounds(c, &n);
	uint32		want_hi = (uint32) (((uint64) df - 1) >> SIFT_LIST_OB_MAX >> SIFT_GROUP_SHIFT);

	SIFT_CHECKF(n == (int) (want_hi + 1), "expected %u superblocks, got %d", want_hi + 1, n);
	SIFT_CHECKF(gb[0].gid == 0 && gb[n - 1].gid == want_hi,
				"expected gid range [0, %u], got [%u, %u]", want_hi, gb[0].gid, gb[n - 1].gid);
	SIFT_CHECKF(gb[0].bound == 200 && gb[n - 1].blk_bound[0] == 200, "bound mismatch");
}

int
main(void)
{
	SIFT_CHECKF(pgshim_try(check_span_clamp, NULL), "sift_post_bounds failed for df >= 268.4M: %s", pgshim_errmsg);
	pgshim_reset();
	return sift_check_summary();
}
