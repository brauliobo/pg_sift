/*
 * core/f2/manifest/part_edit.c - the checks and edits of the parts of one partition that a commit applies (core/f2/manifest/manifest.c), and the read of the live entry of a partition.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "storage/lmgr.h"

#include "col/f2/part/format.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/manifest/int.h"
#include "core/part_lock.h"

SiftRouteStats sift_route_stats;

static uint64
find_key_ver(Relation rel, const uint8 *key, SiftPartitionEntry *out, SiftRouteStats *stats)
{
	SiftStructRead read;
	uint64 volatile ver = 0;

	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		SiftStructRead pin;
		SiftColMetaPageData meta;
		int			pages = 0;

		sift_struct_read_lock(rel, &pin);
		Page page = BufferGetPage(pin.meta);

		meta = *SIFT_COL_META(page);
		if (meta.inline_len != 0)
		{
			const SiftPartitionEntry *inl = sift_col_meta_inline(page);

			*out = inl[key == NULL ? 0 : sift_mf_leaf_search(inl, meta.npartitions, key)];
		}
		sift_struct_read_end(&pin);
		if (meta.inline_len == 0)
			pages = sift_mf_find_key_at(rel, &meta, key, out);
		ver = meta.manifest_version;
		if (stats != NULL)
		{
			stats->entries++;
			stats->descents++;
			stats->pages += pages;
		}
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return ver;
}

uint64
sift_manifest_find_key_ver(Relation rel, const uint8 *key, SiftPartitionEntry *out)
{
	return find_key_ver(rel, key, out, NULL);
}

bool
sift_manifest_contains(const uint8 *lo, const uint8 *hi, const uint8 *key)
{
	return bound_cmp(lo, key) <= 0 && (bound_inf(hi) || bound_cmp(key, hi) < 0);
}

const SiftPartitionEntry *
sift_manifest_route(Relation rel, SiftManifestRoute *route, const uint8 *key)
{
	SiftPartitionEntry *e = &route->entry;

	if (e->part_id != 0)
	{
		if (sift_manifest_contains(e->key_lo, e->key_hi, key))
			return e;
		sift_route_stats.misses++;
	}
	route->version = find_key_ver(rel, key, e, &sift_route_stats);
	return e;
}

bool
sift_manifest_route_check(Relation rel, uint64 part_id, const uint8 *lo, const uint8 *hi, SiftPartitionEntry *out)
{
	find_key_ver(rel, lo, out, &sift_route_stats);
	sift_route_stats.checks++;
	if (out->part_id == part_id && bound_cmp(out->key_lo, lo) == 0 &&
		(hi == NULL ? bound_inf(out->key_hi) : bound_cmp(out->key_hi, hi) == 0))
		return true;
	sift_route_stats.moved++;
	return false;
}

void
sift_manifest_find_key(Relation rel, const uint8 *key, SiftPartitionEntry *out)
{
	(void) sift_manifest_find_key_ver(rel, key, out);
}

bool
sift_manifest_find_entry(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *out)
{
	sift_manifest_find_key(rel, key_lo, out);
	return out->part_id == part_id;
}

bool
sift_manifest_find_entry_ver(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *out, uint64 *ver_out)
{
	uint64		ver = sift_manifest_find_key_ver(rel, key_lo, out);

	if (ver_out != NULL)
		*ver_out = ver;
	return out->part_id == part_id;
}

bool
sift_manifest_entry_current(Relation rel, const SiftPartitionEntry *entry, uint64 version, uint64 *ver_out)
{
	SiftPartitionEntry now;
	uint64		cur;

	if (version != 0 && sift_col_meta_read(rel).manifest_version == version)
	{
		if (ver_out != NULL)
			*ver_out = version;
		return true;
	}
	if (entry == NULL)
		return false;
	if (!sift_manifest_find_entry_ver(rel, entry->part_id, entry->key_lo, &now, &cur) ||
		!sift_manifest_entry_unchanged(entry, &now))
		return false;
	if (ver_out != NULL)
		*ver_out = cur;
	return true;
}

void
sift_manifest_lock_part(Relation rel, uint64 *part_id, const uint8 **key_lo, SiftPartitionEntry *entry)
{
	uint8		key[SIFT_BOUND_BYTES];
	bool volatile pinned = false;
	bool volatile locked = false;

	memcpy(key, *key_lo, sizeof(key));
	PG_TRY();
	{
		sift_part_lock_acquire(rel, *part_id, SIFT_PART_CHANGE, ExclusiveLock, false);
		locked = true;
		sift_manifest_find_key(rel, key, entry);
		if (entry->part_id != *part_id)
		{
			/* Split pins precede partition locks. Re-read the contents after waiting for the new owner. */
			sift_part_lock_release(rel, *part_id, SIFT_PART_CHANGE, ExclusiveLock);
			locked = false;
			LockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ShareLock);
			pinned = true;
			sift_manifest_find_key(rel, key, entry);
			*part_id = entry->part_id;
			sift_part_lock_acquire(rel, *part_id, SIFT_PART_CHANGE, ExclusiveLock, false);
			locked = true;
			sift_manifest_find_key(rel, key, entry);
			UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ShareLock);
		}
	}
	PG_CATCH();
	{
		if (locked)
			sift_part_lock_release(rel, *part_id, SIFT_PART_CHANGE, ExclusiveLock);
		if (pinned)
			UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ShareLock);
		PG_RE_THROW();
	}
	PG_END_TRY();
	*key_lo = entry->key_lo;
}

