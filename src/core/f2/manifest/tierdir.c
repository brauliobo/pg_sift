/*
 * core/f2/manifest/tierdir.c - the tier directory of the manifest of format major 2:
 * a copy-on-write B+tree of SiftTierPartRef entries ordered by ascending part_gen
 * (core/f2/tier.h, core/f2/manifest/tierdir.h).
 *
 * Leaf pages hold up to SIFT_TIERDIR_CAP (84) refs with next_blk = InvalidBlockNumber;
 * interior pages hold up to SIFT_TIERDIR_INT_CAP (337) child keys. A manifest commit
 * that adds, updates, expires, or drops k refs copies only the O(k * log N) pages along
 * the modified paths and shares every untouched subtree with prior snapshots; replaced
 * pages go to ch->old for deferred FSM release after the commit publishes.
 */
#include "core/host.h"

#include "col/f2/meta.h"
#include "core/f2/chain_io.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/tierdir.h"
#include "core/page_io.h"
#include "storage/standby.h"
#include "utils/timestamp.h"
#include "core/cmp.h"

#define TDIR(p)		((SiftTierDirPageData *) SiftPageGetData(p))
#define TINT(p)		((SiftTierDirIntPageData *) SiftPageGetData(p))

typedef struct TierOp
{
	uint64		part_gen;
	bool		is_drop;
	SiftTierPartRef ref;
} TierOp;

typedef struct TierEditCtx
{
	Relation	rel;
	Tree	   *t;
	Change	   *ch;
	BlkVec	   *created;
	const TierOp *ops;
	int			nops;
	SiftTierDirKey *top;
	int			ntop;
	int			top_level;
	bool		changed;
	BlockNumber root_blk;
	uint64		gen;
	uint64		version;
	int			created_start;
	bool		root_shrank;
} TierEditCtx;

static int
tier_ref_cmp(const void *a, const void *b)
{
	uint64		x = ((const SiftTierPartRef *) a)->part_gen,
				y = ((const SiftTierPartRef *) b)->part_gen;

	return x < y ? -1 : x > y;
}

static uint64
edit_gen(TierEditCtx *ctx)
{
	if (ctx->gen == 0)
		ctx->gen = sift_manifest_new_gen(ctx->rel, 1);
	return ctx->gen;
}

