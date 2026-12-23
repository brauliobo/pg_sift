#include "postgres.h"
#include <float.h>
#include "core/worker.h"
#include "core/bounds.h"
#include "core/u64set.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_index.h"
#include "commands/vacuum.h"
#include "datatype/timestamp.h"
#include "executor/instrument.h"
#include "miscadmin.h"
#include "storage/lmgr.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/memutils.h"
#include "utils/lsyscache.h"
#include "utils/timestamp.h"
#include "utils/snapmgr.h"

#include "agg/stats.h"
#include "agg/order/bsort.h"
#include "core/spool.h"
#include "col/compress.h"
#include "col/f2/cache.h"
#include "col/f2/part/format.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/derived/derived.h"
#include "col/f2/derived/dirty_plan.h"
#include "col/f2/tail_int.h"
#include "col/f2/derived/ledger_dir.h"
#include "col/f2/proj/proj.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/stats_test.h"
#include "col/f2/lookup/build.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/chunk_cow.h"
#include "table/f2/col_delta/col_delta.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/vacuum/run.h"
#include "core/catalog.h"
#include "core/crash_point.h"
#include "core/errctx.h"
#include "core/compat.h"
#include "core/f2/extent.h"
#include "core/f2/inspect.h"
#include "core/f2/progress.h"
#include "core/horizon.h"
#include "core/inspect.h"
#include "core/maint/maint.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/maint/vacuum.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/restrict.h"
#include "core/sql/inspect_ops.h"
#include "core/sql/sql.h"
#include "core/meta_peek.h"
#include "core/quarantine/quarantine.h"
#include "core/visibility/visibility.h"

#ifdef SIFT_TESTING
uint64 sift_derived_request_keys;
static uint64 plan_hydrations;
static uint64 l1_parts_walked;

PG_FUNCTION_INFO_V1(sift_test_derived_requests);

Datum
sift_test_derived_requests(PG_FUNCTION_ARGS)
{
	Datum v[] = {Int64GetDatum(sift_derived_request_keys), Int64GetDatum(plan_hydrations), Int64GetDatum(l1_parts_walked)};
	bool n[lengthof(v)] = {0};

	return sift_result_row(fcinfo, v, n);
}
#endif

static const SiftDerivedRecord *
source_record(const SiftDerivedLedger *ledger, uint64 gen, int *pos, SiftDerivedRecord *item,
			  uint64 *last_gen, bool *missing)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, source_record_visits, count));
	if (ledger == NULL) return NULL;
	while (*pos < ledger->n)
	{
		sift_derived_get(ledger, *pos, item);
		if (item->link.src_gen >= gen)
		{
			if (item->link.src_gen == gen) { if (last_gen) *last_gen = gen; return item; }
			return NULL;
		}
		if (missing && !sift_derived_is_synthetic_gen(item->link.src_gen) && item->link.src_gen != *last_gen)
			*missing = true;
		(*pos)++;
	}
	return NULL;
}

