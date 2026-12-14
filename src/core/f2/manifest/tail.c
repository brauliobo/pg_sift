/*
 * core/f2/manifest/tail.c - PartTail page I/O, paired snapshot hydration, and in-place updates.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "access/xact.h"
#include "access/xlog.h"
#include "storage/bufmgr.h"
#include "utils/memutils.h"

#include "col/f2/cache.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/tail.h"
#include "core/f2/manifest/walk.h"
#include "core/page_io.h"
#include "core/part_lock.h"
#include "core/shm/dsmreg.h"
#include "core/shm/manifest.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/col_delta/dir_cov.h"

#define PT(p)	((const SiftPartTailPageData *) SiftPageGetData(p))

static SiftPartTailView
tail_view_none(bool tail_backed)
{
	return (SiftPartTailView) {
		.tail_blk = InvalidBlockNumber,
		.l0_head = InvalidBlockNumber,
		.pd_head = InvalidBlockNumber,
		.col_delta = sift_col_delta_anchor_none(),
		.tail_backed = tail_backed,
	};
}

const char *
sift_part_tail_page_check(Relation rel, const char *page, BlockNumber blk, uint32 part_id, uint64 snap_manifest_ver)
{
	const SiftPartTailPageData *pt;

	sift_page_expect_snap(rel, (Page) page, blk, SIFT_PT_PART_TAIL, 0, part_id, snap_manifest_ver);
	if (!sift_page_sum_ok((Page) page))
	{
		if (sift_standby_recycled(rel, blk, PageGetLSN((Page) page), snap_manifest_ver))
			ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
							errmsg("sift index \"%s\": a partition tail page was recycled during the scan, retry", RelationGetRelationName(rel)),
							errhint("Set hot_standby_feedback = on, or keep sift.standby_conflicts on at the primary.")));
		return "a partition tail page does not match its checksum";
	}
	uint32		used = SiftPageGetUsed(page);

	if (used < SIFT_PART_TAIL_LEGACY_SIZE)
		return "a partition tail page has an unexpected payload length";
	pt = PT(page);
	if (pt->magic != SIFT_PART_TAIL_MAGIC ||
		(pt->version != SIFT_PART_TAIL_VER && pt->version != SIFT_PART_TAIL_VER_LEGACY) ||
		(pt->flags & ~SIFT_PART_TAIL_FLAGS_KNOWN) != 0 || pt->reserved != 0 || pt->tail_seq == 0)
		return "a partition tail page has a header this format does not have";
	if (used != (pt->version >= SIFT_PART_TAIL_VER ? sizeof(SiftPartTailPageData) : SIFT_PART_TAIL_LEGACY_SIZE))
		return "a partition tail page has an unexpected payload length";
	if (!sift_col_delta_anchor_sane(&pt->col_delta))
		return "a partition tail page has an invalid column delta anchor";
	if (pt->l0_head == InvalidBlockNumber && (pt->l0_pages != 0 || pt->l0_rows != 0))
		return "a partition tail page counts L0 pages or rows without an L0 slab";
	if (pt->version >= SIFT_PART_TAIL_VER)
	{
		if ((pt->l0_bounds.flags & ~SIFT_L0B_FLAGS_KNOWN) != 0)
			return "a partition tail page has unknown L0 bounds flags";
		if (pt->l0_head == InvalidBlockNumber && pt->l0_bounds.flags != 0)
			return "a partition tail page carries L0 bounds without an L0 slab";
	}
	if (pt->pd_head == InvalidBlockNumber && (pt->pd_pages != 0 || pt->pd_recs != 0))
		return "a partition tail page counts pending delete pages or records without a chain";
	return NULL;
}

void
sift_part_tail_decode_page(const char *page, BlockNumber blk, SiftPartTailView *out)
{
	const SiftPartTailPageData *pt = PT(page);

	*out = (SiftPartTailView) {
		.tail_blk = blk,
		.tail_gen = SiftPageGetOpaque((Page) page)->gen,
		.tail_seq = pt->tail_seq,
		.tail_ver = pt->version,
		.l0_head = pt->l0_head,
		.l0_pages = pt->l0_pages,
		.l0_rows = pt->l0_rows,
		.pd_head = pt->pd_head,
		.pd_pages = pt->pd_pages,
		.pd_recs = pt->pd_recs,
		.col_delta = pt->col_delta,
		.l0_bounds = pt->version >= SIFT_PART_TAIL_VER ? pt->l0_bounds : (SiftL0Bounds) {{0}},
		.tail_backed = true,
		.has_col_delta = sift_col_delta_anchor_has_chain(&pt->col_delta),
	};
}

static void
read_tail_page(Relation rel, BlockNumber blk, uint32 part_id, uint64 snap_manifest_ver, SiftPartTailView *out)
{
	PGAlignedBlock pg;
	Buffer		buf = sift_blk_read(rel, blk, BUFFER_LOCK_SHARE);
	const char *why;

	memcpy(pg.data, BufferGetPage(buf), BLCKSZ);
	UnlockReleaseBuffer(buf);
	why = sift_part_tail_page_check(rel, pg.data, blk, part_id, snap_manifest_ver);
	if (why != NULL)
		SIFT_CORRUPT(rel, "Block %u: %s (partition %u).", blk, why, part_id);
	sift_part_tail_decode_page(pg.data, blk, out);
}

static void
read_legacy_tail(Relation rel, const SiftPartitionEntry *entry, SiftPartTailView *out)
{
	*out = tail_view_none(false);
	out->l0_head = entry->l0_slab_blk;
	out->pd_head = entry->pend_del_blk;
	out->has_col_delta = (entry->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
	if (out->has_col_delta)
		out->col_delta = sift_manifest_read_col_delta(rel, entry);
}

void
sift_part_tail_read_captured(Relation rel, const SiftPartitionEntry *entry, uint64 ver, SiftPartTailView *out)
{
	BlockNumber blk = sift_partentry_disk_tail_blk(entry);

	if (!sift_partentry_is_tail_backed(entry))
		read_legacy_tail(rel, entry, out);
	else if (blk == InvalidBlockNumber)
		*out = tail_view_none(true);
	else
		read_tail_page(rel, blk, (uint32) entry->part_id, ver, out);
}

static bool
lookup_current_entry(const SiftStructRead *read, const uint8 *key_lo, uint64 *ver_out, SiftPartitionEntry *out)
{
	SiftPartitionEntry *inl;
	int			ninl;
	SiftColMetaPageData meta = sift_mf_read_meta(read, &inl, &ninl);

	if (ver_out != NULL)
		*ver_out = meta.manifest_version;
	if (inl != NULL)
	{
		*out = inl[key_lo == NULL ? 0 : sift_mf_leaf_search(inl, ninl, key_lo)];
		pfree(inl);
	}
	else
		sift_mf_find_key_at(read->rel, &meta, key_lo, out);
	return true;
}

static uint64
current_manifest_ver(const SiftStructRead *read)
{
	return sift_mf_read_meta(read, NULL, NULL).manifest_version;
}

static bool
entry_has_part_gen(Relation rel, const SiftPartitionEntry *entry, uint64 part_gen)
{
	int			np = 0;
	SiftPartDesc *parts;
	bool		found = false;

	if (entry->manifest_blk == InvalidBlockNumber || entry->nparts == 0)
		return false;
	parts = sift_manifest_read_parts(rel, entry, &np);
	for (int i = 0; i < np; i++)
		if (parts[i].part_gen == part_gen)
		{
			found = true;
			break;
		}
	pfree(parts);
	return found;
}

bool
sift_part_tail_read_ver(Relation rel, const SiftPartitionEntry *entry, uint64 snap_manifest_ver, SiftPartTailView *out)
{
	return sift_part_tail_read_chain(rel, entry, snap_manifest_ver, UINT64_MAX, out);
}

bool
sift_part_tail_read_chain_at(const SiftStructRead *read, SiftPartitionEntry *entry, uint64 snap_manifest_ver, uint64 part_gen, SiftPartTailView *out)
{
	/* Replay may publish a newer manifest. This snapshot keeps the tail it named; a recycled page fails the page check. */
	if (RecoveryInProgress() && snap_manifest_ver != 0)
	{
		sift_part_tail_read_captured(read->rel, entry, snap_manifest_ver, out);
		return true;
	}
	if (snap_manifest_ver == 0 || current_manifest_ver(read) != snap_manifest_ver)
	{
		SiftPartitionEntry now;
		bool		moved;

		lookup_current_entry(read, entry->key_lo, NULL, &now);
		moved = now.part_id != entry->part_id || now.manifest_gen != entry->manifest_gen ||
			sift_partentry_disk_tail_blk(&now) != sift_partentry_disk_tail_blk(entry);
		if (moved && (snap_manifest_ver != 0 || RecoveryInProgress() || part_gen == UINT64_MAX ||
					  part_gen == 0 || now.part_id != entry->part_id ||
					  (now.manifest_gen != entry->manifest_gen && !entry_has_part_gen(read->rel, &now, part_gen))))
			return false;
		*entry = now;
	}
	sift_part_tail_read_captured(read->rel, entry, snap_manifest_ver, out);
	return true;
}

