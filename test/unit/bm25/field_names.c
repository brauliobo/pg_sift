/*
 * test/unit/bm25/field_names.c - H14 (add_field_name must not overflow its buffer on repeated collisions).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/analyze/index.c"

static void
check_add_field_name_collisions(void *arg)
{
	StringInfoData names;
	char		buf[32];

	initStringInfo(&names);
	/* Pre-populate 18 colliding names: f20, f20_, ..., f20_________________ (len 20 > SIFT_FIELD_NAME_BYTES + 1) */
	for (int i = 0; i < 18; i++)
	{
		int			n = snprintf(buf, sizeof(buf), "f20");

		for (int j = 0; j < i; j++)
			buf[n++] = '_';
		buf[n] = '\0';
		if (names.len > 0)
			appendStringInfoChar(&names, ',');
		appendBinaryStringInfo(&names, buf, n);
	}
	/* Column 20 (k = 19) with non-ASCII / colliding name falls back to "f20" and appends 18 underscores */
	add_field_name(&names, "---", 19);
	SIFT_CHECKF(field_taken(names.data, "f20__________________", 21),
				"expected deduplicated name f20 + 18 underscores in %s", names.data);
	pfree(names.data);
}

int
main(void)
{
	SIFT_CHECKF(pgshim_try(check_add_field_name_collisions, NULL), "H14 test failed: %s", pgshim_errmsg);
	pgshim_reset();
	return sift_check_summary();
}
