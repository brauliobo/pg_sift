/*
 * col/f2/scope/refresh_diff.c - the parts added, kept, retired and bridged since a scope summary was written, and the refresh tier they call for.
 */
#include "postgres.h"

#include "utils/rel.h"

#include "col/f2/cube/absorbed.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/scope/scope.h"
#include "core/bounds.h"
#include "core/cmp.h"
#include "core/horizon.h"
#include "core/memtrack.h"

#include "col/f2/scope/bridge.h"
#include "col/f2/scope/build_int.h"

SiftScopeDue
sift_f2s_due(const SiftF2PartDiff *d, uint32 changed_pairs)
{
	uint64		covered = d->kept_rows + d->bridged_rows;
	uint64		added = d->added_rows - d->bridged_rows + (d->nretired > 0 ? d->unmerged_rows : 0);
	uint32		edits = (uint32) Min((uint64) changed_pairs + d->absorbable_rows, UINT32_MAX);

	return sift_scope_refresh_tier(d->nretired, d->nbridged, edits, added, covered, sift_f2s_overlay_rows(covered));
}

bool
sift_f2s_diff_unchanged(const SiftF2PartDiff *d, uint32 changed_pairs)
{
	return d->nretired == 0 && d->nadded == 0 && changed_pairs == 0 &&
		d->absorbable_rows == 0 && d->delta_partitions == 0;
}

void
sift_f2s_part_shape(Relation rel, const SiftPartDesc *d, uint32 part_id, uint32 *ngranules, uint64 *nrows)
{
	*ngranules = d->ngranules;
	*nrows = d->nrows;
	if (*ngranules != 0 || *nrows == 0)
		return;
	MemoryContext scratch = sift_mem_allocset_create(CurrentMemoryContext, "sift scope part shape");
	MemoryContext old = MemoryContextSwitchTo(scratch);
	const SiftPart *part = sift_part_open_desc(rel, d, part_id);
	*ngranules = part->hdr.ngranules;
	*nrows = part->hdr.nrows;
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
}

typedef struct AbsorbView
{
	bool		on;
	SiftScopeAbsorbed rows;
	FullTransactionId horizon;
} AbsorbView;

static void
diff_partition_parts(Relation rel, const SiftScopeMeta *old, uint64 part_id, const SiftPartDesc *parts, int np,
					 SiftGenMap *live, const SiftGenMap *named, bool *seen, uint64 *added_rows, const AbsorbView *av, SiftF2PartDiff *d)
{
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, diff_partition_parts_visits, count));
	for (int j = 0; j < np; j++)
	{
		uint32		ngranules, at;
		uint64		nrows;

		sift_f2s_gen_map_put(live, parts[j].part_gen, 0);
		if (!sift_f2s_part_at_watermark(&parts[j], old->hdr.flags))
		{
			d->unmerged_rows += parts[j].nrows - parts[j].ndead;
			continue;
		}
		sift_f2s_part_shape(rel, &parts[j], (uint32) part_id, &ngranules, &nrows);
		if (ngranules == 0)
			continue;
		if (!sift_f2s_gen_map_find(named, parts[j].part_gen, &at))
		{
			added_rows[d->nadded] = nrows;
			d->added_bytes[d->nadded] = parts[j].nbytes;
			d->added[d->nadded++] = (SiftScopeNewPart) {parts[j].part_gen, ngranules, part_id};
			d->added_rows += nrows;
		}
		else
		{
			seen[at] = true;
			d->kept_rows += nrows;
			d->nkept++;
			nrows = av->on ? sift_f2s_absorbable_rows(&parts[j], &av->rows, av->horizon) : 0;
			d->absorbable_rows += nrows;
			if (nrows > 0 && (d->nabsorbing == 0 || d->absorbing[d->nabsorbing - 1] != part_id))
				d->absorbing[d->nabsorbing++] = part_id;
		}
	}
}

