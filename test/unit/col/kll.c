#include "postgres.h"
#undef fprintf
#undef printf

#include "col/kll.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

/* The columns of the sketches option: unquoted as written, in double quotes as written ("" a quote) */
static void
check_spec(void)
{
	SiftKllSpecCol cols[8];
	uint32		n;

	SIFT_CHECK(sift_kll_spec_parse("kll(\"Mixed Case\"(k=200), kll); hll(\"a\"\"b\")", cols, lengthof(cols), &n) == NULL && n == 3);
	SIFT_CHECK(cols[0].kll && cols[0].k == 200 && sift_kll_spec_col_is(&cols[0], "Mixed Case") && !sift_kll_spec_col_is(&cols[0], "mixed case"));
	SIFT_CHECK(sift_kll_spec_col_is(&cols[1], "kll") && !sift_kll_spec_col_is(&cols[1], "kl"));
	SIFT_CHECK(!cols[2].kll && sift_kll_spec_col_is(&cols[2], "a\"b") && !sift_kll_spec_col_is(&cols[2], "a\"\"b"));
	SIFT_CHECK(strcmp(sift_kll_spec_parse("kll(\"open)", cols, lengthof(cols), &n), "a quoted column name is not closed or is empty") == 0);
	SIFT_CHECK(strcmp(sift_kll_spec_parse("kll(\"\")", cols, lengthof(cols), &n), "a quoted column name is not closed or is empty") == 0);
	SIFT_CHECK(strcmp(sift_kll_spec_parse("kll(\"a\", \"a\")", cols, lengthof(cols), &n), "a column is listed once in kll(...)") == 0);
}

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
	check_spec();
	return 0;
}
