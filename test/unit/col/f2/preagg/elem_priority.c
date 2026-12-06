/*
 * col/f2/preagg/elem_priority.c - col/f2/preagg/plan.c and elem.c: explicit buckets/rollup/paths element cubes are
 * prioritized ahead of auto row cubes and never starved by SIFT_PREAGG_MAX_CUBES = 8.
 */
#include "postgres.h"

#include "col/f2/preagg/v2.h"
#include "test/common/pgshim.h"
#include "test/common/check.h"

static int
find_elem_cube(const SiftPreaggPlan *plan, int dim_leaf, uint8 want_kind)
{
	for (int k = 0; k < plan->ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &plan->cube[k];

		if ((cd->flags & SIFT_PCUBE_KIND) == want_kind && cd->ndims == 1 && cd->dim_leaf[0] == dim_leaf)
			return k;
	}
	return -1;
}

int
main(void)
{
	/*
	 * 6 auto row dims + 1 numeric measure (0..6) + 3 maps (m1..m3: len, #key, val = 7..15) +
	 * 2 lists (l1, l2: len, kind, score = 16..21). Total = 22 cols, > 8 candidate cubes.
	 */
	enum { NROWS = 64, NCOLS = 22 };
	SiftColIn	cols[NCOLS] = {0};
	const SiftDictEnc *dicts[NCOLS] = {0};
	SiftDictEnc dict_slots[5] = {0};
	const char *dict_strs[] = {"k0", "k1", "k2"};
	uint32		dict_lens[3] = {2, 2, 2};
	uint32		eoff[NROWS + 1];
	uint32		elem_codes[NROWS];
	double		elem_vals[NROWS];
	int64		row_dim_vals[6][NROWS];
	int64		row_meas_vals[NROWS];
	bool		map_key[NCOLS] = {0};
	SiftPreaggDecl decl = {0};
	SiftPreaggPlan plan = {0};
	int			gstart[2] = {0, NROWS};
	SiftRows	rows = {0};
	int			idx_buckets, idx_m1, idx_m2, idx_m3, idx_l2;

	for (int r = 0; r < NROWS; r++)
	{
		for (int d = 0; d < 6; d++)
			row_dim_vals[d][r] = r % (2 + d % 3);
		row_meas_vals[r] = r * 10;
		eoff[r] = (uint32) r;
		elem_codes[r] = (uint32) (r % 3);
		elem_vals[r] = (double) (r % 10);
	}
	eoff[NROWS] = NROWS;

	for (int d = 0; d < 6; d++)
		cols[d] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .i = row_dim_vals[d]};
	cols[6] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .i = row_meas_vals};

	for (int i = 0; i < 5; i++)
	{
		dict_slots[i] = (SiftDictEnc) {
			.n = 3,
			.nrows = NROWS,
			.p = dict_strs,
			.len = dict_lens,
			.row_codes = elem_codes,
		};
	}

	/* 3 maps: columns 7..15 */
	for (int m = 0; m < 3; m++)
	{
		int base = 7 + m * 3;

		cols[base] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_LIST, .eoff = eoff};
		cols[base + 1] = (SiftColIn) {.kind = SIFT_CELL_STR, .hint = SIFT_CHINT_AUTO, .group1 = base + 1, .dcode = elem_codes};
		cols[base + 2] = (SiftColIn) {.kind = SIFT_CELL_F8, .hint = SIFT_CHINT_AUTO, .group1 = base + 1, .f = elem_vals};
		map_key[base + 1] = true;
		dicts[base + 1] = &dict_slots[m];
	}

	/* 2 lists: columns 16..18 (l1) and 19..21 (l2) */
	for (int l = 0; l < 2; l++)
	{
		int base = 16 + l * 3;

		cols[base] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_LIST, .eoff = eoff};
		cols[base + 1] = (SiftColIn) {.kind = SIFT_CELL_STR, .hint = SIFT_CHINT_AUTO, .group1 = base + 1, .dcode = elem_codes};
		cols[base + 2] = (SiftColIn) {.kind = SIFT_CELL_F8, .hint = SIFT_CHINT_AUTO, .group1 = base + 1, .f = elem_vals};
		dicts[base + 1] = &dict_slots[3 + l];
	}

	/* Case 1: explicit buckets on later list l2 (col 21 -> group col 19, kind col 20) */
	decl.nbuckets = 1;
	decl.bleaf[0] = 21;
	decl.bcut[0][0] = 4.0;
	decl.bcut[0][1] = 8.0;

	rows = (SiftRows) {
		.nrows = NROWS,
		.ncols = NCOLS,
		.cols = cols,
		.preagg = true,
		.preagg_decl = &decl,
		.map_key = map_key,
	};

	SIFT_CHECK(sift_preagg_v2_plan(&rows, dicts, gstart, 1, &plan));
	SIFT_CHECKF(plan.ncubes == SIFT_PREAGG_MAX_CUBES, "expected %d cubes, got %d", SIFT_PREAGG_MAX_CUBES, plan.ncubes);

	/* Tier 0: buckets cube (l2 kind=20) must be slot 0 with bin_meas and PER_FACT */
	idx_buckets = find_elem_cube(&plan, 20, SIFT_PCUBE_KIND);
	SIFT_CHECKF(idx_buckets == 0, "buckets cube expected at slot 0, got %d", idx_buckets);
	SIFT_CHECK(plan.cube[idx_buckets].bin_meas != 0);
	SIFT_CHECK((plan.cube[idx_buckets].flags & SIFT_PCUBE_PER_FACT) != 0);
	SIFT_CHECK(plan.cube[idx_buckets].ndistinct > 0);

	/* Tier 2: all 3 maps (cols 8, 11, 14) + remaining list (col 17) are ahead of auto row cubes */
	idx_m1 = find_elem_cube(&plan, 8, SIFT_PCUBE_ELEMENTS);
	idx_m2 = find_elem_cube(&plan, 11, SIFT_PCUBE_ELEMENTS);
	idx_m3 = find_elem_cube(&plan, 14, SIFT_PCUBE_ELEMENTS);
	idx_l2 = find_elem_cube(&plan, 17, SIFT_PCUBE_KIND);
	SIFT_CHECK(idx_m1 > 0 && idx_m2 > 0 && idx_m3 > 0 && idx_l2 > 0);
	SIFT_CHECK(idx_m1 < 5 && idx_m2 < 5 && idx_m3 < 5 && idx_l2 < 5);

	/* Case 2: declared row cube + rollup on l1 (col 17) + buckets on l2 (col 20) */
	decl = (SiftPreaggDecl) {0};
	decl.ndims = 2;
	decl.dim[0] = 0;
	decl.dim[1] = 1;
	decl.nrdims = 1;
	decl.rdim[0] = 17;
	decl.nbuckets = 1;
	decl.bleaf[0] = 21;
	decl.bcut[0][0] = 4.0;
	decl.bcut[0][1] = 8.0;

	SIFT_CHECK(sift_preagg_v2_plan(&rows, dicts, gstart, 1, &plan));
	SIFT_CHECK(plan.ncubes == SIFT_PREAGG_MAX_CUBES);
	SIFT_CHECK(find_elem_cube(&plan, 20, SIFT_PCUBE_KIND) == 0);
	SIFT_CHECK(find_elem_cube(&plan, 17, SIFT_PCUBE_KIND) == 1);
	SIFT_CHECK((plan.exempt & (1U << 1)) != 0);
	pgshim_reset();
	return sift_check_summary();
}