void
sift_f2s_diff_parts_with_mode(Relation rel, const SiftScopeMeta *old, const SiftManifestRead *mr, bool allow_v3_skip, SiftF2PartDiff *d)
{
	SiftV3DiffPlan v3p;
	const bool	v3_fast = sift_f2s_v3_plan_diff(old, mr, allow_v3_skip, &v3p, d);
	const uint32 nman = v3_fast ? v3p.dirty_nman : (uint32) sift_f2s_parts_in_manifest(mr);
	const uint32 nold = v3_fast ? v3p.nruns : old->hdr.nparts;
	bool	   *seen = palloc0(Max(nold, 1U));
	SiftGenMap	named = {0}, live, covered;
	const SiftGenMap *named_ptr = v3_fast ? &v3p.named : &named;
	uint64	   *added_rows = palloc(Max(nman, 1U) * sizeof(uint64));
	uint64		bridged_unnamed_rows = 0;
	uint32		desc_visits = 0;
	AbsorbView	av = {.on = sift_f2s_absorbs(old->hdr.flags)};

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, f2s_diff_parts_with_mode_visits, count));
	if (av.on)
	{
		sift_scope_absorbed_read(&old->absorbed, &av.rows);
		av.horizon = sift_horizon(rel);
	}
	if (!v3_fast)
		sift_f2s_meta_map(old, &named);
	sift_f2s_gen_map_init(&live, Max(nman, 1U));
	sift_f2s_gen_map_init(&covered, Max(nman, 1U));
	d->retired = palloc(Max(nold, 1U) * sizeof(uint64));
	d->added = palloc(Max(nman, 1U) * sizeof(SiftScopeNewPart));
	d->added_bytes = palloc(Max(nman, 1U) * sizeof(uint64));
	d->absorbing = palloc(Max(nman, 1U) * sizeof(uint64));
	for (int k = 0; k < mr->n; k++)
	{
		int			np;
		SiftPartDesc *parts;

		if (v3_fast && !v3p.mr_dirty[k])
			continue;
		parts = sift_manifest_read_parts(rel, &mr->entries[k], &np);
		desc_visits += (uint32) np;
		diff_partition_parts(rel, old, mr->entries[k].part_id, parts, np, &live, named_ptr, seen, added_rows, &av, d);
		pfree(parts);
	}
	for (uint32 e = 0; e < nold; e++)
	{
		uint64		gen = v3_fast ? v3p.runs[e].part_gen : sift_scope_part_at(old, e, &(SiftScopePartMapEntry) {0})->part_gen;
		uint32		at;

		if (gen != 0 && !seen[e] && !sift_f2s_gen_map_find(&live, gen, &at))
			d->retired[d->nretired++] = gen;
	}
	d->nretired = sift_u64_sort_dedup(d->retired, d->nretired);
	d->nabsorbing = sift_u64_sort_dedup(d->absorbing, d->nabsorbing);
	if (d->nretired > 0 && sift_f2s_bridge_coverage(rel, d->retired, d->nretired, &live, named_ptr, &covered, &bridged_unnamed_rows))
	{
		d->nbridged = d->nretired;
		for (uint32 i = 0, at; i < d->nadded; i++)
			if (sift_f2s_gen_map_find(&covered, d->added[i].part_gen, &at))
				d->bridged_rows += added_rows[i];
		d->bridged_rows -= Min(d->bridged_rows, bridged_unnamed_rows);
	}
#ifdef SIFT_TESTING
	elog(DEBUG1, "scope diff parts: partitions=%d dirty=%u skipped=%u descriptors=%u runs=%u",
		 mr->n, v3_fast ? v3p.dirty_parts : (uint32) mr->n, v3_fast ? v3p.skipped_parts : 0U, desc_visits, nold);
#else
	(void) desc_visits;
#endif
	if (v3_fast) sift_f2s_v3_plan_diff_free(&v3p);
	pfree(added_rows);
	pfree(seen);
}

void
sift_f2s_diff_parts(Relation rel, const SiftScopeMeta *old, const SiftManifestRead *mr, SiftF2PartDiff *d)
{
	*d = (SiftF2PartDiff) {0};
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, f2s_diff_parts_visits, count));
	sift_f2s_diff_parts_with_mode(rel, old, mr, true, d);
}
