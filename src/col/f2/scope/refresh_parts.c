/*
 * col/f2/scope/refresh_parts.c - partition-scoped V3 diff planning, O(1) generation-to-run
 * indexing, and lazy on-demand slot loading for untouched V3 partitions during scope refresh.
 */
#include "postgres.h"

#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/cube/probe.h"
#include "col/f2/scope/budget.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/int.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/scope.h"
#include "col/f2/scope/storage.h"
#include "core/f2/manifest/manifest.h"
#include "core/phase.h"

static bool
v3_part_dir_find_in(const ScopePartitionV3 *pdirs, uint64 n, uint64 part_id, uint64 *idx_out)
{
	uint64		lo = 0,
				hi = n;

	while (lo < hi)
	{
		const uint64 mid = lo + (hi - lo) / 2;

		if (pdirs[mid].partition_id == part_id)
		{
			*idx_out = mid;
			return true;
		}
		if (pdirs[mid].partition_id < part_id)
			lo = mid + 1;
		else
			hi = mid;
	}
	return false;
}

static inline bool
v3_entry_all_at_watermark(const SiftPartitionEntry *e, uint32 flags)
{
	if ((flags & SIFT_SMETA_L2_ONLY) == 0)
		return true;
	return e->l0_count == 0 && sift_partentry_has_l1_count(e) && sift_partentry_l1_count(e) == 0;
}

static bool
v3_can_skip_partitions(const SiftScopeMeta *old, const SiftManifestRead *mr, bool allow_skip)
{
	ScopePartitionV3 p0;

	if (!allow_skip || !sift_scope_is_native_v3(old) ||
		old->hdr.max_part_gen == 0 || old->root_v3.npartitions == 0)
		return false;
	sift_scope_bytes_read(&old->part_dir, old->root_v3.directory_off, sizeof(p0), &p0);
	/* Fused builds store small parts from multiple base partitions under synthetic partition_id 0. */
	if (p0.partition_id == 0 && (mr->n > 1 || (mr->n == 1 && mr->entries[0].part_id != 0)))
		return false;
	return true;
}

typedef struct V3DirtyScan
{
	bool	   *mr_dirty;
	ScopeGenerationRunV3 *runs;
	uint32		nruns;
	uint32		dirty_parts;
	uint32		skipped_parts;
	uint32		dirty_nman;
	uint64		skipped_rows;
	uint64		skipped_nparts;
} V3DirtyScan;

static void
v3_collect_dirty_runs(const SiftScopeMeta *old, const SiftManifestRead *mr,
					  const uint64 *force_pids, uint32 nforce_pids, V3DirtyScan *out)
{
	const uint64 nparts_dir = old->root_v3.npartitions;
	ScopePartitionV3 *pdirs = palloc(sizeof(*pdirs) * nparts_dir);
	bool	   *old_seen = palloc0(nparts_dir);

	memset(out, 0, sizeof(*out));
	sift_scope_bytes_read(&old->part_dir, old->root_v3.directory_off, sizeof(*pdirs) * nparts_dir, pdirs);
	out->mr_dirty = palloc0(Max(mr->n, 1));
	for (int k = 0; k < mr->n; k++)
	{
		uint64		pidx;
		const bool	forced = nforce_pids > 0 &&
			sift_u64_in_sorted(force_pids, nforce_pids, mr->entries[k].part_id);

		if (v3_part_dir_find_in(pdirs, nparts_dir, mr->entries[k].part_id, &pidx))
		{
			old_seen[pidx] = true;
			if (!forced &&
				v3_entry_all_at_watermark(&mr->entries[k], old->hdr.flags) &&
				mr->entries[k].manifest_gen <= old->hdr.max_part_gen &&
				mr->entries[k].nparts <= pdirs[pidx].generation_runs_count &&
				(mr->entries[k].nparts == 0) == (pdirs[pidx].generation_runs_count == 0))
			{
				out->skipped_rows += mr->entries[k].total_rows;
				out->skipped_nparts += mr->entries[k].nparts;
				out->skipped_parts++;
				continue;
			}
			out->nruns += (uint32) pdirs[pidx].generation_runs_count;
		}
		out->mr_dirty[k] = true;
		out->dirty_parts++;
		out->dirty_nman += mr->entries[k].nparts;
	}
	/* Runs from partitions that merged/disappeared from mr may still belong to surviving part_gens. */
	for (uint64 p = 0; p < nparts_dir; p++)
		if (!old_seen[p])
			out->nruns += (uint32) pdirs[p].generation_runs_count;
	out->runs = out->nruns > 0 ? palloc(sizeof(*out->runs) * out->nruns) : NULL;
	if (out->nruns > 0)
	{
		uint32		off = 0;

		for (int k = 0; k < mr->n; k++)
		{
			uint64		pidx;

			if (!out->mr_dirty[k] || !v3_part_dir_find_in(pdirs, nparts_dir, mr->entries[k].part_id, &pidx))
				continue;
			if (pdirs[pidx].generation_runs_count > 0)
			{
				sift_scope_bytes_read(&old->part_dir, pdirs[pidx].generation_runs_off,
									  pdirs[pidx].generation_runs_count * sizeof(*out->runs), out->runs + off);
				off += (uint32) pdirs[pidx].generation_runs_count;
			}
		}
		for (uint64 p = 0; p < nparts_dir; p++)
		{
			if (old_seen[p] || pdirs[p].generation_runs_count == 0)
				continue;
			sift_scope_bytes_read(&old->part_dir, pdirs[p].generation_runs_off,
								  pdirs[p].generation_runs_count * sizeof(*out->runs), out->runs + off);
			off += (uint32) pdirs[p].generation_runs_count;
		}
	}
	pfree(old_seen);
	pfree(pdirs);
}

