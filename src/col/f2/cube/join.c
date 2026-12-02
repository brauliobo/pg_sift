/*
 * col/f2/cube/join.c - one key of a new object joined from the nodes of the key in several objects: the nodes that stay of an object being refreshed and the nodes
 * built again (assemble.c), or the nodes the participants of a parallel build wrote for their granules (merge.c).
 *
 * The key's root is the sum of the cubes of its nodes, its month map the maps of the sources with the ordinals of their granules moved to where their nodes now are, and its ring
 * the entries of the rings of the sources as far down as each source is complete: a source whose ring is full or partial bounds what the others give below its last entry, and
 * the result says partial when it stopped short. A source numbers its granules and its level-0 slices from its own bases: the refs of its nodes move with them.
 */
/* check-memory: allow-allocs the arrays follow the level-1 nodes of one key, which a join holds by design */
#include "core/host.h"

#include "core/cmp.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"

#define NO_ORD	UINT32_MAX

static int
u32_cmp(const void *a, const void *b)
{
	return sift_cmp_u32(a, b);
}

static bool
in_sorted(const uint32 *v, uint32 n, uint32 x)
{
	return n > 0 && bsearch(&x, v, n, sizeof(uint32), u32_cmp) != NULL;
}

void
sift_join_rec_copy(const SiftScopeMeta *m, uint32 ord, const SiftScopeL2Root *root, SiftKeyRec *rec)
{
	uint32		end = root->nmonths > 0 ? root->month_dir_off + root->nmonths * (uint32) sizeof(SiftScopeMonthCell) : root->all_cube_off + root->all_cube_len;

	memset(rec, 0, sizeof(*rec));
	rec->root = *root;
	rec->from_ord = ord;
	rec->nnodes = root->l1_count;
	rec->nodes = palloc0(sizeof(SiftKeyNodeRec) * Max(root->l1_count, 1));
	for (uint32 i = 0; i < root->l1_count; i++)
	{
		const SiftScopeL1Node *nd = sift_scope_node_at(m, root->l1_first + i, &(SiftScopeL1Node) {0});
		uint64		bend = sift_block_end(nd);

		SIFT_INVARIANT(bend >= nd->ref_off && bend - nd->ref_off <= UINT32_MAX, "scope join: level-1 block length overflows");
		rec->nodes[i].node = *nd;
		rec->nodes[i].block_len = (uint32) (bend - nd->ref_off);
		rec->nodes[i].block_off = nd->ref_off;
		rec->nodes[i].from = m;
	}
	SIFT_INVARIANT(!m->topk_packed, "scope join: the rings of the summary were not unpacked");
	rec->from = m;
	rec->topk_wide = (m->hdr.flags & SIFT_SMETA_TOPK_WIDE) != 0;
	rec->l2block_len = end - root->all_cube_off;
	rec->l2block_off = root->all_cube_off;
}

