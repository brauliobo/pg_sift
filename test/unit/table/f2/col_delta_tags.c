/*
 * test/unit/table/f2/col_delta_tags.c - the patches of a column delta laid over the decoded cells of a granule (table/f2/col_delta/overlay.c sift_col_delta_apply_cells): the
 * tag of a patch (a wide value, an exception) reaches a column that kept no tag before, so the cell is read as what the patch wrote; a column of untagged patches gets no tags.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "table/f2/col_delta/overlay.c"

#define NROWS	4

static void
check_tags(const char *what, uint8 tag, bool want_tags)
{
	SiftColDeltaPatch p = {.row_ordinal = 1,.attnum = 2,.flags = (uint8) (SIFT_CELL_INT << SIFT_CDCOL_KIND_SHIFT) | (tag != 0 ? SIFT_CDCOL_HAS_TAG : 0),.tag = tag,.val.i = 7};
	SiftColDeltaGranMap gm = {.npatches = 1,.attnum_bloom = sift_cd_att_bit(2),.patches = &p};
	int64		i[NROWS] = {0};
	bool		isnull[NROWS] = {0};
	uint8	   *tags = NULL;
	SiftColDeltaCells cells = {.kind = SIFT_CELL_INT,.i = i,.isnull = isnull,.tagp = &tags,.nrows = NROWS,.cx = CurrentMemoryContext};

	sift_col_delta_apply_cells(&cells, &gm, 2);
	SIFT_CHECKF(i[1] == 7 && !isnull[1], "%s: the value of the patch is in its cell", what);
	SIFT_CHECKF((tags != NULL) == want_tags, "%s: the column %s tags", what, tags != NULL ? "has" : "has no");
	for (int r = 0; tags != NULL && r < NROWS; r++)
		SIFT_CHECKF(tags[r] == (r == 1 ? tag : 0), "%s: row %d has tag %u", what, r, tags[r]);
}

int
main(void)
{
	check_tags("a tagged patch over a column of no tags", SIFT_COLTAG_WIDE_BLOB, true);
	check_tags("an untagged patch", 0, false);
	return sift_check_summary();
}