bool
sift_f2s_v3_plan_diff(const SiftScopeMeta *old, const SiftManifestRead *mr, bool allow_skip,
					  SiftV3DiffPlan *plan, SiftF2PartDiff *d)
{
	V3DirtyScan scan;

	memset(plan, 0, sizeof(*plan));
	if (!v3_can_skip_partitions(old, mr, allow_skip))
		return false;
	v3_collect_dirty_runs(old, mr, NULL, 0, &scan);
	d->kept_rows += scan.skipped_rows;
	d->nkept += scan.skipped_nparts;
	plan->mr_dirty = scan.mr_dirty;
	plan->runs = scan.runs;
	plan->nruns = scan.nruns;
	plan->dirty_parts = scan.dirty_parts;
	plan->skipped_parts = scan.skipped_parts;
	plan->dirty_nman = scan.dirty_nman;
	sift_f2s_gen_map_init(&plan->named, Max(scan.nruns, 1U));
	for (uint32 r = 0; r < scan.nruns; r++)
	{
		uint32		have;

		if (plan->runs[r].part_gen != 0 && !sift_f2s_gen_map_find(&plan->named, plan->runs[r].part_gen, &have))
			sift_f2s_gen_map_put(&plan->named, plan->runs[r].part_gen, r);
	}
	return true;
}

void
sift_f2s_v3_plan_diff_free(SiftV3DiffPlan *plan)
{
	if (plan->mr_dirty != NULL) pfree(plan->mr_dirty);
	if (plan->runs != NULL) pfree(plan->runs);
	if (plan->named.gen != NULL) pfree(plan->named.gen);
	if (plan->named.val != NULL) pfree(plan->named.val);
}

