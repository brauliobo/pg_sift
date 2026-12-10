/*
 * core/manifest.c - the two-level copy on write manifest of format major 2 (core/manifest.h).
 *
 * A change is built as pages first: the new list of the partition, the leaf or leaves that hold its entry, and the interior nodes above them whose children moved, all from the
 * metadata slabs and each logged as a full image (P1). Then block 0 is taken exclusively, the version read at the start is compared with the one there, and a single record switches
 * the root, bumps the version and queues the pages and extents the change replaces (P2, P4). A change that lost the race to another partition's commit frees its pages again and
 * is built anew from the new root: nothing it wrote was reachable.
 */
#include "core/host.h"

#include "access/xact.h"
#include "storage/lmgr.h"
#include "storage/proc.h"

#include "core/shm/dsmreg.h"
#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "core/f2/chain_io.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/manifest/int.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/shm/lease.h"
#include "core/sift.h"
#include "core/waits.h"

#define SIFT_MF_RETRY_MAX	10000

void
sift_mf_blk_add(BlkVec *b, BlockNumber blk)
{
	if (b->n == b->max)
	{
		b->max = Max(16, b->max * 2);
		b->v = b->v ? repalloc(b->v, b->max * sizeof(BlockNumber)) : palloc(b->max * sizeof(BlockNumber));
	}
	b->v[b->n++] = blk;
}

static void
dir_init(Page page, uint16 level, uint64 version)
{
	sift_page_init_part(page, SIFT_PT_PARTDIR, version, 0);
	PDIR(page)->magic = SIFT_PARTDIR_MAGIC;
	PDIR(page)->level = level;
	PDIR(page)->manifest_version = version;
}

static void
dir_seal(Page page)
{
	SiftPartDirPageData *h = PDIR(page);

	h->pack_count = sift_mf_dir_pack_count(page) + 1;
	SiftPageSetUsed(page, sizeof(*h) + h->nentries * (h->level == 0 ? sizeof(SiftPartitionEntry) : sizeof(SiftPartDirKey)));
	sift_page_seal(page);
}

void
sift_mf_entry_no_parts_time(SiftPartitionEntry *e)
{
	e->flags = (e->flags & ~SIFT_PARTENTRY_HOT_ACTIVE) | SIFT_PARTENTRY_HAS_TIME0 | SIFT_PARTENTRY_HAS_TIME1;
	e->hot_parts = 0;
	sift_mf_set_pack_count(e, 0);
	for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
	{
		e->time_min[s] = PG_INT64_MAX;
		e->time_max[s] = PG_INT64_MIN;
	}
}

void
sift_partdir_build_root(Page page)
{
	SiftPartitionEntry *e;

	dir_init(page, 0, 1);
	PDIR(page)->nentries = 1;
	e = LEAF(page);
	memset(e, 0, sizeof(*e));
	e->part_id = 1;
	e->manifest_blk = e->l0_slab_blk = e->pend_del_blk = InvalidBlockNumber;
	e->min_xid = e->max_xid = InvalidFullTransactionId;
	sift_mf_entry_no_parts_time(e);
	dir_seal(page);
}

