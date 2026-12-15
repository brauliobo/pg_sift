/*
 * col/f2/scope/lineage_handoff.c - metadata-only compaction handoff and granule relocation (zero fact decodes).
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/cube/int.h"
#include "core/bounds.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/lineage.h"
#include "col/f2/scope/scope.h"
#include "core/maint/sched.h"
#include "core/steps.h"
#include "core/u64set.h"

static void
handoff_push_gen_swaps(SiftScopeGenSwap **swaps, uint32 *n, uint32 *cap, const SiftLineageEvent *ev)
{
	if (*n + ev->hdr.nold > *cap)
	{
		*cap = Max(Max(*cap * 2, *n + ev->hdr.nold), 16U);
		*swaps = *swaps == NULL ? palloc_array(SiftScopeGenSwap, *cap) : repalloc_array(*swaps, SiftScopeGenSwap, *cap);
	}
	for (uint16 i = 0; i < ev->hdr.nold; i++)
		(*swaps)[(*n)++] = (SiftScopeGenSwap) {ev->old_parts[i].part_gen, ev->new_parts[0].part_gen};
}

static bool
handoff_split_added(const SiftF2PartDiff *diff, const SiftU64Set *produced_set, bool allow_extra,
					SiftScopeNewPart **out_extra, uint32 *out_nextra, uint32 *out_nproduced)
{
	SiftScopeNewPart *extra = NULL;
	uint32		nextra = 0;
	uint32		nprod = 0;

	sift_phase_visit(sift_resource_id(scope_native_v3, handoff_produced_visits, count));
	for (uint32 i = 0; i < diff->nadded; i++)
	{
		if (sift_u64set_has(produced_set, diff->added[i].part_gen))
			nprod++;
		else if (!allow_extra)
			return false;
		else
		{
			if (extra == NULL)
				extra = palloc_array(SiftScopeNewPart, diff->nadded);
			extra[nextra++] = diff->added[i];
		}
	}
	if (nprod == 0)
	{
		if (extra != NULL)
			pfree(extra);
		return false;
	}
	*out_extra = extra;
	*out_nextra = nextra;
	*out_nproduced = nprod;
	return true;
}

static int
v3_part_dir_cmp(const void *a, const void *b)
{
	const ScopePartitionV3 *x = a, *y = b;

	return x->partition_id < y->partition_id ? -1 : x->partition_id > y->partition_id;
}

static uint64
v3_bsearch_part_dir(const ScopePartitionV3 *pdirs, uint64 nparts_dir, uint64 part_id)
{
	ScopePartitionV3 key = {.partition_id = part_id};
	const ScopePartitionV3 *found = nparts_dir > 0
		? bsearch(&key, pdirs, (Size) nparts_dir, sizeof(*pdirs), v3_part_dir_cmp)
		: NULL;

	return found != NULL ? (uint64) (found - pdirs) : nparts_dir;
}

static void
handoff_note_produced(SiftGenMap *by_gen, uint64 *max_gen, SiftU64Set *produced_set,
					  SiftScopeGenSwap **gen_swaps, uint32 *ngen_swaps, uint32 *gen_swaps_cap,
					  const SiftLineageEvent *ev, uint32 slot)
{
	uint64		new_gen = ev->new_parts[0].part_gen;

	sift_f2s_gen_map_put(by_gen, new_gen, slot);
	*max_gen = Max(*max_gen, new_gen);
	(void) sift_u64set_add(produced_set, new_gen);
	handoff_push_gen_swaps(gen_swaps, ngen_swaps, gen_swaps_cap, ev);
}

static bool
handoff_gen_stale(const SiftU64Set *retired_set, const SiftU64Set *produced_set, const SiftU64Set *added_set, uint64 gen)
{
	return gen != 0 &&
		(sift_u64set_has(retired_set, gen) ||
		 (sift_u64set_has(produced_set, gen) && !sift_u64set_has(added_set, gen)));
}

static void
handoff_plan_set_common(SiftScopeHandoffPlan *plan, uint32 nparts, uint64 total_g, uint64 max_gen, bool remapped,
						SiftScopeNewPart *extra, uint32 nextra, uint32 nprod, SiftScopeGenSwap *gen_swaps, uint32 ngen_swaps)
{
	plan->new_nparts = nparts;
	plan->new_total_g = total_g;
	plan->new_max_gen = max_gen;
	plan->any_remapped = remapped;
	plan->extra_added = extra;
	plan->nextra_added = nextra;
	plan->nproduced_added = nprod;
	plan->gen_swaps = gen_swaps;
	plan->ngen_swaps = ngen_swaps;
}

static bool
plan_handoff_map(const SiftScopeMeta *old, const SiftF2PartDiff *diff, const SiftLineageLog *log,
				 bool allow_extra, SiftScopeHandoffPlan *plan)
{
	uint32		nparts = old->hdr.nparts;
	const uint32 cap = nparts + log->nevents;
	uint64	   *owners = old->part_owner.len ? palloc_array(uint64, cap) : NULL;
	SiftScopePartMapEntry *parts = palloc(cap * sizeof(*parts));
	uint64		total_g = old->hdr.total_granules;
	uint64		max_gen = old->hdr.max_part_gen;
	uint32	   *remap = palloc(Max(total_g, UINT64CONST(1)) * sizeof(uint32));
	SiftScopeNewPart *extra = NULL;
	uint32		nextra = 0;
	uint32		nprod = 0;
	SiftScopeGenSwap *gen_swaps = NULL;
	uint32		ngen_swaps = 0,
				gen_swaps_cap = 0;
	SiftGenMap	by_gen;
	SiftU64Set	retired_set,
				added_set,
				produced_set;
	bool		remapped = false;
	bool		ok = true;

	sift_scope_bytes_read(&old->partmap, 0, nparts * sizeof(*parts), parts);
	sift_phase_visit(sift_resource_id(scope_native_v3, plan_handoff_map_visits, count));
	if (owners)
		sift_scope_bytes_read(&old->part_owner, 0, nparts * sizeof(*owners), owners);
	sift_f2s_gen_map_init(&by_gen, cap);
	for (uint32 p = 0; p < nparts; p++)
		if (parts[p].part_gen != 0)
			sift_f2s_gen_map_put(&by_gen, parts[p].part_gen, p);
	for (uint64 g = 0; g < total_g; g++)
		remap[g] = (uint32) g;
	sift_u64set_init(&retired_set, Max(diff->nretired, 4U));
	sift_u64set_init(&added_set, Max(diff->nadded, 4U));
	sift_u64set_init(&produced_set, Max(diff->nadded, 4U));
	for (uint32 i = 0; i < diff->nretired; i++)
		(void) sift_u64set_add(&retired_set, diff->retired[i]);
	for (uint32 i = 0; i < diff->nadded; i++)
		(void) sift_u64set_add(&added_set, diff->added[i].part_gen);

	for (uint32 e = 0; e < log->nevents; e++)
	{
		const SiftLineageEvent *ev = &log->events[e];
		int			old_idx_stack[SIFT_LINEAGE_MAX_OLD];
		int		   *old_idx = ev->hdr.nold <= SIFT_LINEAGE_MAX_OLD ? old_idx_stack : palloc_array(int, ev->hdr.nold);
		bool		any_named = false,
					all_named = true;
		bool		contiguous = true;

		for (uint16 i = 0; i < ev->hdr.nold; i++)
		{
			uint32		at;
			uint64		gen = ev->old_parts[i].part_gen;

			old_idx[i] = sift_f2s_gen_map_find(&by_gen, gen, &at) && parts[at].part_gen == gen ? (int) at : -1;
			if (old_idx[i] >= 0)
				any_named = true;
			else
				all_named = false;
		}
		if (!any_named)
		{
			if (old_idx != old_idx_stack)
				pfree(old_idx);
			continue;
		}
		if (!all_named || !(ev->hdr.flags & SIFT_LINEAGE_F_PURE) ||
			!(ev->hdr.flags & SIFT_LINEAGE_F_GRANULE_MAP) ||
			ev->hdr.nnew != 1 || ev->hdr.nmap != ev->hdr.nold)
		{
			if (old_idx != old_idx_stack)
				pfree(old_idx);
			ok = false;
			break;
		}
		for (uint16 i = 0; i < ev->hdr.nold; i++)
			if (parts[old_idx[i]].ngranules != ev->gran_map[i].ngranules ||
				(owners && owners[old_idx[i]] != ev->hdr.part_id))
			{
				ok = false;
				break;
			}
		if (!ok)
		{
			if (old_idx != old_idx_stack)
				pfree(old_idx);
			break;
		}

		/* Check if inputs are already contiguous in gran_map order for in-place zero-remap swap. */
		for (uint16 i = 0; i < ev->hdr.nold; i++)
		{
			const SiftScopePartMapEntry *pe = &parts[old_idx[i]];

			if (pe->base_granule_idx != parts[old_idx[0]].base_granule_idx + ev->gran_map[i].new_granule)
				contiguous = false;
		}

		if (contiguous)
		{
			uint32		base0 = parts[old_idx[0]].base_granule_idx;

			for (uint16 i = 0; i < ev->hdr.nold; i++)
				parts[old_idx[i]].part_gen = 0;
			parts[old_idx[0]] = (SiftScopePartMapEntry) {
				.part_gen = ev->new_parts[0].part_gen,
				.base_granule_idx = base0,
				.ngranules = ev->new_parts[0].ngranules
			};
		}
		else
		{
			uint64		new_base = total_g;

			if (new_base + ev->new_parts[0].ngranules > UINT32_MAX)
			{
				if (old_idx != old_idx_stack)
					pfree(old_idx);
				ok = false;
				break;
			}
			for (uint16 i = 0; i < ev->hdr.nold; i++)
			{
				uint32		ob = parts[old_idx[i]].base_granule_idx;
				uint32		ng = ev->gran_map[i].ngranules;
				uint32		nb = (uint32) new_base + ev->gran_map[i].new_granule;

				for (uint64 g = 0; g < old->hdr.total_granules; g++)
					if (remap[g] >= ob && remap[g] < ob + ng)
						remap[g] = nb + (remap[g] - ob);
				parts[old_idx[i]].part_gen = 0;
			}
			if (owners)
				owners[nparts] = ev->hdr.part_id;
			parts[nparts++] = (SiftScopePartMapEntry) {
				.part_gen = ev->new_parts[0].part_gen,
				.base_granule_idx = (uint32) new_base,
				.ngranules = ev->new_parts[0].ngranules
			};
			total_g += ev->new_parts[0].ngranules;
			remapped = true;
		}
		handoff_note_produced(&by_gen, &max_gen, &produced_set, &gen_swaps, &ngen_swaps, &gen_swaps_cap,
							  ev, contiguous ? (uint32) old_idx[0] : nparts - 1);
		if (old_idx != old_idx_stack)
			pfree(old_idx);
	}

	/* Verify every retired part was replaced and every surviving produced part is live in diff->added. */
	if (ok)
	{
		ok = handoff_split_added(diff, &produced_set, allow_extra, &extra, &nextra, &nprod);
		for (uint32 p = 0; p < nparts && ok; p++)
			if (handoff_gen_stale(&retired_set, &produced_set, &added_set, parts[p].part_gen))
				ok = false;
	}

	pfree(by_gen.gen);
	pfree(by_gen.val);
	sift_u64set_free(&produced_set);
	sift_u64set_free(&added_set);
	sift_u64set_free(&retired_set);
	if (!ok)
	{
		if (extra != NULL)
			pfree(extra);
		if (gen_swaps != NULL)
			pfree(gen_swaps);
		pfree(parts);
		if (owners) pfree(owners);
		pfree(remap);
		return false;
	}
	plan->new_parts = parts;
	plan->owners = owners;
	plan->remap = remap;
	handoff_plan_set_common(plan, nparts, total_g, max_gen, remapped, extra, nextra, nprod, gen_swaps, ngen_swaps);
	return true;
}

