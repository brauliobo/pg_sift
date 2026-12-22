/*
 * col/f2/scope/refresh.c - the refresh of the summaries of a scope (f2_scope.h): the parts and the pairs that changed since a summary was written, when that is worth a rewrite (the reads
 * overlay what was added up to a point), and the one pass that rebuilds only the nodes they touch.
 */
#include "postgres.h"

#include "core/worker.h"

#include "postmaster/autovacuum.h"

#include "access/parallel.h"
#include "access/table.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "commands/vacuum.h"
#include "miscadmin.h"
#include "postmaster/bgworker.h"
#include "storage/lmgr.h"
#include "utils/rel.h"
#include "utils/snapmgr.h"

#include "col/f2/cube/absorbed.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/cube/pair_ckpt.h"
#include "col/f2/scope/scope.h"
#include "col/f2/derived/derived.h"
#include "col/f2/vacuum/run.h"
#include "col/scope/scope.h"
#include "core/bounds.h"
#include "core/errctx.h"
#include "core/cmp.h"
#include "core/dispatch.h"
#include "core/f2/fsm/fsm.h"
#include "core/horizon.h"
#include "core/limits.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/progress.h"

#include "col/f2/scope/bridge.h"
#include "col/f2/scope/budget.h"
#include "col/f2/scope/delta_journal.h"
#include "col/f2/scope/impact.h"
#include "col/f2/scope/lineage.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/dims.h"
#include "col/f2/scope/mem.h"
#include "col/f2/scope/list_meas.h"
#include "col/f2/scope/map_meas.h"
#include "col/f2/scope/sibling_preagg.h"

SiftF2ScopeRefreshes sift_f2_scope_refreshes;

#ifdef SIFT_TESTING
int sift_test_f2_scope_cas_misses;
#endif

static bool
rebuild_smaller(void *arg, const int64 *keys, uint32 nkeys, uint64 reread, uint64 live)
{
	const ScopeChunkReader *r = arg;
	uint32		dirty;

	if (4 * reread <= 3 * live)
		return false;
	dirty = sift_f2s_mark_dirty_chunks(r, keys, NULL, nkeys, NULL, NULL);
	return sift_scope_rebuild_cost(reread, live, dirty, r->nkey_chunks);
}


/* The rewrite runs in a context of its own, gone before the step measures what it holds: the dirty chunks of the object are what it returns */
static bool *
refresh_object(const SiftScopeMeta *old, SiftScopeBuildSpec *spec, SiftScopePairMap *pm, const SiftF2PartDiff *diff, const SiftConnKeys *changed, const SiftScopeGranSource *src, StringInfo out)
{
	MemoryContext caller = MemoryContextSwitchTo(sift_mem_allocset_create(CurrentMemoryContext, "scope refresh rewrite"));
	SiftScopePartSwap swap = {.old_gens = diff->retired,.nold = diff->nretired,.added = diff->added,.nadded = diff->nadded};
	SiftScopeDirty *dirty = NULL;
	const bool	parts = diff->nretired > 0 || diff->nadded > 0;
	uint32		nd = 0;
	uint32		nd_members = 0;
	int64	   *part_keys = NULL;
	uint32		npart_keys = 0;
	bool	   *chunk_dirty = NULL;

	if (changed->n > 0 || (spec->held != NULL && spec->held->n > 0))
	{
		int64	   *members = palloc_array(int64, Max(changed->n, 1));

		if (changed->n > 0)
			memcpy(members, changed->keys, changed->n * sizeof(int64));
		nd_members = sift_f2s_sorted_members(members, changed->n);
		nd = sift_scope_dirty_rows(old, pm, members, nd_members, spec->held != NULL ? spec->held->v : NULL, spec->held != NULL ? spec->held->n : 0, spec->shape.ndsets > 0, &dirty);
		pfree(members);
	}
	spec->dirty_keys_out = parts ? &part_keys : NULL;
	spec->ndirty_keys_out = parts ? &npart_keys : NULL;
	if (parts && !diff->partial && old->chunk_reader != NULL)
	{
		spec->rebuild_cost = rebuild_smaller;
		spec->rebuild_arg = old->chunk_reader;
	}
	if (parts && nd > 0)
	{
		sift_scope_refresh_combined(old, spec, pm, &swap, dirty, nd, src, out, SIFT_SCOPE_BUILD_STATS);
		if (spec->defer_rebuild == NULL || !*spec->defer_rebuild)
		{
			sift_f2_scope_refreshes.combined++;
			SIFT_SCOPE_NOTE("combined", true);
		}
	}
	else if (parts)
	{
		sift_scope_refresh_parts(old, spec, pm, &swap, src, out, SIFT_SCOPE_BUILD_STATS);
		if (spec->defer_rebuild == NULL || !*spec->defer_rebuild)
		{
			sift_f2_scope_refreshes.parts++;
			SIFT_SCOPE_NOTE("parts", true);
		}
	}
	else
	{
		sift_scope_refresh_dirty(old, spec, pm, dirty, nd, src, out, SIFT_SCOPE_BUILD_STATS);
		sift_f2_scope_refreshes.dirty++;
		SIFT_SCOPE_NOTE("dirty", true);
	}
	if (parts)
		SIFT_SCOPE_NOTE_REBUILT_PARTITIONS(sift_f2_scope_decoded_partition_count());
	SIFT_SCOPE_NOTE_DIRTY((parts && part_keys != NULL) ? npart_keys : nd, nd_members);
	if (old->chunk_reader != NULL && (!parts || part_keys != NULL))
	{
		const ScopeChunkReader *ocr = (const ScopeChunkReader *) old->chunk_reader;
		const uint32 nkeys = parts ? npart_keys : nd;

		chunk_dirty = MemoryContextAllocZero(caller, sizeof(bool) * Max(ocr->hdr.nchunks, 1));
		(void) sift_f2s_mark_dirty_chunks(ocr, part_keys, dirty, nkeys, chunk_dirty, NULL);
	}
	sift_mem_delete_release(MemoryContextSwitchTo(caller));
	return chunk_dirty;
}