static SiftMaintStep
build_parts(Relation heap, Relation index, const SiftDerivedBase *base, const SiftDerivedLedger *previous,
			const SiftPlanSnapshot *plan, SiftDerivedBuild *build, const IndexInfo *info, uint64 cap, bool building)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, build_parts_visits, count));
	const SiftDerivedOps *ops = sift_derived_ops(index);
	void       *spec = ops->prepare(heap, index, base, false);
	SiftBlockSort *sorted;
	SiftSpool  *pending = NULL;
	SiftDerivedDirtyPlan dplan = {0};
	int         n = 0, pos = 0;
	bool        more = false, remaining_after = false, did_work = false, yielded = false;
	uint16      defer_reasons = 0;
	SiftDerivedResumeCursor cursor = previous != NULL ? previous->resume : (SiftDerivedResumeCursor) {0}, next_cursor = {0};
	MemoryContext part_cx;

	if (spec == NULL)
	{
		build->ledger.header.derived_state = SIFT_DERIVED_DETACHED;
		return SIFT_MSTEP_DONE;
	}
	build->previous = previous;
	build->plan = plan;
	if (ops->kind == SIFT_AM_PREAGG && ((const SiftPreaggIndexSpec *) spec)->lookup.decl != NULL)
	{
		SiftDerivedListBuildView *view = palloc_object(SiftDerivedListBuildView);

		sift_progress_subphase("lookup_prepare");
		*view = sift_derived_list_prepare_on(&((const SiftPreaggIndexSpec *) spec)->lookup, info == NULL);
		if (view->status == SIFT_LOOKUP_BUSY)
			return SIFT_MSTEP_BUSY;
		if (view->status == SIFT_LOOKUP_SNAPSHOT) { sift_maint_skip(SIFT_SKIP_SNAPSHOT_HELD); return SIFT_MSTEP_DEFERRED; }
		view->cx = build->guard.cx;
		build->lookup_view = view;
	}
	sift_progress_subphase("source_collect");
	sorted = sift_derived_sources(base->rel, plan,
		sift_derived_col_delta_bloom(ops, spec), build->budget, build->unchanged);
	uint64      dirty_done = 0, last_prev_gen = 0;
	if (info == NULL) { sift_maint_set_phase(SIFT_PHASE_PLAN); sift_progress_build_phase("plan", 0); }
	sift_progress_subphase("dirty_plan");
	sift_derived_plan_from_sorted(heap, index, base, ops, spec, previous, plan,
								  build->lookup_view, previous != NULL ? previous->verdict : NULL,
								  sorted, cursor, info != NULL ? 0 : cap, &dplan);
	n = dplan.nparts;
	cursor = dplan.cursor;
	if (build->trigger == SIFT_DTRIG_NONE && dplan.rebuild_reasons != 0)
		build->trigger = (dplan.rebuild_reasons & SIFT_DREBUILD_NEW_PART) ? SIFT_DTRIG_BASE_L0 :
			(dplan.rebuild_reasons & SIFT_DREBUILD_LOOKUP) ? SIFT_DTRIG_LOOKUP_JOURNAL : SIFT_DTRIG_BASE_DV;
	build->scan_cap = cap;
	build->scanned_bytes = 0;
	build->report_progress = info == NULL;
	if (info != NULL) sift_f2_progress_parts(index, dplan.total_rows, n);
	else sift_progress_build_phase("scan", dplan.candidate_rows);
	SiftDerivedSourcePart *parts = NULL;
	int parallel_n = 0;

	if ((info != NULL || (building && (previous == NULL || previous->n == 0))) &&
		n > 0 && ops->parallel && n <= build->budget / 8 / sizeof(*parts))
	{
		const int	par_w = info == NULL ? sift_derived_refresh_max_workers(heap, index) : 0;

		parts = palloc_array(SiftDerivedSourcePart, n);
		for (int i = 0; i < n; i++)
			parts[i] = dplan.parts[i].source;
		for (uint64 bytes = 0; parallel_n < n && (info != NULL || bytes < cap || (par_w > 0 && parallel_n <= par_w)); parallel_n++)
			bytes += parts[parallel_n].part.nbytes;
	}
	const SiftMaintPhase phase = ops->kind == SIFT_AM_PROJ ? SIFT_PHASE_PROJ_REFRESH : SIFT_PHASE_PREAGG;
	bool		busy = sift_maint_step_lock_waiter();

	if (busy) defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
	else if (sift_maint_step_cap_yield()) busy = true;
	const bool	par_ok = !busy && ops->parallel && (ops->allow_parallel == NULL || ops->allow_parallel(spec));

	if (previous != NULL && previous->n > 0 && !(dplan.dirty_parts > 0 && dplan.rebuild_reasons == SIFT_DREBUILD_LINEAGE && n == previous->n)) sift_fsm_reclaim_maintenance(index);
	if (par_ok && parallel_n > 0 &&
		(info != NULL || (sift_maint_stage(phase, 0, (uint64) n), true)) &&
		sift_derived_parallel_build(heap, index, base, info, parts, parallel_n, spec, build))
	{
		busy = sift_maint_step_lock_waiter();
		if (busy) defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
		build->rebuilt_batches += (uint64) parallel_n;
		build->written_bytes += build->source_written_bytes;
		build->source_written_bytes = 0;
		if (info == NULL && !busy) sift_maint_stage(phase, (uint64) parallel_n, (uint64) n);
		more = parallel_n < n;
		did_work = true;
		remaining_after |= more;
		if (more && info == NULL) { defer_reasons |= SIFT_DDEFER_BUDGET; next_cursor.src_gen = parts[parallel_n - 1].part.part_gen; }
		else if (more) defer_reasons |= SIFT_DDEFER_BUDGET;
	}
	else if (par_ok && info == NULL && previous != NULL && previous->n > 0 && dplan.dirty_parts > 0 &&
			 cursor.granule == 0 && n <= build->budget / 8 / sizeof(*parts) &&
			 sift_derived_parallel_refresh(heap, index, base, previous, spec, &dplan, cap, building, phase,
										   build, &more, &next_cursor, &did_work, &defer_reasons))
	{
		busy = sift_maint_step_lock_waiter();
		if (busy) defer_reasons |= SIFT_DDEFER_LOCK_WAITER;
		remaining_after |= more;
	}
	else if (!busy)
	{
		const bool	by_granule = build->ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS;

		if (info == NULL && dplan.dirty_parts > 0) sift_maint_stage(phase, 0, dplan.dirty_parts);
		build->ledger.output = palloc0_object(SiftDerivedOutput);
		build->ledger.output->records = sift_spool_budget(build->budget / 8);
		build->checked_missing_prev = true;
		build->settled = palloc_array(SiftDerivedEpoch, Max(n, 1));
		part_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift derived base part");
		for (int i = 0; i < n; i++)
		{
			const SiftDerivedPartPlan *pp = &dplan.parts[i];
			const SiftDerivedSourcePart *s = &pp->source;
			SiftDerivedRecord item;
			const SiftDerivedRecord *old = source_record(previous, s->part.part_gen, &pos, &item, &last_prev_gen, &build->has_missing_prev);
			SiftDerivedPartDisp disp;

			CHECK_FOR_INTERRUPTS();
			if ((busy = sift_maint_step_lock_waiter())) { defer_reasons |= SIFT_DDEFER_LOCK_WAITER; break; }
			if (!yielded && sift_maint_step_cap_yield()) { if (!did_work) { busy = true; break; } yielded = true; }
			disp = sift_derived_part_disp(pp, yielded || (did_work && sift_derived_budget_hit(build)), &defer_reasons);
			if (disp != SIFT_DPART_LINEAGE && disp != SIFT_DPART_REBUILD)
			{
				sift_derived_apply_carried_disp(disp, ops, previous, s, old, by_granule, &pos, build, &pending);
				if (disp == SIFT_DPART_UNSETTLED_CARRY)
					did_work = true;
				else if (disp == SIFT_DPART_DEFERRED_CARRY || disp == SIFT_DPART_DEFERRED_PENDING)
				{
					more = true;
					remaining_after |= !(pp->before_cursor || pp->after_target);
				}
			}
			else
			{
				if (old != NULL && (old->link.flags & SIFT_DERIVED_GLOBAL_MEMBER)) build->global_member_invalidated = true;
				MemoryContext cx = MemoryContextSwitchTo(part_cx);
				bool		prefix_stale = false;
				bool		merged;

				if (!building) sift_vacuum_delay_point();
				if (cursor.src_gen == s->part.part_gen && cursor.granule > 0 &&
					build->ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS && old != NULL &&
					sift_derived_copy_granule_prefix(index, ops, s, previous, cursor.granule, build, &prefix_stale))
				{
					build->resume_granule = cursor.granule;
					if (pp->dirty_bits != NULL)
					{
						prefix_stale = false;
						for (uint32 g = 0; g < cursor.granule && !prefix_stale; g++)
							prefix_stale = (pp->dirty_bits[g / 64] & (UINT64_C(1) << (g % 64))) != 0;
					}
					more |= prefix_stale;
				}
				const uint64 before_bytes = build->ledger.header.total_derived_bytes, before_scanned = build->scanned_bytes;
				const uint64 before_rows = build->progress_rows, before_rescanned = build->base_rows_rescanned;

				merged = !build->resume_granule && ops->merge_part && previous && ops->merge_part(heap, index, base, spec, s, previous, build);
				build->plan_dirty_bits = pp->dirty_bits;
				if (!merged) ops->build_part(heap, index, base, spec, s, build);
				build->plan_dirty_bits = NULL;
				MemoryContextSwitchTo(cx);
				MemoryContextReset(part_cx);
				sift_colz_cctx_release();
				sift_mem_trim_os();
				if ((busy = sift_maint_step_lock_waiter())) { build->yielded = false; defer_reasons |= SIFT_DDEFER_LOCK_WAITER; break; }
				const bool	whole = !build->yielded && !prefix_stale;

				sift_derived_finish_source(ops, s, previous, old, build, before_bytes, before_scanned, merged, &next_cursor, &yielded, &more);
				if (whole)
					build->settled[build->nsettled++] = sift_derived_epoch_of(s->part_id, &s->part);
				if (yielded) defer_reasons |= SIFT_DDEFER_BUDGET;
				did_work = true;
				if (info == NULL && dplan.dirty_parts > 0) sift_maint_stage(phase, ++dirty_done, dplan.dirty_parts);
				if (info == NULL) { const uint64 dec = build->base_rows_rescanned - before_rescanned, rep = build->progress_rows - before_rows; if (dec > rep) sift_derived_progress_rows(build, dec - rep); }
				if (!building) sift_f2_pace_pay();
				if ((busy = sift_maint_step_lock_waiter())) { defer_reasons |= SIFT_DDEFER_LOCK_WAITER; break; }
				if (sift_maint_step_cap_yield()) yielded = true;
			}
			if (info != NULL) sift_f2_progress_part_done(index, s->part.nrows);
		}
		MemoryContextDelete(part_cx);
		if (pending && !busy) sift_derived_retain_superseded(base->rel, previous, build, pending);
		if (pending) sift_spool_close(pending);
	}
	Assert(!build->yielded);
	if (!did_work && dplan.plan_budget_deferred && dplan.last_planned_gen != 0) next_cursor = (SiftDerivedResumeCursor) {.src_gen = dplan.last_planned_gen};
	if (next_cursor.src_gen != 0 && dplan.target_gen != 0) next_cursor = sift_derived_cursor_with_target(next_cursor.src_gen, next_cursor.granule, dplan.target_gen);
	build->ledger.resume = !more ? (SiftDerivedResumeCursor) {0} :
		(!did_work && !dplan.plan_budget_deferred) ? cursor :
		(next_cursor.granule > 0 || remaining_after) ? next_cursor : (SiftDerivedResumeCursor) {0};
	if (more) { uint64 rem = dplan.candidate_granules > build->granules_read ? dplan.candidate_granules - build->granules_read : 1; build->ledger.diag_flags |= SIFT_DERIVED_DIAG_HAS_DIRTY; build->ledger.diag_dirty_granules = (uint32) Min(rem, PG_UINT32_MAX); }
	else { build->ledger.diag_flags &= (uint16) ~SIFT_DERIVED_DIAG_HAS_DIRTY; build->ledger.diag_dirty_granules = 0; }
	if (info == NULL && !busy) sift_derived_report_telemetry(&dplan, build, defer_reasons);
	sift_derived_dirty_plan_free(&dplan); if (parts != NULL) pfree(parts);
	if (build->ledger.output != NULL) sift_spool_rewind(build->ledger.output->records);
	if (busy) { sift_derived_list_view_end(build->lookup_view); build->lookup_view = NULL; return SIFT_MSTEP_BUSY; }
	if (info == NULL) sift_maint_set_phase(SIFT_PHASE_FINISH);
	sift_progress_build_phase("finish", 0);
	if (info != NULL) sift_f2_progress_phase(SIFT_F2_PHASE_WRITE);
	if (build->checked_missing_prev)
		sift_derived_note_prev_tail(previous, pos, last_prev_gen, build);
	build->partial_step = more;
	if (ops->finish != NULL &&
		(!more || !building || ops->kind != SIFT_AM_PREAGG || ((const SiftPreaggIndexSpec *) spec)->granularity != SIFT_PREAGG_GLOBAL))
		ops->finish(index, spec, previous, build);
	if (build->lookup_view != NULL && (!more || (previous != NULL && previous->lookup_certified)))
		build->ledger.lookup_certified = (memcpy(build->ledger.certified_lookup, more ? previous->certified_lookup : build->lookup_view->stamps.stamp, sizeof(build->ledger.certified_lookup)), true);
	sift_derived_list_view_end(build->lookup_view);
	build->lookup_view = NULL;