static void
v3_coalesce_part_runs(ScopeGenerationRunV3 *runs, uint32 r0, uint32 rcnt,
					  uint32 *out_r, uint64 *live_g)
{
	const uint32 dst0 = *out_r;

	sift_phase_visit(sift_resource_id(scope_native_v3, coalesce_runs_visits, count));

	for (uint32 r = 0; r < rcnt; r++)
	{
		const ScopeGenerationRunV3 cur = runs[r0 + r];

		if (*out_r > dst0 &&
			runs[*out_r - 1].part_gen == cur.part_gen &&
			runs[*out_r - 1].local_base + runs[*out_r - 1].granule_count == cur.local_base &&
			(cur.part_gen == 0 ||
			 runs[*out_r - 1].physical_first + runs[*out_r - 1].granule_count == cur.physical_first))
			runs[*out_r - 1].granule_count += cur.granule_count;
		else
			runs[(*out_r)++] = cur;
		if (cur.part_gen != 0)
			*live_g += cur.granule_count;
	}
}

static bool
plan_handoff_v3(const SiftScopeMeta *old, const SiftF2PartDiff *diff, const SiftLineageLog *log,
				bool allow_extra, SiftScopeHandoffPlan *plan)
{
	const uint64 nparts_dir = old->root_v3.npartitions;
	const uint64 nstreams = old->root_v3.nstreams;
	const uint64 runs_off0 = old->root_v3.directory_off + nparts_dir * sizeof(ScopePartitionV3);
	const uint64 streams_off0 = runs_off0 + (uint64) old->hdr.nparts * sizeof(ScopeGenerationRunV3);
	ScopePartitionV3 *pdirs = nparts_dir ? palloc(sizeof(*pdirs) * nparts_dir) : NULL;
	ScopeGenerationRunV3 *runs = old->hdr.nparts ? palloc(sizeof(*runs) * old->hdr.nparts) : NULL;
	ScopeStreamV3 *streams = nstreams ? palloc(sizeof(*streams) * nstreams) : NULL;
	uint32		nruns = old->hdr.nparts;
	uint32	   *next = nruns ? palloc_array(uint32, nruns) : NULL;
	uint64		max_gen = old->hdr.max_part_gen;
	SiftScopeNewPart *extra = NULL;
	uint32		nextra = 0;
	uint32		nprod = 0;
	SiftScopeGenSwap *gen_swaps = NULL;
	uint32		ngen_swaps = 0,
				gen_swaps_cap = 0;
	SiftGenMap	by_gen;
	SiftU64Set	retired_set,
				added_set,
				produced_set;
	bool		ok = true;

	if (nparts_dir > 0)
		sift_scope_bytes_read(&old->part_dir, old->root_v3.directory_off, nparts_dir * sizeof(*pdirs), pdirs);
	sift_phase_visit(sift_resource_id(scope_native_v3, plan_handoff_v3_visits, count));
	if (nruns > 0)
		sift_scope_bytes_read(&old->part_dir, runs_off0, (uint64) nruns * sizeof(*runs), runs);
	if (nstreams > 0)
		sift_scope_bytes_read(&old->part_dir, streams_off0, nstreams * sizeof(*streams), streams);
	sift_f2s_gen_map_init(&by_gen, nruns + log->nevents + 4U);
	for (uint32 r = 0; r < nruns; r++)
	{
		uint32		prev;

		if (runs[r].part_gen == 0)
			continue;
		next[r] = sift_f2s_gen_map_find(&by_gen, runs[r].part_gen, &prev) ? prev : UINT32_MAX;
		sift_f2s_gen_map_put(&by_gen, runs[r].part_gen, r);
	}
	sift_u64set_init(&retired_set, Max(diff->nretired, 4U));
	sift_u64set_init(&added_set, Max(diff->nadded, 4U));
	sift_u64set_init(&produced_set, Max(diff->nadded, 4U));
	for (uint32 i = 0; i < diff->nretired; i++)
		(void) sift_u64set_add(&retired_set, diff->retired[i]);
	for (uint32 i = 0; i < diff->nadded; i++)
		(void) sift_u64set_add(&added_set, diff->added[i].part_gen);

	for (uint32 e = 0; e < log->nevents && ok; e++)
	{
		const SiftLineageEvent *ev = &log->events[e];
		uint64		pidx = nparts_dir;
		uint32		r0,
					rcnt;
		bool		any_named = false,
					all_named = true;
		uint32		head = UINT32_MAX;

		pidx = v3_bsearch_part_dir(pdirs, nparts_dir, ev->hdr.part_id);
		if (pidx == nparts_dir)
			continue;
		r0 = (uint32) ((pdirs[pidx].generation_runs_off - runs_off0) / sizeof(ScopeGenerationRunV3));
		rcnt = (uint32) pdirs[pidx].generation_runs_count;
		for (uint16 i = 0; i < ev->hdr.nold; i++)
		{
			uint32		idx = UINT32_MAX;

			if (sift_f2s_gen_map_find(&by_gen, ev->old_parts[i].part_gen, &idx))
			{
				any_named = true;
				if (runs[idx].part_gen != ev->old_parts[i].part_gen) ok = false;
			}
			else
			{
				all_named = false;
			}
		}
		if (!any_named)
			continue;
		if (!ok || !all_named || !(ev->hdr.flags & SIFT_LINEAGE_F_PURE) ||
			!(ev->hdr.flags & SIFT_LINEAGE_F_GRANULE_MAP) ||
			ev->hdr.nnew != 1 || ev->hdr.nmap != ev->hdr.nold || ev->gran_map == NULL)
		{
			ok = false;
			break;
		}
		for (uint16 i = 0; i < ev->hdr.nold && ok; i++)
		{
			uint32		count = 0;

			uint32		r;

			SIFT_INVARIANT(sift_f2s_gen_map_find(&by_gen, ev->old_parts[i].part_gen, &r), "missing handoff run");
			while (r != UINT32_MAX)
			{
				const uint32 following = next[r];

				if (r < r0 || r >= r0 + rcnt || runs[r].part_gen != ev->old_parts[i].part_gen ||
					(uint64) runs[r].physical_first + runs[r].granule_count > ev->gran_map[i].ngranules)
				{
					ok = false;
					break;
				}
				count += runs[r].granule_count;
				runs[r].part_gen = ev->new_parts[0].part_gen;
				runs[r].physical_first += ev->gran_map[i].new_granule;
				next[r] = head;
				head = r;
				r = following;
			}
			if (count != ev->gran_map[i].ngranules)
				ok = false;
		}
		if (!ok)
			break;
		handoff_note_produced(&by_gen, &max_gen, &produced_set, &gen_swaps, &ngen_swaps, &gen_swaps_cap, ev, head);
	}

	if (ok)
	{
		ok = handoff_split_added(diff, &produced_set, allow_extra, &extra, &nextra, &nprod);
		for (uint32 r = 0; r < nruns && ok; r++)
			if (handoff_gen_stale(&retired_set, &produced_set, &added_set, runs[r].part_gen))
				ok = false;
	}
	if (ok)
	{
		uint32		out_r = 0;
		uint64		live_g = 0;
		ScopeRootV3 root = old->root_v3;

		for (uint64 p = 0; p < nparts_dir; p++)
		{
			const uint32 r0 = (uint32) ((pdirs[p].generation_runs_off - runs_off0) / sizeof(ScopeGenerationRunV3));
			const uint32 rcnt = (uint32) pdirs[p].generation_runs_count;
			const uint32 dst0 = out_r;

			v3_coalesce_part_runs(runs, r0, rcnt, &out_r, &live_g);
			pdirs[p].generation_runs_off = runs_off0 + (uint64) dst0 * sizeof(ScopeGenerationRunV3);
			pdirs[p].generation_runs_count = (uint64) (out_r - dst0);
		}
		root.owner_gen = max_gen;
		root.live_granules = live_g;
		root.crc32c = 0;
		initStringInfo(&plan->v3_part_dir);
		appendBinaryStringInfo(&plan->v3_part_dir, (const char *) &root, sizeof(root));
		if (nparts_dir > 0)
			appendBinaryStringInfo(&plan->v3_part_dir, (const char *) pdirs, (int) (nparts_dir * sizeof(*pdirs)));
		if (out_r > 0)
			appendBinaryStringInfo(&plan->v3_part_dir, (const char *) runs, (int) (out_r * sizeof(*runs)));
		if (nstreams > 0)
			appendBinaryStringInfo(&plan->v3_part_dir, (const char *) streams, (int) (nstreams * sizeof(*streams)));
		root.crc32c = sift_v3_part_dir_crc(plan->v3_part_dir.data, (uint64) plan->v3_part_dir.len);
		memcpy(plan->v3_part_dir.data, &root, sizeof(root));
		handoff_plan_set_common(plan, out_r, old->hdr.total_granules, max_gen, false, extra, nextra, nprod, gen_swaps, ngen_swaps);
	}
	else
	{
		if (extra != NULL)
			pfree(extra);
		if (gen_swaps != NULL)
			pfree(gen_swaps);
	}
	pfree(by_gen.gen);
	pfree(by_gen.val);
	sift_u64set_free(&retired_set);
	sift_u64set_free(&added_set);
	sift_u64set_free(&produced_set);
	if (pdirs != NULL) pfree(pdirs);
	if (runs != NULL) pfree(runs);
	if (next != NULL) pfree(next);
	if (streams != NULL) pfree(streams);
	return ok;
}