/* An update replaces a descriptor as the caller prepared it: it must have been prepared from the descriptor the manifest holds now, or the blocks it frees were freed already */
static void
check_expected(Relation rel, const SiftPartDesc *now, const SiftPartDesc *expect)
{
	SIFT_INVARIANT(now->header_blk == expect->header_blk && now->dv_blk == expect->dv_blk && now->dv_gen == expect->dv_gen && now->col_delta_blk == expect->col_delta_blk,
				   "index \"%s\": the update of part %llu was prepared from a descriptor that is not the manifest's (header %u, expected %u; deletion vector %u, expected %u)",
				   RelationGetRelationName(rel), (unsigned long long) now->part_gen, now->header_blk, expect->header_blk, now->dv_blk, expect->dv_blk);
}

/*
 * The parts of the edit's drop list leave parts[0..n): each is looked up by its generation in a map made once, marked, and the array is closed over them in one pass; returns the parts left. The
 * generations among them that are in object storage are *expire (NULL when none), their refs stay, waiting for the deletion of their objects
 */
int
sift_mf_drop_parts(Relation rel, Change *ch, SiftPartDesc *parts, int n, const SiftManifestEdit *e, uint64 **expire, int *nexpire)
{
	SiftGenMap	map;
	bool	   *gone;
	int			kept = 0;

	*expire = NULL;
	*nexpire = 0;
	if (e->ndrop == 0)
		return n;
	sift_gen_map_init(&map, parts, n, 0);
	/* check-memory: allow a flag for each part of one partition */
	gone = palloc0(Max(n, 1) * sizeof(bool));
	for (int i = 0; i < e->ndrop; i++)
	{
		int			at = sift_gen_map_find(&map, e->drop_gens[i]);

		if (at < 0 || gone[at])
			ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("sift index \"%s\": partition %llu has no part of generation %llu", RelationGetRelationName(rel),
																   (unsigned long long) e->part_id, (unsigned long long) e->drop_gens[i])));
		sift_mf_owner_change(ch, &parts[at], NULL);
		gone[at] = true;
		if (parts[at].ext_flags & SIFT_PART_EXT_REMOTE)
		{
			*expire = *expire ? *expire : palloc(e->ndrop * sizeof(uint64));
			(*expire)[(*nexpire)++] = e->drop_gens[i];
		}
	}
	for (int i = 0; i < n; i++)
		if (!gone[i])
			parts[kept++] = parts[i];
	sift_gen_map_free(&map);
	pfree(gone);
	return kept;
}

