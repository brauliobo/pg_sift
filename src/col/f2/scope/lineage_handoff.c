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

#define LINEAGE_COPY_CHUNK		32768

/* ---- Metadata-only compaction handoff (zero fact decodes) ---- */

static void
copy_section_stream(SiftScopeWrite *out, const SiftScopeSection *src, uint64 off, uint64 len)
{
	char		buf[LINEAGE_COPY_CHUNK];

	while (len > 0)
	{
		uint64		take = Min(len, sizeof(buf));

		sift_scope_bytes_read(src, off, take, buf);
		sift_scope_write(out, buf, take);
		off += take;
		len -= take;
	}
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
		sift_f2s_gen_map_put(&by_gen, ev->new_parts[0].part_gen, contiguous ? (uint32) old_idx[0] : nparts - 1);
		if (old_idx != old_idx_stack)
			pfree(old_idx);
		max_gen = Max(max_gen, ev->new_parts[0].part_gen);
		(void) sift_u64set_add(&produced_set, ev->new_parts[0].part_gen);
	}

	/* Verify every retired part was replaced and every surviving produced part is live in diff->added. */
	if (ok)
	{
		ok = handoff_split_added(diff, &produced_set, allow_extra, &extra, &nextra, &nprod);
		for (uint32 p = 0; p < nparts && ok; p++)
			if (parts[p].part_gen != 0 &&
				(sift_u64set_has(&retired_set, parts[p].part_gen) ||
				 (sift_u64set_has(&produced_set, parts[p].part_gen) && !sift_u64set_has(&added_set, parts[p].part_gen))))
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
		pfree(parts);
		if (owners) pfree(owners);
		pfree(remap);
		return false;
	}
	plan->new_parts = parts;
	plan->owners = owners;
	plan->new_nparts = nparts;
	plan->new_total_g = total_g;
	plan->new_max_gen = max_gen;
	plan->remap = remap;
	plan->any_remapped = remapped;
	plan->extra_added = extra;
	plan->nextra_added = nextra;
	plan->nproduced_added = nprod;
	return true;
}

static void
rewrite_l0_section(SiftScopeWrite *out, const SiftScopeMeta *old, const uint32 *remap)
{
	const uint64 pool_len = old->slices_off;
	const uint32 nslices = old->hdr.nl0_slices;
	const bool	l0_off64 = (old->hdr.flags & SIFT_SMETA_L0_OFF64) != 0;
	uint64		tail_off = old->slices_off + (uint64) nslices * sizeof(SiftScopeL0SliceEntry);

	if (pool_len > 0)
		copy_section_stream(out, &old->l0, 0, pool_len);
	for (uint32 i = 0; i < nslices; i++)
	{
		SiftScopeL0SliceEntry e;

		sift_scope_bytes_read(&old->l0, old->slices_off + (uint64) i * sizeof(e), sizeof(e), &e);
		e.global_granule_idx = remap[e.global_granule_idx];
		sift_scope_write(out, &e, sizeof(e));
	}
	if (tail_off < old->l0.len)
		copy_section_stream(out, &old->l0, tail_off, old->l0.len - tail_off);
	(void) l0_off64;
}

