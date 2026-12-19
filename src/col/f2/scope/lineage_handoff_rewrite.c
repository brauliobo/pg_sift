/*
 * col/f2/scope/lineage_handoff_rewrite.c - section rewriters for zero-fact-decode
 * compaction handoff (L0/L1/TOPK granule relocation, per-part ENT_ROUTE remapping,
 * and partition-local member postings layout-hash preservation).
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/cube/absorbed.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/mpost.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/lineage.h"
#include "core/cmp.h"
#include "core/steps.h"

#define LINEAGE_COPY_CHUNK		32768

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

static uint64
handoff_resolve_gen(const SiftScopeHandoffPlan *plan, uint64 gen)
{
	for (uint32 hops = 0; hops < plan->ngen_swaps; hops++)
	{
		bool		moved = false;

		for (uint32 i = 0; i < plan->ngen_swaps; i++)
			if (plan->gen_swaps[i].old_gen == gen)
			{
				gen = plan->gen_swaps[i].new_gen;
				moved = true;
				break;
			}
		if (!moved)
			break;
	}
	return gen;
}

static int
triple_cmp(const void *a, const void *b)
{
	const SiftEntRoutePartTriple *x = a,
			   *y = b;

	if (x->entity_idx != y->entity_idx)
		return x->entity_idx < y->entity_idx ? -1 : 1;
	if (x->home_idx != y->home_idx)
		return x->home_idx < y->home_idx ? -1 : 1;
	return x->part_idx < y->part_idx ? -1 : x->part_idx > y->part_idx;
}

void
sift_f2s_handoff_rewrite_ent_route(SiftScopeWrite *out, const SiftScopeSection *old_sec,
								   const SiftScopeHandoffPlan *plan)
{
	SiftEntRouteHeader h;
	uint64		base_len;

	if (old_sec->len < sizeof(h))
	{
		copy_section_stream(out, old_sec, 0, old_sec->len);
		return;
	}
	sift_scope_bytes_read(old_sec, 0, sizeof(h), &h);
	base_len = sift_ent_route_base_len(&h);
	h.max_part_gen = Max(h.max_part_gen, plan->new_max_gen);
	sift_scope_write(out, &h, sizeof(h));
	if (base_len > sizeof(h))
		copy_section_stream(out, old_sec, sizeof(h), base_len - sizeof(h));
	if (!(h.flags & SIFT_ENT_ROUTE_HAS_PARTS))
		return;
	{
		SiftEntRoutePartsHdr ph,
					out_ph;
		uint64	   *old_gens;
		uint64	   *mapped;
		uint64	   *new_gens;
		uint32	   *old_to_new;
		uint32		new_nparts = 0;
		SiftEntRoutePartTriple *triples;
		uint32		new_nentries = 0;
		uint64		gens_off = base_len + sizeof(ph);
		uint64		triples_off;

		sift_scope_bytes_read(old_sec, base_len, sizeof(ph), &ph);
		triples_off = gens_off + (uint64) ph.nparts * sizeof(uint64);
		old_gens = palloc(sizeof(uint64) * Max(ph.nparts, 1U));
		mapped = palloc(sizeof(uint64) * Max(ph.nparts, 1U));
		new_gens = palloc(sizeof(uint64) * Max(ph.nparts, 1U));
		old_to_new = palloc(sizeof(uint32) * Max(ph.nparts, 1U));
		if (ph.nparts > 0)
			sift_scope_bytes_read(old_sec, gens_off, (uint64) ph.nparts * sizeof(uint64), old_gens);
		for (uint32 i = 0; i < ph.nparts; i++)
		{
			mapped[i] = handoff_resolve_gen(plan, old_gens[i]);
			new_gens[i] = mapped[i];
		}
		if (ph.nparts > 1)
			qsort(new_gens, ph.nparts, sizeof(uint64), sift_cmp_u64);
		for (uint32 i = 0; i < ph.nparts; i++)
			if (new_nparts == 0 || new_gens[new_nparts - 1] != new_gens[i])
				new_gens[new_nparts++] = new_gens[i];
		for (uint32 i = 0; i < ph.nparts; i++)
		{
			const uint64 *at = bsearch(&mapped[i], new_gens, new_nparts, sizeof(uint64), sift_cmp_u64);

			SIFT_INVARIANT(at != NULL, "handoff ent_route: resolved part_gen missing");
			old_to_new[i] = (uint32) (at - new_gens);
		}
		/* check-memory: allow bounded by existing ENT_ROUTE per-part triples */
		triples = palloc(sizeof(*triples) * Max(ph.nentries, 1U));
		if (ph.nentries > 0)
			sift_scope_bytes_read(old_sec, triples_off, (uint64) ph.nentries * sizeof(*triples), triples);
		for (uint32 i = 0; i < ph.nentries; i++)
		{
			SIFT_INVARIANT(triples[i].part_idx < ph.nparts, "handoff ent_route: part_idx out of range");
			triples[i].part_idx = old_to_new[triples[i].part_idx];
		}
		if (ph.nentries > 1)
			qsort(triples, ph.nentries, sizeof(*triples), triple_cmp);
		for (uint32 i = 0; i < ph.nentries; i++)
			if (new_nentries == 0 || triple_cmp(&triples[new_nentries - 1], &triples[i]) != 0)
				triples[new_nentries++] = triples[i];
		out_ph = (SiftEntRoutePartsHdr) {
			.magic = SIFT_ENT_ROUTE_PARTS_MAGIC,
			.nparts = new_nparts,
			.nentries = new_nentries,
			.pad = 0
		};
		sift_scope_write(out, &out_ph, sizeof(out_ph));
		if (new_nparts > 0)
			sift_scope_write(out, new_gens, (uint64) new_nparts * sizeof(uint64));
		if (new_nentries > 0)
			sift_scope_write(out, triples, (uint64) new_nentries * sizeof(*triples));
		sift_scope_write_pad(out);
		pfree(triples);
		pfree(old_to_new);
		pfree(new_gens);
		pfree(mapped);
		pfree(old_gens);
	}
}