void
sift_mf_apply_updates(Relation rel, Change *ch, const SiftPartitionEntry *ent, SiftPartDesc *parts, const SiftGenMap *map, const SiftManifestEdit *e)
{
	for (int i = 0; i < e->nupdate; i++)
	{
		int			at = sift_gen_map_find(map, e->update_parts[i].part_gen);

		if (at < 0)
			ereport(ERROR, (errcode(ERRCODE_NO_DATA_FOUND), errmsg("sift index \"%s\": partition %llu has no part of generation %llu to update", RelationGetRelationName(rel),
																   (unsigned long long) e->part_id, (unsigned long long) e->update_parts[i].part_gen)));
		sift_mf_check_added(rel, ent, &e->update_parts[i]);
		if (e->expect_parts != NULL)
			check_expected(rel, &parts[at], &e->expect_parts[i]);
		{
			SiftPartDesc prev = parts[at];
			SiftPartDesc upd = e->update_parts[i];

			if (!(upd.section_flags & SIFT_PART_DESC_EXACT_MASK) && (prev.section_flags & SIFT_PART_DESC_EXACT_MASK))
			{
				upd.section_flags |= SIFT_PART_DESC_EXACT_MASK;
				upd.variant_exact_mask = prev.variant_exact_mask;
			}
			if (!(upd.section_flags & SIFT_PART_DESC_MEMBER_BLOOM) && (prev.section_flags & SIFT_PART_DESC_MEMBER_BLOOM))
			{
				upd.section_flags |= SIFT_PART_DESC_MEMBER_BLOOM;
				upd.member_min = prev.member_min;
				upd.member_max = prev.member_max;
				memcpy(upd.member_bloom, prev.member_bloom, sizeof(upd.member_bloom));
			}
			sift_mf_owner_change(ch, &prev, &upd);
			parts[at] = upd;
		}
	}
}

/* Every edit of a sift_table that adds parts names their key */
void
sift_mf_note_key(Relation rel, Change *ch, const SiftManifestEdit *e)
{
	if (e->nadd == 0)
		return;
	SIFT_INVARIANT(e->key_sig != 0 || rel->rd_rel->relkind == RELKIND_INDEX, "sift_table \"%s\": an edit adds parts in no key", RelationGetRelationName(rel));
	sift_mf_note_key_sig(ch, e->key_sig);
}

void
sift_mf_note_key_sig(Change *ch, uint32 sig)
{
	if (sig == 0)
		return;
	ch->key_mixed |= ch->key_sig != 0 && sig != ch->key_sig;
	ch->key_sig = sig;
}

void
sift_mf_note_list(Change *ch, uint64 least_gen)
{
	ch->key_least_gen = ch->key_lists++ == 0 ? least_gen : Min(ch->key_least_gen, least_gen);
}

uint64
sift_mf_least_gen(const SiftPartDesc *parts, int n)
{
	uint64		least = PG_UINT64_MAX;

	for (int i = 0; i < n; i++)
		least = Min(least, parts[i].part_gen);
	return least;
}

static bool
key_moves(const SiftColMetaPageData *m, const Change *ch)
{
	return ch->key_sig != 0 && (m->active_key_order_hash != ch->key_sig || ch->key_mixed);
}

/*
 * The generation a commit that moves the key starts it at, taken once the manifest is read and before Block 0 is locked: the generations are handed out in order, so every part of a commit
 * before it has a smaller one (a commit that comes in between moves the version, and the publish is done again)
 */
void
sift_mf_key_cut(Relation rel, const SiftColMetaPageData *read, Change *ch)
{
	if (key_moves(read, ch) && (read->active_key_order_hash != 0 || ch->key_mixed))
		ch->key_cut = sift_manifest_new_gen(rel, 1);
}

/*
 * A commit that adds parts of another key than the metapage names makes it that key's from its cut on (a first commit says the parts before it are in its key). A commit that writes again
 * the list of every partition, when each part it lists is of the cut or above, says every part is in the key.
 */
