/*
 * core/f2/manifest/tree_io.c - the partition directory as the manifest reads it: a page at a time, binary searched inside the page, and down a single path to the partition of a point
 * key (core/f2/manifest/manifest.c builds the changes of it).
 */
#include "core/host.h"

#include "miscadmin.h"

#include "col/f2/part/format.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/test.h"
#include "core/f2/manifest/walk.h"
#include "core/page_io.h"

uint32
sift_mf_dir_pack_count(Page page)
{
	const SiftPartDirPageData *h = PDIR(page);
	uint32		count = 0;

	for (int i = 0; i < h->nentries; i++)
		count += h->level == 0 ? sift_mf_entry_pack_count(&LEAF(page)[i]) : sift_mf_child_pack_count(&INTK(page)[i]);
	return count;
}

#ifdef SIFT_TESTING
uint64 sift_test_manifest_dir_visits;
#endif

Page
sift_mf_read_dir(Relation rel, BlockNumber blk, uint16 level, int *pages)
{
	Page		p = sift_mf_read_page(rel, blk, SIFT_PT_PARTDIR, SIFT_PARTDIR_MAGIC, 0, 0, pages);
	const SiftPartDirPageData *h = PDIR(p);
	size_t		cap = level == 0 ? SIFT_PARTDIR_LEAF_CAP : SIFT_PARTDIR_INT_CAP;
	Size		entry_size = level == 0 ? sizeof(SiftPartitionEntry) : sizeof(SiftPartDirKey);

#ifdef SIFT_TESTING
	sift_test_manifest_dir_visits++;
#endif
	if (h->level != level || h->nentries == 0 || h->nentries > cap ||
		SiftPageGetUsed(p) != sizeof(*h) + h->nentries * entry_size)
		SIFT_CORRUPT(rel, "Block %u: a partition directory page of level %u holds %u entries, expected level %u.", blk, h->level, h->nentries, level);
	if (h->pack_count != 0 && h->pack_count != sift_mf_dir_pack_count(p) + 1)
		SIFT_CORRUPT(rel, "Block %u: the packing candidate count of the partition directory page does not match its entries.", blk);
	return p;
}

bool
sift_manifest_pack_due(Relation rel)
{
	SiftStructRead read;
	bool		due;

	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		SiftColMetaPageData meta = sift_mf_read_meta(&read, NULL, NULL);

		if (!(meta.common.compat_flags & SIFT_COMPAT_PACK_OWNERS))
			due = false;
		else
		{
			Page		page = sift_mf_read_dir(rel, meta.partdir_root_blk, meta.partdir_level, NULL);
			uint32		count = PDIR(page)->pack_count;

			count = count == 0 ? sift_mf_dir_pack_count(page) : count - 1;
			pfree(page);
			due = count >= SIFT_PACKED_MIN_BATCH;
		}
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return due;
}

/* The entries of the leaf that holds lo, from lo on, read from the directory pages, never the inline summary of the metapage: path_hi is the highest page of the path to that leaf, which a commit of its first entry writes again */
static SiftManifestRead
read_leaf_from(const SiftStructRead *read, const uint8 *lo)
{
	Relation rel = read->rel;
	SiftColMetaPageData meta = sift_mf_read_meta(read, NULL, NULL);
	SiftManifestRead out = {.version = meta.manifest_version};
	BlockNumber blk = meta.partdir_root_blk;
	Page		page;
	int			start;

	for (int level = meta.partdir_level; level > 0; level--)
	{
		out.path_hi = Max(out.path_hi, blk);
		page = sift_mf_read_dir(rel, blk, level, &out.pages);
		blk = INTK(page)[sift_mf_int_search(INTK(page), PDIR(page)->nentries, lo)].child_blk;
		pfree(page);
	}
	out.path_hi = Max(out.path_hi, blk);
	page = sift_mf_read_dir(rel, blk, 0, &out.pages);
	out.n = PDIR(page)->nentries;
	out.entries = memcpy(palloc(out.n * sizeof(*out.entries)), LEAF(page), out.n * sizeof(*out.entries));
	pfree(page);
	start = sift_mf_leaf_search(out.entries, out.n, lo);
	out.n -= start;
	memmove(out.entries, out.entries + start, out.n * sizeof(*out.entries));
	return out;
}

