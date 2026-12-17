/*
 * col/f2/scope/refresh.c - the refresh of the summaries of a scope (f2_scope.h): the parts and the pairs that changed since a summary was written, when that is worth a rewrite (the reads
 * overlay what was added up to a point), and the one pass that rebuilds only the nodes they touch.
 */
#include "postgres.h"

#include "core/worker.h"

#include "postmaster/autovacuum.h"

#include "access/parallel.h"
#include "access/table.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "commands/vacuum.h"
#include "miscadmin.h"
#include "postmaster/bgworker.h"
#include "storage/lmgr.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/scope/scope.h"
#include "col/f2/derived/derived.h"
#include "col/f2/vacuum/run.h"
#include "col/scope/scope.h"
#include "core/bounds.h"
#include "core/errctx.h"
#include "core/cmp.h"
#include "core/dispatch.h"
#include "core/f2/fsm/fsm.h"
#include "core/horizon.h"
#include "core/limits.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/progress.h"

#include "col/f2/scope/bridge.h"
#include "col/f2/scope/budget.h"
#include "col/f2/scope/impact.h"
#include "col/f2/scope/lineage.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_meas.h"

SiftF2ScopeRefreshes sift_f2_scope_refreshes;

#ifdef SIFT_TESTING
int sift_test_f2_scope_cas_misses;
#endif

SiftScopeDue
sift_f2s_due(const SiftF2PartDiff *d, uint32 changed_pairs)
{
	uint64		covered = d->kept_rows + d->bridged_rows;
	uint64		added = d->added_rows - d->bridged_rows + (d->nretired > 0 ? d->unmerged_rows : 0);

	return sift_scope_refresh_tier(d->nretired, d->nbridged, changed_pairs, added, covered, sift_f2s_overlay_rows(covered));
}

static void
part_shape(Relation rel, const SiftPartDesc *d, uint32 part_id, uint32 *ngranules, uint64 *nrows)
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

static void
diff_partition_parts(Relation rel, const SiftScopeMeta *old, uint64 part_id, const SiftPartDesc *parts, int np,
					 SiftGenMap *live, const SiftGenMap *named, bool *seen, uint64 *added_rows, SiftF2PartDiff *d)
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
		part_shape(rel, &parts[j], (uint32) part_id, &ngranules, &nrows);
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
		}
	}
}

static void
diff_parts_with_mode(Relation rel, const SiftScopeMeta *old, const SiftManifestRead *mr, bool allow_v3_skip, SiftF2PartDiff *d)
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

	if (!v3_fast)
		sift_f2s_meta_map(old, &named);
	sift_f2s_gen_map_init(&live, Max(nman, 1U));
	sift_f2s_gen_map_init(&covered, Max(nman, 1U));
	d->retired = palloc(Max(nold, 1U) * sizeof(uint64));
	d->added = palloc(Max(nman, 1U) * sizeof(SiftScopeNewPart));
	d->added_bytes = palloc(Max(nman, 1U) * sizeof(uint64));
	for (int k = 0; k < mr->n; k++)
	{
		int			np;
		SiftPartDesc *parts;

		if (v3_fast && !v3p.mr_dirty[k])
			continue;
		parts = sift_manifest_read_parts(rel, &mr->entries[k], &np);
		desc_visits += (uint32) np;
		diff_partition_parts(rel, old, mr->entries[k].part_id, parts, np, &live, named_ptr, seen, added_rows, d);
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
	diff_parts_with_mode(rel, old, mr, true, d);
}

static int
slot_by_base(const void *a, const void *b)
{
	const SiftF2ScopeSlot *x = a,
			   *y = b;

	return x->base < y->base ? -1 : x->base > y->base;
}

static uint32
add_v3_existing_slots(SiftF2ScopeParts *p, const SiftV3RunIndex *v3_idx, const SiftPartDesc *pd, uint64 part_id, uint32 first_at)
{
	uint32		visits = 0;

	sift_phase_visit(sift_resource_id(scope_native_v3, add_v3_slots_visits, count));
	for (uint32 r = first_at; r != UINT32_MAX; r = v3_idx->next[r])
	{
		const ScopeGenerationRunV3 *run = &v3_idx->runs[r];
		SiftF2ScopeSlot *sl = sift_f2s_parts_add(p, pd, part_id, (uint32) run->local_base, run->granule_count);

		sl->phys_first = run->physical_first;
		visits++;
	}
	return visits;
}

typedef struct AddedSpanIndex
{
	const SiftScopeNewPart *added;
	uint64	   *base;
	uint32	   *next;
	SiftGenMap	head;
} AddedSpanIndex;

