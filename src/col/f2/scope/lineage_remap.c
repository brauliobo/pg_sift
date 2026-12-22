/*
 * col/f2/scope/lineage_remap.c - splits affected generation runs at exact granule-map boundaries and remaps unchanged granules for handoff.
 */
#include "postgres.h"

#include "col/f2/cube/absorbed.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/scope/lineage.h"
#include "core/u64set.h"
#include "core/bounds.h"

typedef struct TrackRunV3
{
	uint64		local_base;
	uint64		part_gen;
	uint32		physical_first;
	uint32		granule_count;
	uint64		orig_gen;
	uint32		orig_phys;
} TrackRunV3;

typedef struct CoveredSpanV3
{
	uint64		part_gen;
	uint32		phys_first;
	uint32		count;
} CoveredSpanV3;

typedef struct EventGranMap
{
	uint32		ev_idx;
	SiftLineageGranMap gm;
} EventGranMap;

static int
ev_gm_by_old_cmp(const void *a, const void *b)
{
	const EventGranMap *x = a,
			   *y = b;

	if (x->ev_idx != y->ev_idx)
		return x->ev_idx < y->ev_idx ? -1 : 1;
	if (x->gm.old_gen != y->gm.old_gen)
		return x->gm.old_gen < y->gm.old_gen ? -1 : 1;
	return x->gm.old_granule < y->gm.old_granule ? -1 : x->gm.old_granule > y->gm.old_granule;
}

static int
ev_gm_by_new_cmp(const void *a, const void *b)
{
	const EventGranMap *x = a,
			   *y = b;

	if (x->ev_idx != y->ev_idx)
		return x->ev_idx < y->ev_idx ? -1 : 1;
	if (x->gm.new_gen != y->gm.new_gen)
		return x->gm.new_gen < y->gm.new_gen ? -1 : 1;
	return x->gm.new_granule < y->gm.new_granule ? -1 : x->gm.new_granule > y->gm.new_granule;
}

static int
cov_span_cmp(const void *a, const void *b)
{
	const CoveredSpanV3 *x = a,
			   *y = b;

	if (x->part_gen != y->part_gen)
		return x->part_gen < y->part_gen ? -1 : 1;
	return x->phys_first < y->phys_first ? -1 : x->phys_first > y->phys_first;
}

static int
gen_swap_cmp(const void *a, const void *b)
{
	const SiftScopeGenSwap *x = a,
			   *y = b;

	if (x->old_gen != y->old_gen)
		return x->old_gen < y->old_gen ? -1 : 1;
	return x->new_gen < y->new_gen ? -1 : x->new_gen > y->new_gen;
}

static uint32
find_first_gm(const EventGranMap *gms, uint32 nm, uint64 old_gen, uint32 cur)
{
	uint32		lo = 0,
				hi = nm;

	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;
		const SiftLineageGranMap *gm = &gms[mid].gm;

		if (gm->old_gen < old_gen || (gm->old_gen == old_gen && gm->old_granule + gm->ngranules <= cur))
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

#define TRACK_PUSH(arr, n, cap, tr) do { \
	if ((n) == (cap)) { \
		(cap) = Max((cap) * 2, 16U); \
		(arr) = (arr) == NULL ? palloc_array(TrackRunV3, (cap)) : repalloc_array((arr), TrackRunV3, (cap)); \
	} \
	(arr)[(n)++] = (tr); \
} while (0)

#define EXTRA_PUSH(parts, bytes, n, cap, np, nb, want_bytes) do { \
	if ((n) == (cap)) { \
		(cap) = Max((cap) * 2, 16U); \
		(parts) = (parts) == NULL ? palloc_array(SiftScopeNewPart, (cap)) : repalloc_array((parts), SiftScopeNewPart, (cap)); \
		if (want_bytes) \
			(bytes) = (bytes) == NULL ? palloc_array(uint64, (cap)) : repalloc_array((bytes), uint64, (cap)); \
	} \
	(parts)[(n)] = (np); \
	if (want_bytes) \
		(bytes)[(n)] = (nb); \
	(n)++; \
} while (0)