SiftManifestRead
sift_manifest_read_leaf_from(Relation rel, const uint8 *lo)
{
	SiftStructRead read;
	SiftManifestRead out;

	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		out = read_leaf_from(&read, lo);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return out;
}

static OldNode
sift_mf_read_node(Relation rel, BlockNumber blk, uint16 level, int *pages)
{
	Page		p = sift_mf_read_dir(rel, blk, level, pages);

	return (OldNode) {.blk = blk,.n = PDIR(p)->nentries,.keys = INTK(p)};
}

static Tree *
sift_mf_read_tree(Relation rel, const SiftColMetaPageData *meta)
{
	Tree	   *t = palloc0(sizeof(Tree));
	int			total = 0;
	int			top = (int) meta->partdir_level;

	t->meta = *meta;
	if (top == 0)
	{
		t->leaves = palloc(sizeof(SiftPartDirKey));
		t->leaves[0] = (SiftPartDirKey) {.child_blk = meta->partdir_root_blk};
		t->nleaves = 1;
		return t;
	}
	t->nlvl[top] = 1;
	t->lvl[top] = palloc(sizeof(OldNode));
	t->lvl[top][0] = sift_mf_read_node(rel, meta->partdir_root_blk, (uint16) top, &t->pages);
	for (int l = top - 1; l >= 1; l--)
	{
		int			cnt = 0;

		for (int i = 0; i < t->nlvl[l + 1]; i++)
			cnt += t->lvl[l + 1][i].n;
		t->lvl[l] = palloc((Size) cnt * sizeof(OldNode));
		for (int i = 0; i < t->nlvl[l + 1]; i++)
			for (int k = 0; k < t->lvl[l + 1][i].n; k++)
			{
				OldNode    *node = &t->lvl[l][t->nlvl[l]++];

				*node = sift_mf_read_node(rel, t->lvl[l + 1][i].keys[k].child_blk, (uint16) l, &t->pages);
				node->parent_idx = i;
				node->parent_pos = k;
			}
	}
	for (int i = 0; i < t->nlvl[1]; i++)
		total += t->lvl[1][i].n;
	/* check-memory: allow the leaf references of the directory pages, bounded by the directory */
	t->leaves = palloc_extended((Size) total * sizeof(SiftPartDirKey), MCXT_ALLOC_HUGE);
	for (int i = 0; i < t->nlvl[1]; i++)
	{
		memcpy(t->leaves + t->nleaves, t->lvl[1][i].keys, t->lvl[1][i].n * sizeof(SiftPartDirKey));
		t->nleaves += t->lvl[1][i].n;
	}
	return t;
}

/*
 * The tree along the paths to keys[0..nkeys): the root and only the interior pages below it that hold those keys. A change that keeps the number of leaves (a commit of one partition)
 * rewrites only these pages, so it reads no others; a level 0 or level 1 tree is read whole.
 */
