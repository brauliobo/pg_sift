/*
 * agg/par/scan.c - a process that exits (FATAL) inside a guarded run nested in another leaves the barriers of both: the participants of the outer run are
 * not left waiting at its barrier for a participant that is gone.
 */
#include "postgres.h"

#include "agg/par/scan.c"
#include "host.h"
#include "test/common/check.h"
#include "test/common/pgshim.h"

static int	detached;

bool
BarrierDetach(Barrier *barrier)
{
	detached++;
	return false;
}

static SiftAggParDsmHdr hdr[2];
static SiftAggParRun runs[2];

static void
inner_body(SiftAggParRun *r)
{
	par_host_before_shmem_exit();
}

static void
outer_body(SiftAggParRun *r)
{
	sift_agg_par_guarded(&runs[1], inner_body);
}

static void
test_exit_in_a_nested_run_leaves_every_barrier(void)
{
	for (int i = 0; i < 2; i++)
		runs[i] = (SiftAggParRun) {.hdr = &hdr[i],.attached = true};
	sift_agg_par_guarded(&runs[0], outer_body);
	SIFT_CHECKF(!runs[0].attached && !runs[1].attached, "outer attached %d, inner attached %d", runs[0].attached, runs[1].attached);
	SIFT_CHECKF(detached == 2, "%d barriers left", detached);
}

static void
test_xact_abort_before_exit_detaches_once(void)
{
	SiftAggParDsmHdr h = {0};
	SiftAggParRun *r = calloc(1, sizeof(*r));

	*r = (SiftAggParRun) {.hdr = &h,.attached = true};
	detached = 0;
	Guarded g = {r, guarded};

	guarded = &g;
	guarded_xact_end(XACT_EVENT_PARALLEL_ABORT, 0);
	SIFT_CHECKF(!r->attached && detached == 1, "xact abort detaches once (attached=%d detached=%d)", r->attached, detached);
	free(r);
	par_host_before_shmem_exit();
	SIFT_CHECKF(detached == 1, "before_shmem_exit after xact abort must not re-read freed run (detached=%d)", detached);
	guarded = g.outer;
}

int
main(void)
{
	test_exit_in_a_nested_run_leaves_every_barrier();
	test_xact_abort_before_exit_detaches_once();
	return sift_check_summary();
}
