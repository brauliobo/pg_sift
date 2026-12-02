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

#include "core/cmp.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/wire.h"

static int
u32_cmp(const void *a, const void *b)
{
	return sift_cmp_u32(a, b);
}

void
sift_plan_drops(const SiftScopeMeta *old, SiftKeyPlan *p)
{
	uint32		cap = 0;

	p->drop = NULL;
	p->dead_slices = NULL;
	p->ndrop = p->ndead = 0;
	if (p->old == NULL)
		return;
	for (uint32 i = 0; i < p->old->l1_count; i++)
	{
		const SiftScopeL1Node *nd = sift_scope_node_at(old, p->old->l1_first + i, &(SiftScopeL1Node) {0});
		SiftScopeGranRef *refs;

		if (!p->dirty_node[i])
			continue;
		refs = palloc(sizeof(*refs) * nd->nrefs);
		sift_scope_node_refs(old, nd, refs);
		if (p->ndrop + nd->nrefs > cap)
		{
			cap = Max(cap * 2, p->ndrop + nd->nrefs);
			p->drop = p->drop == NULL ? palloc(sizeof(uint32) * cap) : repalloc(p->drop, sizeof(uint32) * cap);
			p->dead_slices = p->dead_slices == NULL ? palloc(sizeof(uint32) * cap) : repalloc(p->dead_slices, sizeof(uint32) * cap);
		}
		for (uint32 q = 0; q < nd->nrefs; q++)
		{
			p->drop[p->ndrop++] = refs[q].global_granule_idx;
			if (SIFT_SCOPE_REF_SLICED(refs[q].slice_id))
				p->dead_slices[p->ndead++] = refs[q].slice_id;
		}
		pfree(refs);
	}
	if (p->ndrop > 0)
		qsort(p->drop, p->ndrop, sizeof(uint32), u32_cmp);
}

/* ---------------------------------------------------------------------------
 * 1. A key joined: its nodes that stay and its nodes that were built again (join.c)
 * ------------------------------------------------------------------------- */

static bool
join_key(const SiftRefreshJob *job, const SiftScopeMeta *fresh, const SiftKeyPlan *plan, const SiftScopeL2Root *froot, bool wide, SiftKeyRec *rec)
{
	const SiftJoinSrc src[2] = {
		{.meta = job->old,.root = plan->old,.dirty_node = plan->dirty_node,.drop = plan->drop,.ndrop = plan->ndrop},
		{.meta = fresh,.root = froot}
	};

	return sift_join_key(&job->spec, plan->key, src, 2, NULL, job->old->ntopk_rings, wide, false, rec);
}

/* ---------------------------------------------------------------------------
 * 2. Level-0 slices: the live ones of the object numbered again, the rebuilt ones after them
 * ------------------------------------------------------------------------- */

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

/* ---------------------------------------------------------------------------
 * 3. The refresh
 * ------------------------------------------------------------------------- */