#ifdef SIFT_TESTING
	if (info != NULL)
		sift_f2_build_set_derived_parts(n, build->guard.nparts);
#endif
	return more ? SIFT_MSTEP_MORE : SIFT_MSTEP_DONE;
}

static void
capture_epochs(Relation base, const SiftPlanSnapshot *plan, SiftDerivedLedger *ledger)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, capture_epochs_visits, count));
	int n = 0;

	for (int i = 0; i < plan->npartitions; i++)
		for (int j = 0; j < plan->partlists[i].nparts; j++)
			n += plan->partlists[i].parts[j].level > 0;
	ledger->validated.version = plan->manifest_version;
	ledger->epochs = palloc_array(SiftDerivedEpoch, Max(1, n));
	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPlanPartList *list = &plan->partlists[i];

		for (int j = 0; j < list->nparts; j++)
		{
			SiftPartDesc *part = (SiftPartDesc *) &list->parts[j];

			if (!part->level)
				continue;
			sift_dv_refresh_desc(base, part);
			sift_derived_epoch_add(ledger, list->part_id, part);
		}
	}
	qsort(ledger->epochs, n, sizeof(*ledger->epochs), sift_derived_epoch_cmp);
}

static bool
checked_epochs(Relation index, Relation base, const SiftDerivedOps *ops, const SiftPlanSnapshot *plan,
			   const SiftDerivedLedger *previous, uint32 nlinks, SiftDerivedLedger *check)
{
	if (!previous->v3 || previous->resume.src_gen != 0 ||
		!previous->header.synced_base_manifest_version || previous->validated.count > nlinks)
		return false;
	if (sift_derived_track_col_delta(ops))
	{
		if (plan->tails == NULL)
			return false;
		for (int i = 0; i < plan->npartitions; i++)
			if (plan->tails[i].has_col_delta)
				return false;
	}
	if (!previous->has_dv && previous->validated.version && previous->validated.version == plan->manifest_version)
		return true;
	return (capture_epochs(base, plan, check), sift_derived_epochs_current(index, previous, check));
}

/* The sources whose epoch is the one the last complete refresh validated: no edit, delete or column delta reached them since */
static SiftU64Set *
unchanged_sources(Relation index, const SiftDerivedOps *ops, const SiftPlanSnapshot *plan,
				  const SiftDerivedLedger *previous, const SiftDerivedLedger *fresh)
{
	SiftU64Set *set, cd_parts;
	uint32		j = 0;

	sift_phase_visit(sift_resource_id(col_derived_stream, unchanged_sources_visits, count));
	if (!previous->v3 || previous->header.derived_state != SIFT_DERIVED_READY || previous->resume.src_gen != 0 ||
		!previous->header.synced_base_manifest_version || !previous->validated.version ||
		previous->validated.count > (uint32) previous->n || previous->epochs == NULL || fresh->epochs == NULL ||
		!sift_derived_epochs_sufficient(index, ops, NULL, previous) || (sift_derived_track_col_delta(ops) && plan->tails == NULL))
		return NULL;
	sift_u64set_init(&cd_parts, 0);
	if (sift_derived_track_col_delta(ops))
		for (int i = 0; i < plan->npartitions; i++)
			if (plan->tails[i].has_col_delta)
				(void) sift_u64set_add(&cd_parts, plan->partitions[i].part_id);
	set = palloc_object(SiftU64Set);
	sift_u64set_init(set, Max(fresh->validated.count, 1));
	for (uint32 i = 0; i < fresh->validated.count; i++)
	{
		const SiftDerivedEpoch *e = &fresh->epochs[i];

		while (j < previous->validated.count && sift_derived_epoch_cmp(&previous->epochs[j], e) < 0)
			j++;
		if (j < previous->validated.count && memcmp(&previous->epochs[j], e, sizeof(*e)) == 0 &&
			!sift_u64set_has(&cd_parts, e->part_id))
			(void) sift_u64set_add(set, e->src_gen);
	}
	sift_u64set_free(&cd_parts);
	return set;
}