void
sift_join_node_refs(SiftKeyNodeRec *nr, SiftJoinRefFn fn, void *arg)
{
	SiftScopeGranRef *refs = palloc(sizeof(*refs) * nr->node.nrefs);
	StringInfoData blk;
	uint32		old_len = nr->node.ref_len;
	int64		shift;
	char	   *copy;

	sift_scope_node_refs(nr->from, &nr->node, refs);
	for (uint32 i = 0; i < nr->node.nrefs; i++)
		refs[i] = fn(arg, refs[i]);
	initStringInfo(&blk);
	sift_put_refs(&blk, refs, nr->node.nrefs);
	shift = (int64) blk.len - old_len;
	if (nr->block != NULL)
		appendBinaryStringInfo(&blk, nr->block + old_len, nr->block_len - old_len);
	else
		sift_scope_bytes_append(&blk, &nr->from->l1, nr->block_off + old_len, nr->block_len - old_len);
	copy = blk.data;
	nr->node.ref_len = (uint32) (blk.len - (nr->block_len - old_len));
	if (nr->node.bloom_len > 0)
		nr->node.bloom_off = sift_scope_shift_u32(nr->node.bloom_off, shift, "scope level-1 bloom");
	nr->node.all_cube_off = sift_scope_shift_u32(nr->node.all_cube_off, shift, "scope level-1 cube");
	if (nr->node.nmonths > 0)
	{
		nr->node.month_dir_off = sift_scope_shift_u32(nr->node.month_dir_off, shift, "scope level-1 month directory");
		for (uint32 i = 0; i < nr->node.nmonths; i++)
		{
			SiftScopeMonthCell c;
			char	   *at = copy + (nr->node.month_dir_off - nr->node.ref_off) + (Size) i * sizeof(c);

			memcpy(&c, at, sizeof(c));
			c.cube_off = sift_scope_shift_u32(c.cube_off, shift, "scope level-1 month cube");
			memcpy(at, &c, sizeof(c));
		}
	}
	if (nr->node.day_len > 0)
		nr->node.day_off = sift_scope_shift_u32(nr->node.day_off, shift, "scope level-1 days");
	if (nr->node.excl_len > 0)
		nr->node.excl_off = sift_scope_shift_u32(nr->node.excl_off, shift, "scope level-1 excl");
	nr->block = copy;
	nr->block_len = blk.len;
	pfree(refs);
}

