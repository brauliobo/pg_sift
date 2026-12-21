/* check-memory: allow-allocs transformation log buffers are bounded by compaction batch and directory size */
/*
 * col/f2/compact/transform_log_gc.c - verification, pruning, block listing,
 * and event relocation for the Format 2.3 transformation log.
 */
#include "core/host.h"
#include "core/bounds.h"
#include "core/catalog.h"
#include "core/f2/col_delta/col_delta.h"
#include "core/f2/extent.h"
#include "core/f2/meta.h"
#include "core/horizon.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/u64set.h"

#include "col/f2/compact/hybrid.h"
#include "col/f2/compact/lineage.h"
#include "col/f2/compact/transform_log.h"
#include "col/f2/derived/derived.h"
#include "col/f2/meta.h"
#include "col/f2/preagg/am.h"
#include "col/f2/scope/bridge.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/lineage.h"
#include "col/f2/scope/scope.h"
#include "col/f2/store/store.h"
#include "col/f2/compact/transform_log_internal.h"

bool
sift_transform_part_blocks(Relation rel, const SiftPart *part, const SiftPart *keep,
						   SiftExtent **out_ext, int *out_n)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, part_blocks_visits, count));
	uint64		len = 0;
	void	   *raw;
	SiftTransformRootView rv;
	SiftU64Set	kept = {0};
	bool		have_kept = false;
	int			nbase = 0;
	SiftExtent *base;
	SiftExtVec	vec;
	MemoryContext cx;

	if (sift_part_section(part, SEC_TRANSFORM_EVENT) == NULL)
		return false;
	if (!sift_transform_root_cache_lookup_part(rel, part->header_blk, part->hdr.part_gen, &rv))
	{
		raw = sift_part_read_section(rel, part, SEC_TRANSFORM_EVENT, &len);
#ifdef SIFT_TESTING
		sift_xform_test_root_reads++;
#endif
		if (raw == NULL || !sift_transform_parse_root_bytes(rel, part->hdr.part_gen, raw, len, &rv))
		{
			if (raw != NULL)
				pfree(raw);
			return false;
		}
	}
	if (keep != NULL && sift_part_section(keep, SEC_TRANSFORM_EVENT) != NULL)
	{
		SiftTransformRootView krv = {0};
		bool		have_krv = sift_transform_root_cache_lookup_part(rel, keep->header_blk, keep->hdr.part_gen, &krv);

		if (!have_krv)
		{
			uint64		klen = 0;
			void	   *kraw = sift_part_read_section(rel, keep, SEC_TRANSFORM_EVENT, &klen);

#ifdef SIFT_TESTING
			sift_xform_test_root_reads++;
#endif
			if (kraw != NULL && sift_transform_parse_root_bytes(rel, keep->hdr.part_gen, kraw, klen, &krv))
				have_krv = true;
			else if (kraw != NULL)
				pfree(kraw);
		}
		if (have_krv)
		{
			sift_u64set_init(&kept, Max(krv.dir_hdr.ndir, 4U));
			for (uint32 i = 0; i < krv.dir_hdr.ndir; i++)
				(void) sift_u64set_add(&kept, krv.dir[i].event_gen);
			have_kept = true;
			sift_transform_root_free(&krv);
		}
	}
	base = sift_part_blocks(part, &nbase);
	vec = (SiftExtVec) {.ext = base, .n = nbase, .cap = nbase};
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift transform blocks");
	for (uint32 i = 0; i < rv.dir_hdr.ndir; i++)
	{
		int			nb = 0;
		MemoryContext prev_cx;
		SiftPart   *ep;
		SiftExtent *eext;

		if (have_kept && sift_u64set_has(&kept, rv.dir[i].event_gen))
			continue;
		prev_cx = MemoryContextSwitchTo(cx);
		ep = sift_part_open(rel, rv.dir[i].header_blk, rv.dir[i].event_gen, 0);
		eext = sift_part_blocks(ep, &nb);
		MemoryContextSwitchTo(prev_cx);
		for (int j = 0; j < nb; j++)
			sift_ext_vec_add(&vec, &eext[j]);
		MemoryContextReset(cx);
	}
	MemoryContextDelete(cx);
	if (have_kept)
		sift_u64set_free(&kept);
	sift_transform_root_free(&rv);
	*out_ext = vec.ext;
	*out_n = vec.n;
	return true;
}

void
sift_transform_verify(Relation rel, const SiftPart *root_part)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, verify_visits, count));
	uint64		len = 0;
	void	   *raw;
	SiftTransformRootView rv;

	if (sift_part_section(root_part, SEC_TRANSFORM_EVENT) == NULL)
		return;
	raw = sift_part_read_section(rel, root_part, SEC_TRANSFORM_EVENT, &len);
	if (raw == NULL || !sift_transform_parse_root_bytes(rel, root_part->hdr.part_gen, raw, len, &rv))
	{
		if (raw != NULL)
			pfree(raw);
		return;
	}
	for (uint32 i = 0; i < rv.dir_hdr.ndir; i++)
	{
		SiftTransformEventView ev;

		CHECK_FOR_INTERRUPTS();
		if (sift_transform_read_event(rel, &rv.dir[i], true, &ev))
			sift_transform_event_free(&ev);
	}
	sift_transform_root_free(&rv);
}