static bool
l1_parts_current(Relation heap, Relation index, const SiftDerivedBase *base, const SiftDerivedOps *ops,
				 const SiftDerivedLedger *ledger, const SiftPlanSnapshot *plan, bool sync_stamps, const SiftU64Set *unchanged)
{
	int         n = 0, prev_gens = 0;
	uint64      att_bloom = 0;
	const void *spec = NULL;
	SiftTblVis  vis;

	if (ledger->header.derived_state != SIFT_DERIVED_READY)
		return false;
	if (sift_derived_track_col_delta(ops))
	{
		Snapshot	snap;

		spec = ops->prepare(heap, index, base, false);
		if (spec == NULL || (snap = sift_vacuum_maint_snap(true)) == NULL)
			return false;
		att_bloom = sift_derived_col_delta_bloom(ops, spec);
		sift_tbl_f2_vis_begin(&vis, base->rel, snap);
	}
	sift_plan_ensure_inputs(base->rel, &plan, CurrentMemoryContext, att_bloom);
	prev_gens = sift_derived_ledger_gens(ledger);
	for (int i = 0; i < plan->npartitions; i++)
		for (int j = 0; j < plan->partlists[i].nparts; j++)
		{
			const SiftPartDesc *part = &plan->partlists[i].parts[j];
			SiftDerivedSourcePart source;

			if (part->level == 0)
				continue;
			n++;
#ifdef SIFT_TESTING
			l1_parts_walked++;
#endif
			source = sift_derived_source_part(base->rel, plan, i, part, att_bloom, &vis);
			source.unchanged = unchanged != NULL && sift_u64set_has(unchanged, part->part_gen);
			int pos = sift_derived_lower(ledger, part->part_gen);
			SiftDerivedRecord item;

			if (!sift_derived_source_checked(index, sync_stamps ? NULL : base, ops, ledger, &source, source_record(ledger, part->part_gen, &pos, &item, NULL, NULL), base, plan, spec))
				return false;
		}
	return n == prev_gens;
}

