/*
 * test/unit/table/f2/col_delta_cap.c - boundary test for col_delta chain_pages uint16 wraparound (table/f2/col_delta/col_delta.c): appending at PG_UINT16_MAX must trip SIFT_INVARIANT
 * instead of silently wrapping a->npages and page chain_pages to 0.
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/bench.h"
#include "test/common/pgshim.h"

bool		sift_test_col_delta = true;

#include "table/f2/col_delta/col_delta.c"
#include "table/f2/col_delta/batch_enc.c"

static BlockNumber
stub_dir_data_head(void *ctx, BlockNumber dir_head)
{
	return dir_head;
}

static bool
stub_append_head(void *ctx, BlockNumber head, BlockNumber dir_head, SiftColDeltaBatch *b, FullTransactionId next)
{
	return false;
}

static BlockNumber
stub_dir_promote(void *ctx, BlockNumber data_head, int npages)
{
	return data_head;
}

static BlockNumber
stub_dir_add(void *ctx, BlockNumber dir_head, const BlockNumber *blks, const SiftColDeltaBatch *parts, int n)
{
	return dir_head;
}

static uint64
stub_reserve_gens(void *ctx, uint32 n)
{
	return 100;
}

static uint16 last_depth = UINT16_MAX;

static BlockNumber
stub_new_page(void *ctx, const SiftColDeltaBatch *b, BlockNumber prev, uint16 depth, uint64 gen)
{
	last_depth = depth;
	return 999;
}

static void
stub_commit_anchor(void *ctx, const SiftColDeltaAnchor *a)
{
}

typedef struct AppendArg
{
	SiftColDeltaWriter *w;
	SiftColDeltaAnchor *a;
	SiftColDeltaBatch *b;
	FullTransactionId next;
} AppendArg;

static void
do_append(void *arg)
{
	AppendArg  *x = arg;

	sift_col_delta_chain_append(x->w, x->a, x->b, x->next);
}

int
main(void)
{
	SiftColDeltaWriter w = {
		.append_head = stub_append_head,
		.dir_data_head = stub_dir_data_head,
		.dir_promote = stub_dir_promote,
		.dir_add = stub_dir_add,
		.reserve_gens = stub_reserve_gens,
		.new_page = stub_new_page,
		.commit_anchor = stub_commit_anchor,
	};
	SiftColDeltaAnchor a = {
		.magic = SIFT_COL_DELTA_MAGIC,
		.version = SIFT_COL_DELTA_ANCHOR_VER,
		.npages = PG_UINT16_MAX,
		.delta_head_blkno = 500,
		.flags = SIFT_CDLA_INDEXED_DIR,
	};
	SiftColDeltaBatch b = {0};
	uint8		rec[SIFT_COL_DELTA_MAX_REC_BYTES];
	SiftColDeltaCol col = {.attnum = 2,.kind = SIFT_CELL_INT,.cell = {.i = 42}};
	SiftColDeltaTarget t = {.part_gen = 1,.granule_id = 0,.row_ordinal = 0,.tid = ((uint64) 1 << 16) | 1};
	FullTransactionId next = FullTransactionIdFromEpochAndXid(0, 100);
	uint32		n = sift_col_delta_encode(rec, sizeof(rec), &t, 10, 0, 0, &col, 1);
	AppendArg	arg = {.w = &w,.a = &a,.b = &b,.next = next};
	bool		ok;

	SIFT_CHECK(n > 0);
	sift_col_delta_batch_add(&b, next, rec);
	ok = pgshim_try(do_append, &arg);
	SIFT_CHECKF(!ok, "appending past PG_UINT16_MAX must trip SIFT_INVARIANT instead of wrapping");
	SIFT_CHECKF(a.npages == PG_UINT16_MAX, "anchor npages must not wrap to %u", a.npages);
	SIFT_CHECKF(last_depth != 0, "new_page depth must not wrap to 0");
	sift_col_delta_batch_free(&b);
	return sift_check_summary();
}