Page
sift_mf_read_page(Relation rel, BlockNumber blk, SiftPageType type, uint32 magic, uint64 gen, uint32 part_id, int *pages)
{
	Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
	Page		copy = palloc(BLCKSZ);

	memcpy(copy, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect(rel, copy, blk, type, gen, part_id);
	if (*(uint32 *) SiftPageGetData(copy) != magic || !sift_page_sum_ok(copy))
		SIFT_CORRUPT(rel, "Block %u: the magic or the checksum of the manifest page is wrong.", blk);
	if (pages != NULL)
		(*pages)++;
	return copy;
}

/*
 * The bounds of slot s over the parts: exact when every part has them (SIFT_PART_FLAG_HAS_TIMEs), else the slot is unknown (its flag cleared, the range is all of int64) and no query prunes by it.
 * The flag of a partition that has a slab or a hot part is set separately: the slab's rows are in no part.
 */
static void
fold_time(SiftPartitionEntry *e, const SiftPartDesc *parts, int n)
{
	sift_mf_entry_no_parts_time(e);
	for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
	{
		uint32		has = s == 0 ? SIFT_PART_FLAG_HAS_TIME0 : SIFT_PART_FLAG_HAS_TIME1;
		bool		known = true;

		for (int i = 0; i < n && known; i++)
		{
			known = (parts[i].flags & has) != 0;
			if (known)
			{
				e->time_min[s] = Min(e->time_min[s], parts[i].time_min[s]);
				e->time_max[s] = Max(e->time_max[s], parts[i].time_max[s]);
			}
		}
		if (!known)
		{
			e->flags &= ~(s == 0 ? SIFT_PARTENTRY_HAS_TIME0 : SIFT_PARTENTRY_HAS_TIME1);
			e->time_min[s] = PG_INT64_MIN;
			e->time_max[s] = PG_INT64_MAX;
		}
	}
	uint32		hot = 0;

	for (int i = 0; i < n; i++)
		hot += (parts[i].flags & SIFT_PART_FLAG_TIME_HOT) != 0;
	e->hot_parts = (uint16) Min(hot, (uint32) PG_UINT16_MAX);
}

void
sift_mf_refresh_hot_active(SiftPartitionEntry *e)
{
	if (e->hot_parts > 0 || e->l0_slab_blk != InvalidBlockNumber)
		e->flags |= SIFT_PARTENTRY_HOT_ACTIVE;
	else
		e->flags &= ~SIFT_PARTENTRY_HOT_ACTIVE;
}

void
sift_mf_fold_entry(SiftPartitionEntry *e, const SiftPartDesc *parts, int n)
{
	uint32		l0 = 0, pack = 0;

	e->nparts = n;
	e->total_rows = e->total_dead = e->total_bytes = 0;
	e->l0_count = 0;
	e->min_xid = e->max_xid = InvalidFullTransactionId;
	fold_time(e, parts, n);
	sift_mf_refresh_hot_active(e);
	for (int i = 0; i < n; i++)
	{
		FullTransactionId hi = FullTransactionIdFollows(parts[i].dv_max_xid, parts[i].max_xid) && FullTransactionIdIsValid(parts[i].dv_max_xid) ?
			parts[i].dv_max_xid : parts[i].max_xid;

		e->total_rows += parts[i].nrows;
		e->total_dead += parts[i].ndead;
		e->total_bytes += parts[i].nbytes;
		l0 += parts[i].level == 0;
		pack += sift_part_packable(&parts[i]);
		if (FullTransactionIdIsValid(parts[i].min_xid) && (!FullTransactionIdIsValid(e->min_xid) || FullTransactionIdPrecedes(parts[i].min_xid, e->min_xid)))
			e->min_xid = parts[i].min_xid;
		if (FullTransactionIdIsValid(hi) && (!FullTransactionIdIsValid(e->max_xid) || FullTransactionIdFollows(hi, e->max_xid)))
			e->max_xid = hi;
	}
	e->l0_count = (uint16) Min(l0, (uint32) PG_UINT16_MAX);
	sift_mf_set_pack_count(e, pack);
}

bool
sift_manifest_overlaps(const uint8 *lo, const uint8 *hi, const uint8 *qlo, const uint8 *qhi)
{
	return (qhi == NULL || bound_inf(qhi) || bound_cmp(lo, qhi) < 0) && (qlo == NULL || bound_inf(hi) || bound_cmp(hi, qlo) > 0);
}

/* The entries of the inline summary of block 0 that overlap [lo, hi) */
static void
collect_inline(const SiftPartitionEntry *ents, int n, const uint8 *lo, const uint8 *hi, SiftManifestRead *out, bool pack)
{
	for (int i = 0; i < n; i++)
		if ((!pack || sift_mf_entry_pack_count(&ents[i]) > 0) && sift_manifest_overlaps(ents[i].key_lo, ents[i].key_hi, lo, hi))
			out->entries[out->n++] = ents[i];
}

static SiftManifestRead
read_range(Relation rel, const uint8 *lo, const uint8 *hi, bool pack)
{
	SiftPartitionEntry *inl;
	int			ninl;
	SiftColMetaPageData meta = sift_col_meta_read_inline(rel, &inl, &ninl);
	/* MEM[MEM-CORE-13]: caller-scoped SiftManifestRead partition array (n * 192 B) */
	SiftManifestRead out = {.entries = palloc_extended((Size) Max(ninl, 16) * sizeof(SiftPartitionEntry), MCXT_ALLOC_HUGE),.version = meta.manifest_version};
	int			cap = Max(ninl, 16);

	if (inl != NULL)
	{
		collect_inline(inl, ninl, lo, hi, &out, pack);
		pfree(inl);
	}
	else
		sift_mf_collect_range(rel, meta.partdir_root_blk, meta.partdir_level, lo, hi, &out, cap, pack);
	return out;
}

SiftManifestRead
sift_manifest_read_range(Relation rel, const uint8 *lo, const uint8 *hi)
{
	return read_range(rel, lo, hi, false);
}

SiftManifestRead
sift_manifest_read_packable(Relation rel)
{
	return read_range(rel, NULL, NULL, true);
}

bool
sift_manifest_same_topology(const SiftManifestRead *a, const SiftManifestRead *b)
{
	if (a->n != b->n)
		return false;
	for (int i = 0; i < a->n; i++)
		if (a->entries[i].part_id != b->entries[i].part_id || memcmp(a->entries[i].key_lo, b->entries[i].key_lo, SIFT_BOUND_BYTES) != 0)
			return false;
	return true;
}

static void
key_widen(SiftPartDirKey *k, int64 tmin, int64 tmax)
{
	k->time0_min = Min(k->time0_min, tmin);
	k->time0_max = Max(k->time0_max, tmax);
}

/* A partition's contribution to the bounds above it: those of its parts, all of time when it has a slab (its rows are in no part) or does not know them */
static void
key_take_entry(SiftPartDirKey *k, const SiftPartitionEntry *e)
{
	if (!sift_partentry_bounds_time0(e))
		key_widen(k, PG_INT64_MIN, PG_INT64_MAX);
	else
		key_widen(k, e->time_min[0], e->time_max[0]);
}

/* The leaves that n entries take */
static int
leaves_for(int n)
{
	return (n + SIFT_PARTDIR_LEAF_CAP - 1) / SIFT_PARTDIR_LEAF_CAP;
}

typedef struct LeavesArg
{
	const SiftPartitionEntry *ents;
	int			n;
	int			per;
	uint64		version;
} LeavesArg;

static void
leaf_fill(char *img, int p, const BlockNumber *blks, int n, void *arg)
{
	const LeavesArg *a = arg;
	int			from = p * a->per;

	dir_init(img, 0, a->version);
	PDIR(img)->nentries = Min(a->per, a->n - from);
	memcpy(LEAF(img), a->ents + from, PDIR(img)->nentries * sizeof(SiftPartitionEntry));
	dir_seal(img);
}

/* The entries cut into leaves_for(n) leaves of about the same size, written; the references to them (out holds leaves_for(n)) */
static int
write_leaves(Relation rel, const SiftPartitionEntry *ents, int n, uint64 version, BlkVec *created, SiftPartDirKey *out)
{
	int			nl = leaves_for(n);
	LeavesArg	a = {ents, n, nl > 0 ? (n + nl - 1) / nl : 0, version};
	BlockNumber *blks = palloc(Max(nl, 1) * sizeof(BlockNumber));

	for (int i = 0; i < nl; i++)
		blks[i] = sift_mf_new_page_blk(rel, created);
	sift_f2_pages_write(rel, blks, nl, leaf_fill, &a);
	for (int i = 0; i < nl; i++)
	{
		int			from = i * a.per,
					cnt = Min(a.per, n - from);

		out[i] = (SiftPartDirKey) {.child_blk = blks[i],.pack_count = SIFT_PACK_COUNT_BASE,.time0_min = PG_INT64_MAX,.time0_max = PG_INT64_MIN};
		memcpy(out[i].key_lo, ents[from].key_lo, SIFT_BOUND_BYTES);
		for (int j = from; j < from + cnt; j++)
		{
			key_take_entry(&out[i], &ents[j]);
			out[i].pack_count += Min(sift_mf_entry_pack_count(&ents[j]), PG_UINT32_MAX - out[i].pack_count);
		}
	}
	pfree(blks);
	return nl;
}

static BlockNumber
write_node(Relation rel, const SiftPartDirKey *keys, int n, uint16 level, uint64 version, BlkVec *created)
{
	PGAlignedBlock img;
	BlockNumber blk = sift_mf_new_page_blk(rel, created);

	dir_init(img.data, level, version);
	PDIR(img.data)->nentries = n;
	memcpy(INTK(img.data), keys, n * sizeof(SiftPartDirKey));
	dir_seal(img.data);
	sift_mf_write_image(rel, blk, img.data);
	return blk;
}

static SiftPartDirKey
node_ref(BlockNumber blk, const SiftPartDirKey *keys, int n)
{
	SiftPartDirKey ref = {.child_blk = blk,.pack_count = SIFT_PACK_COUNT_BASE,.time0_min = PG_INT64_MAX,.time0_max = PG_INT64_MIN};

	for (int i = 0; i < n; i++)
	{
		ref.pack_count += Min(sift_mf_child_pack_count(&keys[i]), PG_UINT32_MAX - ref.pack_count);
		key_widen(&ref, keys[i].time0_min, keys[i].time0_max);
	}
	memcpy(ref.key_lo, keys[0].key_lo, SIFT_BOUND_BYTES);
	return ref;
}

static bool
same_node(const OldNode *old, const SiftPartDirKey *keys, int n)
{
	return old->n == n && memcmp(old->keys, keys, n * sizeof(SiftPartDirKey)) == 0;
}

/* The interior pages over the leaf references r[0..n): a node of an earlier version whose children did not change is kept; what is not kept is dead */
static void
write_interior(Relation rel, Tree *t, const SiftPartDirKey *r, int n, uint64 version, BlkVec *created, BlockNumber *root, int *level, BlkVec *dead)
{
	if (n == 1)
	{
		*root = r[0].child_blk;
		*level = 0;
	}
	else
	{
		const SiftPartDirKey *cur = r;
		int			cn = n;

		for (int l = 1; l <= SIFT_PARTDIR_MAX_LEVEL; l++)
		{
			int			nn = (cn + SIFT_PARTDIR_INT_CAP - 1) / SIFT_PARTDIR_INT_CAP;
			SiftPartDirKey *refs;

			if (l == SIFT_PARTDIR_MAX_LEVEL && nn > 1)
				ereport(ERROR, (errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED), errmsg("sift index \"%s\" has more partitions than four levels of the directory hold", RelationGetRelationName(rel)),
								errhint("Merge empty partitions, or REINDEX the index.")));
			refs = palloc((Size) nn * sizeof(SiftPartDirKey));
			for (int j = 0; j < nn; j++)
			{
				int			from = j * SIFT_PARTDIR_INT_CAP,
							cnt = Min(SIFT_PARTDIR_INT_CAP, cn - from);
				BlockNumber blk;

				if (j < t->nlvl[l] && same_node(&t->lvl[l][j], cur + from, cnt))
				{
					blk = t->lvl[l][j].blk;
					t->lvl[l][j].kept = true;
				}
				else
					blk = write_node(rel, cur + from, cnt, (uint16) l, version, created);
				refs[j] = node_ref(blk, cur + from, cnt);
			}
			if (nn == 1)
			{
				*root = refs[0].child_blk;
				*level = l;
				break;
			}
			cur = refs;
			cn = nn;
		}
	}
	for (int l = 1; l <= SIFT_PARTDIR_MAX_LEVEL; l++)
		for (int i = 0; i < t->nlvl[l]; i++)
			if (!t->lvl[l][i].kept)
				sift_mf_blk_add(dead, t->lvl[l][i].blk);
}

