/*
 * col/f2/scope/lineage_handoff.c - metadata-only compaction handoff and granule relocation (zero fact decodes).
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/cube/absorbed.h"
#include "col/f2/cube/int.h"
#include "core/bounds.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/budget.h"
#include "col/f2/scope/lineage.h"
#include "col/f2/scope/scope.h"
#include "core/maint/sched.h"
#include "core/steps.h"
#include "core/u64set.h"

static bool
maps_hold(const SiftLineageEvent *ev, const SiftScopeAbsorbed *absorbed, uint64 read_bloom)
{
	sift_phase_visit(sift_resource_id(scope_refresh_absorb, maps_hold_visits, count));
	for (uint16 i = 0; i < ev->hdr.nmap; i++)
		if (!sift_f2s_lineage_map_holds(ev, &ev->gran_map[i], absorbed, read_bloom))
			return false;
	return true;
}

static bool
event_pure_for_scope(const SiftLineageEvent *ev, uint64 read_bloom)
{
	if (ev->hdr.flags & SIFT_LINEAGE_F_PURE)
		return (ev->hdr.flags & SIFT_LINEAGE_F_GRANULE_MAP) != 0;
	return (ev->hdr.flags & SIFT_LINEAGE_F_FOLDED_DELTA) != 0 &&
		(ev->hdr.flags & (SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_OVERFLOW)) == 0 &&
		(ev->hdr.flags & (SIFT_LINEAGE_F_GRANULE_MAP | SIFT_LINEAGE_F_PARTIAL_MAP)) != 0 &&
		ev->has_folded_bloom && read_bloom != 0 &&
		(ev->folded_att_bloom & read_bloom) == 0;
}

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

static void
handoff_extra_free(SiftHandoffExtra *ex)
{
	if (ex->parts != NULL) pfree(ex->parts);
	if (ex->bytes != NULL) pfree(ex->bytes);
}

static bool
handoff_split_added(const SiftF2PartDiff *diff, const SiftU64Set *produced_set, bool allow_extra, SiftHandoffExtra *out)
{
	SiftHandoffExtra ex = {0};

	sift_phase_visit(sift_resource_id(scope_native_v3, handoff_produced_visits, count));
	for (uint32 i = 0; i < diff->nadded; i++)
	{
		if (sift_u64set_has(produced_set, diff->added[i].part_gen))
			ex.nprod++;
		else if (!allow_extra)
			return false;
		else
		{
			if (ex.parts == NULL)
			{
				ex.parts = palloc_array(SiftScopeNewPart, diff->nadded);
				if (diff->added_bytes != NULL)
					ex.bytes = palloc_array(uint64, diff->nadded);
			}
			if (ex.bytes != NULL)
				ex.bytes[ex.n] = diff->added_bytes[i];
			ex.parts[ex.n++] = diff->added[i];
		}
	}
	if (ex.nprod == 0)
	{
		handoff_extra_free(&ex);
		return false;
	}
	*out = ex;
	return true;
}

typedef struct RelocSpan
{
	uint32		orig;
	uint32		cur;
	uint32		ng;
} RelocSpan;

static void
reloc_push(RelocSpan **spans, uint32 *n, uint32 *cap, uint32 orig, uint32 cur, uint32 ng)
{
	if (*n == *cap)
	{
		*cap = Max(*cap * 2, 16U);
		*spans = *spans == NULL ? palloc_array(RelocSpan, *cap) : repalloc_array(*spans, RelocSpan, *cap);
	}
	(*spans)[(*n)++] = (RelocSpan) {.orig = orig,.cur = cur,.ng = ng};
}

static void
reloc_apply(uint32 **remap_p, uint64 orig_total_g, RelocSpan **spans, uint32 *nspans, uint32 *cap,
			uint32 ob, uint32 ng, uint32 nb)
{
	if (*remap_p == NULL)
	{
		*remap_p = palloc(Max(orig_total_g, UINT64CONST(1)) * sizeof(uint32));
		for (uint64 g = 0; g < orig_total_g; g++)
			(*remap_p)[g] = (uint32) g;
	}
	if (ob < orig_total_g)
	{
		const uint32 lim = (uint32) Min((uint64) ng, orig_total_g - ob);

		for (uint32 d = 0; d < lim; d++)
			(*remap_p)[ob + d] = nb + d;
		reloc_push(spans, nspans, cap, ob, nb, lim);
		return;
	}
	for (uint32 s = 0; s < *nspans; s++)
	{
		RelocSpan  *sp = &(*spans)[s];
		const uint32 lo = Max(sp->cur, ob);
		const uint32 hi = Min(sp->cur + sp->ng, ob + ng);

		if (lo >= hi)
			continue;
		for (uint32 cur_g = lo; cur_g < hi; cur_g++)
			(*remap_p)[sp->orig + (cur_g - sp->cur)] = nb + (cur_g - ob);
		if (lo == sp->cur && hi == sp->cur + sp->ng)
			sp->cur = nb + (lo - ob);
		else
		{
			const uint32 orig_orig = sp->orig,
						orig_cur = sp->cur,
						orig_ng = sp->ng;

			sp->orig = orig_orig + (lo - orig_cur);
			sp->cur = nb + (lo - ob);
			sp->ng = hi - lo;
			if (lo > orig_cur)
				reloc_push(spans, nspans, cap, orig_orig, orig_cur, lo - orig_cur);
			if (hi < orig_cur + orig_ng)
				reloc_push(spans, nspans, cap, orig_orig + (hi - orig_cur), hi, (orig_cur + orig_ng) - hi);
		}
	}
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
						const SiftHandoffExtra *ex, SiftScopeGenSwap *gen_swaps, uint32 ngen_swaps)
{
	plan->new_nparts = nparts;
	plan->new_total_g = total_g;
	plan->new_max_gen = max_gen;
	plan->any_remapped = remapped;
	plan->extra_added = ex->parts;
	plan->extra_added_bytes = ex->bytes;
	plan->nextra_added = ex->n;
	plan->min_extra_added = ex->min_added;
	plan->nproduced_added = ex->nprod;
	plan->gen_swaps = gen_swaps;
	plan->ngen_swaps = ngen_swaps;
}

static bool
plan_handoff_map(const SiftScopeMeta *old, const SiftF2PartDiff *diff, const SiftLineageLog *log,
				 uint64 read_bloom, bool allow_extra, SiftScopeHandoffPlan *plan)
{
	uint32		nparts = old->hdr.nparts;
	const uint32 cap = nparts + log->nevents;
	uint64	   *owners = old->part_owner.len ? palloc_array(uint64, cap) : NULL;
	SiftScopePartMapEntry *parts = palloc(cap * sizeof(*parts));
	uint64		total_g = old->hdr.total_granules;
	uint64		max_gen = old->hdr.max_part_gen;
	uint32	   *remap = NULL;
	RelocSpan  *spans = NULL;
	uint32		nspans = 0,
				spans_cap = 0;
	SiftHandoffExtra ex = {0};
	SiftScopeGenSwap *gen_swaps = NULL;
	uint32		ngen_swaps = 0,
				gen_swaps_cap = 0;
	SiftGenMap	by_gen;
	SiftU64Set	retired_set,
				added_set,
				produced_set;
	bool		remapped = false;
	bool		ok = true;
	SiftScopeAbsorbed absorbed;

	sift_scope_bytes_read(&old->partmap, 0, nparts * sizeof(*parts), parts);
	sift_phase_visit(sift_resource_id(scope_native_v3, plan_handoff_map_visits, count));
	sift_scope_absorbed_read(&old->absorbed, &absorbed);
	if (owners)
		sift_scope_bytes_read(&old->part_owner, 0, nparts * sizeof(*owners), owners);
	sift_f2s_gen_map_init(&by_gen, cap);
	for (uint32 p = 0; p < nparts; p++)
		if (parts[p].part_gen != 0)
			sift_f2s_gen_map_put(&by_gen, parts[p].part_gen, p);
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
		if (!all_named || !event_pure_for_scope(ev, read_bloom) ||
			ev->hdr.nnew != 1 || ev->hdr.nmap != ev->hdr.nold || ev->gran_map == NULL ||
			!maps_hold(ev, &absorbed, read_bloom))
		{
			if (old_idx != old_idx_stack)
				pfree(old_idx);
			ok = false;
			break;
		}
		for (uint16 i = 0; i < ev->hdr.nold; i++)
			if (ev->gran_map[i].old_gen != ev->old_parts[i].part_gen ||
				ev->gran_map[i].old_granule != 0 ||
				parts[old_idx[i]].ngranules != ev->gran_map[i].ngranules ||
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

				reloc_apply(&remap, old->hdr.total_granules, &spans, &nspans, &spans_cap, ob, ng, nb);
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
		ok = handoff_split_added(diff, &produced_set, allow_extra, &ex);
		for (uint32 p = 0; p < nparts && ok; p++)
			if (handoff_gen_stale(&retired_set, &produced_set, &added_set, parts[p].part_gen))
				ok = false;
	}

	pfree(by_gen.gen);
	pfree(by_gen.val);
	sift_u64set_free(&produced_set);
	sift_u64set_free(&added_set);
	sift_u64set_free(&retired_set);
	if (spans != NULL)
		pfree(spans);
	if (!ok)
	{
		handoff_extra_free(&ex);
		if (gen_swaps != NULL)
			pfree(gen_swaps);
		pfree(parts);
		if (owners) pfree(owners);
		if (remap != NULL) pfree(remap);
		return false;
	}
	plan->new_parts = parts;
	plan->owners = owners;
	plan->remap = remap;
	handoff_plan_set_common(plan, nparts, total_g, max_gen, remapped, &ex, gen_swaps, ngen_swaps);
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

static int
aff_part_by_pidx(const void *a, const void *b)
{
	const SiftHandoffAffPart *x = a,
			   *y = b;

	return x->pidx < y->pidx ? -1 : x->pidx > y->pidx;
}

static void
append_section_slice(StringInfo dst, const SiftScopeSection *sec, uint64 off, uint64 len)
{
	if (len == 0)
		return;
	enlargeStringInfo(dst, (int) len);
	sift_scope_bytes_read(sec, off, len, dst->data + dst->len);
	dst->len += (int) len;
	dst->data[dst->len] = '\0';
}

static bool
plan_handoff_v3(const SiftScopeMeta *old, const SiftF2PartDiff *diff, const SiftLineageLog *log,
				uint64 read_bloom, bool allow_extra, SiftScopeHandoffPlan *plan)
{
	const uint64 nparts_dir = old->root_v3.npartitions;
	const uint64 nstreams = old->root_v3.nstreams;
	const uint64 runs_off0 = old->root_v3.directory_off + nparts_dir * sizeof(ScopePartitionV3);
	const uint64 streams_off0 = runs_off0 + (uint64) old->hdr.nparts * sizeof(ScopeGenerationRunV3);
	const uint32 nruns_total = old->hdr.nparts;
	SiftHandoffAffPart  *aff = NULL;
	uint32		naff = 0,
				aff_cap = 0,
				naff_runs = 0;
	ScopeGenerationRunV3 *runs = NULL;
	ScopeGenerationRunV3 *emit_runs = NULL;
	uint32	   *emit_cnts = NULL;
	uint32	   *next = NULL;
	uint64		max_gen = old->hdr.max_part_gen;
	uint64		old_aff_live = 0;
	SiftHandoffExtra ex = {0};
	SiftScopeGenSwap *gen_swaps = NULL;
	uint32		ngen_swaps = 0,
				gen_swaps_cap = 0;
	uint64	   *rem_retired = NULL;
	uint32		nrem_retired = 0;
	SiftGenMap	by_gen = {0},
				part_to_aff = {0};
	SiftU64Set	retired_set,
				added_set,
				produced_set,
				consumed_retired;
	bool		ok = true;
	SiftScopeAbsorbed absorbed;

	sift_phase_visit(sift_resource_id(scope_native_v3, plan_handoff_v3_visits, count));
	sift_scope_absorbed_read(&old->absorbed, &absorbed);
	sift_f2s_gen_map_init(&part_to_aff, Max(log->nevents, 4U));
	for (uint32 e = 0; e < log->nevents; e++)
	{
		const uint64 pid = log->events[e].hdr.part_id;
		uint32		dummy;
		uint64		pidx;
		ScopePartitionV3 pdir;

		if (sift_f2s_gen_map_find(&part_to_aff, pid + 1, &dummy) || !sift_v3_part_dir_find_at(old, pid, &pidx, &pdir))
			continue;
		if (naff == aff_cap)
		{
			aff_cap = Max(aff_cap * 2, 8U);
			aff = aff == NULL ? palloc_array(SiftHandoffAffPart, aff_cap) : repalloc_array(aff, SiftHandoffAffPart, aff_cap);
		}
		aff[naff++] = (SiftHandoffAffPart) {
			.part_id = pid,
			.pidx = pidx,
			.pdir = pdir,
			.r0 = (uint32) ((pdir.generation_runs_off - runs_off0) / sizeof(ScopeGenerationRunV3)),
			.rcnt = (uint32) pdir.generation_runs_count
		};
		sift_f2s_gen_map_put(&part_to_aff, pid + 1, naff - 1);
		naff_runs += (uint32) pdir.generation_runs_count;
	}
	/*
	 * Also include any partition that owns a run whose part_gen is in
	 * diff->retired: a compaction can retire runs from a source partition
	 * that is not named by log->events[e].hdr.part_id.
	 */
	if (diff->nretired > 0 && nparts_dir > 0)
	{
		SiftU64Set	ret_gens;
		ScopePartitionV3 pdir;
		ScopeGenerationRunV3 run;

		sift_u64set_init(&ret_gens, Max(diff->nretired, 4U));
		for (uint32 i = 0; i < diff->nretired; i++)
			(void) sift_u64set_add(&ret_gens, diff->retired[i]);
		for (uint64 pidx = 0; pidx < nparts_dir; pidx++)
		{
			uint32		dummy;
			bool		has_ret = false;

			sift_scope_bytes_read(&old->part_dir,
								  old->root_v3.directory_off + pidx * sizeof(pdir),
								  sizeof(pdir), &pdir);
			if (sift_f2s_gen_map_find(&part_to_aff, pdir.partition_id + 1, &dummy))
				continue;
			for (uint64 r = 0; r < pdir.generation_runs_count; r++)
			{
				sift_scope_bytes_read(&old->part_dir,
									  pdir.generation_runs_off + r * sizeof(run),
									  sizeof(run), &run);
				if (run.part_gen != 0 && sift_u64set_has(&ret_gens, run.part_gen))
				{
					has_ret = true;
					break;
				}
			}
			if (!has_ret)
				continue;
			if (naff == aff_cap)
			{
				aff_cap = Max(aff_cap * 2, 8U);
				aff = aff == NULL ? palloc_array(SiftHandoffAffPart, aff_cap) : repalloc_array(aff, SiftHandoffAffPart, aff_cap);
			}
			aff[naff++] = (SiftHandoffAffPart) {
				.part_id = pdir.partition_id,
				.pidx = pidx,
				.pdir = pdir,
				.r0 = (uint32) ((pdir.generation_runs_off - runs_off0) / sizeof(ScopeGenerationRunV3)),
				.rcnt = (uint32) pdir.generation_runs_count
			};
			sift_f2s_gen_map_put(&part_to_aff, pdir.partition_id + 1, naff - 1);
			naff_runs += (uint32) pdir.generation_runs_count;
		}
		sift_u64set_free(&ret_gens);
	}
	if (naff == 0)
	{
#ifdef SIFT_TESTING
		elog(DEBUG1, "scope handoff v3: partitions=" UINT64_FORMAT " affected=0 runs_read=0 ok=0", nparts_dir);
#endif
		pfree(part_to_aff.gen);
		pfree(part_to_aff.val);
		return false;
	}
	qsort(aff, naff, sizeof(*aff), aff_part_by_pidx);
	for (uint32 a = 0; a < naff; a++)
		sift_f2s_gen_map_put(&part_to_aff, aff[a].part_id + 1, a);
	runs = naff_runs ? palloc(sizeof(*runs) * naff_runs) : NULL;
	next = naff_runs ? palloc_array(uint32, naff_runs) : NULL;
	for (uint32 a = 0, off = 0; a < naff; a++)
	{
		aff[a].local_off = off;
		if (aff[a].rcnt > 0)
			sift_scope_bytes_read(&old->part_dir, aff[a].pdir.generation_runs_off,
								  (uint64) aff[a].rcnt * sizeof(*runs), runs + off);
		off += aff[a].rcnt;
	}
	sift_f2s_gen_map_init(&by_gen, naff_runs + log->nevents + 4U);
	for (uint32 r = 0; r < naff_runs; r++)
	{
		uint32		prev;

		if (runs[r].part_gen == 0)
			continue;
		old_aff_live += runs[r].granule_count;
		next[r] = sift_f2s_gen_map_find(&by_gen, runs[r].part_gen, &prev) ? prev : UINT32_MAX;
		sift_f2s_gen_map_put(&by_gen, runs[r].part_gen, r);
	}
	sift_u64set_init(&retired_set, Max(diff->nretired, 4U));
	sift_u64set_init(&added_set, Max(diff->nadded, 4U));
	sift_u64set_init(&produced_set, Max(diff->nadded, 4U));
	sift_u64set_init(&consumed_retired, Max(diff->nretired, 4U));
	for (uint32 i = 0; i < diff->nretired; i++)
		(void) sift_u64set_add(&retired_set, diff->retired[i]);
	for (uint32 i = 0; i < diff->nadded; i++)
		(void) sift_u64set_add(&added_set, diff->added[i].part_gen);

	for (uint32 e = 0; e < log->nevents && ok; e++)
	{
		const SiftLineageEvent *ev = &log->events[e];
		uint32		aidx = naff;
		uint32		r0,
					rcnt;
		bool		any_named = false,
					all_named = true;
		uint32		head = UINT32_MAX;

		if (!sift_f2s_gen_map_find(&part_to_aff, ev->hdr.part_id + 1, &aidx))
			continue;
		r0 = aff[aidx].local_off;
		rcnt = aff[aidx].rcnt;
		for (uint16 i = 0; i < ev->hdr.nold; i++)
		{
			uint32		idx = UINT32_MAX;

			if (sift_f2s_gen_map_find(&by_gen, ev->old_parts[i].part_gen, &idx))
			{
				any_named = true;
				if (runs[idx].part_gen != ev->old_parts[i].part_gen)
					ok = false;
			}
			else
				all_named = false;
		}
		if (!any_named)
			continue;
		if (!ok || !all_named || !event_pure_for_scope(ev, read_bloom) ||
			ev->hdr.nnew != 1 || ev->hdr.nmap != ev->hdr.nold || ev->gran_map == NULL ||
			!maps_hold(ev, &absorbed, read_bloom))
		{
			ok = false;
			break;
		}
		for (uint16 i = 0; i < ev->hdr.nold && ok; i++)
		{
			uint32		count = 0;
			uint32		r;

			if (ev->gran_map[i].old_gen != ev->old_parts[i].part_gen || ev->gran_map[i].old_granule != 0)
			{
				ok = false;
				break;
			}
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
			else if (sift_u64set_has(&retired_set, ev->old_parts[i].part_gen))
				(void) sift_u64set_add(&consumed_retired, ev->old_parts[i].part_gen);
		}
		if (!ok)
			break;
		handoff_note_produced(&by_gen, &max_gen, &produced_set, &gen_swaps, &ngen_swaps, &gen_swaps_cap, ev, head);
	}

	if (ok)
	{
		ok = handoff_split_added(diff, &produced_set, allow_extra, &ex);
		for (uint32 i = 0; i < diff->nretired && ok; i++)
			if (!sift_u64set_has(&consumed_retired, diff->retired[i]))
				ok = false;
		for (uint32 r = 0; r < naff_runs && ok; r++)
			if (handoff_gen_stale(&retired_set, &produced_set, &added_set, runs[r].part_gen))
				ok = false;
	}
	if (ok)
		emit_runs = runs;
	else
	{
		SiftHandoffRemap rm = {0};

		handoff_extra_free(&ex);
		if (gen_swaps != NULL)
			pfree(gen_swaps);
		ok = naff_runs > 0 &&
			sift_f2s_lineage_plan_remap(old, diff, log, aff, naff, naff_runs, runs, &part_to_aff,
										&retired_set, &added_set, read_bloom, &rm);
		if (ok && !allow_extra && (rm.ex.n > 0 || rm.nrem_retired > 0))
		{
			handoff_extra_free(&rm.ex);
			if (rm.gen_swaps != NULL) pfree(rm.gen_swaps);
			if (rm.rem_retired != NULL) pfree(rm.rem_retired);
			if (rm.runs != NULL) pfree(rm.runs);
			if (rm.run_counts != NULL) pfree(rm.run_counts);
			memset(&rm, 0, sizeof(rm));
			ok = false;
		}
		ex = rm.ex;
		gen_swaps = rm.gen_swaps;
		ngen_swaps = rm.ngen_swaps;
		max_gen = rm.max_gen;
		rem_retired = rm.rem_retired;
		nrem_retired = rm.nrem_retired;
		emit_runs = rm.runs;
		emit_cnts = rm.run_counts;
	}
	if (ok)
	{
		uint32		out_aff_r = 0;
		uint64		new_aff_live = 0;
		ScopePartitionV3 *pdirs = nparts_dir ? palloc(sizeof(*pdirs) * nparts_dir) : NULL;
		ScopeRootV3 root = old->root_v3;
		int64		run_delta = 0;
		uint32		prev_run_end = 0;

		for (uint32 a = 0; a < naff; a++)
		{
			aff[a].out_off = out_aff_r;
			v3_coalesce_part_runs(emit_runs, aff[a].local_off, emit_cnts != NULL ? emit_cnts[a] : aff[a].rcnt,
								  &out_aff_r, &new_aff_live);
			aff[a].out_cnt = out_aff_r - aff[a].out_off;
		}
		if (nparts_dir > 0)
			sift_scope_bytes_read(&old->part_dir, old->root_v3.directory_off, nparts_dir * sizeof(*pdirs), pdirs);
		for (uint64 p = 0, ai = 0; p < nparts_dir; p++)
		{
			pdirs[p].generation_runs_off = (uint64) ((int64) pdirs[p].generation_runs_off +
													 run_delta * (int64) sizeof(ScopeGenerationRunV3));
			if (ai < naff && aff[ai].pidx == p)
			{
				pdirs[p].generation_runs_count = aff[ai].out_cnt;
				run_delta += (int64) aff[ai].out_cnt - (int64) aff[ai].rcnt;
				ai++;
			}
		}
		root.owner_gen = max_gen;
		root.live_granules = old->root_v3.live_granules - old_aff_live + new_aff_live;
		root.crc32c = 0;
		initStringInfo(&plan->v3_part_dir);
		appendBinaryStringInfo(&plan->v3_part_dir, (const char *) &root, sizeof(root));
		if (nparts_dir > 0)
			appendBinaryStringInfo(&plan->v3_part_dir, (const char *) pdirs, (int) (nparts_dir * sizeof(*pdirs)));
		for (uint32 a = 0; a < naff; a++)
		{
			if (aff[a].r0 > prev_run_end)
				append_section_slice(&plan->v3_part_dir, &old->part_dir,
									 runs_off0 + (uint64) prev_run_end * sizeof(ScopeGenerationRunV3),
									 (uint64) (aff[a].r0 - prev_run_end) * sizeof(ScopeGenerationRunV3));
			if (aff[a].out_cnt > 0)
				appendBinaryStringInfo(&plan->v3_part_dir, (const char *) (emit_runs + aff[a].out_off),
									   (int) (aff[a].out_cnt * sizeof(*emit_runs)));
			prev_run_end = aff[a].r0 + aff[a].rcnt;
		}
		if (nruns_total > prev_run_end)
			append_section_slice(&plan->v3_part_dir, &old->part_dir,
								 runs_off0 + (uint64) prev_run_end * sizeof(ScopeGenerationRunV3),
								 (uint64) (nruns_total - prev_run_end) * sizeof(ScopeGenerationRunV3));
		if (nstreams > 0)
			append_section_slice(&plan->v3_part_dir, &old->part_dir, streams_off0, nstreams * sizeof(ScopeStreamV3));
		root.crc32c = sift_v3_part_dir_crc(plan->v3_part_dir.data, (uint64) plan->v3_part_dir.len);
		memcpy(plan->v3_part_dir.data, &root, sizeof(root));
		handoff_plan_set_common(plan, (uint32) ((int64) nruns_total + run_delta), old->hdr.total_granules, max_gen,
								false, &ex, gen_swaps, ngen_swaps);
		plan->rem_retired = rem_retired;
		plan->nrem_retired = nrem_retired;
		if (pdirs != NULL)
			pfree(pdirs);
	}
	if (emit_runs != NULL && emit_runs != runs)
		pfree(emit_runs);
	if (emit_cnts != NULL)
		pfree(emit_cnts);
