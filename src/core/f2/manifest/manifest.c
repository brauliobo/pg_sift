/*
 * core/manifest.c - the two-level copy on write manifest of format major 2 (core/manifest.h).
 *
 * A change is built as pages first: the new list of the partition, the leaf or leaves that hold its entry, and the interior nodes above them whose children moved, all from the
 * metadata slabs and each logged as a full image (P1). Then block 0 is taken exclusively, the version read at the start is compared with the one there, and a single record switches
 * the root, bumps the version and queues the pages and extents the change replaces (P2, P4). A change that lost the race to another partition's commit frees its pages again and
 * is built anew from the new root: nothing it wrote was reachable.
 */
#include "core/host.h"
#include "core/retry.h"
#include "core/steps.h"
#include "core/bounds.h"

#include "access/xact.h"
#include "storage/lmgr.h"
#include "storage/proc.h"

#include "core/shm/dsmreg.h"
#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "core/errctx.h"
#include "core/f2/chain_io.h"
#include "core/f2/gate.h"
#include "core/f2/fsm/retire.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/test.h"
#include "core/f2/manifest/owners.h"
#include "executor/instrument.h"
#include "core/hash.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/shm/lease.h"
#include "core/shm/struct_epoch.h"
#include "core/sift.h"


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
sift_mf_entry_no_parts(SiftPartitionEntry *e)
{
	e->flags = (e->flags & ~SIFT_PARTENTRY_HOT_ACTIVE) | SIFT_PARTENTRY_HAS_TIME0 | SIFT_PARTENTRY_HAS_TIME1;
	e->nparts = e->l0_count = 0;
	e->total_rows = e->total_dead = e->total_bytes = 0;
	e->min_xid = e->max_xid = InvalidFullTransactionId;
	sift_mf_set_l1_summary(e, 0, 0, false);
	sift_mf_set_pack_count(e, 0);
	for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
	{
		e->time_min[s] = PG_INT64_MAX;
		e->time_max[s] = PG_INT64_MIN;
	}
}

void
sift_partdir_build_root(Page page, bool tail_backed)
{
	SiftPartitionEntry *e;

	dir_init(page, 0, 1);
	PDIR(page)->nentries = 1;
	e = LEAF(page);
	memset(e, 0, sizeof(*e));
	e->part_id = 1;
	e->manifest_blk = e->l0_slab_blk = e->pend_del_blk = InvalidBlockNumber;
	if (tail_backed)
		sift_partentry_encode_tail(e, InvalidBlockNumber);
	sift_mf_entry_no_parts(e);
	dir_seal(page);
}

Page
sift_mf_read_image(Relation rel, BlockNumber blk, SiftPageType type, uint32 magic, uint64 gen, uint32 part_id, Page copy)
{
	sift_phase_visit(sift_resource_id(core_manifest_inspect, mf_read_image_visits, count));
	Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);

	memcpy(copy, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	sift_page_expect(rel, copy, blk, type, gen, part_id);
	if (*(uint32 *) SiftPageGetData(copy) != magic || !sift_page_sum_ok(copy))
		SIFT_CORRUPT(rel, "Block %u: the magic or the checksum of the manifest page is wrong.", blk);
	return copy;
}

Page
sift_mf_read_page(Relation rel, BlockNumber blk, SiftPageType type, uint32 magic, uint64 gen, uint32 part_id, int *pages)
{
	sift_phase_visit(sift_resource_id(core_manifest_inspect, mf_read_page_visits, count));
	Page		copy = sift_mf_read_image(rel, blk, type, magic, gen, part_id, palloc(BLCKSZ));

	if (type == SIFT_PT_PARTLIST)
	{
		sift_owner_stats.list_pages++;
		sift_owner_stats.descriptors += PLIST(copy)->nparts;
	}
	if (pages != NULL)
		(*pages)++;
	return copy;
}

