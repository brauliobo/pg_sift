#include "core/host.h"

#include "col/f2/del/delvec_delta.h"
#include "col/f2/part/format.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/tail_int.h"
#include "col/f2/vacuum/run.h"
#include "core/f2/fsm/fsm.h"
#include "core/memtrack.h"

/* The end of the blocks [start, start + nblocks) as the file is held by them: those of the slabs that end the file hold all of it */
static BlockNumber
holder_hi(const Tail *t, BlockNumber start, uint32 nblocks)
{
	return start >= t->slab_lo ? t->high_water : start + nblocks;
}

static void
tail_add(Relation rel, Tail *t, SiftTailKind kind, TailItem it, const SiftExtent *ext, int n, SiftTailPart part)
{
	SiftTailSpan s = {.kind = kind,.lo = PG_UINT32_MAX};

	for (int i = 0; i < n; i++)
	{
		s.lo = Min(s.lo, ext[i].start);
		s.hi = Max(s.hi, holder_hi(t, ext[i].start, ext[i].nblocks));
		if (!sift_fsm_is_meta_block(rel, ext[i].start))
			s.blocks += ext[i].nblocks;
	}
	if (t->n == t->cap)
	{
		const int cap = Max(64, t->cap * 2);
		t->span = t->n == 0 ? MemoryContextAlloc(t->cx, cap * sizeof(SiftTailSpan)) : repalloc(t->span, cap * sizeof(SiftTailSpan));
		t->item = t->n == 0 ? MemoryContextAlloc(t->cx, cap * sizeof(TailItem)) : repalloc(t->item, cap * sizeof(TailItem));
		t->part = t->n == 0 ? MemoryContextAlloc(t->cx, cap * sizeof(SiftTailPart)) : repalloc(t->part, cap * sizeof(SiftTailPart));
		t->cap = cap;
	}
	if (part.nstream > 0)
		part.stream = memcpy(MemoryContextAlloc(t->cx, part.nstream * sizeof(SiftExtent)), part.stream, part.nstream * sizeof(SiftExtent));
	t->span[t->n] = s;
	t->part[t->n] = part;
	t->item[t->n++] = it;
}

/* A part with a stream of its own in blocks can have the pieces of it moved: where its header and extent list lie, and its deletion vector, hold the file at the end they reach. A part with no stream (all of it in its header) has a header to move and no pieces */
static SiftTailPart
movable_part(const Tail *t, const SiftPart *p)
{
	SiftTailPart m = {0};

	if (p == NULL || p->is_packed)
		return m;
	m.stream = p->extents;
	m.nstream = (int) p->hdr.total_extents;
	m.meta_hi = holder_hi(t, p->header_blk, 1);
	for (int i = 0; i < p->nextlist_pages; i++)
		m.meta_hi = Max(m.meta_hi, holder_hi(t, p->extlist_pages[i], 1));
	return m;
}

static void
add_part(Relation rel, Tail *t, const SiftPartitionEntry *e, const SiftPartDesc *d)
{
	MemoryContext old = MemoryContextSwitchTo(t->scan);
	bool		remote = (d->ext_flags & SIFT_PART_EXT_REMOTE) != 0;
	int			n = 0;
	SiftPart   *p = remote ? NULL : sift_part_open_desc(rel, d, (uint32) e->part_id);
	SiftExtent *ext = remote ? palloc(sizeof(SiftExtent)) : sift_part_blocks(p, &n);
	SiftTailPart m = movable_part(t, p);

	if (d->dv_blk != InvalidBlockNumber)
	{
		SiftExtent *dv;
		int			ndv = sift_dv_extents(rel, d, &dv);

		ext = repalloc(ext, (n + ndv) * sizeof(SiftExtent));
		for (int i = 0; i < ndv; i++)
		{
			ext[n++] = dv[i];
			m.dv_hi = Max(m.dv_hi, holder_hi(t, dv[i].start, dv[i].nblocks));
		}
		if (p != NULL && !p->is_packed)
			m.dv_blocks = d->dv_nblocks;
	}
	MemoryContextSwitchTo(old);
	tail_add(rel, t, TAIL_PART, (TailItem) {.entry = e,.packed = (d->flags & SIFT_PART_FLAG_PACKED_SLOT) != 0,.gen = d->part_gen}, ext, n, m);
	MemoryContextReset(t->scan);
}

