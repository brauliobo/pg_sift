#include "core/host.h"
#include "core/bounds.h"

#include "col/f2/compact/transform_log.h"
#include "col/f2/del/delvec_delta.h"
#include "col/f2/key_sig.h"
#include "col/f2/part/format.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/store/store.h"
#include "col/f2/tail_int.h"
#include "col/f2/vacuum/run.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/manifest/batch.h"
#include "core/f2/manifest/source.h"
#include "core/horizon.h"
#include "core/memtrack.h"
#include "core/shm/struct_epoch.h"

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
	sift_tail_sample(t);
}

/* A part with a stream of its own in blocks can have the pieces of it moved: where its header and extent list lie, and its deletion vector, hold the file at the end they reach. A part with no stream (all of it in its header) has a header to move and no pieces */
static SiftTailPart
movable_part(const Tail *t, const SiftPart *p)
{
	SiftTailPart m = {0};

	if (p == NULL || p->is_packed)
		return m;
	if (!t->resume)
	{
		m.stream = p->extents;
		m.nstream = (int) p->hdr.total_extents;
	}
	m.meta_hi = holder_hi(t, p->header_blk, 1);
	for (int i = 0; i < p->nextlist_pages; i++)
		m.meta_hi = Max(m.meta_hi, holder_hi(t, p->extlist_pages[i], 1));
	return m;
}

static bool
admit_holder(Tail *t, const SiftPart *part, uint64 extra)
{
	TailResume *r = t->resume;
	uint64		pages = 1 + (part ? part->nextlist_pages : 0) + extra;

	if (!r)
		return true;
	if (t->n == r->limit || r->blocks + pages > SIFT_TAIL_MOVE_BLOCKS)
	{
		r->incomplete = !t->n;
		return false;
	}
	r->blocks += pages;
	return true;
}

static bool
add_part(Relation rel, Tail *t, const SiftPartitionEntry *e, const SiftPartDesc *d)
{
	MemoryContext old = MemoryContextSwitchTo(t->scan);
	bool		remote = (d->ext_flags & SIFT_PART_EXT_REMOTE) != 0;
	bool		packed = (d->flags & SIFT_PART_FLAG_PACKED_SLOT) != 0;
	int			n = 0;
	SiftPart   *p = remote || (t->resume && packed) ? NULL : sift_part_open_desc(rel, d, (uint32) e->part_id);
	SiftExtent *ext = t->resume ? NULL : remote ? palloc(sizeof(SiftExtent)) : sift_part_blocks(p, &n);
	SiftTailPart m = movable_part(t, p);

	if (!t->resume && d->dv_blk != InvalidBlockNumber)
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
	if (!admit_holder(t, p, 0))
		return false;
	tail_add(rel, t, TAIL_PART, (TailItem) {.entry = e,.packed = packed,.level = d->level,.gen = d->part_gen}, ext, n, m);
	MemoryContextReset(t->scan);
	return true;
}