void
sift_f2s_v3_runs_build(const SiftScopeMeta *old, const SiftManifestRead *mr,
					   const uint64 *force_pids, uint32 nforce_pids, bool allow_lazy,
					   SiftV3RunIndex *idx, bool **mr_dirty_out, uint64 *lazy_rows_out,
					   uint32 *loaded_parts_out, uint32 *lazy_parts_out)
{
	const uint64 nparts_dir = old->root_v3.npartitions;
	const bool	can_lazy = v3_can_skip_partitions(old, mr, allow_lazy);
	bool	   *mr_dirty = NULL;
	uint32		nruns = 0,
				loaded = 0,
				lazy = 0;
	uint64		lazy_rows = 0;

	memset(idx, 0, sizeof(*idx));
	if (can_lazy)
	{
		V3DirtyScan scan;

		v3_collect_dirty_runs(old, mr, force_pids, nforce_pids, &scan);
		mr_dirty = scan.mr_dirty;
		idx->runs = scan.runs;
		idx->nruns = nruns = scan.nruns;
		loaded = scan.dirty_parts;
		lazy = scan.skipped_parts;
		lazy_rows = scan.skipped_rows;
	}
	else
	{
		const uint64 runs_off0 = old->root_v3.directory_off + nparts_dir * sizeof(ScopePartitionV3);

		nruns = old->hdr.nparts;
		idx->runs = nruns > 0 ? palloc(sizeof(*idx->runs) * nruns) : NULL;
		idx->nruns = nruns;
		if (nruns > 0)
			sift_scope_bytes_read(&old->part_dir, runs_off0, (uint64) nruns * sizeof(*idx->runs), idx->runs);
		loaded = (uint32) mr->n;
	}
	idx->next = nruns > 0 ? palloc_array(uint32, nruns) : NULL;
	sift_f2s_gen_map_init(&idx->head, Max(nruns, 1U));
	/* Walk backwards so the linked list for each part_gen preserves ascending run order. */
	for (uint32 r = nruns; r-- > 0;)
	{
		uint32		prev;

		if (idx->runs[r].part_gen == 0)
			continue;
		idx->next[r] = sift_f2s_gen_map_find(&idx->head, idx->runs[r].part_gen, &prev) ? prev : UINT32_MAX;
		sift_f2s_gen_map_put(&idx->head, idx->runs[r].part_gen, r);
	}
	if (mr_dirty_out != NULL) *mr_dirty_out = mr_dirty;
	else if (mr_dirty != NULL) pfree(mr_dirty);
	if (lazy_rows_out != NULL) *lazy_rows_out = lazy_rows;
	if (loaded_parts_out != NULL) *loaded_parts_out = loaded;
	if (lazy_parts_out != NULL) *lazy_parts_out = lazy;
}

void
sift_f2s_v3_runs_free(SiftV3RunIndex *idx)
{
	if (idx->runs != NULL) pfree(idx->runs);
	if (idx->next != NULL) pfree(idx->next);
	if (idx->head.gen != NULL) pfree(idx->head.gen);
	if (idx->head.val != NULL) pfree(idx->head.val);
}

static bool
v3_find_owner_for_gidx(const SiftScopeMeta *m, uint32 gidx, ScopePartitionV3 *sp_out)
{
	for (uint64 p = 0; p < m->root_v3.npartitions; p++)
	{
		ScopePartitionV3 sp;
		uint64		lo = 0,
					hi;

		sift_scope_bytes_read(&m->part_dir, m->root_v3.directory_off + p * sizeof(sp), sizeof(sp), &sp);
		hi = sp.generation_runs_count;
		while (lo < hi)
		{
			const uint64 mid = lo + (hi - lo) / 2;
			ScopeGenerationRunV3 run;

			sift_scope_bytes_read(&m->part_dir, sp.generation_runs_off + mid * sizeof(run), sizeof(run), &run);
			if (run.local_base + run.granule_count <= gidx)
				lo = mid + 1;
			else
				hi = mid;
		}
		if (lo < sp.generation_runs_count)
		{
			ScopeGenerationRunV3 run;

			sift_scope_bytes_read(&m->part_dir, sp.generation_runs_off + lo * sizeof(run), sizeof(run), &run);
			if (gidx >= run.local_base && gidx < run.local_base + run.granule_count)
			{
				*sp_out = sp;
				return true;
			}
		}
	}
	return false;
}