static void
write_sparse(Relation rel, Tree *t, const SiftPartDirKey *leaves, uint64 version, BlkVec *created, BlockNumber *root, int *level, BlkVec *dead)
{
	int			top = (int) t->meta.partdir_level;
	SiftPartDirKey *up[SIFT_PARTDIR_MAX_LEVEL + 1];
	int			first = 0;

	for (int l = 2; l <= top; l++)
	{
		up[l] = palloc((Size) t->nlvl[l] * SIFT_PARTDIR_INT_CAP * sizeof(SiftPartDirKey));
		for (int i = 0; i < t->nlvl[l]; i++)
			memcpy(up[l] + i * SIFT_PARTDIR_INT_CAP, t->lvl[l][i].keys, t->lvl[l][i].n * sizeof(SiftPartDirKey));
	}
	for (int i = 0; i < t->nlvl[1]; i++)
	{
		const OldNode *node = &t->lvl[1][i];
		const SiftPartDirKey *keys = leaves + first;
		BlockNumber blk = write_node(rel, keys, node->n, 1, version, created);

		up[2][node->parent_idx * SIFT_PARTDIR_INT_CAP + node->parent_pos] = node_ref(blk, keys, node->n);
		sift_mf_blk_add(dead, node->blk);
		first += node->n;
	}
	for (int l = 2; l < top; l++)
		for (int i = 0; i < t->nlvl[l]; i++)
		{
			const OldNode *node = &t->lvl[l][i];
			const SiftPartDirKey *keys = up[l] + i * SIFT_PARTDIR_INT_CAP;
			BlockNumber blk = write_node(rel, keys, node->n, (uint16) l, version, created);

			up[l + 1][node->parent_idx * SIFT_PARTDIR_INT_CAP + node->parent_pos] = node_ref(blk, keys, node->n);
			sift_mf_blk_add(dead, node->blk);
		}
	*root = write_node(rel, up[top], t->lvl[top][0].n, (uint16) top, version, created);
	*level = top;
	sift_mf_blk_add(dead, t->lvl[top][0].blk);
}

