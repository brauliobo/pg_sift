#include "core/host.h"
#include "core/bounds.h"

#include "storage/lmgr.h"

#include "col/f2/compact/batch.h"
#include "col/f2/key_sig.h"
#include "col/f2/meta.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/vacuum/parallel.h"
#include "core/derived.h"
#include "core/f2/gate.h"
#include "core/maint/sched.h"
#include "core/part_lock.h"
#include "core/steps.h"
#include "core/visibility/visibility.h"
#include "core/wal_conflict.h"

static Size
batch_output_budget(const SiftPartitionEntry *entry)
{
	Size		est_parts = entry != NULL ? Max((Size) entry->nparts, (Size) (entry->total_bytes / BLCKSZ)) : 0;
	Size		maint_budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);

	return Min(est_parts * sizeof(SiftPartDesc), maint_budget);
}

void
sift_compact_batch_begin(SiftCompactBatch *b, uint64 version)
{
	sift_host_pin_heap();
	sift_fsm_meta_pool_drain(b->rel);
	sift_col_meta_maybe_upgrade_24(b->rel);
	b->list = sift_manifest_batch_begin(b->rel, b->entry, version, sift_f2_spec_key_sig(b->spec));
	b->outputs = sift_spool_budget(batch_output_budget(b->entry));
	b->xform_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift compact xform");
}

static void
batch_push_xform(SiftCompactBatch *b, SiftTransformDraft dr)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, batch_push_xform_visits, count));
	if (b->nxforms == b->xforms_cap)
	{
		b->xforms_cap = Max(b->xforms_cap * 2, 8);
		/* check-memory: allow bounded by compaction chunks in one vacuum batch */
		b->xforms = b->xforms == NULL ?
			palloc0_array(SiftTransformDraft, b->xforms_cap) :
			repalloc(b->xforms, b->xforms_cap * sizeof(*b->xforms));
	}
	b->xforms[b->nxforms++] = dr;
}

void
sift_compact_batch_record_xform(SiftCompactBatch *b, SiftTransformDraft *draft,
								const char *inputs, Size stride, int nold,
								const SiftPartDesc *outputs, int nnew, bool pure_granule_order,
								uint64 dead_dropped, uint64 aborted_dropped,
								const struct SiftLineageFoldBuf *fold_buf)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, batch_record_xform_visits, count));
	MemoryContext old;

	if (b == NULL || draft == NULL)
		return;
	if (sift_f2s_bridge_needed(b->rel))
	{
		old = MemoryContextSwitchTo(b->xform_cx);
		b->bridge_slots = lappend_int(b->bridge_slots, -1);
		llast_int(b->bridge_slots) = sift_f2s_bridge_begin(b->rel, b->entry->part_id, inputs, stride, nold, outputs, nnew);
		MemoryContextSwitchTo(old);
	}
	if (draft->populated)
	{
		draft->part_id = b->entry->part_id;
		sift_transform_draft_add_folds(draft, fold_buf);
	}
	else
		sift_transform_draft_capture_generic(draft, b->rel, b->entry->part_id, inputs, stride, nold,
											 outputs, nnew, pure_granule_order, dead_dropped,
											 aborted_dropped, false, fold_buf);
	if (!draft->populated)
		return;
	old = MemoryContextSwitchTo(b->xform_cx);
	{
		SiftTransformDraft *promoted = NULL;
		int			nprom = sift_transform_collect_inline_inputs(b->rel, inputs, stride, nold, &promoted);

		for (int i = 0; i < nprom; i++)
			batch_push_xform(b, promoted[i]);
		if (promoted != NULL)
			pfree(promoted);
	}
	batch_push_xform(b, sift_transform_draft_clone(draft));
	MemoryContextSwitchTo(old);
	sift_transform_draft_free(draft);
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

	sift_mem_init_sub(&mem, "f2_compact", sift_mem_allocset_exact_create(old, "f2_compact"), true, sift_maint_worker_budget_bytes(2, 1));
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
	const bool	bg = sift_maint_step_active();
	bool		lineage_locked = false;
	bool volatile commit_locked = false;
	bool volatile dep_hint = false;
	uint32 volatile commit_holdoff = 0;
	bool volatile part_locked = false;
	bool		ok = false;

	if (!b->changed)
		return false;
	SIFT_F2_GATE(SIFT_F2_GATE_COMPACT);
	SIFT_TEST_GATE(sift_test_release_gate, 6);
	(void) sift_wal_snapshot_conflict(b->rel, InvalidBlockNumber, b->stripped);
	if (b->nxforms > 0)
	{
		if (bg)
		{
			if (!(lineage_locked = ConditionalLockPage(b->rel, SIFT_F2_LINEAGE_LOCK_BLKNO, ExclusiveLock)))
				return false;
		}
		else
		{
			LockPage(b->rel, SIFT_F2_LINEAGE_LOCK_BLKNO, ExclusiveLock);
			lineage_locked = true;
		}
	}
	PG_TRY();
	{
		if (bg && !(part_locked = sift_part_lock_acquire(b->rel, b->entry->part_id, SIFT_PART_CHANGE, ExclusiveLock, true)))
			ok = false;
		else
		{
			if (lineage_locked)
			{
				sift_transform_dep_hint_begin(b->rel);
				dep_hint = true;
				commit_holdoff = InterruptHoldoffCount;
				commit_locked = sift_maint_par_commit_lock();
			}
			if (b->nxforms > 0)
			{
				b->xform_prep = sift_transform_prepare_batch(b->rel, b->xforms, b->nxforms);
				if (b->xform_prep.active)
				{
					if (b->xform_prep.nold_ext > 0)
						sift_manifest_batch_retire(b->list, b->xform_prep.old_ext, b->xform_prep.nold_ext);
					sift_manifest_batch_set_scope_ref(b->list, &b->xform_prep.ref);
				}
			}
			ok = sift_manifest_batch_publish(b->list, &b->committed);
		}
	}
	PG_FINALLY();
	{
		if (commit_locked)
			sift_maint_par_commit_unlock(commit_holdoff);
		if (dep_hint)
			sift_transform_dep_hint_end();
		if (part_locked)
			sift_part_lock_release(b->rel, b->entry->part_id, SIFT_PART_CHANGE, ExclusiveLock);
		if (lineage_locked)
			UnlockPage(b->rel, SIFT_F2_LINEAGE_LOCK_BLKNO, ExclusiveLock);
	}
	PG_END_TRY();
	if (!ok)
		return false;
	sift_derived_request_for_base(b->rel);
	return true;
}

void
sift_compact_batch_end(SiftCompactBatch *b)
{
	SIFT_LINEAR_WALK(walk, list_length(b->bridge_slots));
	sift_phase_visit(sift_resource_id(col_compact_publish, compact_batch_end_visits, count));
	foreach_int(slot, b->bridge_slots)
	{
		SIFT_WALK_STEP(walk);
		sift_f2s_bridge_finish(slot, b->committed);
	}
	if (!b->committed)
	{
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift vacuum abandon");
		MemoryContext old = MemoryContextSwitchTo(cx);

		sift_transform_abort(b->rel, &b->xform_prep);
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
	else
		sift_transform_commit(b->rel, &b->xform_prep);
	if (b->xform_cx != NULL)
		MemoryContextDelete(b->xform_cx);
	b->xform_cx = NULL;
	b->xforms = NULL;
	b->nxforms = b->xforms_cap = 0;
	sift_spool_close(b->outputs);
	sift_manifest_batch_end(b->list);
}
