#include "postgres.h"

#include "col/f1/portable.h"
#include "test/common/check.h"
#include "test/common/chunk.h"
#include "test/common/pgshim.h"

extern void kt_cpu_init(void);

static void
check_dictionary(uint32 count)
{
	const SiftColDef leaf = {0, -1, SIFT_COLK_SCALAR, SIFT_COLS_STR, 0, 1, SIFT_COLT_TEXT, "label"};
	SiftColSchema *schema = sift_cschema_create(CurrentMemoryContext, &leaf, 1);
	SiftColBatch *batch = sift_cbatch_create(CurrentMemoryContext, schema);
	SiftColValue value = {0};
	SiftColRow	row = {.ncols = 1, .val = &value};
	SiftCUnitView view;
	TestChunk	chunk;
	StringInfoData out;
	Size		start;
	uint32	   *codes = palloc((count + SIFT_COL_PAD / sizeof(uint32)) * sizeof(*codes));
	char		label[16];

	value.v.s = label;
	sift_cbatch_reset(batch, 1);
	for (uint32 r = 0; r < count; r++)
	{
		uint32		block = SIFT_SB_PAGES + r / MaxHeapTuplesPerPage;
		uint32		offset = 1 + r % MaxHeapTuplesPerPage;

		sift_key_to_tid(((uint64) block << 16) | offset, &row.tid);
		value.len = snprintf(label, sizeof(label), "key%05u", r);
		sift_cbatch_add(batch, &row);
	}
	initStringInfo(&out);
	sift_cunit_encode(batch, NULL, NULL, NULL, true, false, NULL, &out, &start, NULL);
	SIFT_CHECK(sift_cunit_parse((const uint8 *) out.data + start, out.len - start, schema, &view));
	SIFT_CHECK(view.nrows == count && batch->dict[0]->n == count);
	SIFT_CHECK(test_unit_chunk(&view, 0, &chunk) && chunk.bits >= 16);
	sift_test_chunk_codes(chunk.raw, chunk.len, count, codes, count);
	for (uint32 r = 0; r < count; r++)
	{
		uint32		len;
		const char *read = sift_cdict_str(batch->dict[0], codes[r], &len);

		SIFT_CHECK(codes[r] == r);
		SIFT_CHECK(len == snprintf(label, sizeof(label), "key%05u", r) && memcmp(read, label, len) == 0);
	}
	pgshim_reset();
}

int
main(void)
{
	kt_cpu_init();
	check_dictionary(32769);
	check_dictionary(65537);
	return 0;
}
