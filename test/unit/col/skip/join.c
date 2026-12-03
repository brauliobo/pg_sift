/*
 * test/unit/col/skip/join.c - the entries of the parts a join of skipping indexes reads for a key (col/skip/join.c): a filter of another part matches whatever bits for each key
 * it was built with (its blocks are its bytes), an exact set of hashes does not match one of integers, in a part whose entries ascend and in one whose entries do not.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/skip/join.c"

static void
test_find_desc(bool sorted)
{
	SiftSkipColDesc desc[3] = {
		{.col = 0,.kind = SIFT_SKIP_EXACT_SET,.param = SIFT_SKIP_EXACT_HASHES},
		{.col = 1,.kind = SIFT_SKIP_BLOOM_SB,.param = SIFT_SBBF_BPK_LEAN},
		{.col = 2,.kind = SIFT_SKIP_TRIGRAM_SB,.param = SIFT_SBBF_BPK_LEAN},
	};
	PartSkip	ps = {.desc = desc,.nentries = 3,.sorted = sorted};
	JoinKey		ints = {.col = 0,.kind = SIFT_SKIP_EXACT_SET,.param = 0};
	JoinKey		bloom = {.col = 1,.kind = SIFT_SKIP_BLOOM_SB,.param = SIFT_SBBF_BPK};
	JoinKey		tri = {.col = 2,.kind = SIFT_SKIP_TRIGRAM_SB,.param = SIFT_SBBF_BPK};

	SIFT_CHECKF(find_desc(&ps, &ints) == NULL, "an exact set of hashes does not stand for one of integers (sorted %d)", sorted);
	SIFT_CHECKF(find_desc(&ps, &bloom) == &desc[1], "a bloom filter of other bits for each key is kept (sorted %d)", sorted);
	SIFT_CHECKF(find_desc(&ps, &tri) == &desc[2], "a trigram filter of other bits for each key is kept (sorted %d)", sorted);
}

int
main(void)
{
	test_find_desc(true);
	test_find_desc(false);
	return sift_check_summary();
}