uint64
sift_transform_max_seq_at_version(Relation rel, uint64 max_manifest_version)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, max_seq_at_version_visits, count));
	SiftTransformRootView rv = {0};
	uint64		max_seq = 0;

	if (max_manifest_version == 0 || !sift_transform_read_root(rel, &rv))
		return 0;
	for (uint32 i = rv.dir_hdr.ndir; i > 0; i--)
		if (rv.dir[i - 1].manifest_after <= max_manifest_version)
		{
			max_seq = rv.dir[i - 1].seq;
			break;
		}
	sift_transform_root_free(&rv);
	return max_seq;
}

void
sift_transform_prune(Relation rel, SiftU64Set *named, uint64 min_preagg_version, uint64 min_corr_ack_seq)
{
	sift_phase_visit(sift_resource_id(col_compact_transform_log, prune_visits, count));
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	SiftManifestScopeRef old_ref = {0};
	SiftTransformRootView rv = {0};
	bool	   *keep;
	uint32		nkeep = 0;
	SiftPart   *old_part;
	SiftManifestScopeRef new_ref = {.scope_ord = SIFT_SCOPE_LINEAGE_ORD, .header_blk = InvalidBlockNumber};
	SiftExtent *rel_ext = NULL;
	int			nrel = 0;
	uint64		retired_seq;

	if (!sift_transform_read_root(rel, &rv) || rv.dir_hdr.ndir == 0 ||
		!sift_transform_find_lineage_ref(rel, &meta, &old_ref))
	{
		sift_transform_root_free(&rv);
		return;
	}
	keep = palloc0_array(bool, rv.dir_hdr.ndir);
	retired_seq = rv.dir_hdr.retired_seq;
	for (uint32 i = 0; i < rv.dir_hdr.ndir; i++)
	{
		SiftTransformEventView ev;

		if ((min_preagg_version != UINT64_MAX && rv.dir[i].manifest_after > min_preagg_version) ||
			(min_corr_ack_seq != UINT64_MAX && rv.dir[i].seq > min_corr_ack_seq))
		{
			keep[i] = true;
			nkeep++;
			continue;
		}
		if (named->n == 0)
		{
			if (BlockNumberIsValid(rv.dir[i].header_blk) && rv.dir[i].seq > retired_seq)
				retired_seq = rv.dir[i].seq;
			continue;
		}
		if (!sift_transform_read_event(rel, &rv.dir[i], false, &ev))
			continue;
		for (uint32 j = 0; j < ev.hdr.nsrc && !keep[i]; j++)
			keep[i] = sift_u64set_has(named, ev.srcs[j].gen);
		if (keep[i])
		{
			nkeep++;
			for (uint32 j = 0; j < ev.hdr.nout; j++)
				(void) sift_u64set_add(named, ev.outs[j].gen);
		}
		else if (rv.dir[i].seq > retired_seq)
			retired_seq = rv.dir[i].seq;
		sift_transform_event_free(&ev);
	}
	if (nkeep < rv.dir_hdr.ndir)
	{
		SiftPart   *new_part = NULL;
		void	   *new_raw = NULL;
		uint64		new_raw_len = 0;

		old_part = sift_part_open(rel, old_ref.header_blk, old_ref.meta_gen, 0);
		if (nkeep > 0)
		{
			SiftTransformDirEntry *kdir = palloc0_array(SiftTransformDirEntry, nkeep);
			uint32	   *old_to_new = palloc0_array(uint32, rv.dir_hdr.ndir);
			SiftTransformOutEntry *kout = palloc0_array(SiftTransformOutEntry, Max(rv.dir_hdr.nout_idx, 1U));
			uint32		kd = 0,
						ko = 0;

			for (uint32 i = 0; i < rv.dir_hdr.ndir; i++)
				if (keep[i])
				{
					old_to_new[i] = kd;
					kdir[kd++] = rv.dir[i];
				}
			for (uint32 i = 0; i < rv.dir_hdr.nout_idx; i++)
				if (keep[rv.out_idx[i].dir_idx])
				{
					kout[ko] = rv.out_idx[i];
					kout[ko].dir_idx = old_to_new[rv.out_idx[i].dir_idx];
					ko++;
				}
			new_ref = sift_transform_write_root_part_merged(rel, rv.root.next_seq, retired_seq,
											 kdir, kd, NULL, 0, kout, ko, NULL, 0,
											 &new_raw, &new_raw_len);
			new_part = sift_part_open(rel, new_ref.header_blk, new_ref.meta_gen, 0);
			pfree(kdir);
			pfree(old_to_new);
			pfree(kout);
		}
		(void) sift_transform_part_blocks(rel, old_part, new_part, &rel_ext, &nrel);
		sift_f2s_commit_lineage_cas(rel, &new_ref, &old_ref, rel_ext, nrel);
		if (new_raw != NULL)
		{
			(void) sift_transform_root_cache_install(rel, 0, InvalidBlockNumber, &new_ref,
													 new_raw, new_raw_len, NULL, 0, NULL);
			pfree(new_raw);
		}
		else
			sift_transform_root_cache_invalidate(&rel->rd_locator);
		if (rel_ext != NULL)
			pfree(rel_ext);
	}
	pfree(keep);
	sift_transform_root_free(&rv);
}