SiftF2ScopeSlot *
sift_f2s_lazy_slot_load(SiftF2ScopeParts *p, uint32 gidx, uint32 *g)
{
	ScopePartitionV3 sp;
	uint32		mr_idx;
	int			np;
	SiftPartDesc *parts;
	SiftGenMap	pd_map;
	ScopeGenerationRunV3 *runs;
	const uint32 rcnt = (uint32) (v3_find_owner_for_gidx(p->lazy_old, gidx, &sp) ? sp.generation_runs_count : 0);

	SIFT_INVARIANT(rcnt > 0 && sift_f2s_gen_map_find(&p->part_id_map, sp.partition_id + 1, &mr_idx),
				   "lazy v3 scope slot partition missing");
	SIFT_INVARIANT(!p->lazy_loaded[mr_idx], "lazy v3 scope partition already loaded");
	p->lazy_loaded[mr_idx] = true;

	parts = sift_manifest_read_parts(p->rel, &p->mr.entries[mr_idx], &np);
	sift_f2s_gen_map_init(&pd_map, Max(np, 1));
	for (int j = 0; j < np; j++)
		if (parts[j].part_gen != 0)
			sift_f2s_gen_map_put(&pd_map, parts[j].part_gen, (uint32) j);

	runs = palloc(sizeof(*runs) * rcnt);
	sift_scope_bytes_read(&p->lazy_old->part_dir, sp.generation_runs_off, (uint64) rcnt * sizeof(*runs), runs);
	for (uint32 r = 0; r < rcnt; r++)
	{
		uint32		pj;

		if (runs[r].part_gen == 0 || !sift_f2s_gen_map_find(&pd_map, runs[r].part_gen, &pj))
			continue;
		{
			const int	idx = p->n;
			SiftF2ScopeSlot *sl = sift_f2s_parts_add(p, &parts[pj], sp.partition_id,
													 (uint32) runs[r].local_base, runs[r].granule_count);
			int			pos = idx;

			sl->phys_first = runs[r].physical_first;
			while (pos > 0 && p->s[p->slot_order[pos - 1]].base > sl->base)
			{
				p->slot_order[pos] = p->slot_order[pos - 1];
				pos--;
			}
			p->slot_order[pos] = idx;
		}
	}
	pfree(runs);
	pfree(pd_map.gen);
	pfree(pd_map.val);
	pfree(parts);
	return sift_f2s_slot_of(p, gidx, g);
}

void
sift_f2s_v3_attach_lazy(SiftF2ScopeParts *p, const SiftScopeMeta *old, const SiftManifestRead *mr,
						bool *mr_dirty, uint64 lazy_rows, int slot_cap)
{
	p->lazy_v3 = true;
	p->lazy_old = old;
	p->lazy_extra_rows = lazy_rows;
	p->mr = *mr;
	p->lazy_loaded = mr_dirty;
	p->slot_order = palloc_array(int, Max(slot_cap, 1));
	for (int i = 0; i < p->n; i++)
		p->slot_order[i] = i;
	sift_f2s_gen_map_init(&p->part_id_map, Max((uint32) mr->n, 1U));
	for (int k = 0; k < mr->n; k++)
		sift_f2s_gen_map_put(&p->part_id_map, mr->entries[k].part_id + 1, (uint32) k);
}

static void
ckpt_diff_cb(void *arg, int64 member, int64 key, uint64 old_mult, uint64 new_mult)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, ckpt_diff_cb_visits, count));
	SiftF2sCkptDiff *d = arg;

	(void) key; (void) old_mult; (void) new_mult;
	if (d->have_last_diff && d->last_diff_member == member)
		return;
	d->have_last_diff = true;
	d->last_diff_member = member;
	d->total_changed_members++;
	if (d->more)
		return;
	if (d->n == d->limit)
	{
		d->more = true;
		return;
	}
	if (d->n == d->cap)
	{
		const uint32 cap = Min(d->cap > 0 ? d->cap * 2 : 32, d->limit);

		/* check-memory: allow changed members, at most the member limit of a refresh */
		d->members = d->members != NULL ? repalloc(d->members, (Size) cap * sizeof(int64)) : palloc((Size) cap * sizeof(int64));
		d->cap = cap;
	}
	d->members[d->n++] = member;
}

#ifdef SIFT_TESTING
bool		sift_test_scope_no_checkpoint_diff = false;
#endif