static void
add_scopes(Relation rel, Tail *t, const SiftColMetaPageData *meta)
{
	TailResume *r = t->resume;
	int			nrefs;
	SiftManifestScopeRef *refs = sift_manifest_read_scopes(rel, meta, &nrefs);

	for (int i = r ? r->scope : 0; i < nrefs; i++)
	{
		if (r)
		{
			r->scope = i;
			if (t->n >= r->limit)
				break;
			r->scope++;
		}
		if (!(refs[i].flags & (r ? SIFT_SCOPEREF_HELD : SIFT_SCOPEREF_LIVE)) || refs[i].header_blk == InvalidBlockNumber)
			continue;
		{
			int			n = 0;
			MemoryContext old = MemoryContextSwitchTo(t->scan);
			SiftPart   *part = sift_part_open(rel, refs[i].header_blk, refs[i].meta_gen, 0);
			SiftExtent *ext = r ? NULL : sift_part_blocks(part, &n);
			const SiftSecDirEntry *root = sift_part_section(part, SEC_SCOPE_ROOT);
			TailItem	item = {.scope_ord = refs[i].scope_ord,.gen = refs[i].meta_gen,.scope_header = refs[i].header_blk,
				.inline_extents = (SIFT_PAGE_PAYLOAD - part->hdr.extents_off - part->hdr.inline_meta_len) / sizeof(SiftExtent)};

			MemoryContextSwitchTo(old);
			if (!r || !r->chunk)
			{
				if (!admit_holder(t, part, 0))
				{
					r->scope = i;
					break;
				}
				tail_add(rel, t, TAIL_SCOPE, item, ext, n, movable_part(t, part));
			}
			if (refs[i].flags & SIFT_SCOPEREF_LINEAGE)
			{
				if (!r && sift_part_section(part, SEC_TRANSFORM_EVENT) != NULL)
				{
					uint64		len = 0;
					void	   *raw = NULL;
					SiftTransformRootView rv;

					MemoryContextSwitchTo(t->scan);
					if (sift_transform_root_cache_lookup_part(rel, part->header_blk, part->hdr.part_gen, &rv) ||
						((raw = sift_part_read_section(rel, part, SEC_TRANSFORM_EVENT, &len)) != NULL &&
						 sift_transform_parse_root_bytes(rel, part->hdr.part_gen, raw, len, &rv)))
					{
						for (uint32 j = 0; j < rv.dir_hdr.ndir; j++)
						{
							SiftPart   *ep = sift_part_open(rel, rv.dir[j].header_blk, rv.dir[j].event_gen, 0);
							TailItem	ci = item;

							ext = sift_part_blocks(ep, &n);
							ci.scope_ord = SIFT_SCOPE_LINEAGE_ORD;
							ci.scope_slot = j;
							ci.gen = rv.dir[j].event_gen;
							ci.scope_header = rv.dir[j].header_blk;
							ci.inline_extents = (SIFT_PAGE_PAYLOAD - ep->hdr.extents_off - ep->hdr.inline_meta_len) / sizeof(SiftExtent);
							tail_add(rel, t, TAIL_SCOPE_CHUNK, ci, ext, n, movable_part(t, ep));
						}
						sift_transform_root_free(&rv);
					}
					else if (raw != NULL)
						pfree(raw);
					MemoryContextSwitchTo(old);
				}
			}
			else if (root != NULL)
			{
				ScopeChunkExtent *chunks;
				uint32		count;

				MemoryContextSwitchTo(t->scan);
				(void) sift_scope_root_read(rel, part, root, &chunks, &count);
				for (uint32 j = 0; j < part->hdr.total_extents; j++)
					item.scope_root_blocks += part->extents[j].nblocks;
				for (uint32 j = r && r->chunk ? r->chunk - 1 : 0; j < count; j++)
				{
					SiftPart   *chunk;
					TailItem	ci = item;
					MemoryContext tmp;

					if (chunks[j].len == 0)
						continue;
					tmp = sift_mem_allocset_create(t->scan, "sift tail scope chunk");
					MemoryContextSwitchTo(tmp);
					chunk = r && t->n == r->limit ? NULL : sift_scope_extent_open(rel, &chunks[j]);
					if (!admit_holder(t, chunk, item.scope_root_blocks + 1 + part->nextlist_pages))
					{
						r->scope = i;
						r->chunk = j + 1;
						MemoryContextSwitchTo(old);
						pfree(refs);
						return;
					}
					ext = r ? NULL : sift_part_blocks(chunk, &n);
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
			if (r)
				r->chunk = 0;
			MemoryContextReset(t->scan);
		}
	}
	if (refs != NULL)
		pfree(refs);
}

/* One lookup for the survey, two to verify a move, the commit's head and chain,
 * and up to two walks and an anchor read to rewrite the list itself. */
static int
move_reads(int pages)
{
	return 3 * pages + 1;
}

static bool
needs_checkpoint(const SiftPartitionEntry *e, const TailList *list, int pages, BlockNumber cut)
{
	const int	checkpoint = (e->nparts + SIFT_PARTLIST_CAP - 1) / SIFT_PARTLIST_CAP;

	return pages > checkpoint && list->highest >= cut;
}

/* A packed slot swap checkpoints a single-page list at the same root switch. */
static bool
packed_swap(const TailList *list, BlockNumber cut)
{
	return list->entry.nparts == 1 && (list->parts[0].flags & SIFT_PART_FLAG_PACKED_SLOT) &&
		list->parts[0].header_blk >= cut;
}

static bool
admit_list(TailResume *r, TailList *list, int holders, int pages, BlockNumber cut, int *left, bool streamed)
{
	sift_phase_visit(sift_resource_id(col_tail_rehome, admit_list_visits, count));
	const int	n = streamed ? (int) list->entry.nparts : list->nparts;
	const int	avail = streamed ? list->nparts : n - r->offset;
	const BlockNumber tail = sift_partentry_disk_tail_blk(&list->entry);
	int			take = 0;

	r->prepared = 0;
	if (packed_swap(list, cut) && (!BlockNumberIsValid(tail) || tail < cut))
	{
		*left -= 2 * pages + 1;
		return *left >= 0;
	}
	if (list->highest >= cut || (BlockNumberIsValid(tail) && tail >= cut))
		*left -= 2 * pages + 1;
	while (take < Min(holders, avail) && move_reads(pages) <= *left)
	{
		*left -= move_reads(pages);
		take++;
		if (n > SIFT_PARTLIST_CAP)
			pages++;
	}
	if (!take && avail > 0 && holders == r->limit)
	{
		*left = 0;
		take = 1;
	}
	if (*left < 0 || (!take && n > r->offset))
		return false;
	if (!streamed)
		list->parts += r->offset;
	list->nparts = take;
	r->offset = r->offset + take < n ? r->offset + take : 0;
	return true;
}

static void
stream_partlist(Relation rel, const SiftPartitionEntry *e, int offset, int max_parts,
				TailList *list, int *pages_out)
{
	SiftSourceCursor cursor;
	SiftSourcePage page;
	int			cap = Min(max_parts, e->nparts > (uint32) offset ? (int) (e->nparts - (uint32) offset) : 0);
	SiftPartDesc *parts = cap > 0 ? palloc_array(SiftPartDesc, cap) : NULL;
	int			n = 0;
	BlockNumber highest = 0;
	uint64		reads = 0;

	sift_source_begin(&cursor, e);
	PG_TRY();
	{
		BlockNumber blk = cursor.next;

		while (sift_source_next(rel, e, &cursor, &page))
		{
			if (BlockNumberIsValid(blk))
				highest = Max(highest, blk);
			for (uint32 i = 0; i < page.n; i++)
			{
				uint32		ord = page.first + i;

				if ((int) ord < offset)
					continue;
				if (n < max_parts)
				{
					if (n == cap)
					{
						cap = Min(max_parts, Max(1, cap * 2));
						parts = parts == NULL ? palloc_array(SiftPartDesc, cap) : repalloc_array(parts, SiftPartDesc, cap);
					}
					parts[n++] = page.parts[i];
				}
			}
			blk = cursor.next != InvalidBlockNumber ? cursor.next :
				cursor.add > 0 ? cursor.deltas[cursor.add - 1].block : InvalidBlockNumber;
		}
		for (int i = 0; i < cursor.depth; i++)
			highest = Max(highest, cursor.deltas[i].block);
		reads = cursor.reads;
	}
	PG_FINALLY();
	{
		sift_source_close(&cursor);
	}
	PG_END_TRY();
	list->parts = parts;
	list->nparts = n;
	list->highest = highest;
	*pages_out = (int) reads;
}

/* The key names the next partition. A list split across locks retains its descriptor ordinal through header updates. */
Tail
sift_tail_collect(Relation rel, const SiftColMetaPageData *meta, BlockNumber slab_lo, uint8 *key, TailResume *r)
{
	sift_phase_visit(sift_resource_id(col_tail_rehome, tail_collect_visits, count));
	Tail		t = {.cx = CurrentMemoryContext,.scan = sift_mem_allocset_create(CurrentMemoryContext, "sift tail holder"),
		.high_water = meta->high_water,.slab_lo = slab_lo,.resume = r};
	const int	limit = r ? r->limit : SIFT_TAIL_MOVE_HOLDERS;
	int			left = SIFT_TAIL_LIST_PAGES;
	int			holders = limit;
	bool		all_lists = true;
	const bool	first = key[0] == 0;

	if (r)
		r->blocks = 0;
	t.lists = palloc0_array(TailList, limit);
	t.slab_pins = !r && t.slab_lo < t.high_water && sift_fsm_meta_short_below(rel, t.slab_lo, false) > 0;
	while (!r || !r->directory_done)
	{
		SiftManifestRead leaf = sift_manifest_read_leaf_from(rel, key);
		bool		full = false;

		for (int i = 0; i < leaf.n && t.nlists < limit && left > 0; i++)
		{
			const SiftPartitionEntry *e = &leaf.entries[i];
			TailList   *list = &t.lists[t.nlists];
			int			before = left;
			int			pages = 0;
			int			start = r ? r->offset : 0;
			bool		streamed = false;

			if (e->nparts == 0)
			{
				memcpy(key, e->key_hi, SIFT_BOUND_BYTES);
				continue;
			}
			if (t.nlists > 0 && e->nparts > holders)
			{
				full = true;
				break;
			}
			if (r)
			{
				stream_partlist(rel, e, start, holders, list, &pages);
				left -= Min(left, pages);
				streamed = true;
			}
			else
			{
				int			available = left;

				list->parts = sift_manifest_read_parts_bounded(rel, e, &list->nparts, &available, &list->highest);
				left = available;
				pages = before - left;
			}
			if (r && e->nparts > SIFT_PARTLIST_CAP && r->prepared != e->part_id &&
				needs_checkpoint(e, list, pages, slab_lo))
			{
				if (!t.nlists)
					r->checkpoint = *e;
				full = true;
				break;
			}
			if (!list->parts)
			{
				all_lists = false;
				if (t.nlists > 0)
				{
					full = true;
					break;
				}
				(void) sift_f2_maint_request(rel, SIFT_MK_COMPACT_PART, e->part_id, e->key_lo);
				if (r)
				{
					r->incomplete = true;
					full = true;
					break;
				}
			}
			list->entry = *e;
			list->path_hi = i == 0 ? leaf.path_hi : 0;
			if (r && !admit_list(r, list, holders, pages, slab_lo, &left, streamed))
			{
				r->incomplete = t.nlists == 0;
				full = true;
				break;
			}
			t.nlists++;
			holders -= Min(holders, list->nparts);
			for (int p = 0; p < list->nparts; p++)
				if (!add_part(rel, &t, &list->entry, &list->parts[p]))
				{
					r->offset = start + p;
					list->nparts = p;
					if (p == 0)
						t.nlists--;
					full = true;
					break;
				}
			if (full || (r && r->offset))
			{
				full = true;
				break;
			}
			memcpy(key, e->key_hi, SIFT_BOUND_BYTES);
		}
		pfree(leaf.entries);
		if (full)
			break;
		if (key[0] == 0)
		{
			if (r)
				r->directory_done = true;
			break;
		}
		if (t.nlists == limit || left <= 0)
			break;
	}
	t.complete = first && key[0] == 0 && all_lists;
	if ((r ? r->directory_done : first) && meta->nscopes > 0)
		add_scopes(rel, &t, meta);
	sift_tail_sample(&t);
	MemoryContextDelete(t.scan);
	return t;
}

bool
sift_tail_relist(Relation rel, const SiftPartitionEntry *e, uint64 version)
{
	sift_phase_visit(sift_resource_id(col_tail_rehome, tail_relist_visits, count));
	SiftManifestBatch *volatile batch = NULL;
	volatile bool committed = false;
	SiftPartitionEntry now;
	uint64		current;
	volatile bool epoch = false;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		/* Batch allocation and publication take the metapage exclusively. Without shared epochs the vacuum horizon fences retirement. */
		epoch = sift_struct_epoch_enter(rel);
		if (sift_manifest_find_entry_ver(rel, e->part_id, e->key_lo, &now, &current) && current == version)
		{
			SiftSourceCursor cursor;
			SiftSourcePage page;
			uint32		sig = sift_f2_spec_key_sig(&sift_f2_store_open(rel)->spec);

			batch = sift_manifest_batch_begin(rel, &now, version, sig);
			sift_source_begin(&cursor, &now);
			while (sift_source_next(rel, &now, &cursor, &page))
				for (uint32 i = 0; i < page.n; i++)
					sift_manifest_batch_put(batch, &page.parts[i]);
			sift_source_close(&cursor);
			(void) sift_manifest_batch_publish(batch, &committed);
		}
	}
	PG_FINALLY();
	{
		if (epoch)
			sift_struct_epoch_leave(rel);
		if (batch)
			sift_manifest_batch_end(batch);
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	return committed;
}

bool
sift_tail_rehome_manifest(Relation rel, BlockNumber lo, const Tail *t)
{
	sift_phase_visit(sift_resource_id(col_tail_rehome, tail_rehome_manifest_visits, count));
	bool		relist_reserved = false;

	for (int i = 0; i < t->nlists; i++)
	{
		const TailList *list = &t->lists[i];
		const SiftPartitionEntry *e = &list->entry;
		BlockNumber tail = sift_partentry_disk_tail_blk(e);
		bool		move_tail = BlockNumberIsValid(tail) && tail >= lo;
		bool		relist = list->highest >= lo || move_tail;

		if (!move_tail && packed_swap(list, lo))
			continue;
		if (relist || list->path_hi >= lo)
		{
			if (relist && !move_tail)
			{
				if (!relist_reserved)
				{
					uint32		pages = sift_fsm_meta_used_from(rel, lo) + SIFT_FSM_REHOME_SLACK;

					(void) sift_fsm_move_meta_below(rel, lo, pages);
					relist_reserved = true;
				}
				if (!sift_tail_relist(rel, e, sift_col_meta_read(rel).manifest_version))
					return false;
			}
			else
				(void) sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = e->part_id,.key_lo = e->key_lo,.relist = relist});
			(void) sift_fsm_reclaim_exclusive(rel, true);
		}
	}
	if (t->nlists && t->resume->directory_done && sift_manifest_scopedir_from(rel, lo))
	{
		const SiftPartitionEntry *e = &t->lists[0].entry;

		(void) sift_manifest_commit(rel, &(SiftManifestEdit) {.part_id = e->part_id,.key_lo = e->key_lo,.relist_scopes = true});
		(void) sift_fsm_reclaim_exclusive(rel, true);
	}
	return true;
}
