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

#include "col/dsmreg.h"
#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "core/f2/gate.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/manifest/int.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/shm/lease.h"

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

	SiftPageSetUsed(page, sizeof(*h) + h->nentries * (h->level == 0 ? sizeof(SiftPartitionEntry) : sizeof(SiftPartDirKey)));
	sift_page_seal(page);
}

/* The time bounds of a partition without a part: every range is empty, so that no query that names a time meets it */
static void
entry_set_no_parts_time(SiftPartitionEntry *e)
{
	e->flags = (e->flags & ~SIFT_PARTENTRY_HOT_ACTIVE) | SIFT_PARTENTRY_HAS_TIME0 | SIFT_PARTENTRY_HAS_TIME1;
	e->hot_parts = 0;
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
	entry_set_no_parts_time(e);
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
	entry_set_no_parts_time(e);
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
	uint32		l0 = 0;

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
		if (FullTransactionIdIsValid(parts[i].min_xid) && (!FullTransactionIdIsValid(e->min_xid) || FullTransactionIdPrecedes(parts[i].min_xid, e->min_xid)))
			e->min_xid = parts[i].min_xid;
		if (FullTransactionIdIsValid(hi) && (!FullTransactionIdIsValid(e->max_xid) || FullTransactionIdFollows(hi, e->max_xid)))
			e->max_xid = hi;
	}
	e->l0_count = (uint16) Min(l0, (uint32) PG_UINT16_MAX);
}

bool
sift_manifest_overlaps(const uint8 *lo, const uint8 *hi, const uint8 *qlo, const uint8 *qhi)
{
	return (qhi == NULL || bound_inf(qhi) || bound_cmp(lo, qhi) < 0) && (qlo == NULL || bound_inf(hi) || bound_cmp(hi, qlo) > 0);
}

/* The entries of the inline summary of block 0 that overlap [lo, hi) */
static void
collect_inline(const SiftPartitionEntry *ents, int n, const uint8 *lo, const uint8 *hi, SiftManifestRead *out)
{
	for (int i = 0; i < n; i++)
		if (sift_manifest_overlaps(ents[i].key_lo, ents[i].key_hi, lo, hi))
			out->entries[out->n++] = ents[i];
}