#ifdef SIFT_TESTING
	elog(DEBUG1, "scope handoff v3: partitions=" UINT64_FORMAT " affected=%u runs_read=%u ok=%d",
		 nparts_dir, naff, naff_runs, (int) ok);
#endif
	{
		void	   *ptrs[] = {by_gen.gen, by_gen.val, part_to_aff.gen, part_to_aff.val, aff, runs, next};

		for (int i = 0; i < (int) lengthof(ptrs); i++)
			if (ptrs[i] != NULL)
				pfree(ptrs[i]);
	}
	sift_u64set_free(&consumed_retired);
	sift_u64set_free(&retired_set);
	sift_u64set_free(&added_set);
	sift_u64set_free(&produced_set);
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
		void	   *ptrs[] = {plan->gen_swaps, plan->extra_added, plan->extra_added_bytes, plan->rem_retired,
							  plan->v3_part_dir.data, plan->owners, plan->new_parts, plan->remap};

		for (int i = 0; i < (int) lengthof(ptrs); i++)
			if (ptrs[i] != NULL)
				pfree(ptrs[i]);
	}
	memset(plan, 0, sizeof(*plan));
}

bool
sift_f2s_lineage_plan_handoff(Relation rel, const SiftScopeMeta *old, const SiftF2PartDiff *diff,
							  uint64 read_bloom, bool allow_extra_added, SiftScopeHandoffPlan *plan)
{
	SiftLineageLog log = {0};
	SiftScopePoolBudget *saved_pb = plan->pool_budget;
	bool		ok;

	memset(plan, 0, sizeof(*plan));
	plan->pool_budget = saved_pb;
	if (diff->nretired == 0 || !sift_f2s_lineage_read(rel, &log))
		return false;
	plan->is_v3 = sift_scope_is_native_v3(old);
	sift_phase_visit(sift_resource_id(col_compact_transform_log, plan_handoff_map_visits, count));
	ok = plan->is_v3 ? plan_handoff_v3(old, diff, &log, read_bloom, allow_extra_added, plan) :
		plan_handoff_map(old, diff, &log, read_bloom, allow_extra_added, plan);
	sift_f2s_lineage_free(&log);
	return ok;
}

