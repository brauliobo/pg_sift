/*
 * col/f2/scope/lineage_handoff.c - metadata-only compaction handoff and granule relocation (zero fact decodes).
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/cube/int.h"
#include "core/bounds.h"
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
plan_handoff_map(const SiftScopeMeta *old, const SiftF2PartDiff *diff, const SiftLineageLog *log,
				 SiftScopePartMapEntry **out_parts, uint64 **out_owners, uint32 *out_nparts, uint64 *out_total_g,
				 uint64 *out_max_gen, uint32 **out_remap, bool *any_remapped)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, plan_handoff_map_visits, count));
	uint32		nparts = old->hdr.nparts;
	const uint32 cap = nparts + log->nevents;
	uint64 *owners = old->part_owner.len ? palloc_array(uint64, cap) : NULL;
	SiftScopePartMapEntry *parts = palloc(cap * sizeof(*parts));
	uint64		total_g = old->hdr.total_granules;
	uint64		max_gen = old->hdr.max_part_gen;
	uint32	   *remap = palloc(Max(total_g, UINT64CONST(1)) * sizeof(uint32));
	SiftGenMap	by_gen;
	SiftU64Set	retired_set,
				added_set,
				produced_set;
	bool		remapped = false;
	bool		ok = true;

	sift_scope_bytes_read(&old->partmap, 0, nparts * sizeof(*parts), parts);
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

	/* Verify every retired part was replaced and every added part was produced by our pure chain. */
	if (ok)
	{
		for (uint32 i = 0; i < diff->nadded && ok; i++)
			if (!sift_u64set_has(&produced_set, diff->added[i].part_gen))
				ok = false;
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
		pfree(parts);
		if (owners) pfree(owners);
		pfree(remap);
		return false;
	}
	*out_parts = parts;
	*out_owners = owners;
	*out_nparts = nparts;
	*out_total_g = total_g;
	*out_max_gen = max_gen;
	*out_remap = remap;
	*any_remapped = remapped;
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

bool
sift_f2s_lineage_try_handoff(const SiftScopeStorage *storage, Relation rel,
							 const SiftScopeMeta *old, const SiftF2PartDiff *diff,
							 SiftManifestScopeRef *ref, SiftPartDesc *summary)
{
	SiftLineageLog log = {0};
	SiftScopePartMapEntry *new_parts = NULL;
	uint64 *owners = NULL;
	uint32		new_nparts = 0;
	uint64		new_total_g = 0,
				new_max_gen = 0;
	uint32	   *remap = NULL;
	bool		any_remapped = false;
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
	if (!plan_handoff_map(old, diff, &log, &new_parts, &owners, &new_nparts, &new_total_g,
						  &new_max_gen, &remap, &any_remapped))
	{
		sift_f2s_lineage_free(&log);
		return false;
	}
	sift_f2s_lineage_free(&log);

	whole = old->l0;
	whole.p = old->l0.p != NULL ? old->l0.p - old->l0.off : NULL;
	whole.off = 0;
	whole.len = old->len;
	sift_scope_bytes_read(&whole, whole.len - sizeof(tr), sizeof(tr), &tr);
	sift_scope_bytes_read(&whole, tr.dir_off, tr.nsec * sizeof(in_dir[0]), in_dir);

	new_hdr = old->hdr;
	new_hdr.nparts = new_nparts;
	new_hdr.total_granules = new_total_g;
	new_hdr.max_part_gen = new_max_gen;
	if (summary != NULL)
		new_hdr.meta_epoch = old->hdr.meta_epoch != 0 ? old->hdr.meta_epoch : summary->part_gen;
	wide_old = (old->hdr.flags & SIFT_SMETA_TOPK_WIDE) != 0;
	wide_new = new_total_g > SIFT_TOPK_COMPACT_GRANS;
	if (wide_new)
		new_hdr.flags |= SIFT_SMETA_TOPK_WIDE;
	else
		new_hdr.flags &= ~SIFT_SMETA_TOPK_WIDE;
	need_rewrite = any_remapped || wide_old != wide_new;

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
			if (new_nparts > 0)
				sift_scope_write(&sw, new_parts, (uint64) new_nparts * sizeof(*new_parts));
		}
		else if (se->tag == SEC_SCOPE_PART_OWNER)
			sift_scope_write(&sw, owners, (uint64) new_nparts * sizeof(*owners));
		else if (need_rewrite && se->tag == SEC_SCOPE_L0_SLICE)
			rewrite_l0_section(&sw, old, remap);
		else if (need_rewrite && se->tag == SEC_SCOPE_L1)
			rewrite_l1_section(&sw, s, old, remap, &l1_off64);
		else if (need_rewrite && se->tag == SEC_SCOPE_TOPK)
			out_dir[out_nsec].flags = rewrite_topk_section(&sw, old, remap, wide_new, roots);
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
		SIFT_SCOPE_NOTE_LINEAGE_REPLAY(diff->nadded);
		SIFT_SCOPE_NOTE("handoff", false);
	}

	if (chunk_dirty != NULL)
		pfree(chunk_dirty);
	if (roots != NULL)
		pfree(roots);
	if (owners) pfree(owners);
	pfree(new_parts);
	pfree(remap);
	return true;
}