void
sift_mf_read_leaf(Relation rel, Tree *t, int leaf, Change *ch)
{
	Page		p = sift_mf_read_dir(rel, t->leaves[leaf].child_blk, 0, &t->pages);
	int			n = PDIR(p)->nentries;

	memcpy(ch->ents + ch->nents, LEAF(p), n * sizeof(SiftPartitionEntry));
	ch->nents += n;
	pfree(p);
}

void
sift_mf_read_leaves(Relation rel, Tree *t, int first, int span, Change *ch, int slack)
{
	ch->first = first;
	ch->span = span;
	ch->ents = palloc((span * SIFT_PARTDIR_LEAF_CAP + slack) * sizeof(SiftPartitionEntry));
	for (int i = 0; i < span; i++)
		sift_mf_read_leaf(rel, t, first + i, ch);
}

int
sift_mf_find_entry_idx(const Change *ch, uint64 part_id, const uint8 *key_lo)
{
	int			i = sift_mf_leaf_search(ch->ents, ch->nents, key_lo);

	if (i < ch->nents && ch->ents[i].part_id == part_id && bound_cmp(ch->ents[i].key_lo, key_lo) == 0)
		return i;
	ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("sift: partition %llu with that lower bound is not in the manifest", (unsigned long long) part_id)));
	pg_unreachable();
}

void
sift_mf_account(Change *ch, const SiftPartitionEntry *before, const SiftPartitionEntry *after)
{
	ch->d_rows += (int64) after->total_rows - (int64) before->total_rows;
	ch->d_dead += (int64) after->total_dead - (int64) before->total_dead;
	ch->d_bytes += (int64) after->total_bytes - (int64) before->total_bytes;
}

/*
 * Block 0 locked with room in the queue of released extents for the n the commit releases in its record: what makes the room (a new tail page, a grown slab, an extension of the relation,
 * a reclaim that reads the horizon) is done under no lock of the commit, and done again in the rare case another release took the room before block 0 was taken
 */
static Buffer
lock_with_release_room(Relation rel, int n)
{
	for (int tries = 0;; tries++)
	{
		Buffer		buf0;

		CHECK_FOR_INTERRUPTS();
		sift_fsm_prepare_release(rel, n);
		buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
		if (sift_fsm_release_room(rel, n))
			return buf0;
		UnlockReleaseBuffer(buf0);
		if (tries + 1 >= SIFT_MF_RETRY_MAX)
			ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE),
							errmsg("sift index \"%s\": could not reserve release queue room after %d attempts",
								   RelationGetRelationName(rel), tries + 1),
							errhint("Concurrent manifest commits contended for the release queue; retry the statement.")));
		if (tries >= 8)
			sift_wait(SIFT_WAIT_NAP, Min(tries - 7, 10));
	}
}