void
sift_f2s_lineage_plan_free(SiftScopeHandoffPlan *plan)
{
	if (plan == NULL)
		return;
	if (plan->has_mpost_pool)
		sift_scpool_close(&plan->mpost_pool);
	if (plan->has_ent_route_pool)
		sift_scpool_close(&plan->ent_route_pool);
	if (plan->has_remap_pool)
		sift_scpool_close(&plan->remap_pool);
	{
		void	   *ptrs[] = {plan->gen_swaps, plan->extra_added, plan->v3_part_dir.data,
							  plan->owners, plan->new_parts, plan->remap};

		for (int i = 0; i < (int) lengthof(ptrs); i++)
			if (ptrs[i] != NULL)
				pfree(ptrs[i]);
	}
	memset(plan, 0, sizeof(*plan));
}

bool
sift_f2s_lineage_plan_handoff(Relation rel, const SiftScopeMeta *old, const SiftF2PartDiff *diff,
							  bool allow_extra_added, SiftScopeHandoffPlan *plan)
{
	SiftLineageLog log = {0};
	bool		ok;

	memset(plan, 0, sizeof(*plan));
	if (diff->nretired == 0 || !sift_f2s_lineage_read(rel, &log))
		return false;
	plan->is_v3 = sift_scope_is_native_v3(old);
	sift_phase_visit(sift_resource_id(col_compact_transform_log, plan_handoff_map_visits, count));
	ok = plan->is_v3 ? plan_handoff_v3(old, diff, &log, allow_extra_added, plan) :
		plan_handoff_map(old, diff, &log, allow_extra_added, plan);
	sift_f2s_lineage_free(&log);
	return ok;
}