static void
note_fallback_reason(const char **out, const char *reason)
{
	if (reason == NULL)
		return;
	SIFT_SCOPE_NOTE_FALLBACK_REASON(reason);
	if (out != NULL && (*out == NULL || strcmp(reason, "write_fallback") != 0))
		*out = reason;
}

static bool
refresh_write_budgeted(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, const SiftF2ScopeCfg *of_old, const SiftManifestRead *mr, Snapshot snap,
					   SiftScopeMeta *old, const SiftF2PartDiff *diff, SiftConnKeys *changed, SiftScopePairMap *pairs, SiftManifestScopeRef *ref, SiftPartDesc *summary,
					   SiftScopeRefreshBudget *rb_in, bool remapped_compaction, bool ranged, const char **fallback_reason_out)
{
	Relation	rel = storage->base;
	Relation	owner = sift_scope_am_owner(storage);
	SiftF2ScopeCfg cfg = *of_old;
	SiftScopeBuildSpec spec;
	SiftScopeDimPlan dim_plan = {0};
	SiftScopePairMap *pm = pairs;
	SiftF2ScopeParts *p;
	SiftScopeGranSource src,
				old_src,
				taken_src;
	SiftScopeRowHits held = {0};
	ScopeObjectOutput out;
	SiftScopeWrite output = {.append = sift_scpool_write_cb,.arg = &out.pool,.borrow = sift_scpool_borrow,.borrow_source = old->chunk_reader};
	ScopeObjectOutput rebuilt;
	SiftScopeWrite scratch = {.append = sift_f2s_obj_append, .arg = &rebuilt, .read = sift_f2s_obj_read};
	const uint64 gen = 0;
	uint32		member_cap = sift_f2s_refresh_member_cap(rb_in);

	const uint64 started = sift_maint_step_bytes();

	if (!sift_f2s_reserve_publication(storage, started))
	{
		if (pm != NULL)
			sift_spm_free(pm);
		*ref = (SiftManifestScopeRef) {0};
		return true;
	}

	sift_f2s_cfg_rings_of(&cfg, store, old);
	sift_f2s_dims_of(&cfg, store, old);
	sift_f2s_spec_init(owner, store, &cfg, snap, gen, &spec);
	/* a ranged reconcile leaves members unreconciled: stamps that never vouch keep reads off it and the next step on it */
	if (ranged)
	{
		const SiftConnStamp unvouched = {.xmin = snap->xmin};

		for (int j = 0; j < SIFT_SCOPE_JOURNALS; j++)
			memcpy(&spec.stamps[j], &unvouched, sizeof(unvouched));
	}
	if (summary != NULL && changed->n == 0)
		spec.meta_epoch = old->hdr.meta_epoch != 0 ? old->hdr.meta_epoch : summary->part_gen;
	spec.flags |= old->hdr.flags & (SIFT_SMETA_CLUSTERED | SIFT_SMETA_CODED_MEM |
									SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL |
									SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS | SIFT_SMETA_L1_MEAS_ONLY |
									SIFT_SMETA_L2_ONLY | SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3);
	if (spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL))
		spec.null_filter_leaf = sift_scope_null_filter_leaf(old);
	if (old->ndims_meta > 0)
		memcpy(spec.dim_desc, old->dim_desc, (Size) Min(old->ndims_meta, SIFT_SCOPE_DIMS_CAP) * sizeof(SiftScopeDimDesc));
	if (pm == NULL && changed->n == 0 && sift_scope_member_keys_exact(old))
		pm = (old->pair_ckpt_v2.len > 0 && sift_pck2_exact(&old->pair_ckpt_v2)) ?
			sift_pck2_overlay_pairmap(&old->pair_ckpt_v2, NULL, NULL, 0, old->hdr.nkeys) :
			sift_scope_member_pairmap(old);
	if (pm == NULL)
	{
#ifdef SIFT_TESTING
		elog(DEBUG1, "scope pair full rebuild: changed=%u exact=%d", changed->n, (int) sift_scope_member_keys_exact(old));
#endif
		cfg.mem = sift_f2s_mem_open(heap, owner, store, &cfg, true);
		pm = sift_f2s_build_pairs(heap, owner, &cfg, snap, sift_f2s_key_map(heap, owner, cfg.spec, true));
	}
	pm->from_btree &= summary == NULL;
	cfg.mem = sift_f2s_mem_open(heap, owner, store, &cfg, false);
	if (pairs == NULL && cfg.mem != NULL && changed->n > 0)
	{
		changed->n = sift_f2s_sorted_members(changed->keys, changed->n);
		if (!sift_f2s_mem_translate(&cfg, &changed->keys, &changed->n, member_cap))
		{
			note_fallback_reason(fallback_reason_out, "member_translate");
			sift_spm_free(pm);
			return false;
		}
	}
	p = sift_f2s_refresh_parts(heap, rel, store, &cfg, snap, pm, mr, old, diff);
	p->mr = *mr;
	sift_f2s_parts_meta(p, old);
	spec.nrows = sift_f2s_parts_rows(p);
	if (diff->nadded > 0)
	{
		const int	had_maps = old->map_meas.n;

		if (!sift_f2s_maps_append(p, &old->map_meas))
		{
			note_fallback_reason(fallback_reason_out, "maps_append");
			sift_spm_free(pm);
			sift_f2s_refresh_parts_free(p);
			return false;
		}
		if (old->map_meas.n > had_maps)
		{
			sift_f2s_maps_bind_from(&cfg, store, had_maps);
			sift_f2s_spec_shape(&spec, &cfg);
		}
		if (!sift_f2s_dims_append(p, &spec, &dim_plan))
		{
			note_fallback_reason(fallback_reason_out, "dims_append");
			sift_spm_free(pm);
			sift_f2s_refresh_parts_free(p);
			return false;
		}
	}
	if (spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL))
		p->excl_leaf = spec.null_filter_leaf;
	if (sift_f2s_absorbs(spec.flags))
		p->absorbed = sift_f2s_absorb(p, rel, diff, &held);
	spec.absorbed = p->absorbed;
	spec.held = &held;
	old_src = sift_f2s_view_source(p, SIFT_F2S_VIEW_OLD);
	taken_src = sift_f2s_view_source(p, SIFT_F2S_VIEW_TAKEN);
	spec.old_src = p->absorbed != p->absorbed_old ? &old_src : NULL;
	spec.taken_src = p->absorbed != p->absorbed_old ? &taken_src : NULL;
	spec.moves = p->moved != NULL;
	src = sift_f2s_source(p);
	{
		SiftScopeRefreshBudget local_rb;
		SiftScopeRefreshBudget *rbudget = rb_in != NULL ? rb_in : &local_rb;
		bool		defer_rebuild = false;
		const char *defer_reason = NULL;
		bool	   *chunk_dirty;
		const uint32 nkeys = pm->nkeys;
		StringInfoData delta_buf;

		initStringInfo(&delta_buf);
		spec.delta_journal_ok = storage->build != NULL && spec.opt_stream_v2 &&
			!ranged && !diff->partial && changed->n == 0 && diff->nretired == 0 &&
			old->excl.len == 0 && old->hdr.nkeys > 0;
		spec.delta_out = spec.delta_journal_ok ? &delta_buf : NULL;
		if (rb_in != NULL) sift_f2s_refresh_budget_bind(rbudget, &spec);
		else sift_f2s_refresh_budget_init(rbudget, CurrentMemoryContext, spec.mem_budget, &spec);
		sift_f2s_refresh_budget_attach(rbudget, &out);
		out.pool.borrow_source = output.borrow_source;
		sift_f2s_refresh_budget_attach(rbudget, &rebuilt);
		spec.output = &output;
		spec.scratch = &scratch;
		spec.remapped_compaction = remapped_compaction;
		spec.retired_lossless = diff->nretired > 0 && diff->nadded > 0 &&
			sift_f2s_lineage_retired_lossless(rel, diff, p);
		SiftF2ScopeSiblingPreagg *volatile sp = sift_f2s_sibling_preagg_open(heap, rel, store, &cfg, p->excl_leaf);

		if (sp == NULL && !diff->partial &&
			(storage->base != storage->summaries || sift_f2s_par_defer_ok(storage, heap, old->map_meas.n)))
		{
			spec.defer_rebuild = &defer_rebuild;
			spec.defer_rebuild_reason = &defer_reason;
		}
		p->sibling_preagg = sp;
		PG_TRY();
		{
			chunk_dirty = refresh_object(old, &spec, pm, diff, changed, &src, NULL);
		}
		PG_FINALLY();
		{
			p->sibling_preagg = NULL;
			sift_f2s_sibling_preagg_close(sp);
		}
		PG_END_TRY();
		sift_f2s_obj_close(&rebuilt);
		sift_spm_free(pm);
		sift_f2s_refresh_parts_free(p);
		if (defer_rebuild)
		{
			const char *dreason = defer_reason != NULL ? defer_reason : "defer_rebuild";
#ifdef SIFT_TESTING
			sift_f2_scope_last_build.internal_rebuild_reason = NULL;
#endif
			note_fallback_reason(fallback_reason_out, dreason);
			pfree(delta_buf.data);
			sift_f2s_obj_close(&out);
			if (chunk_dirty != NULL) pfree(chunk_dirty);
			return false;
		}
		if (sift_maint_step_lock_waiter())
		{
			pfree(delta_buf.data);
			sift_f2s_obj_close(&out);
			*ref = (SiftManifestScopeRef) {0};
		}
		else if (delta_buf.len > 0 &&
				 sift_scope_dj_write(storage, cfg.ord, old, delta_buf.data, (uint32) delta_buf.len,
									 0, gen, nkeys, ref, summary, started))
		{
			pfree(delta_buf.data);
			sift_f2s_obj_close(&out);
			if (ref->flags & SIFT_SCOPEREF_ACTIVE)
			{
				if (storage->build != NULL && !ranged && !diff->partial)
				{
					storage->build->ledger.header.total_linked_rows = spec.nrows;
					storage->build->ledger.links_base_rows = true;
					storage->build->ledger.scope_absorbed = spec.absorbed != NULL &&
						(spec.absorbed->nentries > 0 || FullTransactionIdIsValid(spec.absorbed->seen));
				}
				sift_f2s_range_resume_clear(owner, cfg.ord);
			}
		}
		else
		{
			const bool	dj_fallback = delta_buf.len > 0;

			pfree(delta_buf.data);
			if (dj_fallback)
			{
				sift_f2s_obj_close(&out);
				if (chunk_dirty != NULL) pfree(chunk_dirty);
				return false;
			}
			*ref = sift_f2s_write_object(storage, cfg.ord, &out, gen, nkeys, spec.flags,
										 (ScopeChunkReader *) old->chunk_reader, chunk_dirty, false, summary, started);
			if (ref->flags & SIFT_SCOPEREF_ACTIVE)
			{
				if (storage->build != NULL && !ranged && !diff->partial)
				{
					storage->build->ledger.header.total_linked_rows = spec.nrows;
					storage->build->ledger.links_base_rows = true;
					storage->build->ledger.scope_absorbed = spec.absorbed != NULL &&
						(spec.absorbed->nentries > 0 || FullTransactionIdIsValid(spec.absorbed->seen));
				}
				if (ranged && changed->n > 0 && (old->hdr.flags & SIFT_SMETA_CODED_MEM) == 0)
					sift_f2s_range_resume_record(owner, cfg.ord, summary != NULL ? summary->part_gen : ref->meta_gen,
												 changed->keys[changed->n - 1], snap);
				else
					sift_f2s_range_resume_clear(owner, cfg.ord);
			}
		}
		if (chunk_dirty != NULL) pfree(chunk_dirty);
	}
	return true;
}

