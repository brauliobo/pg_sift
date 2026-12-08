/*
 * col/f2/preagg/elem_priority.c - col/f2/preagg/plan.c and elem.c: explicit buckets/rollup/paths element cubes are
 * prioritized ahead of auto row cubes and never starved by SIFT_PREAGG_MAX_CUBES = 16, plus R3 preagg planning checks.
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

static int
find_elem_cube2(const SiftPreaggPlan *plan, int d0, int d1, uint8 want_kind)
{
	for (int k = 0; k < plan->ncubes; k++)
	{
		const SiftPreaggCubeDesc *cd = &plan->cube[k];

		if ((cd->flags & SIFT_PCUBE_KIND) == want_kind && cd->ndims == 2 && cd->dim_leaf[0] == d0 && cd->dim_leaf[1] == d1)
			return k;
	}
	return -1;
}

static void
check_r3_planning(void)
{
	/*
	 * Cols: 0=id, 1=entity_id (sort_cols[0], 1 value in gran 0, higher global card in gran 1), 2=a (card 2),
	 * 3=deleted_at (sparse nullflag, 1/64 non-null), 4..6=doc map (len, #key, val),
	 * 7..11=entries[] (len, cat, sub, pol, score), 12..47=12 extra maps (saturate 48 cubes cleanly).
	 */
	enum { NROWS = 320, NCOLS = 48 };
	SiftColIn	cols[NCOLS] = {0};
	const SiftDictEnc *dicts[NCOLS] = {0};
	SiftDictEnc dict_slots[16] = {0};
	const char *dict_strs[] = {"k0", "k1", "k2"};
	uint32		dict_lens[3] = {2, 2, 2};
	uint32		eoff[NROWS + 1];
	uint32		elem_codes[NROWS];
	double		elem_vals[NROWS];
	int64		id_vals[NROWS], ent_vals[NROWS], a_vals[NROWS], del_vals[NROWS];
	bool		del_null[NROWS];
	bool		map_key[NCOLS] = {0};
	uint16		sort_cols[1] = {1};
	SiftPreaggDecl decl = {0};
	SiftPreaggPlan plan = {0};
	int			gstart[3] = {0, 160, NROWS};
	SiftRows	rows = {0};
	int			idx_doc, idx_l3, idx_l2, idx_del_doc, idx_list_row;

	for (int r = 0; r < NROWS; r++)
	{
		id_vals[r] = r + 1;
		ent_vals[r] = r < 160 ? 1 : 2 + (r % 16);
		a_vals[r] = r % 2;
		del_null[r] = (r % 160) != 0;
		del_vals[r] = 1000 + r;
		eoff[r] = (uint32) r;
		elem_codes[r] = (uint32) (r % 3);
		elem_vals[r] = (double) (r % 10);
	}
	eoff[NROWS] = NROWS;
	cols[0] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .i = id_vals};
	cols[1] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .i = ent_vals};
	cols[2] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .i = a_vals};
	cols[3] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .i = del_vals, .isnull = del_null};
	for (int i = 0; i < 16; i++)
		dict_slots[i] = (SiftDictEnc) {.n = 3, .nrows = NROWS, .p = dict_strs, .len = dict_lens, .row_codes = elem_codes};

	/* doc map (4..6) */
	cols[4] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_LIST, .eoff = eoff};
	cols[5] = (SiftColIn) {.kind = SIFT_CELL_STR, .hint = SIFT_CHINT_AUTO, .group1 = 5, .dcode = elem_codes};
	cols[6] = (SiftColIn) {.kind = SIFT_CELL_F8, .hint = SIFT_CHINT_AUTO, .group1 = 5, .f = elem_vals};
	map_key[5] = true;
	dicts[5] = &dict_slots[0];

	/* 3-dim list (7..11: len, cat, sub, pol, score) */
	cols[7] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_LIST, .eoff = eoff};
	for (int d = 0; d < 3; d++)
	{
		cols[8 + d] = (SiftColIn) {.kind = SIFT_CELL_STR, .hint = SIFT_CHINT_AUTO, .group1 = 8, .dcode = elem_codes};
		dicts[8 + d] = &dict_slots[1 + d];
	}
	cols[11] = (SiftColIn) {.kind = SIFT_CELL_F8, .hint = SIFT_CHINT_AUTO, .group1 = 8, .f = elem_vals};

	/* 12 extra maps (12..47) so 48 cubes saturate cleanly */
	for (int m = 0; m < 12; m++)
	{
		int base = 12 + m * 3;

		cols[base] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_LIST, .eoff = eoff};
		cols[base + 1] = (SiftColIn) {.kind = SIFT_CELL_STR, .hint = SIFT_CHINT_AUTO, .group1 = base + 1, .dcode = elem_codes};
		cols[base + 2] = (SiftColIn) {.kind = SIFT_CELL_F8, .hint = SIFT_CHINT_AUTO, .group1 = base + 1, .f = elem_vals};
		map_key[base + 1] = true;
		dicts[base + 1] = &dict_slots[4 + m];
	}

	decl.nbuckets = 2;
	decl.bleaf[0] = 6;
	decl.bcut[0][0] = 6.0;
	decl.bcut[0][1] = 8.0;
	decl.bleaf[1] = 11;
	decl.bcut[1][0] = 6.0;
	decl.bcut[1][1] = 8.0;

	rows = (SiftRows) {
		.nrows = NROWS,
		.ncols = NCOLS,
		.cols = cols,
		.nsort = 1,
		.sort_cols = sort_cols,
		.preagg = true,
		.preagg_decl = &decl,
		.map_key = map_key,
	};

	SIFT_CHECK(sift_preagg_v2_plan(&rows, dicts, gstart, 2, &plan));
	SIFT_CHECKF(plan.ncubes == SIFT_PREAGG_MAX_CUBES, "expected %d cubes, got %d", SIFT_PREAGG_MAX_CUBES, plan.ncubes);

	/* bucket_dist prioritizes sort_cols[0] (entity_id=1) ahead of a=2 */
	idx_doc = find_elem_cube(&plan, 5, SIFT_PCUBE_ELEMENTS);
	SIFT_CHECK(idx_doc == 0);
	SIFT_CHECK(plan.cube[idx_doc].ndistinct == 2);
	SIFT_CHECK(plan.cube[idx_doc].dist_leaf[0] == 1);
	SIFT_CHECK((plan.exempt & (1U << idx_doc)) != 0);

	/* 3-dim buckets list emits both 3-dim (8,9,10) and prefix 2-dim (8,9) PER_FACT cubes */
	idx_l3 = -1;
	for (int k = 0; k < plan.ncubes; k++)
		if ((plan.cube[k].flags & SIFT_PCUBE_KIND) == SIFT_PCUBE_KIND && plan.cube[k].ndims == 3 &&
			plan.cube[k].dim_leaf[0] == 8 && plan.cube[k].dim_leaf[1] == 9 && plan.cube[k].dim_leaf[2] == 10)
			idx_l3 = k;
	idx_l2 = find_elem_cube2(&plan, 8, 9, SIFT_PCUBE_KIND);
	SIFT_CHECK(idx_l3 >= 0 && idx_l2 >= 0);
	SIFT_CHECK((plan.cube[idx_l2].flags & SIFT_PCUBE_PER_FACT) != 0);
	SIFT_CHECK(plan.cube[idx_l2].bin_meas != 0);
	SIFT_CHECK(plan.cube[idx_l2].dist_leaf[0] == 1);
	SIFT_CHECK((plan.exempt & (1U << idx_l2)) != 0);
	SIFT_CHECK((plan.exempt & (1U << idx_l3)) != 0);

	idx_list_row = find_elem_cube2(&plan, 3, 1, SIFT_PCUBE_KIND);
	SIFT_CHECK(idx_list_row >= 0);
	SIFT_CHECK((plan.cube[idx_list_row].flags & (SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM)) ==
			   (SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM));
	SIFT_CHECK(plan.cube[idx_list_row].enum_leaf == 10);

	/* (deleted_at_nullflag=3, doc#key=5) cube exists and receives edist */
	idx_del_doc = find_elem_cube2(&plan, 3, 5, SIFT_PCUBE_ELEMENTS);
	SIFT_CHECK(idx_del_doc >= 0);
	SIFT_CHECK(plan.cube[idx_del_doc].dim_kind[0] == SIFT_PDIM_NULLFLAG);
	SIFT_CHECK((plan.cube[idx_del_doc].flags & SIFT_PCUBE_ELEM_ENUM) == 0);
	SIFT_CHECK(plan.cube[idx_del_doc].ndistinct == 2);
	SIFT_CHECK(plan.cube[idx_del_doc].dist_leaf[0] == 1);
	SIFT_CHECK((plan.exempt & (1U << idx_del_doc)) != 0);
}