static SiftScopeWrite
handoff_pool_open(SiftScopePool *pool, bool *has_pool, uint64 limit, SiftScopePoolBudget *pb)
{
	sift_scpool_init(pool, CurrentMemoryContext, limit);
	if (pb != NULL)
		sift_scpool_attach_budget(pool, pb);
	*has_pool = true;
	return (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = pool};
}

bool
sift_f2s_lineage_apply_meta(const SiftScopeMeta *old, SiftScopeHandoffPlan *plan, SiftScopeMeta *out)
{
	if (!plan->is_v3 && plan->any_remapped)
	{
		SiftScopeWrite sw = handoff_pool_open(&plan->remap_pool, &plan->has_remap_pool, sift_f2s_obj_limit(), plan->pool_budget);
		SiftScopeSection remapped_sec;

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
		SiftScopeWrite mpw = handoff_pool_open(&plan->mpost_pool, &plan->has_mpost_pool, SIFT_SCOPE_POOL_INLINE, plan->pool_budget);

		sift_f2s_handoff_rewrite_mpost(&mpw, old, plan);
		out->member_postings = sift_scpool_section(&plan->mpost_pool);
	}
	if (old->ent_route.len > 0)
	{
		SiftScopeWrite erw = handoff_pool_open(&plan->ent_route_pool, &plan->has_ent_route_pool, SIFT_SCOPE_POOL_INLINE, plan->pool_budget);

		sift_f2s_handoff_rewrite_ent_route(&erw, &old->ent_route, plan);
		out->ent_route = sift_scpool_section(&plan->ent_route_pool);
	}
	return true;
}

