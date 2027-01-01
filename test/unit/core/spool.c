#include "postgres.h"

#include "core/cachebudget.h"
#include "core/sift.h"
#include "core/ffi.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

/* A spool past its share keeps the share in memory and writes only the bytes beyond it to its file, and reads all of them back in order */
static void
spills_the_excess(SiftSpool *sp, Size share, int writes)
{
	uint8		buf[1000];

	for (int w = 0; w < writes; w++)
	{
		for (size_t i = 0; i < sizeof(buf); i++)
			buf[i] = w * 7 + i;
		sift_spool_write(sp, buf, sizeof(buf));
	}
	SIFT_CHECK(sift_spool_len(sp) - sift_spool_temp_bytes(sp) == Min((Size) writes * sizeof(buf), share) &&
			   sift_spool_spilled(sp) == ((Size) writes * sizeof(buf) > share));
	sift_spool_rewind(sp);
	for (int w = 0; w < writes; w++)
	{
		sift_spool_read(sp, buf, sizeof(buf));
		for (size_t i = 0; i < sizeof(buf); i++)
			SIFT_CHECK(buf[i] == (uint8) (w * 7 + i));
	}
}

/* A write goes to the end of the spool wherever the last read stopped, and the next read goes on from there */
static void
appends_after_a_read(SiftSpool *sp, int before, int read, int after)
{
	int			value;

	for (int i = 0; i < before; i++)
		sift_spool_write(sp, (const uint8 *) &i, sizeof(i));
	sift_spool_rewind(sp);
	for (int i = 0; i < before + after; i++)
	{
		if (i == read)
			for (int next = before; next < before + after; next++)
				sift_spool_write(sp, (const uint8 *) &next, sizeof(next));
		sift_spool_read(sp, (uint8 *) &value, sizeof(value));
		SIFT_CHECK(value == i);
	}
	sift_spool_close(sp);
}

int
main(void)
{
	static const uint64 counts[] = {0, 1, 4095, 4096, 32768, 32769, 1000000};
	SiftSpool  *sp;

	pgshim_keep();
	pgshim_xact_begin();
	for (size_t i = 0; i < lengthof(counts); i++)
		SIFT_CHECK(spool_roundtrip(counts[i]));

	sp = sift_spool_budget(4096);
	spills_the_excess(sp, 4096, 10);
	sift_spool_close(sp);
	{
		SiftSpoolPool pool = {.budget = 6000};
		SiftSpool  *first = sift_spool_pool(&pool);
		SiftSpool  *second;

		spills_the_excess(first, 6000, 4);
		second = sift_spool_pool(&pool);
		spills_the_excess(second, 6000 - 4096, 3);
		sift_spool_close(first);
		sift_spool_close(second);
		SIFT_CHECK(pool.used == 0);
	}

	appends_after_a_read(sift_spool_budget(4096), 100, 7, 100);
	appends_after_a_read(sift_spool_budget(4096), 100, 7, 3000);
	appends_after_a_read(sift_spool_budget(4096), 3000, 7, 100);
	appends_after_a_read(sift_spool_budget(4096), 3000, 2000, 100);
	appends_after_a_read(sift_spool_budget(4096), 3000, 0, 100);

	sp = sift_spool_budget((Size) 64ULL * 1024 * 1024 * 1024);
	sift_spool_write(sp, "ok", 2);
	SIFT_CHECK(sift_spool_len(sp) == 2 && !sift_spool_spilled(sp));
	sift_spool_close(sp);
	pgshim_xact_end();
	return 0;
}
