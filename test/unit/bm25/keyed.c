#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "postgres/pg_exec_group.h"
#include "postgres/ffi.h"

volatile sig_atomic_t InterruptPending = false;
static int	nprocessed;

void
ProcessInterrupts(void)
{
	nprocessed++;
	InterruptPending = false;
}

static KeyRow **rows;
static int64 nrows,
			ranked;

bool
sift_rank_next(SiftRanker *r, ItemPointer tid, float4 *score)
{
	if (ranked == nrows)
		return false;
	*tid = rows[ranked++]->tid;
	*score = 1;
	return true;
}

static void
check_cancel(void)
{
	static KeyRow r[3];
	static KeyRow *p[3] = {&r[0], &r[1], &r[2]};
	CScanPg		h = {0};
	Bm25PgKeyAction a;
	SiftErrBuf	eb = {0};
	int			scored = 0;

	for (int i = 0; i < 3; i++)
		ItemPointerSet(&r[i].tid, i, 1);
	rows = p;
	nrows = 3;
	nprocessed = 0;
	InterruptPending = true;
	for (;;)
	{
		memset(&a, 0, sizeof(a));
		a.scan = &h;
		a.action = 11;
		SIFT_CHECK(bm25_pg_key_action(&a, &eb) == SIFT_STATUS_OK);
		CHECK_FOR_INTERRUPTS();
		if (!a.flag)
			break;
		scored++;
	}
	SIFT_CHECK(scored == 3);
	SIFT_CHECKF(nprocessed > 0, "the rows of a round were scored with a cancel pending");
}

int
main(void)
{
	check_cancel();
	return sift_check_summary();
}