bool
sift_f2s_refresh_write(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, const SiftF2ScopeCfg *of_old, const SiftManifestRead *mr, Snapshot snap,
					   SiftScopeMeta *old, const SiftF2PartDiff *diff, SiftConnKeys *changed, SiftScopePairMap *pairs, SiftManifestScopeRef *ref, SiftPartDesc *summary)
{
	return refresh_write_budgeted(storage, heap, store, of_old, mr, snap, old, diff, changed, pairs, ref, summary, NULL, false, false, NULL);
}

bool
sift_f2s_par_maint_ok(const SiftScopeStorage *storage, Relation heap)
{
	return sift_f2s_par_bg_workers(storage, heap) > 0;
}

/* The summary of a scope built again from every part */
static SiftManifestScopeRef
rebuild_full(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap)
{
	const SiftScopeStorage storage = {rel, rel};
	const SiftF2ScopeRun par_run = {.workers = max_parallel_maintenance_workers,.concurrent = true,.maintenance = true};
	SiftF2ScopeCfg cfg = *base;
	SiftManifestScopeRef ref;

	if (cfg.run == NULL && sift_f2s_par_maint_ok(&storage, heap))
		cfg.run = &par_run;
	ref = sift_f2s_build_one(heap, rel, store, &cfg, mr, snap);
	sift_f2_scope_refreshes.full++;
	SIFT_SCOPE_NOTE("full", false);
	SIFT_SCOPE_NOTE_FULL_BUILD("full");
	SIFT_SCOPE_NOTE_REBUILT_PARTITIONS((uint64) mr->n);
#ifdef SIFT_TESTING
	if (ref.flags & SIFT_SCOPEREF_ACTIVE)
		elog(DEBUG1, "sift test: rebuilt scope %d in index \"%s\"", base->ord, RelationGetRelationName(rel));
#endif
	return ref;
}

