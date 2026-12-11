/*
 * test/unit/col/f2/cube/pool.c - a scope pool that spilled to its temp file (col/f2/cube/pool.c) reads back what was appended, and a block whose
 * offsets span more than the block they name (a damaged file) is an error naming the block, before the pool reads that span.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "col/f2/cube/pool.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#define RAW_LEN		(3 * SIFT_SCOPE_SPILL_BLK + 100)

static char raw[RAW_LEN];
static char got[RAW_LEN];
static SiftScopePool pool;

static void
read_all(void *arg)
{
	sift_scpool_read(&pool, 0, RAW_LEN, got);
}

/* Reads the pool with the span of block 1 set to span: true when the read ended in the error that names the block */
static bool
read_with_span(uint64 span)
{
	const uint64 end = pool.spill.blk_off[2];
	bool		ok;

	memset(pool.spill.rlru, 0, sizeof(pool.spill.rlru));
	pool.spill.blk_off[2] = pool.spill.blk_off[1] + span;
	ok = pgshim_try(read_all, NULL);
	pool.spill.blk_off[2] = end;
	return !ok && strstr(pgshim_errmsg, "scope pool: block 1 spans") != NULL;
}

static void
read_borrowed(void *arg, uint64 off, uint64 len, void *dst)
{
	uint64	   *bytes = arg;

	*bytes += len;
	memcpy(dst, raw + off, len);
}

static void
borrowed_ranges(void)
{
	SiftScopePool child, outer;
	uint64		bytes = 0;
	const SiftScopeSection src = {.off = 1,.len = RAW_LEN - 1,.read = read_borrowed,.arg = &bytes};
	SiftScopeSection sec;

	sift_scpool_init(&child, CurrentMemoryContext, 8);
	sift_scpool_init(&outer, CurrentMemoryContext, 8);
	child.borrow_source = outer.borrow_source = &bytes;
	sift_scpool_append(&child, raw, 1);
	SIFT_CHECK(sift_scpool_borrow(&child, &src, 0, RAW_LEN - 20));
	SIFT_CHECK(sift_scpool_borrow(&child, &src, RAW_LEN - 20, 10));
	sift_scpool_append(&child, raw + RAW_LEN - 9, 9);
	sec = sift_scpool_section(&child);
	SIFT_CHECK(sift_scpool_borrow(&outer, &sec, 0, RAW_LEN));
	sift_scpool_close(&child);
	sec = sift_scpool_section(&outer);
	SIFT_CHECK(bytes == 0 && outer.spill.file != NULL && outer.owned_len == 10);
	SIFT_CHECK(sift_scpool_same_source(&sec, 1, RAW_LEN - 10, &bytes, 1));
	SIFT_CHECK(!sift_scpool_same_source(&sec, 0, RAW_LEN, &bytes, 0));
	sift_scpool_read(&outer, 0, RAW_LEN, got);
	SIFT_CHECK(bytes == RAW_LEN - 10 && memcmp(raw, got, RAW_LEN) == 0);
	sift_scpool_close(&outer);
}

int
main(void)
{
	for (int i = 0; i < RAW_LEN; i++)
		raw[i] = (char) (i % 61);
	sift_scpool_init(&pool, CurrentMemoryContext, BLCKSZ);
	sift_scpool_append(&pool, raw, RAW_LEN);
	SIFT_CHECKF(pool.spill.file != NULL && pool.spill.nblks == 3 && (pool.spill.blk_lz4[1] & 1), "the pool spilled %u blocks", pool.spill.nblks);
	SIFT_CHECKF(pgshim_try(read_all, NULL) && memcmp(raw, got, RAW_LEN) == 0, "the pool reads back what was appended");
	SIFT_CHECKF(read_with_span((uint64) 1 << 30), "a block spanning 1 GiB is an error naming the block");
	SIFT_CHECKF(read_with_span(SIFT_SCOPE_SPILL_BLK), "a compressed block as long as its raw bytes is an error naming the block");
	SIFT_CHECKF(read_with_span(0), "a compressed block of no bytes is an error naming the block");
	pool.spill.blk_lz4[1] = 0;
	SIFT_CHECKF(read_with_span(SIFT_SCOPE_SPILL_BLK - 1), "a raw block shorter than a block is an error naming the block");
	sift_scpool_close(&pool);
	borrowed_ranges();
	return sift_check_summary();
}
