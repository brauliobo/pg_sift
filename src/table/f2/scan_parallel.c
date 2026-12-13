#include "postgres.h"
#include "core/bounds.h"

#include "utils/memutils.h"
#include "utils/rel.h"

#include "col/f2/l0/slab.h"
#include "col/f2/slab_view.h"
#include "core/f2/manifest/int.h"
#include "core/f2/gate.h"
#include "core/f2/meta.h"
#include "table/f2/col_delta/dir.h"
#include "table/f2/scan_window.h"

static bool
flush_slab(Relation rel, const SiftPartitionEntry *e, const SiftPartTailView *tail, uint64 version, void *arg)
{
	SiftF2Store *store = arg;

	if (BlockNumberIsValid(tail->l0_head))
		(void) sift_l0_slab_flush(rel, e->part_id, e->key_lo, &store->spec);
	return false;
}

bool
sift_scan_freeze_required(Relation rel, SiftF2Store *store)
{
	SiftStructRead read;
	volatile bool frozen;

	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		SiftManifestWalk walk = sift_manifest_walk_open(&read);

		frozen = BufferIsValid(read.meta);
		if (!frozen)
			sift_manifest_walk_partitions(&walk, flush_slab, store);
		sift_manifest_walk_close(&walk);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	return frozen;
}

void
sift_scan_freeze_parts(SiftTblF2Parallel *par, const SiftPlanSnapshot *view, Size end)
{
	sift_phase_visit(sift_resource_id(table_scan_schedule, scan_freeze_parts_visits, count));
	par->root.version = view->manifest_version;
	par->root.block = InvalidBlockNumber;
	for (int i = 0; i < view->npartitions; i++)
	{
		SiftPartTailView tv = view->tails[i];
		Size bytes = tv.ncd_entries * sizeof(SiftColDeltaDirEntry);

		if (bytes)
		{
			end -= bytes;
			memcpy((char *) par + end, tv.cd_entries, bytes);
			tv.cd_entries = NULL;
		}
		for (int j = 0; j < view->partlists[i].nparts; j++)
			par->frozen[par->nfrozen++] = (ScanPartRef) {view->partitions[i], view->partlists[i].parts[j], tv, view->manifest_version, bytes ? end : 0};
	}
}

ScanRoot
sift_tbl_f2_read_root(Relation rel)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);

	SIFT_F2_GATE(SIFT_F2_GATE_SCAN_VIEW);
	return (ScanRoot) {meta.partdir_root_blk, meta.partdir_level, meta.manifest_version};
}

void
sift_tbl_f2_parallelscan_reinitialize(Relation rel pg_attribute_unused(), ParallelTableScanDesc pscan)
{
	sift_phase_visit(sift_resource_id(table_scan_schedule, tbl_f2_parallelscan_reinitialize_visits, count));
	SiftTblF2Parallel *par = (SiftTblF2Parallel *) pscan;

	memset(&par->cursor, 0, sizeof(par->cursor));
	par->has_image = false;
	par->window.n = par->next = par->taken = 0;
}


static void
scan_read_directory(Relation rel, UnitCursor *c, BlockNumber block, int level, SiftScanWork *work)
{
	sift_phase_visit(sift_resource_id(table_scan_schedule, scan_read_directory_visits, count));
	Page p = sift_mf_read_dir(rel, block, level, NULL);
	uint16 n = PDIR(p)->nentries;

	work->directory_pages++;
	c->next[level] = 0;
	c->count[level] = n;
	if (level == 0)
		memcpy(c->entries, LEAF(p), n * sizeof(SiftPartitionEntry));
	else
		for (int i = 0; i < n; i++)
			c->children[level - 1][i] = INTK(p)[i].child_blk;
	pfree(p);
}

bool
sift_scan_next_partition(Relation rel, ScanRoot root, UnitCursor *c, SiftScanWork *work)
{
	sift_phase_visit(sift_resource_id(table_scan_schedule, scan_next_partition_visits, count));
	if (!c->started)
	{
		scan_read_directory(rel, c, root.block, root.level, work);
		c->started = true;
	}
	int level = 0;

	while (level <= root.level && c->next[level] == c->count[level])
		level++;
	if (level > root.level)
		return false;
	while (level > 0)
	{
		BlockNumber block = c->children[level - 1][c->next[level]++];

		scan_read_directory(rel, c, block, --level, work);
	}
	const SiftPartitionEntry *e = &c->entries[c->next[0]++];

	sift_part_tail_read_captured(rel, e, root.version, &c->tail);
	sift_source_begin(&c->source, e);
	c->open = true;
	return true;
}