static void
refresh_manifest_partition(Relation rel, SiftF2ScopeParts *p, const SiftScopeMeta *old,
						   const SiftManifestRead *mr, int k, const SiftGenMap *named,
						   const SiftV3RunIndex *v3_idx, const AddedSpanIndex *added_idx,
						   uint32 *desc_visits, uint32 *run_visits)
{
	int			np;
	SiftPartDesc *parts = sift_manifest_read_parts(rel, &mr->entries[k], &np);

	sift_phase_visit(sift_resource_id(scope_native_v3, refresh_manifest_part_visits, count));
	*desc_visits += (uint32) np;
	for (int j = 0; j < np; j++)
	{
		uint32		ngranules,
					at;
		uint64		nrows;

		if (!sift_f2s_part_at_watermark(&parts[j], old->hdr.flags))
			continue;
		part_shape(rel, &parts[j], (uint32) mr->entries[k].part_id, &ngranules, &nrows);
		if (ngranules == 0)
			continue;
		if (sift_f2s_gen_map_find(named, parts[j].part_gen, &at))
		{
			if (v3_idx != NULL)
				*run_visits += add_v3_existing_slots(p, v3_idx, &parts[j], mr->entries[k].part_id, at);
			else
			{
				const uint64 base = sift_scope_part_at(old, at, &(SiftScopePartMapEntry) {0})->base_granule_idx;

				(void) sift_f2s_parts_add(p, &parts[j], mr->entries[k].part_id, (uint32) base, ngranules);
			}
		}
		if (added_idx != NULL && sift_f2s_gen_map_find(&added_idx->head, parts[j].part_gen, &at))
		{
			for (uint32 i = at; i != UINT32_MAX; i = added_idx->next[i])
			{
				SiftF2ScopeSlot *sl = sift_f2s_parts_add(p, &parts[j], mr->entries[k].part_id,
														 (uint32) added_idx->base[i], added_idx->added[i].ngranules);

				sl->phys_first = added_idx->added[i].phys_first;
			}
		}
	}
	pfree(parts);
}

/* The parts of the manifest where the summary numbers their granules: the ones it names at their bases, the new ones after its last */
static SiftF2ScopeParts *
refresh_parts(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, Snapshot snap,
			  SiftScopePairMap *pm, const SiftManifestRead *mr, const SiftScopeMeta *old, const SiftF2PartDiff *diff)
{
	const int	slot_cap = sift_f2s_parts_in_manifest(mr) + (int) old->hdr.nparts + (diff != NULL ? (int) diff->nadded : 0);
	SiftF2ScopeParts *p = sift_f2s_parts_new(rel, store, heap, cfg, snap, pm, slot_cap);
	uint64		next = old->hdr.total_granules;
	SiftGenMap	named = {0};
	AddedSpanIndex added_idx = {0};
	const AddedSpanIndex *added_ptr = NULL;
	const bool	is_v3 = sift_scope_is_native_v3(old);
	SiftV3RunIndex v3_idx = {0};
	bool	   *mr_dirty = NULL;
	uint64		lazy_rows = 0;
	uint32		loaded_parts = (uint32) mr->n, lazy_parts = 0, desc_visits = 0, run_visits = 0;

	if (is_v3)
	{
		uint64	   *force_pids = NULL;
		uint32		nforce_pids = 0;

		if (diff != NULL && diff->nadded > 0)
		{
			force_pids = palloc(sizeof(uint64) * diff->nadded);
			for (uint32 i = 0; i < diff->nadded; i++)
				force_pids[nforce_pids++] = diff->added[i].part_id;
			nforce_pids = sift_u64_sort_dedup(force_pids, nforce_pids);
		}
		sift_f2s_v3_runs_build(old, mr, force_pids, nforce_pids, diff == NULL || (!diff->partial && !diff->no_v3_skip),
							   &v3_idx, &mr_dirty, &lazy_rows, &loaded_parts, &lazy_parts);
		if (force_pids != NULL)
			pfree(force_pids);
	}
	else
		sift_f2s_meta_map(old, &named);
	if (diff != NULL && diff->nadded > 0)
	{
		added_idx.added = diff->added;
		added_idx.base = palloc_array(uint64, diff->nadded);
		added_idx.next = palloc_array(uint32, diff->nadded);
		sift_f2s_gen_map_init(&added_idx.head, Max(diff->nadded, 1U));
		for (uint32 i = 0; i < diff->nadded; i++)
		{
			if (next > (uint64) UINT32_MAX - diff->added[i].ngranules)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
								errmsg("scope summary granule index exceeds %u limit", UINT32_MAX),
								errhint("Rebuild the scope summary to compact granule indices.")));
			added_idx.base[i] = next;
			next += diff->added[i].ngranules;
		}
		for (uint32 i = diff->nadded; i-- > 0;)
		{
			uint32		prev;

			added_idx.next[i] = sift_f2s_gen_map_find(&added_idx.head, diff->added[i].part_gen, &prev) ? prev : UINT32_MAX;
			sift_f2s_gen_map_put(&added_idx.head, diff->added[i].part_gen, i);
		}
		added_ptr = &added_idx;
	}
	sift_phase_visit(sift_resource_id(scope_native_v3, refresh_parts_visits, count));
	for (int k = 0; k < mr->n; k++)
	{
		if (mr_dirty != NULL && !mr_dirty[k])
			continue;
		refresh_manifest_partition(rel, p, old, mr, k, is_v3 ? &v3_idx.head : &named,
								   is_v3 ? &v3_idx : NULL, added_ptr, &desc_visits, &run_visits);
	}
	qsort(p->s, p->n, sizeof(SiftF2ScopeSlot), slot_by_base);
	if (lazy_parts > 0)
	{
		sift_f2s_v3_attach_lazy(p, old, mr, mr_dirty, lazy_rows, slot_cap);
		mr_dirty = NULL;
	}
#ifdef SIFT_TESTING
	elog(DEBUG1, "scope refresh parts: partitions=%d loaded=%u lazy=%u descriptors=%u v3_run_visits=%u",
		 mr->n, loaded_parts, lazy_parts, desc_visits, run_visits);