bool
sift_f2s_lineage_compose_handoff(Relation rel, const SiftScopeMeta *old, SiftF2PartDiff *diff,
								 uint64 read_bloom, SiftScopeHandoffPlan *plan, SiftScopeMeta *handed_off)
{
	if (!sift_f2s_lineage_plan_handoff(rel, old, diff, read_bloom, true, plan))
		return false;
	if (!sift_f2s_lineage_apply_meta(old, plan, handed_off))
	{
		sift_f2s_lineage_plan_free(plan);
		return false;
	}
	diff->retired = plan->rem_retired;
	diff->nretired = plan->nrem_retired;
	diff->added = plan->extra_added;
	diff->added_bytes = plan->extra_added_bytes;
	diff->nadded = plan->nextra_added;
	diff->min_added = plan->min_extra_added;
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
							 uint64 read_bloom, SiftManifestScopeRef *ref, SiftPartDesc *summary)
{
	SiftScopeHandoffPlan plan;
	SiftScopeMetaHeader new_hdr;
	bool		need_rewrite;
	ScopeObjectOutput out;
	SiftScopeWrite sw;
	bool	   *chunk_dirty = NULL;
	const uint64 started = sift_maint_step_bytes();

	if (!sift_f2s_lineage_plan_handoff(rel, old, diff, read_bloom, false, &plan))
		return false;
	if (!sift_f2s_reserve_publication(storage, started))
	{
		*ref = (SiftManifestScopeRef) {0};
		sift_f2s_lineage_plan_free(&plan);
		return true;
	}

	SiftScopeRefreshBudget rbudget;

	sift_f2s_refresh_budget_prepare(&rbudget, CurrentMemoryContext,
									sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1));
	sift_f2s_refresh_budget_attach(&rbudget, &out);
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