bool
sift_mf_publish(Relation rel, Tree *t, Change *ch, BlkVec *created, volatile uint64 *version)
{
	BlkVec		dead = {0};
	BlockNumber root;
	int			level,
				first_batch,
				nrel = 0;
	uint64		new_version = t->meta.manifest_version + 1;
	SiftExtent *rel_ext;
	FullTransactionId safexid;
	uint64 volatile safexid_u64;
	Buffer volatile buf0 = InvalidBuffer;
	SiftXlog   *x = palloc0(sizeof(SiftXlog));
	SiftColMetaPageData committed = {0};
	SiftShmIndexMeta shm_meta;
	bool volatile matched = true,
				held = false;
	uint32		holdoff;

	if (ch->leaves != NULL)
	{
		SiftPartDirKey *refs = palloc(t->nleaves * sizeof(SiftPartDirKey));

		memcpy(refs, t->leaves, t->nleaves * sizeof(SiftPartDirKey));
		for (int i = 0; i < ch->span; i++)
			write_leaves(rel, ch->ents + ch->offsets[i], ch->offsets[i + 1] - ch->offsets[i], new_version, created, &refs[ch->leaves[i]]);
		if (t->sparse)
			write_sparse(rel, t, refs, new_version, created, &root, &level, &dead);
		else
			write_interior(rel, t, refs, t->nleaves, new_version, created, &root, &level, &dead);
	}
	else
	{
		SiftPartDirKey *out = palloc(Max(leaves_for(ch->nents), 1) * sizeof(SiftPartDirKey));
		int			nout = write_leaves(rel, ch->ents, ch->nents, new_version, created, out);

		if (t->sparse)
		{
			SIFT_INVARIANT(nout == ch->span && ch->span == 1, "a change that read one path of the partition directory changed the number of its leaves");
			SiftPartDirKey *refs = palloc(t->nleaves * sizeof(SiftPartDirKey));
			memcpy(refs, t->leaves, t->nleaves * sizeof(SiftPartDirKey));
			refs[ch->first] = out[0];
			write_sparse(rel, t, refs, new_version, created, &root, &level, &dead);
		}
		else
		{
			int			tail = t->nleaves - ch->first - ch->span;
			int			nr = ch->first + nout + tail;
			SiftPartDirKey *refs = palloc(nr * sizeof(SiftPartDirKey));

			memcpy(refs, t->leaves, ch->first * sizeof(SiftPartDirKey));
			memcpy(refs + ch->first, out, nout * sizeof(SiftPartDirKey));
			memcpy(refs + ch->first + nout, t->leaves + ch->first + ch->span, tail * sizeof(SiftPartDirKey));
			write_interior(rel, t, refs, nr, new_version, created, &root, &level, &dead);
		}
	}

	rel_ext = palloc_extended(((Size) ch->old.n + dead.n + ch->span + ch->nrelease) * sizeof(SiftExtent), MCXT_ALLOC_HUGE);
	for (int i = 0; i < ch->old.n; i++)
		rel_ext[nrel++] = (SiftExtent) {ch->old.v[i], 1};
	for (int i = 0; i < dead.n; i++)
		rel_ext[nrel++] = (SiftExtent) {dead.v[i], 1};
	for (int i = 0; i < ch->span; i++)
		rel_ext[nrel++] = (SiftExtent) {t->leaves[ch->leaves != NULL ? ch->leaves[i] : ch->first + i].child_blk, 1};
	for (int i = 0; i < ch->nrelease; i++)
		rel_ext[nrel++] = ch->release[i];

	safexid = sift_manifest_waits_own_xid(rel, nrel) ? GetTopFullTransactionId() : InvalidFullTransactionId;
	safexid_u64 = U64FromFullTransactionId(safexid);
	first_batch = Min(nrel, (int) SIFT_FSM_PAGE_CAP);
	sift_mf_key_cut(rel, &t->meta, ch);
	holdoff = InterruptHoldoffCount;
	PG_TRY();
	{
		SiftColMetaPageData *m;

		/* held before Block 0, whose holder takes no lock of the registry: a commit that finds the version moved lets its own hold go, never the hold of the commit that moved it */
		if (!sift_manifest_unshared(rel))
		{
			sift_shm_manifest_attach();
			held = sift_shm_manifest_hold(&rel->rd_locator, new_version);
		}
		buf0 = lock_with_release_room(rel, first_batch);
		SIFT_NOTE_BLOCK0_X(SIFT_B0_PUBLISH);
		m = SIFT_COL_META(BufferGetPage(buf0));
		if (m->manifest_version != t->meta.manifest_version)
		{
			UnlockReleaseBuffer(buf0);
			buf0 = InvalidBuffer;
			matched = false;
		}
		else
		{
			Page		p0;
			FullTransactionId sx = FullTransactionIdFromU64(safexid_u64);

			if (nrel > 0 && !FullTransactionIdIsValid(sx) && !sift_manifest_unshared(rel))
			{
				sx = ReadNextFullTransactionId();
				safexid_u64 = U64FromFullTransactionId(sx);
			}
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "manifest_reserve") != NULL)
				ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the extents of the commit find no room in the release queue (manifest_reserve)")));	/* check-errors: allow */
#endif
#ifdef SIFT_TESTING
			if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "manifest_held") != NULL)
				ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the commit fails after its hold (manifest_held)")));	/* check-errors: allow */