#else
	(void) loaded_parts; (void) desc_visits; (void) run_visits;
#endif
	if (added_ptr != NULL)
	{
		pfree(added_idx.base);
		pfree(added_idx.next);
		pfree(added_idx.head.gen);
		pfree(added_idx.head.val);
	}
	if (mr_dirty != NULL) pfree(mr_dirty);
	if (is_v3) sift_f2s_v3_runs_free(&v3_idx);
	return p;
}

static bool
rebuild_smaller(void *arg, const int64 *keys, uint32 nkeys, uint64 reread, uint64 live)
{
	const ScopeChunkReader *r = arg;
	uint32		dirty;

	if (4 * reread <= 3 * live)
		return false;
	dirty = sift_f2s_mark_dirty_chunks(r, keys, NULL, nkeys, NULL, NULL);
	return sift_scope_rebuild_cost(reread, live, dirty, r->hdr.nchunks);
}


static bool *
refresh_object(const SiftScopeMeta *old, SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftF2PartDiff *diff, const SiftConnKeys *changed, const SiftScopeGranSource *src, StringInfo out)
{
	SiftScopePartSwap swap = {.old_gens = diff->retired,.nold = diff->nretired,.added = diff->added,.nadded = diff->nadded};
	SiftScopeDirty *dirty = NULL;
	const bool	parts = diff->nretired > 0 || diff->nadded > 0;
	uint32		nd = 0;
	uint32		nd_members = 0;
	int64	   *part_keys = NULL;
	uint32		npart_keys = 0;
	bool	   *chunk_dirty = NULL;

	if (changed->n > 0)
	{
		int64	   *members = memcpy(palloc(changed->n * sizeof(int64)), changed->keys, changed->n * sizeof(int64));

		nd_members = sift_f2s_sorted_members(members, changed->n);
		nd = sift_scope_dirty_fast(old, pm, members, nd_members, &dirty);
		pfree(members);
	}
	spec->dirty_keys_out = parts ? &part_keys : NULL;
	spec->ndirty_keys_out = parts ? &npart_keys : NULL;
	if (parts && !diff->partial && old->chunk_reader != NULL)
	{
		spec->rebuild_cost = rebuild_smaller;
		spec->rebuild_arg = old->chunk_reader;
	}
	if (parts && nd > 0)
	{
		sift_scope_refresh_combined(old, spec, pm, &swap, dirty, nd, src, out, SIFT_SCOPE_BUILD_STATS);
		if (spec->defer_rebuild == NULL || !*spec->defer_rebuild)
		{
			sift_f2_scope_refreshes.combined++;
			SIFT_SCOPE_NOTE("combined", true);
		}
	}
	else if (parts)
	{
		sift_scope_refresh_parts(old, spec, pm, &swap, src, out, SIFT_SCOPE_BUILD_STATS);
		if (spec->defer_rebuild == NULL || !*spec->defer_rebuild)
		{
			sift_f2_scope_refreshes.parts++;
			SIFT_SCOPE_NOTE("parts", true);
		}
	}
	else
	{
		sift_scope_refresh_dirty(old, spec, pm, dirty, nd, src, out, SIFT_SCOPE_BUILD_STATS);
		sift_f2_scope_refreshes.dirty++;
		SIFT_SCOPE_NOTE("dirty", true);
	}
	if (parts)
		SIFT_SCOPE_NOTE_REBUILT_PARTITIONS(sift_f2_scope_decoded_partition_count());
	SIFT_SCOPE_NOTE_DIRTY((parts && part_keys != NULL) ? npart_keys : nd, nd_members);
	if (old->chunk_reader != NULL && (!parts || part_keys != NULL))
	{
		const ScopeChunkReader *ocr = (const ScopeChunkReader *) old->chunk_reader;
		const uint32 nkeys = parts ? npart_keys : nd;

		chunk_dirty = palloc0(sizeof(bool) * Max(ocr->hdr.nchunks, 1));
		(void) sift_f2s_mark_dirty_chunks(ocr, part_keys, dirty, nkeys, chunk_dirty, NULL);
	}
	if (part_keys != NULL)
		pfree(part_keys);
	return chunk_dirty;
}

static void
note_fallback_reason(const char **out, const char *reason)
{
	if (reason == NULL)
		return;
	SIFT_SCOPE_NOTE_FALLBACK_REASON(reason);
	if (out != NULL && (*out == NULL || strcmp(reason, "write_fallback") != 0))
		*out = reason;
}

