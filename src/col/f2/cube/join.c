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
#include "core/bounds.h"
#include "col/f2/cube/emit_stream.h"
#include "col/f2/cube/int.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/cube/l1_meas.h"
#include "col/f2/cube/part_contrib.h"
#include "col/f2/cube/wire.h"

#define NO_ORD	UINT32_MAX

static inline uint32
src_map_gidx(const SiftJoinSrc *s, uint32 gidx)
{
	return sift_src_map_gidx(s->part_gidx_map, s->npart_gidx_map, s->gidx_shift, gidx);
}

static inline bool
src_needs_ref_rewrite(const SiftJoinSrc *s, const SiftScopeL1Node *nd, SiftJoinRefFn ref_fn)
{
	return s->gidx_shift != 0 || s->part_gidx_map != NULL ||
		((s->slice_base != 0 || ref_fn != NULL) && (nd->flags & SIFT_L1_HAS_IMPURE));
}

static inline bool
block_fits(uint32 base, uint32 blk_len, uint32 off, uint32 len)
{
	return off >= base && off - base <= blk_len && len <= blk_len - (off - base);
}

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

static uint32
decode_refs_buf(const char *p, uint32 len, uint32 nrefs, SiftScopeGranRef *out)
{
	WireCur		c;
	int64		prev = 0;

	wire_cur(&c, p, len);
	for (uint32 i = 0; i < nrefs; i++)
	{
		uint64		g = wire_get_var(&c);
		uint32		slice = (uint32) wire_get_var(&c) - 1;

		prev = i == 0 ? wire_unzig(g) : prev + wire_unzig(g);
		out[i] = (SiftScopeGranRef) {(uint32) prev, slice};
	}
	SIFT_INVARIANT(!c.bad, "scope join: a damaged ref list");
	return nrefs;
}

