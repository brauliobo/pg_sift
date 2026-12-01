#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/cscan/keyed.c"

volatile sig_atomic_t InterruptPending = false;
static int	nprocessed;

void
ProcessInterrupts(void)
{
	nprocessed++;
	InterruptPending = false;
}

/* The heap is built by hand; defined here so that the frontend one of libpgcommon, which brings its own palloc, is not linked */
binaryheap *
binaryheap_allocate(int capacity, binaryheap_comparator compare, void *arg)
{
	pgshim_unreached("binaryheap_allocate");
}

void
binaryheap_add(binaryheap *heap, bh_node_type d)
{
	pgshim_unreached("binaryheap_add");
}

bh_node_type
binaryheap_first(binaryheap *heap)
{
	pgshim_unreached("binaryheap_first");
}

void
binaryheap_replace_first(binaryheap *heap, bh_node_type d)
{
	pgshim_unreached("binaryheap_replace_first");
}

int32
ItemPointerCompare(ItemPointer a, ItemPointer b)
{
	uint64		x = (uint64) ItemPointerGetBlockNumberNoCheck(a) << 16 | ItemPointerGetOffsetNumberNoCheck(a),
				y = (uint64) ItemPointerGetBlockNumberNoCheck(b) << 16 | ItemPointerGetOffsetNumberNoCheck(b);

	return x < y ? -1 : x > y;
}

static KeyRow **rows;
static int64 nrows,
			ranked;

SiftFilter *
sift_filter_create(MemoryContext mcxt)
{
	return NULL;
}

void
sift_filter_add_page(SiftFilter *f, BlockNumber blk, const uint64 *offmask)
{
}

void
sift_plan_set_filter(SiftPlan *plan, const SiftFilter *filter)
{
}

SiftRanker *
sift_rank_begin(SiftPlan *plan, int64 k, SiftVerifyFn verify, void *arg)
{
	ranked = 0;
	return NULL;
}

bool
sift_rank_next(SiftRanker *r, ItemPointer tid, float4 *score)
{
	if (ranked == nrows)
		return false;
	*tid = rows[ranked++]->tid;
	*score = 1;
	return true;
}

void
sift_rank_end(SiftRanker *r)
{
}

static void
check_cancel(void)
{
	static KeyRow r[3];
	static KeyRow *p[3] = {&r[0], &r[1], &r[2]};
	SiftScanState ss = {.krows = p,.nkrows = lengthof(p)};
	KeyTop		t = {.ss = &ss};

	for (int i = 0; i < 3; i++)
		ItemPointerSet(&r[i].tid, i, 1);
	rows = p;
	nrows = 3;
	nprocessed = 0;
	InterruptPending = true;
	keyed_score(&ss, &t);
	for (int i = 0; i < lengthof(r); i++)
		SIFT_CHECK(r[i].score == 1);
	SIFT_CHECKF(nprocessed > 0, "the rows of a round were scored with a cancel pending");
}

int
main(void)
{
	check_cancel();
	return sift_check_summary();
}
