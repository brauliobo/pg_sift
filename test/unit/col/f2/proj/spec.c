/*
 * test/unit/col/f2/proj/spec.c - the bounds of a projection spec (col/f2/proj/spec.c): the sort and group columns a part can order by, the columns a SORT part keeps, NOT only before a
 * boolean column; the gate of the cells of a row (spec_util.c); the intervals a predicate implies (col/f2/agg/proj/pred.c) at the ends of the integers.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/proj/spec.c"
#include "col/f2/proj/spec_util.c"
#include "col/f2/agg/proj/pred.c"

#define NCOLS	(SIFT_PROJ_LAYOUT_MAX + 8)

static SiftProjColumn col[NCOLS];
static char names[NCOLS][16];

static SiftProjColumns
columns(int n)
{
	for (int i = 0; i < n; i++)
	{
		snprintf(names[i], sizeof(names[i]), "c%d", i);
		col[i] = (SiftProjColumn) {.name = names[i],.kind = SIFT_CELL_INT,.usable = true,.boolean = i == 1};
	}
	return (SiftProjColumns) {.n = n,.col = col};
}

static bool
parses(const char *text, int ncols)
{
	SiftProjColumns cols = columns(ncols);
	SiftProjSpec spec;
	char		err[256];

	return sift_proj_spec_parse(text, &cols, &spec, err, sizeof(err));
}

static void
test_sort_and_group_columns_fit_the_part(void)
{
	SiftProjColumns cols = columns(16);
	SiftProjSpec spec;
	char		err[256];
	char		want[64];

	snprintf(want, sizeof(want), "too many sort or group columns (at most %d)", SIFT_KEY_ORDER_MAX);
	SIFT_CHECK(parses("ORDER BY c0, c2, c3, c4, c5, c6, c7, c8", 16));
	SIFT_CHECK(!sift_proj_spec_parse("ORDER BY c0, c2, c3, c4, c5, c6, c7, c8, c9", &cols, &spec, err, sizeof(err)));
	SIFT_CHECKF(strcmp(err, want) == 0, "expected \"%s\", got \"%s\"", want, err);
	SIFT_CHECK(!sift_proj_spec_parse("GROUP BY c0, c2, c3, c4, c5, c6, c7, c8, c9 MEASURES count(*)", &cols, &spec, err, sizeof(err)));
	SIFT_CHECKF(strcmp(err, want) == 0, "expected \"%s\", got \"%s\"", want, err);
	SIFT_CHECK(!sift_proj_spec_parse("GROUP BY c0, c2, c3, c4, c5, c6, c7, c8 MEASURES count(DISTINCT c9)", &cols, &spec, err, sizeof(err)));
	SIFT_CHECKF(strcmp(err, want) == 0, "expected \"%s\", got \"%s\"", want, err);
}

static void
test_sort_part_keeps_at_most_the_layout(void)
{
	SiftProjColumns cols = columns(NCOLS);
	SiftProjSpec spec;
	char		err[256];

	SIFT_CHECK(parses("ORDER BY c0", SIFT_PROJ_LAYOUT_MAX));
	SIFT_CHECK(!parses("ORDER BY c0", SIFT_PROJ_LAYOUT_MAX + 1));
	SIFT_CHECK(sift_proj_spec_parse("ORDER BY c0 INCLUDE (c2, c3)", &cols, &spec, err, sizeof(err)));
	SIFT_CHECK(sift_proj_layout_width(&spec, &cols) == 3);
}

static void
test_not_takes_a_boolean_column_alone(void)
{
	SIFT_CHECK(parses("ORDER BY c0 WHERE NOT c1", 4));
	SIFT_CHECK(!parses("ORDER BY c0 WHERE NOT c2 > 5", 4));
	SIFT_CHECK(!parses("ORDER BY c0 WHERE NOT c2 IS NULL", 4));
	SIFT_CHECK(!parses("ORDER BY c0 WHERE NOT c2 IN (1, 2)", 4));
}

static void
test_tagged_filter_and_where_leaves_are_not_decidable(void)
{
	SiftProjSpec s = {.kind = SIFT_PROJ_AGG,.nkeys = 1,.key = {{.leaf = 0}},.nmeas = 1,.meas = {{.fn = SPM_COUNT_STAR,.leaf = -1,.nfilter = 1,.filter = {{.leaf = 2}}}}};
	SiftCell	row[4] = {0};

	SIFT_CHECK(sift_proj_spec_row_decidable(&s, row));
	row[2].tag = 1;
	SIFT_CHECK(!sift_proj_spec_row_decidable(&s, row));
	row[2].tag = 0;
	s.nwhere = 1;
	s.where[0].leaf = 3;
	row[3].tag = 1;
	SIFT_CHECK(!sift_proj_spec_row_decidable(&s, row));
}

static bool
implies(SiftProjOp qop, int64 q, SiftProjOp wop, int64 w)
{
	SiftProjConst qc = {.i = q};
	SiftProjPred qp = {.leaf = 0,.op = qop,.nvals = 1,.vals = &qc};
	SiftProjSpecPred wp = {.leaf = 0,.op = wop,.nvals = 1,.ival = {w}};

	return sift_proj_pred_implies(&qp, &wp);
}

/* A date or a clock that does not exist is no constant: it would be another day or hour */
static void
test_time_literals_exist(void)
{
	int64		v;

	SIFT_CHECK(time_literal("2024-02-29", SPT_DATE, &v) && v == 8825);
	SIFT_CHECK(time_literal("2024-12-31 23:59:59.5", SPT_TIMESTAMP, &v));
	SIFT_CHECK(!time_literal("2023-02-29", SPT_DATE, &v));
	SIFT_CHECK(!time_literal("2024-04-31", SPT_DATE, &v));
	SIFT_CHECK(!time_literal("2024-01-01 24:00", SPT_TIMESTAMP, &v));
	SIFT_CHECK(!time_literal("2024-01-01 12:60", SPT_TIMESTAMP, &v));
	SIFT_CHECK(!time_literal("2024-01-01 12:00:60", SPT_TIMESTAMP, &v));
}