bool
sift_part_tail_read_chain(Relation rel, const SiftPartitionEntry *entry, uint64 snap_manifest_ver, uint64 part_gen, SiftPartTailView *out)
{
	SiftPartitionEntry now = *entry;
	SiftStructRead read;
	bool volatile ok;

	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		ok = sift_part_tail_read_chain_at(&read, &now, snap_manifest_ver, part_gen, out);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return ok;
}

bool
sift_part_tail_read_current(const SiftStructRead *read, const SiftPartitionEntry *entry, SiftPartTailView *out)
{
	SiftPartitionEntry now;
	uint64		ver;

	lookup_current_entry(read, entry->key_lo, &ver, &now);
	if (now.part_id != entry->part_id)
		return false;
	sift_part_tail_read_captured(read->rel, &now, ver, out);
	return true;
}

void
sift_part_tail_read(Relation rel, const SiftPartitionEntry *entry, SiftPartTailView *out)
{
	BlockNumber tblk;
	SiftStructRead read;

	if (!sift_partentry_is_tail_backed(entry))
	{
		read_legacy_tail(rel, entry, out);
		return;
	}
	tblk = sift_partentry_disk_tail_blk(entry);
	if (sift_part_lock_mode_held(rel, entry->part_id, SIFT_PART_CHANGE, ExclusiveLock) ||
		sift_part_lock_mode_held(rel, entry->part_id, SIFT_PART_CHANGE, ShareLock))
	{
		if (tblk == InvalidBlockNumber)
			*out = tail_view_none(true);
		else
			read_tail_page(rel, tblk, (uint32) entry->part_id, 0, out);
		return;
	}
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		if (!sift_part_tail_read_current(&read, entry, out))
		{
			if (RecoveryInProgress() || tblk != InvalidBlockNumber)
				ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
								errmsg("sift index \"%s\": partition %llu changed during the scan, retry",
									   RelationGetRelationName(rel), (unsigned long long) entry->part_id)));
			*out = tail_view_none(true);
		}
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
}

