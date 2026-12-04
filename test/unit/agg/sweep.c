/*
 * test_sweep - the start of a unit of the ordered sweep (agg/sweep.c) from the zone of its granule after column deltas (col/f2/agg/unit_zones.c): a patch may rewrite a row the zone counted
 * NULL, so the values of [min, max] stay in the unit, and the unit starts at its least value, not past it.
 */
#include "postgres.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "agg/sweep.c"
#include "col/f2/agg/unit_zones.c"

static SiftAggSweep w;

/* the granule [NULL, NULL, 100, 200] with its two NULL rows patched to value, or to NULL again */
static Place
patched_start(bool to_null, int64 value)
{
	const SiftZone z = {.min = 100,.max = 200,.nnull = 2};
	SiftColDeltaPatch p[2];
	const SiftColDeltaGranMap gm = {.npatches = 2,.patches = p};
	SiftUnitZone u = granule_zone(&z, 4, false);
	Unit		unit;

	for (int i = 0; i < 2; i++)
		p[i] = (SiftColDeltaPatch) {.row_ordinal = (uint16) i,.attnum = 1,.flags = SIFT_CDCOL_PACK_FLAGS(to_null, SIFT_CELL_INT),.val.i = value};
	patch_zone(&gm, 0, &u);
	unit_of(&w, &u, &unit);
	SIFT_CHECK(unit.exact);
	return unit.lo;
}

int
main(void)
{
	SIFT_CHECK(place_cmp(patched_start(false, 500), value_place(&w, 100)) == 0);
	SIFT_CHECK(place_cmp(patched_start(true, 0), value_place(&w, 100)) == 0);
	puts("test_sweep: ok");
	return 0;
}
