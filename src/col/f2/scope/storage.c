#include "postgres.h"

#include "storage/buffile.h"
#include "storage/bufmgr.h"
#include "port/pg_crc32c.h"

#include "col/f2/scope/build_int.h"
#include "col/f2/scope/chunk_cow.h"
#include "core/catalog.h"
#include "core/compat.h"
#include "core/f2/fsm/fsm.h"
#include "core/f2/gate.h"
#include "core/horizon.h"
#include "core/maint/pacer.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/tempfile.h"

const SiftManifestScopeRef *
sift_scope_storage_ref(const SiftScopeStorage *storage, const SiftPlanSnapshot *base, int ord)
{
	const SiftPlanSnapshot *plan;

	if (sift_scope_am_owner(storage) != storage->base)
	{
		SiftManifestScopeRef *ref = palloc(sizeof(*ref));

		return sift_scope_am_ref(storage, ref) && (storage->summary_gen == 0 || ref->meta_gen == storage->summary_gen) ? ref : NULL;
	}
	plan = storage->base == storage->summaries && base != NULL ? base : sift_plan_cache_get(storage->summaries, CurrentMemoryContext);
	return sift_f2_scope_ref(plan, ord);
}

bool
sift_scope_storage_open(const SiftScopeStorage *storage, int ord, SiftScopeMeta *meta, uint32 flags)
{
	const SiftManifestScopeRef *ref = sift_scope_storage_ref(storage, NULL, ord);

	if (ref == NULL)
		return false;
	sift_f2_scope_open_ref(storage->summaries, ref, meta, flags);
	return true;
}

bool
sift_scope_storage_publish(const SiftScopeStorage *storage, SiftManifestScopeRef *ref, const SiftManifestScopeRef *expected)
{
	return sift_f2s_commit_scopes_cas(storage->summaries, ref, expected, 1);
}

/* The part a summary is kept in: one section, the object (written through BAS_BULKWRITE ring to avoid shared_buffers pollution) */
static SiftManifestScopeRef
write_summary(Relation rel, int ord, const SiftSecInput *sec, int nsec, uint64 gen, uint32 nkeys, SiftPartDesc *part)
{
	SiftPartIn	in = {.part_id = 0,.part_gen = gen,.level = 0,.ncols = 0,.flags = SIFT_PART_FLAG_SCOPE,.nrows = nkeys,.ngranules = 0,.granule_rows = SIFT_GRANULE_ROWS,
	.min_xid = sift_xid_to_fxid(FrozenTransactionId),.max_xid = sift_xid_to_fxid(FrozenTransactionId),.sections = sec,.nsections = nsec,.inline_extent_cap = -1,.bulk_tail = sec->tag != SEC_SCOPE_ROOT && sec->tag != SEC_SCOPE_CHUNK};
	BufferAccessStrategy ring = GetAccessStrategy(BAS_BULKWRITE);
	BufferAccessStrategy prev_ring = sift_maint_ring;
	SiftPartDesc d = {0};

	sift_f2s_unnamed_written(rel);
	sift_maint_ring = ring;
	PG_TRY();
	{
		d = sift_part_write(rel, &in);
	}
	PG_CATCH();
	{
		sift_maint_ring = prev_ring;
		FreeAccessStrategy(ring);
		sift_fsm_note_orphans(&rel->rd_locator);
		PG_RE_THROW();
	}
	PG_END_TRY();
	sift_maint_ring = prev_ring;
	FreeAccessStrategy(ring);
	if (part != NULL)
		*part = d;
	return (SiftManifestScopeRef) {.scope_ord = ord,.flags = SIFT_SCOPEREF_ACTIVE,.header_blk = d.header_blk,.meta_gen = gen};
}

SiftManifestScopeRef
sift_f2s_write_summary(Relation rel, int ord, const SiftSecInput *sec, uint64 gen, uint32 nkeys, SiftPartDesc *part)
{
	return write_summary(rel, ord, sec, 1, gen, nkeys, part);
}