bool
sift_f2s_lineage_apply_meta(const SiftScopeMeta *old, SiftScopeHandoffPlan *plan, SiftScopeMeta *out)
{
	if (!plan->is_v3 && plan->any_remapped)
	{
		SiftScopeWrite sw;
		SiftScopeSection remapped_sec;

		sift_scpool_init(&plan->remap_pool, CurrentMemoryContext, sift_f2s_obj_limit());
		plan->has_remap_pool = true;
		sw = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = &plan->remap_pool};
		sift_f2s_handoff_build_object(old, plan, NULL, &sw, NULL, NULL);
		remapped_sec = sift_scpool_section(&plan->remap_pool);
		if (!sift_scope_meta_open_range(out, &remapped_sec, 0))
			return false;
		plan->has_remapped_meta = true;
		return true;
	}
	*out = *old;
	out->hdr.nparts = plan->new_nparts;
	out->hdr.total_granules = plan->new_total_g;
	out->hdr.max_part_gen = plan->new_max_gen;
	if (plan->is_v3)
	{
		out->part_dir = (SiftScopeSection) {.p = plan->v3_part_dir.data, .off = 0, .len = (uint64) plan->v3_part_dir.len};
		memcpy(&out->root_v3, plan->v3_part_dir.data, sizeof(out->root_v3));
	}
	else
	{
		out->partmap = (SiftScopeSection) {.p = (const char *) plan->new_parts, .off = 0,
			.len = (uint64) plan->new_nparts * sizeof(*plan->new_parts)};
		if (plan->owners != NULL)
			out->part_owner = (SiftScopeSection) {.p = (const char *) plan->owners, .off = 0,
				.len = (uint64) plan->new_nparts * sizeof(*plan->owners)};
	}
	if (old->member_postings.len > 0)
	{
		SiftScopeWrite mpw;

		sift_scpool_init(&plan->mpost_pool, CurrentMemoryContext, SIFT_SCOPE_POOL_INLINE);
		plan->has_mpost_pool = true;
		mpw = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = &plan->mpost_pool};
		sift_f2s_handoff_rewrite_mpost(&mpw, old, plan);
		out->member_postings = sift_scpool_section(&plan->mpost_pool);
	}
	if (old->ent_route.len > 0)
	{
		SiftScopeWrite erw;

		sift_scpool_init(&plan->ent_route_pool, CurrentMemoryContext, SIFT_SCOPE_POOL_INLINE);
		plan->has_ent_route_pool = true;
		erw = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = &plan->ent_route_pool};
		sift_f2s_handoff_rewrite_ent_route(&erw, &old->ent_route, plan);
		out->ent_route = sift_scpool_section(&plan->ent_route_pool);
	}
	return true;
}

