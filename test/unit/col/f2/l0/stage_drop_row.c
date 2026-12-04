/*
 * test/unit/col/f2/l0/stage_drop_row.c - a staged row that goes (col/f2/l0/stage.c stage_part_drop_row) from a buffer that moves its last row into the gap: a row of another
 * subtransaction than the last one is marked instead, and when the rows after a marked one go, it is the last row of the buffer. It goes with them then, so no later drop moves
 * a row that went into the place of a live one (which would bring it back and leave its address unfound in the table of addresses).
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/f2/l0/stage.c"
#include "col/f2/l0/stage_part.c"

MemoryContext TopTransactionContext = NULL;

Bitmapset *
bms_add_member(Bitmapset *a, int x)
{
	if (a == NULL)
	{
		a = palloc0(offsetof(Bitmapset, words) + sizeof(bitmapword));
		a->type = T_Bitmapset;
		a->nwords = 1;
	}
	a->words[0] |= (bitmapword) 1 << x;
	return a;
}

Bitmapset *
bms_del_member(Bitmapset *a, int x)
{
	a->words[0] &= ~((bitmapword) 1 << x);
	return a;
}

bool
bms_is_member(int x, const Bitmapset *a)
{
	return a != NULL && (a->words[0] & ((bitmapword) 1 << x)) != 0;
}

void
bms_free(Bitmapset *a)
{
}

void
sift_rowbuf_drop_at(SiftRowBuf *rb, int row)
{
	rb->tid[row] = rb->tid[rb->n - 1];
	rb->subxid[row] = rb->subxid[rb->n - 1];
	rb->n--;
}

/* A stage of one buffer of rows at addresses 1..n, the subtransactions of which are subs */
static SiftTxnStage *
one_part_stage(const SubTransactionId *subs, int n)
{
	SiftTxnStage *st = palloc0(sizeof(SiftTxnStage));
	SiftRowBuf *rb = palloc0(sizeof(SiftRowBuf));

	rb->tid = palloc(n * sizeof(uint64));
	rb->subxid = palloc(n * sizeof(SubTransactionId));
	for (int r = 0; r < n; r++)
	{
		rb->tid[r] = (uint64) (r + 1);
		rb->subxid[r] = subs[r];
	}
	rb->n = n;
	st->cx = CurrentMemoryContext;
	st->nparts = 1;
	st->parts = palloc0(sizeof(SiftStagePart));
	st->parts[0].rb = rb;
	st->tid_min = 1;
	st->tid_max = (uint64) n;
	sift_stage_part_changed(st, &st->parts[0]);
	return st;
}

static void
check_live(const char *what, SiftTxnStage *st, const uint64 *live, int nlive)
{
	const SiftStagePart *p = &st->parts[0];

	SIFT_CHECKF(st->total_rows == (uint64) nlive, "%s: %llu rows staged, %d live", what, (unsigned long long) st->total_rows, nlive);
	SIFT_CHECKF(p->rb->n == 0 || !bms_is_member(p->rb->n - 1, p->dropped), "%s: the last row of the buffer is one that went", what);
	for (int i = 0; i < nlive; i++)
		SIFT_CHECKF(tid_htab_has(st, live[i]), "%s: live row %llu is not found", what, (unsigned long long) live[i]);
	for (int r = 0; r < p->rb->n; r++)
	{
		bool		is_live = false;

		for (int i = 0; i < nlive; i++)
			is_live |= p->rb->tid[r] == live[i];
		SIFT_CHECKF(is_live == !bms_is_member(r, p->dropped), "%s: row %llu at %d is %s", what, (unsigned long long) p->rb->tid[r], r, is_live ? "marked gone" : "back");
	}
}

/* Row 2 is marked (its subtransaction is not the last row's), row 3 goes and leaves it last: the drop of row 1 then moves no row that went */
static void
check_marked_row_left_last(void)
{
	static const SubTransactionId subs[] = {2, 2, 1};
	SiftTxnStage *st = one_part_stage(subs, lengthof(subs));
	static const uint64 none[] = {0};

	SIFT_CHECK(sift_stage_cancel_tid(st, 2));
	SIFT_CHECK(st->parts[0].ndropped == 1);
	SIFT_CHECK(sift_stage_cancel_tid(st, 3));
	check_live("a marked row left last", st, (const uint64[]) {1}, 1);
	SIFT_CHECK(sift_stage_cancel_tid(st, 1));
	check_live("every row gone", st, none, 0);
	SIFT_CHECK(st->parts[0].rb->n == 0 && st->parts[0].ndropped == 0 && st->ndropped == 0);
	SIFT_CHECK(!sift_stage_cancel_tid(st, 2));
}

/* Rows marked and moved in turn: whatever goes, the rows left are exactly the live ones */
static void
check_mixed_drops(void)
{
	static const SubTransactionId subs[] = {1, 2, 1, 3, 3, 2, 1, 3};
	static const uint64 order[] = {2, 8, 6, 4, 5, 1, 3, 7};
	SiftTxnStage *st = one_part_stage(subs, lengthof(subs));
	uint64		live[lengthof(subs)];
	int			nlive = lengthof(subs);

	for (int i = 0; i < nlive; i++)
		live[i] = (uint64) (i + 1);
	for (int k = 0; k < (int) lengthof(order); k++)
	{
		SIFT_CHECKF(sift_stage_cancel_tid(st, order[k]), "row %llu is not staged", (unsigned long long) order[k]);
		for (int i = 0; i < nlive; i++)
			if (live[i] == order[k])
				live[i] = live[--nlive];
		check_live("mixed drops", st, live, nlive);
	}
}

int
main(void)
{
	check_marked_row_left_last();
	check_mixed_drops();
	return sift_check_summary();
}