/* Already ZSTD-packed chunk_tree output buffer: supports in-place write_at for header patching */
typedef struct PackedObjectOutput
{
	StringInfoData bytes;
	BufFile    *file;
	uint64		limit;
	ScopeCowSpan *spans;
	uint32		nspans;
	uint32		cap;
} PackedObjectOutput;

static void
packed_mark(void *arg, uint64 off, uint64 len, uint16 tag)
{
	PackedObjectOutput *obj = arg;

	if (obj->nspans == obj->cap)
	{
		obj->cap = sift_alloc_grow(obj->cap * sizeof(*obj->spans), (obj->nspans + 1) * sizeof(*obj->spans),
								  "scope chunk directory") / sizeof(*obj->spans);
		obj->spans = obj->spans == NULL ? palloc_array(ScopeCowSpan, obj->cap) :
			repalloc_array(obj->spans, ScopeCowSpan, obj->cap);
	}
	obj->spans[obj->nspans++] = (ScopeCowSpan) {.off = off,.len = len,.tag = tag};
}

static void
packed_append(void *arg, const void *bytes, uint64 len)
{
	PackedObjectOutput *obj = arg;

	if (obj->file == NULL && (len > obj->limit || (uint64) obj->bytes.len > obj->limit - len))
	{
		obj->file = BufFileCreateTemp(false);
		BufFileWrite(obj->file, obj->bytes.data, obj->bytes.len);
		pfree(obj->bytes.data);
		obj->bytes = (StringInfoData) {0};
	}
	if (obj->file != NULL)
		BufFileWrite(obj->file, bytes, len);
	else
		appendBinaryStringInfo(&obj->bytes, bytes, len);
}

static void
packed_read(void *arg, uint64 off, uint64 len, void *dst)
{
	PackedObjectOutput *obj = arg;

	if (obj->file != NULL)
		sift_f2_scope_file_read(obj->file, off, len, dst);
	else
		memcpy(dst, obj->bytes.data + off, len);
}

static void
packed_write_at(void *arg, uint64 off, const void *bytes, uint64 n)
{
	PackedObjectOutput *obj = arg;

	if (obj->file != NULL)
	{
		sift_f2_scope_file_seek(obj->file, off);
		BufFileWrite(obj->file, bytes, (Size) n);
	}
	else
		memcpy(obj->bytes.data + off, bytes, n);
}

void
sift_f2s_obj_init(ScopeObjectOutput *obj, uint64 limit)
{
	obj->limit = limit;
	sift_scpool_init(&obj->pool, CurrentMemoryContext, limit);
}

void
sift_f2s_obj_close(ScopeObjectOutput *obj)
{
	sift_scpool_close(&obj->pool);
}

void
sift_f2s_obj_append(void *arg, const void *bytes, uint64 len)
{
	sift_scpool_append(&((ScopeObjectOutput *) arg)->pool, bytes, len);
}

void
sift_f2s_obj_read(void *arg, uint64 off, uint64 len, void *dst)
{
	sift_scpool_read(&((ScopeObjectOutput *) arg)->pool, off, len, dst);
}

uint64
sift_f2s_obj_limit(void)
{
	return sift_scope_inline_pool_cap((uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 8, 1));
}

static void
packed_close(PackedObjectOutput *packed, void (*close_file) (BufFile *volatile *))
{
	if (packed->file != NULL)
		close_file(&packed->file);
	else if (packed->bytes.data != NULL)
		pfree(packed->bytes.data);
	packed->bytes = (StringInfoData) {0};
}

