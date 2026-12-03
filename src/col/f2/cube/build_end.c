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
#include "col/f2/cube/emit_stream.h"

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

static void
release_key_acc(KeyAcc *k)
{
	sift_scube_free(&k->l1_all);
	sift_smonth_free(&k->l1_months);
	sift_sday_free(&k->l1_days);
	if (k->l1_excl != NULL)
	{
		sift_scube_free(&k->l1_excl->all);
		sift_smonth_free(&k->l1_excl->months);
		sift_sday_free(&k->l1_excl->days);
		pfree(k->l1_excl);
	}
	if (k->l1_rows.data != NULL)
		pfree(k->l1_rows.data);
	if (k->members != NULL)
		pfree(k->members);
	sift_scube_free(&k->l2_all);
	sift_smonth_free(&k->l2_months);
	sift_sday_free(&k->l2_days);
	if (k->excl != NULL)
	{
		sift_scube_free(&k->excl->all);
		sift_smonth_free(&k->excl->months);
		sift_sday_free(&k->excl->days);
		pfree(k->excl);
	}
	sift_mmap_free(&k->mmap);
	if (k->ring != NULL)
		pfree(k->ring);
	pfree(k);
}

void
sift_scope_build_end(SiftScopeBuild *b, StringInfo out, SiftScopeBuildStats *stats)
{
	uint32		n = 0;
	SiftEmit	em;
	SiftEmitStream *st;
	SiftScopeSection l1_sec;
	bool		wide = b->total_granules > SIFT_TOPK_COMPACT_GRANS;
	bool		has_time = b->spec.time_leaf >= 0;
	MemoryContext old = MemoryContextSwitchTo(b->mcxt);
	MemoryContext key_cx;
	SiftScopePool em_pool = {0};
	bool		have_em_pool = false;
	uint64		pool_limit = b->spec.pool_limit != 0 ? b->spec.pool_limit :
		sift_scope_inline_pool_cap((uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1));

	for (uint32 i = 0; i < b->pm->nkeys; i++)
		if (b->acc[i] != NULL && b->acc[i]->nrefs > 0)
			sift_sbld_flush_l1(b, b->acc[i], true);
	sift_mheap_free(&b->open);
	sift_mheap_free(&b->open_small);
	sift_mheap_free(&b->l2m_heap);
	if (b->open_size != NULL)
	{
		pfree(b->open_size);
		b->open_size = NULL;
	}
	if (b->l2m_size != NULL)
	{
		pfree(b->l2m_size);
		b->l2m_size = NULL;
	}
	if (b->slot_of_key != NULL)
	{
		pfree(b->slot_of_key);
		b->slot_of_key = NULL;
	}
	qsort(b->nodes, b->nnodes, sizeof(NodeRec), node_cmp);
	l1_sec = sift_scpool_section(&b->l1pool);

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

	em.l0 = sift_scpool_section(&b->l0pool);
	em.l0_entries = b->slices;
	em.l0_nentries = b->nslices;

	MemoryContextSwitchTo(old);
	st = sift_emit_stream_begin(out, b->spec.output, &em, pool_limit);
	MemoryContextSwitchTo(b->mcxt);
	/* SEC_SCOPE_L0_SLICE is already written; close l0pool & slices before per-key work */
	sift_scpool_close(&b->l0pool);
	if (b->slices != NULL)
	{
		pfree(b->slices);
		b->slices = NULL;
	}
	em.l0 = (SiftScopeSection) {0};
	em.l0_entries = NULL;

	key_cx = sift_mem_allocset_create(b->mcxt, "scope build end key");
	for (uint32 i = 0; i < b->pm->nkeys; i++)
	{
		KeyAcc	   *k = b->acc[i];
		SiftKeyRec	rec = {0};
		SiftScopeYearTable l2_years = {0};
		SiftKeyExcl excl_rec = {0};
		uint32		first = n,
					final = 0;
		uint32	   *remap;
		StringInfoData mm = {0},
					l2 = {0},
					slot = {0};
		MemoryContext prev_cx;

		CHECK_FOR_INTERRUPTS();
		if (k == NULL)
			continue;
		prev_cx = MemoryContextSwitchTo(key_cx);
		remap = palloc(sizeof(uint32) * Max(k->narrivals, 1));
		while (n < b->nnodes && b->nodes[n].pm_ord == i)
			n++;
		rec.nnodes = n - first;
		rec.nodes = palloc0(sizeof(SiftKeyNodeRec) * Max(rec.nnodes, 1));
		for (uint32 j = 0; j < rec.nnodes; j++)
		{
			const NodeRec *nd = &b->nodes[first + j];

			rec.nodes[j].node = nd->d;
			rec.nodes[j].block = l1_sec.p != NULL ? l1_sec.p + nd->block_off : NULL;
			rec.nodes[j].sec = l1_sec.p != NULL ? NULL : &l1_sec;
			rec.nodes[j].block_len = nd->block_len;
			rec.nodes[j].block_off = nd->block_off;
			for (uint32 q = 0; q < nd->d.nrefs; q++)
				remap[nd->first_arrival + q] = final++;
		}
		rec.root.scope_key = k->scope_key;
		rec.root.member_count = (uint32) Min(k->member_total, UINT32_MAX);
		rec.root.key_epoch = b->spec.meta_epoch;
		if (has_time)
			rec.root.flags |= SIFT_L2_NULL_TIME_KNOWN | (k->has_null_time ? SIFT_L2_HAS_NULL_TIME : 0);
		sift_sbld_unspill(b, k);
		rec.root.row_count = k->l2_all.row_count;
		rec.root.time_min = k->l2_all.has_time ? k->l2_all.time_min : 0;
		rec.root.time_max = k->l2_all.has_time ? k->l2_all.time_max : 0;
		if (rec.nnodes == 1)
			rec.root.flags |= SIFT_L2_SINGLE_L1;
		if (k->l2_months.n > 0)
			rec.root.flags |= SIFT_L2_HAS_MONTHS;
		initStringInfo(&l2);
		sift_l2_block(&l2, &rec.root, &k->l2_all, &k->l2_months);
		rec.l2block = l2.data;
		rec.l2block_len = l2.len;
		rec.l2block_off = 0;
		rec.root.all_cube_off = 0;
		if (has_time)
		{
			sift_syear_from_months(&l2_years, b->spec.shape, &k->l2_months);
			rec.l2_years = &l2_years;
			rec.l2_days = &k->l2_days;
		}
		if (k->excl != NULL && k->excl->all.row_count > 0)
		{
			excl_rec.all = k->excl->all;
			excl_rec.months = k->excl->months;
			excl_rec.days = k->excl->days;
			sift_syear_from_months(&excl_rec.years, b->spec.shape, &k->excl->months);
			rec.excl = &excl_rec;
		}
		{
			bool		any = false;

			for (uint32 q = 0; q < b->nrings; q++)
				any |= k->ring[q].n > 0;
			if (any)
			{
				initStringInfo(&slot);
				sift_rings_write(k->ring, b->nrings, 0, wide, &slot, &rec.root);
				if (rec.excl != NULL)
					sift_rings_excl_masks(k->ring, b->nrings, rec.excl->ring_excl_mask);
				rec.topk = slot.data;
				rec.topk_wide = wide;
			}
			for (uint32 q = 0; q < b->nrings; q++)
				sift_topk_release(&k->ring[q]);
		}
		if (k->mmap.n > 0 && final > 1)
		{
			initStringInfo(&mm);
			sift_mmap_write(&k->mmap, k->narrivals, remap, &mm);
			rec.monthmap = mm.data;
			rec.root.monthmap_len = mm.len;
			rec.root.flags |= SIFT_L2_HAS_MONTHMAP;
		}
		sift_emit_stream_key(st, &rec);

		pfree(remap);
		pfree(rec.nodes);
		pfree(l2.data);
		if (has_time)
			sift_syear_free(&l2_years);
		if (rec.excl != NULL)
			sift_syear_free(&excl_rec.years);
		if (slot.data != NULL)
			pfree(slot.data);
		if (mm.data != NULL)
			pfree(mm.data);
		release_key_acc(k);
		b->acc[i] = NULL;
		MemoryContextSwitchTo(prev_cx);
		MemoryContextReset(key_cx);
	}
	MemoryContextDelete(key_cx);
	if (b->spills != NULL)
	{
		BufFileClose(b->spills);
		b->spills = NULL;
	}
	sift_scpool_close(&b->l1pool);
	if (b->nodes != NULL)
	{
		pfree(b->nodes);
		b->nodes = NULL;
	}
	if (b->acc != NULL)
	{
		pfree(b->acc);
		b->acc = NULL;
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
		SiftScopeWrite em_wr = {.append = sift_scpool_write_cb, .arg = &em_pool};

		sift_scpool_init(&em_pool, b->mcxt, pool_limit);
		have_em_pool = true;
		if (sift_em_finish(b->em, &em_wr))
			em.entity_month = sift_scpool_section(&em_pool);
		else
			em.hdr.flags &= ~SIFT_SMETA_ENTITY_MONTH;
		b->em = NULL;
	}
	else
		em.hdr.flags &= ~SIFT_SMETA_ENTITY_MONTH;
	em.parts = b->parts;
	em.pairs = b->mask == NULL ? b->pm : NULL;
	em.dict_src = &b->dict;
	MemoryContextSwitchTo(old);
	sift_emit_stream_finish(st, &em);
	if (have_em_pool)
		sift_scpool_close(&em_pool);
	if (stats != NULL)
		*stats = b->stats;
	b->closed = true;
	MemoryContextDelete(b->mcxt);
}

void
sift_scope_build_reset_cb(void *arg)
{
	SiftScopeBuild *b = arg;

	if (b->closed)
		return;
	b->closed = true;
	if (b->spills != NULL)
	{
		BufFileClose(b->spills);
		b->spills = NULL;
	}
	if (b->l0pool.file != NULL)
	{
		BufFileClose(b->l0pool.file);
		b->l0pool.file = NULL;
	}
	if (b->l1pool.file != NULL)
	{
		BufFileClose(b->l1pool.file);
		b->l1pool.file = NULL;
	}
	if (b->em != NULL)
	{
		sift_em_drop(b->em);
		b->em = NULL;
	}
}