#endif
			*x = sift_xlog_start(rel);
			p0 = sift_xlog_register(x, buf0, 0);
			buf0 = InvalidBuffer;
			m = SIFT_COL_META(p0);
			m->manifest_version = new_version;
			m->partdir_root_blk = root;
			m->partdir_level = level;
			m->common.ro_compat_flags |= SIFT_ROCOMPAT_PACK_COUNTS;
			sift_col_meta_set_inline(p0, ch->ents, !t->sparse && ch->first == 0 && ch->span == t->nleaves && ch->nents <= SIFT_META_INLINE_MAX_PARTS ? ch->nents : -1);
			sift_mf_stamp_change(m, ch);
			sift_meta_seal(p0, m->common.struct_size);
			committed = *m;
			sift_fsm_release_in(rel, x, rel_ext, first_batch, sx);
			sift_xlog_done(x);
			created->n = 0;
			*version = new_version;
			if (ch->committed != NULL)
				*ch->committed = true;
		}
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, buf0);
		if (held)
			sift_shm_manifest_unhold(&rel->rd_locator, new_version);
		PG_RE_THROW();
	}
	PG_END_TRY();
	pfree(x);
	if (!matched)
	{
		if (held)
			sift_shm_manifest_hold_end(&rel->rd_locator, new_version);
		return false;
	}
	shm_meta = sift_col_meta_shm(rel, &committed);
	PG_TRY();
	{
		(void) sift_shm_manifest_publish(&shm_meta, NULL);
	}
	PG_FINALLY();
	{
		if (held)
			sift_shm_manifest_hold_end(&rel->rd_locator, new_version);
	}
	PG_END_TRY();
	if (nrel > first_batch)
	{
		HOLD_INTERRUPTS();
		sift_fsm_release_quiet(rel, rel_ext + first_batch, nrel - first_batch, FullTransactionIdFromU64(safexid_u64));
		RESUME_INTERRUPTS();
	}
	*version = new_version;
	return true;
}

/* The pages that lock the partitions (one or two), in the order of their blocks and once each: backends that lock two partitions at once (a split, a merge) take them in one order, whatever the ids of the partitions */
static int
part_lock_blocks(const uint64 *lock_ids, int nlocks, BlockNumber *blks)
{
	for (int i = 0; i < nlocks; i++)
		blks[i] = SIFT_PART_LOCK_BLKNO(lock_ids[i]);
	if (nlocks == 2 && blks[0] > blks[1])
	{
		BlockNumber lower = blks[1];

		blks[1] = blks[0];
		blks[0] = lower;
	}
	return nlocks == 2 && blks[0] == blks[1] ? 1 : nlocks;
}

void
sift_manifest_lock_pair(Relation rel, uint64 a, uint64 b, bool acquire)
{
	uint64		ids[2] = {a, b};
	BlockNumber blks[2];
	int			n = part_lock_blocks(ids, 2, blks);

	for (int i = 0; i < n; i++)
		if (acquire)
			LockPage(rel, blks[i], ExclusiveLock);
		else
			UnlockPage(rel, blks[n - 1 - i], ExclusiveLock);
}

uint64
sift_mf_run_change(Relation rel, const uint64 *lock_ids, int nlocks, BuildFn build, void *arg, const uint8 *path_key, bool combine)
{
	BlockNumber blks[2];
	uint64		version = 0;
	int volatile locked = 0;
	volatile bool combined_committed = false;
	MemoryContext old = CurrentMemoryContext;
	MemoryContext scratch = sift_mem_allocset_create(old, "sift manifest change");
	BlkVec	   *created = palloc0(sizeof(BlkVec));

	Assert(nlocks <= lengthof(blks));
	nlocks = part_lock_blocks(lock_ids, nlocks, blks);
	PG_TRY();
	{
		for (int i = 0; i < nlocks; i++)
		{
			LockPage(rel, blks[i], ExclusiveLock);
			locked++;
		}
		MemoryContextSwitchTo(scratch);
		for (int tries = 0;; tries++)
		{
			SiftColMetaPageData meta;
			Tree	   *t;
			Change		ch = {0};

			CHECK_FOR_INTERRUPTS();
			meta = sift_col_meta_read(rel);
			t = path_key != NULL ? sift_mf_read_tree_path(rel, &meta, path_key) : sift_mf_read_tree(rel, &meta);
			*created = (BlkVec) {0};
			build(rel, t, &ch, created, arg);
			if (combine && sift_mf_commit_combined(rel, &ch, created, &combined_committed, lock_ids[0], path_key, &version))
			{
				created->n = 0;
				break;
			}
			if (sift_mf_publish(rel, t, &ch, created, &version))
				break;
			sift_mf_free_created(rel, created);
			*created = (BlkVec) {0};
			MemoryContextReset(scratch);
			if (tries + 1 >= SIFT_MF_RETRY_MAX)
				ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
								errmsg("sift index \"%s\": manifest commit failed after %d concurrent retries",
									   RelationGetRelationName(rel), tries + 1),
								errhint("Retry the statement.")));
			if (tries >= 8)
				sift_wait(SIFT_WAIT_NAP, Min(tries - 7, 10));
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old);
		edata = CopyErrorData();
		FlushErrorState();
		if (!combined_committed)
		{
			HOLD_INTERRUPTS();
			sift_mf_free_created_quiet(rel, created);
			RESUME_INTERRUPTS();
		}
		sift_fsm_note_orphans(&rel->rd_locator);
		MemoryContextDelete(scratch);
		pfree(created);
		for (int i = locked - 1; i >= 0; i--)
			UnlockPage(rel, blks[i], ExclusiveLock);
		ReThrowError(edata);
	}
	PG_END_TRY();
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	pfree(created);
	for (int i = locked - 1; i >= 0; i--)
		UnlockPage(rel, blks[i], ExclusiveLock);
	return version;
}

