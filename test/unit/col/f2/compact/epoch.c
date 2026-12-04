/*
 * test/unit/col/f2/compact/epoch.c - N-epoch time_slice parsing, calendar/interval mapping,
 * part/granule classification, and per-epoch dirty-map isolation (col/f2/compact/epoch.c).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "datatype/timestamp.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/compact/epoch.c"

static void
test_parse(void)
{
	SiftEpochKind kind = SIFT_EPOCH_YEAR;
	uint32		mult = 99;

	SIFT_CHECK(sift_epoch_parse("", &kind, &mult) == NULL && kind == SIFT_EPOCH_NONE && mult == 1);
	SIFT_CHECK(sift_epoch_parse("off", &kind, &mult) == NULL && kind == SIFT_EPOCH_NONE);
	SIFT_CHECK(sift_epoch_parse("  OFF ", &kind, &mult) == NULL && kind == SIFT_EPOCH_NONE);
	SIFT_CHECK(sift_epoch_parse("day", &kind, &mult) == NULL && kind == SIFT_EPOCH_DAY && mult == 1);
	SIFT_CHECK(sift_epoch_parse("3 days", &kind, &mult) == NULL && kind == SIFT_EPOCH_DAY && mult == 3);
	SIFT_CHECK(sift_epoch_parse("2 weeks", &kind, &mult) == NULL && kind == SIFT_EPOCH_WEEK && mult == 2);
	SIFT_CHECK(sift_epoch_parse("month", &kind, &mult) == NULL && kind == SIFT_EPOCH_MONTH && mult == 1);
	SIFT_CHECK(sift_epoch_parse("6 MONTHS", &kind, &mult) == NULL && kind == SIFT_EPOCH_MONTH && mult == 6);
	SIFT_CHECK(sift_epoch_parse("quarter", &kind, &mult) == NULL && kind == SIFT_EPOCH_QUARTER && mult == 1);
	SIFT_CHECK(sift_epoch_parse("2 quarters", &kind, &mult) == NULL && kind == SIFT_EPOCH_QUARTER && mult == 2);
	SIFT_CHECK(sift_epoch_parse("year", &kind, &mult) == NULL && kind == SIFT_EPOCH_YEAR && mult == 1);
	SIFT_CHECK(sift_epoch_parse("10 years", &kind, &mult) == NULL && kind == SIFT_EPOCH_YEAR && mult == 10);

	SIFT_CHECK(sift_epoch_parse("0 days", NULL, NULL) != NULL);
	SIFT_CHECK(sift_epoch_parse("10001 days", NULL, NULL) != NULL);
	SIFT_CHECK(sift_epoch_parse("1month", NULL, NULL) != NULL);
	SIFT_CHECK(sift_epoch_parse("century", NULL, NULL) != NULL);
}

static void
test_calendar_mapping(void)
{
	SiftCompactCut d_month = {.slot = 0,.at = PG_INT64_MIN,.epoch_kind = SIFT_EPOCH_MONTH,.epoch_mult = 1,.time_unit = USECS_PER_DAY};
	SiftCompactCut ts_month = {.slot = 0,.at = PG_INT64_MIN,.epoch_kind = SIFT_EPOCH_MONTH,.epoch_mult = 1,.time_unit = 1};
	SiftCompactCut d_qtr = {.slot = 0,.at = PG_INT64_MIN,.epoch_kind = SIFT_EPOCH_QUARTER,.epoch_mult = 1,.time_unit = USECS_PER_DAY};
	SiftCompactCut d_year = {.slot = 0,.at = PG_INT64_MIN,.epoch_kind = SIFT_EPOCH_YEAR,.epoch_mult = 1,.time_unit = USECS_PER_DAY};
	SiftCompactCut d_week = {.slot = 0,.at = PG_INT64_MIN,.epoch_kind = SIFT_EPOCH_WEEK,.epoch_mult = 1,.time_unit = USECS_PER_DAY};

	/* 2000-01-01 = day 0, 2000-01-31 = day 30, 2000-02-01 = day 31, 1999-12-31 = day -1 */
	SIFT_CHECK(sift_epoch_of(&d_month, 0) == 0);
	SIFT_CHECK(sift_epoch_of(&d_month, 30) == 0);
	SIFT_CHECK(sift_epoch_of(&d_month, 31) == 1);
	SIFT_CHECK(sift_epoch_of(&d_month, -1) == -1);

	/* Timestamp 2024-02-29 (leap day) vs 2024-03-01: days from 2000-01-01 = 24*365 + 6 + 31 + 28 = 8825 */
	SIFT_CHECK(sift_epoch_of(&ts_month, INT64CONST(8825) * USECS_PER_DAY + USECS_PER_DAY - 1) == sift_epoch_of(&d_month, 8825));
	SIFT_CHECK(sift_epoch_of(&ts_month, INT64CONST(8826) * USECS_PER_DAY) == sift_epoch_of(&d_month, 8825) + 1);
	SIFT_CHECK(sift_epoch_of(&d_qtr, 0) == 0 && sift_epoch_of(&d_qtr, 91) == 1 && sift_epoch_of(&d_qtr, -1) == -1);
	SIFT_CHECK(sift_epoch_of(&d_year, 0) == 0 && sift_epoch_of(&d_year, 366) == 1 && sift_epoch_of(&d_year, -1) == -1);

	/* 2000-01-01 = Sat (-5 -> Mon 1999-12-27); 2000-01-02 = Sun; 2000-01-03 = Mon */
	SIFT_CHECK(sift_epoch_of(&d_week, 1) == sift_epoch_of(&d_week, 0));
	SIFT_CHECK(sift_epoch_of(&d_week, 2) == sift_epoch_of(&d_week, 0) + 1);

	SIFT_CHECK(sift_epoch_of(&d_month, PG_INT32_MIN) == SIFT_EPOCH_NEG_INF);
	SIFT_CHECK(sift_epoch_of(&d_month, PG_INT32_MAX) == SIFT_EPOCH_POS_INF);
	SIFT_CHECK(sift_epoch_of(&ts_month, PG_INT64_MIN) == SIFT_EPOCH_NEG_INF);
	SIFT_CHECK(sift_epoch_of(&ts_month, PG_INT64_MAX) == SIFT_EPOCH_POS_INF);
}