static void
rewrite_l1_section(SiftScopeWrite *out, uint64 l1_start, const SiftScopeMeta *old,
				   const uint32 *remap, bool *l1_off64_out)
{
	const uint32 nnodes = old->hdr.nl1_nodes;
	/* check-memory: allow bounded by existing summary L1 node count */
	SiftScopeL1Node *descs = palloc(sizeof(*descs) * Max(nnodes, 1));
	/* check-memory: allow bounded by existing summary L1 node count */
	uint32	   *l1_hi = palloc(sizeof(*l1_hi) * Max(nnodes, 1));
	bool		l1_off64 = false;
	StringInfoData blk;
	uint64		pool;

	initStringInfo(&blk);
	for (uint32 i = 0; i < nnodes; i++)
	{
		SiftScopeL1Node nd = {0};
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
		const uint64 src_lo = sift_scope_l1_base(old, sift_scope_node_at(old, i, &nd));
		const uint32 old_base = (nd.flags & SIFT_L1_REL_OFF) != 0 ? 0 : nd.ref_off;
		const uint32 cbase = (nd.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0 ? 0 : old_base;
		const uint64 bend = sift_block_end(&nd);
		const uint32 src_len = (uint32) (bend - old_base);
		const uint32 old_ref_len = nd.ref_len;
		int64		shift;
		uint64		at;

		sift_scope_node_refs(old, &nd, refs);
		for (uint32 q = 0; q < nd.nrefs; q++)
			refs[q].global_granule_idx = remap[refs[q].global_granule_idx];

		resetStringInfo(&blk);
		sift_put_refs(&blk, refs, nd.nrefs);
		if (src_len > old_ref_len)
			sift_scope_bytes_append(&blk, &old->l1, src_lo + old_ref_len, src_len - old_ref_len);
		shift = (int64) blk.len - (int64) src_len;
		nd.ref_len = (uint32) (blk.len - (src_len - old_ref_len));
		if (nd.bloom_len > 0)
			nd.bloom_off = sift_scope_shift_u32(nd.bloom_off - old_base, shift, "scope level-1 bloom");
		nd.all_cube_off = sift_scope_shift_u32(nd.all_cube_off - old_base, shift, "scope level-1 cube");
		if (nd.nmonths > 0)
		{
			nd.month_dir_off = sift_scope_shift_u32(nd.month_dir_off - old_base, shift, "scope level-1 month directory");
			for (uint32 m = 0; m < nd.nmonths; m++)
			{
				SiftScopeMonthCell c;
				char	   *atp = blk.data + nd.month_dir_off + (Size) m * sizeof(c);

				memcpy(&c, atp, sizeof(c));
				c.cube_off = sift_scope_shift_u32(c.cube_off - cbase, shift, "scope level-1 month cube");
				memcpy(atp, &c, sizeof(c));
			}
		}
		if (nd.day_len > 0)
			nd.day_off = sift_scope_shift_u32(nd.day_off - old_base, shift, "scope level-1 days");
		if (nd.excl_len > 0)
			nd.excl_off = sift_scope_shift_u32(nd.excl_off - old_base, shift, "scope level-1 excl");

		sift_scope_write_pad(out);
		at = out->len - l1_start;
		sift_scope_write(out, blk.data, blk.len);
		if (at + (uint64) blk.len <= UINT32_MAX)
		{
			nd.flags = (nd.flags & ~SIFT_L1_REL_OFF) | SIFT_L1_CELL_REL;
			nd.ref_off = (uint32) at;
			if (nd.bloom_len > 0)
				nd.bloom_off = (uint32) (at + nd.bloom_off);
			nd.all_cube_off = (uint32) (at + nd.all_cube_off);
			if (nd.nmonths > 0)
				nd.month_dir_off = (uint32) (at + nd.month_dir_off);
			if (nd.day_len > 0)
				nd.day_off = (uint32) (at + nd.day_off);
			if (nd.excl_len > 0)
				nd.excl_off = (uint32) (at + nd.excl_off);
			l1_hi[i] = 0;
		}
		else
		{
			nd.flags |= SIFT_L1_REL_OFF | SIFT_L1_CELL_REL;
			nd.ref_off = (uint32) at;
			l1_hi[i] = (uint32) (at >> 32);
			l1_off64 = true;
		}
		descs[i] = nd;
	}
	pfree(blk.data);
	pool = out->len - l1_start;
	sift_scope_write_pad(out);
	if (nnodes > 0)
		sift_scope_write(out, descs, (uint64) nnodes * sizeof(*descs));
	if (l1_off64 && nnodes > 0)
		sift_scope_write(out, l1_hi, (uint64) nnodes * sizeof(*l1_hi));
	{
		uint32		f[2] = {nnodes, l1_off64 ? SIFT_SEC_FOOTER_OFF64 : 0};

		sift_scope_write(out, f, sizeof(f));
		sift_scope_write(out, &pool, sizeof(pool));
	}
	pfree(descs);
	pfree(l1_hi);
	*l1_off64_out = l1_off64;
}

static uint32
rewrite_topk_section(SiftScopeWrite *out, const SiftScopeMeta *old, const uint32 *remap,
					 bool wide, SiftScopeL2Root *roots)
{
	const uint32 nkeys = old->hdr.nkeys;
	const uint32 nrings = sift_hdr_rings(&old->hdr);
	/* check-memory: allow bounded by existing summary key count */
	SiftKeyRec *recs = palloc0(Max(nkeys, 1U) * sizeof(*recs));
	StringInfoData ring_buf;
	uint32		flags;

	SIFT_DISJOINT_WALK(rings, (uint64) nkeys * nrings);

	initStringInfo(&ring_buf);
	for (uint32 k = 0; k < nkeys; k++)
	{
		recs[k].root = roots[k];
		recs[k].topk_wide = wide;
		if (!(roots[k].flags & SIFT_L2_HAS_TOPK))
			continue;
		resetStringInfo(&ring_buf);
		for (uint32 r = 0; r < nrings; r++)
		{
			SIFT_WALK_STEP(rings);
			SiftScopeNewest e[SIFT_SCOPE_TOPK_CAP];
			SiftTopKHeap h = {.n = sift_scope_topk_get_ring(old, &roots[k], r, e), .e = e};

			for (uint32 j = 0; j < h.n; j++)
				h.e[j].gidx = remap[h.e[j].gidx];
			(void) sift_topk_write(&h, wide, &ring_buf);
		}
		if (ring_buf.len > 0)
			recs[k].topk = memcpy(palloc(ring_buf.len), ring_buf.data, ring_buf.len);
	}
	pfree(ring_buf.data);
	flags = sift_scope_topk_write(out, recs, nkeys, nrings, wide);
	for (uint32 k = 0; k < nkeys; k++)
	{
		roots[k].topk_off = recs[k].root.topk_off;
		roots[k].reserved0 = recs[k].root.reserved0;
		if (recs[k].topk != NULL)
			pfree((void *) recs[k].topk);
	}
	pfree(recs);
	return flags;
}

static uint64
handoff_begin_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint16 tag)
{
	sift_scope_write_pad(out);
	dir[*nsec] = (SiftScopeSecEntry) {.tag = tag, .off = out->len};
	return out->len;
}