static bool
plan_needs_hydration(const SiftPlanSnapshot *plan, SiftPlanPartMatch match, void *arg)
{
	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPartitionEntry *e = &plan->partitions[i];

		if (match != NULL && !match(e, arg))
			continue;
		if (sift_partentry_disk_tail_blk(e) != InvalidBlockNumber)
			return true;
		if (!sift_partentry_is_tail_backed(e) && (e->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0)
			return true;
	}
	return false;
}

static bool
snapshot_entries_match(const SiftStructRead *read, const SiftPlanSnapshot *plan)
{
	SiftPartitionEntry *inl;
	int			ninl;
	SiftColMetaPageData meta = sift_mf_read_meta(read, &inl, &ninl);
	SiftManifestRead cur = {0};
	int			cap = 16;
	bool		match = true;

	if (meta.manifest_version == plan->manifest_version)
	{
		if (inl != NULL)
			pfree(inl);
		return true;
	}
	if (inl != NULL)
	{
		cur.entries = inl;
		cur.n = ninl;
	}
	else
	{
		cur.entries = palloc_extended(cap * sizeof(SiftPartitionEntry), MCXT_ALLOC_HUGE);
		sift_mf_collect_range(read->rel, meta.partdir_root_blk, meta.partdir_level, NULL, NULL, &cur, cap, false);
	}
	if (cur.n != plan->npartitions)
		match = false;
	for (int i = 0; match && i < cur.n; i++)
	{
		const SiftPartitionEntry *a = &plan->partitions[i];
		const SiftPartitionEntry *b = &cur.entries[i];

		if (a->part_id != b->part_id || a->manifest_gen != b->manifest_gen ||
			sift_partentry_disk_tail_blk(a) != sift_partentry_disk_tail_blk(b) ||
			sift_partentry_is_tail_backed(a) != sift_partentry_is_tail_backed(b))
			match = false;
	}
	pfree(cur.entries);
	return match;
}