/* The node over its new block blk (refs grown or shrunk by shift): its offsets become relative to the block, a legacy absolute node's too */
static void
finish_node_refs(SiftKeyNodeRec *nr, StringInfo blk, uint32 old_len)
{
	char	   *copy = blk->data;
	const int64 shift = (int64) blk->len - (int64) nr->block_len;
	const uint32 base = (nr->node.flags & SIFT_L1_REL_OFF) != 0 ? 0 : nr->node.ref_off;
	const uint32 cbase = (nr->node.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0 ? 0 : base;

	nr->node.ref_len = (uint32) (blk->len - (nr->block_len - old_len));
	if (nr->node.bloom_len > 0)
		nr->node.bloom_off = sift_scope_shift_u32(nr->node.bloom_off - base, shift, "scope level-1 bloom");
	nr->node.all_cube_off = sift_scope_shift_u32(nr->node.all_cube_off - base, shift, "scope level-1 cube");
	if (nr->node.nmonths > 0)
	{
		nr->node.month_dir_off = sift_scope_shift_u32(nr->node.month_dir_off - base, shift, "scope level-1 month directory");
		for (uint32 i = 0; i < nr->node.nmonths; i++)
		{
			SiftScopeMonthCell c;
			char	   *at = copy + nr->node.month_dir_off + (Size) i * sizeof(c);

			memcpy(&c, at, sizeof(c));
			c.cube_off = sift_scope_shift_u32(c.cube_off - cbase, shift, "scope level-1 month cube");
			memcpy(at, &c, sizeof(c));
		}
	}
	if (nr->node.day_len > 0)
		nr->node.day_off = sift_scope_shift_u32(nr->node.day_off - base, shift, "scope level-1 days");
	if (nr->node.excl_len > 0)
		nr->node.excl_off = sift_scope_shift_u32(nr->node.excl_off - base, shift, "scope level-1 excl");
	nr->node.flags |= SIFT_L1_REL_OFF | SIFT_L1_CELL_REL;
	nr->block = copy;
	nr->block_len = blk->len;
}

static void
rewrite_node_refs_buf(SiftKeyNodeRec *nr, const char *src_blk, uint32 src_len, const SiftScopeGranRef *refs)
{
	StringInfoData blk;
	uint32		old_len = nr->node.ref_len;

	initStringInfo(&blk);
	sift_put_refs(&blk, refs, nr->node.nrefs);
	appendBinaryStringInfo(&blk, src_blk + old_len, (int) (src_len - old_len));
	finish_node_refs(nr, &blk, old_len);
}

void
sift_join_rec_copy_stream(SiftEmitStream *st, const SiftScopeMeta *m, uint32 ord, const SiftScopeL2Root *root,
						  SiftJoinRefFn ref_fn, void *ref_arg)
{
	const uint32 l2_base = (root->flags & SIFT_L2_REL_OFF) != 0 ? 0 : root->all_cube_off;
	const uint64 l2_end = root->nmonths > 0 ?
		(uint64) root->month_dir_off + (uint64) root->nmonths * sizeof(SiftScopeMonthCell) :
		(uint64) l2_base + root->all_cube_len;
	SiftKeyRec	rec = {0};

	SIFT_INVARIANT(!m->topk_packed, "scope join: the rings of the summary were not unpacked");
	SIFT_INVARIANT(l2_end >= l2_base && l2_end - l2_base <= UINT32_MAX, "scope join: level-2 block length overflows");
	sift_emit_stream_key_begin(st);
	for (uint32 i = 0; i < root->l1_count; i++)
	{
		SiftScopeL1Node nd_buf = {0};
		const SiftScopeL1Node *nd = sift_scope_node_at(m, root->l1_first + i, &nd_buf);
		const uint32 old_base = (nd->flags & SIFT_L1_REL_OFF) != 0 ? 0 : nd->ref_off;
		const uint64 bend = sift_block_end(nd);
		SiftKeyNodeRec nr = {0};

		CHECK_FOR_INTERRUPTS();
		SIFT_INVARIANT(bend >= old_base && bend - old_base <= UINT32_MAX, "scope join: level-1 block length overflows");
		nr.node = *nd;
		nr.block_len = (uint32) (bend - old_base);
		nr.block_off = sift_scope_l1_base(m, nd);
		nr.from = m;
		if (ref_fn != NULL && (nr.node.flags & SIFT_L1_HAS_IMPURE))
			sift_join_node_refs(&nr, ref_fn, ref_arg);
		sift_emit_stream_l1_node(st, &nr);
		if (nr.block != NULL)
			pfree((void *) nr.block);
	}
	rec.root = *root;
	rec.from_ord = ord;
	rec.from = m;
	rec.topk_wide = (m->hdr.flags & SIFT_SMETA_TOPK_WIDE) != 0;
	rec.l2block_len = (uint32) (l2_end - l2_base);
	rec.l2block_off = root->all_cube_off;
	sift_emit_stream_key_finish(st, &rec);
}

void
sift_join_node_refs(SiftKeyNodeRec *nr, SiftJoinRefFn fn, void *arg)
{
	SiftScopeGranRef *refs = palloc(sizeof(*refs) * nr->node.nrefs);
	StringInfoData blk;
	uint32		old_len = nr->node.ref_len;

	if (nr->block != NULL)
		decode_refs_buf(nr->block, old_len, nr->node.nrefs, refs);
	else
		sift_scope_node_refs(nr->from, &nr->node, refs);
	for (uint32 i = 0; i < nr->node.nrefs; i++)
		refs[i] = fn(arg, refs[i]);
	initStringInfo(&blk);
	sift_put_refs(&blk, refs, nr->node.nrefs);
	if (nr->block != NULL)
		appendBinaryStringInfo(&blk, nr->block + old_len, (int) (nr->block_len - old_len));
	else
		sift_scope_bytes_append(&blk, &nr->from->l1, nr->block_off + old_len, nr->block_len - old_len);
	finish_node_refs(nr, &blk, old_len);
	pfree(refs);
}

void
sift_l1_encode(StringInfo blk, SiftScopeL1Node *d, const SiftScopeGranRef *refs, uint32 nrefs, const int64 *members, uint32 nmembers, const SiftScopeCubeAcc *all,
			   const SiftScopeMonthTable *months, const SiftScopeDayTable *days, const SiftScopeCubeAcc *excl_all, const SiftScopeMonthTable *excl_months,
			   const SiftScopeDayTable *excl_days)
{
	sift_l1_encode_full(blk, d, refs, nrefs, members, nmembers, NULL, 0, all, months, days, excl_all, excl_months, excl_days);
}

typedef struct NodeSrc
{
	const SiftScopeMeta *meta;
	SiftScopeL1Node nd;
	uint32		origin;			/* the source of the node */
	uint32		idx;			/* the node's place among those of its key in its own object */
	uint64		part_id;		/* owning base partition id (0 on legacy) */
} NodeSrc;

typedef struct NodeLoaded
{
	const char *blk;			/* points into meta->l1.p or buf */
	uint32		blk_len;
	char	   *buf;			/* reusable scratch buffer */
	uint32		buf_cap;
	SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
	uint32		nrefs;
	bool		refs_decoded;
	bool		valid;
} NodeLoaded;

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

static SiftScopeGranRef
moved_ref(void *arg, SiftScopeGranRef ref)
{
	const SiftJoinSrc *s = arg;

	ref.global_granule_idx = src_map_gidx(s, ref.global_granule_idx);
	if (SIFT_SCOPE_REF_SLICED(ref.slice_id))
		ref.slice_id += s->slice_base;
	return ref;
}

static void
ensure_refs(NodeLoaded *nl, const NodeSrc *ns, const SiftJoinSrc *s, SiftJoinRefFn ref_fn, void *ref_arg)
{
	if (nl->refs_decoded)
		return;
	SIFT_INVARIANT(ns->nd.ref_len <= nl->blk_len, "scope join: level-1 ref range outside block");
	nl->nrefs = decode_refs_buf(nl->blk, ns->nd.ref_len, ns->nd.nrefs, nl->refs);
	for (uint32 q = 0; q < nl->nrefs; q++)
	{
		nl->refs[q] = moved_ref((void *) s, nl->refs[q]);
		if (ref_fn != NULL)
			nl->refs[q] = ref_fn(ref_arg, nl->refs[q]);
	}
	nl->refs_decoded = true;
}

/* Read one L1 node's contiguous block [ref_off .. block_end) once into nl: the block a refresh patched it into, else its stored one */
static void
load_node(NodeLoaded *nl, const NodeSrc *ns, const SiftJoinSrc *s, bool need_refs, SiftJoinRefFn ref_fn, void *ref_arg)
{
	const SiftKeyNodeRec *patched = s->patched_nodes != NULL && s->patched_nodes[ns->idx].block != NULL ? &s->patched_nodes[ns->idx] : NULL;

	if (patched != NULL)
	{
		nl->blk = patched->block;
		nl->blk_len = patched->block_len;
	}
	else
	{
		const SiftScopeL1Node *nd = &ns->nd;
		const uint32 old_base = (nd->flags & SIFT_L1_REL_OFF) != 0 ? 0 : nd->ref_off;
		const uint64 blk_off = sift_scope_l1_base(ns->meta, nd);
		const uint64 bend = sift_block_end(nd);
		uint32		blen;

		SIFT_INVARIANT(bend >= old_base && bend - old_base <= UINT32_MAX, "scope join: level-1 block length overflows");
		blen = (uint32) (bend - old_base);
		if (ns->meta->l1.p != NULL)
		{
			SIFT_INVARIANT(sift_scope_bytes_fit(&ns->meta->l1, blk_off, blen), "scope join: level-1 block outside section");
			nl->blk = ns->meta->l1.p + blk_off;
		}
		else
		{
			if (blen > nl->buf_cap)
			{
				uint32		ncap = nl->buf_cap == 0 ? 4096 : nl->buf_cap;

				while (ncap < blen)
					ncap = ncap > UINT32_MAX / 2 ? blen : ncap * 2;
				nl->buf = nl->buf == NULL ? palloc(ncap) : repalloc(nl->buf, ncap);
				nl->buf_cap = ncap;
			}
			if (blen > 0)
				sift_scope_bytes_read(&ns->meta->l1, blk_off, blen, nl->buf);
			nl->blk = nl->buf;
		}
		nl->blk_len = blen;
	}
	nl->refs_decoded = false;
	nl->valid = true;
	if (need_refs)
		ensure_refs(nl, ns, s, ref_fn, ref_arg);
}

static inline void
swap_loaded(NodeLoaded *a, NodeLoaded *b)
{
	NodeLoaded	tmp = *a;

	*a = *b;
	*b = tmp;
}

static void
node_loaded_free(NodeLoaded *nl)
{
	if (nl->buf != NULL)
		pfree(nl->buf);
	nl->buf = NULL;
	nl->buf_cap = 0;
}

static void
merge_excl_into(SiftScopeShape shape, SiftKeyExcl **dstp,
				const SiftScopeCubeAcc *ea, const SiftScopeMonthTable *em, const SiftScopeDayTable *ed)
{
	if (*dstp == NULL)
	{
		*dstp = palloc0(sizeof(SiftKeyExcl));
		sift_scube_init(&(*dstp)->all, shape);
		sift_smonth_init(&(*dstp)->months);
		sift_sday_init(&(*dstp)->days);
	}
	sift_scube_merge(&(*dstp)->all, ea, NULL);
	sift_smonth_merge(&(*dstp)->months, shape, em, NULL);
	sift_sday_merge(&(*dstp)->days, shape, ed, NULL);
}

/*
 * Single-pass decode of all-time cube, linear month directory + month cubes,
 * days, and excl directly from an already-buffered contiguous L1 node block.
 */
static void
decode_node_block(const SiftScopeBuildSpec *spec, const SiftScopeMeta *meta, const SiftScopeL1Node *nd, const char *blk, uint32 blk_len,
				  SiftScopeCubeAcc *all, SiftScopeMonthTable *months, SiftScopeDayTable *days, SiftKeyExcl **excl,
				  SiftScopeShape c_shape, SiftScopeCubeAcc *c_all, SiftScopeMonthTable *c_months, SiftScopeDayTable *c_days, SiftKeyExcl **c_excl)
{
	const SiftScopeSection bsec = {.p = blk, .len = blk_len};
	const uint32 base = (nd->flags & SIFT_L1_REL_OFF) != 0 ? 0 : nd->ref_off;
	const uint32 cbase = (nd->flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0 ? 0 : base;
	SiftScopeCubeAcc c;

	SIFT_INVARIANT(block_fits(base, blk_len, nd->all_cube_off, nd->all_cube_len) &&
				   sift_scube_read_ext(meta, &bsec, nd->all_cube_off - base, nd->all_cube_len, SIFT_SCOPE_NEED_ALL, &c),
				   "scope join: a node whose cube does not read");
	if (all != NULL)
		sift_scube_merge(all, &c, NULL);
	if (c_all != NULL)
		sift_scube_merge(c_all, &c, NULL);
	sift_scube_free(&c);

	if (nd->nmonths > 0 && (months != NULL || c_months != NULL))
	{
		const uint32 dir_bytes = (uint32) nd->nmonths * (uint32) sizeof(SiftScopeMonthCell);
		const char *dir;

		SIFT_INVARIANT(block_fits(base, blk_len, nd->month_dir_off, dir_bytes),
					   "scope join: level-1 month directory outside block");
		dir = blk + (nd->month_dir_off - base);
		for (uint32 j = 0; j < nd->nmonths; j++)
		{
			SiftScopeMonthCell cell;

			memcpy(&cell, dir + (Size) j * sizeof(cell), sizeof(cell));
			SIFT_INVARIANT(block_fits(cbase, blk_len, cell.cube_off, cell.cube_len) &&
						   sift_scube_read_ext(meta, &bsec, cell.cube_off - cbase, cell.cube_len, SIFT_SCOPE_NEED_ALL, &c),
						   "scope join: a month cube of a node that does not read");
			if (months != NULL)
				sift_smonth_merge_cube(months, spec->shape, cell.month_id, &c, NULL);
			if (c_months != NULL)
				sift_smonth_merge_cube(c_months, c_shape, cell.month_id, &c, NULL);
			sift_scube_free(&c);
		}
	}

	if (nd->day_len > 0 && (days != NULL || c_days != NULL ||
							((nd->flags & SIFT_L1_MONTHS_FROM_DAYS) && (months != NULL || c_months != NULL))))
	{
		const bool	need_mo = (nd->flags & SIFT_L1_MONTHS_FROM_DAYS) && (months != NULL || c_months != NULL);
		const char *dbytes;

		SIFT_INVARIANT(block_fits(base, blk_len, nd->day_off, nd->day_len),
					   "scope join: level-1 day block outside block");
		dbytes = blk + (nd->day_off - base);
		if (!need_mo && days != NULL && c_days == NULL)
			SIFT_INVARIANT(sift_l1_days_read(dbytes, nd->day_len, days), "scope join: damaged L1 day block");
		else if (!need_mo && c_days != NULL && days == NULL)
			SIFT_INVARIANT(sift_l1_days_read(dbytes, nd->day_len, c_days), "scope join: damaged L1 day block");
		else
		{
			SiftScopeDayTable td;

			sift_sday_init(&td);
			SIFT_INVARIANT(sift_l1_days_read(dbytes, nd->day_len, &td), "scope join: damaged L1 day block");
			if (need_mo)
			{
				if (months != NULL)
					sift_smonth_from_days(months, spec->shape, &td);
				if (c_months != NULL)
					sift_smonth_from_days(c_months, c_shape, &td);
			}
			if (days != NULL)
				sift_sday_merge(days, spec->shape, &td, NULL);
			if (c_days != NULL)
				sift_sday_merge(c_days, c_shape, &td, NULL);
			sift_sday_free(&td);
		}
	}

	if ((spec->flags & SIFT_SMETA_DUAL_EXCL) && nd->excl_len > 0 && (excl != NULL || c_excl != NULL))
	{
		SiftScopeCubeAcc ea;
		SiftScopeMonthTable em;
		SiftScopeDayTable ed;

		SIFT_INVARIANT(block_fits(base, blk_len, nd->excl_off, nd->excl_len) &&
					   sift_l1_excl_read(blk + (nd->excl_off - base), nd->excl_len, &ea, &em, &ed),
					   "scope join: damaged L1 excl block");
		if (excl != NULL)
			merge_excl_into(spec->shape, excl, &ea, &em, &ed);
		if (c_excl != NULL)
			merge_excl_into(c_shape, c_excl, &ea, &em, &ed);
		sift_scube_free(&ea);
		sift_smonth_free(&em);
		sift_sday_free(&ed);
	}
}

static bool
taken_row(const SiftJoinSrc *src, SiftScopeNewest e)
{
	return sift_u64_has(src->taken, src->ntaken, (uint64) e.gidx << 16 | e.row_ord);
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
		excl = sift_scope_ring_excl_mask_ord(src[s].meta,
											 src[s].root_ord != UINT32_MAX ? src[s].root_ord : sift_scope_root_ordinal(src[s].meta, r),
											 ring);
		if (k == SIFT_SCOPE_TOPK_CAP || (sift_scope_ring_present(src[s].meta, r, ring) && sift_scope_ring_partial(r, ring)))
		{
			if (k > 0)
			{
				SiftScopeNewest last = slot[k - 1];

				last.gidx = src_map_gidx(&src[s], last.gidx);
				if (!limited || sift_newest_cmp(&last, &limit) > 0)
					limit = last;
			}
			else
				none_valid = true;
			limited = true;
		}
		for (uint32 i = 0; i < k; i++)
			if (!in_sorted(src[s].drop, src[s].ndrop, slot[i].gidx) && !taken_row(&src[s], slot[i]))
			{
				cand_excl[n] = (excl >> i) & 1;
				cand[n] = slot[i];
				cand[n].gidx = src_map_gidx(&src[s], cand[n].gidx);
				n++;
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
		any |= h[r].n > 0 || part;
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
join_monthmap(const SiftJoinSrc *src, uint32 nsrc, const NodeSrc *ns, uint32 n, uint32 nl2_months, SiftKeyRec *rec)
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
		uint32		at = 0;

		if (r == NULL)
			continue;
		base[s] = palloc(sizeof(uint32) * Max(r->l1_count, 1));
		for (uint32 i = 0; i < r->l1_count; i++)
		{
			base[s][i] = at;
			at += sift_scope_node_at(src[s].meta, r->l1_first + i, &(SiftScopeL1Node) {0})->nrefs;
		}
		nmap[s] = at;
		map[s] = palloc(sizeof(uint32) * Max(nmap[s], 1));
		memset(map[s], 0xFF, sizeof(uint32) * Max(nmap[s], 1));
	}
	for (uint32 i = 0; i < n; i++)
	{
		const uint32 s = ns[i].origin;
		const uint32 ni = ns[i].idx;
		const uint32 from = base[s][ni];

		if (src[s].dirty_refs != NULL && src[s].dirty_refs[ni] != 0)
		{
			const uint32 old_n = sift_scope_node_at(src[s].meta, src[s].root->l1_first + ni, &(SiftScopeL1Node) {0})->nrefs;
			const uint64 mask = src[s].dirty_refs[ni];

			for (uint32 q = 0; q < old_n; q++)
				if (!(mask & (UINT64_C(1) << q)))
					map[s][from + q] = total++;
		}
		else
		{
			for (uint32 q = 0; q < ns[i].nd.nrefs; q++)
				map[s][from + q] = total + q;
			total += ns[i].nd.nrefs;
		}
	}
	for (uint32 s = 0; s < nsrc; s++)
		if (src[s].root != NULL)
		{
			map_months(src[s].meta, src[s].root, map[s], nmap[s], &acc);
			pfree(map[s]);
			pfree(base[s]);
		}
	if (sift_mmap_stored(&acc, total, nl2_months))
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

/* Coalesce a run starting at start (with cur=ns[start] and next=ns[start+1] pre-loaded & verified coalescible) in one pass, updating key-level L2 state simultaneously */
static uint32
coalesce_run(const SiftScopeBuildSpec *spec, const NodeSrc *ns, uint32 n, uint32 start,
			 const SiftJoinSrc *src, SiftJoinRefFn ref_fn, void *ref_arg,
			 NodeLoaded *cur, NodeLoaded *next, SiftKeyNodeRec *out,
			 SiftScopeCubeAcc *all, SiftScopeMonthTable *months, SiftScopeDayTable *l2_days, SiftKeyRec *rec)
{
	SiftScopeGranRef refs[SIFT_SCOPE_L1_CAP];
	SiftCoalMemMode mode = SIFT_COAL_MEM_RANGE;
	int64	   *cmembers = NULL;
	char	   *cbloom = NULL;
	uint32		nrefs = 0,
				ncmembers = 0,
				cmembers_cap = 0,
				cbloom_len = 0,
				k = start;
	uint64		cbloom_members = 0,
				sum_members = 0;
	SiftScopeCubeAcc c_all;
	SiftScopeMonthTable c_months;
	SiftScopeDayTable c_days;
	SiftKeyExcl *c_excl = NULL;
	const bool	l1_meas = (spec->flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
	const SiftScopeShape l1_sh = l1_meas ? sift_scope_meas_only_shape(spec->shape) : spec->shape;
	StringInfoData blk;
	SiftScopeL1Node *d = &out->node;

	memset(out, 0, sizeof(*out));
	sift_scube_init(&c_all, l1_sh);
	sift_smonth_init(&c_months);
	sift_sday_init(&c_days);
	d->flags = SIFT_L1_ALL_PURE;
	d->member_lo = ns[start].nd.member_lo;
	d->member_hi = ns[start].nd.member_hi;

	while (k < n)
	{
		const SiftScopeL1Node *nd = &ns[k].nd;

		memcpy(refs + nrefs, cur->refs, sizeof(SiftScopeGranRef) * cur->nrefs);
		nrefs += cur->nrefs;
		if (nd->flags & SIFT_L1_HAS_IMPURE)
			d->flags = SIFT_L1_HAS_IMPURE;
		d->member_lo = Min(d->member_lo, nd->member_lo);
		d->member_hi = Max(d->member_hi, nd->member_hi);
		sum_members += nd->member_count;
		sift_join_coal_fold_members(nd, cur->blk, cur->blk_len, k == start, &mode,
									&cmembers, &ncmembers, &cmembers_cap,
									&cbloom, &cbloom_len, &cbloom_members);
		decode_node_block(spec, ns[k].meta, nd, cur->blk, cur->blk_len,
						  l1_meas ? NULL : all, l1_meas ? NULL : months,
						  l1_meas ? NULL : l2_days, l1_meas ? NULL : &rec->excl,
						  l1_sh, &c_all, &c_months, &c_days, &c_excl);

		if (k == start)
		{
			/* next is already loaded with start + 1 and verified coalescible */
			swap_loaded(cur, next);
			next->valid = false;
			k++;
			continue;
		}
		if (k + 1 < n && ns[k].part_id == ns[k + 1].part_id)
		{
			const bool	meta_ok = sift_join_coalescible_state(mode, nrefs, cbloom_len,
															  mode == SIFT_COAL_MEM_EXACT ? (uint64) ncmembers : cbloom_members,
															  &ns[k + 1].nd);
			const bool	bloom_chk = !meta_ok &&
				sift_join_bloom_pair_candidate(mode, nrefs, cbloom_len, &ns[k + 1].nd);

			if (meta_ok || bloom_chk)
			{
				load_node(next, &ns[k + 1], &src[ns[k + 1].origin], true, ref_fn, ref_arg);
				if (refs[nrefs - 1].global_granule_idx < next->refs[0].global_granule_idx &&
					(meta_ok || sift_join_bloom_union_fits(cbloom, cbloom_len, &ns[k + 1].nd, next->blk, next->blk_len)))
				{
					swap_loaded(cur, next);
					next->valid = false;
					k++;
					continue;
				}
			}
		}
		k++;
		break;
	}

	sift_smonth_sort(&c_months);
	d->member_count = (uint32) Min(sum_members, UINT32_MAX);
	if (mode == SIFT_COAL_MEM_EXACT && cmembers != NULL)
		ncmembers = sift_i64_sort_unique(cmembers, ncmembers);
	initStringInfo(&blk);
	sift_l1_encode_full(&blk, d, refs, nrefs,
						mode == SIFT_COAL_MEM_EXACT ? cmembers : NULL,
						mode == SIFT_COAL_MEM_EXACT ? ncmembers : 0,
						mode == SIFT_COAL_MEM_BLOOM ? cbloom : NULL,
						mode == SIFT_COAL_MEM_BLOOM ? cbloom_len : 0,
						&c_all, &c_months, &c_days,
						c_excl != NULL && c_excl->all.row_count > 0 ? &c_excl->all : NULL,
						c_excl != NULL ? &c_excl->months : NULL,
						c_excl != NULL ? &c_excl->days : NULL);
	out->block = blk.data;
	out->block_len = blk.len;
	if (cmembers != NULL)
		pfree(cmembers);
	if (cbloom != NULL)
		pfree(cbloom);
	sift_key_excl_free(&c_excl);
	sift_scube_free(&c_all);
	sift_smonth_free(&c_months);
	sift_sday_free(&c_days);
	return k;
}

bool
sift_join_key_stream(SiftEmitStream *st, const SiftScopeBuildSpec *spec, int64 key,
					 const SiftJoinSrc *src, uint32 nsrc, const uint32 *depth, uint32 nrings,
					 bool wide, bool coalesce_nodes, SiftJoinRefFn ref_fn, void *ref_arg)
{
	NodeSrc    *ns;
	uint32		n = 0,
				cap = 1,
				out_nnodes = 0;
	SiftScopeCubeAcc all;
	SiftScopeMonthTable months;
	uint64		members = 0;
	StringInfoData l2;
	NodeLoaded	cur = {0},
				next = {0};
	SiftKeyRec	rec = {0};
	const bool	l1_meas = (spec->flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;

	for (uint32 s = 0; s < nsrc; s++)
		cap += src[s].root == NULL ? 0 : src[s].root->l1_count;
	ns = palloc(sizeof(*ns) * cap);
	sift_phase_visit(sift_resource_id(scope_native_v3, join_key_stream_visits, count));
	for (uint32 s = 0; s < nsrc; s++)
		for (uint32 i = 0; src[s].root != NULL && i < src[s].root->l1_count; i++)
			if (src[s].dirty_node == NULL || !src[s].dirty_node[i])
			{
				const SiftScopeL1Node *stored = sift_scope_node_at(src[s].meta, src[s].root->l1_first + i, &(SiftScopeL1Node) {0});
				const bool	patched = src[s].patched_nodes != NULL && src[s].patched_nodes[i].block != NULL;

				ns[n++] = (NodeSrc) {src[s].meta, patched ? src[s].patched_nodes[i].node : *stored, s, i,
					sift_scope_node_part_id(src[s].meta, stored)};
			}
	if (n == 0)
	{
		pfree(ns);
		return false;
	}
	qsort(ns, n, sizeof(*ns), node_src_cmp);

	sift_scube_init(&all, spec->shape);
	sift_smonth_init(&months);
	if (spec->time_leaf >= 0)
	{
		rec.l2_days = palloc(sizeof(SiftScopeDayTable));
		sift_sday_init(rec.l2_days);
	}
	if (l1_meas)
		sift_join_merge_l2_sources(spec, src, nsrc, &all, &months, rec.l2_days, &rec.excl);

	/* Stream L1 nodes directly to st->out one node at a time (O(1) L1 RAM per key) */
	sift_emit_stream_key_begin(st);
	for (uint32 i = 0; i < n;)
	{
		const SiftJoinSrc *s = &src[ns[i].origin];
		const bool	patched = s->patched_nodes != NULL && s->patched_nodes[ns[i].idx].block != NULL;
		SiftKeyNodeRec nr = {0};
		bool		can_coal;

		CHECK_FOR_INTERRUPTS();
		if (next.valid)
		{
			swap_loaded(&cur, &next);
			next.valid = false;
		}
		else
			load_node(&cur, &ns[i], s, false, ref_fn, ref_arg);

		can_coal = coalesce_nodes && !sift_scope_independent_slices(spec->flags, spec->time_leaf) &&
			i + 1 < n && ns[i].part_id == ns[i + 1].part_id &&
			sift_join_coalescible_pair(&ns[i].nd, &ns[i + 1].nd);
		{
			const bool	bloom_start = !can_coal && coalesce_nodes &&
				!sift_scope_independent_slices(spec->flags, spec->time_leaf) &&
				i + 1 < n && ns[i].part_id == ns[i + 1].part_id &&
				(ns[i].nd.flags & SIFT_L1_FULL_SHAPE) == 0 &&
				(ns[i].nd.flags & SIFT_L1_HAS_BLOOM) != 0 &&
				sift_join_bloom_pair_candidate(SIFT_COAL_MEM_BLOOM, ns[i].nd.nrefs, ns[i].nd.bloom_len, &ns[i + 1].nd);

			if (can_coal || bloom_start)
			{
				ensure_refs(&cur, &ns[i], s, ref_fn, ref_arg);
				load_node(&next, &ns[i + 1], &src[ns[i + 1].origin], true, ref_fn, ref_arg);
				can_coal = cur.refs[cur.nrefs - 1].global_granule_idx < next.refs[0].global_granule_idx &&
					(can_coal || sift_join_bloom_nodes_fit(&ns[i].nd, cur.blk, cur.blk_len,
														   &ns[i + 1].nd, next.blk, next.blk_len));
			}
		}
		if (can_coal)
			i = coalesce_run(spec, ns, n, i, src, ref_fn, ref_arg, &cur, &next, &nr, &all, &months, rec.l2_days, &rec);
		else
		{
			nr.node = ns[i].nd;
			nr.block_len = cur.blk_len;
			if (patched)
				nr.block = cur.blk;
			else
			{
				nr.block_off = sift_scope_l1_base(ns[i].meta, &ns[i].nd);
				nr.from = ns[i].meta;
			}
			if (src_needs_ref_rewrite(s, &ns[i].nd, ref_fn))
			{
				ensure_refs(&cur, &ns[i], s, ref_fn, ref_arg);
				rewrite_node_refs_buf(&nr, cur.blk, cur.blk_len, cur.refs);
			}
			if (!l1_meas)
				decode_node_block(spec, ns[i].meta, &ns[i].nd, cur.blk, cur.blk_len,
								  &all, &months, rec.l2_days, &rec.excl,
								  spec->shape, NULL, NULL, NULL, NULL);
			i++;
		}
		sift_emit_stream_l1_node(st, &nr);
		if (nr.block != NULL && (!patched || nr.block != cur.blk))
			pfree((void *) nr.block);
		out_nnodes++;
		members += nr.node.member_count;
	}
	node_loaded_free(&cur);
	node_loaded_free(&next);

	if (rec.excl != NULL)
		sift_syear_from_months(&rec.excl->years, spec->shape, &rec.excl->months);
	rec.root.scope_key = key;
	rec.root.row_count = all.row_count;
	rec.root.member_count = (uint32) Min(members, UINT32_MAX);
	rec.root.time_min = all.has_time ? all.time_min : 0;
	rec.root.time_max = all.has_time ? all.time_max : 0;
	rec.root.key_epoch = spec->meta_epoch;
	if (spec->time_leaf >= 0)
		rec.root.flags |= SIFT_L2_NULL_TIME_KNOWN | (sift_scope_months_cover(&months, all.row_count) ? 0 : SIFT_L2_HAS_NULL_TIME);
	if (out_nnodes == 1)
		rec.root.flags |= SIFT_L2_SINGLE_L1;
	{
		bool		part_local = false;

		if (l1_meas && !spec->legacy_f2 && n > 1 && src[0].meta != NULL && sift_scope_is_part_aligned(src[0].meta))
		{
			uint64		first_pid = 0;

			for (uint32 i = 0; i < n; i++)
			{
				const uint64 pid = ns[i].part_id;

				if (pid == 0)
					continue;
				if (first_pid == 0)
					first_pid = pid;
				else if (pid != first_pid)
				{
					part_local = true;
					break;
				}
			}
		}
		if (part_local)
		{
			rec.root.flags |= SIFT_L2_PART_LOCAL;
			if (rec.l2_days != NULL)
			{
				sift_sday_free(rec.l2_days);
				pfree(rec.l2_days);
				rec.l2_days = NULL;
			}
		}
		else
		{
			const uint32 top2_min = sift_ext_top2_key_min(all.row_count);

			initStringInfo(&l2);
			sift_l2_block_ex(&l2, &rec.root, &all, &months, sift_emit_stream_opt(st), top2_min);
			rec.l2block = l2.data;
			rec.l2block_len = l2.len;
			rec.root.all_cube_off = 0;
			if (months.n > 0)
				rec.root.flags |= SIFT_L2_HAS_MONTHS;
		}
		join_rings(src, nsrc, nrings, depth, wide, &rec);
		join_monthmap(src, nsrc, ns, n, months.n, &rec);
		if (!part_local && months.n > 1)
		{
			rec.l2_years = palloc(sizeof(SiftScopeYearTable));
			sift_syear_from_months(rec.l2_years, spec->shape, &months);
		}
	}
	sift_emit_stream_key_finish(st, &rec);
	sift_key_rec_free(&rec, false);
	sift_scube_free(&all);
	sift_smonth_free(&months);
	pfree(ns);
	return true;
}
