/*
 * col/f2/scope/impact.c - shared read-only scope impact planner (base diff, pure compaction handoff,
 * DV/col-delta dirtiness, and non-blocking pair-journal impact).
 */
#include "postgres.h"

#include "utils/snapmgr.h"

#include "col/f2/cache.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/impact.h"
#include "col/f2/scope/lineage.h"
#include "col/f2/scope/scope.h"
#include "core/cmp.h"
#include "core/page_io.h"
#include "core/u64set.h"

uint32
sift_f2s_sorted_members(int64 *v, uint32 n)
{
	uint32		u = 0;

	qsort(v, n, sizeof(int64), sift_cmp_i64);
	for (uint32 i = 0; i < n; i++)
		if (u == 0 || v[u - 1] != v[i])
			v[u++] = v[i];
	return u;
}

bool
sift_f2s_chunk_has_dirty_key(const ScopeKeyRangeChunk *chunk, const int64 *part_keys,
							 const SiftScopeDirty *edits, uint32 nkeys)
{
	uint32		lo = 0,
				hi = nkeys;

	if (chunk->key_count == 0)
		return false;
	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;
		int64		key = part_keys != NULL ? part_keys[mid] : edits[mid].key;

		if (key < chunk->key_lo)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo < nkeys && (part_keys != NULL ? part_keys[lo] : edits[lo].key) <= chunk->key_hi;
}

static void
plan_base_impact(Relation base, Relation index, const SiftDerivedLedger *ledger,
				 const SiftPlanSnapshot *plan, const SiftScopeMeta *meta, SiftScopeImpactPlan *out)
{
	SiftManifestRead mr;
	SiftF2PartDiff diff = {0};
	SiftScopeHandoffPlan hplan = {0};
	SiftU64Set	dirty_added;
	SiftU64Set	all_added;
	bool		have_handoff = false;

	if (sift_f2s_delta_only(base, index, meta, plan))
	{
		out->delta_only_exempt = true;
		return;
	}
	sift_plan_ensure_inputs(base, &plan, CurrentMemoryContext, 0);
	mr = (SiftManifestRead) {
		.entries = plan->partitions,
		.n = plan->npartitions,
		.version = plan->manifest_version
	};
	sift_f2s_diff_parts(base, meta, &mr, &diff);
	if (diff.nretired > 0 && sift_f2s_lineage_plan_handoff(base, meta, &diff, true, &hplan))
	{
		have_handoff = true;
		out->can_handoff = true;
	}
	sift_u64set_init(&dirty_added, Max(diff.nadded, 4U));
	sift_u64set_init(&all_added, Max(diff.nadded, 4U));
	for (uint32 i = 0; i < diff.nadded; i++)
		(void) sift_u64set_add(&all_added, diff.added[i].part_gen);
	if (have_handoff)
	{
		for (uint32 i = 0; i < hplan.nextra_added; i++)
			(void) sift_u64set_add(&dirty_added, hplan.extra_added[i].part_gen);
	}
	else
	{
		for (uint32 i = 0; i < diff.nadded; i++)
			(void) sift_u64set_add(&dirty_added, diff.added[i].part_gen);
	}
	for (int i = 0; i < plan->npartitions; i++)
	{
		for (int j = 0; j < plan->partlists[i].nparts; j++)
		{
			SiftPartDesc pd = plan->partlists[i].parts[j];
			uint32		ng = Max(pd.ngranules, 1U);

			if (!sift_f2s_part_at_watermark(&pd, meta->hdr.flags))
				continue;
			if (sift_u64set_has(&dirty_added, pd.part_gen))
			{
				out->dirty_parts++;
				out->dirty_granules += ng;
				out->est_rewrite_bytes += pd.nbytes;
			}
			else if (!sift_u64set_has(&all_added, pd.part_gen))
			{
				(void) sift_dv_refresh_desc(base, &pd);
				if (BlockNumberIsValid(pd.dv_blk))
				{
					uint32		dg = sift_dv_dirty_granules(base, &pd, NULL, ng, NULL);

					if (dg > 0)
					{
						out->dirty_parts++;
						out->dirty_granules += dg;
						out->est_rewrite_bytes += (pd.nbytes * dg + ng - 1) / ng;
					}
				}
			}
		}
	}
	if (have_handoff && out->dirty_parts == 0)
	{
		out->metadata_only_handoff = true;
		out->est_rewrite_bytes += meta->part_dir.len > 0 ? meta->part_dir.len : sizeof(SiftScopeMetaHeader);
	}
	else if (!have_handoff && out->dirty_parts == 0)
	{
		if (diff.nretired > 0)
		{
			out->dirty_parts = diff.nretired;
			out->dirty_granules = diff.nretired;
		}
		else
		{
			out->dirty_parts = 1;
			out->dirty_granules = 1;
		}
		out->est_rewrite_bytes += ledger->n > 0 ? ledger->records[0].part.nbytes : 0;
	}
	sift_u64set_free(&all_added);
	sift_u64set_free(&dirty_added);
	if (have_handoff)
		sift_f2s_lineage_plan_free(&hplan);
	if (diff.retired != NULL)
		pfree(diff.retired);
	if (diff.added != NULL)
		pfree(diff.added);
}