static bool
refresh_write_budgeted(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, const SiftF2ScopeCfg *of_old, const SiftManifestRead *mr, Snapshot snap,
					   SiftScopeMeta *old, const SiftF2PartDiff *diff, SiftConnKeys *changed, SiftScopePairMap *pairs, SiftManifestScopeRef *ref, SiftPartDesc *summary,
					   SiftScopeRefreshBudget *rb_in, bool remapped_compaction, const char **fallback_reason_out)
{
	Relation	rel = storage->base;
	Relation	owner = sift_scope_am_owner(storage);
	SiftF2ScopeCfg cfg = *of_old;
	SiftScopeBuildSpec spec;
	SiftScopeDimPlan dim_plan = {0};
	SiftScopePairMap *pm = pairs;
	SiftF2ScopeParts *p;
	SiftScopeGranSource src;
	ScopeObjectOutput out;
	SiftScopeWrite output = {.append = sift_scpool_write_cb,.arg = &out.pool,.borrow = sift_scpool_borrow,.borrow_source = old->chunk_reader};
	ScopeObjectOutput rebuilt;
	SiftScopeWrite scratch = {.append = sift_f2s_obj_append, .arg = &rebuilt, .read = sift_f2s_obj_read};
	const uint64 gen = 0;
	uint32		member_cap = sift_f2s_refresh_member_cap(rb_in);

	const uint64 started = sift_maint_step_bytes();

	if (!sift_f2s_reserve_publication(storage, started))
	{
		if (pm != NULL)
			sift_spm_free(pm);
		*ref = (SiftManifestScopeRef) {0};
		return true;
	}

	sift_f2s_cfg_rings_of(&cfg, store, old);
	sift_f2s_dims_of(&cfg, store, old);
	sift_f2s_spec_init(owner, store, &cfg, snap, gen, &spec);
	if (summary != NULL && changed->n == 0)
		spec.meta_epoch = old->hdr.meta_epoch != 0 ? old->hdr.meta_epoch : summary->part_gen;
	spec.flags |= old->hdr.flags & (SIFT_SMETA_CLUSTERED | SIFT_SMETA_CODED_MEM |
									SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL |
									SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_L1_MEAS_ONLY |
									SIFT_SMETA_L2_ONLY | SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3);
	if (spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL))
		spec.null_filter_leaf = sift_scope_null_filter_leaf(old);
	if (old->ndims_meta > 0)
		memcpy(spec.dim_desc, old->dim_desc, (Size) Min(old->ndims_meta, SIFT_SCOPE_DIMS_CAP) * sizeof(SiftScopeDimDesc));
	if (pm == NULL && changed->n == 0 && sift_scope_member_keys_exact(old))
		pm = (old->pair_ckpt_v2.len > 0 && sift_pck2_exact(&old->pair_ckpt_v2)) ?
			sift_pck2_overlay_pairmap(&old->pair_ckpt_v2, NULL, NULL, 0, old->hdr.nkeys) :
			sift_scope_member_pairmap(old);
	if (pm == NULL)
	{
#ifdef SIFT_TESTING
		elog(DEBUG1, "scope pair full rebuild: changed=%u exact=%d", changed->n, (int) sift_scope_member_keys_exact(old));
#endif
		cfg.mem = sift_f2s_mem_open(heap, owner, store, &cfg, true);
		pm = sift_f2s_build_pairs(heap, owner, &cfg, snap, sift_f2s_key_map(heap, owner, cfg.spec, true));
	}
	pm->from_btree &= summary == NULL;
	cfg.mem = sift_f2s_mem_open(heap, owner, store, &cfg, false);
	if (pairs == NULL && cfg.mem != NULL && changed->n > 0)
	{
		changed->n = sift_f2s_sorted_members(changed->keys, changed->n);
		if (!sift_f2s_mem_translate(&cfg, &changed->keys, &changed->n, member_cap))
		{
			note_fallback_reason(fallback_reason_out, "member_translate");
			sift_spm_free(pm);
			return false;
		}
	}
	p = refresh_parts(heap, rel, store, &cfg, snap, pm, mr, old, diff);
	p->meta = old;
	spec.nrows = sift_f2s_parts_rows(p);
	if (diff->nadded > 0)
	{
		if (!sift_f2s_maps_append(p, &old->map_meas))
		{
			note_fallback_reason(fallback_reason_out, "maps_append");
			sift_spm_free(pm);
			if (p->gcx != NULL) MemoryContextDelete(p->gcx);
			return false;
		}
		if (!sift_f2s_dims_append(p, &spec, &dim_plan))
		{
			note_fallback_reason(fallback_reason_out, "dims_append");
			sift_spm_free(pm);
			if (p->gcx != NULL) MemoryContextDelete(p->gcx);
			return false;
		}
	}
	if (spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL))
		p->excl_leaf = spec.null_filter_leaf;
	src = sift_f2s_source(p);
	{
		SiftScopeRefreshBudget local_rb;
		SiftScopeRefreshBudget *rbudget = rb_in != NULL ? rb_in : &local_rb;
		bool		defer_rebuild = false;
		const char *defer_reason = NULL;
		bool	   *chunk_dirty;
		const uint32 nkeys = pm->nkeys;

		if (rb_in != NULL) sift_f2s_refresh_budget_bind(rbudget, &spec);
		else sift_f2s_refresh_budget_init(rbudget, CurrentMemoryContext, spec.mem_budget, &spec);
		sift_f2s_refresh_budget_attach(rbudget, &out);
		out.pool.borrow_source = output.borrow_source;
		sift_f2s_refresh_budget_attach(rbudget, &rebuilt);
		spec.output = &output;
		spec.scratch = &scratch;
		spec.remapped_compaction = remapped_compaction;
		if (!diff->partial && (storage->base != storage->summaries || sift_f2s_par_defer_ok(storage, heap, old->map_meas.n)))
		{
			spec.defer_rebuild = &defer_rebuild;
			spec.defer_rebuild_reason = &defer_reason;
		}
		chunk_dirty = refresh_object(old, &spec, pm, diff, changed, &src, NULL);
		sift_f2s_obj_close(&rebuilt);
		sift_spm_free(pm);
		if (p->gcx != NULL) MemoryContextDelete(p->gcx);
		if (defer_rebuild)
		{
			const char *dreason = defer_reason != NULL ? defer_reason : "defer_rebuild";
#ifdef SIFT_TESTING
			sift_f2_scope_last_build.internal_rebuild_reason = NULL;
#endif
			note_fallback_reason(fallback_reason_out, dreason);
			sift_f2s_obj_close(&out);
			if (chunk_dirty != NULL) pfree(chunk_dirty);
			return false;
		}
		if (sift_maint_step_lock_waiter())
		{
			sift_f2s_obj_close(&out);
			*ref = (SiftManifestScopeRef) {0};
		}
		else
			*ref = sift_f2s_write_object(storage, cfg.ord, &out, gen, nkeys, spec.flags,
										 (ScopeChunkReader *) old->chunk_reader, chunk_dirty, false, summary, started);
		if (chunk_dirty != NULL) pfree(chunk_dirty);
	}
	return true;
}