static void
load_cddir_for_view(Relation rel, uint32 part_id, uint64 snap_ver, SiftPartTailView *v, MemoryContext mcxt)
{
	SiftColDeltaDiskReader d = {.rel = rel,.part_id = part_id,.snap_manifest_ver = snap_ver};
	SiftColDeltaPageReader reader = sift_col_delta_disk_reader(&d);
	BlockNumber *dir_blks = NULL;
	SiftColDeltaDirEntry *entries = NULL;
	SiftCdCoverage *cov = NULL;
	uint32		ncov = 0;
	bool		cov_complete = false;
	int			ndir = 0;
	const char *why;
	MemoryContext old;

	if (!v->has_col_delta || (v->col_delta.flags & SIFT_CDLA_INDEXED_DIR) == 0)
		return;
	d.head_mask = &v->cd_mask;
	old = MemoryContextSwitchTo(mcxt);
	why = sift_cddir_chain_entries_cov(&v->col_delta, &reader, &entries, &cov, &ncov, &cov_complete, &dir_blks, &ndir);
	MemoryContextSwitchTo(old);
	if (dir_blks != NULL)
		pfree(dir_blks);
	if (why != NULL)
	{
		if (sift_standby_recycled(rel, v->col_delta.delta_head_blkno, sift_col_delta_anchor_stamp(&v->col_delta), snap_ver))
			ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
							errmsg("sift index \"%s\": a column delta directory page was recycled during the scan, retry", RelationGetRelationName(rel))));
		SIFT_CORRUPT(rel, "%s (partition %u).", why, part_id);
	}
	v->cd_entries = entries;
	v->ncd_entries = v->col_delta.npages;
	v->cd_cov = cov;
	v->ncd_cov = ncov;
	v->cd_cov_complete = cov_complete;
}

#ifdef SIFT_TESTING
static uint64 plan_tail_hydrations;

PG_FUNCTION_INFO_V1(sift_test_f2_plan_tail_hydrations);

Datum
sift_test_f2_plan_tail_hydrations(PG_FUNCTION_ARGS)
{
	PG_RETURN_INT64(plan_tail_hydrations);
}

void
sift_f2_note_plan_tail_hydration(const SiftPartTailView *tv)
{
	plan_tail_hydrations += tv->tail_backed || tv->has_col_delta;
}
#endif

typedef enum TailLoad
{
	TAIL_STATS,
	TAIL_INPUTS,
	TAIL_DIRECTORY,
	TAIL_DATA_HEAD
} TailLoad;

static void
read_plan_tails(Relation rel, const SiftPlanSnapshot *plan, MemoryContext mcxt, TailLoad mode,
				SiftPlanPartMatch match, void *arg, SiftPartTailView *tails)
{
	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPartitionEntry *e = &plan->partitions[i];
		SiftPartTailView *tv = &tails[i];

		if (match != NULL && !match(e, arg))
		{
			*tv = tail_view_none(sift_partentry_is_tail_backed(e));
			continue;
		}
		sift_part_tail_read_captured(rel, e, plan->manifest_version, tv);
		if (mode != TAIL_STATS)
		{
#ifdef SIFT_TESTING
			plan_tail_hydrations += tv->tail_backed || tv->has_col_delta;
#endif
			if (mode == TAIL_INPUTS && tv->has_col_delta)
			{
				SiftColDeltaDiskReader d = {.rel = rel,.part_id = e->part_id,.snap_manifest_ver = plan->manifest_version};
				uint64 inputs = *(const uint64 *) arg;

				if (inputs == 0)
					continue;
				tv->cd_mask = sift_col_delta_head_mask(&d, tv);
				if ((tv->cd_mask & sift_cd_chain_mask(inputs)) == 0)
					continue;
			}
			if (mode == TAIL_DATA_HEAD && (tv->col_delta.flags & SIFT_CDLA_INDEXED_DIR))
			{
				SiftColDeltaDiskReader d = {.rel = rel,.part_id = e->part_id,.snap_manifest_ver = plan->manifest_version};

				/* The captured data chain also serves a scan that finds duplicate keys. */
				tv->col_delta.delta_head_blkno = sift_col_delta_data_head(&d, tv);
				tv->col_delta.flags &= ~SIFT_CDLA_INDEXED_DIR;
			}
			else
				load_cddir_for_view(rel, (uint32) e->part_id, plan->manifest_version, tv, mcxt);
		}
	}
}