bool
sift_f2s_checkpoint_diff(Relation heap, Relation owner, const SiftF2ScopeCfg *cfg, Snapshot snap, const SiftScopeMeta *old, bool write, uint32 limit, SiftF2sCkptDiff *out)
{
	SiftPairIter *old_it, *new_it;
	SiftPairCkptV2Hdr h = {0};
	uint64		old_pairs, new_pairs;
	int64		start_member = 0;
	bool		resumed = false;
	MemoryContext prev;

	*out = (SiftF2sCkptDiff) {.limit = Max(limit, 1)};
#ifdef SIFT_TESTING
	if (sift_test_scope_no_checkpoint_diff)
		return false;
#endif
	if (old->hdr.nkeys > 0 && !sift_scope_member_keys_exact(old))
		return false;
	if (old->pair_ckpt_v2.len > 0 && sift_pck2_read_hdr(&old->pair_ckpt_v2, &h))
	{
		out->ckpt_members = h.nmembers;
		out->ckpt_pairs = h.npairs;
		if ((old->hdr.flags & SIFT_SMETA_CODED_MEM) == 0)
			resumed = sift_f2s_range_resume_start(owner, cfg->ord, old, snap, &start_member);
	}
	out->cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope pair delta checkpoint");
	prev = MemoryContextSwitchTo(out->cx);
	old_it = resumed ? sift_pck2_iter_open_from(&old->pair_ckpt_v2, start_member) : sift_scope_member_iter_open(old);
	if (old_it == NULL && old->hdr.nkeys > 0)
	{
		MemoryContextSwitchTo(prev);
		MemoryContextDelete(out->cx);
		out->cx = NULL;
		return false;
	}
	out->live = write ? sift_f2s_build_pairs(heap, owner, cfg, snap, sift_f2s_key_map(heap, owner, cfg->spec, true)) :
		sift_f2s_load_pairs(heap, owner, cfg, snap, sift_f2s_key_map(heap, owner, cfg->spec, false), false);
	new_it = resumed ? sift_spm_iter_open_from(out->live, start_member) : sift_spm_iter_open(out->live);
	sift_pair_iter_diff(old_it, new_it, ckpt_diff_cb, out, &old_pairs, &new_pairs);
	if (old_it != NULL) sift_pair_iter_close(old_it);
	sift_pair_iter_close(new_it);
	if (out->ckpt_pairs == 0)
		out->ckpt_pairs = old_pairs;
	if (out->ckpt_members == 0)
		out->ckpt_members = out->live->nmembers;
	out->resumed = resumed;
	MemoryContextSwitchTo(prev);
	return true;
}

void
sift_f2s_checkpoint_diff_free(SiftF2sCkptDiff *d)
{
	sift_spm_free(d->live);
	MemoryContextDelete(d->cx);
	d->cx = NULL;
}

/* The live pairs of the first of members (ascending) up to about pair_cap pairs, at least one member; *taken: how many */
static SiftScopePairMap *
members_live(const SiftScopePairMap *live, const int64 *members, uint32 n, uint64 pair_cap, bool multiset, uint32 *taken)
{
	SiftScopeMemberKey *flat = NULL;
	uint64		np = 0, cap = 0;
	uint32		i;

	for (i = 0; i < n; i++)
	{
		const uint32 pos = sift_spm_member_lower_bound(live, members[i]);
		const SiftScopeMemberSpan span = pos < live->nmembers ? sift_spm_member_at(live, pos) : (SiftScopeMemberSpan) {0};
		const uint64 width = pos < live->nmembers && span.id == members[i] ? span.end - span.first : 0;

		CHECK_FOR_INTERRUPTS();
		if (i > 0 && pair_cap > 0 && np + width > pair_cap)
			break;
		if (np + width > cap)
		{
			cap = Max(np + width, cap * 2);
			/* check-memory: allow the live pairs of the reconciled members, bounded by the refresh pair cap */
			flat = flat != NULL ? repalloc_huge(flat, cap * sizeof(*flat)) : palloc_extended(Max(cap, 1) * sizeof(*flat), MCXT_ALLOC_HUGE);
		}
		for (uint64 q = span.first; q < span.first + width; q++)
			flat[np++] = (SiftScopeMemberKey) {members[i], sift_spm_key_of(live, sift_spm_ordinal_at(live, q))};
	}
	*taken = i;
	{
		SiftScopePairMap *out = sift_spm_build(flat, np, multiset);

		if (flat != NULL)
			pfree(flat);
		return out;
	}
}