static void
mf_stamp_key(SiftColMetaPageData *m, const Change *ch)
{
	if (key_moves(m, ch))
	{
		SIFT_INVARIANT(ch->key_cut != 0 || (m->active_key_order_hash == 0 && !ch->key_mixed), "the commit moves the key of the parts without a cut");
		m->key_order_change_gen = ch->key_cut;
		m->active_key_order_hash = ch->key_sig;
	}
	else if (m->key_order_change_gen != 0 && ch->key_lists == (int) m->npartitions && ch->key_least_gen >= m->key_order_change_gen)
		m->key_order_change_gen = 0;
}

/* A leaf the change writes holds an entry with the L1 summary, which a library before SIFT_COMPAT_PART_L1_COUNT reads as a count of hot parts */
static bool
writes_l1_summary(const Change *ch)
{
	for (int i = 0; i < ch->nents; i++)
		if (sift_partentry_has_l1_count(&ch->ents[i]))
			return true;
	return false;
}

/* The counters, directories, flags, tier and key of the metapage after the commit of the change */
void
sift_mf_stamp_change(SiftColMetaPageData *m, const Change *ch)
{
	if (!(m->common.compat_flags & SIFT_COMPAT_PART_L1_COUNT) && writes_l1_summary(ch))
		m->common.compat_flags |= SIFT_COMPAT_PART_L1_COUNT;
	m->npartitions += ch->d_partitions;
	m->total_rows += ch->d_rows;
	m->total_dead += ch->d_dead;
	m->total_bytes += ch->d_bytes;
	if ((m->state_flags & SIFT_META_FLAG_L0_COUNT) != 0)
		m->total_l0 += ch->d_l0;
	if (ch->set_scopes)
		m->scope_dir_blk = ch->scope_dir_blk, m->nscopes = ch->nscopes, m->scope_dir_gen = ch->scope_dir_gen;
	m->common.compat_flags |= (ch->set_cd_dir ? (SIFT_COMPAT_COL_DELTA_DIR | (m->common.format_minor >= SIFT_F2_FMT_2_3 ? SIFT_F23_CDDIR_V2 : 0)) : 0) |
		(ch->set_part_tail ? SIFT_COMPAT_PART_TAIL : 0) |
		(ch->set_ptal_v2 && m->common.format_minor >= SIFT_F2_FMT_2_3 ? SIFT_F23_PTAL_V2 : 0) |
		(sift_meta_is_f21(&m->common) ? SIFT_F21_LOG_MANIFEST : 0);
	if (ch->set_tier)
		sift_mf_apply_tier(m, ch);
	m->oldest_active_xid = sift_mf_older_active(m->oldest_active_xid, ch->new_min_xid);
	mf_stamp_key(m, ch);
}

