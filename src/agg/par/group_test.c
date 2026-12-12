#include "postgres.h"

#ifdef SIFT_TESTING
#include "miscadmin.h"

#include "agg/par/fold.h"
#include "agg/group/cmp.h"
#include "core/test_phase.h"

void
sift_agg_test_checkpoint(const SiftAggParRun *r, bool handoff)
{
	const ParLocal *l = r->local;
	const SiftAggGroup *g = l->g;
	uint64		groups = 0;
	Size		source = 0;

	for (uint32 i = 0; i < l->env->nsources; i++)
		if (l->env->scan[i] != NULL)
			source += GetMemoryChunkSpace(l->env->scan[i]);
	for (int s = 0; s < g->nsets; s++)
		groups += g->set[s].cmp ? g->set[s].cmp->count : g->set[s].ht.count;
	elog(LOG, "ADMIT %d %d %s seg=%u gen=%u slot=%d worker=%d class=%d grant=%zu effective=" UINT64_FORMAT
		 " live=%zu query=%zu direct=%zu source=%zu groups=" UINT64_FORMAT " cap=" UINT64_FORMAT " merge=" UINT64_FORMAT
		 " rows=" UINT64_FORMAT " grans=" UINT64_FORMAT " claims=" UINT64_FORMAT " exported=" UINT64_FORMAT,
		 sift_test_phase_gate, MyProcPid, handoff ? "handoff" : "input", r->hdr->seg_handle, r->hdr->rescan_gen,
		 r->pid, IsParallelWorker(), g->mt.cls, g->mt.budget, g->budget, MemoryContextMemAllocated(l->cx, true),
		 MemoryContextMemAllocated(l->env->cx, true), MemoryContextMemAllocated(l->env->cx, false), source, groups,
		 r->export_cap, sift_agg_par_share(r->hdr), r->stats.rows_scanned, r->stats.grans_scanned,
		 r->stats.morsels_stolen, r->ring_recs);
	if (handoff)
		sift_test_phase_wait(SIFT_TEST_PHASE_AGG_HANDOFF);
	else
		sift_test_phase_wait(SIFT_TEST_PHASE_AGG_INPUT);
}
#endif