static SiftPartTailView *
plan_tails(Relation rel, const SiftPlanSnapshot **plan_p, MemoryContext mcxt, TailLoad mode,
		   SiftPlanPartMatch match, void *arg)
{
	const SiftPlanSnapshot *plan = *plan_p;
	SiftPartTailView *tails;
	SiftStructRead read;
	volatile SiftManifestPublish publish = {0};

	if (plan != NULL && mode != TAIL_STATS && !plan_needs_hydration(plan, match, arg))
	{
		tails = MemoryContextAllocZero(mcxt, Max(plan->npartitions, 1) * sizeof(*tails));
		read_plan_tails(rel, plan, mcxt, mode, match, arg, tails);
		return tails;
	}
	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		if (plan == NULL)
		{
			SiftColMetaPageData m = sift_mf_read_meta(&read, NULL, NULL);
			SiftShmIndexMeta meta = sift_col_meta_shm(rel, &m);

			if (sift_plan_cache_matches(rel, &meta))
				*plan_p = plan = sift_plan_cache_get_meta(rel, &meta, mcxt);
			else
			{
				if (read.meta == InvalidBuffer)
					publish = sift_manifest_publish_lock(rel, LW_SHARED);
				m = sift_mf_read_meta(&read, NULL, NULL);
				meta = sift_col_meta_shm(rel, &m);
				*plan_p = plan = sift_plan_cache_get_meta(rel, &meta, mcxt);
			}
		}
		else if (current_manifest_ver(&read) != plan->manifest_version &&
			(mode == TAIL_STATS || !snapshot_entries_match(&read, plan)))
		{
			SiftColMetaPageData m;
			SiftShmIndexMeta meta;

			/* A standby or a nested locked read already holds Block 0 across the refresh. */
			if (read.meta == InvalidBuffer)
				publish = sift_manifest_publish_lock(rel, LW_SHARED);
			m = sift_mf_read_meta(&read, NULL, NULL);
			meta = sift_col_meta_shm(rel, &m);
			*plan_p = plan = sift_plan_cache_get_meta(rel, &meta, mcxt);
		}
		tails = MemoryContextAllocZero(mcxt, Max(plan->npartitions, 1) * sizeof(*tails));
		read_plan_tails(rel, plan, mcxt, mode, match, arg, tails);
	}
	PG_FINALLY();
	{
		sift_manifest_publish_unlock(publish);
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return tails;
}

SiftPartTailView *
sift_plan_hydrate_tails_matching(Relation rel, const SiftPlanSnapshot **plan_p, MemoryContext mcxt, SiftPlanPartMatch match, void *arg)
{
	return plan_tails(rel, plan_p, mcxt, TAIL_DIRECTORY, match, arg);
}

SiftPartTailView *
sift_plan_hydrate_tails(Relation rel, const SiftPlanSnapshot **plan_p, MemoryContext mcxt)
{
	return sift_plan_hydrate_tails_matching(rel, plan_p, mcxt, NULL, NULL);
}

static bool
plan_manifest_matches_shm(Relation rel, const SiftPlanSnapshot *plan)
{
	return sift_col_meta_read(rel).manifest_version == plan->manifest_version;
}

/* Hash collisions only increase the sum and invalidate the estimate sooner. */
static uint64
plan_tail_appends(Relation rel, const SiftPlanSnapshot *plan)
{
	uint64		appends = 0;

	for (int i = 0; i < plan->npartitions; i++)
	{
		const SiftPartitionEntry *e = &plan->partitions[i];

		if (BlockNumberIsValid(sift_partentry_disk_tail_blk(e)))
			appends += sift_part_appends(&rel->rd_locator, (uint32) e->part_id);
	}
	return appends;
}

SiftPlanTailStats
sift_plan_tail_stats(Relation rel, const SiftPlanSnapshot **plan_p, MemoryContext mcxt)
{
	SiftPlanSnapshot *cached = (SiftPlanSnapshot *) *plan_p;
	const bool	cacheable = cached->tails == NULL && !cached->slabs_in_memory && !cached->retired && !RecoveryInProgress();
	const uint64 appends = cacheable ? plan_tail_appends(rel, cached) : 0;
	SiftPartTailView *owned = NULL;
	const SiftPartTailView *tails = cached->tails;
	uint64		rows = 0,
				addressed = 0;
	SiftPlanTailStats stats = {0};

	if (cacheable && cached->tail_stats_cached && cached->tail_appends == appends && plan_manifest_matches_shm(rel, cached))
		return cached->tail_stats;
	if (tails == NULL)
		tails = owned = plan_tails(rel, plan_p, mcxt, TAIL_STATS, NULL, NULL);
	for (int i = 0; i < (*plan_p)->npartitions; i++)
	{
		const uint64 part_rows = (*plan_p)->partitions[i].total_rows;

		rows += part_rows;
		stats.has_l0 |= BlockNumberIsValid(tails[i].l0_head);
		if (BlockNumberIsValid(tails[i].pd_head) || tails[i].has_col_delta)
			addressed += part_rows;
	}
	if (owned != NULL)
		pfree(owned);
	stats.addr_frac = rows > 0 ? (double) addressed / rows : 0.0;
	if (cacheable && *plan_p == cached && appends == plan_tail_appends(rel, cached) && plan_manifest_matches_shm(rel, cached))
	{
		cached->tail_appends = appends;
		cached->tail_stats = stats;
		cached->tail_stats_cached = true;
	}
	return stats;
}

bool
sift_plan_has_l0(Relation rel, const SiftPlanSnapshot **plan_p, MemoryContext mcxt)
{
	return sift_plan_tail_stats(rel, plan_p, mcxt).has_l0;
}