static void free_pair_maps(SiftScopePairMap *pairs, SiftScopePairMap *edits)
{
	if (pairs != NULL) sift_spm_free(pairs);
	if (edits != NULL) sift_spm_free(edits);
}

static void handoff_cleanup(bool composed, SiftScopeHandoffPlan *hplan, SiftScopeMeta *handed_off)
{
	if (!composed) return;
	if (hplan->has_remapped_meta) sift_scope_meta_close(handed_off);
	sift_f2s_lineage_plan_free(hplan);
}

/* Metadata-only journal stamp advance when no fact partitions, deltas, or memberships changed. */
static bool
refresh_restamp_only(const SiftScopeStorage *storage, Relation owner, int ord, const SiftScopeMeta *old,
					 const SiftConnStamp *fresh_stamps, SiftScopeRefreshBudget *rbudget,
					 SiftManifestScopeRef *ref, SiftPartDesc *summary)
{
	SiftScopeSection whole = old->l0;
	SiftScopeTrailer tr;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	SiftScopeMetaHeader new_hdr = old->hdr;
	const int	nj = sift_scope_njournals(sift_scope_specs(owner)->s[ord]);
	const uint64 started = sift_maint_step_bytes();
	uint64		hdr_off = UINT64_MAX;
	ScopeObjectOutput out;
	SiftScopeWrite sw;
	if (old->len < sizeof(new_hdr) + sizeof(tr))
		return false;
	whole.p = old->l0.p != NULL ? old->l0.p - old->l0.off : NULL;
	whole.off = 0;
	whole.len = old->len;
	sift_scope_bytes_read(&whole, whole.len - sizeof(tr), sizeof(tr), &tr);
	if (tr.magic != SIFT_SCOPE_META_MAGIC || tr.nsec == 0 || tr.nsec > SIFT_SCOPE_SECTIONS_CAP)
		return false;
	sift_scope_bytes_read(&whole, tr.dir_off, tr.nsec * sizeof(dir[0]), dir);
	for (uint32 i = 0; i < tr.nsec; i++)
		if (dir[i].tag == SEC_SCOPE_HDR && dir[i].len >= sizeof(new_hdr))
		{
			hdr_off = dir[i].off;
			break;
		}
	if (hdr_off == UINT64_MAX)
		return false;
	if (!sift_f2s_reserve_publication(storage, started))
	{
		*ref = (SiftManifestScopeRef) {0};
		return true;
	}
	StaticAssertStmt(SIFT_SCOPE_JOURNALS == 3, "unrolled journal stamp copy matches SIFT_SCOPE_JOURNALS");
	if (nj > 0) memcpy(&new_hdr.stamps[0], &fresh_stamps[0], sizeof(SiftConnStamp));
	if (nj > 1) memcpy(&new_hdr.stamps[1], &fresh_stamps[1], sizeof(SiftConnStamp));
	if (nj > 2) memcpy(&new_hdr.stamps[2], &fresh_stamps[2], sizeof(SiftConnStamp));
	if (summary != NULL)
		new_hdr.meta_epoch = old->hdr.meta_epoch != 0 ? old->hdr.meta_epoch : summary->part_gen;
	sift_f2s_refresh_budget_attach(rbudget, &out);
	out.pool.borrow_source = old->chunk_reader;
	sw = (SiftScopeWrite) {
		.append = sift_scpool_write_cb,
		.arg = &out.pool,
		.borrow = sift_scpool_borrow,
		.borrow_source = old->chunk_reader
	};
	if (hdr_off > 0)
		sift_scope_stream_range(&sw, &whole, 0, hdr_off);
	sift_scope_write(&sw, &new_hdr, sizeof(new_hdr));
	if (hdr_off + sizeof(new_hdr) < whole.len)
		sift_scope_stream_range(&sw, &whole, hdr_off + sizeof(new_hdr), whole.len - (hdr_off + sizeof(new_hdr)));
	if (sift_f2s_publish_borrowed_object(storage, ord, old, &out, new_hdr.flags, true, ref, summary, started))
	{
		if (ref->flags & SIFT_SCOPEREF_ACTIVE)
			sift_f2s_range_resume_clear(owner, ord);
		SIFT_SCOPE_NOTE("restamp", false);
	}
	return true;
}