static bool last_refresh_payload_unchanged = false;
bool
sift_derived_refresh(Relation heap, Relation index, const SiftDerivedBase *base, bool populate, const IndexInfo *info, SiftMaintStep *step)
{
	const SiftDerivedOps *ops = sift_derived_ops(index);

	sift_phase_visit(sift_resource_id(col_derived_refresh, derived_refresh_visits, count));
	if (populate && sift_vacuum_snapshot_blocked())
	{
		if (step != NULL) { sift_maint_skip(SIFT_SKIP_SNAPSHOT_HELD); *step = SIFT_MSTEP_DEFERRED; }
		return false;
	}
	SiftColMetaPageData meta = sift_col_meta_read(index);
	TimestampTz refresh_start = GetCurrentTimestamp();
	SiftDerivedLedger previous;
	SiftDerivedBuild *build = palloc0(sizeof(*build));
	SiftDerivedLinkHeader *header = &build->ledger.header;
	const SiftPlanSnapshot *plan = NULL;
	bool        same, same_mode, scope_snapshot, current = false, has_superseded = false;
	bool        guarded = base->rel != NULL && populate && sift_horizon_read_guard(base->rel);
	int         bridge_pin = base->rel != NULL && populate && ops->kind == SIFT_AM_SCOPE ? sift_f2s_bridge_build_begin(base->rel) : -1;
	int volatile lineage_consumer = -1;
	SiftPartDesc superseded = {0};
	volatile bool changed = false;
#ifdef SIFT_TESTING
	const BufferUsage io = pgBufferUsage;
	const WalUsage wal = pgWalUsage;
#endif

	build->budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1);
	build->ledger.has_diag = true;
	*header = sift_derived_identity(base, index);
	if (populate && base->rel && !ops->build && info == NULL)
	{
		sift_derived_ledger_read(index, &meta, &previous, true);
		if (sift_derived_same_base(header, &previous.header) && previous.header.derived_state == SIFT_DERIVED_READY)
		{
			plan = sift_plan_cache_get(base->rel, CurrentMemoryContext);
			sift_plan_ensure_hydrated(base->rel, &plan, CurrentMemoryContext);
			if (checked_epochs(index, base->rel, ops, plan, &previous, meta.nderived_links, &build->ledger))
				current = sift_derived_epochs_sufficient(index, ops, &meta, &previous);
		}
	}
	if (!current)
		sift_derived_previous(index, &meta, &previous);
	same = sift_derived_same_base(header, &previous.header);
	scope_snapshot = base->rel != NULL && populate && ops->kind == SIFT_AM_SCOPE && (!same || previous.n == 0);
	same_mode = ((header->link_mode == SIFT_DERIVED_GRANULE_LINKS) == (previous.header.link_mode == SIFT_DERIVED_GRANULE_LINKS));
	sift_uncommitted_guard_init(&build->guard, index);
	PG_TRY();
	{
		if (base->rel == NULL)
			header->derived_state = SIFT_DERIVED_DETACHED;
		else if (populate && !current && previous.n == 0 && header->link_mode == SIFT_DERIVED_GRANULE_LINKS &&
				 (info != NULL || previous.header.derived_state == SIFT_DERIVED_BUILDING) &&
				 sift_derived_schedule(heap, index, base, info, build))
		{
			if (step != NULL)
				*step = header->derived_state == SIFT_DERIVED_BUILDING ? SIFT_MSTEP_MORE : SIFT_MSTEP_DONE;
		}
		else if (scope_snapshot)
		{
			MemoryContext old;
			SiftScopeInput *input;

			build->mem = palloc0_object(SiftMemTracker);
			sift_mem_init(build->mem, "scope_manifest", CurrentMemoryContext, true, SIFT_BUDGET_MAINT_MEM, 1, 1);
			lineage_consumer = sift_f2s_lineage_consumer_begin(base->rel, RelationGetRelid(index));
			old = MemoryContextSwitchTo(build->mem->root_cx);
			input = sift_f2s_snapshot(base->rel, &header->synced_base_manifest_version);
			sift_f2s_lineage_consumer_set_version(lineage_consumer, header->synced_base_manifest_version);
			build->am_state = input;
			(void) sift_mem_used(build->mem);
			MemoryContextSwitchTo(old);
			if (info != NULL && input->rows > 0)
				sift_f2_progress_parts(index, input->rows, 0);
			header->derived_state = SIFT_DERIVED_READY;
		}
		else if (populate)
		{
			if (!plan)
				plan = sift_plan_cache_get(base->rel, CurrentMemoryContext);
#ifdef SIFT_TESTING
			plan_hydrations += plan->tails == NULL;
#endif
			sift_plan_ensure_hydrated(base->rel, &plan, CurrentMemoryContext);
			if (!ops->build && !current && !build->ledger.epochs)
				capture_epochs(base->rel, plan, &build->ledger);
			if (!ops->build && !current && same && same_mode)
				build->unchanged = unchanged_sources(index, ops, plan, &previous, &build->ledger);
			if (info != NULL && ops->build != NULL && plan->total_rows > 0)
				sift_f2_progress_parts(index, plan->total_rows, 0);
			header->synced_base_manifest_version = plan->manifest_version;
			header->derived_state = SIFT_DERIVED_READY;
		}
		else
			header->derived_state = SIFT_DERIVED_BUILDING;
		if (plan != NULL && same && same_mode && populate && previous.header.derived_state == SIFT_DERIVED_READY && ops->build == NULL &&
			(current || (sift_derived_epochs_sufficient(index, ops, &meta, &previous) && l1_parts_current(heap, index, base, ops, &previous, plan, true, build->unchanged))))
		{
			if (info == NULL)
			{
				sift_progress_build_phase("scan", 0);
				sift_derived_report_telemetry(NULL, NULL, 0);
			}
			if (!current && (!previous.v3 || previous.resume.src_gen != 0 ||
				!previous.header.synced_base_manifest_version ||
				previous.validated.count != build->ledger.validated.count ||
				(previous.validated.count &&
				 memcmp(previous.epochs, build->ledger.epochs, previous.validated.count * sizeof(*previous.epochs)))))
			{
				SiftDerivedLedger validated = previous;
				SiftDerivedOutput output = {.records = previous.input,
					.lookup_refs = (meta.common.compat_flags & SIFT_F21_LOOKUP_REFS) != 0,
					.has_slices = (meta.common.compat_flags & SIFT_F24_DERIVED_PAYLOAD_SLICES) != 0,
					.has_contrib_nodes = (meta.common.compat_flags & SIFT_F24_CONTRIB_TREE) != 0};

				validated.header.synced_base_manifest_version = header->synced_base_manifest_version;
				if (build->ledger.epochs != NULL)
				{
					validated.validated = build->ledger.validated;
					validated.epochs = build->ledger.epochs;
					validated.has_dv = build->ledger.has_dv;
				}
				validated.resume = (SiftDerivedResumeCursor) {0};
				validated.diag_flags &= (uint16) ~SIFT_DERIVED_DIAG_HAS_DIRTY; validated.diag_dirty_granules = 0;
				validated.output = &output;
				sift_derived_ledger_write(index, &validated, &previous, &build->guard);
				changed = true;
			}
			else
				sift_uncommitted_guard_disarm(&build->guard);
		}
		else if (build->ledger.output != NULL || scope_snapshot || !same || !same_mode || (plan != NULL && ops->build == NULL) ||
			header->derived_state != previous.header.derived_state ||
			(header->synced_base_manifest_version != previous.header.synced_base_manifest_version &&
			 (plan == NULL || !sift_scope_am_delta_only(base->rel, index, &previous, plan))) ||
			(plan != NULL && ops->refresh_needed != NULL && ops->refresh_needed(base->rel, index, &previous, true)))
		{
			const SiftDerivedLedger *old = same ? &previous : NULL;
			if (old != NULL) { build->ledger.corr_ack_seq = old->corr_ack_seq; build->ledger.next_slice_id = old->next_slice_id; }
			const bool building = !same || previous.header.derived_state == SIFT_DERIVED_BUILDING;
			const bool is_global = ops->kind == SIFT_AM_PREAGG &&
				sift_preagg_index_granularity(index) == SIFT_PREAGG_GLOBAL;
			const uint64 cap = sift_derived_step_cap(build->budget, building, ops->build != NULL, step != NULL, is_global);

			if (ops->kind == SIFT_AM_SCOPE && sift_maint_step_active())
				build->publication_cost = sift_derived_ledger_write_cost(index, &previous);
			SiftMaintStep parts = SIFT_MSTEP_DONE;
			SiftMaintStep scope = SIFT_MSTEP_DONE;

			if (step != NULL && !building && base->rel != NULL &&
				previous.header.derived_state == SIFT_DERIVED_READY && previous.n > 0 &&
				previous.resume.src_gen == 0 && previous.header.synced_base_manifest_version != 0 &&
				sift_fsm_quarantine_backpressure_min(index, 1))
			{
				sift_maint_skip(SIFT_SKIP_STORAGE_BACKPRESSURE);
				parts = SIFT_MSTEP_DEFERRED;
			}
			else
			{
				if (previous.n > 0 && (plan == NULL || ops->build != NULL)) sift_fsm_reclaim_maintenance(index);
				if (plan != NULL && ops->build == NULL) parts = build_parts(heap, index, base, old, plan, build, info, cap, building);
			}

			if (parts == SIFT_MSTEP_DONE && (plan != NULL || scope_snapshot) && ops->build != NULL)
			{
				if (info == NULL)
					sift_maint_stage(SIFT_PHASE_SCOPE_REFRESH, 0, 1);
				scope = ops->build(heap, index, base, old, plan, build, info, cap);
				if (scope == SIFT_MSTEP_DONE || (scope == SIFT_MSTEP_MORE && build->ledger.n > 0))
				{
					build->rebuilt_batches++;
					build->written_bytes += build->ledger.header.total_derived_bytes;
					if (build->trigger == SIFT_DTRIG_NONE)
						build->trigger = SIFT_DTRIG_BASE_L0;
					if (info == NULL && scope == SIFT_MSTEP_DONE)
						sift_maint_stage(SIFT_PHASE_SCOPE_REFRESH, 1, 1);
				}
			}
			const bool	scope_more = scope == SIFT_MSTEP_MORE && build->ledger.n > 0;
			if (parts == SIFT_MSTEP_BUSY || parts == SIFT_MSTEP_DEFERRED || (scope != SIFT_MSTEP_DONE && !scope_more))
			{
				Assert(step != NULL);
				*step = (parts == SIFT_MSTEP_BUSY || parts == SIFT_MSTEP_DEFERRED) ? parts : scope;
				sift_uncommitted_guard_abort_quiet(&build->guard);
			}
			else
			{
				bool		records_same;
				if (parts == SIFT_MSTEP_MORE || scope_more)
				{
					*step = SIFT_MSTEP_MORE;
					header->synced_base_manifest_version = 0;
					if (!same || previous.header.derived_state == SIFT_DERIVED_BUILDING)
					{ header->derived_state = SIFT_DERIVED_BUILDING; sift_maint_note_derived_building(sift_maint_table(), MyDatabaseId, RelationGetRelid(index), ops->kind == SIFT_AM_SCOPE); }
				}
				if (ops->kind == SIFT_AM_PREAGG && parts == SIFT_MSTEP_DONE &&
					header->derived_state == SIFT_DERIVED_READY && header->synced_base_manifest_version > 0)
					build->ledger.corr_ack_seq = Max(build->ledger.corr_ack_seq,
													 sift_transform_max_seq_at_version(base->rel, header->synced_base_manifest_version));
				bool		cert_changed = sift_derived_cert_changed(&build->ledger, &previous);
				records_same = same && header->derived_state == previous.header.derived_state &&
					header->link_mode == previous.header.link_mode && sift_derived_same_records(&build->ledger, &previous);
				changed = !records_same || cert_changed || build->ledger.links_base_rows != previous.links_base_rows ||
					build->ledger.scope_absorbed != previous.scope_absorbed ||
					header->total_linked_rows != previous.header.total_linked_rows ||
					build->ledger.corr_ack_seq != previous.corr_ack_seq ||
					memcmp(&build->ledger.resume, &previous.resume, sizeof(previous.resume)) != 0 ||
					(header->synced_base_manifest_version != previous.header.synced_base_manifest_version &&
					 (ops->build != NULL || !populate || previous.header.derived_state != SIFT_DERIVED_READY ||
					  !previous.header.synced_base_manifest_version));
				sift_derived_preserve_validated(&build->ledger, &previous, same, build->settled, build->nsettled);
				if (changed && build->publication_cost > 0 && !build->publication_admitted &&
					!sift_maint_step_can_write_est(sift_f2_step_budget(), build->publication_cost, true))
				{
					*step = SIFT_MSTEP_MORE;
					changed = false;
				}
				if (changed)
				{
					if (info != NULL) { sift_f2_progress_phase(SIFT_F2_PHASE_WRITE); SIFT_TEST_GATE(sift_test_build_gate, 8); }
					if (scope_snapshot && !scope_more) has_superseded = sift_scope_am_replay_lineage(heap, index, base, build, &superseded);
					SIFT_CRASH_POINT_IF(ops->kind == SIFT_AM_PROJ && (previous.n > 0 || previous.header.derived_state == SIFT_DERIVED_BUILDING), f2_proj_refresh_post_p1_pre_p2);
					if (info == NULL) sift_maint_set_phase(SIFT_PHASE_PUBLISH);
					sift_progress_build_phase("write", 1);
					if (records_same && previous.keyed && previous.input != NULL) build->ledger.input = previous.input;
					sift_derived_ledger_write(index, &build->ledger, &previous, &build->guard);
					if (has_superseded) sift_scope_am_release_superseded(index, &superseded, &build->ledger.records[0].part);
					sift_progress_build_count(1, 1);
					sift_progress_build_phase(step != NULL && *step == SIFT_MSTEP_MORE ? "checkpoint" : "publish", 0);
					if (step != NULL && *step == SIFT_MSTEP_DONE &&
						ops->kind == SIFT_AM_SCOPE && build->ledger.n > 0 && !build->cow_clean &&
						sift_scope_cow_needs_repack(index, &build->ledger.records[0].part))
						*step = SIFT_MSTEP_MORE;
				}
				else
					sift_uncommitted_guard_disarm(&build->guard);
				if (build->base_rows_rescanned > 0)
					sift_stat_add(SIFT_STAT_BASE_ROWS_RESCANNED, build->base_rows_rescanned);
			}
		}
		else
			sift_uncommitted_guard_disarm(&build->guard);
	}
	PG_CATCH();
	{
		ErrorData  *error;

		sift_derived_list_view_end(build->lookup_view);
		sift_f2s_bridge_build_end(bridge_pin, false);
		sift_f2s_lineage_consumer_end(lineage_consumer);
		lineage_consumer = -1;
		sift_horizon_read_unguard(base->rel, guarded);
		MemoryContextSwitchTo(build->guard.cx);
		error = CopyErrorData();
		FlushErrorState();
		if (scope_snapshot && build->mem != NULL) sift_mem_end(build->mem);
		if (build->ledger.output != NULL) sift_derived_output_end(build);
		if (previous.input != NULL) sift_spool_close(previous.input);
		sift_uncommitted_guard_finish(&build->guard, !build->guard.armed);
		sift_error_rethrow(error);
	}
	PG_END_TRY();
	if (build->ledger.output != NULL)
	{
		sift_derived_output_end(build);
#ifdef SIFT_TESTING
		elog(DEBUG1, "sift preagg io: hits=" INT64_FORMAT " reads=" INT64_FORMAT " dirty=" INT64_FORMAT " writes=" INT64_FORMAT
			 " wal=" UINT64_FORMAT " temp_in=" INT64_FORMAT " temp_out=" INT64_FORMAT,
			 pgBufferUsage.shared_blks_hit - io.shared_blks_hit, pgBufferUsage.shared_blks_read - io.shared_blks_read,
			 pgBufferUsage.shared_blks_dirtied - io.shared_blks_dirtied, pgBufferUsage.shared_blks_written - io.shared_blks_written,
			 pgWalUsage.wal_bytes - wal.wal_bytes, pgBufferUsage.temp_blks_read - io.temp_blks_read,
			 pgBufferUsage.temp_blks_written - io.temp_blks_written);
#endif
	}
	if (previous.input != NULL) sift_spool_close(previous.input);
	if (scope_snapshot) sift_mem_end(build->mem);
	sift_f2s_bridge_build_end(bridge_pin, changed && !sift_index_ready(index));
	sift_f2s_lineage_consumer_end(lineage_consumer);
	sift_horizon_read_unguard(base->rel, guarded);
	if (changed && base->rel != NULL && ops->kind == SIFT_AM_SCOPE) sift_f2s_bridge_prune_shm(base->rel);
	if (populate && base->rel != NULL && header->derived_state == SIFT_DERIVED_READY &&
		header->synced_base_manifest_version > 0 && (step == NULL || *step == SIFT_MSTEP_DONE))
		sift_maint_rel_obs_note_synced(MyDatabaseId, RelationGetRelid(index),
									   index->rd_locator.relNumber, base->rel->rd_locator.relNumber,
									   header->synced_base_manifest_version);
	if (info == NULL && step != NULL && *step != SIFT_MSTEP_BUSY && *step != SIFT_MSTEP_DEFERRED)
		sift_maint_rel_obs_note_run(MyDatabaseId, RelationGetRelid(index), build->written_bytes,
			(uint64) Max(0, (GetCurrentTimestamp() - refresh_start) / 1000), build->reused_batches, build->rebuilt_batches,
			!sift_maint_step_active() ? SIFT_DTRIG_MANUAL : build->trigger != SIFT_DTRIG_NONE ? build->trigger : SIFT_DTRIG_BASE_L0);
	last_refresh_payload_unchanged = changed && build->written_bytes == 0 && build->rebuilt_batches == 0 && previous.n > 0 && build->ledger.n == previous.n && build->ledger.header.total_derived_bytes == previous.header.total_derived_bytes;
	return changed;
}

