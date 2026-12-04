/*
 * test/unit/col/f2/cube/pool.c - a scope pool that spilled to its temp file (col/f2/cube/pool.c) reads back what was appended, and a block whose
 * offsets span more than the block they name (a damaged file) is an error naming the block, before the pool reads that span.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "col/f2/cube/pool.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#define RAW_LEN		(3 * SIFT_SCPOOL_BLK + 100)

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
	const uint64 end = pool.blk_off[2];
	bool		ok;

	pool_cache_reset(&pool);
	pool.blk_off[2] = pool.blk_off[1] + span;
	ok = pgshim_try(read_all, NULL);
	pool.blk_off[2] = end;
	return !ok && strstr(pgshim_errmsg, "scope pool: block 1 spans") != NULL;
}

int
main(void)
{
	for (int i = 0; i < RAW_LEN; i++)
		raw[i] = (char) (i % 61);
	sift_scpool_init(&pool, CurrentMemoryContext, BLCKSZ);
	sift_scpool_append(&pool, raw, RAW_LEN);
	SIFT_CHECKF(pool.file != NULL && pool.nblks == 3 && (pool.blk_flags[1] & 1), "the pool spilled %u blocks", pool.nblks);
	SIFT_CHECKF(pgshim_try(read_all, NULL) && memcmp(raw, got, RAW_LEN) == 0, "the pool reads back what was appended");
	SIFT_CHECKF(read_with_span((uint64) 1 << 30), "a block spanning 1 GiB is an error naming the block");
	SIFT_CHECKF(read_with_span(SIFT_SCPOOL_BLK), "a compressed block as long as its raw bytes is an error naming the block");
	SIFT_CHECKF(read_with_span(0), "a compressed block of no bytes is an error naming the block");
	pool.blk_flags[1] = 0;
	SIFT_CHECKF(read_with_span(SIFT_SCPOOL_BLK - 1), "a raw block shorter than a block is an error naming the block");
	sift_scpool_close(&pool);
	return sift_check_summary();
}