/*
 * A map the summary can follow: the old granules were copied and the summary leaves none of their rows out, or the compaction dropped the
 * dead rows of the old part and the summary already leaves out every one of them; and the column deltas the compaction folded into the new
 * granules are those the summary counts
 */
bool
sift_f2s_lineage_map_holds(const SiftLineageEvent *ev, const SiftLineageGranMap *gm,
						   const SiftScopeAbsorbed *absorbed, uint64 read_bloom)
{
	const bool	delta_irrel = (ev->hdr.flags & SIFT_LINEAGE_F_FOLDED_DELTA) != 0 &&
		ev->has_folded_bloom && read_bloom != 0 &&
		(ev->folded_att_bloom & read_bloom) == 0;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, f2s_lineage_map_holds_visits, count));
	for (uint16 j = 0; j < ev->hdr.nold; j++)
		if (ev->old_parts[j].part_gen == gm->old_gen)
		{
			const uint64 fold_digest = delta_irrel ? 0 : (ev->old_fold != NULL ? ev->old_fold[j] : 0);

			return fold_digest == sift_scope_absorbed_digest_of(absorbed, gm->old_gen) &&
				((gm->flags & SIFT_LINEAGE_GMAP_EXCISED) ?
				 ev->old_parts[j].ndead == sift_scope_absorbed_span_rows(absorbed, gm->old_gen, 0, UINT32_MAX) :
				 sift_scope_absorbed_span_rows(absorbed, gm->old_gen, gm->old_granule, gm->ngranules) == 0);
		}
	return false;
}