static void
handoff_end_section(SiftScopeWrite *out, SiftScopeSecEntry *dir, uint32 *nsec, uint64 start)
{
	dir[*nsec].len = out->len - start;
	(*nsec)++;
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
		sift_f2s_gen_map_put(&by_gen, ev->new_parts[0].part_gen, head);
		max_gen = Max(max_gen, ev->new_parts[0].part_gen);
		(void) sift_u64set_add(&produced_set, ev->new_parts[0].part_gen);
	}

	if (ok)
	{
		ok = handoff_split_added(diff, &produced_set, allow_extra, &extra, &nextra, &nprod);
		for (uint32 r = 0; r < nruns && ok; r++)
			if (runs[r].part_gen != 0 &&
				(sift_u64set_has(&retired_set, runs[r].part_gen) ||
				 (sift_u64set_has(&produced_set, runs[r].part_gen) && !sift_u64set_has(&added_set, runs[r].part_gen))))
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
		plan->new_nparts = out_r;
		plan->new_total_g = old->hdr.total_granules;
		plan->new_max_gen = max_gen;
		plan->any_remapped = false;
		plan->extra_added = extra;
		plan->nextra_added = nextra;
		plan->nproduced_added = nprod;
	}
	else if (extra != NULL)
		pfree(extra);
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
	if (plan->extra_added != NULL)
		pfree(plan->extra_added);
	if (plan->v3_part_dir.data != NULL)
		pfree(plan->v3_part_dir.data);
	if (plan->owners != NULL)
		pfree(plan->owners);
	if (plan->new_parts != NULL)
		pfree(plan->new_parts);
	if (plan->remap != NULL)
		pfree(plan->remap);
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
	/* Bail out to standard refresh if ENT_ROUTE has per-part routing (clustered PP). */
	if (old->ent_route.len >= sizeof(SiftEntRouteHeader))
	{
		SiftEntRouteHeader erh;

		sift_scope_bytes_read(&old->ent_route, 0, sizeof(erh), &erh);
		if (erh.flags & SIFT_ENT_ROUTE_HAS_PARTS)
		{
			sift_f2s_lineage_free(&log);
			return false;
		}
	}
	plan->is_v3 = sift_scope_is_native_v3(old);
	sift_phase_visit(sift_resource_id(col_compact_transform_log, plan_handoff_map_visits, count));
	ok = plan->is_v3 ? plan_handoff_v3(old, diff, &log, allow_extra_added, plan) :
		plan_handoff_map(old, diff, &log, allow_extra_added, plan);
	sift_f2s_lineage_free(&log);
	return ok;
}