/* The list of a partition is written for the parts the edit changes; a commit that only moves a buffer of the entry (its slab of rows, its chain of pending deletes) keeps the list, which no commit rewrites in place */
static bool
edits_parts(const SiftManifestEdit *e)
{
	return e->relist || e->ndrop > 0 || e->nadd > 0 || e->nupdate > 0 || e->set_col_delta;
}

typedef struct EditedParts
{
	SiftPartDesc *parts;
	int			n;
	SiftColDeltaAnchor anchor;
	uint64	   *expire;
	int			nexpire;
	BlkVec		old_blks;
	uint16		prev_depth;
	bool		fast_add;
	SiftPartDesc *merged_updates;
} EditedParts;

static void
edit_parts(Relation rel, Tree *t, Change *ch, const SiftPartitionEntry *ent, const SiftManifestEdit *e, EditedParts *ep)
{
	SiftGenMap	map;
	bool		f21 = sift_meta_is_f21(&t->meta.common);
	bool		has_new_anchor = e->set_col_delta ? sift_col_delta_anchor_has_chain(&e->new_col_delta) : (ent->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;

	/* Format 2.1 O(1) ADD-only fast path: peek head page only once the partlist exceeds one page */
	if (f21 && !e->relist && e->ndrop == 0 && e->nupdate == 0 && e->nadd > 0 &&
		ent->manifest_blk != InvalidBlockNumber && ent->nparts > 0 &&
		ent->nparts + (uint32) e->nadd > SIFT_PARTLIST_CAP && t->meta.key_order_change_gen == 0 &&
		sift_mf_delta_fits(0, e->nadd, 0, has_new_anchor))
	{
		uint16		depth = sift_mf_peek_head(rel, ent, &ep->anchor, &t->pages);

		if (depth + 1 < SIFT_PARTLIST_DELTA_MAX_DEPTH)
		{
			sift_mf_note_key(rel, ch, e);
			for (int i = 0; i < e->nadd; i++)
			{
				sift_mf_check_added(rel, ent, &e->add_parts[i]);
				ch->new_min_xid = sift_mf_older_active(ch->new_min_xid, e->add_parts[i].min_xid);
			}
			ep->prev_depth = depth;
			ep->n = (int) ent->nparts + e->nadd;
			ep->fast_add = true;
			return;
		}
	}

	if (f21 && !e->relist && ent->manifest_blk != InvalidBlockNumber)
		ep->prev_depth = sift_mf_peek_head(rel, ent, NULL, NULL);
	ep->parts = sift_mf_read_parts_chain(rel, ent, &ep->n, &ep->old_blks, &t->pages, &ep->anchor);
	ep->parts = repalloc_extended(ep->parts, Max((Size) ep->n + e->nadd, (Size) 1) * sizeof(SiftPartDesc), MCXT_ALLOC_HUGE);
	ep->n = sift_mf_drop_parts(rel, ep->parts, ep->n, e, &ep->expire, &ep->nexpire);
	sift_gen_map_init(&map, ep->parts, ep->n, e->nadd);
	sift_mf_apply_updates(rel, ent, ep->parts, &map, e);
	if (f21 && e->nupdate > 0)
	{
		ep->merged_updates = palloc(e->nupdate * sizeof(SiftPartDesc));
		for (int i = 0; i < e->nupdate; i++)
			ep->merged_updates[i] = ep->parts[sift_gen_map_find(&map, e->update_parts[i].part_gen)];
	}
	sift_mf_note_key(rel, ch, e);
	for (int i = 0; i < e->nadd; i++)
	{
		sift_mf_check_added(rel, ent, &e->add_parts[i]);
		if (sift_gen_map_find(&map, e->add_parts[i].part_gen) >= 0)
			ereport(ERROR, (errcode(ERRCODE_UNIQUE_VIOLATION), errmsg("sift index \"%s\": partition %llu already has a part of generation %llu", RelationGetRelationName(rel),
																	  (unsigned long long) e->part_id, (unsigned long long) e->add_parts[i].part_gen)));
		ep->parts[ep->n] = e->add_parts[i];
		sift_gen_map_add(&map, ep->n++);
		ch->new_min_xid = sift_mf_older_active(ch->new_min_xid, e->add_parts[i].min_xid);
	}
	sift_gen_map_free(&map);
}

static void
write_edited_parts(Relation rel, const Tree *t, Change *ch, BlkVec *created, SiftPartitionEntry *ent, const SiftManifestEdit *e, EditedParts *ep)
{
	bool		has_anchor;
	bool		use_delta;
	BlockNumber prev_blk = ent->manifest_blk;
	uint64		prev_gen = ent->manifest_gen;

	if (e->set_col_delta)
	{
		ep->anchor = e->new_col_delta;
		if (!sift_col_delta_anchor_sane(&ep->anchor))
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift index \"%s\": the column delta anchor of partition %llu is not valid", RelationGetRelationName(rel),
																			(unsigned long long) e->part_id)));
		ch->new_min_xid = sift_mf_older_active(ch->new_min_xid, ep->anchor.min_xid);
		ch->set_cd_dir = (ep->anchor.flags & SIFT_CDLA_INDEXED_DIR) != 0;
	}
	has_anchor = sift_col_delta_anchor_has_chain(&ep->anchor);
	if (has_anchor && ep->n == 0)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift index \"%s\": partition %llu would keep a column delta chain and have no part", RelationGetRelationName(rel),
																				 (unsigned long long) e->part_id),
						errhint("The edit that drops the last part of a partition clears its chain.")));
	if (ep->fast_add)
		sift_mf_fold_add(ent, e->add_parts, e->nadd);
	else
	{
		sift_mf_fold_entry(ent, ep->parts, ep->n);
		sift_mf_note_list(ch, sift_mf_least_gen(ep->parts, ep->n));
	}
	if (has_anchor)
		ent->flags |= SIFT_PARTENTRY_HAS_COL_DELTA;
	else
		ent->flags &= ~SIFT_PARTENTRY_HAS_COL_DELTA;
	ent->manifest_gen = sift_manifest_new_gen(rel, 1);
	use_delta = sift_meta_is_f21(&t->meta.common) && !e->relist && ep->n > (int) SIFT_PARTLIST_CAP &&
		prev_blk != InvalidBlockNumber && ep->prev_depth + 1 < SIFT_PARTLIST_DELTA_MAX_DEPTH &&
		sift_mf_delta_fits(e->ndrop, e->nadd, e->nupdate, has_anchor);
	if (use_delta)
		ent->manifest_blk = sift_mf_write_delta(rel, ent->part_id, ent->manifest_gen, prev_blk, prev_gen, (uint16) (ep->prev_depth + 1),
												e->drop_gens, e->ndrop, e->add_parts, e->nadd,
												ep->merged_updates, e->nupdate, created, &ep->anchor);
	else
	{
		for (int i = 0; i < ep->old_blks.n; i++)
			sift_mf_blk_add(&ch->old, ep->old_blks.v[i]);
		ent->manifest_blk = sift_mf_write_partlist(rel, ent->part_id, ent->manifest_gen, ep->parts, ep->n, created, &ep->anchor);
	}
}