SiftManifestRead
sift_manifest_read_range(Relation rel, const uint8 *lo, const uint8 *hi)
{
	SiftPartitionEntry *inl;
	int			ninl;
	SiftColMetaPageData meta = sift_col_meta_read_inline(rel, &inl, &ninl);
	/* MEM[MEM-CORE-13]: caller-scoped SiftManifestRead partition array (n * 192 B) */
	SiftManifestRead out = {.entries = palloc_extended((Size) Max(ninl, 16) * sizeof(SiftPartitionEntry), MCXT_ALLOC_HUGE),.version = meta.manifest_version};
	int			cap = Max(ninl, 16);

	if (inl != NULL)
	{
		collect_inline(inl, ninl, lo, hi, &out);
		pfree(inl);
	}
	else
		sift_mf_collect_range(rel, meta.partdir_root_blk, meta.partdir_level, lo, hi, &out, &cap);
	return out;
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
	if (e->l0_slab_blk != InvalidBlockNumber || !(e->flags & SIFT_PARTENTRY_HAS_TIME0))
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

/* The entries cut into leaves_for(n) leaves of about the same size, written; the references to them (out holds leaves_for(n)) */
static int
write_leaves(Relation rel, const SiftPartitionEntry *ents, int n, uint64 version, BlkVec *created, SiftPartDirKey *out)
{
	int			nl = leaves_for(n);
	int			per = nl > 0 ? (n + nl - 1) / nl : 0;
	PGAlignedBlock img;
	SiftNewPageLog log = SIFT_NEWLOG_BEGIN(rel);

	for (int i = 0; i < nl; i++)
	{
		int			from = i * per,
					cnt = Min(per, n - from);
		BlockNumber blk = sift_mf_new_page_blk(rel, created);

		dir_init(img.data, 0, version);
		PDIR(img.data)->nentries = cnt;
		memcpy(LEAF(img.data), ents + from, cnt * sizeof(SiftPartitionEntry));
		dir_seal(img.data);
		sift_mf_log_image(&log, blk, img.data);
		out[i] = (SiftPartDirKey) {.child_blk = blk,.npartitions = cnt,.time0_min = PG_INT64_MAX,.time0_max = PG_INT64_MIN};
		memcpy(out[i].key_lo, ents[from].key_lo, SIFT_BOUND_BYTES);
		for (int j = from; j < from + cnt; j++)
			key_take_entry(&out[i], &ents[j]);
	}
	sift_newlog_end(&log);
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
	SiftPartDirKey ref = {.child_blk = blk,.time0_min = PG_INT64_MAX,.time0_max = PG_INT64_MIN};

	for (int i = 0; i < n; i++)
	{
		ref.npartitions += keys[i].npartitions;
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

bool
sift_mf_publish(Relation rel, Tree *t, Change *ch, BlkVec *created, uint64 *version)
{
	BlkVec		dead = {0};
	BlockNumber root;
	int			level, first_batch, nrel = 0;
	uint64		new_version = t->meta.manifest_version + 1;
	SiftExtent *rel_ext;
	FullTransactionId safexid, *volatile safexid_p = &safexid;
	Buffer volatile buf0;
	SiftXlog	x = {0}, *volatile xp = &x;
	Page		p0;
	SiftColMetaPageData *m, committed;
	SiftShmIndexMeta shm_meta;
	bool volatile finishing = false;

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

	rel_ext = palloc_extended(((Size) ch->old.n + dead.n + ch->span + ch->nrelease + ch->nproj_release) * sizeof(SiftExtent), MCXT_ALLOC_HUGE);
	for (int i = 0; i < ch->old.n; i++)
		rel_ext[nrel++] = (SiftExtent) {ch->old.v[i], 1};
	for (int i = 0; i < dead.n; i++)
		rel_ext[nrel++] = (SiftExtent) {dead.v[i], 1};
	for (int i = 0; i < ch->span; i++)
		rel_ext[nrel++] = (SiftExtent) {t->leaves[ch->leaves != NULL ? ch->leaves[i] : ch->first + i].child_blk, 1};
	for (int i = 0; i < ch->nrelease; i++)
		rel_ext[nrel++] = ch->release[i];
	for (int i = 0; i < ch->nproj_release; i++)
		rel_ext[nrel++] = ch->proj_release[i];

	safexid = sift_manifest_waits_own_xid(rel, nrel) ? GetTopFullTransactionId() : InvalidFullTransactionId;
	sift_mf_key_cut(rel, &t->meta, ch);
	first_batch = Min(nrel, (int) SIFT_FSM_PAGE_CAP);
	buf0 = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	SIFT_NOTE_BLOCK0_X(SIFT_B0_PUBLISH);
	m = SIFT_COL_META(BufferGetPage(buf0));
	if (m->manifest_version != t->meta.manifest_version)
	{
		UnlockReleaseBuffer(buf0);
		return false;
	}
	PG_TRY();
	{
		if (nrel > 0 && !FullTransactionIdIsValid(safexid) && !sift_manifest_unshared(rel))
			*safexid_p = ReadNextFullTransactionId();
#ifdef SIFT_TESTING
		if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "manifest_reserve") != NULL)
			ereport(ERROR, (errcode(ERRCODE_DISK_FULL), errmsg("sift test: the extents of the commit find no room in the release queue (manifest_reserve)")));	/* check-errors: allow */
#endif
		sift_fsm_reserve_release(rel, buf0, first_batch);
		if (!sift_manifest_unshared(rel))
			sift_shm_manifest_hold(&rel->rd_locator, new_version);
		x = sift_xlog_start(rel);
		p0 = sift_xlog_register(&x, buf0, 0);
		buf0 = InvalidBuffer;
		m = SIFT_COL_META(p0);
		m->manifest_version = new_version; m->partdir_root_blk = root; m->partdir_level = level;
		m->npartitions += ch->d_partitions;
		sift_col_meta_set_inline(p0, ch->ents, !t->sparse && ch->first == 0 && ch->span == t->nleaves && ch->nents <= SIFT_META_INLINE_MAX_PARTS ? ch->nents : -1);
		m->total_rows += ch->d_rows; m->total_dead += ch->d_dead; m->total_bytes += ch->d_bytes;
		if (ch->set_scopes)
			m->scope_dir_blk = ch->scope_dir_blk, m->nscopes = ch->nscopes, m->scope_dir_gen = ch->scope_dir_gen;
		if (ch->set_projs)
		{
			m->proj_dir_blk = ch->proj_dir_blk, m->nprojs = ch->nprojs, m->proj_dir_gen = ch->proj_dir_gen;
			m->common.ro_compat_flags = ch->nprojs > 0 ? (m->common.ro_compat_flags | SIFT_ROCOMPAT_PROJECTIONS) : (m->common.ro_compat_flags & ~SIFT_ROCOMPAT_PROJECTIONS);
		}
		m->common.compat_flags |= (ch->set_cd_dir ? SIFT_COMPAT_COL_DELTA_DIR : 0) | (sift_meta_is_f21(&m->common) ? SIFT_F21_LOG_MANIFEST : 0);
		if (ch->set_tier)
			sift_mf_apply_tier(m, ch);
		m->oldest_active_xid = sift_mf_older_active(m->oldest_active_xid, ch->new_min_xid);
		sift_mf_stamp_key(m, ch);
		sift_meta_seal(p0, m->common.struct_size); committed = *m;
		sift_fsm_release_in(rel, &x, rel_ext, first_batch, safexid);
		finishing = true; sift_xlog_done(&x);
	}
	PG_CATCH();
	{
		if (!finishing && xp->state != NULL) sift_xlog_abort(xp);
		for (int i = xp->n - 1; i >= 0; i--)
			UnlockReleaseBuffer(xp->buf[i]);
		if (BufferIsValid(buf0))
			UnlockReleaseBuffer(buf0);
		PG_RE_THROW();
	}
	PG_END_TRY();
	created->n = 0;				/* manifest is durable in WAL: never free committed blocks on later errors */
	shm_meta = sift_col_meta_shm(rel, &committed); (void) sift_shm_manifest_publish(&shm_meta, NULL);
	if (nrel > first_batch)
		sift_fsm_release(rel, rel_ext + first_batch, nrel - first_batch, safexid);
	*version = new_version;
	return true;
}

void
sift_mf_free_created(Relation rel, BlkVec *created)
{
	if (created->n <= 0) return;
	SiftExtent *e = palloc_extended((Size) created->n * sizeof(SiftExtent), MCXT_ALLOC_HUGE);

	for (int i = 0; i < created->n; i++)
		e[i] = (SiftExtent) {created->v[i], 1};
	sift_fsm_release(rel, e, created->n, InvalidFullTransactionId);
	created->n = 0;
	pfree(e);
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

static void
free_created_quiet(Relation rel, BlkVec *created, MemoryContext old, const uint8 *key, uint64 gen)
{
	PG_TRY();
	{
		if (key != NULL)
		{
			SiftColMetaPageData meta = sift_col_meta_read(rel);
			SiftPartitionEntry cur;

			sift_mf_find_key_at(rel, &meta, key, &cur);
			if (cur.manifest_gen == gen)
				created->n = 0;
		}
		sift_mf_free_created(rel, created);
	}
	PG_CATCH();
	{
		MemoryContextSwitchTo(old);
		FlushErrorState();
	}
	PG_END_TRY();
}

uint64
sift_mf_run_change(Relation rel, const uint64 *lock_ids, int nlocks, BuildFn build, void *arg, const uint8 *path_key, bool combine)
{
	BlockNumber blks[2];
	uint64		version = 0;
	uint64 volatile gen = 0;
	MemoryContext volatile old = CurrentMemoryContext, scratch = sift_mem_allocset_create(old, "sift manifest change");
	BlkVec		created = {0}, *volatile created_p = &created;
	bool volatile in_combine = false;
	ErrorData  *volatile edata = NULL;

	Assert(nlocks <= lengthof(blks));
	nlocks = part_lock_blocks(lock_ids, nlocks, blks);
	for (int i = 0; i < nlocks; i++)
		LockPage(rel, blks[i], ExclusiveLock);
	MemoryContextSwitchTo(scratch);
	PG_TRY();
	{
		for (;;)
		{
			SiftColMetaPageData meta = sift_col_meta_read(rel);
			Tree	   *t = path_key != NULL ? sift_mf_read_tree_path(rel, &meta, path_key) : sift_mf_read_tree(rel, &meta);
			Change		ch = {0};

			*created_p = (BlkVec) {0};
			build(rel, t, &ch, created_p, arg);
			if (combine)
			{
				gen = created_p->n > 0 ? ch.ents[sift_mf_find_entry_idx(&ch, lock_ids[0], path_key)].manifest_gen : 0;
				in_combine = true;
				if (sift_mf_commit_combined(rel, &ch, lock_ids[0], path_key, &version))
					break;
				in_combine = false;
			}
			if (sift_mf_publish(rel, t, &ch, created_p, &version))
				break;
			sift_mf_free_created(rel, created_p);
			MemoryContextReset(scratch);
		}
	}
	PG_CATCH();
	{
		MemoryContextSwitchTo(old);
		edata = CopyErrorData();
		FlushErrorState();
		if (created_p->n > 0)
			free_created_quiet(rel, created_p, old, in_combine ? path_key : NULL, gen);
		sift_fsm_note_orphans(&rel->rd_locator);
	}
	PG_END_TRY();
	MemoryContextSwitchTo(old);
	MemoryContextDelete(scratch);
	for (int i = nlocks - 1; i >= 0; i--)
		UnlockPage(rel, blks[i], ExclusiveLock);
	if (edata != NULL)
		ReThrowError(edata);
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
	if (e->update_projs != NULL || e->ndrop > 0)
		sift_mf_build_commit_projs(rel, t, ch, e->update_projs, e->drop_gens, e->ndrop, created);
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

typedef struct SplitArg
{
	uint64		part_id;
	const uint8 *key_lo;
	const uint8 *split_key;
	uint64		new_id;
} SplitArg;

static void
build_split(Relation rel, Tree *t, Change *ch, BlkVec *created, void *arg)
{
	SplitArg   *a = arg;
	SiftPartitionEntry *ent, neu;
	SiftPartDesc *parts;
	int			n;

	sift_mf_read_leaves(rel, t, sift_mf_find_leaf(t, a->key_lo), 1, ch, 2);
	ent = &ch->ents[sift_mf_find_entry_idx(ch, a->part_id, a->key_lo)];
	if (bound_cmp(a->split_key, ent->key_lo) <= 0 || (!bound_inf(ent->key_hi) && bound_cmp(a->split_key, ent->key_hi) >= 0))
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift index \"%s\": the split key is not inside partition %llu", RelationGetRelationName(rel),
																		 (unsigned long long) a->part_id)));
	parts = sift_mf_read_parts_chain(rel, ent, &n, NULL, &t->pages, NULL);
	for (int i = 0; i < n; i++)
		if (bound_cmp(parts[i].key_hi, a->split_key) >= 0)
			ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift index \"%s\": part %llu of partition %llu reaches the split key", RelationGetRelationName(rel),
																					  (unsigned long long) parts[i].part_gen, (unsigned long long) a->part_id),
							errhint("Compact the partition so that no part spans the split key.")));
	neu = *ent;
	neu.part_id = a->new_id;
	memcpy(neu.key_lo, a->split_key, SIFT_BOUND_BYTES);
	neu.manifest_blk = neu.l0_slab_blk = neu.pend_del_blk = InvalidBlockNumber;
	neu.flags &= ~SIFT_PARTENTRY_HAS_COL_DELTA;
	neu.nparts = neu.l0_count = 0;
	neu.manifest_gen = 0;
	neu.total_rows = neu.total_dead = neu.total_bytes = 0;
	neu.min_xid = neu.max_xid = InvalidFullTransactionId;
	entry_set_no_parts_time(&neu);
	memcpy(ent->key_hi, a->split_key, SIFT_BOUND_BYTES);
	memmove(ent + 2, ent + 1, (ch->ents + ch->nents - (ent + 1)) * sizeof(SiftPartitionEntry));
	ent[1] = neu;
	ch->nents++;
	ch->d_partitions = 1;
}

