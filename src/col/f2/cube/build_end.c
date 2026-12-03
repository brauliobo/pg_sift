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

static int
node_arrival_cmp(const void *a, const void *b)
{
	const NodeRec *x = a,
			   *y = b;

	if (x->pm_ord != y->pm_ord)
		return x->pm_ord < y->pm_ord ? -1 : 1;
	return x->first_arrival < y->first_arrival ? -1 : x->first_arrival > y->first_arrival;
}

typedef enum L1MemMode
{
	L1_MEM_RANGE = 0,
	L1_MEM_EXACT = 1,
	L1_MEM_BLOOM = 2
} L1MemMode;

typedef struct EndNodeBuf
{
	const char *blk;
	uint32		blk_len;
	char	   *buf;
	uint32		buf_cap;
	SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
	uint32		nrefs;
	bool		valid;
} EndNodeBuf;

typedef struct CoalescedRec
{
	SiftKeyNodeRec kr;
	uint32		first_arrival;
} CoalescedRec;

static int
coalesced_cmp(const void *a, const void *b)
{
	const CoalescedRec *x = a,
			   *y = b;

	if (x->kr.node.member_lo != y->kr.node.member_lo)
		return x->kr.node.member_lo < y->kr.node.member_lo ? -1 : 1;
	return x->first_arrival < y->first_arrival ? -1 : x->first_arrival > y->first_arrival;
}

static inline L1MemMode
node_mem_mode(const SiftScopeL1Node *d)
{
	if (d->bloom_len == 0)
		return L1_MEM_RANGE;
	return (d->flags & SIFT_L1_HAS_BLOOM) ? L1_MEM_BLOOM : L1_MEM_EXACT;
}

static inline bool
end_coalescible_meta(uint32 arefs, uint32 brefs)
{
	return arefs + brefs <= SIFT_SCOPE_L1_CAP;
}

static void
decode_l1_refs(const char *blk, uint32 ref_len, uint32 nrefs, SiftScopeGranRef *out)
{
	WireCur		c;
	int64		prev = 0;

	wire_cur(&c, blk, ref_len);
	for (uint32 i = 0; i < nrefs; i++)
	{
		uint64		g = wire_get_var(&c);
		uint32		slice = (uint32) wire_get_var(&c) - 1;

		prev = i == 0 ? wire_unzig(g) : prev + wire_unzig(g);
		out[i] = (SiftScopeGranRef) {(uint32) prev, slice};
	}
	SIFT_INVARIANT(!c.bad, "scope build: damaged L1 ref list");
}

static void
load_end_node(EndNodeBuf *nb, const SiftScopeSection *l1_sec, const NodeRec *nd)
{
	const uint32 blen = nd->block_len;

	if (l1_sec->p != NULL)
	{
		SIFT_INVARIANT(sift_scope_bytes_fit(l1_sec, nd->block_off, blen), "scope build: L1 block outside pool");
		nb->blk = l1_sec->p + nd->block_off;
	}
	else
	{
		if (blen > nb->buf_cap)
		{
			uint32		ncap = nb->buf_cap == 0 ? 4096 : nb->buf_cap;

			while (ncap < blen)
				ncap = ncap > UINT32_MAX / 2 ? blen : ncap * 2;
			nb->buf = nb->buf == NULL ? palloc(ncap) : repalloc(nb->buf, ncap);
			nb->buf_cap = ncap;
		}
		if (blen > 0)
			sift_scope_bytes_read(l1_sec, nd->block_off, blen, nb->buf);
		nb->blk = nb->buf;
	}
	nb->blk_len = blen;
	SIFT_INVARIANT(nd->d.ref_off == 0 && nd->d.ref_len <= blen, "scope build: L1 ref range outside block");
	decode_l1_refs(nb->blk, nd->d.ref_len, nd->d.nrefs, nb->refs);
	nb->nrefs = nd->d.nrefs;
	nb->valid = true;
}

static inline void
swap_end_buf(EndNodeBuf *a, EndNodeBuf *b)
{
	EndNodeBuf	tmp = *a;

	*a = *b;
	*b = tmp;
}