void
sift_mf_apply_edit(Relation rel, Tree *t, Change *ch, BlkVec *created, const SiftManifestEdit *e)
{
	SiftPartitionEntry before, *ent;
	EditedParts ep = {0};
	bool		relist = edits_parts(e);

	ent = &ch->ents[sift_mf_find_entry_idx(ch, e->part_id, e->key_lo)];
	before = *ent;
	if (relist)
		edit_parts(rel, t, ch, ent, e, &ep);
	if (e->nupdate_scopes > 0 || e->relist_scopes)
		sift_mf_build_scopes(rel, t, ch, e, created);
	sift_mf_build_tier(rel, t, ch, e, ep.expire, ep.nexpire, created);
	if (relist)
		write_edited_parts(rel, t, ch, created, ent, e, &ep);
	if (e->set_l0_slab)
		ent->l0_slab_blk = e->new_l0_slab_blk;
	if (e->set_pend_del)
		ent->pend_del_blk = e->new_pend_del_blk;
	sift_mf_refresh_hot_active(ent);
	sift_mf_account(ch, &before, ent);
}

static void
build_commit(Relation rel, Tree *t, Change *ch, BlkVec *created, void *arg)
{
	const SiftManifestEdit *e = arg;

	ch->committed = e->committed;
	sift_mf_read_leaves(rel, t, sift_mf_find_leaf(t, e->key_lo), 1, ch, 2);
	sift_mf_apply_edit(rel, t, ch, created, e);
	if (e->scope_applied == NULL || *e->scope_applied)
	{
		ch->release = e->release;
		ch->nrelease = e->nrelease;
	}
}

uint64
sift_manifest_commit(Relation rel, const SiftManifestEdit *edit)
{
	SIFT_F2_GATE(SIFT_F2_GATE_MANIFEST);
	return sift_mf_run_change(rel, &edit->part_id, 1, build_commit, (void *) edit, edit->key_lo, true);
}

uint64
sift_manifest_commit_directory(Relation rel, SiftManifestEdit *edit)
{
	static const uint8 first_key[SIFT_BOUND_BYTES] = {0};
	SiftPartitionEntry ent;
	uint64		locked;
	uint64 volatile version = 0;

	for (uint32 tries = 0;; tries++)
	{
		uint32		backoff_us;

		sift_manifest_find_key(rel, first_key, &ent);
		locked = ent.part_id;
		sift_manifest_lock_pair(rel, locked, locked, true);
		sift_manifest_find_key(rel, first_key, &ent);
		if (ent.part_id == locked)
			break;
		sift_manifest_lock_pair(rel, locked, locked, false);
		CHECK_FOR_INTERRUPTS();
		backoff_us = Min(100U << Min(tries, 7U), 10000U);
		pg_usleep((long) (backoff_us / 2 + (sift_fmix64((uint64) MyProcPid ^ tries) % (backoff_us / 2 + 1))));
		CHECK_FOR_INTERRUPTS();
	}
	edit->part_id = ent.part_id;
	edit->key_lo = ent.key_lo;
	PG_TRY();
	{
		version = sift_manifest_commit(rel, edit);
	}
	PG_FINALLY();
	{
		sift_manifest_lock_pair(rel, locked, locked, false);
	}
	PG_END_TRY();
	return version;
}