/* The object in obj packed into chunks and written as the summary of scope ord; obj is closed before the packed bytes go to the relation */
SiftManifestScopeRef
sift_f2s_write_object(Relation rel, int ord, ScopeObjectOutput *obj, uint64 len, uint64 gen, uint32 nkeys,
					  uint32 smeta_flags, ScopeChunkReader *old_ctree, const bool *chunk_dirty, bool prebuilt, SiftPartDesc *part,
					  struct SiftDerivedBuild *build)
{
	SiftSecInput sections[2] = {{.tag = SEC_SCOPE_HDR,.flags = SIFT_SEC_FLAG_REQUIRED}};
	SiftSecInput *section = &sections[0];
	PackedObjectOutput *local = build != NULL ? palloc0(sizeof(*local)) : NULL;
	PackedObjectOutput *packed = palloc0(sizeof(PackedObjectOutput));
	SiftScopeSection raw = sift_scpool_section(&obj->pool);
	SiftScopeWrite pw = {.append = packed_append,.arg = packed,.read = packed_read,.write_at = packed_write_at,
		.mark = build != NULL ? packed_mark : NULL};
	SiftManifestScopeRef ref;
	MemoryContext cx = CurrentMemoryContext;

	const bool root_chunks = build == NULL && rel->rd_rel->relam != sift_catalog()->scope_am &&
		sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_1;

	pw.reference_reused = root_chunks;
	(void) len;
	if ((smeta_flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 &&
		RelationGetNumberOfBlocks(rel) > 0 && sift_meta_is_f2(rel) &&
		(sift_col_meta_read(rel).common.compat_flags & SIFT_F21_L1_MEAS_ONLY) == 0)
		sift_col_meta_upgrade_minor(rel, SIFT_F2_FMT_2_1, SIFT_F21_L1_MEAS_ONLY);
	packed->limit = obj->limit;
	initStringInfo(&packed->bytes);
	PG_TRY();
	{
		if (prebuilt)
			sift_scope_ctree_pack_prebuilt(&raw, &pw);
		else
			sift_scope_ctree_pack(&raw, &pw, old_ctree, chunk_dirty);
		sift_f2s_obj_close(obj);
		if (local != NULL)
		{
			SiftScopeWrite lw = {.append = packed_append,.arg = local};
			ScopeCowDir *dir;

			local->limit = packed->limit;
			initStringInfo(&local->bytes);
			dir = sift_scope_cow_write(rel, build, &pw, old_ctree, packed->spans, packed->nspans, &lw);
			sections[1] = (SiftSecInput) {.tag = SEC_SCOPE_COW_DIR,.flags = SIFT_SEC_FLAG_REQUIRED,
				.data = dir,.len = sift_scope_cow_size(dir->n)};
		}
		PackedObjectOutput *root = local != NULL ? local : packed;

		if (root->file != NULL)
		{
			section->len = BufFileSize(root->file);
			section->fill = sift_f2_scope_file_read;
			section->fill_arg = root->file;
		}
		else
		{
			section->data = root->bytes.data;
			section->len = root->bytes.len;
		}
		if (root_chunks && (pw.len >= SIFT_SCOPE_COMPACT_BYTES || (old_ctree != NULL && old_ctree->nextents != 0)))
			ref = sift_f2s_write_root(rel, ord, &pw, old_ctree, gen, nkeys, part);
		else
			ref = write_summary(rel, ord, sections, local != NULL ? 2 : 1, gen, nkeys, part);
		if (local != NULL)
			packed_close(local, sift_buffile_close);
		packed_close(packed, sift_buffile_close);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		sift_scpool_close_unwind(&obj->pool);
		packed_close(packed, sift_buffile_close_unwind);
		if (local != NULL)
			packed_close(local, sift_buffile_close_unwind);
		ReThrowError(e);
	}
	PG_END_TRY();
	pfree(packed);
	return ref;
}

/* The extents of the summaries the directory names now and the replaced ones hold: released by the commit that names their successors */
static SiftExtent *
replaced_extents(Relation rel, const SiftManifestScopeRef *refs, int nrefs, int *nrel)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			nold;
	SiftManifestScopeRef *old = sift_manifest_read_scopes(rel, &meta, &nold);
	SiftExtent *release = NULL;