static void
decode_end_block(const SiftScopeBuild *b, const SiftScopeL1Node *nd, const char *blk, uint32 blk_len,
				 SiftScopeCubeAcc *c_all, SiftScopeMonthTable *c_months, SiftScopeDayTable *c_days, KeyExclAcc **c_excl)
{
	const SiftScopeShape l1_sh = sift_sbld_l1_shape(b);
	SiftScopeCubeAcc c;

	SIFT_INVARIANT(nd->all_cube_off <= blk_len && nd->all_cube_len <= blk_len - nd->all_cube_off &&
				   sift_scube_read(blk + nd->all_cube_off, nd->all_cube_len, &c),
				   "scope build: damaged L1 all cube during coalesce");
	sift_scube_merge(c_all, &c, NULL);
	sift_scube_free(&c);

	if (nd->nmonths > 0)
	{
		const uint32 dir_bytes = (uint32) nd->nmonths * (uint32) sizeof(SiftScopeMonthCell);
		const char *dir;

		SIFT_INVARIANT(nd->month_dir_off <= blk_len && dir_bytes <= blk_len - nd->month_dir_off,
					   "scope build: L1 month directory outside block");
		dir = blk + nd->month_dir_off;
		for (uint32 j = 0; j < nd->nmonths; j++)
		{
			SiftScopeMonthCell cell;

			memcpy(&cell, dir + (Size) j * sizeof(cell), sizeof(cell));
			SIFT_INVARIANT(cell.cube_off <= blk_len && cell.cube_len <= blk_len - cell.cube_off &&
						   sift_scube_read(blk + cell.cube_off, cell.cube_len, &c),
						   "scope build: damaged L1 month cube during coalesce");
			sift_smonth_merge_cube(c_months, l1_sh, cell.month_id, &c, NULL);
			sift_scube_free(&c);
		}
	}

	if (nd->day_len > 0)
	{
		SIFT_INVARIANT(nd->day_off <= blk_len && nd->day_len <= blk_len - nd->day_off &&
					   sift_l1_days_read(blk + nd->day_off, nd->day_len, c_days),
					   "scope build: damaged L1 day block during coalesce");
	}

	if ((b->spec.flags & SIFT_SMETA_DUAL_EXCL) && nd->excl_len > 0)
	{
		SiftScopeCubeAcc ea;
		SiftScopeMonthTable em;
		SiftScopeDayTable ed;

		SIFT_INVARIANT(nd->excl_off <= blk_len && nd->excl_len <= blk_len - nd->excl_off &&
					   sift_l1_excl_read(blk + nd->excl_off, nd->excl_len, &ea, &em, &ed),
					   "scope build: damaged L1 excl block during coalesce");
		if (*c_excl == NULL)
		{
			*c_excl = palloc0(sizeof(KeyExclAcc));
			sift_scube_init(&(*c_excl)->all, l1_sh);
			sift_smonth_init(&(*c_excl)->months);
			sift_sday_init(&(*c_excl)->days);
		}
		sift_scube_merge(&(*c_excl)->all, &ea, NULL);
		sift_smonth_merge(&(*c_excl)->months, l1_sh, &em, NULL);
		sift_sday_merge(&(*c_excl)->days, l1_sh, &ed, NULL);
		sift_scube_free(&ea);
		sift_smonth_free(&em);
		sift_sday_free(&ed);
	}
}

static void
l1_encode_raw_bloom(StringInfo blk, SiftScopeL1Node *d, const SiftScopeGranRef *refs, uint32 nrefs,
					const uint8 *bloom, uint32 bloom_len, const SiftScopeCubeAcc *all,
					const SiftScopeMonthTable *months, const SiftScopeDayTable *days,
					const SiftScopeCubeAcc *excl_all, const SiftScopeMonthTable *excl_months,
					const SiftScopeDayTable *excl_days)
{
	d->nrefs = nrefs;
	d->row_count = all->row_count;
	d->time_min = all->has_time ? all->time_min : 0;
	d->time_max = all->has_time ? all->time_max : 0;
	d->ref_off = blk->len;
	sift_put_refs(blk, refs, nrefs);
	d->ref_len = blk->len - d->ref_off;
	d->bloom_off = blk->len;
	appendBinaryStringInfo(blk, (const char *) bloom, (int) bloom_len);
	d->bloom_len = bloom_len;
	d->flags |= SIFT_L1_HAS_BLOOM;
	d->all_cube_off = blk->len;
	sift_scube_write(blk, all);
	d->all_cube_len = blk->len - d->all_cube_off;
	if (months->n > UINT16_MAX)
		ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
						errmsg("scope level-1 month count %u exceeds %u limit", months->n, UINT16_MAX),
						errhint("Narrow the timestamp range per scope key.")));
	d->nmonths = (uint16) months->n;
	if (d->nmonths > 0)
	{
		SiftScopeMonthCell *cells = palloc(sizeof(*cells) * d->nmonths);

		d->flags |= SIFT_L1_HAS_MONTHS;
		for (uint32 i = 0; i < d->nmonths; i++)
		{
			uint32		at = blk->len;

			sift_scube_write(blk, &months->e[i].cube);
			cells[i] = (SiftScopeMonthCell) {months->e[i].month_id, at, blk->len - at};
		}
		d->month_dir_off = blk->len;
		appendBinaryStringInfo(blk, (char *) cells, d->nmonths * sizeof(*cells));
		pfree(cells);
	}
	if (days != NULL && days->n > 0)
	{
		d->day_off = blk->len;
		sift_l1_days_write(days, blk);
		d->day_len = blk->len - d->day_off;
	}
	if (excl_all != NULL)
	{
		d->excl_off = blk->len;
		sift_l1_excl_write(excl_all, excl_months, excl_days, blk);
		d->excl_len = blk->len - d->excl_off;
	}
}

