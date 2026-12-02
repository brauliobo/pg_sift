/*
 * test/unit/table/f2/col_delta_compact.c - the plan of a garbage collection of a column delta chain (table/f2/col_delta/compact.c): a record every attribute of which a later record of the
 * row writes again is dropped when both writers committed before the horizon; one the later record does not cover, and one whose later writer is still in the horizon's reach, stays.
 * Every pass over the pages takes a cancel once a page, and a chain whose plan one allocation cannot hold fails with 54000 before it asks for the memory.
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
#include "table/f2/col_delta/compact.c"

enum { PART = 7, RUNNING_FROM = 100 };

volatile sig_atomic_t InterruptPending = false;
static int	interrupts;
static Size mock_maint_budget = 64 * 1024 * 1024;

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	(void) cls;
	return mock_maint_budget / (Size) Max(nparticipants * noperators, 1);
}

void
ProcessInterrupts(void)
{
	interrupts++;
}

static SiftHorizonStatus
status_of(void *ctx, TransactionId xid, FullTransactionId *fxid)
{
	*fxid = FullTransactionIdFromEpochAndXid(0, xid);
	return xid < RUNNING_FROM ? SIFT_H_COMMITTED_OLD : SIFT_H_RUNNING;
}

typedef struct Chain
{
	char	   *page;
	uint32		used;
	int			n;
} Chain;

/* A record of row ordinal `row` of the part writing the attributes of the mask */
static void
put_cols(Chain *c, uint64 part, uint16 row, TransactionId xmin, const SiftColDeltaCol *cols, int n)
{
	SiftColDeltaTarget t = {.part_gen = part,.granule_id = 0,.row_ordinal = row,.tid = ((uint64) 1 << 16) | (row + 1)};
	uint32		bytes;

	bytes = sift_col_delta_encode((uint8 *) c->page + SIFT_PAGE_DATA_OFFSET + c->used, SIFT_COL_DELTA_MAX_REC_BYTES, &t, xmin, 0, 0, cols, n);
	SIFT_CHECKF(bytes > 0, "the record encodes");
	c->used += bytes;
	c->n++;
	SiftPageSetUsed(c->page, c->used);
}

static void
put_in(Chain *c, uint64 part, uint16 row, TransactionId xmin, uint32 mask)
{
	SiftColDeltaCol cols[SIFT_COL_DELTA_MAX_COLS_PER_REC] = {0};
	int			n = 0;

	for (int a = 1; a < 16; a++)
		if (mask & (1u << a))
		{
			cols[n].attnum = (int16) a;
			cols[n].kind = SIFT_CELL_INT;
			cols[n].cell.i = xmin + a;
			n++;
		}
	put_cols(c, part, row, xmin, cols, n);
}

static void
put(Chain *c, uint16 row, TransactionId xmin, uint32 mask)
{
	put_in(c, PART, row, xmin, mask);
}

static void
test_superseded(void)
{
	Chain		c = {.page = palloc0(BLCKSZ),.used = sizeof(SiftColDeltaPageData)};
	SiftColDeltaChain chain = {.npages = 1,.arena = c.page};
	SiftColDeltaHorizon hz = {.ctx = NULL,.status = status_of};
	SiftColDeltaCompactPlan plan;
	uint64		live[1] = {PART};

	SiftPageSetUsed(c.page, c.used);
	put(&c, 1, 10, 1u << 3);
	put(&c, 1, 11, 1u << 3);
	put(&c, 1, 12, (1u << 3) | (1u << 4));
	put(&c, 2, 10, 1u << 5);
	put(&c, 2, 150, 1u << 5);
	put(&c, 3, 10, (1u << 3) | (1u << 4));
	put(&c, 3, 11, 1u << 3);
	put(&c, 4, 10, 1u << 3);
	put(&c, 4, 11, 1u << 4);
	put(&c, 4, 12, (1u << 3) | (1u << 4));
	sift_col_delta_compact_plan(&chain, NULL, 0, live, 1, &hz, UINT32_MAX, &plan);
	SIFT_CHECKF(plan.nrecords == c.n, "%d records planned, %d put", plan.nrecords, c.n);
	SIFT_CHECKF(plan.ndropped == 4, "the 4 superseded records go: %d", plan.ndropped);
	SIFT_CHECKF(plan.ncarry == 6, "the other 6 stay: %d", plan.ncarry);
	sift_col_delta_compact_plan_free(&plan);
	pfree(c.page);
}