void
sift_f2s_handoff_rewrite_mpost(SiftScopeWrite *out, const SiftScopeMeta *old,
							   const SiftScopeHandoffPlan *plan)
{
	SiftMemberPostHdr h;
	SiftMemberPostPart *pdirs;
	SiftScopePartMapEntry *new_parts = NULL;
	uint64	   *new_pids = NULL;
	uint32		new_nparts = plan->new_nparts;
	bool		own_parts = false;

	if (old->member_postings.len < sizeof(h) || plan->any_remapped)
	{
		copy_section_stream(out, &old->member_postings, 0, old->member_postings.len);
		return;
	}
	sift_scope_bytes_read(&old->member_postings, 0, sizeof(h), &h);
	if (h.magic != SIFT_MPOST_MAGIC || h.version != SIFT_MPOST_VER || h.nparts == 0 ||
		h.parts_off != sizeof(h) || h.blocks_off > old->member_postings.len)
	{
		copy_section_stream(out, &old->member_postings, 0, old->member_postings.len);
		return;
	}
	if (plan->is_v3)
	{
		ScopeRootV3 root;
		const ScopePartitionV3 *v3_pdirs;
		const ScopeGenerationRunV3 *v3_runs;
		uint64		runs_off0;

		memcpy(&root, plan->v3_part_dir.data, sizeof(root));
		runs_off0 = root.directory_off + root.npartitions * sizeof(ScopePartitionV3);
		v3_pdirs = (const ScopePartitionV3 *) (plan->v3_part_dir.data + root.directory_off);
		v3_runs = (const ScopeGenerationRunV3 *) (plan->v3_part_dir.data + runs_off0);
		new_parts = palloc0(sizeof(*new_parts) * Max(new_nparts, 1U));
		new_pids = palloc0(sizeof(*new_pids) * Max(new_nparts, 1U));
		own_parts = true;
		for (uint64 p = 0; p < root.npartitions; p++)
		{
			uint32		r0 = (uint32) ((v3_pdirs[p].generation_runs_off - runs_off0) / sizeof(ScopeGenerationRunV3));
			uint32		rcnt = (uint32) v3_pdirs[p].generation_runs_count;

			for (uint32 r = 0; r < rcnt; r++)
			{
				const ScopeGenerationRunV3 *run = &v3_runs[r0 + r];

				new_parts[r0 + r] = (SiftScopePartMapEntry) {run->part_gen, run->local_base, run->granule_count};
				new_pids[r0 + r] = v3_pdirs[p].partition_id;
			}
		}
	}
	else
	{
		new_parts = plan->new_parts;
		new_pids = plan->owners;
	}
	pdirs = palloc(sizeof(*pdirs) * h.nparts);
	sift_scope_bytes_read(&old->member_postings, h.parts_off, (uint64) h.nparts * sizeof(*pdirs), pdirs);
	for (uint32 i = 0; i < h.nparts; i++)
	{
		SiftMpostLayout pl;

		sift_mpost_build_layout(pdirs[i].part_id, new_parts, new_pids, new_nparts, &pl);
		if (pl.ngranules == pdirs[i].ngranules)
		{
			pdirs[i].part_gen_hash = pl.gen_hash;
			pdirs[i].base_granule = pl.nspans > 0 ? pl.spans[0].global_base : 0;
		}
		if (pl.spans != NULL)
			pfree(pl.spans);
	}
	sift_scope_write(out, &h, sizeof(h));
	sift_scope_write(out, pdirs, (uint64) h.nparts * sizeof(*pdirs));
	if (old->member_postings.len > h.blocks_off)
		copy_section_stream(out, &old->member_postings, h.blocks_off, old->member_postings.len - h.blocks_off);
	pfree(pdirs);
	if (own_parts)
	{
		pfree(new_parts);
		pfree(new_pids);
	}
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

static bool
gen_stays(void *arg, uint64 part_gen)
{
	return handoff_resolve_gen(arg, part_gen) == part_gen;
}

/* The rows the summary leaves out of the parts the handoff keeps: a part it swaps for one without the dead rows has none */
static void
rewrite_absorbed(SiftScopeWrite *out, const SiftScopeMeta *old, const SiftScopeHandoffPlan *plan)
{
	SiftScopeAbsorbed a;

	sift_scope_absorbed_read(&old->absorbed, &a);
	sift_scope_absorbed_keep(&a, gen_stays, (void *) plan);
	if (a.nentries > 0 || FullTransactionIdIsValid(a.seen))
		sift_scope_absorbed_write(out, &a);
}

void
sift_f2s_handoff_build_object(const SiftScopeMeta *old, const SiftScopeHandoffPlan *plan,
							  const SiftPartDesc *summary, SiftScopeWrite *sw,
							  SiftScopeMetaHeader *new_hdr_out, bool *need_rewrite_out)
{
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

	whole = old->l0;
	whole.p = old->l0.p != NULL ? old->l0.p - old->l0.off : NULL;
	whole.off = 0;
	whole.len = old->len;
	sift_scope_bytes_read(&whole, whole.len - sizeof(tr), sizeof(tr), &tr);
	sift_scope_bytes_read(&whole, tr.dir_off, tr.nsec * sizeof(in_dir[0]), in_dir);

	new_hdr = old->hdr;
	new_hdr.nparts = plan->new_nparts;
	new_hdr.total_granules = plan->new_total_g;
	new_hdr.max_part_gen = plan->new_max_gen;
	if (summary != NULL)
		new_hdr.meta_epoch = old->hdr.meta_epoch != 0 ? old->hdr.meta_epoch : summary->part_gen;
	wide_old = (old->hdr.flags & SIFT_SMETA_TOPK_WIDE) != 0;
	wide_new = plan->new_total_g > SIFT_TOPK_COMPACT_GRANS;
	if (wide_new)
		new_hdr.flags |= SIFT_SMETA_TOPK_WIDE;
	else
		new_hdr.flags &= ~SIFT_SMETA_TOPK_WIDE;
	need_rewrite = plan->any_remapped || wide_old != wide_new;

	if (need_rewrite && old->hdr.nkeys > 0)
	{
		/* check-memory: allow bounded by existing summary key count */
		roots = palloc((Size) old->hdr.nkeys * sizeof(*roots));
		sift_scope_bytes_read(&old->l2, old->roots_off, (uint64) old->hdr.nkeys * sizeof(*roots), roots);
	}

	for (uint32 i = 0; i < tr.nsec; i++)
	{
		const SiftScopeSecEntry *se = &in_dir[i];
		uint64		s = handoff_begin_section(sw, out_dir, &out_nsec, se->tag);

		out_dir[out_nsec].flags = se->flags;
		if (se->tag == SEC_SCOPE_HDR)
		{
			if (l1_off64)
				new_hdr.flags |= SIFT_SMETA_L1_OFF64;
			else
				new_hdr.flags &= ~SIFT_SMETA_L1_OFF64;
			sift_scope_write(sw, &new_hdr, sizeof(new_hdr));
			if (!plan->is_v3 && plan->new_nparts > 0)
				sift_scope_write(sw, plan->new_parts, (uint64) plan->new_nparts * sizeof(*plan->new_parts));
		}
		else if (plan->is_v3 && se->tag == SEC_SCOPE_PART_DIR)
			sift_scope_write(sw, plan->v3_part_dir.data, (uint64) plan->v3_part_dir.len);
		else if (se->tag == SEC_SCOPE_PART_OWNER)
			sift_scope_write(sw, plan->owners, (uint64) plan->new_nparts * sizeof(*plan->owners));
		else if (se->tag == SEC_SCOPE_ENT_ROUTE)
			sift_f2s_handoff_rewrite_ent_route(sw, &old->ent_route, plan);
		else if (se->tag == SEC_SCOPE_MEMBER_POSTINGS)
			sift_f2s_handoff_rewrite_mpost(sw, old, plan);
		else if (se->tag == SEC_SCOPE_ABSORBED)
			rewrite_absorbed(sw, old, plan);
		else if (need_rewrite && se->tag == SEC_SCOPE_L0_SLICE)
			rewrite_l0_section(sw, old, plan->remap);
		else if (need_rewrite && se->tag == SEC_SCOPE_L1)
			rewrite_l1_section(sw, s, old, plan->remap, &l1_off64);
		else if (need_rewrite && se->tag == SEC_SCOPE_TOPK)
			out_dir[out_nsec].flags = rewrite_topk_section(sw, old, plan->remap, wide_new, roots);
		else if (need_rewrite && se->tag == SEC_SCOPE_L2)
		{
			uint64		tail_off = old->roots_off + (uint64) old->hdr.nkeys * sizeof(SiftScopeL2Root);

			if (old->roots_off > 0)
				copy_section_stream(sw, &old->l2, 0, old->roots_off);
			if (old->hdr.nkeys > 0)
				sift_scope_write(sw, roots, (uint64) old->hdr.nkeys * sizeof(*roots));
			if (tail_off < old->l2.len)
				copy_section_stream(sw, &old->l2, tail_off, old->l2.len - tail_off);
		}
		else
			copy_section_stream(sw, &whole, se->off, se->len);
		handoff_end_section(sw, out_dir, &out_nsec, s);
	}
	sift_scope_write_pad(sw);
	{
		SiftScopeTrailer out_tr = {SIFT_SCOPE_META_MAGIC, out_nsec, sw->len};

		sift_scope_write(sw, out_dir, (uint64) out_nsec * sizeof(out_dir[0]));
		sift_scope_write(sw, &out_tr, sizeof(out_tr));
	}
	if (roots != NULL)
		pfree(roots);
	if (new_hdr_out != NULL)
		*new_hdr_out = new_hdr;
	if (need_rewrite_out != NULL)
		*need_rewrite_out = need_rewrite;
}
