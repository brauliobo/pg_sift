#include "postgres.h"
#undef fprintf
#undef printf

#include "col/kll.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

int
main(void)
{
	SiftKll events, facts;

	SIFT_CHECK(sift_kll_init(&events, 64, CurrentMemoryContext));
	SIFT_CHECK(sift_kll_init(&facts, 400, CurrentMemoryContext));
	for (int i = 0; i < 256; i++)
		SIFT_CHECK(sift_kll_add(&facts, i));
	sift_kll_merge(&events, &facts);
	SIFT_CHECK(events.k == facts.k);
	SIFT_CHECK(sift_kll_weight(&events) == 256);
	SIFT_CHECK(sift_kll_size(&events) == 256);
	sift_kll_free(&events);
	sift_kll_free(&facts);
	return 0;
}
