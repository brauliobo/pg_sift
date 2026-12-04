/*
 * test/unit/bm25/corrupt_bounds.c - stored numbers of a segment past what their fields hold (bm25/dict/dict.c, bm25/posblk.c): a df, a blob length or a count of
 * L1 members of a dictionary entry past 32 bits, and a df of 0, are a corrupt dictionary (they were cut to 32 bits and read as a small number); the count of the
 * occurrences of a posting of a position block that is 2^32 - 1 (its count, + 1, wrapped to 0) is a malformed block.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/dict/dict.c"
#include "bm25/posblk.c"

typedef struct Entry
{
	uint8		buf[64];
	uint8	   *at;
	BlockIter	it;
	SiftTermInfo info;
} Entry;

/* an entry of an unpacked block: the term "a", then df, flags, max_bound and the varints of a blob */
static void
entry_begin(Entry *e, uint64 df, uint8 flags)
{
	memset(e, 0, sizeof(*e));
	e->at = e->buf;
	*e->at++ = 0;
	*e->at++ = 1;
	*e->at++ = 'a';
	e->at = sift_put_varint(e->at, df);
	*e->at++ = flags;
	*e->at++ = 7;
}

static void
entry_varint(Entry *e, uint64 v)
{
	e->at = sift_put_varint(e->at, v);
}

static void
next_entry(void *arg)
{
	Entry	   *e = arg;

	e->it = (BlockIter) {.p = e->buf,.end = e->at,.left = 1};
	(void) block_next_impl(&e->it, &e->info, false);
}

static void
check_entry(const char *what, Entry *e, bool ok)
{
	const bool	read = pgshim_try(next_entry, e);

	SIFT_CHECKF(read == ok, "%s: %s", what, read ? "read" : pgshim_errmsg);
	SIFT_CHECKF(read || pgshim_sqlstate == ERRCODE_INDEX_CORRUPTED, "%s: sqlstate %d", what, pgshim_sqlstate);
}

static void
check_dict(void)
{
	Entry		e;

	entry_begin(&e, 3, 0);
	entry_varint(&e, 100);
	entry_varint(&e, 10);
	entry_varint(&e, 2);
	check_entry("a well formed entry", &e, true);
	SIFT_CHECK(e.info.df == 3 && e.info.post_len == 100 && e.info.codec_len == 90 && e.info.nnib == 2);

	entry_begin(&e, (UINT64CONST(1) << 32) + 3, 0);
	entry_varint(&e, 100);
	entry_varint(&e, 10);
	entry_varint(&e, 2);
	check_entry("df past 32 bits", &e, false);

	entry_begin(&e, 0, 0);
	entry_varint(&e, 100);
	entry_varint(&e, 10);
	entry_varint(&e, 2);
	check_entry("df 0", &e, false);

	entry_begin(&e, 3, 0);
	entry_varint(&e, (UINT64CONST(1) << 32) + 100);
	entry_varint(&e, 10);
	entry_varint(&e, 2);
	check_entry("blob length past 32 bits", &e, false);

	entry_begin(&e, 3, 0);
	entry_varint(&e, 100);
	entry_varint(&e, 10);
	entry_varint(&e, UINT64CONST(1) << 32);
	check_entry("L1 members past 32 bits", &e, false);
}

/*
 * One posting with more occurrences (MULTI), no first-value bits, rice parameter 0, and a count written as nb = 31 (31 zeros and a one) and 31 ones: 2^32 - 1.
 * The block claims the bits the count needs to pass the check of the bits it has, which a real block of 512 MB has; only its first bytes are written.
 */
static void
check_posblk_count(void)
{
	const uint32 len = UINT32_C(1) << 29;
	uint8	   *b = MemoryContextAllocHuge(CurrentMemoryContext, (Size) len + 8);
	uint64		bp = 13;
	SiftPosBlk	bk;

	memset(b, 0, 64);
	b[0] = BLK_MULTI;
	b[1] = 1;
	bp += 31;
	b[bp >> 3] |= 1 << (bp & 7);
	for (bp++; bp < 13 + 32 + 31; bp++)
		b[bp >> 3] |= 1 << (bp & 7);
	SIFT_CHECKF(!sift_posblk_open(&bk, b, len, 1), "a count of 2^32 - 1 occurrences opened with count %u", bk.cnt[0]);
	b[(13 + 32 + 30) >> 3] &= ~(1 << ((13 + 32 + 30) & 7));
	SIFT_CHECKF(sift_posblk_open(&bk, b, len, 1) && bk.cnt[0] == UINT32_MAX - (UINT32_C(1) << 30) + 1, "a count of 2^32 - 2^30 - 1 occurrences: %u", bk.cnt[0]);
	pfree(b);
}

int
main(void)
{
	check_dict();
	check_posblk_count();
	return sift_check_summary();
}