static void
test_empty_intervals_imply_nothing(void)
{
	SIFT_CHECK(!implies(SPO_EQ, PG_INT64_MIN, SPO_LT, PG_INT64_MIN));
	SIFT_CHECK(!implies(SPO_EQ, PG_INT64_MAX, SPO_GT, PG_INT64_MAX));
	SIFT_CHECK(!implies(SPO_LT, PG_INT64_MIN, SPO_LE, PG_INT64_MIN));
	SIFT_CHECK(implies(SPO_EQ, PG_INT64_MIN, SPO_LT, PG_INT64_MIN + 1));
	SIFT_CHECK(implies(SPO_GT, 5, SPO_GE, 6));
}

int
main(void)
{
	pgshim_reset();
	sift_limit_eff[SIFT_LIM_proj_cols] = SIFT_PROJ_MAX_COLS;
	sift_limit_eff[SIFT_LIM_key_order_cols] = SIFT_KEY_ORDER_MAX;
	sift_limit_eff[SIFT_LIM_proj_spec_bytes] = SIFT_PROJ_SPEC_MAX;
	sift_limit_eff[SIFT_LIM_proj_where_preds] = SIFT_PROJ_WHERE_MAX;
	sift_limit_eff[SIFT_LIM_proj_filter_preds] = SIFT_PROJ_FILTER_MAX;
	test_sort_and_group_columns_fit_the_part();
	test_sort_part_keeps_at_most_the_layout();
	test_not_takes_a_boolean_column_alone();
	test_tagged_filter_and_where_leaves_are_not_decidable();
	test_empty_intervals_imply_nothing();
	test_time_literals_exist();
	return sift_check_summary();
}
