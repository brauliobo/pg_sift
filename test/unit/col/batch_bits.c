#include "postgres.h"

#include "core/simd_kern.h"
#include "test/common/check.h"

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
