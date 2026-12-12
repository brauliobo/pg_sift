#include "core/host.h"
#include "core/bounds.h"

#include "col/f2/compact/batch.h"
#include "col/f2/key_sig.h"
#include "core/derived.h"
#include "core/f2/gate.h"
#include "core/maint/sched.h"
#include "core/visibility/visibility.h"
#include "core/wal_conflict.h"

void
sift_compact_batch_begin(SiftCompactBatch *b, uint64 version)
{
	sift_host_pin_heap();
	sift_fsm_meta_pool_drain(b->rel);
	b->list = sift_manifest_batch_begin(b->rel, b->entry, version, sift_f2_spec_key_sig(b->spec));
	b->outputs = sift_spool_budget(sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1) / 16);
}

static void
stage_outputs(SiftCompactBatch *b, SiftCompactChunk *run, SiftCompactResult *res)
{
	sift_phase_visit(sift_resource_id(col_compact_publish, stage_outputs_visits, count));
	res->nparts_out = run->nout;
	for (int i = 0; i < run->nout; i++)
	{
		SiftPartDesc *d = &run->out[i];

		sift_manifest_batch_put(b->list, d);
		b->plan_rewrites |= d->level == SIFT_MAX_PART_LEVEL || (d->flags & SIFT_PART_FLAG_UNFROZEN);
		sift_spool_write(b->outputs, d, sizeof(*d));
		d->header_blk = InvalidBlockNumber;
	}
	run->nout = 0;
	b->stripped = sift_fxid_max(b->stripped, res->stripped);
	b->changed = true;
}

uint64
sift_compact_batch_stage(SiftCompactBatch *b, SiftSpool *source, int n)
{
	sift_phase_visit(sift_resource_id(col_compact_publish, compact_batch_stage_visits, count));
	Relation rel = b->rel;
	uint64 id = b->entry->part_id;
	SiftMemTracker mem;
	SiftCompactResult res = {0};
	MemoryContext old = CurrentMemoryContext;
	SiftCompactChunk *run;
	bool done = false;

	sift_mem_init_sub(&mem, "f2_compact", sift_mem_allocset_create(old, "f2_compact"), true, sift_maint_worker_budget_bytes(2, 1));
	MemoryContextSwitchTo(mem.root_cx);
	run = palloc0(sizeof(*run));
	PG_TRY();
	{
		done = sift_compact_batch_write(b, source, n, &mem, run, &res);
		if (done)
			stage_outputs(b, run, &res);
		(void) sift_mem_used(&mem);
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(old);
		sift_derived_list_view_end(&run->derived);
		HOLD_INTERRUPTS();
		sift_compact_release_outputs_quiet(rel, id, run->out, run->nout);
		RESUME_INTERRUPTS();
		sift_mem_end(&mem);
	}
	PG_END_TRY();
	SIFT_COMPACT_NOTE(&res, false, done);
	return done ? res.bytes_out : 0;
}

bool
sift_compact_batch_publish(SiftCompactBatch *b)
{
	if (!b->changed)
		return false;
	SIFT_F2_GATE(SIFT_F2_GATE_COMPACT);
	SIFT_TEST_GATE(sift_test_release_gate, 6);
	(void) sift_wal_snapshot_conflict(b->rel, InvalidBlockNumber, b->stripped);
	if (!sift_manifest_batch_publish(b->list, &b->committed))
		return false;
	sift_derived_request_for_base(b->rel);
	return true;
}

void
sift_compact_batch_end(SiftCompactBatch *b)
{
	sift_phase_visit(sift_resource_id(col_compact_publish, compact_batch_end_visits, count));
	if (!b->committed)
	{
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift vacuum abandon");
		MemoryContext old = MemoryContextSwitchTo(cx);

		sift_spool_rewind(b->outputs);
		for (uint64 at = 0; at < sift_spool_len(b->outputs); at += sizeof(SiftPartDesc))
		{
			SiftPartDesc d;

			sift_spool_read(b->outputs, &d, sizeof(d));
			if (d.header_blk == InvalidBlockNumber)
				sift_compact_release_outputs_dv(b->rel, &d);
			else
				sift_compact_release_outputs_quiet(b->rel, b->entry->part_id, &d, 1);
			MemoryContextReset(cx);
		}
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cx);
	}
	sift_spool_close(b->outputs);
	sift_manifest_batch_end(b->list);
}