uint64
sift_manifest_split(Relation rel, uint64 part_id, const uint8 *key_lo, const uint8 *split_key)
{
	SplitArg	a = {.part_id = part_id,.key_lo = key_lo,.split_key = split_key,.new_id = sift_manifest_new_part_id(rel)};
	uint64		ids[2] = {part_id, a.new_id};

	sift_mf_run_change(rel, ids, 2, build_split, &a, NULL, false);
	return a.new_id;
}

typedef struct MergeArg
{
	uint64		keep_id;
	const uint8 *keep_lo;
	uint64		drop_id;
	const uint8 *drop_lo;
} MergeArg;

static void
merge_parts(Relation rel, Tree *t, Change *ch, BlkVec *created, SiftPartitionEntry *keep, const SiftPartitionEntry *drop)
{
	SiftPartitionEntry zero = {0};
	const SiftPartitionEntry *first = keep < drop ? keep : drop,
			   *second = keep < drop ? drop : keep;
	int			nf,
				ns;
	SiftPartDesc *pf = sift_mf_read_parts_chain(rel, first, &nf, &ch->old, &t->pages, NULL),
			   *ps = sift_mf_read_parts_chain(rel, second, &ns, &ch->old, &t->pages, NULL);
	SiftPartDesc *parts = repalloc_extended(pf, Max((Size) nf + ns, (Size) 1) * sizeof(SiftPartDesc), MCXT_ALLOC_HUGE);
	SiftPartitionEntry before = *keep;

	memcpy(parts + nf, ps, ns * sizeof(SiftPartDesc));
	sift_mf_account(ch, drop, &zero);
	sift_mf_fold_entry(keep, parts, nf + ns);
	keep->manifest_gen = sift_manifest_new_gen(rel, 1);
	keep->manifest_blk = nf + ns > 0 ? sift_mf_write_partlist(rel, keep->part_id, keep->manifest_gen, parts, nf + ns, created, &(SiftColDeltaAnchor) {.delta_head_blkno = InvalidBlockNumber}) : InvalidBlockNumber;
	sift_mf_account(ch, &before, keep);
}