static void
test_parts_granules_and_aging(void)
{
	/* cut at 2026-04-05 (day 9591) */
	SiftCompactCut cut = {.slot = 0,.at = 9591,.tier = true,.epoch_kind = SIFT_EPOCH_MONTH,.epoch_mult = 1,.time_unit = USECS_PER_DAY};
	SiftCompactCut untiered = {.slot = 0,.at = PG_INT64_MIN,.tier = false,.epoch_kind = SIFT_EPOCH_MONTH,.epoch_mult = 1,.time_unit = USECS_PER_DAY};
	SiftPartDesc hot_partial = {.flags = SIFT_PART_FLAG_HAS_TIME0 | SIFT_PART_FLAG_TIME_HOT,.time_min = {9587, 0},.time_max = {9589, 0}};
	SiftPartDesc hot_old = {.flags = SIFT_PART_FLAG_HAS_TIME0 | SIFT_PART_FLAG_TIME_HOT,.time_min = {9560, 0},.time_max = {9586, 0}};
	SiftPartDesc straddle = {.flags = SIFT_PART_FLAG_HAS_TIME0,.time_min = {9560, 0},.time_max = {9588, 0}};
	SiftPartDesc all_null = {.flags = SIFT_PART_FLAG_HAS_TIME0,.time_min = {PG_INT64_MAX, 0},.time_max = {PG_INT64_MIN, 0}};
	SiftZone	z_pure = {.min = 9587,.max = 9589,.nnull = 0,.flags = 0};
	SiftZone	z_mixed_null = {.min = 9587,.max = 9589,.nnull = 1,.flags = 0};
	SiftZone	z_all_null = {.nnull = 100,.flags = SIFT_ZONE_NONE};
	int64		ep = 0;
	bool		ok = false;

	/* 2026-04-01..03 in same month as cut (2026-04-05): must NOT flip to cold and loop! */
	SIFT_CHECK(sift_epoch_of_part(&hot_partial, &cut, true, &ep) && ep == sift_epoch_of(&cut, 9591));
	SIFT_CHECK(!sift_epoch_part_aged(&hot_partial, &cut, true));
	SIFT_CHECK(sift_epoch_part_flag(&cut, ep) == SIFT_PART_FLAG_TIME_HOT);
	SIFT_CHECK(sift_epoch_part_flag(&untiered, ep) == 0);

	/* 2026-03 (< 2026-04) ages out to TIME_COLD */
	SIFT_CHECK(sift_epoch_of_part(&hot_old, &cut, true, &ep) && ep == sift_epoch_of(&cut, 9591) - 1);
	SIFT_CHECK(sift_epoch_part_aged(&hot_old, &cut, true));
	SIFT_CHECK(!sift_epoch_part_aged(&hot_old, &cut, false));
	SIFT_CHECK(sift_epoch_part_flag(&cut, ep) == SIFT_PART_FLAG_TIME_COLD);

	/* Straddle & all-null */
	SIFT_CHECK(!sift_epoch_of_part(&straddle, &cut, true, &ep));
	SIFT_CHECK(sift_epoch_of_part(&all_null, &cut, true, &ep) && ep == SIFT_EPOCH_NULL);

	/* A hot part whose time is all null: with epochs its rows are of the cold NULL epoch (aged once); without them they stay hot, so it never ages (it would be rewritten hot forever) */
	{
		SiftCompactCut flat = {.slot = 0,.at = 9591,.tier = true,.epoch_kind = SIFT_EPOCH_NONE,.time_unit = USECS_PER_DAY};
		SiftPartDesc hot_null = all_null;

		hot_null.flags |= SIFT_PART_FLAG_TIME_HOT;
		SIFT_CHECK(sift_epoch_part_aged(&hot_null, &cut, true) && sift_epoch_part_flag(&cut, SIFT_EPOCH_NULL) == SIFT_PART_FLAG_TIME_COLD);
		SIFT_CHECK(!sift_epoch_part_aged(&hot_null, &flat, true));
		SIFT_CHECK(sift_epoch_of_part(&hot_null, &flat, true, &ep) && sift_epoch_part_flag(&flat, ep) == SIFT_PART_FLAG_TIME_HOT);
		hot_old.time_max[0] = 9590;
		SIFT_CHECK(sift_epoch_part_aged(&hot_old, &flat, true));
	}

	/* A cut of the second time column ages a part by its bounds of that column, which the part has without those of the first */
	{
		SiftCompactCut cut1 = cut;
		SiftPartDesc hot_old1 = {.flags = SIFT_PART_FLAG_HAS_TIME1 | SIFT_PART_FLAG_TIME_HOT,.time_min = {0, 9560},.time_max = {0, 9586}};

		cut1.slot = 1;
		SIFT_CHECK(sift_epoch_part_aged(&hot_old1, &cut1, true));
		SIFT_CHECK(sift_epoch_bounds_hold(&cut1, SIFT_CDLA_DIRTY_TIME0) && !sift_epoch_bounds_hold(&cut1, SIFT_CDLA_DIRTY_TIME1));
		SIFT_CHECK(!sift_epoch_bounds_hold(&cut, SIFT_CDLA_DIRTY_TIME0) && sift_epoch_bounds_hold(&cut, SIFT_CDLA_DIRTY_TIME1) && sift_epoch_bounds_hold(NULL, SIFT_CDLA_DIRTY_TIME0));
	}

	/* Granule checks */
	SIFT_CHECK(sift_epoch_of_granule(&cut, &z_pure, 100, &ok) == sift_epoch_of(&cut, 9587) && ok);
	(void) sift_epoch_of_granule(&cut, &z_mixed_null, 100, &ok);
	SIFT_CHECK(!ok);
	SIFT_CHECK(sift_epoch_of_granule(&cut, &z_all_null, 100, &ok) == SIFT_EPOCH_NULL && ok);
}