bool
sift_f2s_refresh_write(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, const SiftF2ScopeCfg *of_old, const SiftManifestRead *mr, Snapshot snap,
					   SiftScopeMeta *old, const SiftF2PartDiff *diff, SiftConnKeys *changed, SiftScopePairMap *pairs, SiftManifestScopeRef *ref, SiftPartDesc *summary)
{
	return refresh_write_budgeted(storage, heap, store, of_old, mr, snap, old, diff, changed, pairs, ref, summary, NULL, false, NULL);
}

bool
sift_f2s_par_maint_ok(const SiftScopeStorage *storage, Relation heap)
{
	return sift_f2s_par_bg_workers(storage, heap) > 0;
}

/* The summary of a scope built again from every part */
static SiftManifestScopeRef
rebuild_full(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap)
{
	const SiftScopeStorage storage = {rel, rel};
	const SiftF2ScopeRun par_run = {.workers = max_parallel_maintenance_workers,.concurrent = true,.maintenance = true};
	SiftF2ScopeCfg cfg = *base;
	SiftManifestScopeRef ref;

	if (cfg.run == NULL && sift_f2s_par_maint_ok(&storage, heap))
		cfg.run = &par_run;
	ref = sift_f2s_build_one(heap, rel, store, &cfg, mr, snap);
	sift_f2_scope_refreshes.full++;
	SIFT_SCOPE_NOTE("full", false);
	SIFT_SCOPE_NOTE_FULL_BUILD("full");
	SIFT_SCOPE_NOTE_REBUILT_PARTITIONS((uint64) mr->n);
#ifdef SIFT_TESTING
	if (ref.flags & SIFT_SCOPEREF_ACTIVE)
		elog(DEBUG1, "sift test: rebuilt scope %d in index \"%s\"", base->ord, RelationGetRelationName(rel));
#endif
	return ref;
}

static void free_pair_maps(SiftScopePairMap *pairs, SiftScopePairMap *edits)
{
	if (pairs != NULL) sift_spm_free(pairs);
	if (edits != NULL) sift_spm_free(edits);
}

static void handoff_cleanup(bool composed, SiftScopeHandoffPlan *hplan, SiftScopeMeta *handed_off)
{
	if (!composed) return;
	if (hplan->has_remapped_meta) sift_scope_meta_close(handed_off);
	sift_f2s_lineage_plan_free(hplan);
}

typedef enum ScopeRefreshMode { SCOPE_REFRESH_DUE, SCOPE_REFRESH_FORCED, SCOPE_REFRESH_MERGED } ScopeRefreshMode;

