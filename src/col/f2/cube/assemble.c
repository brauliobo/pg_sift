/*
 * col/f2/cube/assemble.c - the second half of a refresh (refresh.c decides what goes): builds the nodes that go again, joins them with the nodes
 * that stay, and writes the new object.
 *
 * A key of the plans keeps every level-1 node of the old object that the plan does not drop, as bytes. The granules of the dropped nodes, and of
 * the members that came in, are built again by the same build as the first one over a pair map of those keys alone, limited to the granules of
 * their masks. The key's root is the sum of the cubes of its nodes (old and new), its month map the old one and the new one with the ordinals of
 * the granules moved to where their nodes now are, and its ring the entries of the old ring that are not on a dropped granule with the entries of
 * the new one, as far down as both are complete (a ring that is not full says so: SIFT_L2_TOPK_PARTIAL, and the read goes on in the month map).
 * Every other key is copied as bytes (the join of the nodes is join.c's). A level-0 slice is named by exactly one node, so the slices that die are those of the dropped nodes; their
 * bytes leave the pool and their numbers stay, until the dead are more than the live: then the slices are numbered again and the refs of every
 * node that has one follow.
 */
/* check-memory: allow-allocs the arrays follow the keys, level-1 nodes and slices of one summary, which the refresh holds by design */
#include "core/host.h"
#include "storage/fd.h"

#include "core/cmp.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/kept.h"
#include "col/f2/cube/mpost.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/cube/probe.h"
#include "col/f2/cube/wire.h"

static int
u32_cmp(const void *a, const void *b)
{
	return sift_cmp_u32(a, b);
}

static void *
bytes_dup(const void *src, size_t len)
{
	void	   *dst;

	sift_phase_visit(sift_resource_id(scope_refresh_part_local, bytes_dup_visits, count));
	dst = palloc(Max(len, 1));
	if (len > 0)
		memcpy(dst, src, len);
	return dst;
}

/* Copies into the current context what the repair of p made that the build reads: the dirty masks, rebuilt parts, patched contributions and nodes */
static void
repair_outputs_keep(SiftKeyPlan *p)
{
	sift_phase_visit(sift_resource_id(scope_refresh_part_local, repair_outputs_keep_visits, count));
	if (p->dirty_node != NULL)
		p->dirty_node = bytes_dup(p->dirty_node, sizeof(bool) * p->old->l1_count);
	if (p->dirty_refs != NULL)
		p->dirty_refs = bytes_dup(p->dirty_refs, sizeof(uint64) * p->old->l1_count);
	if (p->rebuilt_parts != NULL)
		p->rebuilt_parts = bytes_dup(p->rebuilt_parts, sizeof(uint64) * p->nrebuilt_parts);
	if (p->patched_pcontrib != NULL)
	{
		p->patched_pcontrib = bytes_dup(p->patched_pcontrib, sizeof(SiftPatchedPartContrib) * p->npatched_pcontrib);
		for (uint32 j = 0; j < p->npatched_pcontrib; j++)
			if (p->patched_pcontrib[j].bytes != NULL)
				p->patched_pcontrib[j].bytes = bytes_dup(p->patched_pcontrib[j].bytes, p->patched_pcontrib[j].len);
	}
	if (p->patched_nodes != NULL)
	{
		p->patched_nodes = bytes_dup(p->patched_nodes, sizeof(SiftKeyNodeRec) * p->old->l1_count);
		for (uint32 j = 0; j < p->old->l1_count; j++)
			if (p->patched_nodes[j].block != NULL)
				p->patched_nodes[j].block = bytes_dup(p->patched_nodes[j].block, p->patched_nodes[j].block_len);
	}
}

void
sift_plan_drops_ex(const SiftScopeMeta *old, const SiftScopeBuildSpec *spec,
				   const SiftScopePairMap *pm, const SiftScopeDirty *dirty,
				   const SiftScopeGranSource *src, const SiftScopeGranRange *retired, uint32 nretired,
				   SiftKeyPlan *p, uint64 *sub_granules, SiftRefreshJob *job)
{
	const MemoryContext cx = CurrentMemoryContext;
	MemoryContext repair_cx;
	uint32		cap = 0;
	uint64		exact_grans = 0, after_part_grans = 0;

	p->drop = NULL; p->dead_slices = NULL; p->ndrop = p->ndead = 0;
	if (p->old == NULL) return;
	repair_cx = sift_mem_allocset_create(cx, "scope refresh key repair");
	MemoryContextSwitchTo(repair_cx);
	sift_plan_key_repair(old, spec, pm, dirty, src, retired, nretired, p, sub_granules, &exact_grans, &after_part_grans);
	MemoryContextSwitchTo(cx);
	sift_refresh_kept_spool(job, p);
	repair_outputs_keep(p);
	MemoryContextDelete(repair_cx);
	sift_scope_meta_trim(old);
	for (uint32 i = 0; i < p->old->l1_count; i++)
	{
		const SiftScopeL1Node *nd = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
		const uint64 mask = p->dirty_refs != NULL ? p->dirty_refs[i] : 0;
		SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];

		if (!p->dirty_node[i] && mask == 0) continue;
		sift_scope_node_refs(old, nd, refs);
		if (p->ndrop + nd->nrefs > cap)
		{
			cap = Max(cap * 2, p->ndrop + nd->nrefs);
			p->drop = p->drop == NULL ? palloc(sizeof(uint32) * cap) : repalloc(p->drop, sizeof(uint32) * cap);
			p->dead_slices = p->dead_slices == NULL ? palloc(sizeof(uint32) * cap) : repalloc(p->dead_slices, sizeof(uint32) * cap);
		}
		for (uint32 q = 0; q < nd->nrefs; q++)
		{
			if (!p->dirty_node[i] && !(mask & (UINT64_C(1) << q))) continue;
			p->drop[p->ndrop++] = refs[q].global_granule_idx;
			if (SIFT_SCOPE_REF_SLICED(refs[q].slice_id))
				p->dead_slices[p->ndead++] = refs[q].slice_id;
		}
	}
	if (p->ndrop > 0) qsort(p->drop, p->ndrop, sizeof(uint32), u32_cmp);