static Tree *
read_tree_paths(Relation rel, const SiftColMetaPageData *meta, const uint8 *keys, int nkeys)
{
	Tree	   *t;
	int			top = (int) meta->partdir_level;
	int		   *node_of;
	int			total = 0;

	if (top < 2 || keys == NULL)
		return sift_mf_read_tree(rel, meta);
	t = palloc0(sizeof(Tree));
	t->meta = *meta;
	t->sparse = true;
	t->nlvl[top] = 1;
	t->lvl[top] = palloc(sizeof(OldNode));
	t->lvl[top][0] = sift_mf_read_node(rel, meta->partdir_root_blk, (uint16) top, &t->pages);
	/* check-memory: allow bounded by the commit batch nkeys */
	node_of = palloc0(Max(nkeys, 1) * sizeof(int));
	for (int l = top - 1; l >= 1; l--)
	{
		int			np = t->nlvl[l + 1];
		Size		slots = (Size) np * SIFT_PARTDIR_INT_CAP;
		bool	   *wanted = palloc0(slots * sizeof(bool));
		int		   *child_idx = palloc(slots * sizeof(int));
		int			cnt = 0;

		for (int i = 0; i < nkeys; i++)
		{
			int			p = node_of[i];
			int			pos = sift_mf_int_search(t->lvl[l + 1][p].keys, t->lvl[l + 1][p].n, keys + i * SIFT_BOUND_BYTES);
			int			slot = p * (int) SIFT_PARTDIR_INT_CAP + pos;

			if (!wanted[slot])
			{
				wanted[slot] = true;
				cnt++;
			}
			node_of[i] = slot;
		}
		t->lvl[l] = palloc((Size) cnt * sizeof(OldNode));
		for (int p = 0; p < np; p++)
			for (int pos = 0; pos < t->lvl[l + 1][p].n; pos++)
			{
				int			slot = p * (int) SIFT_PARTDIR_INT_CAP + pos;

				if (wanted[slot])
				{
					int			idx = t->nlvl[l]++;

					t->lvl[l][idx] = sift_mf_read_node(rel, t->lvl[l + 1][p].keys[pos].child_blk, (uint16) l, &t->pages);
					t->lvl[l][idx].parent_idx = p;
					t->lvl[l][idx].parent_pos = pos;
					child_idx[slot] = idx;
				}
			}
		for (int i = 0; i < nkeys; i++)
			node_of[i] = child_idx[node_of[i]];
		pfree(wanted);
		pfree(child_idx);
	}
	pfree(node_of);
	for (int i = 0; i < t->nlvl[1]; i++)
		total += t->lvl[1][i].n;
	/* check-memory: allow the leaf references selected by the edit paths */
	t->leaves = palloc((Size) total * sizeof(SiftPartDirKey));
	for (int i = 0; i < t->nlvl[1]; i++)
	{
		memcpy(t->leaves + t->nleaves, t->lvl[1][i].keys, t->lvl[1][i].n * sizeof(SiftPartDirKey));
		t->nleaves += t->lvl[1][i].n;
	}
	return t;
}

static SiftStructRead *current_read;

Buffer
sift_struct_read_meta(Relation rel)
{
	for (SiftStructRead *outer = current_read; outer != NULL; outer = outer->outer)
		if (outer->rel == rel && outer->meta != InvalidBuffer)
			return outer->meta;
	return InvalidBuffer;
}

bool
sift_struct_read_active(void)
{
	return current_read != NULL;
}

static void
read_push(Relation rel, SiftStructRead *read, bool hold_meta)
{
	*read = (SiftStructRead) {.rel = rel,.meta = sift_struct_read_meta(rel),.holdoff = InterruptHoldoffCount,.outer = current_read};
	/* Replay takes the metapage before it can unlink any page this reader may follow. */
	if (read->meta == InvalidBuffer && (hold_meta || !sift_struct_epoch_enter(rel)))
	{
		read->meta = sift_col_meta_lock(rel, BUFFER_LOCK_SHARE);
		sift_struct_epoch_stats.meta_locks++;
	}
	current_read = read;
}

void
sift_struct_read_begin(Relation rel, SiftStructRead *read)
{
	read_push(rel, read, false);
}

void
sift_struct_read_lock(Relation rel, SiftStructRead *read)
{
	read_push(rel, read, true);
}

void
sift_struct_read_end(SiftStructRead *read)
{
	SiftStructRead *outer = read->outer;

	Assert(current_read == read);
	current_read = outer;
	if (read->meta == InvalidBuffer)
		sift_struct_epoch_leave(read->rel);
	else
	{
		for (; outer != NULL; outer = outer->outer)
			if (outer->meta == read->meta)
				return;
		sift_xlog_catch_release(&(SiftXlog) {0}, read->holdoff, read->meta);
	}
}

uint64
sift_mf_recheck_version(const SiftStructRead *read)
{
	return read->meta == InvalidBuffer ? sift_col_meta_recheck_version(read->rel) :
		SIFT_COL_META(BufferGetPage(read->meta))->manifest_version;
}

SiftColMetaPageData
sift_mf_read_meta(const SiftStructRead *read, SiftPartitionEntry **inl, int *ninl)
{
	if (read->meta == InvalidBuffer)
		return inl == NULL ? sift_col_meta_read(read->rel) : sift_col_meta_read_inline(read->rel, inl, ninl);
	if (inl != NULL)
		sift_col_meta_copy_inline(BufferGetPage(read->meta), inl, ninl);
	return *SIFT_COL_META(BufferGetPage(read->meta));
}