static bool
derived_needs_refresh(Relation index, Relation heap, bool check_refresh_mode)
{
	bool        guarded;
	SiftColMetaPageData meta;
	SiftDerivedLedger ledger;
	const SiftDerivedOps *ops = sift_derived_ops(index);

	if (ops == NULL) return false;
	if (check_refresh_mode && !sift_derived_async_build(index) && sift_derived_refresh_mode(index) != SIFT_DERIVED_ASYNC) return false;
	guarded = sift_horizon_read_guard(index);
	meta = sift_col_meta_read(index);
	sift_derived_ledger_read(index, &meta, &ledger, true);
	sift_horizon_read_unguard(index, guarded);
	if (ledger.header.derived_state == 0 || ledger.header.derived_state == SIFT_DERIVED_BUILDING)
		return sift_derived_async_build(index) || sift_derived_refresh_mode(index) == SIFT_DERIVED_ASYNC;
	if (check_refresh_mode && sift_derived_refresh_mode(index) != SIFT_DERIVED_ASYNC) return false;
	if (ledger.header.derived_state != SIFT_DERIVED_READY && !check_refresh_mode) return true;
	if (ledger.header.derived_state == SIFT_DERIVED_DETACHED) return false;
	{
		SiftDerivedBase binding = sift_derived_bind(heap, index);
		const bool  bound = binding.rel != NULL;
		bool        same = false, identity_ok = false;

		if (bound)
		{
			SiftDerivedLinkHeader identity = sift_derived_identity(&binding, index);
			const SiftColMetaPageData bmeta = sift_col_meta_read(binding.rel);
			identity_ok = sift_derived_same_base(&ledger.header, &identity);
			same = identity_ok && ledger.header.synced_base_manifest_version == bmeta.manifest_version;
		}
		if (identity_ok && ops->build == NULL)
		{
			const bool base_guarded = sift_horizon_read_guard(binding.rel);
			const SiftPlanSnapshot *plan = sift_plan_cache_get(binding.rel, CurrentMemoryContext);
#ifdef SIFT_TESTING
			plan_hydrations += plan->tails == NULL;
#endif
			guarded = sift_horizon_read_guard(index);
			meta = sift_col_meta_read(index);
			sift_derived_ledger_read(index, &meta, &ledger, true);
			same = false;
			const bool	epochs_ok = sift_derived_epochs_sufficient(index, ops, &meta, &ledger);
			if (epochs_ok)
			{
				SiftDerivedLedger check = {0};
				if (sift_derived_track_col_delta(ops)) sift_plan_ensure_hydrated(binding.rel, &plan, CurrentMemoryContext);
				same = checked_epochs(index, binding.rel, ops, plan, &ledger, meta.nderived_links, &check);
				if (check.epochs) pfree(check.epochs);
			}
			if (!same && (epochs_ok || meta.nderived_links == 0))
			{
				sift_derived_previous(index, &meta, &ledger);
				same = l1_parts_current(heap, index, &binding, ops, &ledger, plan, false, NULL);
			}
			if (ledger.input != NULL) sift_spool_close(ledger.input);
			sift_horizon_read_unguard(index, guarded);
			sift_horizon_read_unguard(binding.rel, base_guarded);
			sift_derived_base_close(&binding, heap);
			if (binding.leaf != NULL) pfree(binding.leaf);
			bms_free(binding.required);
			return !same;
		}
		if (identity_ok && ops->kind == SIFT_AM_SCOPE && ledger.header.derived_state == SIFT_DERIVED_READY)
		{
			const bool base_guarded = sift_horizon_read_guard(binding.rel);

			guarded = sift_horizon_read_guard(index);
			meta = sift_col_meta_read(index);
			sift_derived_ledger_read(index, &meta, &ledger, false);
			same = (same || sift_scope_am_delta_only(binding.rel, index, &ledger, sift_plan_cache_get(binding.rel, CurrentMemoryContext))) &&
				!ops->refresh_needed(binding.rel, index, &ledger, false);
			sift_horizon_read_unguard(index, guarded);
			sift_horizon_read_unguard(binding.rel, base_guarded);
		}
		sift_derived_base_close(&binding, heap);
		if (binding.leaf != NULL) pfree(binding.leaf);
		bms_free(binding.required);
		return !same && (bound || ledger.header.derived_state == SIFT_DERIVED_READY);
	}
}

