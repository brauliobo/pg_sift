#include "postgres.h"

#include "core/simd_kern.h"
#include "test/common/check.h"

static inline bool
sift_col_bits_any(const uint64 *bits, uint32 n)
{
	for (uint32 w = 0; bits != NULL && w < (n + 63) / 64; w++)
		if (bits[w])
			return true;
	return false;
}


int
main(void)
{
	static const uint32 counts[] = {1, 63, 64, 65, 200, 512, 513, 600, 3000};

	for (size_t i = 0; i < lengthof(counts); i++)
	{
		size_t		words = (counts[i] + 63) / 64;
		uint64	   *bits = malloc((words + SIFT_COL_SELWORDS) * sizeof(*bits));

		SIFT_CHECK(bits != NULL);
		memset(bits, 0, words * sizeof(*bits));
		memset(bits + words, 0xFF, SIFT_COL_SELWORDS * sizeof(*bits));
		SIFT_CHECK(!sift_col_bits_any(bits, counts[i]));
		bits = realloc(bits, words * sizeof(*bits));
		SIFT_CHECK(bits != NULL);
		SIFT_CHECK(!sift_col_bits_any(bits, counts[i]));
		free(bits);
	}
	return 0;
}