Tree *
sift_mf_read_tree_paths(Relation rel, const uint8 *keys, int nkeys)
{
	SiftStructRead read;
	Tree *t;

	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		SiftColMetaPageData meta = sift_mf_read_meta(&read, NULL, NULL);

		t = read_tree_paths(rel, &meta, keys, nkeys);
		/* check-memory: allow one page reference per leaf in the directory */
		t->leaf_pages = palloc_extended((Size) t->nleaves * sizeof(Page), MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO);
		if (keys == NULL)
			for (int i = 0; i < t->nleaves; i++)
				t->leaf_pages[i] = sift_mf_read_dir(rel, t->leaves[i].child_blk, 0, &t->pages);
		else
			for (int i = 0; i < nkeys; i++)
			{
				int leaf = sift_mf_find_leaf(t, keys + i * SIFT_BOUND_BYTES);

				if (t->leaf_pages[leaf] == NULL)
					t->leaf_pages[leaf] = sift_mf_read_dir(rel, t->leaves[leaf].child_blk, 0, &t->pages);
			}
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return t;
}

Tree *
sift_mf_read_tree_path(Relation rel, const uint8 *key_lo)
{
	return sift_mf_read_tree_paths(rel, key_lo, 1);
}

/* The leaf whose range holds the key: the last leaf whose first key is not above it */
int
sift_mf_find_leaf(const Tree *t, const uint8 *key_lo)
{
	int			lo = 0,
				hi = t->nleaves;

	while (hi - lo > 1)
	{
		int			mid = lo + (hi - lo) / 2;

		if (bound_cmp(t->leaves[mid].key_lo, key_lo) <= 0)
			lo = mid;
		else
			hi = mid;
	}
	return lo;
}

int
sift_mf_find_key_at(Relation rel, const SiftColMetaPageData *meta, const uint8 *key, SiftPartitionEntry *out)
{
	BlockNumber blk = meta->partdir_root_blk;
	int			pages = 0;

	for (int level = meta->partdir_level; level > 0; level--)
	{
		Page		p = sift_mf_read_dir(rel, blk, level, &pages);

		blk = INTK(p)[key == NULL ? 0 : sift_mf_int_search(INTK(p), PDIR(p)->nentries, key)].child_blk;
		pfree(p);
	}
	Page p = sift_mf_read_dir(rel, blk, 0, &pages);

	*out = LEAF(p)[key == NULL ? 0 : sift_mf_leaf_search(LEAF(p), PDIR(p)->nentries, key)];
	pfree(p);
	return pages;
}

/* The first leaf entry whose range ends above lo (NULL: the first): the entries tile the key space, so that is the one that holds lo */
static int
leaf_first(const SiftPartitionEntry *ents, int n, const uint8 *lo)
{
	return lo == NULL ? 0 : sift_mf_leaf_search(ents, n, lo);
}

typedef struct ManifestMatchResult
{
	bool		found;
	uint32		pack_count;
} ManifestMatchResult;

static ManifestMatchResult
match_range(Relation rel, BlockNumber blk, int level, const uint8 *lo, const uint8 *hi, SiftManifestMatch match, void *arg, int *pages, bool pack)
{
	Page		p = sift_mf_read_dir(rel, blk, level, pages);
	int			n = PDIR(p)->nentries;
	uint32		count = PDIR(p)->pack_count;
	bool		found = false;

	count = count == 0 ? sift_mf_dir_pack_count(p) : count - 1;
	if (level == 0)
		for (int i = leaf_first(LEAF(p), n, lo); i < n && !found; i++)
		{
			const SiftPartitionEntry *e = &LEAF(p)[i];

			if (hi != NULL && !bound_inf(hi) && bound_cmp(e->key_lo, hi) >= 0)
				break;
			if ((!pack || sift_mf_entry_pack_count(e) > 0) && sift_manifest_overlaps(e->key_lo, e->key_hi, lo, hi))
				found = match(rel, e, arg);
		}
	else
		for (int i = lo == NULL ? 0 : sift_mf_int_search(INTK(p), n, lo); i < n && !found; i++)
		{
			const SiftPartDirKey *k = &INTK(p)[i];

			if (hi != NULL && !bound_inf(hi) && bound_cmp(k->key_lo, hi) >= 0)
				break;
			if (!pack || sift_mf_child_pack_count(k) > 0)
			{
				ManifestMatchResult child = match_range(rel, k->child_blk, level - 1, lo, hi, match, arg, pages, pack);

				if (k->pack_count >= SIFT_PACK_COUNT_BASE && sift_mf_child_pack_count(k) != Min(child.pack_count, SIFT_PACKED_MIN_BATCH))
					SIFT_CORRUPT(rel, "Block %u: the packing candidate count for partition directory block %u does not match its entries.",
								 blk, k->child_blk);
				found = child.found;
			}
		}
	pfree(p);
	return (ManifestMatchResult) {.found = found, .pack_count = count};
}