static bool
refresh_incremental(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, const SiftF2ScopeCfg *base,
					const SiftManifestRead *mr, Snapshot snap, SiftScopeMeta *old, ScopeRefreshMode mode,
					uint64 cap, bool allow_v3_skip, bool *partial_out, SiftManifestScopeRef *ref, SiftPartDesc *summary,
					const char **fallback_reason_out)
{
	Relation	rel = storage->base;
	Relation	owner = sift_scope_am_owner(storage);
	SiftScopePairMap *edits = NULL, *pairs = NULL;
	SiftConnKeys changed = {0};
	SiftF2PartDiff diff;
	SiftF2ScopeCfg cfg = *base;
	SiftScopeRefreshBudget rbudget;
	uint32		member_cap;
	SiftConnStamp fresh_stamps[SIFT_SCOPE_JOURNALS] = {0};
	bool		can_restamp = false, composed = false;
	SiftScopeHandoffPlan hplan = {0};
	SiftScopeMeta handed_off;
	const char *pair_fallback = NULL;

	sift_f2s_refresh_budget_prepare(&rbudget, CurrentMemoryContext, sift_f2s_build_mem(&cfg));
	member_cap = sift_f2s_refresh_member_cap(&rbudget);
	if (old->hdr.schema_hash != store->schema->hash || !sift_f2s_base_bins_match(base, old) ||
		!sift_f2s_maps_of(&cfg, store, old) ||
		!sift_f2s_lists_of(&cfg, store, old) ||
		sift_f2s_stored_measures(&cfg, old) != cfg.shape.nmeas ||
		!sift_f2s_map_cuts_match(base, &old->map_meas) || !sift_f2s_lists_buckets_match(store, base, old) ||
		((old->hdr.flags & SIFT_SMETA_DSETS) != 0) != (cfg.shape.ndsets > 0) ||
		sift_scope_dset_filter_meas(old) != (cfg.shape.ndsets >= 2 ? cfg.dset_filter_meas : -1))
	{
		note_fallback_reason(fallback_reason_out, "schema_mismatch");
		return false;
	}
	if (allow_v3_skip)
		sift_f2s_diff_parts(rel, old, mr, &diff);
	else
	{
		diff = (SiftF2PartDiff) {.no_v3_skip = true};
		diff_parts_with_mode(rel, old, mr, false, &diff);
	}
	if (!sift_f2s_refresh_edits(owner, base->ord, old, snap, member_cap, &changed, &edits, true, &pair_fallback))
	{
		if (!sift_f2s_checkpoint_diff_pairs(storage, heap, store, &cfg, snap, old, &rbudget, &changed, &pairs))
		{
			note_fallback_reason(fallback_reason_out, "journal_unavailable");
			return false;
		}
		can_restamp = sift_scope_take(owner, base->ord, snap, fresh_stamps) == SIFT_CONN_OK;
	}
	else if (edits != NULL && edits->npairs > sift_f2s_refresh_pair_cap(&rbudget))
	{
		free_pair_maps(NULL, edits);
		sift_conn_keys_free(&changed);
		note_fallback_reason(fallback_reason_out, "journal_unavailable");
		return false;
	}
	if (summary != NULL && diff.nretired == 0 && diff.nadded == 0 && changed.n == 0 && !can_restamp)
		return (free_pair_maps(pairs, edits), true);
	if (diff.nretired > 0 && changed.n == 0)
	{
		SiftScopeMeta handoff_old = *old;

		if (can_restamp)
		{
			const int	nj = sift_scope_njournals(sift_scope_specs(owner)->s[base->ord]);

			StaticAssertStmt(SIFT_SCOPE_JOURNALS == 3, "unrolled journal stamp copy matches SIFT_SCOPE_JOURNALS");
			if (nj > 0) memcpy(&handoff_old.hdr.stamps[0], &fresh_stamps[0], sizeof(SiftConnStamp));
			if (nj > 1) memcpy(&handoff_old.hdr.stamps[1], &fresh_stamps[1], sizeof(SiftConnStamp));
			if (nj > 2) memcpy(&handoff_old.hdr.stamps[2], &fresh_stamps[2], sizeof(SiftConnStamp));
		}
		if (sift_f2s_lineage_try_handoff(storage, rel, &handoff_old, &diff, ref, summary))
		{
			if (ref->flags & SIFT_SCOPEREF_ACTIVE)
				sift_progress_build_inputs((uint64) diff.nkept + diff.nadded, 0);
			return (free_pair_maps(pairs, edits), true);
		}
	}
	hplan.pool_budget = &rbudget.pool_budget;
	if (diff.nretired > 0 && sift_f2s_lineage_compose_handoff(rel, old, &diff, &hplan, &handed_off))
	{
		old = &handed_off;
		composed = true;
	}
	if (!composed && !can_restamp && mode != SCOPE_REFRESH_FORCED && !(mode == SCOPE_REFRESH_MERGED && diff.nretired > 0) &&
		!sift_f2s_lineage_has_folded(rel, diff.retired, diff.nretired, false, NULL) &&
		sift_f2s_due(&diff, changed.n) == SIFT_SCOPE_FRESH)
	{
		free_pair_maps(pairs, edits);
		SIFT_SCOPE_NOTE("overlay_skipped", false);
		return true;
	}
	if (pairs == NULL && edits != NULL && changed.n > 0)
	{
		if (old->pair_ckpt_v2.len > 0 && sift_pck2_exact(&old->pair_ckpt_v2))
		{
			pairs = sift_pck2_overlay_pairmap(&old->pair_ckpt_v2, edits, changed.keys, changed.n, old->hdr.nkeys);
			edits = NULL;
		}
		else
			pairs = sift_f2s_merge_pairs(sift_scope_member_pairmap(old), edits, &changed,
										 (old->hdr.flags & SIFT_SMETA_MULTISET) != 0);
	}
	if (pairs == NULL && changed.n > 0 && pair_fallback != NULL)
	{
		note_fallback_reason(fallback_reason_out, pair_fallback);
#ifdef SIFT_TESTING
		elog(DEBUG1, "scope pair refresh fallback: reason=%s changed=%u", pair_fallback, changed.n);
#endif
	}
	if (!(summary != NULL || diff.kept_rows > 0 || diff.nadded == 0))
	{
		free_pair_maps(pairs, NULL);
		handoff_cleanup(composed, &hplan, &handed_off);
		note_fallback_reason(fallback_reason_out, "no_kept_rows");
		return false;
	}
	const uint32 total_added = diff.nadded;

	if (cap > 0 && sift_f2s_refresh_cap_diff(&diff, cap) && partial_out != NULL)
		*partial_out = true;
	if (!refresh_write_budgeted(storage, heap, store, &cfg, mr, snap, old, &diff, &changed, pairs, ref, summary, &rbudget, composed, fallback_reason_out))
	{
		handoff_cleanup(composed, &hplan, &handed_off);
		note_fallback_reason(fallback_reason_out, "write_fallback");
		return false;
	}
	if (ref->flags & SIFT_SCOPEREF_ACTIVE)
		sift_progress_build_inputs((uint64) diff.nkept + diff.nadded, (uint64) (total_added - diff.nadded));
#ifdef SIFT_TESTING
	{
		uint64		folded_rows = 0;

		if (sift_f2s_lineage_has_folded(rel, diff.retired, diff.nretired, false, &folded_rows))
			SIFT_SCOPE_NOTE_FOLDED_ROWS(folded_rows);
	}
#endif
	handoff_cleanup(composed, &hplan, &handed_off);
	return true;
}