typedef enum ScopeRefreshMode { SCOPE_REFRESH_DUE, SCOPE_REFRESH_FORCED, SCOPE_REFRESH_MERGED } ScopeRefreshMode;

static bool
refresh_incremental(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, const SiftF2ScopeCfg *base,
					const SiftManifestRead *mr, Snapshot snap, SiftScopeMeta *old, ScopeRefreshMode mode,
					uint64 cap, bool allow_v3_skip, uint64 frontier, bool *partial_out, bool *held_out, SiftManifestScopeRef *ref,
					SiftPartDesc *summary, const char **fallback_reason_out)
{
	Relation	rel = storage->base;
	Relation	owner = sift_scope_am_owner(storage);
	SiftScopePairMap *edits = NULL, *pairs = NULL;
	SiftConnKeys changed = {0};
	SiftF2PartDiff diff;
	SiftF2ScopeCfg cfg = *base;
	SiftScopeRefreshBudget rbudget;
	uint32		member_cap;
	SiftConnStamp fresh_stamps[SIFT_SCOPE_JOURNALS] = {0};
	bool		can_restamp = false, composed = false, ranged = false, journal_lagged = false;
	SiftScopeHandoffPlan hplan = {0};
	SiftScopeMeta handed_off;
	const char *pair_fallback = NULL;

	sift_f2s_refresh_budget_prepare(&rbudget, CurrentMemoryContext, sift_f2s_build_mem(&cfg));
	member_cap = sift_f2s_refresh_member_cap(&rbudget);
	if (old->hdr.schema_hash != store->schema->hash || !sift_f2s_base_bins_match(base, old) ||
		!sift_f2s_maps_of(&cfg, store, old) ||
		!sift_f2s_lists_of(&cfg, store, old) ||
		sift_f2s_stored_measures(&cfg, old) != cfg.shape.nmeas ||
		!sift_f2s_map_cuts_match(base, &old->map_meas) || !sift_f2s_lists_buckets_match(store, base, old) ||
		((old->hdr.flags & SIFT_SMETA_DSETS) != 0) != (cfg.shape.ndsets > 0) ||
		sift_scope_dset_filter_meas(old) != (cfg.shape.ndsets >= 2 ? cfg.dset_filter_meas : -1))
	{
		note_fallback_reason(fallback_reason_out, "schema_mismatch");
		return false;
	}
	if (allow_v3_skip)
		sift_f2s_diff_parts(rel, old, mr, &diff);
	else
	{
		diff = (SiftF2PartDiff) {.no_v3_skip = true};
		sift_f2s_diff_parts_with_mode(rel, old, mr, false, &diff);
	}
	sift_f2s_diff_deltas(rel, store, &cfg, old, mr, &diff);
	if (sift_f2s_refresh_hold_after(&diff, frontier))
		*held_out = true;
	if (!sift_f2s_refresh_edits(owner, base->ord, old, snap, member_cap, &changed, &edits, true, &pair_fallback, &journal_lagged))
	{
		const char *ckpt_reason = NULL;
		uint64		total_bytes = 0;
		uint64		rebuild_steps = 1;

		if (cap > 0)
		{
			for (int k = 0; k < mr->n; k++)
				total_bytes += mr->entries[k].total_bytes;
			rebuild_steps = Max((total_bytes + cap - 1) / cap, (uint64) 1);
		}
		if (!sift_f2s_checkpoint_diff_pairs(storage, heap, store, &cfg, snap, old, &rbudget,
											diff.kept_rows + diff.added_rows, rebuild_steps,
											&changed, &edits, &ranged, &ckpt_reason))
		{
			sift_f2s_range_resume_clear(owner, base->ord);
			note_fallback_reason(fallback_reason_out, ckpt_reason != NULL ? ckpt_reason : "journal_unavailable");
			return false;
		}
		can_restamp = !ranged && sift_scope_take(owner, base->ord, snap, fresh_stamps) == SIFT_CONN_OK;
	}
	else if (edits != NULL && edits->npairs > sift_f2s_refresh_pair_cap(&rbudget))
	{
		free_pair_maps(NULL, edits);
		sift_conn_keys_free(&changed);
		note_fallback_reason(fallback_reason_out, "journal_unavailable");
		return false;
	}
	else if (changed.n == 0 && journal_lagged && !ranged &&
			 sift_scope_take(owner, base->ord, snap, fresh_stamps) == SIFT_CONN_OK)
	{
		const int	nj = sift_scope_njournals(sift_scope_specs(owner)->s[base->ord]);

		for (int j = 0; j < nj; j++)
			if (memcmp(&fresh_stamps[j], old->hdr.stamps[j].raw, sizeof(SiftConnStamp)) != 0)
				can_restamp = true;
	}
	if (changed.n > 0 && storage->build != NULL)
		storage->build->trigger = SIFT_DTRIG_SCOPE_PAIRS;
	if (sift_f2s_diff_unchanged(&diff, changed.n))
	{
		if (summary != NULL && !can_restamp)
			return (free_pair_maps(pairs, edits), true);
		if (can_restamp && refresh_restamp_only(storage, owner, base->ord, old, fresh_stamps, &rbudget, ref, summary))
			return (free_pair_maps(pairs, edits), true);
	}
	if (diff.nretired > 0)
	{
		const uint64 read_bloom = sift_f2s_read_bloom(rel, store, &cfg, NULL);

		if (changed.n == 0)
		{
			SiftScopeMeta handoff_old = *old;

			if (can_restamp)
			{
				const int	nj = sift_scope_njournals(sift_scope_specs(owner)->s[base->ord]);

				StaticAssertStmt(SIFT_SCOPE_JOURNALS == 3, "unrolled journal stamp copy matches SIFT_SCOPE_JOURNALS");
				if (nj > 0) memcpy(&handoff_old.hdr.stamps[0], &fresh_stamps[0], sizeof(SiftConnStamp));
				if (nj > 1) memcpy(&handoff_old.hdr.stamps[1], &fresh_stamps[1], sizeof(SiftConnStamp));
				if (nj > 2) memcpy(&handoff_old.hdr.stamps[2], &fresh_stamps[2], sizeof(SiftConnStamp));
			}
			if (sift_f2s_lineage_try_handoff(storage, rel, &handoff_old, &diff, read_bloom, ref, summary))
			{
				if (ref->flags & SIFT_SCOPEREF_ACTIVE)
					sift_progress_build_inputs((uint64) diff.nkept + diff.nadded, 0);
				return (free_pair_maps(pairs, edits), true);
			}
		}
		hplan.pool_budget = &rbudget.pool_budget;
		if (sift_f2s_lineage_compose_handoff(rel, old, &diff, read_bloom, &hplan, &handed_off))
		{
			old = &handed_off;
			composed = true;
		}
	}
	if (!composed && !can_restamp && !ranged && mode != SCOPE_REFRESH_FORCED && !(mode == SCOPE_REFRESH_MERGED && diff.nretired > 0) &&
		!sift_f2s_lineage_has_folded(rel, diff.retired, diff.nretired, false, NULL) &&
		sift_f2s_due(&diff, changed.n) == SIFT_SCOPE_FRESH)
	{
		free_pair_maps(pairs, edits);
		SIFT_SCOPE_NOTE("overlay_skipped", false);
		return true;
	}
	if (pairs == NULL && edits != NULL && changed.n > 0)
	{
		if (old->pair_ckpt_v2.len > 0 && sift_pck2_exact(&old->pair_ckpt_v2))
		{
			pairs = sift_pck2_overlay_pairmap(&old->pair_ckpt_v2, edits, changed.keys, changed.n, old->hdr.nkeys);
			edits = NULL;
		}
		else
			pairs = sift_f2s_merge_pairs(sift_scope_member_pairmap(old), edits, &changed,
										 (old->hdr.flags & SIFT_SMETA_MULTISET) != 0);
	}
	if (pairs == NULL && changed.n > 0 && pair_fallback != NULL)
	{
		note_fallback_reason(fallback_reason_out, pair_fallback);
#ifdef SIFT_TESTING
		elog(DEBUG1, "scope pair refresh fallback: reason=%s changed=%u", pair_fallback, changed.n);
#endif
	}
	if (!(summary != NULL || diff.kept_rows > 0 || diff.nadded == 0))
	{
		free_pair_maps(pairs, NULL);
		handoff_cleanup(composed, &hplan, &handed_off);
		note_fallback_reason(fallback_reason_out, "no_kept_rows");
		return false;
	}
	const uint32 total_added = diff.nadded;

	if (cap > 0 && sift_f2s_refresh_cap_diff(&diff, cap))
	{
		if (diff.nretired > 0)
		{
			free_pair_maps(pairs, NULL);
			handoff_cleanup(composed, &hplan, &handed_off);
			note_fallback_reason(fallback_reason_out, "rebuild_cost");
			return false;
		}
		if (partial_out != NULL)
			*partial_out = true;
	}
	else if (ranged && partial_out != NULL)
		*partial_out = true;
	if (!refresh_write_budgeted(storage, heap, store, &cfg, mr, snap, old, &diff, &changed, pairs, ref, summary, &rbudget, composed, ranged,
								fallback_reason_out))
	{
		handoff_cleanup(composed, &hplan, &handed_off);
		note_fallback_reason(fallback_reason_out, "write_fallback");
		return false;
	}
	if (ref->flags & SIFT_SCOPEREF_ACTIVE)
		sift_progress_build_inputs((uint64) diff.nkept + diff.nadded, (uint64) (total_added - diff.nadded));
#ifdef SIFT_TESTING
	{
		uint64		folded_rows = 0;

		if (sift_f2s_lineage_has_folded(rel, diff.retired, diff.nretired, false, &folded_rows))
			SIFT_SCOPE_NOTE_FOLDED_ROWS(folded_rows);
	}
#endif
	handoff_cleanup(composed, &hplan, &handed_off);
	return true;
}