	*nrel = 0;
	for (int i = 0, j = 0; i < nold && j < nrefs; i++)
	{
		const SiftManifestScopeRef *prev = &old[i];
		int			nb;
		SiftExtent *ext;
		SiftPart   *next;

		while (j < nrefs && refs[j].scope_ord < prev->scope_ord)
			j++;
		if (j == nrefs || refs[j].scope_ord != prev->scope_ord || !(prev->flags & SIFT_SCOPEREF_HELD) ||
			prev->header_blk == refs[j].header_blk)
			continue;
		next = sift_part_open(rel, refs[j].header_blk, refs[j].meta_gen, 0);
		ext = sift_scope_part_blocks(rel, sift_part_open(rel, prev->header_blk, prev->meta_gen, 0), next, false, &nb);
		release = release ? repalloc(release, (*nrel + nb) * sizeof(SiftExtent)) : palloc(nb * sizeof(SiftExtent));
		memcpy(release + *nrel, ext, nb * sizeof(SiftExtent));
		*nrel += nb;
	}
	return release;
}

SiftManifestScopeRef *
sift_f2s_expect_refs(Relation rel, int nscope)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *old = sift_manifest_read_scopes(rel, &meta, &n);
	SiftManifestScopeRef *cur = palloc0(Max(nscope, 1) * sizeof(SiftManifestScopeRef));

	for (int s = 0; s < nscope; s++)
		cur[s].scope_ord = (uint16) s;
	for (int i = 0; i < n; i++)
		if (old[i].scope_ord < nscope)
			cur[old[i].scope_ord] = old[i];
	return cur;
}

static SiftExtent *
refs_extents(Relation rel, const SiftManifestScopeRef *refs, const SiftManifestScopeRef *keep, int nrefs, int *nrel)
{
	SiftExtent *release = NULL;
	int			cap = 0;

	*nrel = 0;
	for (int i = 0; i < nrefs; i++)
	{
		int			nb;
		SiftExtent *ext;

		if (!(refs[i].flags & SIFT_SCOPEREF_HELD))
			continue;
		ext = sift_scope_part_blocks(rel, sift_part_open(rel, refs[i].header_blk, refs[i].meta_gen, 0),
									keep == NULL ? NULL : sift_part_open(rel, keep[i].header_blk, keep[i].meta_gen, 0),
									keep == NULL, &nb);
		if (nb == 0)
			continue;
		if (*nrel + nb > cap)
		{
			Size		need = (Size) (*nrel + nb);
			Size		limit = MaxAllocSize / sizeof(SiftExtent);
			Size		grown = Min(Max((Size) cap * 2, Max((Size) 8, need)), limit);

			cap = (int) Max(grown, need);
			release = release ? repalloc(release, (Size) cap * sizeof(SiftExtent)) : palloc((Size) cap * sizeof(SiftExtent));
		}
		memcpy(release + *nrel, ext, (Size) nb * sizeof(SiftExtent));
		*nrel += nb;
	}
	return release;
}

/* Publish the new summaries in scope order and release the blocks of the summaries (active or prebuilt) they replace in the same commit; returns true if any old extents were released */
bool
sift_f2s_commit_scopes(Relation rel, SiftManifestScopeRef *refs, int nrefs, volatile bool *committed)
{
	int			nrel;
	SiftExtent *release;

	if (nrefs == 0)
		return false;
	release = replaced_extents(rel, refs, nrefs, &nrel);
	SIFT_F2_GATE(SIFT_F2_GATE_SCOPE);
	(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {.update_scopes = refs,.nupdate_scopes = nrefs,.committed = committed,.release = release,.nrelease = nrel});
	sift_f2s_unnamed_named(rel);
	return nrel > 0;
}