/* Read and validate one SIFT_PT_TIERDIR page (leaf or interior). */
static Page
read_tier_page(Relation rel, BlockNumber blk, int expected_level, uint64 max_gen,
			   bool is_root, const SiftTierDirKey *parent, int *pages)
{
	Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
	Page		copy = palloc(BLCKSZ);
	uint32		magic;

	memcpy(copy, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect(rel, copy, blk, SIFT_PT_TIERDIR, is_root ? max_gen : 0, 0);
	if (!sift_page_sum_ok(copy))
		SIFT_CORRUPT(rel, "Block %u: the checksum of the tier directory page is wrong.", blk);
	magic = *(const uint32 *) SiftPageGetData(copy);
	if (magic == SIFT_TIERDIR_MAGIC)
	{
		const SiftTierDirPageData *d = TDIR(copy);
		const char *why;

		if (expected_level >= 0 && expected_level != 0)
			SIFT_CORRUPT(rel, "Block %u: expected interior tier directory level %d, found leaf.", blk, expected_level);
		if (d->tier_dir_gen == 0 || (is_root ? d->tier_dir_gen != max_gen : d->tier_dir_gen > max_gen) ||
			SiftPageGetOpaque(copy)->gen != d->tier_dir_gen)
			SIFT_CORRUPT(rel, "Block %u: the tier directory leaf generation is invalid.", blk);
		why = sift_tier_page_check(copy, d->tier_dir_gen);
		if (why != NULL)
			SIFT_CORRUPT(rel, "Block %u: %s.", blk, why);
		if (d->next_blk != InvalidBlockNumber)
			SIFT_CORRUPT(rel, "Block %u: tier directory leaf has unexpected next block %u.", blk, d->next_blk);
		if (parent != NULL &&
			(d->nentries != parent->nrefs || d->refs[0].part_gen != parent->min_gen ||
			 d->refs[d->nentries - 1].part_gen != parent->max_gen))
			SIFT_CORRUPT(rel, "Block %u: tier directory leaf does not match parent key bounds.", blk);
	}
	else if (magic == SIFT_TIERDIR_INT_MAGIC)
	{
		const SiftTierDirIntPageData *in = TINT(copy);
		uint32		sum = 0;

		if (SiftPageGetUsed(copy) < offsetof(SiftTierDirIntPageData, keys) ||
			in->level == 0 || in->level > SIFT_TIERDIR_TREE_HEIGHT ||
			(expected_level >= 0 && expected_level != (int) in->level))
			SIFT_CORRUPT(rel, "Block %u: tier directory interior level %u is invalid.", blk, in->level);
		if (in->tier_dir_gen == 0 || (is_root ? in->tier_dir_gen != max_gen : in->tier_dir_gen > max_gen) ||
			SiftPageGetOpaque(copy)->gen != in->tier_dir_gen)
			SIFT_CORRUPT(rel, "Block %u: tier directory interior generation is invalid.", blk);
		if (in->nentries == 0 || in->nentries > SIFT_TIERDIR_INT_CAP ||
			SiftPageGetUsed(copy) != offsetof(SiftTierDirIntPageData, keys) + in->nentries * sizeof(SiftTierDirKey))
			SIFT_CORRUPT(rel, "Block %u: tier directory interior holds %u keys.", blk, in->nentries);
		for (uint16 i = 0; i < in->nentries; i++)
		{
			if (in->keys[i].nrefs == 0 || in->keys[i].min_gen > in->keys[i].max_gen ||
				(i > 0 && in->keys[i - 1].max_gen >= in->keys[i].min_gen))
				SIFT_CORRUPT(rel, "Block %u: tier directory interior keys are out of order.", blk);
			sum += in->keys[i].nrefs;
		}
		if (sum != in->nrefs)
			SIFT_CORRUPT(rel, "Block %u: tier directory interior counts %u refs, children sum to %u.", blk, in->nrefs, sum);
		if (parent != NULL &&
			(in->nrefs != parent->nrefs || in->keys[0].min_gen != parent->min_gen ||
			 in->keys[in->nentries - 1].max_gen != parent->max_gen))
			SIFT_CORRUPT(rel, "Block %u: tier directory interior does not match parent key bounds.", blk);
	}
	else
		SIFT_CORRUPT(rel, "Block %u: unknown tier directory page magic 0x%08x.", blk, magic);
	if (pages != NULL)
		(*pages)++;
	return copy;
}

static void
walk_tier_tree(Relation rel, BlockNumber blk, int expected_level, uint64 max_gen,
			   bool is_root, const SiftTierDirKey *parent,
			   SiftTierPartRef *out, uint32 limit, int *n, BlkVec *blocks, int *pages)
{
	Page		p = read_tier_page(rel, blk, expected_level, max_gen, is_root, parent, pages);

	if (blocks != NULL)
		sift_mf_blk_add(blocks, blk);
	if (*(const uint32 *) SiftPageGetData(p) == SIFT_TIERDIR_MAGIC)
	{
		const SiftTierDirPageData *d = TDIR(p);

		if ((uint32) *n + d->nentries > limit)
			SIFT_CORRUPT(rel, "Block %u: the tier directory holds more refs (the metapage counts %u refs in all).", blk, limit);
		if (out != NULL)
			memcpy(out + *n, d->refs, d->nentries * sizeof(SiftTierPartRef));
		*n += d->nentries;
	}
	else
	{
		const SiftTierDirIntPageData *in = TINT(p);

		for (uint16 i = 0; i < in->nentries; i++)
			walk_tier_tree(rel, in->keys[i].child_blk, (int) in->level - 1, in->tier_dir_gen,
						   false, &in->keys[i], out, limit, n, blocks, pages);
	}
	pfree(p);
}

static SiftTierPartRef *
read_tier_tree(Relation rel, const SiftColMetaPageData *meta, bool want_refs, int *ntier, BlkVec *blocks, int *pages)
{
	SiftTierPartRef *out = NULL;
	int			n = 0;

	*ntier = 0;
	if (meta->tier_dir_blk == InvalidBlockNumber)
	{
		if (meta->ntier_parts != 0)
			SIFT_CORRUPT(rel, "The metapage counts %u parts in object storage and names no tier directory.", meta->ntier_parts);
		return NULL;
	}
	if (meta->ntier_parts == 0 || meta->ntier_parts > SIFT_TIER_MAX_REFS)
		SIFT_CORRUPT(rel, "The metapage counts %u parts in object storage.", meta->ntier_parts);
	if (want_refs)
		/* check-memory: allow one huge array of tier refs bounded by SIFT_TIER_MAX_REFS */
		out = palloc_extended((Size) meta->ntier_parts * sizeof(SiftTierPartRef), MCXT_ALLOC_HUGE);
	walk_tier_tree(rel, meta->tier_dir_blk, -1, meta->tier_dir_gen, true, NULL,
				   out, meta->ntier_parts, &n, blocks, pages);
	if (n != (int) meta->ntier_parts)
		SIFT_CORRUPT(rel, "The tier directory holds %d refs, the metapage says %u.", n, meta->ntier_parts);
	if (out != NULL && sift_tier_refs_check(out, n) != NULL)
		SIFT_CORRUPT(rel, "The tier directory is damaged: %s.", sift_tier_refs_check(out, n));
	*ntier = n;
	return out;
}

SiftTierPartRef *
sift_manifest_read_tier(Relation rel, const SiftColMetaPageData *meta, int *ntier)
{
	return read_tier_tree(rel, meta, true, ntier, NULL, NULL);
}

BlockNumber *
sift_manifest_tier_blocks(Relation rel, const SiftColMetaPageData *meta, int *nblocks)
{
	BlkVec		blocks = {0};
	int			ntier;

	(void) read_tier_tree(rel, meta, false, &ntier, &blocks, NULL);
	*nblocks = blocks.n;
	return blocks.v;
}

/* Child index holding gen: largest i with keys[i].min_gen <= gen (0 when gen < keys[0].min_gen). */
static int
int_route(const SiftTierDirKey *keys, int n, uint64 gen)
{
	int			lo = 0,
				hi = n;

	while (hi - lo > 1)
	{
		int			mid = lo + (hi - lo) / 2;

		if (keys[mid].min_gen <= gen)
			lo = mid;
		else
			hi = mid;
	}
	return lo;
}

/* O(log N) point lookup of part_gen in the CoW tier tree. */
static bool
tier_tree_find(Relation rel, const SiftColMetaPageData *meta, uint64 part_gen, SiftTierPartRef *found, int *pages)
{
	BlockNumber blk = meta->tier_dir_blk;
	uint64		max_gen = meta->tier_dir_gen;
	int			expected_level = -1;
	bool		is_root = true;
	SiftTierDirKey parent;
	bool		has_parent = false;

	if (blk == InvalidBlockNumber)
		return false;
	for (;;)
	{
		Page		p = read_tier_page(rel, blk, expected_level, max_gen, is_root, has_parent ? &parent : NULL, pages);

		if (*(const uint32 *) SiftPageGetData(p) == SIFT_TIERDIR_MAGIC)
		{
			const SiftTierDirPageData *d = TDIR(p);
			const SiftTierPartRef *r = sift_tier_refs_find(d->refs, d->nentries, part_gen);

			if (r != NULL && found != NULL)
				*found = *r;
			pfree(p);
			return r != NULL;
		}
		else
		{
			const SiftTierDirIntPageData *in = TINT(p);
			int			idx = int_route(in->keys, in->nentries, part_gen);

			if (part_gen < in->keys[idx].min_gen || part_gen > in->keys[idx].max_gen)
			{
				pfree(p);
				return false;
			}
			parent = in->keys[idx];
			has_parent = true;
			blk = parent.child_blk;
			expected_level = (int) in->level - 1;
			max_gen = in->tier_dir_gen;
			is_root = false;
			pfree(p);
		}
	}
}

bool
sift_manifest_find_tier(Relation rel, const SiftColMetaPageData *meta, uint64 part_gen, SiftTierPartRef *out, int *pages_read)
{
	if (pages_read != NULL)
		*pages_read = 0;
	if (meta->tier_dir_blk == InvalidBlockNumber)
	{
		if (meta->ntier_parts != 0)
			SIFT_CORRUPT(rel, "The metapage counts %u parts in object storage and names no tier directory.", meta->ntier_parts);
		return false;
	}
	if (meta->ntier_parts == 0 || meta->ntier_parts > SIFT_TIER_MAX_REFS)
		SIFT_CORRUPT(rel, "The metapage counts %u parts in object storage.", meta->ntier_parts);
	return tier_tree_find(rel, meta, part_gen, out, pages_read);
}

int
sift_manifest_find_tier_batch(Relation rel, const SiftColMetaPageData *meta, const uint64 *part_gens, int n,
							  SiftTierPartRef *out, bool *found, int *pages_read)
{
	int			nfound = 0;

	if (pages_read != NULL)
		*pages_read = 0;
	if (n <= 0)
		return 0;
	if (meta->tier_dir_blk == InvalidBlockNumber)
	{
		if (meta->ntier_parts != 0)
			SIFT_CORRUPT(rel, "The metapage counts %u parts in object storage and names no tier directory.", meta->ntier_parts);
		for (int i = 0; i < n; i++)
			found[i] = false;
		return 0;
	}
	if (meta->ntier_parts == 0 || meta->ntier_parts > SIFT_TIER_MAX_REFS)
		SIFT_CORRUPT(rel, "The metapage counts %u parts in object storage.", meta->ntier_parts);
	for (int i = 0; i < n; i++)
	{
		found[i] = tier_tree_find(rel, meta, part_gens[i], &out[i], pages_read);
		if (found[i])
			nfound++;
	}
	return nfound;
}

typedef struct TierFill
{
	uint64		gen;
	uint64		version;
	uint16		level;			/* 0: leaves of refs, else interior pages of keys */
	const void *items;
	int			n;
	int			per;
} TierFill;

static void
tier_fill(char *img, int p, const BlockNumber *blks, int n, void *arg)
{
	const TierFill *f = arg;
	int			from = p * f->per,
				cnt = Min(f->per, f->n - from);

	if (f->level == 0)
		sift_tier_page_fill(img, f->gen, f->version, InvalidBlockNumber, (const SiftTierPartRef *) f->items + from, cnt);
	else
		sift_tier_int_page_fill(img, f->gen, f->version, f->level, (const SiftTierDirKey *) f->items + from, cnt);
}

/* The n items cut into pages of at most cap, each on a block taken before any page is locked; the blocks, in order (*np of them) */
static BlockNumber *
write_tier_pages(TierEditCtx *ctx, uint16 level, const void *items, int n, int cap, int *np)
{
	int			npages = (n + cap - 1) / cap;
	TierFill	f = {edit_gen(ctx), ctx->version, level, items, n, (n + npages - 1) / npages};
	BlockNumber *blks = palloc((Size) npages * sizeof(BlockNumber));

	for (int i = 0; i < npages; i++)
		blks[i] = sift_mf_new_page_blk(ctx->rel, ctx->created);
	sift_f2_pages_write(ctx->rel, blks, npages, tier_fill, &f);
	*np = npages;
	return blks;
}

static int
write_leaf_pages(TierEditCtx *ctx, const SiftTierPartRef *refs, int n, SiftTierDirKey **out_keys)
{
	int			nl;
	BlockNumber *blks = write_tier_pages(ctx, 0, refs, n, (int) SIFT_TIERDIR_CAP, &nl);
	int			per = (n + nl - 1) / nl;
	/* check-memory: allow leaf keys for split/bulk write, bounded by SIFT_TIER_MAX_REFS / 84 */
	SiftTierDirKey *keys = palloc((Size) nl * sizeof(SiftTierDirKey));

	for (int i = 0; i < nl; i++)
	{
		int			from = i * per;
		int			cnt = Min(per, n - from);

		keys[i] = (SiftTierDirKey) {
			.min_gen = refs[from].part_gen,
			.max_gen = refs[from + cnt - 1].part_gen,
			.child_blk = blks[i],
			.nrefs = (uint32) cnt
		};
	}
	pfree(blks);
	*out_keys = keys;
	return nl;
}

static int
write_int_pages(TierEditCtx *ctx, uint16 level, const SiftTierDirKey *children, int n, SiftTierDirKey **out_keys)
{
	int			np;
	BlockNumber *blks = write_tier_pages(ctx, level, children, n, (int) SIFT_TIERDIR_INT_CAP, &np);
	int			per = (n + np - 1) / np;
	/* check-memory: allow interior keys for one tree level, bounded by SIFT_TIER_MAX_REFS / 84 / 337 */
	SiftTierDirKey *keys = palloc((Size) np * sizeof(SiftTierDirKey));

	for (int i = 0; i < np; i++)
	{
		int			from = i * per;
		int			cnt = Min(per, n - from);
		uint32		sum = 0;

		for (int j = 0; j < cnt; j++)
			sum += children[from + j].nrefs;
		keys[i] = (SiftTierDirKey) {
			.min_gen = children[from].min_gen,
			.max_gen = children[from + cnt - 1].max_gen,
			.child_blk = blks[i],
			.nrefs = sum
		};
	}
	pfree(blks);
	*out_keys = keys;
	return np;
}

/* Merge sorted ops[0..nops) into a leaf's refs[0..n); sets *changed if any ref differs. */
static int
merge_leaf_ops(const SiftTierPartRef *refs, int n, const TierOp *ops, int nops,
			   SiftTierPartRef *dst, bool *changed)
{
	int			ci = 0,
				oi = 0,
				out = 0;

	while (ci < n || oi < nops)
	{
		if (oi == nops || (ci < n && refs[ci].part_gen < ops[oi].part_gen))
			dst[out++] = refs[ci++];
		else if (ci < n && refs[ci].part_gen == ops[oi].part_gen)
		{
			if (!ops[oi].is_drop)
				dst[out++] = ops[oi].ref;
			ci++;
			oi++;
		}
		else
		{
			Assert(!ops[oi].is_drop);
			dst[out++] = ops[oi++].ref;
		}
	}
	*changed = (out != n) || (n > 0 && memcmp(refs, dst, (Size) n * sizeof(SiftTierPartRef)) != 0);
	return out;
}

typedef struct KeyVec
{
	SiftTierDirKey *v;
	int			n;
	int			cap;
} KeyVec;

static void
keyvec_push(KeyVec *kv, const SiftTierDirKey *k, int cnt)
{
	if (cnt == 0)
		return;
	Assert(kv->n + cnt <= kv->cap);
	memcpy(kv->v + kv->n, k, (Size) cnt * sizeof(SiftTierDirKey));
	kv->n += cnt;
}

/*
 * Recursive CoW path edit: only visits subtrees containing at least one op.
 * Returns out_keys[0..*n_out-1] at level *out_level (may shrink at root if single child).
 */
static void
edit_node(TierEditCtx *ctx, BlockNumber blk, int expected_level, uint64 max_gen,
		  bool is_root, const SiftTierDirKey *parent, const TierOp *ops, int nops,
		  SiftTierDirKey **out_keys, int *n_out, int *out_level, bool *changed)
{
	Page		p = read_tier_page(ctx->rel, blk, expected_level, max_gen, is_root, parent, &ctx->t->pages);

	if (*(const uint32 *) SiftPageGetData(p) == SIFT_TIERDIR_MAGIC)
	{
		const SiftTierDirPageData *d = TDIR(p);
		/* check-memory: allow one leaf (84 refs) plus ops routed to this leaf */
		SiftTierPartRef *merged = palloc(((Size) d->nentries + (Size) nops + 1) * sizeof(SiftTierPartRef));
		int			nm = merge_leaf_ops(d->refs, d->nentries, ops, nops, merged, changed);

		*out_level = 0;
		if (!*changed)
		{
			*out_keys = palloc(sizeof(SiftTierDirKey));
			(*out_keys)[0] = (SiftTierDirKey) {
				.min_gen = d->refs[0].part_gen,
				.max_gen = d->refs[d->nentries - 1].part_gen,
				.child_blk = blk,
				.nrefs = d->nentries
			};
			*n_out = 1;
		}
		else
		{
			sift_mf_blk_add(&ctx->ch->old, blk);
			if (nm == 0)
			{
				*out_keys = NULL;
				*n_out = 0;
			}
			else
				*n_out = write_leaf_pages(ctx, merged, nm, out_keys);
		}
		pfree(merged);
		pfree(p);
		return;
	}
	else
	{
		const SiftTierDirIntPageData *in = TINT(p);
		int			level = (int) in->level;
		int			nc = (int) in->nentries;
		int			nk_cap = nc + nops + 1;
		/* check-memory: allow child keys of one interior node plus split outputs */
		KeyVec		nk = {.v = palloc_extended((Size) nk_cap * sizeof(SiftTierDirKey), MCXT_ALLOC_HUGE), .cap = nk_cap};
		bool		any_changed = false;
		int			oi = 0;

		for (int i = 0; i < nc; i++)
		{
			int			lo = oi;

			while (oi < nops && int_route(in->keys, nc, ops[oi].part_gen) == i)
				oi++;
			if (lo == oi)
				keyvec_push(&nk, &in->keys[i], 1);
			else
			{
				/* At level 1, coalesce an underfull leaf with an untouched right sibling before writing */
				if (level == 1 && i + 1 < nc &&
					(oi == nops || int_route(in->keys, nc, ops[oi].part_gen) > i + 1))
				{
					Page		lp = read_tier_page(ctx->rel, in->keys[i].child_blk, 0, in->tier_dir_gen,
													false, &in->keys[i], &ctx->t->pages);
					const SiftTierDirPageData *ld = TDIR(lp);
					/* check-memory: allow one leaf + right sibling (<= 2*84) + ops for this leaf */
					SiftTierPartRef *merged = palloc(((Size) ld->nentries + (Size) (oi - lo) + SIFT_TIERDIR_CAP + 1) * sizeof(SiftTierPartRef));
					bool		lchg = false;
					int			nm = merge_leaf_ops(ld->refs, ld->nentries, ops + lo, oi - lo, merged, &lchg);

					if (!lchg)
						keyvec_push(&nk, &in->keys[i], 1);
					else
					{
						any_changed = true;
						sift_mf_blk_add(&ctx->ch->old, in->keys[i].child_blk);
						if (nm > 0 && nm <= (int) SIFT_TIERDIR_CAP / 4 &&
							nm + (int) in->keys[i + 1].nrefs <= (int) SIFT_TIERDIR_CAP)
						{
							Page		rp = read_tier_page(ctx->rel, in->keys[i + 1].child_blk, 0, in->tier_dir_gen,
															false, &in->keys[i + 1], &ctx->t->pages);
							const SiftTierDirPageData *rd = TDIR(rp);

							memcpy(merged + nm, rd->refs, (Size) rd->nentries * sizeof(SiftTierPartRef));
							nm += rd->nentries;
							sift_mf_blk_add(&ctx->ch->old, in->keys[i + 1].child_blk);
							pfree(rp);
							i++;
						}
						if (nm > 0)
						{
							SiftTierDirKey *ck = NULL;
							int			nck = write_leaf_pages(ctx, merged, nm, &ck);

							keyvec_push(&nk, ck, nck);
							pfree(ck);
						}
					}
					pfree(merged);
					pfree(lp);
				}
				else
				{
					SiftTierDirKey *ck = NULL;
					int			nck = 0,
								clvl = 0;
					bool		cchg = false;

					edit_node(ctx, in->keys[i].child_blk, level - 1, in->tier_dir_gen,
							  false, &in->keys[i], ops + lo, oi - lo, &ck, &nck, &clvl, &cchg);
					any_changed |= cchg;
					if (nck > 0)
						keyvec_push(&nk, ck, nck);
					if (ck != NULL)
						pfree(ck);
				}
			}
		}
		Assert(oi == nops);
		*changed = any_changed;
		if (!any_changed)
		{
			*out_keys = palloc(sizeof(SiftTierDirKey));
			(*out_keys)[0] = (SiftTierDirKey) {
				.min_gen = in->keys[0].min_gen,
				.max_gen = in->keys[nc - 1].max_gen,
				.child_blk = blk,
				.nrefs = in->nrefs
			};
			*n_out = 1;
			*out_level = level;
		}
		else
		{
			sift_mf_blk_add(&ctx->ch->old, blk);
			if (nk.n == 0)
			{
				*out_keys = NULL;
				*n_out = 0;
				*out_level = level;
			}
			else if (is_root && nk.n == 1)
			{
				ctx->root_shrank = true;
				*out_keys = palloc(sizeof(SiftTierDirKey));
				(*out_keys)[0] = nk.v[0];
				*n_out = 1;
				*out_level = level - 1;
			}
			else
			{
				*n_out = write_int_pages(ctx, (uint16) level, nk.v, nk.n, out_keys);
				*out_level = level;
			}
		}
		if (nk.v != NULL)
			pfree(nk.v);
		pfree(p);
	}
}

/* Re-stamp an untouched child promoted to root so root.tier_dir_gen == ch->tier_dir_gen. */
static BlockNumber
restamp_promoted_root(TierEditCtx *ctx, BlockNumber old_blk, int expected_level, uint64 max_gen, const SiftTierDirKey *key)
{
	Page		p = read_tier_page(ctx->rel, old_blk, expected_level, max_gen, false, key, &ctx->t->pages);
	PGAlignedBlock img;
	BlockNumber new_blk = sift_mf_new_page_blk(ctx->rel, ctx->created);
	uint64		gen = edit_gen(ctx);

	if (*(const uint32 *) SiftPageGetData(p) == SIFT_TIERDIR_MAGIC)
	{
		const SiftTierDirPageData *d = TDIR(p);

		sift_tier_page_fill(img.data, gen, ctx->version, InvalidBlockNumber, d->refs, d->nentries);
	}
	else
	{
		const SiftTierDirIntPageData *in = TINT(p);

		sift_tier_int_page_fill(img.data, gen, ctx->version, in->level, in->keys, in->nentries);
	}
	sift_mf_write_image(ctx->rel, new_blk, img.data);
	sift_mf_blk_add(&ctx->ch->old, old_blk);
	pfree(p);
	return new_blk;
}

static bool
blk_created_in_edit(const TierEditCtx *ctx, BlockNumber blk)
{
	for (int i = ctx->created_start; i < ctx->created->n; i++)
		if (ctx->created->v[i] == blk)
			return true;
	return false;
}

/* Build sorted, validated TierOp array; returns count or raises ERROR/SIFT_CORRUPT before writing any page. */
static int
prepare_tier_ops(Relation rel, Tree *t, const SiftManifestEdit *e,
				 const uint64 *expire_gens, int nexpire, TierOp **out_ops)
{
	int			nset = e->nset_tier;
	int			ndrop = e->ndrop_tier;
	/* check-memory: allow one commit edit's set/expire refs */
	SiftTierPartRef *set = palloc_extended(((Size) nset + (Size) nexpire + 1) * sizeof(SiftTierPartRef), MCXT_ALLOC_HUGE);
	/* check-memory: allow one commit edit's drop_tier_gens */
	uint64	   *drops = palloc_extended(((Size) ndrop + 1) * sizeof(uint64), MCXT_ALLOC_HUGE);
	TimestampTz now = GetCurrentTimestamp();
	const char *why = NULL;
	TierOp	   *ops;
	int			nops = 0,
				di = 0,
				si = 0;

	if (t->meta.tier_dir_blk == InvalidBlockNumber && t->meta.ntier_parts != 0)
		SIFT_CORRUPT(rel, "The metapage counts %u parts in object storage and names no tier directory.", t->meta.ntier_parts);
	if (t->meta.tier_dir_blk != InvalidBlockNumber &&
		(t->meta.ntier_parts == 0 || t->meta.ntier_parts > SIFT_TIER_MAX_REFS))
		SIFT_CORRUPT(rel, "The metapage counts %u parts in object storage.", t->meta.ntier_parts);

	if (e->nset_tier > 0)
		memcpy(set, e->set_tier, (Size) e->nset_tier * sizeof(SiftTierPartRef));
	for (int i = 0; i < nexpire; i++)
	{
		SiftTierPartRef live;

		if (!tier_tree_find(rel, &t->meta, expire_gens[i], &live, &t->pages) ||
			(live.flags & SIFT_TIER_DELETE_PENDING))
			SIFT_CORRUPT(rel, "Part %llu is in object storage and the tier directory has no live ref for it.",
						 (unsigned long long) expire_gens[i]);
		set[nset++] = sift_tier_ref_expire(&live, now, sift_tier_grace_us());
	}
	if (ndrop > 0)
	{
		memcpy(drops, e->drop_tier_gens, (Size) ndrop * sizeof(uint64));
		qsort(drops, (Size) ndrop, sizeof(uint64), sift_cmp_u64);
		for (int i = 1; i < ndrop && why == NULL; i++)
			if (drops[i - 1] == drops[i])
				why = "a ref is added twice or a ref that is dropped is not there";
	}
	if (why == NULL && nset > 0)
	{
		qsort(set, (Size) nset, sizeof(SiftTierPartRef), tier_ref_cmp);
		for (int i = 1; i < nset && why == NULL; i++)
			if (set[i - 1].part_gen == set[i].part_gen)
				why = "a ref is added twice or a ref that is dropped is not there";
		if (why == NULL)
			why = sift_tier_refs_check(set, nset);
	}
	for (int i = 0; i < ndrop && why == NULL; i++)
		if (!tier_tree_find(rel, &t->meta, drops[i], NULL, &t->pages))
			why = "a ref is added twice or a ref that is dropped is not there";
	if (why == NULL && (uint64) t->meta.ntier_parts + (uint64) nset > SIFT_TIER_MAX_REFS)
	{
		uint64		added = 0;

		for (int i = 0; i < nset; i++)
			if (!tier_tree_find(rel, &t->meta, set[i].part_gen, NULL, &t->pages))
				added++;
		if ((uint64) t->meta.ntier_parts - (uint64) ndrop + added > SIFT_TIER_MAX_REFS)
			why = "the directory would hold too many refs";
	}
	if (why != NULL)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE),
						errmsg("sift index \"%s\": the edit of the tier directory is not valid", RelationGetRelationName(rel)),
						errdetail("%s.", why)));

	/* check-memory: allow merged tierdir ops bounded by nset + ndrop */
	ops = palloc_extended(((Size) nset + (Size) ndrop + 1) * sizeof(TierOp), MCXT_ALLOC_HUGE);
	while (di < ndrop || si < nset)
	{
		if (si == nset || (di < ndrop && drops[di] < set[si].part_gen))
			ops[nops++] = (TierOp) {.part_gen = drops[di++], .is_drop = true};
		else if (di < ndrop && drops[di] == set[si].part_gen)
		{
			di++;
			ops[nops++] = (TierOp) {.part_gen = set[si].part_gen, .is_drop = false, .ref = set[si]};
			si++;
		}
		else
		{
			ops[nops++] = (TierOp) {.part_gen = set[si].part_gen, .is_drop = false, .ref = set[si]};
			si++;
		}
	}
	pfree(set);
	pfree(drops);
	*out_ops = ops;
	return nops;
}