static void
append_exact_members(int64 **cmembers, uint32 *ncmembers, uint32 *cap, const char *blk, uint32 off, uint32 blen)
{
	const uint32 nm = blen / (uint32) sizeof(int64);

	if (*ncmembers + nm > *cap)
	{
		uint32		ncap = *cap == 0 ? SIFT_SCOPE_EXACT_MEMBERS * 2 : *cap;

		while (ncap < *ncmembers + nm)
			ncap *= 2;
		*cmembers = *cmembers == NULL ? palloc(sizeof(int64) * ncap) : repalloc(*cmembers, sizeof(int64) * ncap);
		*cap = ncap;
	}
	memcpy(*cmembers + *ncmembers, blk + off, blen);
	*ncmembers += nm;
}

static uint32
coalesce_end_run(const SiftScopeBuild *b, const SiftScopeSection *l1_sec, const NodeRec *knodes, uint32 raw_n,
				 uint32 start, EndNodeBuf *cur, EndNodeBuf *next, CoalescedRec *out)
{
	SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
	uint32		nrefs = 0,
				j = start;
	L1MemMode	mode = node_mem_mode(&knodes[start].d);
	int64	   *cmembers = NULL;
	uint32		ncmembers = 0,
				cmembers_cap = 0;
	uint8	   *bloom = NULL;
	uint32		bloom_len = 0;
	uint64		mcount_sum = 0;
	SiftScopeCubeAcc c_all;
	SiftScopeMonthTable c_months;
	SiftScopeDayTable c_days;
	KeyExclAcc *c_excl = NULL;
	StringInfoData blk;
	SiftScopeL1Node *d = &out->kr.node;

	memset(out, 0, sizeof(*out));
	out->first_arrival = knodes[start].first_arrival;
	sift_scube_init(&c_all, sift_sbld_l1_shape(b));
	sift_smonth_init(&c_months);
	sift_sday_init(&c_days);
	d->flags = SIFT_L1_ALL_PURE;
	d->member_lo = knodes[start].d.member_lo;
	d->member_hi = knodes[start].d.member_hi;

	for (;;)
	{
		const SiftScopeL1Node *nd = &knodes[j].d;
		const L1MemMode nmode = node_mem_mode(nd);

		memcpy(refs + nrefs, cur->refs, sizeof(SiftScopeGranRef) * cur->nrefs);
		nrefs += cur->nrefs;
		if (nd->flags & SIFT_L1_HAS_IMPURE)
			d->flags = SIFT_L1_HAS_IMPURE;
		d->member_lo = Min(d->member_lo, nd->member_lo);
		d->member_hi = Max(d->member_hi, nd->member_hi);
		mcount_sum += nd->member_count;

		if (nmode != L1_MEM_RANGE)
			SIFT_INVARIANT(nd->bloom_off <= cur->blk_len && nd->bloom_len <= cur->blk_len - nd->bloom_off,
						   "scope build: L1 member filter outside block");

		if (j == start)
		{
			if (nmode == L1_MEM_EXACT)
				append_exact_members(&cmembers, &ncmembers, &cmembers_cap, cur->blk, nd->bloom_off, nd->bloom_len);
			else if (nmode == L1_MEM_BLOOM)
			{
				if (nd->bloom_len > 0 && (nd->bloom_len % 32) == 0)
				{
					bloom_len = nd->bloom_len;
					bloom = palloc(bloom_len);
					memcpy(bloom, cur->blk + nd->bloom_off, bloom_len);
				}
				else
					mode = L1_MEM_RANGE;
			}
		}
		else if (mode == L1_MEM_RANGE || nmode == L1_MEM_RANGE)
			mode = L1_MEM_RANGE;
		else if (mode == L1_MEM_EXACT && nmode == L1_MEM_EXACT)
			append_exact_members(&cmembers, &ncmembers, &cmembers_cap, cur->blk, nd->bloom_off, nd->bloom_len);
		else if (mode == L1_MEM_BLOOM && nmode == L1_MEM_BLOOM)
		{
			if (bloom_len == nd->bloom_len && mcount_sum <= ((uint64) bloom_len * 8) / 5)
			{
				const uint8 *src_b = (const uint8 *) (cur->blk + nd->bloom_off);

				for (uint32 q = 0; q < bloom_len; q++)
					bloom[q] |= src_b[q];
			}
			else
				mode = L1_MEM_RANGE;
		}
		else if (mode == L1_MEM_BLOOM && nmode == L1_MEM_EXACT)
		{
			if (mcount_sum <= ((uint64) bloom_len * 8) / 5)
			{
				const uint32 nm = nd->bloom_len / (uint32) sizeof(int64);

				for (uint32 q = 0; q < nm; q++)
				{
					int64		mv;

					memcpy(&mv, cur->blk + nd->bloom_off + (Size) q * sizeof(int64), sizeof(int64));
					sift_bloom_add((char *) bloom, bloom_len / 32, mv);
				}
			}
			else
				mode = L1_MEM_RANGE;
		}
		else
		{
			/* mode == L1_MEM_EXACT && nmode == L1_MEM_BLOOM */
			if (nd->bloom_len > 0 && (nd->bloom_len % 32) == 0 && mcount_sum <= ((uint64) nd->bloom_len * 8) / 5)
			{
				bloom_len = nd->bloom_len;
				bloom = palloc(bloom_len);
				memcpy(bloom, cur->blk + nd->bloom_off, bloom_len);
				for (uint32 q = 0; q < ncmembers; q++)
					sift_bloom_add((char *) bloom, bloom_len / 32, cmembers[q]);
				mode = L1_MEM_BLOOM;
			}
			else
				mode = L1_MEM_RANGE;
		}

		decode_end_block(b, nd, cur->blk, cur->blk_len, &c_all, &c_months, &c_days, &c_excl);

		if (j == start)
		{
			swap_end_buf(cur, next);
			next->valid = false;
			j++;
			continue;
		}
		if (j + 1 < raw_n && end_coalescible_meta(nrefs, knodes[j + 1].d.nrefs))
		{
			load_end_node(next, l1_sec, &knodes[j + 1]);
			if (refs[nrefs - 1].global_granule_idx < next->refs[0].global_granule_idx)
			{
				swap_end_buf(cur, next);
				next->valid = false;
				j++;
				continue;
			}
		}
		j++;
		break;
	}

	sift_smonth_sort(&c_months);
	d->member_count = (uint32) Min(mcount_sum, (uint64) UINT32_MAX);
	initStringInfo(&blk);
	if (mode == L1_MEM_EXACT)
	{
		ncmembers = sift_i64_sort_unique(cmembers, ncmembers);
		sift_l1_encode(&blk, d, refs, nrefs, cmembers, ncmembers, &c_all, &c_months, &c_days,
					   c_excl != NULL && c_excl->all.row_count > 0 ? &c_excl->all : NULL,
					   c_excl != NULL ? &c_excl->months : NULL,
					   c_excl != NULL ? &c_excl->days : NULL);
	}
	else if (mode == L1_MEM_BLOOM)
	{
		l1_encode_raw_bloom(&blk, d, refs, nrefs, bloom, bloom_len, &c_all, &c_months, &c_days,
							c_excl != NULL && c_excl->all.row_count > 0 ? &c_excl->all : NULL,
							c_excl != NULL ? &c_excl->months : NULL,
							c_excl != NULL ? &c_excl->days : NULL);
	}
	else
	{
		sift_l1_encode(&blk, d, refs, nrefs, NULL, 0, &c_all, &c_months, &c_days,
					   c_excl != NULL && c_excl->all.row_count > 0 ? &c_excl->all : NULL,
					   c_excl != NULL ? &c_excl->months : NULL,
					   c_excl != NULL ? &c_excl->days : NULL);
	}
	out->kr.block = blk.data;
	out->kr.block_len = blk.len;
	out->kr.block_off = 0;
	out->kr.sec = NULL;

	if (cmembers != NULL)
		pfree(cmembers);
	if (bloom != NULL)
		pfree(bloom);
	if (c_excl != NULL)
	{
		sift_scube_free(&c_excl->all);
		sift_smonth_free(&c_excl->months);
		sift_sday_free(&c_excl->days);
		pfree(c_excl);
	}
	sift_scube_free(&c_all);
	sift_smonth_free(&c_months);
	sift_sday_free(&c_days);
	return j;
}