bool
sift_derived_wants_restart(Relation index)
{
	Oid heapoid = index->rd_index->indrelid;
	Relation heap;
	bool needed = false;
	if (!ConditionalLockRelationOid(heapoid, AccessShareLock)) return false;
	heap = try_relation_open(heapoid, NoLock);
	if (heap != NULL)
	{
		List *locks = NIL;
		needed = sift_derived_lock_inputs(heap, index, &locks) && derived_needs_refresh(index, heap, true);
		sift_f2s_scope_tables_unlock(locks);
		relation_close(heap, NoLock);
	}
	UnlockRelationOid(heapoid, AccessShareLock);
	return needed;
}

bool
sift_derived_needs_refresh(Relation heap, Relation index) { return derived_needs_refresh(index, heap, false); }

static SiftMaintStep
derived_step(Oid indexoid, MaintainResult *res)
{
	Oid         heapoid = IndexGetRelation(indexoid, true);
	Relation    heap, index;
	SiftDerivedBase base;
	TimestampTz start = GetCurrentTimestamp();
	uint64		wal_before = pgWalUsage.wal_bytes;
	BlockNumber blocks_before;
	bool        changed;
	List       *locks = NIL;
	SiftMaintStep step = SIFT_MSTEP_DONE;

	if (!OidIsValid(heapoid)) return SIFT_MSTEP_GONE;
	if (!ConditionalLockRelationOid(heapoid, AccessShareLock)) return SIFT_MSTEP_BUSY;
	heap = try_relation_open(heapoid, NoLock);
	if (heap == NULL) { UnlockRelationOid(heapoid, AccessShareLock); return SIFT_MSTEP_GONE; }
	if (!ConditionalLockRelationOid(indexoid, ShareUpdateExclusiveLock)) { table_close(heap, AccessShareLock); return SIFT_MSTEP_BUSY; }
	index = try_index_open(indexoid, NoLock);
	if (index == NULL || !sift_am_oid_is_derived(index->rd_rel->relam) || !index->rd_index->indisvalid ||
		(res == NULL && sift_worker_in_queue() &&
		 (!sift_maint_worker_options(index) || !sift_derived_allows_async_refresh(index))))
	{
		if (index != NULL) index_close(index, ShareUpdateExclusiveLock);
		else UnlockRelationOid(indexoid, ShareUpdateExclusiveLock);
		table_close(heap, AccessShareLock);
		return SIFT_MSTEP_GONE;
	}
	/* A post-commit wake can outrun AtEOXact_Inval for the heap's cached index list. */
	if (!list_member_oid(RelationGetIndexList(heap), indexoid))
	{
		CacheInvalidateRelcache(heap);
		AcceptInvalidationMessages();
		if (!list_member_oid(RelationGetIndexList(heap), indexoid)) { index_close(index, ShareUpdateExclusiveLock); table_close(heap, AccessShareLock); return SIFT_MSTEP_BUSY; }
	}
	if (!sift_derived_lock_inputs(heap, index, &locks))
	{
		sift_f2s_scope_tables_unlock(locks);
		index_close(index, ShareUpdateExclusiveLock);
		table_close(heap, AccessShareLock);
		return SIFT_MSTEP_BUSY;
	}
	blocks_before = RelationGetNumberOfBlocks(index);
	if (res != NULL)
		res->blocks_before = res->blocks_after = blocks_before;
	sift_maint_step_watch_rel(heapoid);
	sift_maint_step_watch_rel(indexoid);
	base = sift_derived_bind(heap, index);
	if (base.rel != NULL) sift_maint_step_watch_rel(RelationGetRelid(base.rel));
	bool		have_meta_after = false, fresh_tail = false;
	SiftColMetaPageData meta_after = {0};
	if (base.rel == NULL && sift_derived_base_quarantined(heap, index)) { sift_maint_skip(SIFT_SKIP_DEP_QUARANTINED); step = SIFT_MSTEP_DEFERRED; }
	else if (!sift_index_quarantined(index))
	{
		const bool began = sift_progress_begin(index, SIFT_JOB_ROLLUP);
		const bool is_preagg = sift_derived_ops(index)->kind == SIFT_AM_PREAGG;
		const SiftDerivedPreReclaim pre = res != NULL ? sift_derived_reclaim_pre(index, blocks_before, is_preagg) : (SiftDerivedPreReclaim) {0};
		const uint64 pass_gen_floor = (res != NULL && (pre.quarantined_bloat || !is_preagg)) ? sift_manifest_new_gen(index, 1) : 0;

		sift_progress_build_phase("prepare", 0);
		changed = sift_derived_refresh(heap, index, &base, true, NULL, &step);
		sift_progress_end_more(began, step == SIFT_MSTEP_MORE);
		const bool spent = sift_maint_step_spent(sift_f2_step_budget());
		const bool carry_tail = res != NULL && is_preagg && changed && last_refresh_payload_unchanged && step == SIFT_MSTEP_DONE && pre.clean && !pre.bloated && !pre.quarantined_bloat && RelationGetNumberOfBlocks(index) <= blocks_before;
		fresh_tail = carry_tail || (res != NULL && changed && step == SIFT_MSTEP_DONE && pre.clean && !pre.bloated && sift_derived_fresh_tail(index, blocks_before, &meta_after));

		have_meta_after = fresh_tail && !carry_tail;
		if (have_meta_after) sift_fsm_meta_pool_drain(index);
		if (changed && !spent && !fresh_tail && sift_fsm_tail_shrink(index, false).standby_skipped) sift_fsm_reclaim_maintenance(index);
		if (res == NULL && step == SIFT_MSTEP_DONE && sift_derived_reclaim_due(index))
			(void) sift_f2_maint_request(index, SIFT_MK_TAIL_SHRINK, 0, NULL);
		if (res != NULL && step == SIFT_MSTEP_DONE && !spent && !fresh_tail &&
			(!changed || pre.bloated || pre.quarantined_bloat || !is_preagg))
		{
			uint64 skip = (changed && !pre.bloated) ? pass_gen_floor : 0;
			for (bool more = true; more;)
			{
				step = sift_derived_reclaim_after(index, NULL, skip);
				if (step == SIFT_MSTEP_MORE && !sift_maint_step_active()) CHECK_FOR_INTERRUPTS();
				else if (step == SIFT_MSTEP_DONE && skip != 0 && pre.quarantined_bloat &&
						 !sift_maint_step_spent(sift_f2_step_budget()) &&
						 RelationGetNumberOfBlocks(index) >= blocks_before && sift_derived_reclaim_due(index))
					skip = 0;
				else more = false;
			}
		}
		if (changed || (step != SIFT_MSTEP_BUSY && step != SIFT_MSTEP_DEFERRED && !(step == SIFT_MSTEP_MORE && spent) && sift_col_meta_read(index).failures_consec > 0))
			sift_col_meta_note_ok(index, SIFT_JOB_ROLLUP, start, false);
	}
	{
		BlockNumber blocks_after = RelationGetNumberOfBlocks(index);
		const SiftColMetaPageData m_after = have_meta_after ? meta_after : sift_col_meta_read(index);
		uint16		shrink_blocked = fresh_tail && m_after.shrink_blocked == 0 ? 0 : (uint16) sift_fsm_shrink_block(index, m_after.shrink_blocked);
		if (res != NULL) res->blocks_after = blocks_after;
		sift_maint_history_note_step(MyDatabaseId, indexoid, SIFT_MK_DERIVED_REFRESH, SIFT_TIER_P2, step,
									 !sift_maint_step_active() ? SIFT_DTRIG_MANUAL : SIFT_DTRIG_NONE, SIFT_MHIST_HAS_BLOCKS,
									 start, 0, (int64) (pgWalUsage.wal_bytes >= wal_before ? pgWalUsage.wal_bytes - wal_before : 0),
									 (int64) blocks_before, (int64) blocks_after, shrink_blocked, 0);
	}
	index_close(index, ShareUpdateExclusiveLock);
	sift_derived_base_close(&base, heap);
	sift_f2s_scope_tables_unlock(locks);
	table_close(heap, AccessShareLock);
	return step;
}