/* The tier fields of the metapage after the commit; the format says it holds parts in object storage while it has refs */
void
sift_mf_apply_tier(SiftColMetaPageData *m, const Change *ch)
{
	m->tier_dir_blk = ch->tier_dir_blk;
	m->ntier_parts = ch->ntier_parts;
	m->tier_dir_gen = ch->tier_dir_gen;
	if (ch->ntier_parts > 0)
	{
		m->common.compat_flags |= SIFT_COMPAT_REMOTE_PARTS;
		if (ch->tier_has_v2)
		{
			m->common.compat_flags |= SIFT_F24_REMOTE_OBJECT_V2;
			if (m->common.format_minor < SIFT_F2_FMT_2_4)
				m->common.format_minor = SIFT_F2_FMT_2_4;
		}
	}
	else
		m->common.compat_flags &= ~(SIFT_COMPAT_REMOTE_PARTS | SIFT_F24_REMOTE_OBJECT_V2);
}

/* How long an object that left the relation stays: a day at least, and as long as a standby may be held back in replaying the change that made it leave */
int64
sift_tier_grace_us(void)
{
	return max_standby_streaming_delay < 0 ? SIFT_TIER_DELETE_GRACE_US * 24 * 7 : Max(SIFT_TIER_DELETE_GRACE_US * 24, (int64) max_standby_streaming_delay * 1000);
}