static void
build_merge(Relation rel, Tree *t, Change *ch, BlkVec *created, void *arg)
{
	MergeArg   *a = arg;
	int			lk = sift_mf_find_leaf(t, a->keep_lo),
				ld = sift_mf_find_leaf(t, a->drop_lo);
	SiftPartitionEntry *keep, *drop;

	if (abs(lk - ld) > 1)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift index \"%s\": partitions %llu and %llu are not neighbours", RelationGetRelationName(rel),
																		 (unsigned long long) a->keep_id, (unsigned long long) a->drop_id)));
	sift_mf_read_leaves(rel, t, Min(lk, ld), lk == ld ? 1 : 2, ch, 0);
	keep = &ch->ents[sift_mf_find_entry_idx(ch, a->keep_id, a->keep_lo)];
	drop = &ch->ents[sift_mf_find_entry_idx(ch, a->drop_id, a->drop_lo)];
	if (keep->l0_slab_blk != InvalidBlockNumber || keep->pend_del_blk != InvalidBlockNumber ||
		drop->l0_slab_blk != InvalidBlockNumber || drop->pend_del_blk != InvalidBlockNumber || ((keep->flags | drop->flags) & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift index \"%s\": partitions %llu and %llu still hold a slab, pending deletes or a column delta chain", RelationGetRelationName(rel),
																				  (unsigned long long) a->keep_id, (unsigned long long) a->drop_id),
								errhint("Flush their slabs, fold their deletes and their column deltas first: only partitions made of parts merge.")));
	if (drop->nparts != 0 && keep->total_bytes + drop->total_bytes >= SIFT_PARTITION_MERGE_BYTES)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE), errmsg("sift index \"%s\": partitions %llu and %llu hold %llu bytes together, past the %llu a merge may join", RelationGetRelationName(rel),
																				  (unsigned long long) a->keep_id, (unsigned long long) a->drop_id,
																				  (unsigned long long) (keep->total_bytes + drop->total_bytes), (unsigned long long) SIFT_PARTITION_MERGE_BYTES),
								errhint("Merge neighbours that together hold less than the limit.")));
	if (drop != keep + 1 && drop + 1 != keep)
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift index \"%s\": partitions %llu and %llu are not neighbours", RelationGetRelationName(rel),
																		 (unsigned long long) a->keep_id, (unsigned long long) a->drop_id)));
	if (drop->nparts != 0)
		merge_parts(rel, t, ch, created, keep, drop);
	if (drop == keep + 1 && memcmp(keep->key_hi, drop->key_lo, SIFT_BOUND_BYTES) == 0)
		memcpy(keep->key_hi, drop->key_hi, SIFT_BOUND_BYTES);
	else if (drop + 1 == keep && memcmp(drop->key_hi, keep->key_lo, SIFT_BOUND_BYTES) == 0)
		memcpy(keep->key_lo, drop->key_lo, SIFT_BOUND_BYTES);
	else
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift index \"%s\": partitions %llu and %llu are not neighbours", RelationGetRelationName(rel),
																		 (unsigned long long) a->keep_id, (unsigned long long) a->drop_id)));
	memmove(drop, drop + 1, (ch->ents + ch->nents - (drop + 1)) * sizeof(SiftPartitionEntry));
	ch->nents--;
	ch->d_partitions = -1;
}

void
sift_manifest_merge(Relation rel, uint64 keep_id, const uint8 *keep_lo, uint64 drop_id, const uint8 *drop_lo)
{
	MergeArg	a = {keep_id, keep_lo, drop_id, drop_lo};
	uint64		ids[2] = {Min(keep_id, drop_id), Max(keep_id, drop_id)};

	sift_mf_run_change(rel, ids, 2, build_merge, &a, NULL, false);
}