static bool
scopes_match_expect(Relation rel, const SiftManifestScopeRef *expect, int nrefs)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	int			n;
	SiftManifestScopeRef *cur = sift_manifest_read_scopes(rel, &meta, &n);
	bool		ok = true;

	for (int i = 0; i < nrefs && ok; i++)
	{
		bool		found = (expect[i].flags == 0);

		for (int j = 0; j < n; j++)
			if (cur[j].scope_ord == expect[i].scope_ord)
			{
				found = expect[i].flags != 0 &&
					cur[j].flags == expect[i].flags &&
					cur[j].header_blk == expect[i].header_blk &&
					cur[j].meta_gen == expect[i].meta_gen;
				break;
			}
		ok = found;
	}
	if (cur != NULL)
		pfree(cur);
	return ok;
}

/* The blocks of summaries that no commit named go back to the free space map */
static void
release_made(Relation rel, SiftManifestScopeRef *refs, int nrefs)
{
	int			nmade = 0;
	SiftExtent *made = refs_extents(rel, refs, NULL, nrefs, &nmade);

	for (int i = 0; i < nrefs; i++)
		refs[i].flags = 0;
	if (nmade > 0)
		sift_fsm_release(rel, made, nmade, InvalidFullTransactionId);
	if (made != NULL)
		pfree(made);
}

void
sift_f2s_release_made_quiet(Relation rel, SiftManifestScopeRef *refs, int nrefs)
{
	if (refs == NULL || nrefs <= 0)
		return;
	SIFT_PG_TRY_QUIET();
	{
		release_made(rel, refs, nrefs);
	}
	SIFT_PG_CATCH_QUIET();
	{
		FlushErrorState();
		sift_fsm_note_orphans(&rel->rd_locator);
	}
	SIFT_PG_END_TRY_QUIET();
}

/* Compare-and-swap variant for concurrent scope refreshes: rejects stale summaries if another refresh committed first */
static bool
match_and_collect_expect(Relation rel, const SiftManifestScopeRef *expect, const SiftManifestScopeRef *refs, int nrefs, SiftExtent **release_out, int *nrel_out)
{
	volatile bool matched = false;
	SiftExtent *volatile release = NULL;
	int volatile nrel = 0;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		matched = scopes_match_expect(rel, expect, nrefs);
		if (matched)
			release = refs_extents(rel, expect, refs, nrefs, (int *) &nrel);
	}
	PG_FINALLY();
	{
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	*release_out = release;
	*nrel_out = nrel;
	return matched;
}

bool
sift_f2s_commit_scopes_cas(Relation rel, SiftManifestScopeRef *refs, const SiftManifestScopeRef *expect, int nrefs)
{
	int			nrel = 0;
	SiftExtent *volatile release = NULL;
	bool		matched = false;
	volatile bool applied = false;
	volatile bool committed = false;
	MemoryContext old_cx = CurrentMemoryContext;

	if (nrefs == 0)
		return true;
	PG_TRY();
	{
		matched = match_and_collect_expect(rel, expect, refs, nrefs, (SiftExtent **) &release, &nrel);
		if (matched)
		{
			applied = true;
			SIFT_F2_GATE(SIFT_F2_GATE_SCOPE);
			(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {.update_scopes = refs,.nupdate_scopes = nrefs,.expect_scopes = expect,.scope_applied = &applied,
				.committed = &committed,.release = release,.nrelease = nrel});
		}
		if (!applied)
			release_made(rel, refs, nrefs);
	}
	PG_CATCH();
	{
		ErrorData  *edata;

		MemoryContextSwitchTo(old_cx);
		edata = CopyErrorData();
		FlushErrorState();
		HOLD_INTERRUPTS();
		if (!(committed && applied))
		{
			sift_f2s_release_made_quiet(rel, refs, nrefs);
			sift_fsm_note_orphans(&rel->rd_locator);
		}
		RESUME_INTERRUPTS();
		ReThrowError(edata);
	}
	PG_END_TRY();
	if (release != NULL)
		pfree(release);
	sift_f2s_unnamed_named(rel);
	return applied;
}