#ifdef SIFT_TESTING
	if (job != NULL)
	{
		job->exact_posting_hit_granules += exact_grans;
		job->granules_after_part_expand += after_part_grans;
		job->granules_after_key_expand += p->ndrop;
	}
#else
	(void) after_part_grans;
#endif
}

typedef struct SecCursor
{
	SiftScopeSection base;
	char	   *buf[SIFT_SCOPE_SPILL_SLOTS_DEFAULT];
	uint64		buf_off[SIFT_SCOPE_SPILL_SLOTS_DEFAULT];
	uint32		buf_len[SIFT_SCOPE_SPILL_SLOTS_DEFAULT];
	uint32		lru[SIFT_SCOPE_SPILL_SLOTS_DEFAULT];
	uint32		clock;
	uint32		buf_cap;
} SecCursor;

static void
sec_cursor_read(void *arg, uint64 off, uint64 len, void *dst)
{
	SecCursor  *c = arg;
	char	   *out = dst;

	while (len > 0)
	{
		int			hit = -1;
		int			victim = 0;

		for (int i = 0; i < SIFT_SCOPE_SPILL_SLOTS_DEFAULT; i++)
		{
			if (c->buf_len[i] > 0 && off >= c->buf_off[i] && off < c->buf_off[i] + c->buf_len[i])
			{
				hit = i;
				break;
			}
			if (c->buf_len[i] == 0 || (c->buf_len[victim] > 0 && c->lru[i] < c->lru[victim]))
				victim = i;
		}
		if (hit < 0)
		{
			const uint64 avail = c->base.len > off ? c->base.len - off : 0;
			const uint32 take = (uint32) Min((uint64) c->buf_cap, avail);

			hit = victim;
			sift_scope_bytes_read(&c->base, off, take, c->buf[hit]);
			c->buf_off[hit] = off;
			c->buf_len[hit] = take;
		}
		c->lru[hit] = ++c->clock;
		{
			const uint64 avail = (c->buf_off[hit] + c->buf_len[hit]) - off;
			const uint64 take = Min(len, avail);

			memcpy(out, c->buf[hit] + (off - c->buf_off[hit]), take);
			out += take;
			off += take;
			len -= take;
		}
	}
}

static void
sec_cursor_wrap(SecCursor *c, SiftScopeSection *sec)
{
	/* TopKBlocks enforces per-key-block reads and has its own block cache. */
	if (sec->p != NULL || sec->read == NULL || sec->read == sift_scope_topk_read_blocks || sec->len == 0)
		return;
	c->base = *sec;
	c->buf_cap = (uint32) Min((uint64) BLCKSZ, sec->len);
	for (int i = 0; i < SIFT_SCOPE_SPILL_SLOTS_DEFAULT; i++)
		c->buf[i] = palloc(c->buf_cap);
	sec->off = 0;
	sec->read = sec_cursor_read;
	sec->arg = c;
}