static void
check_nullflag_excluded_from_edist(void)
{
	/*
	 * Sparse SIFT_PDIM_NULLFLAG columns (card=2, dist=true) must be excluded from bucket_dist()
	 * across Steps 1 (sort_cols[0]), 2 (ranked), and 3 (granule-0 fallback).
	 * Cols: 0=sparse_sort (sort_cols[0], nullflag), 1=sparse_other (nullflag), 2=real_dist (card 5),
	 *       3..5=doc map (len, #key, val with buckets).
	 */
	enum { NROWS = 200, NCOLS = 6 };
	SiftColIn	cols[NCOLS] = {0};
	const SiftDictEnc *dicts[NCOLS] = {0};
	SiftDictEnc dict = {0};
	const char *dict_strs[] = {"k0", "k1"};
	uint32		dict_lens[2] = {2, 2};
	uint32		eoff[NROWS + 1];
	uint32		elem_codes[NROWS];
	double		elem_vals[NROWS];
	int64		sp0_vals[NROWS], sp1_vals[NROWS], real_vals[NROWS];
	bool		sp_null[NROWS];
	bool		map_key[NCOLS] = {0};
	uint16		sort_cols[1] = {0};
	SiftPreaggDecl decl = {0};
	SiftPreaggPlan plan = {0};
	int			gstart[2] = {100, NROWS};
	SiftRows	rows = {0};
	int			idx_doc;

	for (int r = 0; r < NROWS; r++)
	{
		sp_null[r] = (r != 150);
		sp0_vals[r] = 1000 + r;
		sp1_vals[r] = 2000 + r;
		real_vals[r] = r % 5;
		eoff[r] = (uint32) r;
		elem_codes[r] = (uint32) (r % 2);
		elem_vals[r] = (double) (r % 10);
	}
	eoff[NROWS] = NROWS;
	dict = (SiftDictEnc) {.n = 2, .nrows = NROWS, .p = dict_strs, .len = dict_lens, .row_codes = elem_codes};

	cols[0] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .i = sp0_vals, .isnull = sp_null};
	cols[1] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .i = sp1_vals, .isnull = sp_null};
	cols[2] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_AUTO, .i = real_vals};
	cols[3] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_LIST, .eoff = eoff};
	cols[4] = (SiftColIn) {.kind = SIFT_CELL_STR, .hint = SIFT_CHINT_AUTO, .group1 = 4, .dcode = elem_codes};
	cols[5] = (SiftColIn) {.kind = SIFT_CELL_F8, .hint = SIFT_CHINT_AUTO, .group1 = 4, .f = elem_vals};
	map_key[4] = true;
	dicts[4] = &dict;

	decl.nbuckets = 1;
	decl.bleaf[0] = 5;
	decl.bcut[0][0] = 6.0;
	decl.bcut[0][1] = 8.0;

	rows = (SiftRows) {
		.nrows = NROWS,
		.ncols = NCOLS,
		.cols = cols,
		.nsort = 1,
		.sort_cols = sort_cols,
		.preagg = true,
		.preagg_decl = &decl,
		.map_key = map_key,
	};

	SIFT_CHECK(sift_preagg_v2_plan(&rows, dicts, gstart, 1, &plan));
	idx_doc = find_elem_cube(&plan, 4, SIFT_PCUBE_ELEMENTS);
	SIFT_CHECK(idx_doc == 0);
	SIFT_CHECK(plan.cube[idx_doc].ndistinct == 1);
	SIFT_CHECK(plan.cube[idx_doc].dist_leaf[0] == 2);

	/* Without real_vals (make col 2 a scaled numeric), neither nullflag column may enter edist across Steps 1-3 */
	cols[2] = (SiftColIn) {.kind = SIFT_CELL_INT, .hint = SIFT_CHINT_NUM64, .i = real_vals};
	SIFT_CHECK(sift_preagg_v2_plan(&rows, dicts, gstart, 1, &plan));
	idx_doc = find_elem_cube(&plan, 4, SIFT_PCUBE_ELEMENTS);
	SIFT_CHECK(idx_doc == 0);
	SIFT_CHECK(plan.cube[idx_doc].ndistinct == 0);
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
	int			idx_buckets, idx_m1, idx_m2, idx_m3, idx_l2, idx_row;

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
	SIFT_CHECKF(plan.ncubes == 25 && plan.ncubes <= SIFT_PREAGG_MAX_CUBES, "expected 25 cubes, got %d", plan.ncubes);

	/* Tier 0: buckets cube (l2 kind=20) must be slot 0 with bin_meas and PER_FACT */
	idx_buckets = find_elem_cube(&plan, 20, SIFT_PCUBE_KIND);
	SIFT_CHECKF(idx_buckets == 0, "buckets cube expected at slot 0, got %d", idx_buckets);
	SIFT_CHECK(plan.cube[idx_buckets].bin_meas != 0);
	SIFT_CHECK((plan.cube[idx_buckets].flags & SIFT_PCUBE_PER_FACT) != 0);
	SIFT_CHECK(plan.cube[idx_buckets].ndistinct > 0);
	SIFT_CHECK((plan.exempt & (1U << idx_buckets)) != 0);

	idx_row = find_elem_cube(&plan, 0, SIFT_PCUBE_KIND);
	SIFT_CHECK(idx_row >= 0);
	SIFT_CHECK((plan.cube[idx_row].flags & (SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM)) ==
			   (SIFT_PCUBE_PER_FACT | SIFT_PCUBE_ELEM_ENUM));
	SIFT_CHECK(plan.cube[idx_row].enum_leaf == 20);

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
	SIFT_CHECKF(plan.ncubes == 17 && plan.ncubes <= SIFT_PREAGG_MAX_CUBES, "expected 17 cubes, got %d", plan.ncubes);
	SIFT_CHECK(find_elem_cube(&plan, 20, SIFT_PCUBE_KIND) == 0);
	SIFT_CHECK(find_elem_cube(&plan, 17, SIFT_PCUBE_KIND) == 1);
	SIFT_CHECK((plan.exempt & (1U << 1)) != 0);
	check_r3_planning();
	check_nullflag_excluded_from_edist();
	pgshim_reset();
	return sift_check_summary();
}
