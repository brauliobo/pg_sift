#include "postgres.h"
#include "core/bounds.h"

#include "agg/stats.h"
#include "col/f2/lookup/route.h"
#include "col/f2/part/granule_state.h"
#include "col/f2/preagg/am.h"
#include "col/f2/preagg/delta.h"
#include "col/f2/preagg/merge_index_internal.h"
#include "col/f2/preagg/merge_runs.h"
#include "col/f2/preagg/stats_test.h"
#include "core/spool.h"

void
sift_preagg_index_finish(Relation index, const void *opaque, const SiftDerivedLedger *previous, SiftDerivedBuild *build)
{
	sift_phase_visit(sift_resource_id(col_derived_stream, preagg_index_finish_visits, count));
	const SiftPreaggIndexSpec *spec = opaque;
	SiftDerivedLedger *current = &build->ledger;
	SiftDerivedRecord record = {.link = {.src_gen = SIFT_DERIVED_GLOBAL_GEN}}, item;
	const SiftDerivedRecord *prior;
	SiftPreaggDvState *st = build->am_state;
	int         n = 0, old_members = 0, retained = 0, added = 0;
	uint64		total_nrows = 0, largest = 0;
	bool        incremental;

	if (spec->lookup.decl != NULL) { sift_lookup_route_finish(index, spec, previous, build); return; }
	if (spec->granularity != SIFT_PREAGG_GLOBAL || current->n == 0) return;
	if (build->partial_step)
	{
		const bool	keep_root = !build->has_missing_prev && !build->global_member_invalidated &&
			build->repacked_global_delta == 0 && (st == NULL || st->ndeltas == 0);
		SiftSpool  *sp = current->output != NULL ? current->output->records : NULL;
		bool		appended = false;

		if (previous == NULL || previous->n == 0)
			return;
		for (int i = sift_derived_lower(previous, SIFT_DERIVED_CONTRIB_GEN_BASE); i < previous->n; i++)
		{
			const SiftDerivedRecord *r = sift_derived_get(previous, i, &item);
			const bool	is_root = r->link.src_gen == SIFT_DERIVED_GLOBAL_GEN;

			if ((is_root && !keep_root) || (!is_root && !sift_derived_is_contrib_node(r)))
				continue;
			if (!appended && sp != NULL && sift_spool_spilled(sp))
				sift_spool_seek(sp, sift_spool_len(sp));
			sift_derived_append_carried(build, r);
			appended = true;
		}
		if (appended && sp != NULL)
			sift_spool_rewind(sp);
		return;
	}
	if (sift_meta_resolve_minor(index) >= SIFT_F2_FMT_2_4 &&
		sift_preagg_contrib_tree_finish(index, spec, previous, build))
		return;
	prior = previous != NULL ? sift_derived_record(previous, SIFT_DERIVED_GLOBAL_GEN) : NULL;
	for (int i = 0; previous != NULL && i < previous->n; i++)
		old_members += (sift_derived_get(previous, i, &item)->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
	for (int i = 0; i < current->n; i++)
	{
		const SiftDerivedRecord *r = sift_derived_get(current, i, &item);
		if (!sift_preagg_record_mergeable(r)) continue;
		total_nrows += r->part.nrows;
		largest = Max(largest, r->part.nbytes);
		retained += (r->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) != 0;
		added += (r->link.flags & SIFT_DERIVED_GLOBAL_MEMBER) == 0;
	}
	incremental = prior != NULL && retained + build->repacked_global_delta == old_members;
	if (incremental && added == 0 && (st == NULL || st->ndeltas == 0)) record = *prior;
	else if (retained + added > 0)
	{
		const SiftPart *adjusted = NULL;
		SiftPartDesc desc = {0};

		if (!incremental && prior != NULL && previous != NULL && retained > old_members - retained &&
			(spec->stream_caps.summary_flags & SIFT_PSTREAM_MERGE_ONLY) == 0 &&
			(st == NULL || st->ndeltas == 0) &&
			(adjusted = sift_preagg_global_subtract_ledger(index, previous, current, prior, old_members - retained,
														   spec->plan.ncols, total_nrows, added == 0, &record, &desc)) != NULL)
		{
			incremental = true;
			if (added == 0)
			{
				SIFT_PREAGG_STAT_ADD(payload_bytes_written, record.part.nbytes);
				sift_uncommitted_guard_track_part(&build->guard, &record.part, SIFT_DERIVED_PART_ID);
			}
			else largest = Max(largest, desc.nbytes);
		}
		else if (incremental && st != NULL && st->ndeltas > 0)
		{
			SiftSecInput sec[2];
			int nsections = 0;
			if ((incremental = sift_preagg_dv_subtract_section(index, st->base_rel, spec, prior,
															   st->deltas, st->ndeltas, sec, &nsections)))
			{
				SiftPartIn in = {.part_id = SIFT_DERIVED_PART_ID,.level = 1,.ncols = spec->plan.ncols,
					.nrows = added == 0 ? total_nrows : prior->part.nrows,.ngranules = 1,
					.sections = sec,.nsections = nsections,.inline_extent_cap = -1};
				if (added == 0)
				{
					in.part_gen = record.link.derived_gen = sift_manifest_new_gen(index, 1);
					in.compress_sections = true;
					record.part = sift_part_write(index, &in);
					SIFT_PREAGG_STAT_ADD(payload_bytes_written, record.part.nbytes);
					sift_uncommitted_guard_track_part(&build->guard, &record.part, SIFT_DERIVED_PART_ID);
				}
				else largest = Max(largest, (adjusted = sift_part_in_memory(index, &in, &desc), desc.nbytes));
			}
		}
		n = added + (incremental ? 1 : retained);
		if (incremental) largest = Max(largest, prior->part.nbytes);
		if (!record.link.derived_gen &&
			sift_preagg_global_merge(index, spec, build, incremental ? prior : NULL, adjusted, n, largest, &record))
			{ sift_stat_add(SIFT_STAT_GLOBAL_ROLLUP_INPUTS, n); SIFT_PREAGG_STAT_ADD(contrib_children_merged, n); }
	}
	sift_preagg_mark_global_members(build, record.link.derived_gen != 0, false);
	if (record.link.derived_gen != 0)
		sift_derived_append(build, &record);
	if (current->output != NULL)
		sift_spool_rewind(current->output->records);
}
