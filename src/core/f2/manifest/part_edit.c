/*
 * core/f2/manifest/part_edit.c - the checks and edits of the parts of one partition that a commit applies (core/f2/manifest/manifest.c), and the read of the live entry of a partition.
 */
#include "core/host.h"

#include "storage/lmgr.h"

#include "col/f2/part/format.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/manifest/int.h"
#include "core/part_lock.h"
#include "core/waits.h"

#define SIFT_PART_LOCK_RETRIES	10000

void
sift_manifest_find_key(Relation rel, const uint8 *key, SiftPartitionEntry *out)
{
	SiftPartitionEntry *inl;
	int			ninl;
	SiftColMetaPageData meta = sift_col_meta_read_inline(rel, &inl, &ninl);

	if (inl == NULL)
		sift_mf_find_key_at(rel, &meta, key, out);
	else
	{
		*out = inl[key == NULL ? 0 : sift_mf_leaf_search(inl, ninl, key)];
		pfree(inl);
	}
}

bool
sift_manifest_find_entry(Relation rel, uint64 part_id, const uint8 *key_lo, SiftPartitionEntry *out)
{
	sift_manifest_find_key(rel, key_lo, out);
	return out->part_id == part_id;
}

void
sift_manifest_lock_part(Relation rel, uint64 *part_id, const uint8 **key_lo, SiftPartitionEntry *entry)
{
	uint8		key[SIFT_BOUND_BYTES];

	memcpy(key, *key_lo, sizeof(key));
	for (int tries = 0;; tries++)
	{
		CHECK_FOR_INTERRUPTS();
		LockPage(rel, SIFT_PART_LOCK_BLKNO(*part_id), ExclusiveLock);
		sift_manifest_find_key(rel, key, entry);
		if (entry->part_id == *part_id && bound_cmp(entry->key_lo, key) == 0)
		{
			*key_lo = entry->key_lo;
			return;
		}
		UnlockPage(rel, SIFT_PART_LOCK_BLKNO(*part_id), ExclusiveLock);
		*part_id = entry->part_id;
		memcpy(key, entry->key_lo, sizeof(key));
		if (tries + 1 >= SIFT_PART_LOCK_RETRIES)
			ereport(ERROR, (errcode(ERRCODE_LOCK_NOT_AVAILABLE),
							errmsg("sift index \"%s\": could not lock partition after %d split/merge retries",
								   RelationGetRelationName(rel), tries + 1),
							errhint("Concurrent splits or merges contended with the partition lock; retry the statement.")));
		if (tries >= 8)
			sift_wait(SIFT_WAIT_NAP, Min(tries - 7, 10));
	}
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
sift_mf_drop_parts(Relation rel, SiftPartDesc *parts, int n, const SiftManifestEdit *e, uint64 **expire, int *nexpire)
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
sift_mf_apply_updates(Relation rel, const SiftPartitionEntry *ent, SiftPartDesc *parts, const SiftGenMap *map, const SiftManifestEdit *e)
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

/* The counters, directories, flags, tier and key of the metapage after the commit of the change */
void
sift_mf_stamp_change(SiftColMetaPageData *m, const Change *ch)
{
	m->npartitions += ch->d_partitions;
	m->total_rows += ch->d_rows;
	m->total_dead += ch->d_dead;
	m->total_bytes += ch->d_bytes;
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
	mf_stamp_key(m, ch);
}