bool
sift_transform_move_event(Relation rel, uint32 slot, uint64 gen, BlockNumber header,
						  BlockNumber cut, const SiftExtent *to, int nto)
{
	SiftManifestScopeRef old_ref = {0};
	SiftManifestScopeRef new_ref = {0};
	SiftPartMove mv = {0};
	SiftExtent *old_root_ext = NULL;
	int			nold_root = 0;
	SiftExtent *new_root_ext = NULL;
	int			nnew_root = 0;
	void	   *new_raw = NULL;
	uint64		new_raw_len = 0;
	bool		found = false;
	bool		applied = false;
	volatile bool moved = false;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftColMetaPageData meta = sift_col_meta_read(rel);
		int			nrefs = 0;
		SiftManifestScopeRef *refs = sift_manifest_read_scopes(rel, &meta, &nrefs);

		for (int i = 0; i < nrefs; i++)
			if ((refs[i].flags & SIFT_SCOPEREF_LINEAGE) && refs[i].header_blk != InvalidBlockNumber)
			{
				old_ref = refs[i];
				found = true;
				break;
			}
		if (refs != NULL)
			pfree(refs);
		if (found)
		{
			SiftPart   *root_part = sift_part_open(rel, old_ref.header_blk, old_ref.meta_gen, 0);
			uint64		len = 0;
			void	   *raw = NULL;
			SiftTransformRootView rv;

			if (sift_part_section(root_part, SEC_TRANSFORM_EVENT) != NULL &&
				(sift_transform_root_cache_lookup_part(rel, root_part->header_blk, root_part->hdr.part_gen, &rv) ||
				 ((raw = sift_part_read_section(rel, root_part, SEC_TRANSFORM_EVENT, &len)) != NULL &&
				  sift_transform_parse_root_bytes(rel, root_part->hdr.part_gen, raw, len, &rv))))
			{
				if (slot < rv.dir_hdr.ndir && rv.dir[slot].event_gen == gen && rv.dir[slot].header_blk == header)
				{
					SiftPart   *ep = sift_part_open(rel, header, gen, 0);

					if (!ep->is_packed && ep->remote == NULL)
					{
						SiftTransformDirEntry *dir_copy = palloc((Size) rv.dir_hdr.ndir * sizeof(*dir_copy));
						SiftPart   *new_root;

						memcpy(dir_copy, rv.dir, (Size) rv.dir_hdr.ndir * sizeof(*dir_copy));
						old_root_ext = sift_part_blocks(root_part, &nold_root);
						mv = sift_part_move_tail(rel, ep, cut, to, nto);
						dir_copy[slot].header_blk = mv.header_blk;
						new_ref = sift_transform_write_root_part_merged(rel, rv.root.next_seq, rv.dir_hdr.retired_seq,
														 dir_copy, rv.dir_hdr.ndir, NULL, 0,
														 rv.out_idx, rv.dir_hdr.nout_idx, NULL, 0,
														 &new_raw, &new_raw_len);
						new_root = sift_part_open(rel, new_ref.header_blk, new_ref.meta_gen, 0);
						new_root_ext = sift_part_blocks(new_root, &nnew_root);
						pfree(dir_copy);
						moved = true;
					}
				}
				sift_transform_root_free(&rv);
			}
			else if (raw != NULL)
				pfree(raw);
		}
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	if (!moved)
	{
		if (nto > 0)
			sift_fsm_release(rel, to, nto, InvalidFullTransactionId);
		return false;
	}
	{
		int			nrel = mv.nfreed + nold_root;
		SiftExtent *rel_ext = palloc((Size) nrel * sizeof(SiftExtent));

		if (mv.nfreed > 0)
			memcpy(rel_ext, mv.freed, (Size) mv.nfreed * sizeof(SiftExtent));
		if (nold_root > 0)
			memcpy(rel_ext + mv.nfreed, old_root_ext, (Size) nold_root * sizeof(SiftExtent));
		(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {
			.update_scopes = &new_ref,
			.nupdate_scopes = 1,
			.expect_scopes = &old_ref,
			.scope_applied = &applied,
			.release = rel_ext,
			.nrelease = nrel
		});
		pfree(rel_ext);
	}
	if (!applied)
	{
		if (mv.nmade > 0)
			sift_fsm_release(rel, mv.made, mv.nmade, InvalidFullTransactionId);
		if (nnew_root > 0)
			sift_fsm_release(rel, new_root_ext, nnew_root, InvalidFullTransactionId);
	}
	else if (new_raw != NULL)
		(void) sift_transform_root_cache_install(rel, 0, InvalidBlockNumber, &new_ref,
												 new_raw, new_raw_len, NULL, 0, NULL);
	else
		sift_transform_root_cache_invalidate(&rel->rd_locator);
	if (new_raw != NULL)
		pfree(new_raw);
	return applied;
}