SiftScopeRefreshResult
sift_scope_storage_refresh(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, const SiftF2ScopeCfg *cfg,
						   const SiftManifestRead *mr, Snapshot snap, SiftPartDesc *summary, uint64 cap, bool building)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope summary refresh");
	MemoryContext parent = MemoryContextSwitchTo(cx);
	SiftMemTracker mem;
	SiftManifestScopeRef ref = {.scope_ord = cfg->ord,.flags = SIFT_SCOPEREF_ACTIVE,
		.header_blk = summary->header_blk,.meta_gen = summary->part_gen};
	SiftScopeMeta old;
	bool		patched, partial = false;
	const char *fallback_reason = NULL;
	ScopeRefreshMode mode = !building && sift_maint_step_active() && sift_derived_refresh_mode(storage->summaries) == SIFT_DERIVED_ASYNC ?
		SCOPE_REFRESH_DUE : SCOPE_REFRESH_FORCED;

	sift_mem_init(&mem, "scope_refresh", cx, false, SIFT_BUDGET_MAINT_MEM, 1, 1);
	sift_f2_scope_open_ref(storage->summaries, &ref, &old, SIFT_SMETA_OPEN_NO_CACHE_PUT);
	patched = !sift_maint_step_lock_waiter() &&
		refresh_incremental(storage, heap, store, cfg, mr, snap, &old, mode,
							cap > storage->publication_cost ? cap - storage->publication_cost : (cap > 0 ? 1 : 0),
							!building, &partial, &ref, summary, &fallback_reason);
	sift_scope_meta_close(&old);
	(void) sift_mem_used(&mem);
	sift_mem_end(&mem);
	MemoryContextSwitchTo(parent);
	sift_mem_delete_release(cx);
	if (sift_maint_step_lock_waiter()) return SIFT_SCOPE_REFRESH_DEFERRED;
	if (!patched)
	{
		ereport(LOG, (errmsg("sift: %s: scope incremental refresh fallback rebuild (reason=%s)",
							 RelationGetRelationName(storage->summaries),
							 fallback_reason != NULL ? fallback_reason : "unknown")));
		return SIFT_SCOPE_REFRESH_REBUILD;
	}
	if (!(ref.flags & SIFT_SCOPEREF_ACTIVE)) return SIFT_SCOPE_REFRESH_DEFERRED;
	return partial ? SIFT_SCOPE_REFRESH_MORE : SIFT_SCOPE_REFRESH_READY;
}

/* The summary of a scope after what changed since it was written: none when the overlay of the reads still serves what was added, else patched in one pass, or built again */
static SiftManifestScopeRef
refresh_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap, ScopeRefreshMode mode)
{
	const SiftScopeStorage storage = {rel, rel};
	SiftScopeMeta old;
	SiftManifestScopeRef ref = {0};
	SiftF2ScopeCfg cfg = *base;
	bool		patched;

	if (!sift_f2s_buildable(heap, rel, store, base, mr, snap))
		return ref;
	if (!sift_f2s_object(rel, base->ord, &old, SIFT_SMETA_OPEN_NO_CACHE_PUT))
	{
		SIFT_SCOPE_NOTE_FALLBACK_REASON("no_previous");
		return rebuild_full(heap, rel, store, base, mr, snap);
	}
	patched = refresh_incremental(&storage, heap, store, base, mr, snap, &old, mode, 0, true, NULL, &ref, NULL, NULL);
	if (!patched && old.hdr.schema_hash == store->schema->hash && !cfg.explicit_rings)
	{
		sift_f2s_cfg_rings_of(&cfg, store, &old);
		cfg.topk = base->topk;
		cfg.explicit_rings = true;
	}
	sift_scope_meta_close(&old);
	return patched ? ref : rebuild_full(heap, rel, store, &cfg, mr, snap);
}

static void
refresh_read_end(Relation rel, Snapshot snap)
{
	if (snap != NULL)
		UnregisterSnapshot(snap);
	sift_horizon_vacuum_read_end(rel);
}

static SiftManifestScopeRef
refresh_due(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftManifestRead *mr, Snapshot snap)
{
	return refresh_one(heap, rel, store, cfg, mr, snap, SCOPE_REFRESH_DUE);
}

static SiftManifestScopeRef
refresh_merged(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftManifestRead *mr, Snapshot snap)
{
	return refresh_one(heap, rel, store, cfg, mr, snap, SCOPE_REFRESH_MERGED);
}

#ifdef SIFT_TESTING
static SiftManifestScopeRef
refresh_stale_for_test(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftManifestRead *mr, Snapshot snap)
{
	return refresh_one(heap, rel, store, cfg, mr, snap, SCOPE_REFRESH_FORCED);
}
#endif