/* A maintenance reader puts no chunk in the cache of the server: the chunks it keeps are its own, an eighth of maintenance_work_mem */
static void
cap_maint_reader_lru(SiftScopeMeta *m)
{
	if (m->chunk_reader != NULL)
	{
		const Size	room = sift_mem_raw_bytes(SIFT_BUDGET_MAINT_MEM) / 8;

		((ScopeChunkReader *) m->chunk_reader)->nlru = (uint32) Min((Size) SIFT_SCOPE_SUB_LRU_SLOTS,
																   Max(room / SIFT_SCOPE_CHUNK_BYTES, (Size) 2));
	}
}

SiftScopeRefreshResult
sift_scope_storage_refresh(const SiftScopeStorage *storage, Relation heap, SiftF2Store *store, const SiftF2ScopeCfg *cfg,
						   const SiftManifestRead *mr, Snapshot snap, SiftPartDesc *summary, uint64 cap, bool building, uint64 frontier)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope summary refresh");
	MemoryContext parent = MemoryContextSwitchTo(cx);
	SiftMemTracker mem;
	SiftManifestScopeRef ref = {.scope_ord = cfg->ord,.flags = SIFT_SCOPEREF_ACTIVE,
		.header_blk = summary->header_blk,.meta_gen = summary->part_gen};
	SiftScopeMeta old;
	bool		patched, partial = false, held = false;
	const char *fallback_reason = NULL;
	ScopeRefreshMode mode = !building && sift_maint_step_active() && sift_derived_refresh_mode(storage->summaries) == SIFT_DERIVED_ASYNC ?
		SCOPE_REFRESH_DUE : SCOPE_REFRESH_FORCED;

	sift_mem_init(&mem, "scope_refresh", cx, false, SIFT_BUDGET_MAINT_MEM, 1, 1);
	sift_f2_scope_open_ref(storage->summaries, &ref, &old, SIFT_SMETA_OPEN_NO_CACHE_PUT | SIFT_SMETA_OPEN_LAZY_TOPK);
	cap_maint_reader_lru(&old);
	patched = !sift_maint_step_lock_waiter() &&
		refresh_incremental(storage, heap, store, cfg, mr, snap, &old, mode,
							cap > storage->publication_cost ? cap - storage->publication_cost : (cap > 0 ? 1 : 0),
							!building, frontier, &partial, &held, &ref, summary, &fallback_reason);
	sift_scope_meta_close(&old);
	(void) sift_mem_used(&mem);
	sift_mem_end(&mem);
	MemoryContextSwitchTo(parent);
	sift_mem_delete_release(cx);
	if (sift_maint_step_lock_waiter()) return SIFT_SCOPE_REFRESH_DEFERRED;
	if (!patched)
	{
		ereport(LOG, (errmsg("sift: %s: scope incremental refresh fallback rebuild (reason=%s)",
							 RelationGetRelationName(storage->summaries),
							 fallback_reason != NULL ? fallback_reason : "unknown")));
		return SIFT_SCOPE_REFRESH_REBUILD;
	}
	if (!(ref.flags & SIFT_SCOPEREF_ACTIVE)) return SIFT_SCOPE_REFRESH_DEFERRED;
	return partial ? SIFT_SCOPE_REFRESH_MORE : held ? SIFT_SCOPE_REFRESH_FRONTIER : SIFT_SCOPE_REFRESH_READY;
}