const SiftPlanSnapshot *
sift_plan_hydrated_get_matching(Relation rel, MemoryContext mcxt, SiftPlanPartMatch match, void *arg, bool point)
{
	const SiftPlanSnapshot *plan = NULL;
	SiftPartTailView *tails = plan_tails(rel, &plan, mcxt, point ? TAIL_DATA_HEAD : TAIL_DIRECTORY, match, arg);
	SiftPlanSnapshot *copy = MemoryContextAlloc(mcxt, sizeof(SiftPlanSnapshot));

	*copy = *plan;
	copy->tails = tails;
	return copy;
}

const SiftPlanSnapshot *
sift_plan_hydrated_get(Relation rel, MemoryContext mcxt)
{
	return sift_plan_hydrated_get_matching(rel, mcxt, NULL, NULL, false);
}

void
sift_plan_ensure_hydrated(Relation rel, const SiftPlanSnapshot **plan_p, MemoryContext mcxt)
{
	sift_plan_ensure_inputs(rel, plan_p, mcxt, UINT64_MAX);
}

void
sift_plan_ensure_inputs(Relation rel, const SiftPlanSnapshot **plan_p, MemoryContext mcxt, uint64 inputs)
{
	sift_phase_visit(sift_resource_id(col_derived_inputs, ensure_inputs_visits, count));
	SiftPartTailView *tails;
	SiftPlanSnapshot *copy;

	if ((*plan_p)->tails != NULL)
		return;
	tails = inputs == UINT64_MAX ? sift_plan_hydrate_tails(rel, plan_p, mcxt) : plan_tails(rel, plan_p, mcxt, TAIL_INPUTS, NULL, &inputs);
	copy = MemoryContextAlloc(mcxt, sizeof(SiftPlanSnapshot));
	*copy = **plan_p;
	copy->tails = tails;
	*plan_p = copy;
}

static inline void
l0_bounds_widen_time(SiftL0Bounds *out, const SiftL0Bounds *cur, const SiftL0Bounds *add, int s, uint32 bit)
{
	if ((cur->flags & bit) != 0 && (add->flags & bit) != 0)
	{
		out->flags |= bit;
		out->time_min[s] = Min(cur->time_min[s], add->time_min[s]);
		out->time_max[s] = Max(cur->time_max[s], add->time_max[s]);
	}
}

SiftL0Bounds
sift_l0_bounds_widen(bool has_existing, const SiftL0Bounds *cur, const SiftL0Bounds *add)
{
	SiftL0Bounds out = {{0}};

	if (!has_existing)
		return add != NULL ? *add : out;
	if (cur == NULL || cur->flags == 0 || add == NULL || add->flags == 0)
		return out;
	if ((cur->flags & SIFT_L0B_NONEMPTY) == 0)
		return (add->flags & SIFT_L0B_NONEMPTY) != 0 ? *add : *cur;
	if ((add->flags & SIFT_L0B_NONEMPTY) == 0)
		return *cur;
	out.flags = SIFT_L0B_NONEMPTY;
	if ((cur->flags & SIFT_L0B_HAS_KEYS) != 0 && (add->flags & SIFT_L0B_HAS_KEYS) != 0 &&
		cur->key_sig == add->key_sig)
	{
		out.flags |= SIFT_L0B_HAS_KEYS;
		out.key_sig = cur->key_sig;
		memcpy(out.key_lo, memcmp(cur->key_lo, add->key_lo, SIFT_BOUND_BYTES) <= 0 ? cur->key_lo : add->key_lo, SIFT_BOUND_BYTES);
		memcpy(out.key_hi, memcmp(cur->key_hi, add->key_hi, SIFT_BOUND_BYTES) >= 0 ? cur->key_hi : add->key_hi, SIFT_BOUND_BYTES);
	}
	l0_bounds_widen_time(&out, cur, add, 0, SIFT_L0B_HAS_TIME0);
	l0_bounds_widen_time(&out, cur, add, 1, SIFT_L0B_HAS_TIME1);
	return out;
}

bool
sift_l0_bounds_contains(const SiftL0Bounds *cur, const SiftL0Bounds *add)
{
	SiftL0Bounds next = sift_l0_bounds_widen(true, cur, add);

	return memcmp(cur, &next, sizeof(next)) == 0;
}

