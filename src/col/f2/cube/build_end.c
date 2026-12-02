/*
 * col/f2/cube/build_end.c - finalization of a scope summary build: sorts L1 nodes,
 * spills/unspills L2 month & day cubes, builds yearly rollups and entity-month summary,
 * and emits the v2 scope object. Portable (core/host.h only).
 */
/* check-memory: allow-allocs arrays follow keys and L1 nodes of one build */
#include "core/host.h"

#include "core/cmp.h"
#include "core/memtrack.h"
#include "col/f2/cube/build_int.h"

static int
node_cmp(const void *a, const void *b)
{
	const NodeRec *x = a,
			   *y = b;

	if (x->pm_ord != y->pm_ord)
		return x->pm_ord < y->pm_ord ? -1 : 1;
	if (x->d.member_lo != y->d.member_lo)
		return x->d.member_lo < y->d.member_lo ? -1 : 1;
	return x->first_arrival < y->first_arrival ? -1 : x->first_arrival > y->first_arrival;
}

void
sift_scope_build_end(SiftScopeBuild *b, StringInfo out, SiftScopeBuildStats *stats)
{
	uint32		nrecs = 0,
				n = 0;
	SiftKeyRec *recs;
	SiftEmit	em;
	SiftScopeSection l1_sec;
	bool		wide = b->total_granules > SIFT_TOPK_COMPACT_GRANS;
	bool		has_time = b->spec.time_leaf >= 0;
	MemoryContext old = MemoryContextSwitchTo(b->mcxt);
	SiftScopePool em_pool = {0};
	bool		have_em_pool = false;
	Size		recs_bytes;

	for (uint32 i = 0; i < b->pm->nkeys; i++)
		if (b->acc[i] != NULL && b->acc[i]->nrefs > 0)
			sift_sbld_flush_l1(b, b->acc[i], true);
	qsort(b->nodes, b->nnodes, sizeof(NodeRec), node_cmp);
	l1_sec = sift_scpool_section(&b->l1pool);
	recs_bytes = (Size) sizeof(*recs) * Max(b->nactive, 1);
	/* check-memory: allow key record array follows active scope keys of one build */
	recs = MemoryContextAllocHuge(CurrentMemoryContext, recs_bytes);
	memset(recs, 0, recs_bytes);
	for (uint32 i = 0; i < b->pm->nkeys; i++)
	{
		KeyAcc	   *k = b->acc[i];
		SiftKeyRec *r;
		uint32		first = n;
		uint32	   *remap = palloc(sizeof(uint32) * Max(k == NULL ? 1 : k->narrivals, 1));
		uint32		final = 0;
		StringInfoData mm,
					l2;

		CHECK_FOR_INTERRUPTS();
		if (k == NULL)
			continue;
		r = &recs[nrecs++];
		while (n < b->nnodes && b->nodes[n].pm_ord == i)
			n++;
		r->nnodes = n - first;
		r->nodes = palloc0(sizeof(SiftKeyNodeRec) * r->nnodes);
		for (uint32 j = 0; j < r->nnodes; j++)
		{
			const NodeRec *nd = &b->nodes[first + j];

			r->nodes[j].node = nd->d;
			r->nodes[j].block = l1_sec.p != NULL ? l1_sec.p + nd->block_off : NULL;
			r->nodes[j].sec = l1_sec.p != NULL ? NULL : &l1_sec;
			r->nodes[j].block_len = nd->block_len;
			r->nodes[j].block_off = nd->block_off;
			for (uint32 q = 0; q < nd->d.nrefs; q++)
				remap[nd->first_arrival + q] = final++;
		}
		r->root.scope_key = k->scope_key;
		r->root.member_count = (uint32) Min(k->member_total, UINT32_MAX);
		r->root.key_epoch = b->spec.meta_epoch;
		if (has_time)
			r->root.flags |= SIFT_L2_NULL_TIME_KNOWN | (k->has_null_time ? SIFT_L2_HAS_NULL_TIME : 0);
		sift_sbld_unspill(b, k);
		r->root.row_count = k->l2_all.row_count;
		r->root.time_min = k->l2_all.has_time ? k->l2_all.time_min : 0;
		r->root.time_max = k->l2_all.has_time ? k->l2_all.time_max : 0;
		if (r->nnodes == 1)
			r->root.flags |= SIFT_L2_SINGLE_L1;
		if (k->l2_months.n > 0)
			r->root.flags |= SIFT_L2_HAS_MONTHS;
		initStringInfo(&l2);
		sift_l2_block(&l2, &r->root, &k->l2_all, &k->l2_months);
		r->l2block = l2.data;
		r->l2block_len = l2.len;
		r->l2block_off = 0;
		r->root.all_cube_off = 0;
		if (has_time)
		{
			r->l2_years = palloc(sizeof(SiftScopeYearTable));
			sift_syear_from_months(r->l2_years, b->spec.shape, &k->l2_months);
			r->l2_days = &k->l2_days;
		}
		if (k->excl != NULL && k->excl->all.row_count > 0)
		{
			r->excl = palloc0(sizeof(SiftKeyExcl));
			r->excl->all = k->excl->all;
			r->excl->months = k->excl->months;
			r->excl->days = k->excl->days;
			sift_syear_from_months(&r->excl->years, b->spec.shape, &k->excl->months);
		}
		{
			bool		any = false;

			for (uint32 q = 0; q < b->nrings; q++)
				any |= k->ring[q].n > 0;
			if (any)
			{
				StringInfoData slot;

				initStringInfo(&slot);
				sift_rings_write(k->ring, b->nrings, 0, wide, &slot, &r->root);
				if (r->excl != NULL)
					sift_rings_excl_masks(k->ring, b->nrings, r->excl->ring_excl_mask);
				r->topk = slot.data;
				r->topk_wide = wide;
			}
			for (uint32 q = 0; q < b->nrings; q++)
				sift_topk_release(&k->ring[q]);
		}
		if (k->mmap.n > 0 && final > 1)
		{
			initStringInfo(&mm);
			sift_mmap_write(&k->mmap, k->narrivals, remap, &mm);
			r->monthmap = mm.data;
			r->root.monthmap_len = mm.len;
			r->root.flags |= SIFT_L2_HAS_MONTHMAP;
		}
		pfree(remap);
		sift_scube_free(&k->l2_all);
		sift_smonth_free(&k->l2_months);
		sift_mmap_free(&k->mmap);
	}
	if (b->spills != NULL)
		BufFileClose(b->spills);
	memset(&em, 0, sizeof(em));
	em.hdr.scope_ord = b->spec.scope_ord;
	em.map_meas = b->spec.map_meas;
	em.hdr.njournals = (b->spec.flags & SIFT_SMETA_TWO_HOP) ? 3 : 1;
	em.hdr.flags = b->spec.flags;
	em.hdr.member_leaf = b->spec.member_leaf;
	em.hdr.time_leaf = b->spec.time_leaf;
	em.hdr.nparts = b->nparts;
	em.hdr.total_granules = b->total_granules;
	em.hdr.max_part_gen = 0;
	for (uint32 i = 0; i < b->nparts; i++)
		em.hdr.max_part_gen = Max(em.hdr.max_part_gen, b->parts[i].part_gen);
	em.hdr.schema_hash = b->spec.schema_hash;
	em.hdr.meta_epoch = b->spec.meta_epoch;
	memcpy(em.hdr.stamps, b->spec.stamps, sizeof(em.hdr.stamps));
	if (b->spec.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL))
		em.hdr.reserved[1] = (uint64) b->spec.null_filter_leaf;
	if (b->nrings > 1)
	{
		SiftScopeTopKDesc d = {(uint8) b->nrings, (uint8) ((1U << b->nrings) - 1), {-1, -1, -1}};

		for (uint32 q = 1; q < b->nrings; q++)
			d.extra_leaf[q - 1] = b->spec.extra_leaf[q - 1];
		memcpy(&em.hdr.reserved[0], &d, sizeof(d));
	}
	if (b->homes.npart_recs > 0)
	{
		em.route_parts = b->homes.part_recs;
		em.route_nparts = b->homes.npart_recs;
	}
	else if (b->homes.nhomes > 0)
	{
		em.route_homes = b->homes.homes;
		em.route_nhomes = b->homes.nhomes;
	}
	em.dim_desc = b->spec.dim_desc;
	em.ndims_meta = b->spec.shape.ndims;
	em.rollup_def = b->spec.shape.rollup;
	em.nrollups_meta = b->spec.shape.nrollups;
	if (b->em != NULL)
	{
		uint64		em_limit = b->spec.pool_limit != 0 ? b->spec.pool_limit :
			sift_scope_inline_pool_cap((uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1));
		SiftScopeWrite em_wr = {.append = sift_scpool_write_cb, .arg = &em_pool};

		sift_scpool_init(&em_pool, b->mcxt, em_limit);
		have_em_pool = true;
		if (sift_em_finish(b->em, &em_wr))
			em.entity_month = sift_scpool_section(&em_pool);
		else
			em.hdr.flags &= ~SIFT_SMETA_ENTITY_MONTH;
	}
	else
		em.hdr.flags &= ~SIFT_SMETA_ENTITY_MONTH;
	em.parts = b->parts;
	em.pairs = b->mask == NULL ? b->pm : NULL;
	em.l0 = sift_scpool_section(&b->l0pool);
	em.l0_entries = b->slices;
	em.l0_nentries = b->nslices;
	em.dict_src = &b->dict;
	MemoryContextSwitchTo(old);
	sift_emit_object(out, b->spec.output, &em, recs, nrecs);
	if (have_em_pool)
		sift_scpool_close(&em_pool);
	sift_scpool_close(&b->l0pool);
	sift_scpool_close(&b->l1pool);
	if (stats != NULL)
		*stats = b->stats;
	MemoryContextDelete(b->mcxt);
}