/* The summary of a scope after what changed since it was written: none when the overlay of the reads still serves what was added, else patched in one pass, or built again */
static SiftManifestScopeRef
refresh_one(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *base, const SiftManifestRead *mr, Snapshot snap, ScopeRefreshMode mode)
{
	const SiftScopeStorage storage = {rel, rel};
	SiftScopeMeta old;
	SiftManifestScopeRef ref = {0};
	SiftF2ScopeCfg cfg = *base;
	bool		patched;

	if (!sift_f2s_buildable(heap, rel, store, base, mr, snap))
		return ref;
	if (!sift_f2s_object(rel, base->ord, &old, SIFT_SMETA_OPEN_NO_CACHE_PUT | SIFT_SMETA_OPEN_LAZY_TOPK))
	{
		SIFT_SCOPE_NOTE_FALLBACK_REASON("no_previous");
		return rebuild_full(heap, rel, store, base, mr, snap);
	}
	cap_maint_reader_lru(&old);
	patched = refresh_incremental(&storage, heap, store, base, mr, snap, &old, mode, 0, true, 0, NULL, NULL, &ref, NULL, NULL);
	if (!patched && old.hdr.schema_hash == store->schema->hash && !cfg.explicit_rings)
	{
		sift_f2s_cfg_rings_of(&cfg, store, &old);
		cfg.topk = base->topk;
		cfg.explicit_rings = true;
	}
	sift_scope_meta_close(&old);
	return patched ? ref : rebuild_full(heap, rel, store, &cfg, mr, snap);
}

static void
refresh_read_end(Relation rel, Snapshot snap)
{
	if (snap != NULL)
		UnregisterSnapshot(snap);
	sift_horizon_vacuum_read_end(rel);
}

static SiftManifestScopeRef
refresh_due(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftManifestRead *mr, Snapshot snap)
{
	return refresh_one(heap, rel, store, cfg, mr, snap, SCOPE_REFRESH_DUE);
}

static SiftManifestScopeRef
refresh_merged(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftManifestRead *mr, Snapshot snap)
{
	return refresh_one(heap, rel, store, cfg, mr, snap, SCOPE_REFRESH_MERGED);
}

#ifdef SIFT_TESTING
static SiftManifestScopeRef
refresh_stale_for_test(Relation heap, Relation rel, SiftF2Store *store, const SiftF2ScopeCfg *cfg, const SiftManifestRead *mr, Snapshot snap)
{
	return refresh_one(heap, rel, store, cfg, mr, snap, SCOPE_REFRESH_FORCED);
}
#endif