typedef struct ManifestCollect
{
	SiftManifestRead *out;
	int			cap;
} ManifestCollect;

static bool
collect_entry(Relation rel pg_attribute_unused(), const SiftPartitionEntry *entry, void *arg)
{
	ManifestCollect *collect = arg;
	SiftManifestRead *out = collect->out;

	if (out->n == collect->cap)
	{
		collect->cap *= 2;
		out->entries = repalloc_extended(out->entries, (Size) collect->cap * sizeof(SiftPartitionEntry), MCXT_ALLOC_HUGE);
	}
	out->entries[out->n++] = *entry;
	return false;
}

void
sift_mf_collect_range(Relation rel, BlockNumber blk, int level, const uint8 *lo, const uint8 *hi, SiftManifestRead *out, int cap, bool pack)
{
	ManifestCollect collect = {.out = out, .cap = cap};

	(void) match_range(rel, blk, level, lo, hi, collect_entry, &collect, &out->pages, pack);
}

SiftManifestWalk
sift_manifest_walk_open(const SiftStructRead *read)
{
	SiftPartitionEntry *inl;
	int			ninl;
	SiftColMetaPageData meta = sift_mf_read_meta(read, &inl, &ninl);

	return (SiftManifestWalk) {.rel = read->rel, .inl = inl, .ninl = ninl, .root = meta.partdir_root_blk,
		.level = meta.partdir_level, .version = meta.manifest_version, .npartitions = meta.npartitions};
}

static bool
walk_entries(const SiftManifestWalk *walk, SiftManifestMatch match, void *arg)
{
	if (walk->inl == NULL)
		return match_range(walk->rel, walk->root, walk->level, NULL, NULL, match, arg, NULL, false).found;
	for (int i = 0; i < walk->ninl; i++)
		if (match(walk->rel, &walk->inl[i], arg))
			return true;
	return false;
}

typedef struct PartitionVisit
{
	SiftPlanPartMatch match;
	SiftManifestPartVisit visit;
	void	   *arg;
	uint64		version;
} PartitionVisit;

static bool
visit_partition(Relation rel, const SiftPartitionEntry *entry, void *arg)
{
	const PartitionVisit *p = arg;
	SiftPartTailView tail;

	CHECK_FOR_INTERRUPTS();
	if (p->match != NULL && !p->match(entry, p->arg))
		return false;
	sift_part_tail_read_captured(rel, entry, p->version, &tail);
	return p->visit(rel, entry, &tail, p->version, p->arg);
}

bool
sift_manifest_walk_partitions(const SiftManifestWalk *walk, SiftManifestPartVisit visit, void *arg)
{
	return sift_manifest_walk_matching_partitions(walk, NULL, visit, arg);
}

bool
sift_manifest_walk_matching_partitions(const SiftManifestWalk *walk, SiftPlanPartMatch match, SiftManifestPartVisit visit, void *arg)
{
	PartitionVisit p = {.match = match,.visit = visit,.arg = arg,.version = walk->version};

	return walk_entries(walk, visit_partition, &p);
}

void
sift_manifest_walk_close(SiftManifestWalk *walk)
{
	if (walk->inl != NULL)
		pfree(walk->inl);
}

bool
sift_manifest_any_partition(Relation rel, SiftManifestMatch match, void *arg)
{
	SiftStructRead read;
	bool volatile found;

	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		SiftManifestWalk walk = sift_manifest_walk_open(&read);

		found = walk_entries(&walk, match, arg);
		sift_manifest_walk_close(&walk);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return found;
}
