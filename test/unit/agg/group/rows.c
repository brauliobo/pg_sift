/*
 * test_group_rows - the records of the row spill of a grouped scan (agg/group/rows.c): a value of every fixed-width vector type, a wide numeric of SUM or AVG (SVEC_NUM256,
 * 32 bytes) too, goes into its record whole and comes back at the stride of its type in the replayed vector, for the last row of a batch as for the first.
 */
#include "postgres.h"

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "agg/group/rows.c"

static void
round_trip(SiftVecType type, uint16 r)
{
	const size_t width = sift_vec_cell_size(type);
	uint8	   *data = (uint8 *) TYPEALIGN(SIFT_VEC_ALIGN, palloc0(VEC_BYTES));
	const SiftVec v = {.data = data,.type = type,.dense = true,.all_valid = true,.len = SIFT_VEC_LEN};
	RowSlot		sl = {.data = (uint8 *) TYPEALIGN(SIFT_VEC_ALIGN, palloc0(VEC_BYTES))};
	SiftHugeBytes rec;
	RowInput	in;

	for (size_t i = 0; i < width; i++)
		data[(size_t) r * width + i] = (uint8) (r * 31 + i + 1);
	sift_hbytes_init(&rec, CurrentMemoryContext);
	sift_hbytes_init(&sl.bytes, CurrentMemoryContext);
	put_slot(&rec, &v, r);
	row_input(sift_hbytes_data(&rec), &in);
	SIFT_CHECK(in.len == width);
	slot_begin(&sl, &in.head);
	slot_add(&sl, r, &in);
	SIFT_CHECK(memcmp(sl.data + (size_t) r * width, data + (size_t) r * width, width) == 0);
}

int
main(void)
{
	const SiftVecType types[] = {SVEC_BOOL, SVEC_I32, SVEC_I64, SVEC_F64, SVEC_NUM64, SVEC_NUM128, SVEC_NUM256};

	for (int t = 0; t < lengthof(types); t++)
	{
		round_trip(types[t], 0);
		round_trip(types[t], 1);
		round_trip(types[t], SIFT_VEC_LEN - 1);
	}
	puts("test_group_rows: ok");
	return 0;
}