static int
refresh_scopes(Relation rel, ScopeBuilder build)
{
	SiftF2Store *store = sift_f2_store_open(rel);
	const int	nscope = sift_f2s_nscopes(store);
	Relation	heap;
	int			nnews = 0,
				attempt;
	SiftErrCtx	ctx;
	volatile bool keystores_ensured;

	if (nscope == 0)
		return 0;
	if (sift_f2s_is_table(store))
		heap = rel;
	else
	{
		Oid			heap_oid = sift_scope_fact_oid(rel);

		if (!CheckRelationOidLockedByMe(heap_oid, AccessShareLock, true) && !ConditionalLockRelationOid(heap_oid, AccessShareLock))
			return 0;
		heap = table_open(heap_oid, NoLock);
	}
	sift_errctx_push(&ctx, RelationGetRelid(rel));
	keystores_ensured = heap == rel;
	uint64 budget = sift_f2_step_budget();

	for (attempt = 0; attempt < 16; attempt++)
	{
		SiftManifestScopeRef *volatile expect_all = NULL;
		bool	   *needs_refresh = palloc(nscope * sizeof(bool));
		volatile int stale = 0;
		SiftManifestRead mr = {0};
		volatile Snapshot snap = NULL;
		SiftManifestScopeRef *volatile news = NULL;
		SiftManifestScopeRef *volatile expect = NULL;
		volatile int nbuilt = 0;
		volatile bool applied;
		volatile bool no_snap = false;
		MemoryContext old_cx = CurrentMemoryContext;
		int			bridge_pin;

		CHECK_FOR_INTERRUPTS();
		(void) sift_fsm_reclaim(rel);
		bridge_pin = sift_f2s_bridge_build_begin(rel);
		sift_horizon_vacuum_read_begin(rel);
		PG_TRY();
		{
			for (int s = 0; s < nscope; s++)
			{
				needs_refresh[s] = sift_f2s_ready(rel, store, s) && !sift_f2_scope_current(rel, s);
				stale += needs_refresh[s];
			}
			if (stale > 0 && sift_f2_try_settled_manifest(rel, &store->spec, budget, &mr))
			{
				snap = sift_f2s_fresh_snapshot();
				if (snap == NULL)
					no_snap = true;
				else
				{
					news = palloc(stale * sizeof(SiftManifestScopeRef));
					expect = palloc(stale * sizeof(SiftManifestScopeRef));
					expect_all = sift_f2s_expect_refs(rel, nscope);
					if (!keystores_ensured)
					{
						sift_scope_keystores(heap, rel);
						keystores_ensured = true;
					}
					for (int s = 0; s < nscope && !sift_maint_step_spent(budget); s++)
					{
						SiftF2ScopeCfg sc;
						SiftManifestScopeRef ref;

						if (!needs_refresh[s])
							continue;
						sift_maint_stage(SIFT_PHASE_SCOPE_REFRESH, s, nscope);
						sift_vacuum_delay_point();
						sift_f2s_cfg(rel, store, s, &sc);
						ref = sift_f2s_build_scratch(build, heap, rel, store, &sc, &mr, snap);
						sift_f2_pace_pay();
						if (ref.flags & SIFT_SCOPEREF_ACTIVE)
						{
							expect[nbuilt] = expect_all[s];
							news[nbuilt++] = ref;
						}
					}
				}
			}
		}
		PG_CATCH();
		{
			ErrorData  *edata;

			MemoryContextSwitchTo(old_cx);
			edata = CopyErrorData();
			FlushErrorState();
			HOLD_INTERRUPTS();
			sift_f2s_bridge_build_end(bridge_pin, false);
			refresh_read_end(rel, snap);
			sift_f2s_release_made_quiet(rel, news, nbuilt);
			RESUME_INTERRUPTS();
			sift_error_rethrow(edata);
		}
		PG_END_TRY();
		refresh_read_end(rel, snap);
		if (stale == 0)
		{
			sift_f2s_bridge_build_end(bridge_pin, false);
			pfree(needs_refresh);
			break;
		}
		if (no_snap)
		{
			sift_f2s_bridge_build_end(bridge_pin, false);
			if (mr.entries != NULL)
				pfree(mr.entries);
			pfree(needs_refresh);
			(void) sift_f2_maint_request(rel, SIFT_MK_SCOPE_REFRESH, 0, NULL);
			break;
		}
#ifdef SIFT_TESTING
		if (nbuilt > 0 && sift_test_f2_scope_cas_misses > 0)
		{
			expect[0].flags = SIFT_SCOPEREF_ACTIVE;
			expect[0].meta_gen = 0;
			sift_test_f2_scope_cas_misses--;
		}
#endif
		applied = nbuilt == 0 || sift_f2s_commit_scopes_cas(rel, news, expect, nbuilt);
		sift_f2s_bridge_build_end(bridge_pin, false);
		if (news != NULL)
		{
			pfree(news);
			pfree(expect);
			pfree(expect_all);
			pfree(mr.entries);
		}
		pfree(needs_refresh);
		if (applied)
		{
			nnews = nbuilt;
			break;
		}
	}
	if (attempt == 16 || (AmAutoVacuumWorkerProcess() && sift_maint_step_spent(budget)))
		(void) sift_f2_maint_request(rel, SIFT_MK_SCOPE_REFRESH, 0, NULL);
	sift_f2s_bridge_prune(rel);
	sift_errctx_pop(&ctx);
	if (heap != rel)
		table_close(heap, NoLock);
	return nnews;
}


int sift_f2_scope_refresh(Relation rel) { return refresh_scopes(rel, refresh_due); }
int sift_f2_scope_refresh_merged(Relation rel) { return refresh_scopes(rel, refresh_merged); }
#ifdef SIFT_TESTING
int sift_f2_scope_refresh_stale(Relation rel) { return refresh_scopes(rel, refresh_stale_for_test); }
#endif