static void
test_wide_superseded(void)
{
	enum { PAGES = 32, ROWS = 3000, PER_PAGE = 100 };
	SiftColDeltaChain chain = {.npages = PAGES * 2,.arena = palloc0(BLCKSZ * PAGES * 2)};
	SiftColDeltaHorizon hz = {.status = status_of};
	SiftColDeltaCompactPlan plan;
	SiftColDeltaCol col = {.attnum = 1600,.kind = SIFT_CELL_INT,.cell.i = 8};
	uint64		live = PART;

	for (int pass = 0; pass < 2; pass++)
		for (int p = 0; p < PAGES; p++)
		{
			Chain		c = {.page = chain.arena + (pass * PAGES + p) * BLCKSZ,.used = sizeof(SiftColDeltaPageData)};

			SiftPageSetUsed(c.page, c.used);
			for (int r = p * PER_PAGE; r < Min(ROWS, (p + 1) * PER_PAGE); r++)
				put_cols(&c, PART, r, 10 + pass, &col, 1);
		}
	sift_col_delta_compact_plan(&chain, NULL, 0, &live, 1, &hz, UINT32_MAX, &plan);
	SIFT_CHECK(plan.ndropped == ROWS && plan.ncarry == ROWS);
	sift_col_delta_compact_plan_free(&plan);
	pfree(chain.arena);
}

static void
test_large_budget_superseded(void)
{
	enum { PAGES = 64, ROWS = 3000, PER_PAGE = 50 };
	SiftColDeltaChain chain = {.npages = PAGES * 2,.arena = palloc0(BLCKSZ * PAGES * 2)};
	SiftColDeltaHorizon hz = {.status = status_of};
	SiftColDeltaCompactPlan plan;
	SiftColDeltaCol cols[2] = {
		{.attnum = 7,.kind = SIFT_CELL_INT,.cell.i = 8},
		{.attnum = 9,.kind = SIFT_CELL_INT,.cell.i = 12}
	};
	uint64		live = PART;

	/* 3000 rows x 2 cols = 6000 witnesses (> old fixed 4096 SEEN_PATCH_LIMIT) */
	for (int pass = 0; pass < 2; pass++)
		for (int p = 0; p < PAGES; p++)
		{
			Chain		c = {.page = chain.arena + (pass * PAGES + p) * BLCKSZ,.used = sizeof(SiftColDeltaPageData)};

			SiftPageSetUsed(c.page, c.used);
			for (int r = p * PER_PAGE; r < Min(ROWS, (p + 1) * PER_PAGE); r++)
				put_cols(&c, PART, r, 10 + pass, cols, 2);
		}
	sift_col_delta_compact_plan(&chain, NULL, 0, &live, 1, &hz, UINT32_MAX, &plan);
	SIFT_CHECKF(plan.ndropped == ROWS && plan.ncarry == ROWS,
				"expected all %d superseded rows (6000 witnesses > 4096) dropped, got ndropped=%d ncarry=%d",
				ROWS, plan.ndropped, plan.ncarry);
	sift_col_delta_compact_plan_free(&plan);
	pfree(chain.arena);
}

typedef struct MeasuredChain
{
	ChainSource	source;
	Size		peak;
} MeasuredChain;

static const char *
measured_page(void *ctx, int i, uint32 *count)
{
	MeasuredChain *m = ctx;

	m->peak = Max(m->peak, pgshim_live_bytes());
	return chain_page(&m->source, i, count);
}

static void
test_superseded_memory(void)
{
	enum { PAGES = 60, PER_PAGE = 50 };
	SiftColDeltaChain chain = {.npages = PAGES,.arena = palloc0(BLCKSZ * PAGES)};
	MeasuredChain measured = {.source = {&chain}};
	SiftColDeltaPageSource src = {.ctx = &measured,.npages = PAGES,.page = measured_page};
	SiftColDeltaHorizon hz = {.status = status_of};
	SiftColDeltaCompactPlan plan;
	uint64		live = PART;
	Size		baseline = pgshim_live_bytes();

	for (int p = 0; p < PAGES; p++)
	{
		Chain		c = {.page = chain.arena + p * BLCKSZ,.used = sizeof(SiftColDeltaPageData)};

		SiftPageSetUsed(c.page, c.used);
		put(&c, p * PER_PAGE, 10, 1u << 1);
		for (int i = 0; i < PER_PAGE; i++)
			put(&c, p * PER_PAGE + i, 11, 0x1fe);
	}
	mock_maint_budget = 4 * 1024 * 1024;
	sift_col_delta_compact_stream(&src, NULL, 0, &live, 1, &hz, UINT32_MAX, &plan);
	mock_maint_budget = 64 * 1024 * 1024;
	SIFT_CHECK(plan.ndropped == PAGES && plan.ncarry == PAGES * PER_PAGE);
	SIFT_CHECKF(measured.peak - baseline <= 384 * 1024, "supersession planning used %zu bytes", measured.peak - baseline);
	sift_col_delta_compact_plan_free(&plan);
	pfree(chain.arena);
}

