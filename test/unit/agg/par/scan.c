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

static void
test_slots(uint64 total, uint64 fixed, uint32 slots, uint64 minimum)
{
	SiftParMemBudget budget = {0};
	const uint64 expected = fixed <= total && slots ? (total - fixed) / slots : 0;
	const bool	valid = sift_par_budget_init(&budget, total, fixed);

	SIFT_CHECK(valid == (fixed <= total));
	if (!valid)
	{
		SIFT_CHECK(budget.total_budget == 0);
		return;
	}
	budget.slots = slots;
	budget.slot_bytes = sift_par_budget_worker_limit(&budget, slots, minimum);
	SIFT_CHECK(budget.slot_bytes == (expected >= minimum ? expected : 0));
	for (uint32 mask = 0; mask < (1U << slots); mask++)
	{
		const uint32 gen = budget.generation;
		const uint32 active = budget.slot_bytes ? __builtin_popcount(mask) : 0;

		for (uint32 i = 0; i < slots; i++)
			if (mask & (1U << i))
				SIFT_CHECK(sift_par_budget_join(&budget, gen) == (budget.slot_bytes != 0));
		SIFT_CHECK(pg_atomic_read_u32(&budget.active_workers) == active);
		SIFT_CHECK(budget.peak_reserved == fixed + active * budget.slot_bytes);
		SIFT_CHECK(budget.peak_reserved <= total);
		SIFT_CHECK(!sift_par_budget_join(&budget, gen + 1));
		SIFT_CHECK(!sift_par_budget_leave(&budget, gen + 1));
		SIFT_CHECK(!sift_par_budget_close(&budget, slots + 1));
		if (active)
			SIFT_CHECK(!sift_par_budget_close(&budget, active - 1));
		SIFT_CHECK(sift_par_budget_close(&budget, active));
		SIFT_CHECK(!sift_par_budget_join(&budget, gen));
		if (active > 0)
		{
			SIFT_CHECK(!sift_par_budget_reset(&budget));
			for (uint32 i = 0; i < active; i++)
				SIFT_CHECK(sift_par_budget_leave(&budget, gen));
		}
		SIFT_CHECK(!sift_par_budget_leave(&budget, gen));
		SIFT_CHECK(!sift_par_budget_join(&budget, gen));
		SIFT_CHECK(sift_par_budget_reset(&budget));
		budget.slots = slots;
		SIFT_CHECK(!sift_par_budget_join(&budget, gen));
		SIFT_CHECK(pg_atomic_read_u32(&budget.active_workers) == 0);
	}
}

static void
test_handoff(uint64 grant)
{
	for (uint64 old = 0; old <= grant; old++)
		for (uint64 next = 0; next <= grant + 1; next++)
		{
			const bool	accepted = sift_mem_fits(grant, old, next);
			const uint64 overlap = old + (accepted ? next : 0);

			SIFT_CHECK(accepted == (old + next <= grant));
			SIFT_CHECK(overlap <= grant);
			for (uint32 cancel = 0; cancel < 2; cancel++)
			{
				SiftAggParDsmHdr h = {0};
				SiftAggParRun r = {.hdr = &h, .admitted = true, .attached = true};

				SIFT_CHECK(sift_par_budget_init(&h.mem_budget, grant + 1, 1));
				h.mem_budget.slots = 1;
				h.mem_budget.slot_bytes = grant;
				if (grant == 0)
					continue;
				SIFT_CHECK(sift_par_budget_join(&h.mem_budget, 0));
				sift_agg_par_leave(&r);
				SIFT_CHECK(pg_atomic_read_u32(&h.mem_budget.active_workers) == 1);
				if (cancel)
				{
					Guarded g = {&r, guarded};

					guarded = &g;
					guarded_abort();
					guarded = g.outer;
					SIFT_CHECK(pg_atomic_read_u32(&h.aborted) == 1);
				}
				release_slot(&r);
				SIFT_CHECK(!r.admitted && pg_atomic_read_u32(&h.mem_budget.active_workers) == 0);
				SIFT_CHECK(sift_par_budget_reset(&h.mem_budget));
			}
		}
}

static void
test_grants(void)
{
	for (uint64 total = 0; total <= 16; total++)
		for (uint64 fixed = 0; fixed <= total + 1; fixed++)
			for (uint32 slots = 0; slots <= 4; slots++)
				for (uint64 minimum = 1; minimum <= 2; minimum++)
					test_slots(total, fixed, slots, minimum);
	test_slots(UINT64_MAX, 0, 4, 1);
	test_slots(UINT64_MAX, UINT64_MAX - 1, 1, 1);
	test_slots(UINT64_MAX - 1, UINT64_MAX, 1, 1);
	for (uint64 grant = 0; grant <= 16; grant++)
		test_handoff(grant);
	SIFT_CHECK(!sift_mem_fits(UINT64_MAX, UINT64_MAX, 1));
	SIFT_CHECK(sift_mem_fits(UINT64_MAX, UINT64_MAX - 1, 1));
}

int
main(void)
{
	test_exit_in_a_nested_run_leaves_every_barrier();
	test_grants();
	test_xact_abort_before_exit_detaches_once();
	return sift_check_summary();
}
