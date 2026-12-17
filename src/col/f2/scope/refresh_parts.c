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

static uint32
v3_read_dirty_runs(const SiftScopeMeta *old, const ScopePartitionV3 *pdirs, uint64 nparts_dir,
				   const SiftManifestRead *mr, const bool *mr_dirty, ScopeGenerationRunV3 *out)
{
	uint32		off = 0;

	for (int k = 0; k < mr->n; k++)
	{
		uint64		pidx;

		if (!mr_dirty[k] || !v3_part_dir_find_in(pdirs, nparts_dir, mr->entries[k].part_id, &pidx))
			continue;
		if (pdirs[pidx].generation_runs_count > 0)
		{
			sift_scope_bytes_read(&old->part_dir, pdirs[pidx].generation_runs_off,
								  pdirs[pidx].generation_runs_count * sizeof(*out), out + off);
			off += (uint32) pdirs[pidx].generation_runs_count;
		}
	}
	return off;
}

bool
sift_f2s_v3_plan_diff(const SiftScopeMeta *old, const SiftManifestRead *mr, bool allow_skip,
					  SiftV3DiffPlan *plan, SiftF2PartDiff *d)
{
	const uint64 nparts_dir = old->root_v3.npartitions;
	ScopePartitionV3 *pdirs;
	bool	   *old_seen;
	uint32		ndirty_runs = 0,
				dirty_parts = 0,
				skipped_parts = 0,
				dirty_nman = 0;

	memset(plan, 0, sizeof(*plan));
	if (!v3_can_skip_partitions(old, mr, allow_skip))
		return false;
	pdirs = palloc(sizeof(*pdirs) * nparts_dir);
	sift_scope_bytes_read(&old->part_dir, old->root_v3.directory_off, sizeof(*pdirs) * nparts_dir, pdirs);
	plan->mr_dirty = palloc0(Max(mr->n, 1));
	old_seen = palloc0(nparts_dir);

	for (int k = 0; k < mr->n; k++)
	{
		uint64		pidx;

		if (v3_part_dir_find_in(pdirs, nparts_dir, mr->entries[k].part_id, &pidx))
		{
			old_seen[pidx] = true;
			if (v3_entry_all_at_watermark(&mr->entries[k], old->hdr.flags) &&
				mr->entries[k].manifest_gen <= old->hdr.max_part_gen &&
				mr->entries[k].nparts <= pdirs[pidx].generation_runs_count &&
				(mr->entries[k].nparts == 0) == (pdirs[pidx].generation_runs_count == 0))
			{
				d->kept_rows += mr->entries[k].total_rows;
				d->nkept += mr->entries[k].nparts;
				skipped_parts++;
				continue;
			}
			ndirty_runs += (uint32) pdirs[pidx].generation_runs_count;
		}
		plan->mr_dirty[k] = true;
		dirty_parts++;
		dirty_nman += mr->entries[k].nparts;
	}
	for (uint64 p = 0; p < nparts_dir; p++)
		if (!old_seen[p])
			ndirty_runs += (uint32) pdirs[p].generation_runs_count;

	plan->runs = ndirty_runs > 0 ? palloc(sizeof(*plan->runs) * ndirty_runs) : NULL;
	plan->nruns = ndirty_runs;
	plan->dirty_parts = dirty_parts;
	plan->skipped_parts = skipped_parts;
	plan->dirty_nman = dirty_nman;
	if (ndirty_runs > 0)
	{
		uint32		off = v3_read_dirty_runs(old, pdirs, nparts_dir, mr, plan->mr_dirty, plan->runs);

		for (uint64 p = 0; p < nparts_dir; p++)
		{
			if (old_seen[p] || pdirs[p].generation_runs_count == 0)
				continue;
			sift_scope_bytes_read(&old->part_dir, pdirs[p].generation_runs_off,
								  pdirs[p].generation_runs_count * sizeof(*plan->runs), plan->runs + off);
			off += (uint32) pdirs[p].generation_runs_count;
		}
	}
	sift_f2s_gen_map_init(&plan->named, Max(ndirty_runs, 1U));
	for (uint32 r = 0; r < ndirty_runs; r++)
	{
		uint32		have;

		if (plan->runs[r].part_gen != 0 && !sift_f2s_gen_map_find(&plan->named, plan->runs[r].part_gen, &have))
			sift_f2s_gen_map_put(&plan->named, plan->runs[r].part_gen, r);
	}
	pfree(old_seen);
	pfree(pdirs);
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
sift_f2s_v3_runs_build(const SiftScopeMeta *old, const SiftManifestRead *mr, bool allow_lazy,
					   SiftV3RunIndex *idx, bool **mr_dirty_out, uint64 *lazy_rows_out,
					   uint32 *loaded_parts_out, uint32 *lazy_parts_out)
{
	const uint64 nparts_dir = old->root_v3.npartitions;
	const bool	can_lazy = v3_can_skip_partitions(old, mr, allow_lazy);
	ScopePartitionV3 *pdirs = NULL;
	bool	   *mr_dirty = NULL;
	uint32		nruns = 0,
				loaded = 0,
				lazy = 0;
	uint64		lazy_rows = 0;

	memset(idx, 0, sizeof(*idx));
	if (can_lazy)
	{
		pdirs = palloc(sizeof(*pdirs) * nparts_dir);
		sift_scope_bytes_read(&old->part_dir, old->root_v3.directory_off, sizeof(*pdirs) * nparts_dir, pdirs);
		mr_dirty = palloc0(Max(mr->n, 1));
		for (int k = 0; k < mr->n; k++)
		{
			uint64		pidx;

			if (v3_part_dir_find_in(pdirs, nparts_dir, mr->entries[k].part_id, &pidx) &&
				v3_entry_all_at_watermark(&mr->entries[k], old->hdr.flags) &&
				mr->entries[k].manifest_gen <= old->hdr.max_part_gen &&
				mr->entries[k].nparts <= pdirs[pidx].generation_runs_count &&
				(mr->entries[k].nparts == 0) == (pdirs[pidx].generation_runs_count == 0))
			{
				lazy++;
				lazy_rows += mr->entries[k].total_rows;
				continue;
			}
			mr_dirty[k] = true;
			loaded++;
			if (v3_part_dir_find_in(pdirs, nparts_dir, mr->entries[k].part_id, &pidx))
				nruns += (uint32) pdirs[pidx].generation_runs_count;
		}
		idx->runs = nruns > 0 ? palloc(sizeof(*idx->runs) * nruns) : NULL;
		idx->nruns = nruns;
		if (nruns > 0)
			(void) v3_read_dirty_runs(old, pdirs, nparts_dir, mr, mr_dirty, idx->runs);
		pfree(pdirs);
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

typedef struct CkptDiffAcc
{
	int64	   *members;
	uint32		n, cap, member_cap;
	uint64		pair_cap, diff_pairs;
	bool		overflow;
} CkptDiffAcc;

static void
ckpt_diff_cb(void *arg, int64 member, int64 key, uint64 old_mult, uint64 new_mult)
{
	sift_phase_visit(sift_resource_id(scope_pair_ckpt_v2, ckpt_diff_cb_visits, count));
	CkptDiffAcc *acc = arg;

	(void) key; (void) old_mult; (void) new_mult;
	acc->diff_pairs++;
	if (acc->overflow)
		return;
	if ((acc->pair_cap > 0 && acc->diff_pairs > acc->pair_cap) ||
		(acc->n > 0 && acc->members[acc->n - 1] != member && acc->member_cap > 0 && acc->n >= acc->member_cap))
	{
		if (acc->members != NULL) { pfree(acc->members); acc->members = NULL; }
		acc->n = acc->cap = 0;
		acc->overflow = true;
		return;
	}
	if (acc->n > 0 && acc->members[acc->n - 1] == member)
		return;
	if (acc->n >= acc->cap)
	{
		uint32		ncap = acc->cap ? acc->cap * 2 : 32;

		if (acc->member_cap > 0 && ncap > acc->member_cap) ncap = acc->member_cap;
		/* check-memory: allow dirty member list capped by member_cap */
		acc->members = acc->members ? repalloc(acc->members, (Size) ncap * sizeof(int64)) : palloc((Size) ncap * sizeof(int64));
		acc->cap = ncap;
	}
	acc->members[acc->n++] = member;
}

/* Stream-diff persisted pair checkpoint against the live pair relation in bounded RAM when the journal overflowed or trimmed. */
bool
sift_f2s_checkpoint_diff_pairs(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, SiftF2ScopeCfg *cfg,
							   Snapshot snap, const SiftScopeMeta *old, const SiftScopeRefreshBudget *rb,
							   SiftConnKeys *changed, SiftScopePairMap **pairs_out)
{
	Relation	owner = sift_scope_am_owner(storage);
	SiftPairIter *old_it, *new_it;
	SiftScopePairMap *now_pm;
	CkptDiffAcc acc = {.member_cap = sift_f2s_refresh_member_cap(rb), .pair_cap = sift_f2s_refresh_pair_cap(rb)};
	uint64		old_pairs = 0, new_pairs = 0;

	if (old->hdr.nkeys > 0 && !sift_scope_member_keys_exact(old))
		return false;
	old_it = sift_scope_member_iter_open(old);
	if (old_it == NULL && old->hdr.nkeys > 0)
		return false;
	cfg->mem = sift_f2s_mem_open(heap, owner, store, cfg, true);
	now_pm = sift_f2s_build_pairs(heap, owner, cfg, snap, sift_f2s_key_map(heap, owner, cfg->spec, true));
	new_it = sift_spm_iter_open(now_pm);
	sift_pair_iter_diff(old_it, new_it, ckpt_diff_cb, &acc, &old_pairs, &new_pairs);
	if (old_it != NULL) sift_pair_iter_close(old_it);
	sift_pair_iter_close(new_it);
	/* Overflow or full disjoint pair replacement falls back to a full rebuild; keep empty transitions incremental. */
	if (acc.overflow || (old_pairs > 0 && new_pairs > 0 && acc.diff_pairs == old_pairs + new_pairs))
	{
		if (acc.members != NULL) pfree(acc.members);
		sift_spm_free(now_pm);
		return false;
	}
	changed->keys = acc.members;
	changed->n = acc.n;
	*pairs_out = now_pm;
	return true;
}