bool
sift_f2s_lineage_compose_handoff(Relation rel, const SiftScopeMeta *old, SiftF2PartDiff *diff,
								 SiftScopeHandoffPlan *plan, SiftScopeMeta *handed_off)
{
	if (!sift_f2s_lineage_plan_handoff(rel, old, diff, true, plan))
		return false;
	if (!sift_f2s_lineage_apply_meta(old, plan, handed_off))
	{
		sift_f2s_lineage_plan_free(plan);
		return false;
	}
	diff->nretired = 0;
	diff->added = plan->extra_added;
	diff->nadded = plan->nextra_added;
	diff->nbridged = 0;
	diff->bridged_rows = 0;
	diff->kept_rows = Max(diff->kept_rows, UINT64CONST(1));
	SIFT_SCOPE_NOTE_METADATA_SWAP();
	SIFT_SCOPE_NOTE_LINEAGE_REPLAY(plan->nproduced_added);
	return true;
}

bool
sift_f2s_lineage_try_handoff(const SiftScopeStorage *storage, Relation rel,
							 const SiftScopeMeta *old, const SiftF2PartDiff *diff,
							 SiftManifestScopeRef *ref, SiftPartDesc *summary)
{
	SiftScopeHandoffPlan plan;
	SiftScopeMetaHeader new_hdr;
	bool		need_rewrite;
	ScopeObjectOutput out;
	SiftScopeWrite sw;
	bool	   *chunk_dirty = NULL;
	const uint64 started = sift_maint_step_bytes();

	if (!sift_f2s_lineage_plan_handoff(rel, old, diff, false, &plan))
		return false;
	if (!sift_f2s_reserve_publication(storage, started))
	{
		*ref = (SiftManifestScopeRef) {0};
		sift_f2s_lineage_plan_free(&plan);
		return true;
	}

	sift_f2s_obj_init(&out, sift_f2s_obj_limit());
	out.pool.borrow_source = old->chunk_reader;
	sw = (SiftScopeWrite) {
		.append = sift_scpool_write_cb,
		.arg = &out.pool,
		.borrow = sift_scpool_borrow,
		.borrow_source = old->chunk_reader
	};
	sift_f2s_handoff_build_object(old, &plan, summary, &sw, &new_hdr, &need_rewrite);

	if (old->chunk_reader != NULL && !need_rewrite)
	{
		const ScopeChunkReader *ocr = (const ScopeChunkReader *) old->chunk_reader;

		chunk_dirty = palloc0(sizeof(bool) * Max(ocr->hdr.nchunks, 1));
	}
	if (sift_maint_step_lock_waiter())
	{
		sift_f2s_obj_close(&out);
		*ref = (SiftManifestScopeRef) {0};
	}
	else
	{
		*ref = sift_f2s_write_object(storage, old->hdr.scope_ord, &out, 0, old->hdr.nkeys, new_hdr.flags,
									 (ScopeChunkReader *) old->chunk_reader, chunk_dirty, false, summary, started);
		SIFT_SCOPE_NOTE_METADATA_SWAP();
		SIFT_SCOPE_NOTE_LINEAGE_REPLAY(plan.nproduced_added);
		SIFT_SCOPE_NOTE("handoff", false);
	}

	if (chunk_dirty != NULL)
		pfree(chunk_dirty);
	sift_f2s_lineage_plan_free(&plan);
	return true;
}