static void
test_epoch_maps(void)
{
	SiftHybDirtyMap dm = {0};
	SiftHybEpochs he;
	uint8		hi_hot[SIFT_KEY_BYTES_MAX] = {0},
				lo_cold[SIFT_KEY_BYTES_MAX] = {0},
				lo_hot[SIFT_KEY_BYTES_MAX] = {0};

	sift_hyb_dirty_reset(&dm);
	hi_hot[0] = 50;
	lo_cold[0] = 10;
	lo_hot[0] = 20;
	sift_hyb_dirty_add(&dm, true, 100, hi_hot, SIFT_KEY_BYTES_MAX);
	SIFT_CHECK(sift_hyb_dirty_overlaps(&dm, 100, lo_hot, SIFT_KEY_BYTES_MAX));
	SIFT_CHECK(!sift_hyb_dirty_overlaps(&dm, 99, lo_cold, SIFT_KEY_BYTES_MAX));

	/* >16 entries triggers hash table rebuild */
	for (int64 e = 0; e < 32; e++)
		sift_hyb_dirty_add(&dm, true, e, hi_hot, SIFT_KEY_BYTES_MAX);
	SIFT_CHECK(sift_hyb_dirty_overlaps(&dm, 31, lo_cold, SIFT_KEY_BYTES_MAX) &&
			   !sift_hyb_dirty_overlaps(&dm, 32, lo_cold, SIFT_KEY_BYTES_MAX));

	sift_hyb_dirty_add(&dm, false, 0, lo_hot, SIFT_KEY_BYTES_MAX);
	SIFT_CHECK(sift_hyb_dirty_overlaps(&dm, 99, lo_cold, SIFT_KEY_BYTES_MAX));

	sift_hyb_epochs_init(&he);
	for (int64 e = -10; e < 20; e++)
		(void) sift_hyb_epochs_ensure(&he, e);
	SIFT_CHECK(he.nbuckets == 30 && sift_hyb_epochs_find(&he, 0) >= 0 && sift_hyb_epochs_find(&he, 999) < 0);
}

int
main(void)
{
	test_parse();
	test_calendar_mapping();
	test_parts_granules_and_aging();
	test_epoch_maps();
	return sift_check_summary();
}