SiftMaintStep
sift_derived_step(Oid indexoid) { return derived_step(indexoid, NULL); }

void
sift_derived_maintain(Oid indexoid, MaintainResult *res)
{
	Relation    heap = table_open(IndexGetRelation(indexoid, false), AccessShareLock);
	BlockNumber blocks_before = InvalidBlockNumber;

	sift_inspect_maintain_table_acl(heap);
	sift_refuse_partitioned_index(get_rel_relkind(indexoid) == RELKIND_PARTITIONED_INDEX, get_rel_name(indexoid));
	for (;;)
	{
		CHECK_FOR_INTERRUPTS();
		res->step = derived_step(indexoid, res);
		if (blocks_before == InvalidBlockNumber)
			blocks_before = res->blocks_before;
		if (res->step != SIFT_MSTEP_MORE || sift_maint_step_active())
			break;
	}
	res->blocks_before = blocks_before;
	res->busy = res->step == SIFT_MSTEP_BUSY;
	table_close(heap, AccessShareLock);
}

void
sift_derived_note_prev_tail(const SiftDerivedLedger *previous, int pos, uint64 last_prev_gen, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, derived_note_prev_tail_visits, count));
	if (previous == NULL || build->has_missing_prev)
		return;
	while (pos < previous->n)
	{
		SiftDerivedRecord tail;
		sift_derived_get(previous, pos++, &tail);
		if (sift_derived_is_synthetic_gen(tail.link.src_gen))
			break;
		if (tail.link.src_gen != last_prev_gen)
		{
			build->has_missing_prev = true;
			break;
		}
	}
}