void
sift_mf_apply_tail_edit(Relation rel, Tree *t, Change *ch, BlkVec *created, SiftPartitionEntry *ent, const SiftManifestEdit *e)
{
	BlockNumber old_tail = sift_partentry_disk_tail_blk(ent);
	SiftPartTailView v;
	bool		need;
	BlockNumber new_tail = InvalidBlockNumber;

	for (int i = 0; i < e->nstruct_release; i++)
		sift_mf_blk_add(&ch->struct_release, e->struct_release[i]);
	if (!(e->set_l0_slab || e->set_l0_bounds || e->set_pend_del || e->set_col_delta || (e->relist && old_tail != InvalidBlockNumber)))
		return;
	sift_part_tail_read(rel, ent, &v);
	if (e->set_l0_slab)
	{
		v.l0_head = e->new_l0_slab_blk;
		v.l0_pages = e->new_l0_pages;
		v.l0_rows = e->new_l0_rows;
		if (v.l0_head == InvalidBlockNumber)
			memset(&v.l0_bounds, 0, sizeof(v.l0_bounds));
	}
	if (e->set_l0_bounds && v.l0_head != InvalidBlockNumber)
		v.l0_bounds = e->new_l0_bounds;
	if (e->set_pend_del)
	{
		v.pd_head = e->new_pend_del_blk;
		v.pd_pages = e->new_pend_del_pages;
		v.pd_recs = e->new_pend_del_recs;
	}
	if (e->set_col_delta)
	{
		if (!sift_col_delta_anchor_sane(&e->new_col_delta))
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE),
							errmsg("sift index \"%s\": the column delta anchor of partition %llu is not valid",
								   RelationGetRelationName(rel), (unsigned long long) e->part_id)));
		v.col_delta = e->new_col_delta;
		v.has_col_delta = sift_col_delta_anchor_has_chain(&v.col_delta);
		ch->new_min_xid = sift_mf_older_active(ch->new_min_xid, v.col_delta.min_xid);
		if ((v.col_delta.flags & SIFT_CDLA_INDEXED_DIR) != 0 &&
			(!(t->meta.common.compat_flags & SIFT_COMPAT_COL_DELTA_DIR) ||
			 (t->meta.common.format_minor >= SIFT_F2_FMT_2_3 && !(t->meta.common.compat_flags & SIFT_F23_CDDIR_V2))))
			ch->set_cd_dir = true;
	}
	if (v.has_col_delta && ent->nparts == 0)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						errmsg("sift index \"%s\": partition %llu would keep a column delta chain and have no part",
							   RelationGetRelationName(rel), (unsigned long long) e->part_id),
						errhint("The edit that drops the last part of a partition clears its chain.")));
	need = v.l0_head != InvalidBlockNumber || v.pd_head != InvalidBlockNumber || v.has_col_delta;
	if (need)
	{
		PGAlignedBlock img;
		uint64		tail_gen = sift_manifest_new_gen(rel, 1);

		new_tail = sift_mf_new_page_blk(rel, created);
		v.tail_seq++;
		v.tail_ver = t->meta.common.format_minor >= SIFT_F2_FMT_2_3 ? SIFT_PART_TAIL_VER : SIFT_PART_TAIL_VER_LEGACY;
		sift_part_tail_format_image(img.data, tail_gen, (uint32) ent->part_id, &v);
		sift_mf_write_image(rel, new_tail, img.data);
	}
	sift_partentry_encode_tail(ent, new_tail);
	if (v.has_col_delta)
		ent->flags |= SIFT_PARTENTRY_HAS_COL_DELTA;
	else
		ent->flags &= ~SIFT_PARTENTRY_HAS_COL_DELTA;
	if (old_tail != InvalidBlockNumber)
		sift_mf_blk_add(&ch->struct_release, old_tail);
	if (need || old_tail != InvalidBlockNumber)
		sift_mf_note_tail_bump(ch, ent->part_id);
	if (!(t->meta.common.compat_flags & SIFT_COMPAT_PART_TAIL))
		ch->set_part_tail = true;
	if (need && t->meta.common.format_minor >= SIFT_F2_FMT_2_3 && !(t->meta.common.compat_flags & SIFT_F23_PTAL_V2))
		ch->set_ptal_v2 = true;
}