static void
update_in_place(Relation rel, uint64 part_id, BlockNumber tail_blk,
				bool set_l0, BlockNumber l0_head, uint32 l0_pages, uint64 l0_rows,
				bool set_pd, BlockNumber pd_head, uint32 pd_pages, uint64 pd_recs,
				bool set_cd, const SiftColDeltaAnchor *cd,
				bool set_l0_bounds, const SiftL0Bounds *l0_bounds)
{
	Buffer		buf = sift_blk_read(rel, tail_blk, BUFFER_LOCK_EXCLUSIVE);
	Page		page = BufferGetPage(buf);
	const char *why = sift_part_tail_page_check(rel, (const char *) page, tail_blk, (uint32) part_id, 0);
	const SiftPartTailPageData *cur;
	SiftXlPartTailSet rec;
	BlockNumber eff_l0;

	if (why != NULL)
	{
		UnlockReleaseBuffer(buf);
		SIFT_CORRUPT(rel, "Block %u: %s (partition %llu).", tail_blk, why, (unsigned long long) part_id);
	}
	cur = PT(page);
	eff_l0 = set_l0 ? l0_head : cur->l0_head;
	rec = (SiftXlPartTailSet) {
		.gen = SiftPageGetOpaque(page)->gen,
		.tail_seq = cur->tail_seq + 1,
		.part_id = (uint32) part_id,
		.is_new = 0,
		.l0_head = eff_l0,
		.l0_pages = set_l0 ? l0_pages : cur->l0_pages,
		.l0_rows = set_l0 ? l0_rows : cur->l0_rows,
		.pd_head = set_pd ? pd_head : cur->pd_head,
		.pd_pages = set_pd ? pd_pages : cur->pd_pages,
		.pd_recs = set_pd ? pd_recs : cur->pd_recs,
		.col_delta = set_cd ? *cd : cur->col_delta,
		.l0_bounds = eff_l0 == InvalidBlockNumber ? (SiftL0Bounds) {{0}}
			: (set_l0_bounds ? *l0_bounds : (cur->version >= SIFT_PART_TAIL_VER ? cur->l0_bounds : (SiftL0Bounds) {{0}})),
	};
#ifdef SIFT_TESTING
	if (sift_test_dsm_fail != NULL && strstr(sift_test_dsm_fail, "manifest_held") != NULL)
	{
		UnlockReleaseBuffer(buf);
		ereport(ERROR, (errcode(ERRCODE_DISK_FULL),
						errmsg("sift test: the commit fails after its hold (manifest_held)")));	/* check-errors: allow */
	}
#endif
	sift_part_tail_write_xlog(rel, buf, &rec);
}

/*
 * Widen a time bound with 4x geometric headroom on whichever side grew, so
 * monotonic OLTP 1-row appends amortize PTAL v2 WAL to O(log N) updates while
 * keeping the untouched side tight for historical/future partition pruning.
 */
static inline void
l0_bounds_pad_time(SiftL0Bounds *next, const SiftL0Bounds *cur, int s, uint32 bit)
{
	int64		cur_lo,
				cur_hi,
				new_lo,
				new_hi;
	uint64		span,
				pad;

	if ((cur->flags & bit) == 0 || (next->flags & bit) == 0)
		return;
	cur_lo = cur->time_min[s];
	cur_hi = cur->time_max[s];
	new_lo = next->time_min[s];
	new_hi = next->time_max[s];
	if (cur_lo > cur_hi || new_lo > new_hi)
		return;
	span = (uint64) new_hi - (uint64) new_lo;
	pad = span <= UINT64_MAX / 3 ? span * 3 : UINT64_MAX;
	if (new_hi > cur_hi)
	{
		uint64		room = (uint64) PG_INT64_MAX - (uint64) new_hi;

		next->time_max[s] = pad >= room ? PG_INT64_MAX : (int64) ((uint64) new_hi + pad);
	}
	if (new_lo < cur_lo)
	{
		uint64		room = (uint64) new_lo - (uint64) PG_INT64_MIN;

		next->time_min[s] = pad >= room ? PG_INT64_MIN : (int64) ((uint64) new_lo - pad);
	}
}

void
sift_part_tail_widen_l0_bounds(Relation rel, const SiftPartitionEntry *entry, SiftPartTailView *tv, const SiftL0Bounds *add)
{
	SiftL0Bounds next;

	if (!sift_partentry_is_tail_backed(entry) || tv->l0_head == InvalidBlockNumber)
		return;
	next = sift_l0_bounds_widen(true, &tv->l0_bounds, add);
	if (memcmp(&tv->l0_bounds, &next, sizeof(next)) == 0)
		return;
	if (tv->tail_blk != InvalidBlockNumber && tv->tail_ver < SIFT_PART_TAIL_VER &&
		sift_col_meta_read(rel).common.format_minor < SIFT_F2_FMT_2_3)
		return;
	l0_bounds_pad_time(&next, &tv->l0_bounds, 0, SIFT_L0B_HAS_TIME0);
	l0_bounds_pad_time(&next, &tv->l0_bounds, 1, SIFT_L0B_HAS_TIME1);
	if (tv->tail_blk != InvalidBlockNumber && tv->tail_ver >= SIFT_PART_TAIL_VER)
	{
		update_in_place(rel, entry->part_id, tv->tail_blk,
						false, InvalidBlockNumber, 0, 0,
						false, InvalidBlockNumber, 0, 0,
						false, NULL, true, &next);
		tv->l0_bounds = next;
		tv->tail_seq++;
	}
	else
	{
		SiftManifestEdit edit = {.part_id = entry->part_id,.key_lo = entry->key_lo,.set_l0_bounds = true,.new_l0_bounds = next};

		(void) sift_manifest_commit(rel, &edit);
		tv->l0_bounds = next;
	}
}