void
sift_refresh_run(const SiftRefreshJob *job, const SiftScopeGranSource *src, StringInfo out, SiftScopeBuildStats *stats)
{
	const SiftScopeMeta *old = job->old;
	uint32		nl0 = old->hdr.nl0_slices,
				base,
				tomb = 0,
				ik = 0,
				ip = 0,
				live_old;
	bool	   *dead = palloc0(Max(nl0, 1));
	bool		renumber,
				wide = job->total_granules > SIFT_TOPK_COMPACT_GRANS;
	uint32	   *rank = palloc(sizeof(uint32) * Max(nl0, 1)),
			   *off = palloc0(sizeof(uint32) * (job->sub->nkeys + 1)),
			   *mgidx;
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
	SiftScopeL0SliceEntry *entries;
	uint32		nentries = 0;
	SiftEmit	em;
	uint64		pool_inline = job->spec.pool_limit != 0 ? job->spec.pool_limit :
		sift_scope_inline_pool_cap((uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1));

	SIFT_INVARIANT(Max(job->spec.ntopk_rings, 1) == old->ntopk_rings, "scope refresh: %u rings against the %u of the object", job->spec.ntopk_rings, old->ntopk_rings);
	SIFT_INVARIANT((job->spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) == (old->hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) &&
				   ((job->spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) == 0 || job->spec.null_filter_leaf == sift_scope_null_filter_leaf(old)),
				   "scope refresh: the null filter of the spec is not the object's");
	for (uint32 i = 0; i < nl0; i++)
		dead[i] = sift_scope_slice_at(old, i, &(SiftScopeL0SliceEntry) {0})->cube_len == 0;
	for (uint32 p = 0; p < job->nplans; p++)
		for (uint32 i = 0; i < job->plans[p].ndead; i++)
			dead[job->plans[p].dead_slices[i]] = true;
	for (base = nl0; base > 0 && dead[base - 1]; base--)
		;
	for (uint32 i = 0, live = 0; i < base; i++)
	{
		tomb += dead[i];
		rank[i] = live;
		live += !dead[i];
	}
	live_old = base - tomb;
	renumber = tomb > live_old;

	for (uint32 p = 0; p < job->nplans; p++)
	{
		int32		ord = sift_spm_key_ordinal(job->sub, job->plans[p].key);

		if (ord >= 0)
			by_ord[ord] = &job->plans[p];
	}
	for (uint32 o = 0; o < job->sub->nkeys; o++)
		off[o + 1] = off[o] + (by_ord[o] == NULL ? 0 : by_ord[o]->nmask);
	mgidx = palloc(sizeof(uint32) * Max(off[job->sub->nkeys], 1));
	for (uint32 o = 0; o < job->sub->nkeys; o++)
		if (by_ord[o] != NULL && by_ord[o]->nmask > 0)
			memcpy(mgidx + off[o], by_ord[o]->mask, sizeof(uint32) * by_ord[o]->nmask);
	mask = (SiftScopeGranMask) {off, mgidx, job->all_lo, job->all_hi};

	bs.slice_base = base;
	if (job->nretired_gens > 0 && job->npass < job->total_granules)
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
	for (uint32 i = 0; i < job->nparts; i++)
		sift_scope_build_add_part(b, job->parts[i].part_gen, job->parts[i].ngranules);
	sift_scope_build_set_mask(b, &mask);
	sift_scope_build_pass_list(b, src, job->pass, job->npass);
	sift_scope_build_end(b, NULL, stats);
	const SiftScopeSection rebuilt = {.len = bs.output->len, .read = bs.output->read, .arg = bs.output->arg};
	SIFT_INVARIANT(sift_scope_meta_open_range(&fresh, &rebuilt, 0), "scope refresh: the rebuilt nodes do not open");

	sift_scpool_init(&pool, CurrentMemoryContext, pool_inline);
	/* check-memory: allow slice entry array follows the live and fresh level-0 slices */
	entries = MemoryContextAllocHuge(CurrentMemoryContext, sizeof(*entries) * Max(base + fresh.hdr.nl0_slices, 1));
	for (uint32 i = 0; i < base; i++)
	{
		SiftScopeL0SliceEntry e = *sift_scope_slice_at(old, i, &(SiftScopeL0SliceEntry) {0});

		if (dead[i] && renumber)
			continue;
		if (dead[i])
			e = (SiftScopeL0SliceEntry) {0};
		else
			sift_scpool_append_section(&pool, &old->l0, e.cube_off, e.cube_len);
		if (pool.len - e.cube_len > UINT32_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope refresh level-0 slice pool exceeds 4 GiB offset limit"),
							errhint("Use fewer keys per member or cluster the scope.")));
		e.cube_off = (uint32) (pool.len - e.cube_len);
		entries[nentries++] = e;
	}
	for (uint32 i = 0; i < fresh.hdr.nl0_slices; i++)
	{
		SiftScopeL0SliceEntry e = *sift_scope_slice_at(&fresh, i, &(SiftScopeL0SliceEntry) {0});

		sift_scpool_append_section(&pool, &fresh.l0, e.cube_off, e.cube_len);
		if (pool.len - e.cube_len > UINT32_MAX)
			ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
							errmsg("scope refresh level-0 slice pool exceeds 4 GiB offset limit"),
							errhint("Use fewer keys per member or cluster the scope.")));
		e.cube_off = (uint32) (pool.len - e.cube_len);
		entries[nentries++] = e;
	}

	memset(&em, 0, sizeof(em));
	em.hdr = old->hdr;
	em.hdr.flags = (em.hdr.flags & ~SIFT_SMETA_DICT64) | (fresh.hdr.flags & SIFT_SMETA_DICT64);
	em.pairs = job->pairs;
	em.map_meas = &old->map_meas;
	em.hdr.meta_epoch = job->spec.meta_epoch;
	em.hdr.schema_hash = job->spec.schema_hash;
	em.hdr.nparts = job->nparts;
	em.hdr.total_granules = job->total_granules;
	em.hdr.max_part_gen = job->max_part_gen;
	memcpy(em.hdr.stamps, job->spec.stamps, sizeof(em.hdr.stamps));
	em.parts = job->parts;
	em.l0 = sift_scpool_section(&pool);
	em.l0_entries = entries;
	em.l0_nentries = nentries;
	em.dict = fresh.dict;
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

	st = sift_emit_stream_begin(out, job->spec.output, &em, pool_inline);
	/* SEC_SCOPE_L0_SLICE is already emitted; release L0 pool & entries before per-key work */
	sift_scpool_close(&pool);
	pfree(entries);
	em.l0 = (SiftScopeSection) {0};
	em.l0_entries = NULL;

	key_cx = sift_mem_allocset_create(CurrentMemoryContext, "scope refresh key");
	while (ik < old->hdr.nkeys || ip < job->nplans)
	{
		const SiftScopeL2Root *o = ik < old->hdr.nkeys ? sift_scope_root_at(old, ik, &(SiftScopeL2Root) {0}) : NULL;
		const SiftKeyPlan *pl = ip < job->nplans ? &job->plans[ip] : NULL;
		MemoryContext prev_cx = MemoryContextSwitchTo(key_cx);
		SiftKeyRec	rec = {0};
		bool		emit = false;

		CHECK_FOR_INTERRUPTS();
		if (pl == NULL || (o != NULL && o->scope_key < pl->key))
		{
			sift_join_rec_copy(old, ik, o, &rec);
			emit = true;
			ik++;
		}
		else
		{
			const SiftScopeL2Root *f = sift_scope_l2_find(&fresh, pl->key, &(SiftScopeL2Root) {0});
			const bool	same = o != NULL && o->scope_key == pl->key;
			const uint32 o_ord = ik;

			if (same)
				ik++;
			ip++;
			if (same && f == NULL && pl->ndrop == 0)
			{
				sift_join_rec_copy(old, o_ord, o, &rec);
				emit = true;
			}
			else
				emit = join_key(job, &fresh, pl, f, wide, &rec);
		}
		if (emit)
		{
			if (renumber)
			{
				SliceRank	sr = {rank, base, live_old};

				for (uint32 j = 0; j < rec.nnodes; j++)
					if (rec.nodes[j].node.flags & SIFT_L1_HAS_IMPURE)
						sift_join_node_refs(&rec.nodes[j], ranked_ref, &sr);
			}
			sift_emit_stream_key(st, &rec);
			sift_key_rec_free(&rec, true);
		}
		MemoryContextSwitchTo(prev_cx);
		MemoryContextReset(key_cx);
	}
	MemoryContextDelete(key_cx);

	{
		SiftScopePool em_pool = {0};
		bool		have_em_pool = false;

		if (old->hdr.flags & SIFT_SMETA_ENTITY_MONTH)
		{
			if (job->nretired_gens == 0 && job->all_lo == job->all_hi)
				em.entity_month = old->entity_month;
			else if (job->nretired_gens == 0 && (fresh.hdr.flags & SIFT_SMETA_ENTITY_MONTH))
			{
				if (fresh.entity_month.len > 0 && old->entity_month.len > 0)
				{
					const SiftScopeSection em_secs[2] = {old->entity_month, fresh.entity_month};
					SiftScopeWrite em_wr;

					sift_scpool_init(&em_pool, CurrentMemoryContext, pool_inline);
					have_em_pool = true;
					em_wr = (SiftScopeWrite) {.append = sift_scpool_write_cb, .arg = &em_pool, .read = sift_scpool_read};
					sift_em_merge_sections(em_secs, 2, &em_wr);
					em.entity_month = sift_scpool_section(&em_pool);
				}
				else if (fresh.entity_month.len > 0)
					em.entity_month = fresh.entity_month;
				else
					em.entity_month = old->entity_month;
			}
			else if (job->npass == job->total_granules && (fresh.hdr.flags & SIFT_SMETA_ENTITY_MONTH))
				em.entity_month = fresh.entity_month;
			else
				em.hdr.flags &= ~SIFT_SMETA_ENTITY_MONTH;
		}
		sift_emit_stream_finish(st, &em);
		if (have_em_pool)
			sift_scpool_close(&em_pool);
	}
	sift_scope_meta_close(&fresh);
	if (own_scratch)
		sift_scpool_close(&scratch_pool);
	pfree(dead);
	pfree(rank);
	pfree(off);
	pfree(mgidx);
	pfree(by_ord);
}