void
sift_mf_refresh_hot_active(SiftPartitionEntry *e)
{
	if (sift_partentry_is_tail_backed(e))
	{
		bool		has_tail = sift_partentry_disk_tail_blk(e) != InvalidBlockNumber;

		if (sift_mf_has_hot_part(e) || has_tail)
			e->flags |= SIFT_PARTENTRY_HOT_ACTIVE;
		else
			e->flags &= ~SIFT_PARTENTRY_HOT_ACTIVE;
		return;
	}
	if (sift_mf_has_hot_part(e) || e->l0_slab_blk != InvalidBlockNumber)
		e->flags |= SIFT_PARTENTRY_HOT_ACTIVE;
	else
		e->flags &= ~SIFT_PARTENTRY_HOT_ACTIVE;
}

void
sift_mf_fold_entry(SiftPartitionEntry *e, const SiftPartDesc *parts, int n)
{
	sift_mf_entry_no_parts(e);
	sift_mf_fold_add(e, parts, n);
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
read_range(const SiftStructRead *read, const uint8 *lo, const uint8 *hi, bool pack, SiftColMetaPageData *page)
{
	SiftPartitionEntry *inl;
	int			ninl;
	SiftColMetaPageData meta = sift_mf_read_meta(read, &inl, &ninl);
	/* MEM[MEM-CORE-13]: caller-scoped SiftManifestRead partition array (n * 192 B) */
	SiftManifestRead out = {.entries = palloc_extended((Size) Max(ninl, 16) * sizeof(SiftPartitionEntry), MCXT_ALLOC_HUGE),.version = meta.manifest_version};
	int			cap = Max(ninl, 16);

	if (page != NULL)
		*page = meta;
	if (inl != NULL)
	{
		collect_inline(inl, ninl, lo, hi, &out, pack);
		pfree(inl);
	}
	else
		sift_mf_collect_range(read->rel, meta.partdir_root_blk, meta.partdir_level, lo, hi, &out, cap, pack);
	return out;
}


static SiftManifestRead
read_range_guarded(Relation rel, const uint8 *lo, const uint8 *hi, bool pack, SiftColMetaPageData *page,
				   SiftManifestScopeRef **scopes, int *nscopes)
{
	SiftStructRead read;
	SiftColMetaPageData meta;
	SiftManifestRead out;

#ifdef SIFT_TESTING
	if (lo == NULL && hi == NULL && !pack)
		sift_test_manifest_full_reads++;
#endif
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		out = read_range(&read, lo, hi, pack, &meta);
		if (page != NULL)
			*page = meta;
		if (scopes != NULL)
			*scopes = sift_manifest_read_scopes(rel, &meta, nscopes);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return out;
}

#ifdef SIFT_TESTING
uint64 sift_test_manifest_full_reads;
#endif

SiftManifestRead
sift_manifest_read_directory(Relation rel, SiftColMetaPageData *page, SiftManifestScopeRef **scopes, int *nscopes)
{
	return read_range_guarded(rel, NULL, NULL, false, page, scopes, nscopes);
}

SiftManifestRead
sift_manifest_read_range(Relation rel, const uint8 *lo, const uint8 *hi)
{
	return read_range_guarded(rel, lo, hi, false, NULL, NULL, NULL);
}

SiftManifestRead
sift_manifest_read_packable(Relation rel)
{
	return read_range_guarded(rel, NULL, NULL, true, NULL, NULL, NULL);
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
	SIFT_DISJOINT_WALK(entries, n);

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
			SIFT_WALK_STEP(entries);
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
	Page		p = t->leaf_pages[leaf];
	int			n = PDIR(p)->nentries;

	memcpy(ch->ents + ch->nents, LEAF(p), n * sizeof(SiftPartitionEntry));
	ch->nents += n;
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
	ch->d_l0 += (int64) after->l0_count - before->l0_count;
}


#define PUBLISH_TRANCHE "SiftManifestPublishWait"
#define PUBLISH_STRIPES 256

static void
publish_init(SIFT_DSM_INIT_ARGS)
{
	LWLockPadded *locks = (LWLockPadded *) TYPEALIGN(PG_CACHE_LINE_SIZE, ptr);
	int			tranche = sift_tranche_new(PUBLISH_TRANCHE);

	for (int i = 0; i < PUBLISH_STRIPES; i++)
		LWLockInitialize(&locks[i].lock, tranche);
}

/* Partition and combiner locks precede publication. A publisher may allocate pages, so this lock must precede Block 0. */
SiftManifestPublish
sift_manifest_publish_lock(Relation rel, LWLockMode mode)
{
	static LWLockPadded *locks;
	uint64		key = ((uint64) rel->rd_locator.dbOid << 32) | rel->rd_locator.relNumber;
	LWLock	   *lock;

	if (locks == NULL)
	{
		Size		bytes = PUBLISH_STRIPES * sizeof(*locks) + PG_CACHE_LINE_SIZE;
		void	   *raw = sift_dsm_join(PUBLISH_TRANCHE, bytes, publish_init);

		locks = (LWLockPadded *) TYPEALIGN(PG_CACHE_LINE_SIZE, raw);
		sift_tranche_register(locks[0].lock.tranche, PUBLISH_TRANCHE);
	}
	lock = &locks[sift_fmix64(key) % PUBLISH_STRIPES].lock;
	LWLockAcquire(lock, mode);
	return (SiftManifestPublish) {lock, InterruptHoldoffCount};
}

void
sift_manifest_publish_unlock(SiftManifestPublish publish)
{
	if (publish.lock != NULL)
	{
		/* PostgreSQL resets the interrupt holdoff on ERROR, including errors caught by a combiner leader. */
		InterruptHoldoffCount = Max(InterruptHoldoffCount, publish.holdoff);
		LWLockRelease(publish.lock);
	}
}

bool
sift_mf_publish(Relation rel, Tree *t, Change *ch, BlkVec *created, volatile uint64 *version,
				volatile SiftManifestPublish *publish)
{
	sift_phase_visit(sift_resource_id(core_manifest_publish, mf_publish_visits, count));
	BlkVec		dead = {0};
	BlockNumber root;
	int			level;
	SiftRetire *release;
	uint64		new_version = t->meta.manifest_version + 1;
	FullTransactionId safexid;
	Buffer volatile buf0 = InvalidBuffer;
	pg_atomic_uint64 **bump_ptrs = NULL;
	pg_atomic_uint64 **cd_bump_ptrs = NULL;
	SiftXlog   *x = palloc0(sizeof(SiftXlog));
	SiftColMetaPageData committed = {0};
	bool volatile matched = true;
	uint32		holdoff;

	uint64		locked_start = 0;

	if (ch->batch != NULL)
		sift_mf_batch_owners(ch);
	sift_mf_retire_init(ch);
	release = ch->retire;
	if (ch->owners != NULL)
	{
		if (!sift_struct_epoch_attach() && publish->lock == NULL)
		{
			*publish = sift_manifest_publish_lock(rel, LW_EXCLUSIVE);
			locked_start = pgBufferUsage.shared_blks_hit + pgBufferUsage.shared_blks_read;
		}
		if (!sift_mf_prepare_owners(rel, t, ch, created))
		{
			sift_owner_stats.conflicts++;
			if (publish->lock != NULL)
			{
				sift_manifest_publish_unlock(*publish);
				*publish = (SiftManifestPublish) {0};
			}
			return false;
		}
	}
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

	for (int i = 0; i < dead.n; i++)
		sift_mf_retire(rel, ch, created, (SiftExtent) {dead.v[i], 1}, true);
	for (int i = 0; i < ch->span; i++)
	{
		int			leaf = ch->leaves != NULL ? ch->leaves[i] : ch->first + i;

		sift_mf_retire(rel, ch, created, (SiftExtent) {t->leaves[leaf].child_blk, 1}, true);
	}
	sift_mf_prepare_retire(rel, ch, created);
	safexid = sift_manifest_waits_own_xid(rel, release->payload.count) ? GetTopFullTransactionId() : InvalidFullTransactionId;
	sift_mf_key_cut(rel, &t->meta, ch);
	if (ch->ntail_bump > 0)
	{
		bump_ptrs = palloc(ch->ntail_bump * sizeof(pg_atomic_uint64 *));
		cd_bump_ptrs = palloc(ch->ntail_bump * sizeof(pg_atomic_uint64 *));
		for (int i = 0; i < ch->ntail_bump; i++)
		{
			bump_ptrs[i] = sift_part_append_counter(&rel->rd_locator, (uint32) ch->tail_bump_parts[i]);
			cd_bump_ptrs[i] = sift_part_cd_append_counter(&rel->rd_locator, (uint32) ch->tail_bump_parts[i]);
		}
	}
	if (publish->lock == NULL)
	{
		*publish = sift_manifest_publish_lock(rel, LW_EXCLUSIVE);
		if (ch->owners != NULL)
			locked_start = pgBufferUsage.shared_blks_hit + pgBufferUsage.shared_blks_read;
	}
	holdoff = InterruptHoldoffCount;
	PG_TRY();
	{
		SiftColMetaPageData *m;

		buf0 = sift_mf_lock_release_room(rel, release->payload.used, release->structural.used);
		SIFT_NOTE_BLOCK0_X(SIFT_B0_PUBLISH);
		m = SIFT_COL_META(BufferGetPage(buf0));
		if (m->manifest_version != t->meta.manifest_version || m->partdir_root_blk != t->meta.partdir_root_blk ||
			(ch->owners != NULL && memcmp(SIFT_OWNER_ROOT(m), &ch->old_owners, sizeof(SiftOwnerRoot)) != 0))
		{
			UnlockReleaseBuffer(buf0);
			buf0 = InvalidBuffer;
			if (ch->owners != NULL)
				sift_owner_stats.conflicts++;
			matched = false;
		}
		else
		{
			Page		p0;
			FullTransactionId sx = safexid;

			if (release->payload.count && !FullTransactionIdIsValid(sx) && !sift_manifest_unshared(rel))
				sx = ReadNextFullTransactionId();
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
			if (ch->owners != NULL)
				*SIFT_OWNER_ROOT(m) = ch->new_owners;
			m->common.ro_compat_flags |= SIFT_ROCOMPAT_PACK_COUNTS;
			sift_col_meta_set_inline(p0, ch->ents, !t->sparse && ch->first == 0 && ch->span == t->nleaves && ch->nents <= SIFT_META_INLINE_MAX_PARTS ? ch->nents : -1);
			sift_mf_stamp_change(m, ch);
			sift_meta_seal(p0, m->common.struct_size);
			committed = *m;
			if (release->payload.count || release->structural.count)
			{
				uint64		pages = pgBufferUsage.shared_blks_hit + pgBufferUsage.shared_blks_read;
				uint64		wal = pgWalUsage.wal_bytes;

				sift_fsm_attach_batches(rel, x, release, sx);
				sift_owner_stats.queue_pages += pgBufferUsage.shared_blks_hit + pgBufferUsage.shared_blks_read - pages;
				sift_owner_stats.queue_wal += pgWalUsage.wal_bytes - wal;
			}
			sift_xlog_done(x);
			if (ch->owners != NULL)
			{
				sift_owner_stats.publications++;
				sift_owner_stats.retired += release->packed;
				sift_owner_stats.locked_pages += pgBufferUsage.shared_blks_hit + pgBufferUsage.shared_blks_read - locked_start;
			}
			for (int i = 0; i < ch->ntail_bump; i++)
			{
				(void) pg_atomic_fetch_add_u64(bump_ptrs[i], 1);
				(void) pg_atomic_fetch_add_u64(cd_bump_ptrs[i], 1);
			}
			created->n = 0;
			created->pending = InvalidBlockNumber;
			*version = new_version;
			if (ch->committed != NULL)
				*ch->committed = true;
		}
	}
	PG_CATCH();
	{
		sift_xlog_catch_release(x, holdoff, buf0);
		PG_RE_THROW();
	}
	PG_END_TRY();
	pfree(x);
	if (!matched)
	{
		if (publish->lock != NULL)
		{
			sift_manifest_publish_unlock(*publish);
			*publish = (SiftManifestPublish) {0};
		}
		return false;
	}
	sift_mf_commit_staged(created);
	(void) committed;
#ifdef SIFT_TESTING
	sift_shm_manifest_test_postwal_fault();
#endif
	*version = new_version;
	return true;
}

static int
ordered_part_ids(const uint64 *lock_ids, int nlocks, uint64 *ids)
{
	if (nlocks == 2)
	{
		ids[0] = Min(lock_ids[0], lock_ids[1]);
		ids[1] = Max(lock_ids[0], lock_ids[1]);
		return ids[0] == ids[1] ? 1 : 2;
	}
	if (nlocks == 1)
		ids[0] = lock_ids[0];
	return nlocks;
}

void
sift_manifest_lock_pair(Relation rel, uint64 a, uint64 b, bool acquire)
{
	uint64		ids[2];
	int			n = ordered_part_ids((uint64[]) {a, b}, 2, ids);

	for (int i = 0; i < n; i++)
		if (acquire)
			sift_part_lock_acquire(rel, ids[i], SIFT_PART_CHANGE, ExclusiveLock, false);
		else
			sift_part_lock_release(rel, ids[n - 1 - i], SIFT_PART_CHANGE, ExclusiveLock);
}

uint64
sift_mf_run_change(Relation rel, const uint64 *lock_ids, int nlocks, BuildFn build, void *arg, const uint8 *path_key, bool combine)
{
	uint64		ids[2];
	uint64		version = 0;
	int volatile locked = 0;
	volatile SiftManifestPublish publish = {0};
	volatile bool combined_committed = false;
	MemoryContext old = CurrentMemoryContext;
	MemoryContext scratch = sift_mem_allocset_create(old, "sift manifest change");
	BlkVec	   *created = palloc0(sizeof(BlkVec));
	bool		topology = nlocks == 2;

	Assert(nlocks <= lengthof(ids));
	nlocks = ordered_part_ids(lock_ids, nlocks, ids);
	if (topology)
		LockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock);
	PG_TRY();
	{
		for (int i = 0; i < nlocks; i++)
		{
			sift_part_lock_acquire(rel, ids[i], SIFT_PART_CHANGE, ExclusiveLock, false);
			locked++;
		}
		MemoryContextSwitchTo(scratch);
		const int	tries = SIFT_RETRY_TRIES;

		SIFT_RETRY_LOOP(attempt, tries)
		{
			Tree	   *t;
			Change		ch = {0};

			CHECK_FOR_INTERRUPTS();
			t = path_key != NULL ? sift_mf_read_tree_path(rel, path_key) : sift_mf_read_tree_paths(rel, NULL, 0);
			*created = (BlkVec) {0};
			build(rel, t, &ch, created, arg);
			if (ch.conflict)
				break;
			SIFT_F2_GATE(SIFT_F2_GATE_MANIFEST_BUILT);
			if (publish.lock == NULL && combine &&
				sift_mf_commit_combined(rel, &ch, created, &combined_committed, lock_ids[0], path_key, &version, tries - attempt))
			{
				created->n = 0;
				break;
			}
			if (sift_mf_publish(rel, t, &ch, created, &version, &publish))
				break;
			sift_mf_free_created(rel, created);
			*created = (BlkVec) {0};
			MemoryContextReset(scratch);
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		sift_manifest_publish_unlock(publish);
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
			sift_part_lock_release(rel, ids[i], SIFT_PART_CHANGE, ExclusiveLock);
		if (topology)
			UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock);
		sift_error_rethrow(edata);
	}
	PG_END_TRY();
	sift_manifest_publish_unlock(publish);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	pfree(created);
	for (int i = locked - 1; i >= 0; i--)
		sift_part_lock_release(rel, ids[i], SIFT_PART_CHANGE, ExclusiveLock);
	if (topology)
		UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock);
	return version;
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
	const uint8 *key = first_key;
	uint64		locked;
	uint64 volatile version = 0;

	sift_manifest_find_key(rel, key, &ent);
	locked = ent.part_id;
	sift_manifest_lock_part(rel, &locked, &key, &ent);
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