void
sift_part_tail_commit_heads(Relation rel, const SiftPartitionEntry *entry, const SiftPartTailView *tv, const SiftManifestEdit *edit)
{
	if (sift_partentry_is_tail_backed(entry) && tv->tail_blk != InvalidBlockNumber &&
		(tv->tail_ver >= SIFT_PART_TAIL_VER || !edit->set_l0_bounds ||
		 sift_col_meta_read(rel).common.format_minor < SIFT_F2_FMT_2_3) &&
		edit->ndrop == 0 && edit->nadd == 0 && edit->nupdate == 0 && !edit->relist &&
		edit->nrelease == 0 && edit->nstruct_release == 0 && edit->update_scopes == NULL &&
		!edit->relist_scopes && edit->nset_tier == 0 && edit->ndrop_tier == 0)
	{
		BlockNumber l0 = edit->set_l0_slab ? edit->new_l0_slab_blk : tv->l0_head;
		BlockNumber pd = edit->set_pend_del ? edit->new_pend_del_blk : tv->pd_head;
		SiftColDeltaAnchor cd = edit->set_col_delta ? edit->new_col_delta : tv->col_delta;
		bool		need_cd_compat = edit->set_col_delta && (cd.flags & SIFT_CDLA_INDEXED_DIR) != 0 &&
			(sift_col_meta_read(rel).common.compat_flags & SIFT_COMPAT_COL_DELTA_DIR) == 0;
		bool		cd_flag_diff = ((entry->flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0) != sift_col_delta_anchor_has_chain(&cd);

		if (!need_cd_compat && !cd_flag_diff && (l0 != InvalidBlockNumber || pd != InvalidBlockNumber || sift_col_delta_anchor_has_chain(&cd)))
		{
			update_in_place(rel, entry->part_id, tv->tail_blk,
							edit->set_l0_slab, edit->new_l0_slab_blk, edit->new_l0_pages, edit->new_l0_rows,
							edit->set_pend_del, edit->new_pend_del_blk, edit->new_pend_del_pages, edit->new_pend_del_recs,
							edit->set_col_delta, edit->set_col_delta ? &edit->new_col_delta : NULL,
							edit->set_l0_bounds, &edit->new_l0_bounds);
			if (edit->committed != NULL)
				*edit->committed = true;
#ifdef SIFT_TESTING
			sift_shm_manifest_test_postwal_fault();
#endif
			return;
		}
	}
	(void) sift_manifest_commit(rel, edit);
}

void
sift_part_tail_apply_xlog_l0_pd(Page tail_page, uint32 part_id, bool set_l0, BlockNumber l0_head, uint32 l0_pages, uint64 l0_rows,
								bool set_pd, BlockNumber pd_head, uint32 pd_pages, uint64 pd_recs)
{
	const SiftPartTailPageData *cur = PT(tail_page);
	BlockNumber eff_l0 = set_l0 ? l0_head : cur->l0_head;
	SiftXlPartTailSet rec = {
		.gen = SiftPageGetOpaque(tail_page)->gen,
		.tail_seq = cur->tail_seq + 1,
		.part_id = part_id,
		.is_new = 0,
		.l0_head = eff_l0,
		.l0_pages = set_l0 ? l0_pages : cur->l0_pages,
		.l0_rows = set_l0 ? l0_rows : cur->l0_rows,
		.pd_head = set_pd ? pd_head : cur->pd_head,
		.pd_pages = set_pd ? pd_pages : cur->pd_pages,
		.pd_recs = set_pd ? pd_recs : cur->pd_recs,
		.col_delta = cur->col_delta,
		.l0_bounds = eff_l0 == InvalidBlockNumber ? (SiftL0Bounds) {{0}}
			: (cur->version >= SIFT_PART_TAIL_VER ? cur->l0_bounds : (SiftL0Bounds) {{0}}),
	};

	sift_part_tail_apply(tail_page, &rec);
}