/* The list of a partition is written for the parts the edit changes; a commit that only moves a buffer of the entry (its slab of rows, its chain of pending deletes) keeps the list, which no commit rewrites in place */
static bool
edits_parts(const SiftPartitionEntry *ent, const SiftManifestEdit *e)
{
	return e->relist || e->ndrop > 0 || e->nadd > 0 || e->nupdate > 0 || (!sift_partentry_is_tail_backed(ent) && e->set_col_delta);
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
	sift_phase_visit(sift_resource_id(core_manifest_publish, edit_parts_visits, count));
	SiftGenMap	map;
	bool		f21 = sift_meta_is_f21(&t->meta.common);
	bool		has_new_anchor = !sift_partentry_is_tail_backed(ent) &&
		(e->set_col_delta ? sift_col_delta_anchor_has_chain(&e->new_col_delta) : (ent->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0);

	for (int i = 0; i < e->nadd; i++)
		SIFT_INVARIANT(!(e->add_parts[i].flags & SIFT_PART_FLAG_PACKED_SLOT), "a packed descriptor must replace an existing generation");

	/* Format 2.1 O(1) ADD-only fast path: peek head page only once the partlist exceeds one page */
	if (f21 && sift_partentry_has_l1_count(ent) && !e->relist && e->ndrop == 0 && e->nupdate == 0 && e->nadd > 0 &&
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
	ep->n = sift_mf_drop_parts(rel, ch, ep->parts, ep->n, e, &ep->expire, &ep->nexpire);
	sift_gen_map_init(&map, ep->parts, ep->n, e->nadd);
	sift_mf_apply_updates(rel, ch, ent, ep->parts, &map, e);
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

	if (!sift_partentry_is_tail_backed(ent) && e->set_col_delta)
	{
		ep->anchor = e->new_col_delta;
		if (!sift_col_delta_anchor_sane(&ep->anchor))
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE), errmsg("sift index \"%s\": the column delta anchor of partition %llu is not valid", RelationGetRelationName(rel),
																			(unsigned long long) e->part_id)));
		ch->new_min_xid = sift_mf_older_active(ch->new_min_xid, ep->anchor.min_xid);
		ch->set_cd_dir = (ep->anchor.flags & SIFT_CDLA_INDEXED_DIR) != 0;
	}
	has_anchor = !sift_partentry_is_tail_backed(ent) && sift_col_delta_anchor_has_chain(&ep->anchor);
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
	if (!sift_partentry_is_tail_backed(ent))
	{
		if (has_anchor)
			ent->flags |= SIFT_PARTENTRY_HAS_COL_DELTA;
		else
			ent->flags &= ~SIFT_PARTENTRY_HAS_COL_DELTA;
	}
	ent->manifest_gen = sift_manifest_new_gen(rel, 1);
	use_delta = sift_meta_is_f21(&t->meta.common) && !e->relist && ep->n > (int) SIFT_PARTLIST_CAP &&
		prev_blk != InvalidBlockNumber && ep->prev_depth + 1 < SIFT_PARTLIST_DELTA_MAX_DEPTH &&
		sift_mf_delta_fits(e->ndrop, e->nadd, e->nupdate, has_anchor);
	if (use_delta)
		ent->manifest_blk = sift_mf_write_delta(rel, ent->part_id, ent->manifest_gen, prev_blk, prev_gen, (uint16) (ep->prev_depth + 1),
												e->drop_gens, e->ndrop, e->add_parts, e->nadd,
												ep->merged_updates, e->nupdate, created, has_anchor ? &ep->anchor : NULL);
	else
	{
		for (int i = 0; i < ep->old_blks.n; i++)
			sift_mf_blk_add(&ch->old, ep->old_blks.v[i]);
		ent->manifest_blk = sift_mf_write_partlist(rel, ent->part_id, ent->manifest_gen, ep->parts, ep->n, created, has_anchor ? &ep->anchor : NULL);
	}
}

void
sift_mf_apply_edit(Relation rel, Tree *t, Change *ch, BlkVec *created, const SiftManifestEdit *e)
{
	SiftPartitionEntry before, *ent;
	EditedParts ep = {0};
	bool		relist;

	ent = &ch->ents[sift_mf_find_entry_idx(ch, e->part_id, e->key_lo)];
	before = *ent;
	relist = edits_parts(ent, e);
	if (relist)
		edit_parts(rel, t, ch, ent, e, &ep);
	if (e->nupdate_scopes > 0 || e->relist_scopes)
		sift_mf_build_scopes(rel, t, ch, e, created);
	sift_mf_build_tier(rel, t, ch, e, ep.expire, ep.nexpire, created);
	if (relist)
		write_edited_parts(rel, t, ch, created, ent, e, &ep);
	if (sift_partentry_is_tail_backed(ent))
		sift_mf_apply_tail_edit(rel, t, ch, created, ent, e);
	else
	{
		if (e->set_l0_slab)
			ent->l0_slab_blk = e->new_l0_slab_blk;
		if (e->set_pend_del)
			ent->pend_del_blk = e->new_pend_del_blk;
		for (int i = 0; i < e->nstruct_release; i++)
			sift_mf_blk_add(&ch->struct_release, e->struct_release[i]);
	}
	sift_mf_refresh_hot_active(ent);
	sift_mf_account(ch, &before, ent);
}