static void
plan_pairs_impact(Relation index, const SiftDerivedLedger *ledger, const SiftScopeMeta *meta, SiftScopeImpactPlan *out)
{
	List	   *locks = NIL;
	Snapshot	snap;
	SiftConnKeys changed = {0};
	SiftScopePairMap *edits = NULL;
	const ScopeChunkReader *ocr = (const ScopeChunkReader *) meta->chunk_reader;

	if (!sift_f2s_scope_tables_lock_nowait(index, 0, &locks))
	{
		out->pairs_lock_busy = true;
		return;
	}
	snap = sift_f2s_fresh_snapshot();
	if (snap == NULL)
	{
		sift_f2s_scope_tables_unlock(locks);
		return;
	}
	if (!sift_f2s_refresh_edits(index, 0, meta, snap, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS, &changed, &edits))
	{
		out->pairs_dirty = true;
		out->metadata_only_handoff = false;
		if (ocr != NULL)
		{
			out->total_chunks = ocr->hdr.nchunks;
			out->dirty_chunks = ocr->hdr.nchunks;
		}
		out->dirty_granules += Max(out->dirty_chunks, 1U);
		out->est_rewrite_bytes += ledger->header.total_derived_bytes;
	}
	else if (changed.n > 0)
	{
		out->pairs_dirty = true;
		out->metadata_only_handoff = false;
		out->changed_members = changed.n;
		if (edits != NULL && sift_scope_member_keys_exact(meta))
		{
			SiftScopePairMap *merged = sift_f2s_merge_pairs(sift_scope_member_pairmap(meta), edits, &changed);
			int64	   *members = memcpy(palloc((Size) changed.n * sizeof(int64)), changed.keys, (Size) changed.n * sizeof(int64));
			uint32		nm = sift_f2s_sorted_members(members, changed.n);
			SiftScopeDirty *dirty = NULL;
			uint32		nd = sift_scope_dirty_fast(meta, merged, members, nm, &dirty);

			if (ocr != NULL)
			{
				out->total_chunks = ocr->hdr.nchunks;
				for (uint16 c = 0; c < ocr->hdr.nchunks; c++)
				{
					if (sift_f2s_chunk_has_dirty_key(&ocr->chunks[c], NULL, dirty, nd))
					{
						out->dirty_chunks++;
						out->est_rewrite_bytes += (uint64) ocr->chunks[c].hot_len + ocr->chunks[c].cold_len;
					}
				}
			}
			else
			{
				out->dirty_chunks = Max(nd, 1U);
				out->est_rewrite_bytes += (ledger->header.total_derived_bytes * Max(nd, 1U)) / Max(meta->hdr.nkeys, 1U);
			}
			out->dirty_granules += Max(out->dirty_chunks, 1U);
			if (dirty != NULL)
				pfree(dirty);
			pfree(members);
			sift_spm_free(merged);
		}
		else
		{
			uint32		est_keys = Min(changed.n, Max(meta->hdr.nkeys, 1U));

			out->dirty_chunks = Max(est_keys, 1U);
			out->dirty_granules += out->dirty_chunks;
			out->est_rewrite_bytes += (ledger->header.total_derived_bytes * out->dirty_chunks) / Max(meta->hdr.nkeys, 1U);
		}
	}
	if (edits != NULL)
		sift_spm_free(edits);
	sift_conn_keys_free(&changed);
	UnregisterSnapshot(snap);
	sift_f2s_scope_tables_unlock(locks);
}

bool
sift_scope_am_plan_impact(Relation heap pg_attribute_unused(), Relation base, Relation index,
						  const SiftDerivedLedger *ledger, const SiftPlanSnapshot *plan,
						  SiftScopeImpactPlan *out)
{
	SiftManifestScopeRef ref;
	SiftScopeMeta meta;
	uint64		bver;

	memset(out, 0, sizeof(*out));
	if (base == NULL || ledger == NULL || ledger->n == 0 || ledger->header.derived_state != SIFT_DERIVED_READY)
		return false;
	ref = (SiftManifestScopeRef) {
		.flags = SIFT_SCOPEREF_ACTIVE,
		.header_blk = ledger->records[0].part.header_blk,
		.meta_gen = ledger->records[0].part.part_gen
	};
	sift_f2_scope_open_ref(index, &ref, &meta, SIFT_SMETA_OPEN_LAZY_TOPK);
	bver = sift_col_meta_read(base).manifest_version;
	if (bver > ledger->header.synced_base_manifest_version)
		plan_base_impact(base, index, ledger, plan, &meta, out);
	plan_pairs_impact(index, ledger, &meta, out);
	sift_scope_meta_close(&meta);
	out->valid = true;
	return true;
}