enum { REWRITTEN = 7, OTHER = 8, MOVED_TO = 9 };

typedef struct Emitted
{
	uint64		part_gen[8];
	int			n;
} Emitted;

static void
emit_parts(void *ctx, SiftColDeltaBatch *page)
{
	Emitted    *e = ctx;
	const uint8 *p = page->bytes;

	for (int i = 0; i < page->nentries; i++)
	{
		SiftColDeltaEntryHdr h;

		memcpy(&h, p, sizeof(h));
		e->part_gen[e->n++] = h.part_gen;
		p += h.rec_bytes;
	}
	sift_col_delta_batch_free(page);
}

static bool
moved_to_part(void *ctx, uint64 tid, uint64 *part_gen, uint32 *granule_id, uint16 *row_ordinal)
{
	*part_gen = MOVED_TO;
	*granule_id = 0;
	*row_ordinal = (uint16) (tid & 0xFFFF);
	return true;
}

/* The records that stay come back in the order of the chain: the ones of the rewritten part at the row they moved to, the others as they were, and the superseded one not at all */
static void
test_carry(void)
{
	Chain		c = {.page = palloc0(BLCKSZ),.used = sizeof(SiftColDeltaPageData)};
	SiftColDeltaChain chain = {.npages = 1,.arena = c.page};
	SiftColDeltaHorizon hz = {.ctx = NULL,.status = status_of};
	SiftColDeltaCompactPlan plan;
	SiftColDeltaRemap remap = {.locate = moved_to_part};
	ChainSource cs = {&chain};
	SiftColDeltaPageSource src = {.ctx = &cs,.npages = 1,.page = chain_page};
	Emitted		out = {0};
	uint64		gens[1] = {REWRITTEN},
				live[2] = {REWRITTEN, OTHER};

	SiftPageSetUsed(c.page, c.used);
	put_in(&c, REWRITTEN, 1, RUNNING_FROM + 50, 1u << 3);
	put_in(&c, OTHER, 1, 10, 1u << 3);
	put_in(&c, REWRITTEN, 2, 10, 1u << 3);
	put_in(&c, REWRITTEN, 1, 11, 1u << 3);
	put_in(&c, OTHER, 2, 10, 1u << 3);
	put_in(&c, OTHER, 2, 11, 1u << 3);
	InterruptPending = true;
	interrupts = 0;
	sift_col_delta_compact_plan(&chain, gens, 1, live, 2, &hz, UINT32_MAX, &plan);
	SIFT_CHECKF(interrupts == 2, "the classifying pass and the walk back take a cancel at the page: %d", interrupts);
	SIFT_CHECKF(plan.nfolded == 1, "the settled record of the rewritten part folds: %d", plan.nfolded);
	SIFT_CHECKF(plan.ndropped == 1, "the superseded record of the other part goes: %d", plan.ndropped);
	SIFT_CHECKF(plan.ncarry == 4, "four stay: %d", plan.ncarry);
	SIFT_CHECKF(plan.nwant == 1, "the two records that move name one address: %d", plan.nwant);
	sift_col_delta_compact_carry(&plan, &src, FullTransactionIdFromEpochAndXid(0, 1000), &remap, emit_parts, &out);
	SIFT_CHECKF(interrupts == 3, "the carry takes a cancel at the page: %d", interrupts);
	InterruptPending = false;
	SIFT_CHECKF(out.n == 4, "four are written: %d", out.n);
	SIFT_CHECKF(out.n == 4 && out.part_gen[0] == MOVED_TO && out.part_gen[1] == OTHER && out.part_gen[2] == MOVED_TO && out.part_gen[3] == OTHER,
		  "in the order of the chain, the moved ones at their new part: %d %d %d %d", (int) out.part_gen[0], (int) out.part_gen[1], (int) out.part_gen[2], (int) out.part_gen[3]);
	sift_col_delta_compact_plan_free(&plan);
	pfree(c.page);
}

/* The first three records of the page: a source that ends where the chain ended when an earlier pass read it */
static const char *
first_three(void *ctx, int i, uint32 *count)
{
	*count = 3;
	return sift_col_delta_chain_page(((const ChainSource *) ctx)->chain, i);
}