static void
em_finish_pool(SiftEmit *em, const SiftScopePool *pool, bool have_pool, bool keep_dm)
{
	if (have_pool)
	{
		em->entity_month = sift_scpool_section(pool);
		if (!keep_dm)
			em->hdr.flags &= ~SIFT_SMETA_EM_DAY_MASKS;
	}
	else
		em->hdr.flags &= ~(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
}

bool
sift_refresh_join_key_stream(SiftEmitStream *st, const SiftRefreshJob *job, const SiftScopeMeta *fresh, const SiftKeyPlan *plan,
				uint32 o_ord, const SiftScopeL2Root *froot, bool wide, SiftJoinRefFn ref_fn, void *ref_arg)
{
	const SiftScopeMeta *old_meta = plan->from_overlay ? job->old->delta_overlay : job->old;
	const uint32 old_ord = plan->from_overlay ? plan->old_ord : o_ord;
	const SiftJoinSrc src[2] = {
		{
			.meta = old_meta, .root = plan->old, .root_ord = old_ord,
			.dirty_node = plan->dirty_node, .dirty_refs = plan->dirty_refs, .patched_nodes = plan->patched_nodes,
			.kept_cube = plan->kept_cube, .kept_months = plan->kept_months, .kept_days = plan->kept_days, .kept_excl = plan->kept_excl,
			.drop = plan->drop, .ndrop = plan->ndrop, .taken = plan->taken, .ntaken = plan->ntaken
		},
		{.meta = fresh, .root = froot, .root_ord = UINT32_MAX}
	};

	uint32		depth[SIFT_SCOPE_TOPK_RINGS_CAP];

	for (uint32 r = 0; r < job->old->ntopk_rings; r++)
		depth[r] = sift_scope_ring_depth(&job->spec, job->sub->nkeys, r);
	return sift_join_key_stream(st, &job->spec, plan->key, src, 2, depth, job->old->ntopk_rings, wide, false, ref_fn, ref_arg);
}

typedef struct SliceRank
{
	const uint32 *rank;
	uint32		base;
	uint32		live_old;
} SliceRank;

static SiftScopeGranRef
ranked_ref(void *arg, SiftScopeGranRef ref)
{
	const SliceRank *r = arg;

	if (SIFT_SCOPE_REF_SLICED(ref.slice_id))
		ref.slice_id = ref.slice_id < r->base ? r->rank[ref.slice_id] : r->live_old + (ref.slice_id - r->base);
	return ref;
}

static bool
sift_refresh_try_delta_journal(SiftRefreshJob *job, const SiftScopeMeta *old, const SiftScopeMeta *fresh,
							   SiftEmit *em, bool renumber, bool track_pcontrib, bool wide, uint64 pool_inline)
{
	const SiftScopeMeta *ov = old->delta_overlay;
	const uint32 ov_nkeys = ov != NULL ? ov->hdr.nkeys : 0;
	const uint32 max_keys = (uint32) (((uint64) old->hdr.nkeys * 15U) / 100U);
	SiftEmit	delta_em;
	SiftEmitStream *dst;
	SiftPartContribWriter delta_pcw = {0};
	SiftPcontribCursor ov_pcur = {0},
				old_pcur = {0},
				fresh_pcur = {0};
	MemoryContext key_cx;
	uint32		ovi = 0,
				ip = 0,
				fresh_ik = 0,
				out_keys = 0;

	if (!track_pcontrib || !job->spec.delta_journal_ok || job->spec.delta_out == NULL ||
		job->spec.legacy_f2 || renumber || job->nretired_gens != 0 ||
		job->new_l0_slices != 0 || fresh->hdr.nl0_slices != 0 ||
		old->hdr.nkeys < 32 || job->nplans == 0 || ov_nkeys + job->nplans > max_keys ||
		old->excl.len != 0 || fresh->excl.len != 0 ||
		(old->hdr.flags & (SIFT_SMETA_L1_OFF64 | SIFT_SMETA_OFF64)) != 0)
		return false;
	if (old->delta_base_nbytes > 0 &&
		old->delta_journal_bytes * 100 >= (uint64) old->delta_base_nbytes * 15)
		return false;
	for (uint32 i = 0; i < job->nplans; i++)
	{
		if (job->plans[i].old == NULL || job->plans[i].from_overlay ||
			job->plans[i].old_ord >= old->hdr.nkeys ||
			(i > 0 && job->plans[i].old_ord <= job->plans[i - 1].old_ord))
			return false;
		if (ov != NULL && sift_scope_l2_find(ov, job->plans[i].key, NULL) != NULL)
			return false;
	}

	resetStringInfo(job->spec.delta_out);
	delta_em = *em;
	delta_em.l0 = (SiftScopeSection) {0};
	delta_em.l0_entries = NULL;
	delta_em.l0_entries_sec = (SiftScopeSection) {0};
	delta_em.l0_nentries = 0;
	delta_em.pairs = NULL;
	delta_em.pair_ckpt_v2 = (SiftScopeSection) {0};
	delta_em.route = NULL;
	delta_em.route_len = 0;
	delta_em.route_merge = false;
	delta_em.route_nunion = 0;
	delta_em.member_postings = (SiftScopeSection) {0};
	delta_em.entity_month = (SiftScopeSection) {0};
	delta_em.part_contrib = (SiftScopeSection) {0};
	delta_em.no_opt_streams = true;
	delta_em.opt_stream_v2 = false;
	delta_em.hdr.flags &= ~(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
	if (delta_em.part_owners == NULL)
		delta_em.hdr.flags &= ~(SIFT_SMETA_PART_ALIGNED | SIFT_SMETA_NATIVE_V3);

	sift_pcw_init(&delta_pcw, CurrentMemoryContext, pool_inline);
	if (ov != NULL)
		sift_pcontrib_cursor_init(&ov_pcur, ov);
	sift_pcontrib_cursor_init(&old_pcur, old);
	sift_pcontrib_cursor_init(&fresh_pcur, fresh);
	dst = sift_emit_stream_begin(job->spec.delta_out, NULL, &delta_em, pool_inline, CurrentMemoryContext);
	key_cx = sift_mem_allocset_create(CurrentMemoryContext, "scope delta journal key");
	while (ovi < ov_nkeys || ip < job->nplans)
	{
		SiftScopeL2Root ovbuf = {0};
		const SiftScopeL2Root *ovr = ovi < ov_nkeys ? sift_scope_root_at(ov, ovi, &ovbuf) : NULL;
		const SiftKeyPlan *pl = ip < job->nplans ? &job->plans[ip] : NULL;
		MemoryContext prev_cx = MemoryContextSwitchTo(key_cx);

		CHECK_FOR_INTERRUPTS();
		if (pl == NULL || (ovr != NULL && ovr->scope_key < pl->key))
		{
			sift_join_rec_copy_stream(dst, ov, ovi, ovr, NULL, NULL);
			sift_pcw_copy_key_filtered(&delta_pcw, out_keys, ov, ovr, ovi, NULL, 0, &ov_pcur, true);
			out_keys++;
			ovi++;
		}
		else
		{
			const SiftScopeL2Root *f = NULL;
			SiftScopeL2Root fbuf = {0};
			SiftKeyPlan kp = *pl;

			while (fresh_ik < fresh->hdr.nkeys)
			{
				const SiftScopeL2Root *cand = sift_scope_root_at(fresh, fresh_ik, &fbuf);

				if (cand->scope_key >= pl->key)
				{
					if (cand->scope_key == pl->key)
						f = cand;
					break;
				}
				fresh_ik++;
			}
			ip++;
			sift_refresh_kept_load(job, &kp);
			if (sift_refresh_join_key_stream(dst, job, fresh, &kp, pl->old_ord, f, wide, NULL, NULL))
			{
				sift_pcw_copy_key_filtered(&delta_pcw, out_keys, old, pl->old, pl->old_ord,
										   pl->rebuilt_parts, pl->nrebuilt_parts,
										   &old_pcur, f == NULL && pl->npatched_pcontrib == 0);
				for (uint32 pi = 0; pi < pl->npatched_pcontrib; pi++)
					sift_pcw_add_bytes(&delta_pcw, out_keys, pl->patched_pcontrib[pi].part_id,
									   pl->patched_pcontrib[pi].bytes, pl->patched_pcontrib[pi].len);
				if (f != NULL)
					sift_pcw_copy_key_filtered(&delta_pcw, out_keys, fresh, f, sift_scope_root_ordinal(fresh, f),
											   NULL, 0, &fresh_pcur, false);
				out_keys++;
			}
		}
		MemoryContextSwitchTo(prev_cx);
		MemoryContextReset(key_cx);
	}
	MemoryContextDelete(key_cx);
	sift_pcw_finish(&delta_pcw, job->spec.shape, job->spec.time_leaf >= 0,
					(old->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0, true, &delta_em.part_contrib);
	sift_emit_stream_finish(dst, &delta_em);
	sift_pcw_close(&delta_pcw);
	if (out_keys == 0 || job->spec.delta_out->len == 0)
	{
		resetStringInfo(job->spec.delta_out);
		return false;
	}
	return true;
}

void
sift_refresh_run(SiftRefreshJob *job, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats)
{
	const SiftScopeMeta *old = job->old;
	uint32		nl0 = old->hdr.nl0_slices,
				base,
				tomb = 0,
				ik = 0,
				ip = 0,
				live_old;
	uint64		live_granules = 0;
	bool	   *dead = palloc0(Max(nl0, 1));
	const SiftSliceSwap **swap = sift_scope_slice_swaps(job->plans, job->nplans, nl0);
	bool		renumber,
				wide = job->total_granules > SIFT_TOPK_COMPACT_GRANS;
	uint32	   *rank = palloc(sizeof(uint32) * Max(nl0, 1)),
			   *off = palloc0(sizeof(uint32) * (job->sub->nkeys + 1)),
			   *mgidx;
	uint64		total_mask = 0;
	const SiftKeyPlan **by_ord = palloc0(sizeof(*by_ord) * Max(job->sub->nkeys, 1));
	SiftScopeBuildSpec bs = job->spec;
	SiftScopeBuild *b;
	SiftScopePool scratch_pool;
	SiftScopeWrite scratch_out;
	bool		own_scratch = bs.scratch == NULL;
	SiftScopePool pool;
	SiftScopeMeta fresh;
	SiftScopeGranMask mask;
	SiftEmitStream *st;
	MemoryContext key_cx;
	SiftScopePool entries_pool;
	uint32		nentries = 0;
	SiftEmit	em;
	uint64		pool_inline = sift_refresh_pool_inline(&job->spec);

	SIFT_INVARIANT(Max(job->spec.ntopk_rings, 1) == old->ntopk_rings, "scope refresh: %u rings against the %u of the object", job->spec.ntopk_rings, old->ntopk_rings);
	SIFT_INVARIANT((job->spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) == (old->hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) &&
				   ((job->spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) == 0 || job->spec.null_filter_leaf == sift_scope_null_filter_leaf(old)),
				   "scope refresh: the null filter of the spec is not the object's");
	job->base_order = sift_scope_parts_base_order(job->parts, job->nparts);
	for (uint32 i = 0; i < job->nparts; i++)
		if (job->parts[i].part_gen != 0)
			live_granules += job->parts[i].ngranules;
	for (uint32 i = 0; i < nl0; i++)
		dead[i] = sift_scope_slice_at(old, i, &(SiftScopeL0SliceEntry) {0})->cube_len == 0;
	for (uint32 p = 0; p < job->nplans; p++)
		for (uint32 i = 0; i < job->plans[p].ndead; i++)
			dead[job->plans[p].dead_slices[i]] = true;
	if (job->new_l0_slices == 0)
		for (base = nl0; base > 0 && dead[base - 1]; base--)
			;
	else
		base = nl0;
	for (uint32 i = 0, live = 0; i < base; i++)
	{
		tomb += dead[i];
		rank[i] = live;
		live += !dead[i];
	}
	live_old = base - tomb;
	renumber = job->new_l0_slices == 0 && tomb > live_old;
	if (!renumber)
	{
		pfree(rank);
		rank = NULL;
	}

	for (uint32 p = 0; p < job->nplans; p++)
	{
		int32		ord = sift_spm_key_ordinal(job->sub, job->plans[p].key);

		if (ord >= 0)
			by_ord[ord] = &job->plans[p];
	}
	for (uint32 o = 0; o < job->sub->nkeys; o++)
	{
		uint32		nm = by_ord[o] == NULL ? 0 : by_ord[o]->nmask;

		total_mask += nm;
		if (total_mask > UINT32_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope refresh granule mask exceeds %u entries", UINT32_MAX),
							errhint("Run a full summary rebuild or reduce dirty keys per refresh.")));
		off[o + 1] = (uint32) total_mask;
	}
	/* check-memory: allow refresh granule mask follows dirty keys and their granules */
	mgidx = MemoryContextAllocHuge(CurrentMemoryContext, sizeof(uint32) * Max(total_mask, (uint64) 1));
	for (uint32 o = 0; o < job->sub->nkeys; o++)
		if (by_ord[o] != NULL && by_ord[o]->nmask > 0)
			memcpy(mgidx + off[o], by_ord[o]->mask, sizeof(uint32) * by_ord[o]->nmask);
	mask = (SiftScopeGranMask) {off, mgidx, job->all_lo, job->all_hi};

	bs.slice_base = base + job->new_l0_slices;
	bs.flags |= old->hdr.flags & SIFT_SMETA_L1_MEAS_ONLY;
	bs.l1_full_shape = job->all_hi > job->all_lo &&
		(old->hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 &&
		sift_shape_needs_pcontrib(job->spec.shape);
	if (job->nretired_gens == 0 && job->all_lo == job->all_hi)
		bs.flags &= ~SIFT_SMETA_ENTITY_MONTH;
	else if (old->hdr.flags & SIFT_SMETA_ENTITY_MONTH)
		bs.flags |= SIFT_SMETA_ENTITY_MONTH;
	else
		bs.flags &= ~SIFT_SMETA_ENTITY_MONTH;
	if (own_scratch)
	{
		sift_scpool_init(&scratch_pool, CurrentMemoryContext, pool_inline);
		scratch_out = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = &scratch_pool, .read = sift_scpool_read};
		bs.output = &scratch_out;
	}
	else
		bs.output = job->spec.scratch;
	b = sift_scope_build_begin(&bs, job->sub);
	sift_scope_build_seed_dict(b, old);
	for (uint32 o = 0; o < job->nparts; o++)
	{
		const uint32 i = job->base_order[o];
		const uint32 base = sift_scope_build_add_part_owned(b, job->parts[i].part_gen, job->parts[i].ngranules,
															job->part_ids != NULL ? job->part_ids[i] : 0);

		SIFT_INVARIANT(base == job->parts[i].base_granule_idx, "scope refresh: part %u at granule %u, its base is %u",
					   i, base, job->parts[i].base_granule_idx);
		if (job->part_phys_first != NULL)
			sift_scope_build_set_last_phys_first(b, job->part_phys_first[i]);
	}
	sift_scope_build_set_mask(b, &mask);
	sift_scope_build_pass_list(b, src, job->pass, job->npass);
	sift_scope_build_end(b, NULL, stats);
	if (stats != NULL)
		stats->granules += job->sub_granules;
	pfree(off);
	pfree(mgidx);
	pfree(by_ord);
	const SiftScopeSection rebuilt = {.len = bs.output->len, .read = bs.output->read, .arg = bs.output->arg};
	SIFT_INVARIANT(sift_scope_meta_open_range(&fresh, &rebuilt, 0), "scope refresh: the rebuilt nodes do not open");

	sift_scpool_init(&pool, CurrentMemoryContext, pool_inline);
	sift_scpool_init_entries(&entries_pool, CurrentMemoryContext);
	pool.borrow_source = job->spec.output == NULL ? NULL : job->spec.output->borrow_source;
	for (uint32 i = 0; i < base; i++)
	{
		SiftScopeL0SliceEntry e = *sift_scope_slice_at(old, i, &(SiftScopeL0SliceEntry) {0});

		if (dead[i] && renumber)
			continue;
		if (dead[i])
			e = (SiftScopeL0SliceEntry) {0};
		else if (swap[i] != NULL)
		{
			e = swap[i]->entry;
			sift_scpool_append(&pool, swap[i]->bytes, e.cube_len);
		}
		else
		{
			const uint64 off = sift_scope_l0_cube_off(old, i, &e);

			if (!sift_scpool_borrow(&pool, &old->l0, off, e.cube_len))
				sift_scpool_append_section(&pool, &old->l0, off, e.cube_len);
		}
		e.cube_off = (uint32) (pool.len - e.cube_len);
		sift_scpool_append(&entries_pool, &e, sizeof(e));
		nentries++;
	}
	pfree(dead);
	pfree(swap);
	if (job->new_l0_slices > 0)
	{
		const SiftSliceSwap **added = palloc0(sizeof(*added) * job->new_l0_slices);

		for (uint32 p = 0; p < job->nplans; p++)
			for (uint32 i = 0; i < job->plans[p].nslices; i++)
			{
				const SiftSliceSwap *sw = &job->plans[p].slices[i];

				if (sw->slice_id >= base)
					added[sw->slice_id - base] = sw;
			}
		for (uint32 i = 0; i < job->new_l0_slices; i++)
		{
			SiftScopeL0SliceEntry e = added[i]->entry;

			sift_scpool_append(&pool, added[i]->bytes, e.cube_len);
			e.cube_off = (uint32) (pool.len - e.cube_len);
			sift_scpool_append(&entries_pool, &e, sizeof(e));
			nentries++;
		}
		pfree(added);
	}
	for (uint32 i = 0; i < fresh.hdr.nl0_slices; i++)
	{
		SiftScopeL0SliceEntry e = *sift_scope_slice_at(&fresh, i, &(SiftScopeL0SliceEntry) {0});

		sift_scpool_append_section(&pool, &fresh.l0, sift_scope_l0_cube_off(&fresh, i, &e), e.cube_len);
		e.cube_off = (uint32) (pool.len - e.cube_len);
		sift_scpool_append(&entries_pool, &e, sizeof(e));
		nentries++;
	}

	memset(&em, 0, sizeof(em));
	em.hdr = old->hdr;
	em.hdr.flags = (em.hdr.flags & ~SIFT_SMETA_DICT64) | (fresh.hdr.flags & SIFT_SMETA_DICT64);
	em.pairs = job->pairs;
	if (job->nchanged == 0 && old->pair_ckpt_v2.len > 0)
		em.pair_ckpt_v2 = old->pair_ckpt_v2;
	em.map_meas = &old->map_meas;
	em.base_bins = old->has_base_bins ? &old->base_bins : NULL;
	em.list_meas = &old->list_meas;
	em.absorbed = job->spec.absorbed;
	em.hdr.meta_epoch = job->spec.meta_epoch;
	em.hdr.schema_hash = job->spec.schema_hash;
	em.hdr.nparts = job->nparts;
	em.hdr.total_granules = job->total_granules;
	em.hdr.max_part_gen = job->max_part_gen;
	memcpy(em.hdr.stamps, job->spec.stamps, sizeof(em.hdr.stamps));
	em.parts = job->parts;
	em.part_owners = job->part_ids;
	em.part_phys_first = job->part_phys_first;
	em.l0 = sift_scpool_section(&pool);
	em.l0_entries = NULL;
	em.l0_entries_sec = sift_scpool_section(&entries_pool);
	em.l0_nentries = nentries;
	em.dict = (fresh.dict.len == old->dict.len && old->dict.len > 0) ? old->dict : fresh.dict;
	em.dim_desc = old->dim_desc;
	em.ndims_meta = old->ndims_meta;
	em.rollup_def = old->rollup_def;
	em.nrollups_meta = old->nrollups_meta;
	if (old->ent_route.len != 0 || fresh.ent_route.len != 0)
	{
		em.route_merge = true;
		em.route_a = old->ent_route;
		em.route_b = fresh.ent_route;
		em.retired_gens = job->retired_gens;
		em.nretired_gens = job->nretired_gens;
		em.route_max_gen = job->max_part_gen;
	}

	em.legacy_f2 = job->spec.legacy_f2;
	em.opt_stream_v2 = job->spec.opt_stream_v2;
	const bool	track_pcontrib = job->part_ids != NULL &&
		(old->hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 &&
		sift_shape_needs_pcontrib(job->spec.shape) &&
		sift_part_ids_has_multi(job->part_ids, job->nparts);

	if (old->topk_packed && !sift_scope_meta_ensure_topk((SiftScopeMeta *) old))
		SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: malformed topk section"));
	if (sift_refresh_try_patch(job, old, &fresh, &em, renumber, track_pcontrib, wide, pool_inline) ||
		sift_refresh_try_delta_journal(job, old, &fresh, &em, renumber, track_pcontrib, wide, pool_inline))
	{
		sift_scpool_close(&pool);
		sift_scpool_close(&entries_pool);
		if (rank != NULL)
			pfree(rank);
		sift_scope_meta_close(&fresh);
		if (own_scratch)
			sift_scpool_close(&scratch_pool);
		pfree(job->base_order);
		job->base_order = NULL;
		return;
	}
	st = sift_emit_stream_begin(out, job->spec.output, &em, pool_inline, CurrentMemoryContext);
	if (!em.legacy_f2 && (old->dset_streams.len > 0 || old->lazy_groups.len > 0) &&
		old->hdr.nkeys > 0 && job->nplans * 2 < old->hdr.nkeys)
		sift_opt_writers_seed(sift_emit_stream_opt(st), old);
	/* SEC_SCOPE_L0_SLICE is already emitted; release L0 pools before per-key work */
	sift_scpool_close(&pool);
	sift_scpool_close(&entries_pool);
	em.l0 = (SiftScopeSection) {0};
	em.l0_entries = NULL;
	em.l0_entries_sec = (SiftScopeSection) {0};

	SiftPartContribWriter pcw = {0};
	SiftPcontribCursor old_pcur = {0},
				ov_pcur = {0},
				fresh_pcur = {0};
	uint32		out_ord = 0,
				trim_step = 0;

	if (track_pcontrib)
	{
		sift_pcw_init(&pcw, CurrentMemoryContext, pool_inline);
		sift_pcontrib_cursor_init(&old_pcur, old);
		if (old->delta_overlay != NULL)
			sift_pcontrib_cursor_init(&ov_pcur, old->delta_overlay);
	}
	{
		SecCursor	fresh_curs[10];
		SiftScopeSection *fresh_secs[10] = {
			&fresh.l1, &fresh.l2, &fresh.keydir, &fresh.topk, &fresh.monthmap,
			&fresh.dayblocks, &fresh.excl, &fresh.l2_year, &fresh.part_cubes, &fresh.key_part_route
		};
		uint32		fresh_ik = 0;

		memset(fresh_curs, 0, sizeof(fresh_curs));
		for (uint32 ci = 0; ci < 10; ci++)
			sec_cursor_wrap(&fresh_curs[ci], fresh_secs[ci]);
		if (track_pcontrib)
			sift_pcontrib_cursor_init(&fresh_pcur, &fresh);
	key_cx = sift_mem_allocset_create(CurrentMemoryContext, "scope refresh key");
	while (ik < old->hdr.nkeys || ip < job->nplans)
	{
		const SiftScopeL2Root *o = ik < old->hdr.nkeys ? sift_scope_root_at(old, ik, &(SiftScopeL2Root) {0}) : NULL;
		const SiftKeyPlan *pl = ip < job->nplans ? &job->plans[ip] : NULL;
		MemoryContext prev_cx = MemoryContextSwitchTo(key_cx);
		SliceRank	sr = {rank, base, live_old};
		SiftJoinRefFn ref_fn = renumber ? ranked_ref : NULL;

		CHECK_FOR_INTERRUPTS();
		if (pl == NULL || (o != NULL && o->scope_key < pl->key))
		{
			SiftScopeL2Root ovbuf = {0};
			uint32		ov_ord = UINT32_MAX;
			const SiftScopeL2Root *ovr = old->delta_overlay != NULL
				? sift_scope_l2_find_ord(old->delta_overlay, o->scope_key, &ovbuf, &ov_ord) : NULL;

			if (ovr != NULL)
				sift_join_rec_copy_stream(st, old->delta_overlay, ov_ord, ovr, ref_fn, &sr);
			else
				sift_join_rec_copy_stream(st, old, ik, o, ref_fn, &sr);
			if (track_pcontrib)
			{
				if (ovr != NULL)
					sift_pcw_copy_key_filtered(&pcw, out_ord, old->delta_overlay, ovr, ov_ord, NULL, 0, &ov_pcur, true);
				else
					sift_pcw_copy_key_filtered(&pcw, out_ord, old, o, ik, NULL, 0, &old_pcur, true);
			}
			out_ord++;
			ik++;
		}
		else
		{
			const SiftScopeL2Root *f = NULL;
			SiftScopeL2Root fbuf = {0};

			while (fresh_ik < fresh.hdr.nkeys)
			{
				const SiftScopeL2Root *cand = sift_scope_root_at(&fresh, fresh_ik, &fbuf);

				if (cand->scope_key >= pl->key)
				{
					if (cand->scope_key == pl->key)
						f = cand;
					break;
				}
				fresh_ik++;
			}
			const bool	same = o != NULL && o->scope_key == pl->key;
			const uint32 o_ord = ik;
			const SiftScopeMeta *src_old = pl->from_overlay ? old->delta_overlay : old;
			const SiftScopeL2Root *src_root = pl->from_overlay ? pl->old : o;
			const uint32 src_ord = pl->from_overlay ? pl->old_ord : o_ord;
			SiftPcontribCursor *src_pcur = pl->from_overlay ? &ov_pcur : &old_pcur;
			SiftKeyPlan kp = *pl;

			if (same)
				ik++;
			ip++;
			sift_refresh_kept_load(job, &kp);
			if (same && f == NULL && pl->ndrop == 0 && pl->kept_cube == NULL)
			{
				sift_join_rec_copy_stream(st, src_old, src_ord, src_root, ref_fn, &sr);
				if (track_pcontrib)
					sift_pcw_copy_key_filtered(&pcw, out_ord, src_old, src_root, src_ord, NULL, 0, src_pcur, true);
				out_ord++;
			}
			else if (sift_refresh_join_key_stream(st, job, &fresh, &kp, same ? o_ord : UINT32_MAX, f, wide, ref_fn, &sr))
			{
				if (track_pcontrib)
				{
					if (same)
					{
						sift_pcw_copy_key_filtered(&pcw, out_ord, src_old, src_root, src_ord, pl->rebuilt_parts, pl->nrebuilt_parts,
												   src_pcur, f == NULL && pl->npatched_pcontrib == 0);
						for (uint32 pi = 0; pi < pl->npatched_pcontrib; pi++)
							sift_pcw_add_bytes(&pcw, out_ord, pl->patched_pcontrib[pi].part_id,
											   pl->patched_pcontrib[pi].bytes, pl->patched_pcontrib[pi].len);
					}
					if (f != NULL)
						sift_pcw_copy_key_filtered(&pcw, out_ord, &fresh, f, sift_scope_root_ordinal(&fresh, f),
												   NULL, 0, &fresh_pcur, !same);
				}
				out_ord++;
			}
		}
		MemoryContextSwitchTo(prev_cx);
		MemoryContextReset(key_cx);
		if ((++trim_step & 255U) == 0)
			sift_scope_meta_trim(old);
	}
		for (uint32 ci = 0; ci < 10; ci++)
		{
			bool		used = false;

			for (int si = 0; si < SIFT_SCOPE_SPILL_SLOTS_DEFAULT; si++)
				if (fresh_curs[ci].buf[si] != NULL)
				{
					pfree(fresh_curs[ci].buf[si]);
					used = true;
				}
			if (used)
				*fresh_secs[ci] = fresh_curs[ci].base;
		}
	}
	if (track_pcontrib)
		sift_pcw_finish(&pcw, job->spec.shape, job->spec.time_leaf >= 0, (old->hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0, true, &em.part_contrib);
	MemoryContextDelete(key_cx);
	if (rank != NULL)
		pfree(rank);

	{
		SiftScopePool em_pool = {0};
		bool		have_em_pool = false;

		if (old->hdr.flags & SIFT_SMETA_ENTITY_MONTH)
		{
			const uint64 added_grans = (uint64) (job->all_hi - job->all_lo);
			const bool	old_dm = (old->hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0;
			const bool	fresh_dm = (fresh.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0;

			if (sift_em_has_unowned(&old->entity_month))
			{
				have_em_pool = (added_grans == 0 || (fresh.hdr.flags & SIFT_SMETA_ENTITY_MONTH)) &&
					sift_refresh_part_local_em(job, &fresh, src, added_grans, pool_inline, &em_pool, true);
				em_finish_pool(&em, &em_pool, have_em_pool, old_dm && (added_grans == 0 || fresh_dm));
			}
			else if (job->nretired_gens == 0 && added_grans == 0)
				em.entity_month = old->entity_month;
			else if (job->nretired_gens == 0 && (fresh.hdr.flags & SIFT_SMETA_ENTITY_MONTH))
			{
				if (fresh.entity_month.len > 0 && old->entity_month.len > 0)
				{
					const SiftScopeSection em_secs[2] = {old->entity_month, fresh.entity_month};
					SiftScopeWrite em_wr;

					sift_scpool_init(&em_pool, CurrentMemoryContext, pool_inline);
					em_pool.borrow_source = job->spec.output != NULL ? job->spec.output->borrow_source : NULL;
					have_em_pool = true;
					em_wr = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = &em_pool, .read = sift_scpool_read, .borrow = sift_scpool_borrow};
					sift_em_merge_sections(em_secs, 2, &em_wr);
					em.entity_month = sift_scpool_section(&em_pool);
					if (!(old_dm && fresh_dm))
						em.hdr.flags &= ~SIFT_SMETA_EM_DAY_MASKS;
				}
				else if (fresh.entity_month.len > 0)
				{
					em.entity_month = fresh.entity_month;
					if (fresh_dm)
						em.hdr.flags |= SIFT_SMETA_EM_DAY_MASKS;
					else
						em.hdr.flags &= ~SIFT_SMETA_EM_DAY_MASKS;
				}
				else
					em.entity_month = old->entity_month;
			}
			else if (live_granules == added_grans && (fresh.hdr.flags & SIFT_SMETA_ENTITY_MONTH))
			{
				em.entity_month = fresh.entity_month;
				if (fresh_dm)
					em.hdr.flags |= SIFT_SMETA_EM_DAY_MASKS;
				else
					em.hdr.flags &= ~SIFT_SMETA_EM_DAY_MASKS;
			}
			else if (live_granules > added_grans &&
					 (added_grans == 0 || (fresh.hdr.flags & SIFT_SMETA_ENTITY_MONTH)))
			{
				have_em_pool = sift_refresh_partial_em(job, &fresh, src, live_granules - added_grans, added_grans, pool_inline, &em_pool);
				em_finish_pool(&em, &em_pool, have_em_pool, old_dm && (added_grans == 0 || fresh_dm));
			}
			else
				em.hdr.flags &= ~(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
		}
		SiftScopePool mp_pool = {0};

		sift_scpool_init(&mp_pool, CurrentMemoryContext, pool_inline);
		if (!sift_mpost_refresh_merge(old, &fresh, job, &mp_pool, &em.member_postings))
			SIFT_DAMAGE_INDEX(NULL, errmsg("corrupt scope object: malformed member postings section"));
		sift_emit_stream_finish(st, &em);
		sift_scpool_close(&mp_pool);
		if (track_pcontrib)
			sift_pcw_close(&pcw);
		if (have_em_pool)
			sift_scpool_close(&em_pool);
	}
	sift_scope_meta_close(&fresh);
	if (own_scratch)
		sift_scpool_close(&scratch_pool);
	pfree(job->base_order);
	job->base_order = NULL;
}