/* The new pages of the edit up to one root: the leaves (or the edited path) and the interior levels above them */
static void
tier_write_tree(TierEditCtx *ctx)
{
	if (ctx->t->meta.tier_dir_blk == InvalidBlockNumber)
	{
		/* check-memory: allow refs of an initial bulk insert bounded by SIFT_TIER_MAX_REFS */
		SiftTierPartRef *refs = palloc_extended((Size) ctx->nops * sizeof(SiftTierPartRef), MCXT_ALLOC_HUGE);

		for (int i = 0; i < ctx->nops; i++)
			refs[i] = ctx->ops[i].ref;
		ctx->ntop = write_leaf_pages(ctx, refs, ctx->nops, &ctx->top);
		ctx->top_level = 0;
		ctx->changed = true;
		pfree(refs);
	}
	else
		edit_node(ctx, ctx->t->meta.tier_dir_blk, -1, ctx->t->meta.tier_dir_gen, true, NULL,
				  ctx->ops, ctx->nops, &ctx->top, &ctx->ntop, &ctx->top_level, &ctx->changed);
	while (ctx->changed && ctx->ntop > 1)
	{
		SiftTierDirKey *next = NULL;

		if (++ctx->top_level > SIFT_TIERDIR_TREE_HEIGHT)
			SIFT_CORRUPT(ctx->rel, "The tier directory exceeded max depth %d.", SIFT_TIERDIR_TREE_HEIGHT);
		ctx->ntop = write_int_pages(ctx, (uint16) ctx->top_level, ctx->top, ctx->ntop, &next);
		pfree(ctx->top);
		ctx->top = next;
	}
}