bool
sift_f2s_lineage_plan_remap(const SiftScopeMeta *old, const SiftF2PartDiff *diff, const SiftLineageLog *log,
							SiftHandoffAffPart *aff, uint32 naff, uint32 naff_runs, ScopeGenerationRunV3 *runs,
							const SiftGenMap *part_to_aff, const SiftU64Set *retired_set, const SiftU64Set *added_set,
							uint64 read_bloom, SiftHandoffRemap *out)
{
	TrackRunV3 **ptruns = palloc0_array(TrackRunV3 *, naff);
	uint32	   *pntruns = palloc0_array(uint32, naff);
	uint32	   *pcap = palloc0_array(uint32, naff);
	uint32	   *ev_aidx = log->nevents ? palloc_array(uint32, log->nevents) : NULL;
	uint32	   *ev_off = log->nevents ? palloc0_array(uint32, log->nevents) : NULL;
	uint32	   *ev_cnt = log->nevents ? palloc0_array(uint32, log->nevents) : NULL;
	EventGranMap *by_old = NULL;
	uint32		total_gm = 0;
	CoveredSpanV3 *cov = NULL;
	uint32		ncov = 0,
				cov_cap = 0;
	SiftU64Set	aff_orig_gens,
				still_retired;
	uint64		nremapped_g = 0;
	SiftScopeNewPart *mand_parts = NULL,
			   *opt_parts = NULL;
	uint64	   *mand_bytes = NULL,
			   *opt_bytes = NULL;
	uint32		nmand = 0,
				mand_cap = 0,
				nopt = 0,
				opt_cap = 0,
				nprod = 0;
	SiftHandoffExtra ex = {0};
	SiftScopeGenSwap *gen_swaps = NULL;
	uint32		ngen_swaps = 0,
				gen_swaps_cap = 0;
	uint64		max_gen = old->hdr.max_part_gen;
	uint64	   *rem_retired = NULL;
	uint32		nrem_retired = 0;
	ScopeGenerationRunV3 *emit_runs = NULL;
	SiftScopeAbsorbed absorbed;
	uint32	   *emit_cnts = NULL;
	bool		ok = true;

	sift_phase_visit(sift_resource_id(scope_refresh_absorb, f2s_lineage_plan_remap_visits, count));
	sift_scope_absorbed_read(&old->absorbed, &absorbed);
	sift_u64set_init(&aff_orig_gens, Max(naff_runs, 4U));
	sift_u64set_init(&still_retired, Max(diff->nretired, 4U));
	for (uint32 a = 0; a < naff; a++)
	{
		if (aff[a].rcnt > 0)
			sift_scope_bytes_read(&old->part_dir, aff[a].pdir.generation_runs_off,
								  (uint64) aff[a].rcnt * sizeof(*runs), runs + aff[a].local_off);
		pcap[a] = Max(aff[a].rcnt, 4U);
		ptruns[a] = palloc_array(TrackRunV3, pcap[a]);
		for (uint32 r = 0; r < aff[a].rcnt; r++)
		{
			const ScopeGenerationRunV3 *sr = &runs[aff[a].local_off + r];

			ptruns[a][pntruns[a]++] = (TrackRunV3) {
				.local_base = sr->local_base,
				.part_gen = sr->part_gen,
				.physical_first = sr->physical_first,
				.granule_count = sr->granule_count,
				.orig_gen = sr->part_gen,
				.orig_phys = sr->physical_first
			};
			if (sr->part_gen != 0)
				(void) sift_u64set_add(&aff_orig_gens, sr->part_gen);
		}
	}

	/* Collect, sort once and validate all eligible events' granule maps up front. */
	for (uint32 e = 0; e < log->nevents; e++)
	{
		const SiftLineageEvent *ev = &log->events[e];
		const bool	is_full_pure = (ev->hdr.flags & (SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP)) ==
			(SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP);
		const bool	is_partial_pure = (ev->hdr.flags & SIFT_LINEAGE_F_PARTIAL_MAP) != 0;
		const uint32 nm = ev->hdr.nmap;
		uint32		aidx = naff;
		bool		ev_valid = nm > 0 && ev->gran_map != NULL;

		ev_aidx[e] = naff;
		if (!(is_full_pure || is_partial_pure) || !ev_valid ||
			!sift_f2s_gen_map_find(part_to_aff, ev->hdr.part_id + 1, &aidx))
			continue;
		for (uint32 i = 0; i < nm && ev_valid; i++)
		{
			const SiftLineageGranMap *gm = &ev->gran_map[i];

			if (gm->ngranules == 0 || gm->old_gen == 0 || gm->new_gen == 0 ||
				(uint64) gm->old_granule + gm->ngranules > UINT32_MAX ||
				(uint64) gm->new_granule + gm->ngranules > UINT32_MAX)
				ev_valid = false;
		}
		if (!ev_valid)
			continue;
		for (uint32 i = 0; i < nm; i++)
			ev_cnt[e] += sift_f2s_lineage_map_holds(ev, &ev->gran_map[i], &absorbed, read_bloom);
		ev_aidx[e] = ev_cnt[e] > 0 ? aidx : naff;
		ev_off[e] = total_gm;
		total_gm += ev_cnt[e];
	}
	if (total_gm > 0)
	{
		EventGranMap *by_new = palloc_array(EventGranMap, total_gm);

		by_old = palloc_array(EventGranMap, total_gm);
		for (uint32 e = 0, pos = 0; e < log->nevents; e++)
		{
			const SiftLineageEvent *ev = &log->events[e];

			if (ev_aidx[e] >= naff)
				continue;
			for (uint32 i = 0; i < ev->hdr.nmap; i++)
				if (sift_f2s_lineage_map_holds(ev, &ev->gran_map[i], &absorbed, read_bloom))
				{
					by_old[pos] = (EventGranMap) {.ev_idx = e, .gm = ev->gran_map[i]};
					by_new[pos] = by_old[pos];
					pos++;
				}
		}
		if (total_gm > 1)
		{
			qsort(by_old, total_gm, sizeof(*by_old), ev_gm_by_old_cmp);
			qsort(by_new, total_gm, sizeof(*by_new), ev_gm_by_new_cmp);
			for (uint32 i = 1; i < total_gm; i++)
			{
				if (by_old[i].ev_idx == by_old[i - 1].ev_idx &&
					by_old[i].gm.old_gen == by_old[i - 1].gm.old_gen &&
					by_old[i].gm.old_granule < by_old[i - 1].gm.old_granule + by_old[i - 1].gm.ngranules)
					ev_aidx[by_old[i].ev_idx] = naff;
				if (by_new[i].ev_idx == by_new[i - 1].ev_idx &&
					by_new[i].gm.new_gen == by_new[i - 1].gm.new_gen &&
					by_new[i].gm.new_granule < by_new[i - 1].gm.new_granule + by_new[i - 1].gm.ngranules)
					ev_aidx[by_new[i].ev_idx] = naff;
			}
		}
		pfree(by_new);
	}

	for (uint32 e = 0; e < log->nevents; e++)
	{
		const uint32 aidx = ev_aidx[e];
		const EventGranMap *gms;
		uint32		nm;
		TrackRunV3 *next_tr = NULL;
		uint32		nnext = 0,
					next_cap = 0;
		bool		any_match = false;

		if (aidx >= naff)
			continue;
		gms = by_old + ev_off[e];
		nm = ev_cnt[e];
		for (uint32 r = 0; r < pntruns[aidx] && !any_match; r++)
		{
			const uint64 pg = ptruns[aidx][r].part_gen;
			uint32		m;

			if (pg == 0)
				continue;
			m = find_first_gm(gms, nm, pg, 0);
			if (m < nm && gms[m].gm.old_gen == pg)
				any_match = true;
		}
		if (!any_match)
			continue;
		for (uint32 r = 0; r < pntruns[aidx]; r++)
		{
			const TrackRunV3 tr = ptruns[aidx][r];
			uint32		cur = tr.physical_first;
			const uint32 end = tr.physical_first + tr.granule_count;
			uint32		m;

			if (tr.part_gen == 0)
			{
				TRACK_PUSH(next_tr, nnext, next_cap, tr);
				continue;
			}
			for (m = find_first_gm(gms, nm, tr.part_gen, cur); m < nm && cur < end; m++)
			{
				const SiftLineageGranMap *gm = &gms[m].gm;
				uint32		lo,
							hi;

				if (gm->old_gen != tr.part_gen || gm->old_granule >= end)
					break;
				lo = Max(cur, gm->old_granule);
				hi = Min(end, gm->old_granule + gm->ngranules);
				if (lo > cur)
					TRACK_PUSH(next_tr, nnext, next_cap, ((TrackRunV3) {
						.local_base = tr.local_base + (cur - tr.physical_first),
						.part_gen = tr.part_gen,
						.physical_first = cur,
						.granule_count = lo - cur,
						.orig_gen = tr.orig_gen,
						.orig_phys = tr.orig_phys + (cur - tr.physical_first)
					}));
				TRACK_PUSH(next_tr, nnext, next_cap, ((TrackRunV3) {
					.local_base = tr.local_base + (lo - tr.physical_first),
					.part_gen = gm->new_gen,
					.physical_first = gm->new_granule + (lo - gm->old_granule),
					.granule_count = hi - lo,
					.orig_gen = tr.orig_gen,
					.orig_phys = tr.orig_phys + (lo - tr.physical_first)
				}));
				cur = hi;
			}
			if (cur < end)
				TRACK_PUSH(next_tr, nnext, next_cap, ((TrackRunV3) {
					.local_base = tr.local_base + (cur - tr.physical_first),
					.part_gen = tr.part_gen,
					.physical_first = cur,
					.granule_count = end - cur,
					.orig_gen = tr.orig_gen,
					.orig_phys = tr.orig_phys + (cur - tr.physical_first)
				}));
		}
		pfree(ptruns[aidx]);
		ptruns[aidx] = next_tr;
		pntruns[aidx] = nnext;
		pcap[aidx] = next_cap;
	}
	for (uint32 a = 0; a < naff; a++)
	{
		for (uint32 r = 0; r < pntruns[a]; r++)
		{
			TrackRunV3 *tr = &ptruns[a][r];

			if (tr->part_gen == 0)
				continue;
			if (tr->part_gen != tr->orig_gen)
			{
				if (!sift_u64set_has(added_set, tr->part_gen))
				{
					tr->part_gen = tr->orig_gen;
					tr->physical_first = tr->orig_phys;
				}
				else
				{
					nremapped_g += tr->granule_count;
					if (ngen_swaps == gen_swaps_cap)
					{
						gen_swaps_cap = Max(gen_swaps_cap * 2, 16U);
						gen_swaps = gen_swaps == NULL ? palloc_array(SiftScopeGenSwap, gen_swaps_cap) :
							repalloc_array(gen_swaps, SiftScopeGenSwap, gen_swaps_cap);
					}
					gen_swaps[ngen_swaps++] = (SiftScopeGenSwap) {tr->orig_gen, tr->part_gen};
					if (ncov == cov_cap)
					{
						cov_cap = Max(cov_cap * 2, 16U);
						cov = cov == NULL ? palloc_array(CoveredSpanV3, cov_cap) : repalloc_array(cov, CoveredSpanV3, cov_cap);
					}
					cov[ncov++] = (CoveredSpanV3) {tr->part_gen, tr->physical_first, tr->granule_count};
				}
			}
			if (tr->part_gen != 0 && sift_u64set_has(retired_set, tr->part_gen))
				(void) sift_u64set_add(&still_retired, tr->part_gen);
		}
	}
	if (ngen_swaps > 1)
	{
		uint32		w = 1;

		qsort(gen_swaps, ngen_swaps, sizeof(*gen_swaps), gen_swap_cmp);
		for (uint32 i = 1; i < ngen_swaps; i++)
			if (gen_swaps[i].old_gen != gen_swaps[w - 1].old_gen ||
				gen_swaps[i].new_gen != gen_swaps[w - 1].new_gen)
				gen_swaps[w++] = gen_swaps[i];
		ngen_swaps = w;
	}
	if (nremapped_g == 0)
		ok = false;
	if (ok)
	{
		const bool	want_bytes = diff->added_bytes != NULL;

		if (ncov > 1)
			qsort(cov, ncov, sizeof(*cov), cov_span_cmp);
		for (uint32 i = 0; i < diff->nadded && ok; i++)
		{
			const SiftScopeNewPart np = diff->added[i];
			const uint64 nb = want_bytes ? diff->added_bytes[i] : 0;
			uint32		lo = 0,
						hi = ncov,
						cur = 0;
			bool		any_cov = false,
						any_uncov = false;

			while (lo < hi)
			{
				const uint32 mid = lo + (hi - lo) / 2;

				if (cov[mid].part_gen < np.part_gen)
					lo = mid + 1;
				else
					hi = mid;
			}
			for (uint32 c = lo; c < ncov && cov[c].part_gen == np.part_gen; c++)
			{
				if (cov[c].phys_first < cur || (uint64) cov[c].phys_first + cov[c].count > np.ngranules)
				{
					ok = false;
					break;
				}
				any_cov = true;
				if (cov[c].phys_first > cur)
				{
					const uint32 gap = cov[c].phys_first - cur;
					const uint64 gb = want_bytes ? Max((uint64) BLCKSZ, (nb * gap + np.ngranules - 1) / np.ngranules) : 0;

					EXTRA_PUSH(mand_parts, mand_bytes, nmand, mand_cap,
							   ((SiftScopeNewPart) {np.part_gen, gap, np.part_id, cur}), gb, want_bytes);
					any_uncov = true;
				}
				cur = cov[c].phys_first + cov[c].count;
			}
			if (!ok)
				break;
			if (!any_cov)
				EXTRA_PUSH(opt_parts, opt_bytes, nopt, opt_cap, np, nb, want_bytes);
			else
			{
				nprod++;
				if (cur < np.ngranules)
				{
					const uint32 gap = np.ngranules - cur;
					const uint64 gb = want_bytes ? Max((uint64) BLCKSZ, (nb * gap + np.ngranules - 1) / np.ngranules) : 0;

					EXTRA_PUSH(mand_parts, mand_bytes, nmand, mand_cap,
							   ((SiftScopeNewPart) {np.part_gen, gap, np.part_id, cur}), gb, want_bytes);
					any_uncov = true;
				}
				if (!any_uncov)
					max_gen = Max(max_gen, np.part_gen);
			}
		}
	}
	if (ok)
	{
		uint32		total_tr = 0;

		if (nmand + nopt > 0)
		{
			ex.parts = palloc_array(SiftScopeNewPart, nmand + nopt);
			if (diff->added_bytes != NULL)
				ex.bytes = palloc_array(uint64, nmand + nopt);
			if (nmand > 0)
			{
				memcpy(ex.parts, mand_parts, nmand * sizeof(*ex.parts));
				if (ex.bytes != NULL)
					memcpy(ex.bytes, mand_bytes, nmand * sizeof(*ex.bytes));
			}
			if (nopt > 0)
			{
				memcpy(ex.parts + nmand, opt_parts, nopt * sizeof(*ex.parts));
				if (ex.bytes != NULL)
					memcpy(ex.bytes + nmand, opt_bytes, nopt * sizeof(*ex.bytes));
			}
		}
		ex.n = nmand + nopt;
		ex.min_added = nmand;
		ex.nprod = nprod;
		if (diff->nretired > 0)
		{
			rem_retired = palloc_array(uint64, diff->nretired);
			for (uint32 i = 0; i < diff->nretired; i++)
				if (!sift_u64set_has(&aff_orig_gens, diff->retired[i]) ||
					sift_u64set_has(&still_retired, diff->retired[i]))
					rem_retired[nrem_retired++] = diff->retired[i];
			if (nrem_retired == 0)
			{
				pfree(rem_retired);
				rem_retired = NULL;
			}
		}
		for (uint32 a = 0; a < naff; a++)
			total_tr += pntruns[a];
		emit_runs = total_tr ? palloc(sizeof(*emit_runs) * total_tr) : NULL;
		emit_cnts = pntruns;
		pntruns = NULL;
		for (uint32 a = 0, off = 0; a < naff; a++)
		{
			aff[a].local_off = off;
			for (uint32 r = 0; r < emit_cnts[a]; r++)
				emit_runs[off++] = (ScopeGenerationRunV3) {
					.local_base = ptruns[a][r].local_base,
					.part_gen = ptruns[a][r].part_gen,
					.physical_first = ptruns[a][r].physical_first,
					.granule_count = ptruns[a][r].granule_count
				};
		}
	}
	else if (gen_swaps != NULL)
	{
		pfree(gen_swaps);
		gen_swaps = NULL;
	}
	for (uint32 a = 0; a < naff; a++)
		if (ptruns[a] != NULL)
			pfree(ptruns[a]);
	pfree(ptruns);
	if (pntruns != NULL) pfree(pntruns);
	pfree(pcap);
	if (ev_aidx != NULL) pfree(ev_aidx);
	if (ev_off != NULL) pfree(ev_off);
	if (ev_cnt != NULL) pfree(ev_cnt);
	if (by_old != NULL) pfree(by_old);
	if (cov != NULL) pfree(cov);
	if (mand_parts != NULL) pfree(mand_parts);
	if (mand_bytes != NULL) pfree(mand_bytes);
	if (opt_parts != NULL) pfree(opt_parts);
	if (opt_bytes != NULL) pfree(opt_bytes);
	sift_u64set_free(&aff_orig_gens);
	sift_u64set_free(&still_retired);
	if (ok)
		*out = (SiftHandoffRemap) {ex, gen_swaps, ngen_swaps, max_gen, rem_retired, nrem_retired, emit_runs, emit_cnts};
	return ok;
}