static void
add_scopes(Relation rel, Tail *t, const SiftColMetaPageData *meta)
{
	int			nrefs;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(rel, meta, &nrefs);

	for (int i = 0; i < nrefs; i++)
	{
		if (!(refs[i].flags & SIFT_SCOPEREF_ACTIVE) || refs[i].header_blk == InvalidBlockNumber)
			continue;
		{
			int			n;
			MemoryContext old = MemoryContextSwitchTo(t->scan);
			SiftPart   *part = sift_part_open(rel, refs[i].header_blk, refs[i].meta_gen, 0);
			SiftExtent *ext = sift_part_blocks(part, &n);
			const SiftSecDirEntry *root = sift_part_section(part, SEC_SCOPE_ROOT);
			TailItem	item = {.scope_ord = refs[i].scope_ord,.gen = refs[i].meta_gen,.scope_header = refs[i].header_blk,
				.inline_extents = (SIFT_PAGE_PAYLOAD - part->hdr.extents_off - part->hdr.inline_meta_len) / sizeof(SiftExtent)};

			MemoryContextSwitchTo(old);
			tail_add(rel, t, TAIL_SCOPE, item, ext, n, movable_part(t, part));
			if (root != NULL)
			{
				ScopeChunkExtent *chunks;
				uint32		count;

				MemoryContextSwitchTo(t->scan);
				(void) sift_scope_root_read(rel, part, root, &chunks, &count);
				for (uint32 j = 0; j < part->hdr.total_extents; j++)
					item.scope_root_blocks += part->extents[j].nblocks;
				for (uint32 j = 0; j < count; j++)
				{
					SiftPart   *chunk;
					TailItem	ci = item;
					MemoryContext tmp;

					if (chunks[j].len == 0)
						continue;
					tmp = sift_mem_allocset_create(t->scan, "sift tail scope chunk");
					MemoryContextSwitchTo(tmp);
					chunk = sift_scope_extent_open(rel, &chunks[j]);
					ext = sift_part_blocks(chunk, &n);
					ci.gen = chunks[j].chunk_gen;
					ci.scope_header = chunk->header_blk;
					ci.scope_slot = j;
					ci.inline_extents = (SIFT_PAGE_PAYLOAD - chunk->hdr.extents_off - chunk->hdr.inline_meta_len) / sizeof(SiftExtent);
					tail_add(rel, t, TAIL_SCOPE_CHUNK, ci, ext, n, movable_part(t, chunk));
					MemoryContextSwitchTo(t->scan);
					MemoryContextDelete(tmp);
				}
				MemoryContextSwitchTo(old);
			}
			MemoryContextReset(t->scan);
		}
	}
	if (refs != NULL)
		pfree(refs);
}

/* The holders of one window of the directory from key, which is left at the key after it (0 past the last partition), or of the whole directory when key is NULL */
Tail
sift_tail_collect(Relation rel, const SiftColMetaPageData *meta, BlockNumber slab_lo, uint8 *key)
{
	Tail		t = {.cx = CurrentMemoryContext,.scan = sift_mem_allocset_create(CurrentMemoryContext, "sift tail holder"),
		.high_water = meta->high_water,.slab_lo = slab_lo};
	uint8		from[SIFT_BOUND_BYTES] = {0};
	const bool	window = key != NULL;
	const int	max_lists = window ? SIFT_TAIL_MOVE_HOLDERS : INT_MAX;
	int			left = window ? SIFT_TAIL_LIST_PAGES : INT_MAX;
	int			holders = window ? SIFT_TAIL_MOVE_HOLDERS : INT_MAX;
	int			cap = SIFT_TAIL_MOVE_HOLDERS;
	bool		all_lists = true;

	key = window ? key : from;
	const bool	first = key[0] == 0;

	t.lists = palloc0_array(TailList, cap);
	t.slab_pins = t.slab_lo < t.high_water && sift_fsm_meta_short_below(rel, t.slab_lo, false) > 0;
	do
	{
		SiftManifestRead leaf = sift_manifest_read_leaf_from(rel, key);
		bool		full = false;

		for (int i = 0; i < leaf.n && t.nlists < max_lists && left > 0; i++)
		{
			const SiftPartitionEntry *e = &leaf.entries[i];
			TailList   *list;

			if (t.nlists > 0 && e->nparts > holders)
			{
				full = true;
				break;
			}
			if (t.nlists == cap)
			{
				t.lists = repalloc0_array(t.lists, TailList, cap, cap * 2);
				cap *= 2;
			}
			list = &t.lists[t.nlists];
			list->parts = sift_manifest_read_parts_bounded(rel, e, &list->nparts, &left, &list->highest);
			if (list->parts == NULL)
			{
				all_lists = false;
				if (t.nlists > 0)
				{
					full = true;
					break;
				}
				(void) sift_f2_maint_request(rel, SIFT_MK_COMPACT_PART, e->part_id, e->key_lo);
			}
			list->entry = *e;
			list->path_hi = i == 0 ? leaf.path_hi : 0;
			t.nlists++;
			holders -= Min(holders, list->nparts);
			memcpy(key, e->key_hi, SIFT_BOUND_BYTES);
			for (int p = 0; p < list->nparts; p++)
				add_part(rel, &t, &list->entry, &list->parts[p]);
		}
		pfree(leaf.entries);
		if (full)
			break;
	} while (key[0] != 0 && t.nlists < max_lists && left > 0);
	t.complete = first && key[0] == 0 && all_lists;
	if (first && meta->nscopes > 0)
		add_scopes(rel, &t, meta);
	MemoryContextDelete(t.scan);
	return t;
}