bool
sift_f2s_lineage_apply_meta(const SiftScopeMeta *old, const SiftScopeHandoffPlan *plan, SiftScopeMeta *out)
{
	if (!plan->is_v3 && plan->any_remapped)
		return false;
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
	SiftScopeSection whole;
	SiftScopeTrailer tr;
	SiftScopeSecEntry in_dir[SIFT_SCOPE_SECTIONS_CAP];
	SiftScopeSecEntry out_dir[SIFT_SCOPE_SECTIONS_CAP];
	uint32		out_nsec = 0;
	SiftScopeMetaHeader new_hdr;
	bool		wide_old,
				wide_new,
				need_rewrite;
	bool		l1_off64 = (old->hdr.flags & SIFT_SMETA_L1_OFF64) != 0;
	SiftScopeL2Root *roots = NULL;
	ScopeObjectOutput out;
	SiftScopeWrite sw;
	bool	   *chunk_dirty = NULL;
	const uint64 started = sift_maint_step_bytes();

	if (!sift_f2s_lineage_plan_handoff(rel, old, diff, false, &plan))
		return false;

	whole = old->l0;
	whole.p = old->l0.p != NULL ? old->l0.p - old->l0.off : NULL;
	whole.off = 0;
	whole.len = old->len;
	sift_scope_bytes_read(&whole, whole.len - sizeof(tr), sizeof(tr), &tr);
	sift_scope_bytes_read(&whole, tr.dir_off, tr.nsec * sizeof(in_dir[0]), in_dir);

	new_hdr = old->hdr;
	new_hdr.nparts = plan.new_nparts;
	new_hdr.total_granules = plan.new_total_g;
	new_hdr.max_part_gen = plan.new_max_gen;
	if (summary != NULL)
		new_hdr.meta_epoch = old->hdr.meta_epoch != 0 ? old->hdr.meta_epoch : summary->part_gen;
	wide_old = (old->hdr.flags & SIFT_SMETA_TOPK_WIDE) != 0;
	wide_new = plan.new_total_g > SIFT_TOPK_COMPACT_GRANS;
	if (wide_new)
		new_hdr.flags |= SIFT_SMETA_TOPK_WIDE;
	else
		new_hdr.flags &= ~SIFT_SMETA_TOPK_WIDE;
	need_rewrite = plan.any_remapped || wide_old != wide_new;

	if (need_rewrite && old->hdr.nkeys > 0)
	{
		/* check-memory: allow bounded by existing summary key count */
		roots = palloc((Size) old->hdr.nkeys * sizeof(*roots));
		sift_scope_bytes_read(&old->l2, old->roots_off, (uint64) old->hdr.nkeys * sizeof(*roots), roots);
	}

	sift_f2s_obj_init(&out, sift_f2s_obj_limit());
	out.pool.borrow_source = old->chunk_reader;
	sw = (SiftScopeWrite) {
		.append = sift_scpool_write_cb,
		.arg = &out.pool,
		.borrow = sift_scpool_borrow,
		.borrow_source = old->chunk_reader
	};

	for (uint32 i = 0; i < tr.nsec; i++)
	{
		const SiftScopeSecEntry *se = &in_dir[i];
		uint64		s = handoff_begin_section(&sw, out_dir, &out_nsec, se->tag);

		out_dir[out_nsec].flags = se->flags;
		if (se->tag == SEC_SCOPE_HDR)
		{
			if (l1_off64)
				new_hdr.flags |= SIFT_SMETA_L1_OFF64;
			else
				new_hdr.flags &= ~SIFT_SMETA_L1_OFF64;
			sift_scope_write(&sw, &new_hdr, sizeof(new_hdr));
			if (!plan.is_v3 && plan.new_nparts > 0)
				sift_scope_write(&sw, plan.new_parts, (uint64) plan.new_nparts * sizeof(*plan.new_parts));
		}
		else if (plan.is_v3 && se->tag == SEC_SCOPE_PART_DIR)
			sift_scope_write(&sw, plan.v3_part_dir.data, (uint64) plan.v3_part_dir.len);
		else if (se->tag == SEC_SCOPE_PART_OWNER)
			sift_scope_write(&sw, plan.owners, (uint64) plan.new_nparts * sizeof(*plan.owners));
		else if (need_rewrite && se->tag == SEC_SCOPE_L0_SLICE)
			rewrite_l0_section(&sw, old, plan.remap);
		else if (need_rewrite && se->tag == SEC_SCOPE_L1)
			rewrite_l1_section(&sw, s, old, plan.remap, &l1_off64);
		else if (need_rewrite && se->tag == SEC_SCOPE_TOPK)
			out_dir[out_nsec].flags = rewrite_topk_section(&sw, old, plan.remap, wide_new, roots);
		else if (need_rewrite && se->tag == SEC_SCOPE_L2)
		{
			uint64		tail_off = old->roots_off + (uint64) old->hdr.nkeys * sizeof(SiftScopeL2Root);

			if (old->roots_off > 0)
				copy_section_stream(&sw, &old->l2, 0, old->roots_off);
			if (old->hdr.nkeys > 0)
				sift_scope_write(&sw, roots, (uint64) old->hdr.nkeys * sizeof(*roots));
			if (tail_off < old->l2.len)
				copy_section_stream(&sw, &old->l2, tail_off, old->l2.len - tail_off);
		}
		else
			copy_section_stream(&sw, &whole, se->off, se->len);
		handoff_end_section(&sw, out_dir, &out_nsec, s);
	}
	sift_scope_write_pad(&sw);
	{
		SiftScopeTrailer out_tr = {SIFT_SCOPE_META_MAGIC, out_nsec, sw.len};

		sift_scope_write(&sw, out_dir, (uint64) out_nsec * sizeof(out_dir[0]));
		sift_scope_write(&sw, &out_tr, sizeof(out_tr));
	}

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
	if (roots != NULL)
		pfree(roots);
	sift_f2s_lineage_plan_free(&plan);
	return true;
}