void
sift_l1_encode(StringInfo blk, SiftScopeL1Node *d, const SiftScopeGranRef *refs, uint32 nrefs, const int64 *members, uint32 nmembers, const SiftScopeCubeAcc *all,
			   const SiftScopeMonthTable *months, const SiftScopeDayTable *days, const SiftScopeCubeAcc *excl_all, const SiftScopeMonthTable *excl_months,
			   const SiftScopeDayTable *excl_days)
{
	d->nrefs = nrefs;
	d->row_count = all->row_count;
	d->time_min = all->has_time ? all->time_min : 0;
	d->time_max = all->has_time ? all->time_max : 0;
	d->ref_off = blk->len;
	sift_put_refs(blk, refs, nrefs);
	d->ref_len = blk->len - d->ref_off;
	if (members != NULL && nmembers > 0)
	{
		d->member_count = nmembers;
		d->bloom_off = blk->len;
		if (nmembers <= SIFT_SCOPE_EXACT_MEMBERS)
		{
			appendBinaryStringInfo(blk, (const char *) members, nmembers * sizeof(int64));
			d->bloom_len = nmembers * sizeof(int64);
		}
		else
		{
			uint32		nb = sift_bloom_blocks(nmembers);
			char	   *bits = palloc0((Size) nb * 32);

			for (uint32 i = 0; i < nmembers; i++)
				sift_bloom_add(bits, nb, members[i]);
			appendBinaryStringInfo(blk, bits, (Size) nb * 32);
			d->bloom_len = nb * 32;
			d->flags |= SIFT_L1_HAS_BLOOM;
			pfree(bits);
		}
	}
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
	if (days->n > 0)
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

typedef struct NodeSrc
{
	const SiftScopeMeta *meta;
	SiftScopeL1Node nd;
	uint32		origin;			/* the source of the node */
	uint32		idx;			/* the node's place among those of its key in its own object */
} NodeSrc;

static int
node_src_cmp(const void *a, const void *b)
{
	const NodeSrc *x = a,
			   *y = b;

	if (x->nd.member_lo != y->nd.member_lo)
		return x->nd.member_lo < y->nd.member_lo ? -1 : 1;
	if (x->origin != y->origin)
		return x->origin < y->origin ? -1 : 1;
	return x->idx < y->idx ? -1 : x->idx > y->idx;
}

/* The sum of the cubes of the nodes: all time, and each month */
static void
nodes_cubes(const SiftScopeBuildSpec *spec, const NodeSrc *ns, uint32 n, SiftScopeCubeAcc *all, SiftScopeMonthTable *months)
{
	sift_scube_init(all, spec->shape);
	sift_smonth_init(months);
	for (uint32 i = 0; i < n; i++)
	{
		const SiftScopeL1Node *nd = &ns[i].nd;
		SiftScopeCubeAcc c;

		SIFT_INVARIANT(sift_scope_node_cube(ns[i].meta, nd, SIFT_SCOPE_NO_MONTH, &c), "scope join: a node whose cube does not read");
		sift_scube_merge(all, &c, NULL);
		sift_scube_free(&c);
		for (uint32 j = 0; j < nd->nmonths; j++)
		{
			SiftScopeMonthCell cell;

			sift_scope_bytes_read(&ns[i].meta->l1, nd->month_dir_off + (Size) j * sizeof(cell), sizeof(cell), &cell);
			SIFT_INVARIANT(sift_scope_node_cube(ns[i].meta, nd, cell.month_id, &c), "scope join: a month cube of a node that does not read");
			sift_smonth_merge_cube(months, spec->shape, cell.month_id, &c, NULL);
			sift_scube_free(&c);
		}
	}
}

/* Ring ring of the key: the entries of every source as far down as each is complete, into a heap of depth (0: SIFT_SCOPE_TOPK_CAP); true when it stopped short of the largest rows */
static bool
join_ring(const SiftJoinSrc *src, uint32 nsrc, uint32 ring, uint32 depth, SiftTopKHeap *h)
{
	SiftScopeNewest *cand = palloc(sizeof(SiftScopeNewest) * SIFT_SCOPE_TOPK_CAP * Max(nsrc, 1)),
				slot[SIFT_SCOPE_TOPK_CAP],
				limit = {0};
	bool	   *cand_excl = palloc(sizeof(bool) * SIFT_SCOPE_TOPK_CAP * Max(nsrc, 1));
	uint32		n = 0;
	bool		limited = false,
				none_valid = false;

	h->depth = depth;
	for (uint32 s = 0; s < nsrc; s++)
	{
		const SiftScopeL2Root *r = src[s].root;
		uint32		k;
		uint64		excl;

		if (r == NULL)
			continue;
		k = sift_scope_topk_get_ring(src[s].meta, r, ring, slot);
		excl = sift_scope_ring_excl_mask(src[s].meta, r, ring);
		if (k == SIFT_SCOPE_TOPK_CAP || (sift_scope_ring_present(src[s].meta, r, ring) && sift_scope_ring_partial(r, ring)))
		{
			SiftScopeNewest last = k > 0 ? slot[k - 1] : (SiftScopeNewest) {0};

			last.gidx += src[s].gidx_shift;
			none_valid |= k == 0;
			if (!limited || sift_newest_cmp(&last, &limit) > 0)
				limit = last;
			limited = true;
		}
		for (uint32 i = 0; i < k; i++)
			if (!in_sorted(src[s].drop, src[s].ndrop, slot[i].gidx))
			{
				cand_excl[n] = (excl >> i) & 1;
				cand[n] = slot[i];
				cand[n++].gidx += src[s].gidx_shift;
			}
	}
	for (uint32 i = 0; i < n && !none_valid; i++)
		if (!limited || sift_newest_cmp(&cand[i], &limit) >= 0)
			sift_topk_offer_excl(h, cand[i].time, cand[i].gidx, cand[i].row_ord, cand_excl[i]);
	pfree(cand);
	pfree(cand_excl);
	return limited && h->n < SIFT_SCOPE_TOPK_CAP;
}

/* The rings of the key: a key whose rings are all empty and complete has none; with extra rings, an empty one that stopped short says so */
static void
join_rings(const SiftJoinSrc *src, uint32 nsrc, uint32 nrings, const uint32 *depth, bool wide, SiftKeyRec *rec)
{
	SiftTopKHeap h[SIFT_SCOPE_TOPK_RINGS_CAP] = {{0}};
	uint32		partial = 0;
	bool		any = false;
	StringInfoData slot;

	for (uint32 r = 0; r < nrings; r++)
	{
		bool		part = join_ring(src, nsrc, r, depth != NULL ? depth[r] : 0, &h[r]);

		partial |= (uint32) part << r;
		any |= h[r].n > 0 || (nrings > 1 && part);
	}
	if (any)
	{
		initStringInfo(&slot);
		sift_rings_write(h, nrings, partial, wide, &slot, &rec->root);
		if (rec->excl != NULL)
			sift_rings_excl_masks(h, nrings, rec->excl->ring_excl_mask);
		rec->topk = slot.data;
		rec->topk_wide = wide;
	}
	for (uint32 r = 0; r < nrings; r++)
		sift_topk_release(&h[r]);
}

static void
map_months(const SiftScopeMeta *m, const SiftScopeL2Root *r, const uint32 *map, uint32 nmap, SiftMonthMapAcc *acc)
{
	SiftScopeMonthBucket *bk;
	uint32	   *ords;
	uint32		nb;

	if (r == NULL || sift_scope_monthmap_ngranules(m, r) == 0)
		return;
	nb = sift_scope_monthmap_nmonths(m, r);
	bk = palloc(sizeof(*bk) * nb);
	ords = palloc(sizeof(uint32) * Max(nmap, 1));
	nb = sift_scope_monthmap_buckets(m, r, bk, nb);
	for (uint32 i = 0; i < nb; i++)
	{
		uint32		ng = sift_scope_monthmap_bucket_granules(m, r, &bk[i], ords, nmap);

		for (uint32 g = 0; g < ng; g++)
			if (ords[g] < nmap && map[ords[g]] != NO_ORD)
				sift_mmap_add(acc, bk[i].month_id, map[ords[g]]);
	}
	pfree(bk);
	pfree(ords);
}

/* The month map of the key: the granules of its nodes, where their nodes are now */
static void
join_monthmap(const SiftJoinSrc *src, uint32 nsrc, const NodeSrc *ns, uint32 n, SiftKeyRec *rec)
{
	uint32	  **map = palloc0(sizeof(uint32 *) * Max(nsrc, 1)),
			  **base = palloc0(sizeof(uint32 *) * Max(nsrc, 1)),
			   *nmap = palloc0(sizeof(uint32) * Max(nsrc, 1)),
				total = 0;
	SiftMonthMapAcc acc = {0};
	StringInfoData mm;

	for (uint32 s = 0; s < nsrc; s++)
	{
		const SiftScopeL2Root *r = src[s].root;

		if (r == NULL)
			continue;
		nmap[s] = sift_scope_key_refs(src[s].meta, r, NULL);
		map[s] = palloc(sizeof(uint32) * Max(nmap[s], 1));
		memset(map[s], 0xFF, sizeof(uint32) * Max(nmap[s], 1));
		base[s] = palloc(sizeof(uint32) * Max(r->l1_count, 1));
		for (uint32 i = 0, at = 0; i < r->l1_count; i++)
		{
			base[s][i] = at;
			at += sift_scope_node_at(src[s].meta, r->l1_first + i, &(SiftScopeL1Node) {0})->nrefs;
		}
	}
	for (uint32 i = 0; i < n; i++)
	{
		uint32		from = base[ns[i].origin][ns[i].idx];

		for (uint32 q = 0; q < ns[i].nd.nrefs; q++)
			map[ns[i].origin][from + q] = total + q;
		total += ns[i].nd.nrefs;
	}
	for (uint32 s = 0; s < nsrc; s++)
		if (src[s].root != NULL)
		{
			map_months(src[s].meta, src[s].root, map[s], nmap[s], &acc);
			pfree(map[s]);
			pfree(base[s]);
		}
	if (acc.n > 0 && total > 1)
	{
		for (uint32 i = 0; i < acc.n; i++)
			qsort(acc.e[i].ord, acc.e[i].n, sizeof(uint32), u32_cmp);
		initStringInfo(&mm);
		sift_mmap_write(&acc, total, NULL, &mm);
		rec->monthmap = mm.data;
		rec->root.monthmap_len = mm.len;
		rec->root.flags |= SIFT_L2_HAS_MONTHMAP;
	}
	sift_mmap_free(&acc);
	pfree(map);
	pfree(base);
	pfree(nmap);
}

/* The days of the key: those of its nodes */
static SiftScopeDayTable *
join_days(const NodeSrc *ns, uint32 n)
{
	SiftScopeDayTable *days = palloc(sizeof(SiftScopeDayTable));

	sift_sday_init(days);
	for (uint32 i = 0; i < n; i++)
		if (ns[i].nd.day_len > 0)
		{
			char	   *owned;
			const char *bytes = sift_scope_bytes_view(&ns[i].meta->l1, ns[i].nd.day_off, ns[i].nd.day_len, &owned);

			SIFT_INVARIANT(sift_l1_days_read(bytes, ns[i].nd.day_len, days), "scope join: damaged L1 day block");
			if (owned != NULL)
				pfree(owned);
		}
	return days;
}

/* The excluded rows of the key: those of its nodes */
static void
join_excl(const SiftScopeBuildSpec *spec, const NodeSrc *ns, uint32 n, SiftKeyRec *rec)
{
	for (uint32 i = 0; i < n; i++)
	{
		char	   *owned;
		const char *bytes;
		SiftScopeCubeAcc ea;
		SiftScopeMonthTable em;
		SiftScopeDayTable ed;

		if (ns[i].nd.excl_len == 0)
			continue;
		bytes = sift_scope_bytes_view(&ns[i].meta->l1, ns[i].nd.excl_off, ns[i].nd.excl_len, &owned);
		if (rec->excl == NULL)
		{
			rec->excl = palloc0(sizeof(SiftKeyExcl));
			sift_scube_init(&rec->excl->all, spec->shape);
			sift_smonth_init(&rec->excl->months);
			sift_sday_init(&rec->excl->days);
		}
		SIFT_INVARIANT(sift_l1_excl_read(bytes, ns[i].nd.excl_len, &ea, &em, &ed), "scope join: damaged L1 excl block");
		sift_scube_merge(&rec->excl->all, &ea, NULL);
		sift_smonth_merge(&rec->excl->months, spec->shape, &em, NULL);
		sift_sday_merge(&rec->excl->days, spec->shape, &ed, NULL);
		sift_scube_free(&ea);
		sift_smonth_free(&em);
		sift_sday_free(&ed);
		if (owned != NULL)
			pfree(owned);
	}
	if (rec->excl != NULL)
		sift_syear_from_months(&rec->excl->years, spec->shape, &rec->excl->months);
}


static SiftScopeGranRef
moved_ref(void *arg, SiftScopeGranRef ref)
{
	const SiftJoinSrc *s = arg;

	ref.global_granule_idx += s->gidx_shift;
	if (SIFT_SCOPE_REF_SLICED(ref.slice_id))
		ref.slice_id += s->slice_base;
	return ref;
}

/* The refs of a node where the result numbers its granules and slices */
static uint32
node_refs(const NodeSrc *ns, const SiftJoinSrc *src, SiftScopeGranRef *refs)
{
	uint32		n = sift_scope_node_refs(ns->meta, &ns->nd, refs);

	for (uint32 q = 0; q < n; q++)
		refs[q] = moved_ref((void *) &src[ns->origin], refs[q]);
	return n;
}

/* Two nodes of the key that one builder would have written as one: of two sources, together no more than a node holds, one under SIFT_SCOPE_L1_MIN refs, granules in order, members listed exactly or not at all in both */
static bool
coalescible(const NodeSrc *a, uint32 arefs, const NodeSrc *b, const SiftJoinSrc *src)
{
	SiftScopeGranRef ra[SIFT_SCOPE_L1_CAP],
				rb[SIFT_SCOPE_L1_CAP];
	uint32		na;

	if (a->origin == b->origin || arefs + b->nd.nrefs > SIFT_SCOPE_L1_CAP || (arefs >= SIFT_SCOPE_L1_MIN && b->nd.nrefs >= SIFT_SCOPE_L1_MIN) ||
		((a->nd.flags | b->nd.flags) & SIFT_L1_HAS_BLOOM) || (a->nd.bloom_len == 0) != (b->nd.bloom_len == 0))
		return false;
	na = node_refs(a, src, ra);
	(void) node_refs(b, src, rb);
	return ra[na - 1].global_granule_idx < rb[0].global_granule_idx;
}

/* Nodes ns[0..n) of the key as one: their refs one after the other, their members, the sums of their cubes */
static void
coalesce(const SiftScopeBuildSpec *spec, const NodeSrc *ns, uint32 n, const SiftJoinSrc *src, SiftKeyNodeRec *out)
{
	SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
	int64	   *members = NULL;
	uint32		nrefs = 0,
				nmembers = 0;
	SiftScopeCubeAcc all;
	SiftScopeMonthTable months;
	SiftScopeDayTable *days = join_days(ns, n);
	SiftKeyRec excl = {0};
	StringInfoData blk;
	SiftScopeL1Node *d = &out->node;

	memset(out, 0, sizeof(*out));
	nodes_cubes(spec, ns, n, &all, &months);
	sift_smonth_sort(&months);
	d->flags = SIFT_L1_ALL_PURE;
	d->member_lo = ns[0].nd.member_lo;
	d->member_hi = ns[0].nd.member_hi;
	for (uint32 i = 0; i < n; i++)
	{
		nrefs += node_refs(&ns[i], src, refs + nrefs);
		if (ns[i].nd.flags & SIFT_L1_HAS_IMPURE)
			d->flags = SIFT_L1_HAS_IMPURE;
		d->member_lo = Min(d->member_lo, ns[i].nd.member_lo);
		d->member_hi = Max(d->member_hi, ns[i].nd.member_hi);
		d->member_count += ns[i].nd.member_count;
		if (ns[i].nd.bloom_len > 0)
		{
			members = members == NULL ? palloc(sizeof(int64) * SIFT_SCOPE_EXACT_MEMBERS * n) : members;
			sift_scope_bytes_read(&ns[i].meta->l1, ns[i].nd.bloom_off, ns[i].nd.bloom_len, members + nmembers);
			nmembers += ns[i].nd.bloom_len / sizeof(int64);
		}
	}
	if (members != NULL)
		nmembers = sift_i64_sort_unique(members, nmembers);
	if (spec->flags & SIFT_SMETA_DUAL_EXCL)
		join_excl(spec, ns, n, &excl);
	initStringInfo(&blk);
	sift_l1_encode(&blk, d, refs, nrefs, members, nmembers, &all, &months, days,
				   excl.excl != NULL && excl.excl->all.row_count > 0 ? &excl.excl->all : NULL,
				   excl.excl != NULL ? &excl.excl->months : NULL,
				   excl.excl != NULL ? &excl.excl->days : NULL);
	out->block = blk.data;
	out->block_len = blk.len;
	if (excl.excl != NULL)
	{
		sift_scube_free(&excl.excl->all);
		sift_smonth_free(&excl.excl->months);
		sift_sday_free(&excl.excl->days);
		sift_syear_free(&excl.excl->years);
		pfree(excl.excl);
	}
	sift_scube_free(&all);
	sift_smonth_free(&months);
	sift_sday_free(days);
}

bool
sift_join_key(const SiftScopeBuildSpec *spec, int64 key, const SiftJoinSrc *src, uint32 nsrc, const uint32 *depth, uint32 nrings, bool wide, bool coalesce_nodes,
			  SiftKeyRec *rec)
{
	NodeSrc    *ns;
	uint32		n = 0,
				cap = 1;
	SiftScopeCubeAcc all;
	SiftScopeMonthTable months;
	uint64		members = 0;
	StringInfoData l2;

	for (uint32 s = 0; s < nsrc; s++)
		cap += src[s].root == NULL ? 0 : src[s].root->l1_count;
	ns = palloc(sizeof(*ns) * cap);
	for (uint32 s = 0; s < nsrc; s++)
		for (uint32 i = 0; src[s].root != NULL && i < src[s].root->l1_count; i++)
			if (src[s].dirty_node == NULL || !src[s].dirty_node[i])
				ns[n++] = (NodeSrc) {src[s].meta, *sift_scope_node_at(src[s].meta, src[s].root->l1_first + i, &(SiftScopeL1Node) {0}), s, i};
	if (n == 0)
	{
		pfree(ns);
		return false;
	}
	qsort(ns, n, sizeof(*ns), node_src_cmp);

	memset(rec, 0, sizeof(*rec));
	rec->nodes = palloc0(sizeof(SiftKeyNodeRec) * n);
	for (uint32 i = 0, j; i < n; i = j)
	{
		const SiftJoinSrc *s = &src[ns[i].origin];
		SiftKeyNodeRec *nr = &rec->nodes[rec->nnodes++];
		uint32		refs = ns[i].nd.nrefs;

		for (j = i + 1; coalesce_nodes && j < n && coalescible(&ns[j - 1], refs, &ns[j], src); j++)
			refs += ns[j].nd.nrefs;
		if (j > i + 1)
			coalesce(spec, &ns[i], j - i, src, nr);
		else
		{
			nr->node = ns[i].nd;
			nr->block_len = sift_block_end(&ns[i].nd) - ns[i].nd.ref_off;
			nr->block_off = ns[i].nd.ref_off;
			nr->from = ns[i].meta;
			if (s->gidx_shift != 0 || (s->slice_base != 0 && (ns[i].nd.flags & SIFT_L1_HAS_IMPURE)))
				sift_join_node_refs(nr, moved_ref, (void *) s);
		}
		members += nr->node.member_count;
	}
	nodes_cubes(spec, ns, n, &all, &months);
	rec->root.scope_key = key;
	rec->root.row_count = all.row_count;
	rec->root.member_count = (uint32) Min(members, UINT32_MAX);
	rec->root.time_min = all.has_time ? all.time_min : 0;
	rec->root.time_max = all.has_time ? all.time_max : 0;
	rec->root.key_epoch = spec->meta_epoch;
	if (spec->time_leaf >= 0)
		rec->root.flags |= SIFT_L2_NULL_TIME_KNOWN | (sift_scope_months_cover(&months, all.row_count) ? 0 : SIFT_L2_HAS_NULL_TIME);
	if (rec->nnodes == 1)
		rec->root.flags |= SIFT_L2_SINGLE_L1;
	initStringInfo(&l2);
	sift_l2_block(&l2, &rec->root, &all, &months);
	rec->l2block = l2.data;
	rec->l2block_len = l2.len;
	rec->root.all_cube_off = 0;
	if (months.n > 0)
		rec->root.flags |= SIFT_L2_HAS_MONTHS;
	if (spec->flags & SIFT_SMETA_DUAL_EXCL)
		join_excl(spec, ns, n, rec);
	join_rings(src, nsrc, nrings, depth, wide, rec);
	join_monthmap(src, nsrc, ns, n, rec);
	if (spec->time_leaf >= 0)
	{
		rec->l2_years = palloc(sizeof(SiftScopeYearTable));
		sift_syear_from_months(rec->l2_years, spec->shape, &months);
		rec->l2_days = join_days(ns, n);
	}
	sift_scube_free(&all);
	sift_smonth_free(&months);
	pfree(ns);
	return true;
}