/* A root of one key, left by a shrink, gives way to its child */
static void
tier_drop_single_roots(TierEditCtx *ctx)
{
	while (ctx->root_shrank && ctx->top_level > 0)
	{
		Page		p = read_tier_page(ctx->rel, ctx->root_blk, ctx->top_level, edit_gen(ctx), false, &ctx->top[0], &ctx->t->pages);
		const SiftTierDirIntPageData *in = TINT(p);

		if (in->nentries != 1)
		{
			pfree(p);
			break;
		}
		sift_mf_blk_add(&ctx->ch->old, ctx->root_blk);
		ctx->top[0] = in->keys[0];
		ctx->root_blk = ctx->top[0].child_blk;
		ctx->top_level--;
		pfree(p);
	}
}

static void
build_tier_edit(Relation rel, Tree *t, Change *ch, const SiftManifestEdit *e, const uint64 *expire_gens, int nexpire, BlkVec *created)
{
	TierOp	   *ops = NULL;
	int			nops = prepare_tier_ops(rel, t, e, expire_gens, nexpire, &ops);
	TierEditCtx ctx = {
		.rel = rel,
		.t = t,
		.ch = ch,
		.created = created,
		.ops = ops,
		.nops = nops,
		.version = t->meta.manifest_version + 1,
		.created_start = created->n
	};

	if (nops > 0)
		tier_write_tree(&ctx);
	if (ctx.changed)
	{
		ch->set_tier = true;
		for (int i = 0; i < nops; i++)
			if (!ops[i].is_drop && (ops[i].ref.flags & SIFT_TIER_OBJ_V2) != 0)
				ch->tier_has_v2 = true;
		ch->tier_dir_blk = InvalidBlockNumber;
		if (ctx.ntop > 0)
		{
			ctx.root_blk = ctx.top[0].child_blk;
			tier_drop_single_roots(&ctx);
			if (!blk_created_in_edit(&ctx, ctx.root_blk))
				ctx.root_blk = restamp_promoted_root(&ctx, ctx.root_blk, ctx.top_level, t->meta.tier_dir_gen, &ctx.top[0]);
			ch->tier_dir_blk = ctx.root_blk;
		}
		ch->ntier_parts = ctx.ntop > 0 ? ctx.top[0].nrefs : 0;
		ch->tier_dir_gen = edit_gen(&ctx);
	}
	if (ctx.top != NULL)
		pfree(ctx.top);
	pfree(ops);
}

void
sift_mf_build_tier(Relation rel, Tree *t, Change *ch, const SiftManifestEdit *e, const uint64 *expire_gens, int nexpire, BlkVec *created)
{
	if (e->nset_tier > 0 || e->ndrop_tier > 0 || nexpire > 0)
		build_tier_edit(rel, t, ch, e, expire_gens, nexpire, created);
}