/*
 * The changed members of a refresh whose journals cannot name the changes and their live pairs (*edits_out, NULL when none changed); false when the checkpoint is inexact or when the
 * computed cost of a multi-step ranged reconcile exceeds a full rebuild. Past the refresh budget only the lowest changed members are reconciled (*ranged): the next step resumes from there
 */
bool
sift_f2s_checkpoint_diff_pairs(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, SiftF2ScopeCfg *cfg,
							   Snapshot snap, const SiftScopeMeta *old, const SiftScopeRefreshBudget *rb,
							   uint64 live_rows, uint64 rebuild_steps, SiftConnKeys *changed,
							   SiftScopePairMap **edits_out, bool *ranged, const char **fallback_reason_out)
{
	Relation	owner = sift_scope_am_owner(storage);
	SiftF2sCkptDiff d;
	SiftScopePairMap *edits;
	uint32		taken = 0;

	if (fallback_reason_out != NULL)
		*fallback_reason_out = NULL;
	cfg->mem = sift_f2s_mem_open(heap, owner, store, cfg, true);
	if (!sift_f2s_checkpoint_changes(owner, heap, cfg, old, snap, &d))
		return false;
	edits = d.n > 0 ? members_live(d.live, d.members, Min(d.n, sift_f2s_refresh_member_cap(rb)), sift_f2s_refresh_pair_cap(rb),
								   sift_scope_pairs_multiset(owner, cfg->spec), &taken) : NULL;
	*ranged = d.more || taken < d.n;
	if (*ranged && taken > 0)
	{
		const SiftScopeReconcileCost cost = {
			.changed_members = d.total_changed_members,
			.total_members = Max(d.ckpt_members, (uint64) d.live->nmembers),
			.ckpt_pairs = d.ckpt_pairs,
			.live_pairs = d.live->npairs,
			.live_rows = live_rows > 0 ? live_rows : Max(old->hdr.total_granules, (uint64) 1),
			.steps = Max((d.total_changed_members + taken - 1) / taken, (uint64) 2),
			.rebuild_steps = rebuild_steps,
			.resume_diff = old->pair_ckpt_v2.len > 0 && (old->hdr.flags & SIFT_SMETA_CODED_MEM) == 0,
		};

		if (sift_scope_reconcile_should_rebuild(&cost))
		{
			if (edits != NULL)
				sift_spm_free(edits);
			sift_f2s_checkpoint_diff_free(&d);
			if (fallback_reason_out != NULL)
				*fallback_reason_out = "reconcile_cost";
			return false;
		}
	}
	*edits_out = edits;
	*changed = (SiftConnKeys) {.keys = taken > 0 ? memcpy(palloc_array(int64, taken), d.members, (Size) taken * sizeof(int64)) : NULL, .n = taken};
	sift_f2s_checkpoint_diff_free(&d);
	return true;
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
		sift_f2s_part_shape(rel, &parts[j], (uint32) mr->entries[k].part_id, &ngranules, &nrows);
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

/* The parts of the manifest where the summary numbers their granules: the ones it names at their bases, the new ones after its last,
 * in a context of their own that sift_f2s_refresh_parts_free deletes */
SiftF2ScopeParts *
sift_f2s_refresh_parts(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, Snapshot snap,
					   SiftScopePairMap *pm, const SiftManifestRead *mr, const SiftScopeMeta *old, const SiftF2PartDiff *diff)
{
	MemoryContext caller = MemoryContextSwitchTo(sift_mem_allocset_create(CurrentMemoryContext, "scope refresh parts"));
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

		if (diff != NULL && diff->nadded + diff->nabsorbing > 0)
		{
			force_pids = palloc(sizeof(uint64) * (diff->nadded + diff->nabsorbing));
			for (uint32 i = 0; i < diff->nadded; i++)
				force_pids[nforce_pids++] = diff->added[i].part_id;
			for (uint32 i = 0; i < diff->nabsorbing; i++)
				force_pids[nforce_pids++] = diff->absorbing[i];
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
	MemoryContextSwitchTo(caller);
	return p;
}

/* The parts, their slots and every granule directory, map and zone the rewrite read through them */
void
sift_f2s_refresh_parts_free(SiftF2ScopeParts *p)
{
	sift_mem_delete_release(GetMemoryChunkContext(p));
}
