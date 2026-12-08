#include "core/host.h"

#include "storage/lmgr.h"

#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "col/f2/proj/proj.h"
#include "core/f2/fsm/release_guard.h"
#include "core/horizon.h"
#include "core/part_lock.h"


static const SiftManifestProjRef *
ref_by_id(const SiftManifestProjRef *refs, int nrefs, uint16 id)
{
	for (int i = 0; i < nrefs; i++)
		if (refs[i].proj_id == id)
			return &refs[i];
	return NULL;
}

/* The commit of a move: the directory is left as it is when the projection, the part or its link is gone by then (a compaction or a drop got there first); true when it was applied */
static bool
commit_move(Relation rel, SiftProjDelta *d, volatile bool *committed, volatile bool *applied_out)
{
	SiftManifestProjUpdate upd = {.deltas = d,.ndeltas = 1};
	volatile bool local_applied = false;
	volatile bool *applied = applied_out != NULL ? applied_out : &local_applied;

	d->move_if_present = true;
	d->move_applied = applied;
	(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {.update_projs = &upd,.committed = committed});
	return *applied;
}

bool
sift_proj_move_part(Relation rel, uint16 proj_id, uint64 proj_gen)
{
	SiftPartDesc moved = {0};
	SiftProjLink moved_link = {0};
	volatile bool joinable = false;
	uint64		gen = 0,
				granules,
				writer_bytes;
	SiftProjDelta delta;
	volatile bool committed = false;
	volatile bool applied = false;
	bool		moved_ok = false;
	MemoryContext old_cx = CurrentMemoryContext;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		SiftColMetaPageData meta = sift_col_meta_read(rel);
		int			nrefs;
		const SiftManifestProjRef *refs = sift_manifest_read_projs(rel, &meta, &nrefs);
		const SiftManifestProjRef *ref = ref_by_id(refs, nrefs, proj_id);
		SiftProjParts cur;
		const SiftPartDesc *d = NULL;
		SiftProjLink *link = NULL;
		SiftPart   *src;

		if (ref != NULL)
		{
			cur = sift_manifest_read_proj_parts(rel, ref);
			for (int i = 0; i < cur.nparts; i++)
				d = cur.parts[i].part_gen == proj_gen ? &cur.parts[i] : d;
			for (int i = 0; i < cur.nlinks; i++)
				link = cur.links[i].proj_gen == proj_gen ? &cur.links[i] : link;
			if (d != NULL && link != NULL)
			{
				src = sift_part_open_desc(rel, d, SIFT_PROJ_PART_ID);
				joinable = sift_parts_joinable(rel, &src, 1, false);
				if (joinable)
				{
					gen = sift_manifest_new_gen(rel, 1);
					moved = sift_part_write_joined(rel, SIFT_PROJ_PART_ID, gen, d->level, &src, d, 1, false, NULL, NULL, &granules, &writer_bytes);
					moved_link = *link;
					moved_link.proj_gen = gen;
				}
			}
		}
	}
	PG_CATCH();
	{
		sift_horizon_vacuum_read_end(rel);
		sift_fsm_note_orphans(&rel->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	sift_horizon_vacuum_read_end(rel);
	if (!joinable)
		return false;
	delta = (SiftProjDelta) {.proj_id = proj_id,.drop_proj_gens = &proj_gen,.ndrop_parts = 1,.add_parts = &moved,.nadd_parts = 1,
		.drop_src_gens = &moved_link.src_gen,.ndrop_links = 1,.add_links = &moved_link,.nadd_links = 1};
	PG_TRY();
	{
		moved_ok = commit_move(rel, &delta, &committed, &applied);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (!(committed && applied))
			sift_fsm_release_part_quiet(rel, moved.header_blk, moved.part_gen, SIFT_PROJ_PART_ID);
		RESUME_INTERRUPTS();
		ReThrowError(edata);
	}
	PG_END_TRY();
	if (moved_ok)
		return true;
	sift_fsm_release_part_quiet(rel, moved.header_blk, moved.part_gen, SIFT_PROJ_PART_ID);
	return false;
}

/* The tail of a projection part moved, its blocks read under the guard that keeps the reclaim from reusing them (no part lock is held) */
bool
sift_proj_move_tail(Relation rel, uint16 proj_id, uint64 gen, BlockNumber header, BlockNumber cut, const SiftExtent *to, int nto)
{
	MemoryContext old_cx = CurrentMemoryContext;
	SiftUncommittedGuard * volatile guard = NULL;
	volatile bool committed = false,
				applied = false;

	PG_TRY();
	{
		SiftPartMove mv = {0};
		SiftPartDesc moved = {0};
		bool		found = false;

		guard = palloc(sizeof(*guard));
		sift_uncommitted_guard_init(guard, rel);
		sift_horizon_vacuum_read_begin(rel);
		PG_TRY(2);
		{
			SiftColMetaPageData meta = sift_col_meta_read(rel);
			int			nrefs;
			const SiftManifestProjRef *refs = sift_manifest_read_projs(rel, &meta, &nrefs);
			const SiftManifestProjRef *ref = ref_by_id(refs, nrefs, proj_id);
			SiftProjParts parts = ref != NULL ? sift_manifest_read_proj_parts(rel, ref) : (SiftProjParts) {0};

			for (int i = 0; i < parts.nparts; i++)
			{
				const SiftPartDesc *from = &parts.parts[i];

				if (from->part_gen == gen && from->header_blk == header)
				{
					mv = sift_part_move_tail_guarded(rel, sift_part_open_desc(rel, from, SIFT_PROJ_PART_ID), cut, to, nto, guard);
					moved = *from;
					found = true;
					break;
				}
			}
		}
		PG_FINALLY(2);
		{
			sift_horizon_vacuum_read_end(rel);
		}
		PG_END_TRY(2);
		if (found)
		{
			SiftPartDesc orig = moved;
			SiftProjDelta delta = {.proj_id = proj_id,.move_from = &orig,.move_release = mv.freed,.nmove_release = mv.nfreed,
				.drop_proj_gens = &gen,.ndrop_parts = 1,.add_parts = &moved,.nadd_parts = 1};

			moved.header_blk = mv.header_blk;
			(void) commit_move(rel, &delta, &committed, &applied);
		}
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		sift_uncommitted_guard_finish(guard, committed && applied);
		if (!(committed && applied))
			sift_fsm_release_quiet(rel, to, nto, InvalidFullTransactionId);
		RESUME_INTERRUPTS();
		ReThrowError(edata);
	}
	PG_END_TRY();
	sift_uncommitted_guard_finish(guard, applied);
	if (!applied)
		sift_fsm_release(rel, to, nto, InvalidFullTransactionId);
	pfree(guard);
	return applied;
}

bool
sift_proj_move_dir(Relation rel, uint16 proj_id)
{
	SiftProjDelta delta = {.proj_id = proj_id};

	return commit_move(rel, &delta, NULL, NULL);
}