static void
build_key_nodes_coalesced(const SiftScopeBuild *b, const SiftScopeSection *l1_sec,
						  const NodeRec *knodes, uint32 raw_n,
						  SiftKeyNodeRec **out_nodes, uint32 *out_nnodes,
						  uint32 *remap, uint32 *out_final, uint64 *out_member_total)
{
	CoalescedRec *cn = palloc0(sizeof(CoalescedRec) * raw_n);
	uint32		nout = 0,
				final = 0;
	uint64		mtotal = 0;
	EndNodeBuf	cur = {0},
				next = {0};

	for (uint32 j = 0; j < raw_n;)
	{
		bool		can_coal = j + 1 < raw_n && end_coalescible_meta(knodes[j].d.nrefs, knodes[j + 1].d.nrefs);

		if (can_coal)
		{
			if (next.valid)
			{
				swap_end_buf(&cur, &next);
				next.valid = false;
			}
			else
				load_end_node(&cur, l1_sec, &knodes[j]);
			load_end_node(&next, l1_sec, &knodes[j + 1]);
			can_coal = cur.refs[cur.nrefs - 1].global_granule_idx < next.refs[0].global_granule_idx;
		}
		else if (next.valid)
			next.valid = false;

		if (can_coal)
			j = coalesce_end_run(b, l1_sec, knodes, raw_n, j, &cur, &next, &cn[nout++]);
		else
		{
			const NodeRec *nd = &knodes[j];

			cn[nout].kr.node = nd->d;
			cn[nout].kr.block = l1_sec->p != NULL ? l1_sec->p + nd->block_off : NULL;
			cn[nout].kr.sec = l1_sec->p != NULL ? NULL : l1_sec;
			cn[nout].kr.block_len = nd->block_len;
			cn[nout].kr.block_off = nd->block_off;
			cn[nout].first_arrival = nd->first_arrival;
			nout++;
			j++;
		}
	}
	if (cur.buf != NULL)
		pfree(cur.buf);
	if (next.buf != NULL)
		pfree(next.buf);

	if (nout > 1)
		qsort(cn, nout, sizeof(CoalescedRec), coalesced_cmp);
	*out_nodes = palloc0(sizeof(SiftKeyNodeRec) * Max(nout, 1));
	for (uint32 j = 0; j < nout; j++)
	{
		(*out_nodes)[j] = cn[j].kr;
		mtotal += cn[j].kr.node.member_count;
		for (uint32 q = 0; q < cn[j].kr.node.nrefs; q++)
			remap[cn[j].first_arrival + q] = final++;
	}
	pfree(cn);
	*out_nnodes = nout;
	*out_final = final;
	*out_member_total = mtotal;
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
	qsort(b->nodes, b->nnodes, sizeof(NodeRec), b->stats.evictions > 0 ? node_arrival_cmp : node_cmp);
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
		if (b->stats.evictions > 0 && n - first > 1)
		{
			uint64		mtotal = 0;

			build_key_nodes_coalesced(b, &l1_sec, &b->nodes[first], n - first,
									  &rec.nodes, &rec.nnodes, remap, &final, &mtotal);
			rec.root.member_count = (uint32) Min(mtotal, (uint64) UINT32_MAX);
		}
		else
		{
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
			rec.root.member_count = (uint32) Min(k->member_total, UINT32_MAX);
		}
		rec.root.scope_key = k->scope_key;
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
