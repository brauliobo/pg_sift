/*
 * test/unit/col/granule/filter_validity.c - col/granule/filter.c: the validity of a chunk of a full granule as row bits fills exactly the SIFT_CFILT_WORDS words of a row mask: the word past
 * them, a canary, is never written.
 */
#include "postgres.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/granule/filter.c"

#define CANARY UINT64CONST(0xC0DEC0DEC0DEC0DE)

int
main(void)
{
	static const int rows[] = {SIFT_GRANULE_ROWS, SIFT_GRANULE_ROWS - 1, 65, 64, 1};

	for (size_t i = 0; i < lengthof(rows); i++)
	{
		uint8	   *bm = palloc(SIFT_GRANULE_ROWS / 8);
		uint64	   *mask = palloc(sizeof(uint64) * (SIFT_CFILT_WORDS + 1));
		SiftChunk	c = {.nrows = rows[i],.validity = bm};
		uint32		nwords = (rows[i] + 63) / 64;

		memset(bm, 0xA5, SIFT_GRANULE_ROWS / 8);
		mask[SIFT_CFILT_WORDS] = CANARY;
		validity_words(&c, mask);
		SIFT_CHECKF(mask[SIFT_CFILT_WORDS] == CANARY, "%d rows: the word past the mask was written", rows[i]);
		for (uint32 w = 0; w < nwords; w++)
			SIFT_CHECKF(sift_pc64(mask[w]) == (w + 1 < nwords || rows[i] % 64 == 0 ? 32 : sift_pc64(UINT64CONST(0xA5A5A5A5A5A5A5A5) & ((UINT64CONST(1) << (rows[i] % 64)) - 1))),
						"%d rows: word %u", rows[i], w);
		pfree(mask);
		pfree(bm);
	}
	return sift_check_summary();
}
