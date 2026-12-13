/*
 * test/unit/col/f2/cube/pool.c - a scope pool that spilled to its temp file (col/f2/cube/pool.c) reads back what was appended, and a block whose
 * offsets span more than the block they name (a damaged file) is an error naming the block, before the pool reads that span.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#include "col/f2/cube/pool.c"

#include "test/common/check.h"
#include "test/common/pgshim.h"

int			temp_file_limit = -1;

#define RAW_LEN		(3 * SIFT_SCOPE_POOL_BLK + 100)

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

typedef struct SharedAppendArg
{
	SiftScopePool *p;
	const char *buf;
	uint64		len;
} SharedAppendArg;

static void
append_chunk(void *arg)
{
	SharedAppendArg *a = arg;

	sift_scpool_append(a->p, a->buf, a->len);
}

static void
shared_budget_multi_pool(void)
{
	const uint64 budget_bytes = 8U * 1024U * 1024U;
	const uint64 chunk_len = 64U * 1024U;
	SiftScopePoolBudget shared = {.limit = budget_bytes};
	SiftScopePool pools[4];
	char	   *chunk = palloc0(chunk_len);
	int			saved = temp_file_limit;
	bool		refused = false;
	uint64		appends = 0;

	pgshim_buffile_reset_stats();
	temp_file_limit = 0;
	for (int i = 0; i < 4; i++)
	{
		sift_scpool_init(&pools[i], CurrentMemoryContext, budget_bytes);
		sift_scpool_attach_budget(&pools[i], &shared);
	}
	/* Fill all 4 pools concurrently: combined memory must never exceed the 8 MiB shared budget */
	for (uint64 step = 0; step < 256 && !refused; step++)
	{
		SharedAppendArg arg = {.p = &pools[step % 4], .buf = chunk, .len = chunk_len};

		if (pgshim_try(append_chunk, &arg))
			appends++;
		else
		{
			SIFT_CHECKF(strstr(pgshim_errmsg, "temp_file_limit = 0") != NULL,
						"unexpected error on shared budget overflow: %s", pgshim_errmsg);
			refused = true;
		}
		SIFT_CHECKF(shared.used <= shared.limit && shared.peak <= shared.limit,
					"shared pool budget exceeded: used=%llu peak=%llu limit=%llu",
					(unsigned long long) shared.used, (unsigned long long) shared.peak,
					(unsigned long long) shared.limit);
	}
	SIFT_CHECKF(refused && appends > 0 && pgshim_buffile_live() == 0,
				"expected refusal with 0 temp files (refused=%d appends=%llu live=%zu)",
				refused, (unsigned long long) appends, pgshim_buffile_live());
	/* Closing one pool returns its share to the shared budget */
	{
		const uint64 before = shared.used;

		sift_scpool_close(&pools[0]);
		SIFT_CHECK(shared.used < before);
	}
	/* With temp files allowed, exceeding the shared budget spills instead of raising an error */
	temp_file_limit = -1;
	{
		bool		spilled = false;

		for (uint64 step = 0; step < 128 && !spilled; step++)
		{
			SiftScopePool *p = &pools[1 + (step % 3)];

			sift_scpool_append(p, chunk, chunk_len);
			if (p->spill.file != NULL)
				spilled = true;
			SIFT_CHECK(shared.used <= shared.limit && shared.peak <= shared.limit);
		}
		SIFT_CHECKF(spilled, "expected spill when temp files are allowed");
	}
	for (int i = 1; i < 4; i++)
		sift_scpool_close(&pools[i]);
	SIFT_CHECK(shared.used == 0 && pgshim_buffile_live() == 0);
	pfree(chunk);
	temp_file_limit = saved;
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
	SIFT_CHECKF(read_with_span(SIFT_SCOPE_POOL_BLK), "a compressed block as long as its raw bytes is an error naming the block");
	SIFT_CHECKF(read_with_span(0), "a compressed block of no bytes is an error naming the block");
	pool.spill.blk_lz4[1] = 0;
	SIFT_CHECKF(read_with_span(SIFT_SCOPE_POOL_BLK - 1), "a raw block shorter than a block is an error naming the block");
	sift_scpool_close(&pool);
	borrowed_ranges();
	shared_budget_multi_pool();
	return sift_check_summary();
}