/*
 * A carry fed twice: the plan of the records a pass saw, then the plan of the ones written after them on the same page (skipped by the second source): the records come back in the order
 * of the chain, and a later record of a row the first plan folded is not folded, as the second plan lets none fold
 */
static void
test_carry_tail(void)
{
	Chain		c = {.page = palloc0(BLCKSZ),.used = sizeof(SiftColDeltaPageData)};
	SiftColDeltaChain chain = {.npages = 1,.arena = c.page};
	SiftColDeltaHorizon hz = {.ctx = NULL,.status = status_of};
	SiftColDeltaCompactPlan head, tail;
	SiftColDeltaRemap remap = {.locate = moved_to_part};
	ChainSource cs = {&chain};
	SiftColDeltaPageSource first = {.ctx = &cs,.npages = 1,.page = first_three},
				rest = {.ctx = &cs,.npages = 1,.page = chain_page,.skip = 3};
	Emitted		out = {0};
	uint64		gens[1] = {REWRITTEN},
				live[2] = {REWRITTEN, OTHER};
	SiftColDeltaCarry *carry = sift_col_delta_carry_begin(emit_parts, &out);

	SiftPageSetUsed(c.page, c.used);
	put_in(&c, REWRITTEN, 1, 10, 1u << 3);
	put_in(&c, OTHER, 1, 10, 1u << 3);
	put_in(&c, REWRITTEN, 2, RUNNING_FROM + 50, 1u << 3);
	put_in(&c, REWRITTEN, 2, RUNNING_FROM + 60, 1u << 4);
	put_in(&c, OTHER, 2, 10, 1u << 3);
	put_in(&c, REWRITTEN, 1, 11, 1u << 4);
	sift_col_delta_compact_stream(&first, gens, 1, live, 2, &hz, UINT32_MAX, &head);
	SIFT_CHECKF(head.nrecords == 3 && head.nfolded == 1 && head.ncarry == 2, "the first plan: %d records, %d fold, %d stay", head.nrecords, head.nfolded, head.ncarry);
	sift_col_delta_carry_feed(carry, &head, &first, FullTransactionIdFromEpochAndXid(0, 1000), &remap);
	sift_col_delta_compact_stream(&rest, gens, 1, live, 2, &hz, 0, &tail);
	SIFT_CHECKF(tail.nrecords == 3 && tail.nfolded == 0 && tail.ncarry == 3, "the second plan: %d records, %d fold, %d stay", tail.nrecords, tail.nfolded, tail.ncarry);
	sift_col_delta_carry_feed(carry, &tail, &rest, FullTransactionIdFromEpochAndXid(0, 1100), &remap);
	sift_col_delta_carry_end(carry);
	SIFT_CHECKF(out.n == 5 && out.part_gen[0] == OTHER && out.part_gen[1] == MOVED_TO && out.part_gen[2] == MOVED_TO && out.part_gen[3] == OTHER && out.part_gen[4] == MOVED_TO,
				"five come back in the order of the chain: %d (%d %d %d %d %d)", out.n, (int) out.part_gen[0], (int) out.part_gen[1], (int) out.part_gen[2], (int) out.part_gen[3],
				(int) out.part_gen[4]);
	sift_col_delta_compact_plan_free(&head);
	sift_col_delta_compact_plan_free(&tail);
	pfree(c.page);
}

static void
moved_map_fn(void *arg)
{
	MovedMap	mm = {0};

	moved_map_reserve(&mm, *(int *) arg);
}

/* More moves than one allocation holds (a chain of short batch rows has them): the error says the chain is too long, before anything is allocated */
static void
test_moved_map_bound(void)
{
	int			nmoved = (PG_INT32_MAX / 2) + 1;

	SIFT_CHECKF(!pgshim_try(moved_map_fn, &nmoved), "a map of %d moves is not allocated", nmoved);
	SIFT_CHECKF(pgshim_sqlstate == ERRCODE_PROGRAM_LIMIT_EXCEEDED && strstr(pgshim_errmsg, "column delta chain") != NULL, "%d: %s", pgshim_sqlstate, pgshim_errmsg);
	pgshim_reset();
}

int
main(void)
{
	if (unit_wants("compact_superseded"))
		test_superseded();
	test_wide_superseded();
	test_large_budget_superseded();
	if (unit_wants("compact_superseded_memory"))
		test_superseded_memory();
	if (unit_wants("compact_carry"))
		test_carry();
	if (unit_wants("compact_carry_tail"))
		test_carry_tail();
	if (unit_wants("compact_moved_map_bound"))
		test_moved_map_bound();
	return sift_check_summary();
}