static int
refresh_scopes(Relation rel, ScopeBuilder build)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	const int	nscope = sift_f2s_nscopes(store);
	Relation	heap;
	int			nnews = 0,
				attempt;
	SiftErrCtx	ctx;
	volatile bool keystores_ensured;

	if (nscope == 0)
		return 0;
	if (sift_f2s_is_table(store))
		heap = rel;
	else
	{
		Oid			heap_oid = sift_scope_fact_oid(rel);

		if (!CheckRelationOidLockedByMe(heap_oid, AccessShareLock, true) && !ConditionalLockRelationOid(heap_oid, AccessShareLock))
			return 0;
		heap = table_open(heap_oid, NoLock);
	}
	sift_errctx_push(&ctx, RelationGetRelid(rel));
	keystores_ensured = heap == rel;
	uint64 budget = sift_f2_step_budget();

	for (attempt = 0; attempt < 16; attempt++)
	{
		SiftManifestScopeRef *volatile expect_all = NULL;
		bool	   *needs_refresh = palloc(nscope * sizeof(bool));
		volatile int stale = 0;
		SiftManifestRead mr = {0};
		volatile Snapshot snap = NULL;
		SiftManifestScopeRef *volatile news = NULL;
		SiftManifestScopeRef *volatile expect = NULL;
		volatile int nbuilt = 0;
		volatile bool applied;
		volatile bool no_snap = false;
		MemoryContext old_cx = CurrentMemoryContext;
		int			bridge_pin;

		CHECK_FOR_INTERRUPTS();
		(void) sift_fsm_reclaim(rel);
		bridge_pin = sift_f2s_bridge_build_begin(rel);
		sift_horizon_vacuum_read_begin(rel);
		PG_TRY();
		{
			for (int s = 0; s < nscope; s++)
			{
				needs_refresh[s] = sift_f2s_ready(rel, store, s) && !sift_f2_scope_current(rel, s);
				stale += needs_refresh[s];
			}
			if (stale > 0 && sift_f2_try_settled_manifest(rel, &store->spec, budget, &mr))
			{
				snap = sift_f2s_fresh_snapshot();
				if (snap == NULL)
					no_snap = true;
				else
				{
					news = palloc(stale * sizeof(SiftManifestScopeRef));
					expect = palloc(stale * sizeof(SiftManifestScopeRef));
					expect_all = sift_f2s_expect_refs(rel, nscope);
					if (!keystores_ensured)
					{
						sift_scope_keystores(heap, rel);
						keystores_ensured = true;
					}
					for (int s = 0; s < nscope && !sift_maint_step_spent(budget); s++)
					{
						SiftF2ScopeCfg sc;
						SiftManifestScopeRef ref;

						if (!needs_refresh[s])
							continue;
						sift_maint_stage(SIFT_PHASE_SCOPE_REFRESH, s, nscope);
						sift_vacuum_delay_point();
						sift_f2s_cfg(rel, store, s, &sc);
						ref = sift_f2s_build_scratch(build, heap, rel, store, &sc, &mr, snap);
						sift_f2_pace_pay();
						if (ref.flags & SIFT_SCOPEREF_ACTIVE)
						{
							expect[nbuilt] = expect_all[s];
							news[nbuilt++] = ref;
						}
					}
				}
			}
		}
		PG_CATCH();
		{
			ErrorData  *edata;

			MemoryContextSwitchTo(old_cx);
			edata = CopyErrorData();
			FlushErrorState();
			HOLD_INTERRUPTS();
			sift_f2s_bridge_build_end(bridge_pin, false);
			refresh_read_end(rel, snap);
			sift_f2s_release_made_quiet(rel, news, nbuilt);
			RESUME_INTERRUPTS();
			sift_error_rethrow(edata);
		}
		PG_END_TRY();
		refresh_read_end(rel, snap);
		if (stale == 0)
		{
			sift_f2s_bridge_build_end(bridge_pin, false);
			pfree(needs_refresh);
			break;
		}
		if (no_snap)
		{
			sift_f2s_bridge_build_end(bridge_pin, false);
			if (mr.entries != NULL)
				pfree(mr.entries);
			pfree(needs_refresh);
			(void) sift_f2_maint_request(rel, SIFT_MK_SCOPE_REFRESH, 0, NULL);
			break;
		}
#ifdef SIFT_TESTING
		if (nbuilt > 0 && sift_test_f2_scope_cas_misses > 0)
		{
			expect[0].flags = SIFT_SCOPEREF_ACTIVE;
			expect[0].meta_gen = 0;
			sift_test_f2_scope_cas_misses--;
		}
#endif
		applied = nbuilt == 0 || sift_f2s_commit_scopes_cas(rel, news, expect, nbuilt);
		sift_f2s_bridge_build_end(bridge_pin, false);
		if (news != NULL)
		{
			pfree(news);
			pfree(expect);
			pfree(expect_all);
			pfree(mr.entries);
		}
		pfree(needs_refresh);
		if (applied)
		{
			nnews = nbuilt;
			break;
		}
	}
	if (attempt == 16 || (AmAutoVacuumWorkerProcess() && sift_maint_step_spent(budget)))
		(void) sift_f2_maint_request(rel, SIFT_MK_SCOPE_REFRESH, 0, NULL);
	sift_f2s_bridge_prune(rel);
	sift_errctx_pop(&ctx);
	if (heap != rel)
		table_close(heap, NoLock);
	return nnews;
}


int sift_f2_scope_refresh(Relation rel) { return refresh_scopes(rel, refresh_due); }
int sift_f2_scope_refresh_merged(Relation rel) { return refresh_scopes(rel, refresh_merged); }
#ifdef SIFT_TESTING
int sift_f2_scope_refresh_stale(Relation rel) { return refresh_scopes(rel, refresh_stale_for_test); }
#endif
