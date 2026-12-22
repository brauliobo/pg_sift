#include "postgres.h"

#include "col/f2/compact/transform_log.h"
#include "col/f2/derived/derived.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/chunk_cow.h"
#include "core/catalog.h"
#include "core/errctx.h"
#include "core/sift.h"
#include "core/tempfile.h"
#include "core/f2/meta.h"
#include "core/f2/fsm/fsm.h"
#include "core/horizon.h"
#include "core/maint/pace.h"
#include "core/maint/sched.h"
#include "core/memtrack.h"
#include "core/page_io.h"

/* Already ZSTD-packed chunk_tree output buffer: supports in-place write_at for header patching */
typedef struct PackedObjectOutput
{
	StringInfoData bytes;
	BufFile    *file;
	MemoryContext mcxt;
	uint64		limit;
	uint64		phys_len;
	uint64		borrowed_total;
	bool		file_at_end;
	const ScopeCowDir *prior;
	ScopeCowSpan *spans;
	uint64	   *span_borrowed;
	uint32		nspans;
	uint32		cap;
} PackedObjectOutput;

static uint64
logical_to_phys(const PackedObjectOutput *obj, uint64 off)
{
	uint32		lo = 0,
				hi = obj->nspans;

	if (obj->borrowed_total == 0)
		return off;
	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (obj->spans[mid].off + obj->spans[mid].len <= off)
			lo = mid + 1;
		else
			hi = mid;
	}
	Assert(lo == obj->nspans || off < obj->spans[lo].off || obj->spans[lo].part_gen == 0);
	return off - (lo > 0 ? obj->span_borrowed[lo - 1] : 0);
}

static void
packed_mark(void *arg, uint64 off, uint64 len, uint16 tag)
{
	PackedObjectOutput *obj = arg;

	while (len > 0)
	{
		const uint64 take = Min(len, SIFT_SCOPE_COW_TARGET_PACKED);

		if (obj->nspans == obj->cap)
		{
			const uint32 cap = sift_alloc_grow(obj->cap * sizeof(*obj->spans), (obj->nspans + 1) * sizeof(*obj->spans),
											   "scope chunk directory") / sizeof(*obj->spans);

			obj->spans = obj->spans == NULL ? MemoryContextAlloc(obj->mcxt, cap * sizeof(*obj->spans)) : repalloc_array(obj->spans, ScopeCowSpan, cap);
			obj->span_borrowed = obj->span_borrowed == NULL ? MemoryContextAlloc(obj->mcxt, cap * sizeof(*obj->span_borrowed)) :
				repalloc_array(obj->span_borrowed, uint64, cap);
			obj->cap = cap;
		}
		obj->spans[obj->nspans] = (ScopeCowSpan) {.off = off,.len = take,.tag = tag};
		obj->span_borrowed[obj->nspans] = obj->borrowed_total;
		obj->nspans++;
		off += take;
		len -= take;
	}
}

static bool
packed_mark_reused(void *arg, uint64 old_off, uint64 len, uint16 tag)
{
	PackedObjectOutput *obj = arg;
	const uint64 new_off = obj->phys_len + obj->borrowed_total;

	if (obj->prior == NULL || len == 0)
		return false;
	return sift_scope_cow_copy_spans(obj->prior, old_off, len, tag, new_off,
									 &obj->spans, &obj->span_borrowed, &obj->nspans, &obj->cap,
									 &obj->borrowed_total, obj->mcxt);
}

static void
packed_append(void *arg, const void *bytes, uint64 len)
{
	PackedObjectOutput *obj = arg;

	if (obj->file == NULL && (len > obj->limit || (uint64) obj->bytes.len > obj->limit - len))
	{
		MemoryContext old = MemoryContextSwitchTo(obj->mcxt);

		obj->file = BufFileCreateTemp(false);
		MemoryContextSwitchTo(old);
		BufFileWrite(obj->file, obj->bytes.data, obj->bytes.len);
		pfree(obj->bytes.data);
		obj->bytes = (StringInfoData) {0};
		obj->file_at_end = true;
	}
	if (obj->file != NULL)
	{
		if (!obj->file_at_end)
		{
			sift_f2_scope_file_seek(obj->file, obj->phys_len);
			obj->file_at_end = true;
		}
		BufFileWrite(obj->file, bytes, len);
	}
	else
		appendBinaryStringInfo(&obj->bytes, bytes, len);
	obj->phys_len += len;
}

static void
packed_read(void *arg, uint64 off, uint64 len, void *dst)
{
	PackedObjectOutput *obj = arg;
	const uint64 phys = logical_to_phys(obj, off);

	if (obj->file != NULL)
	{
		obj->file_at_end = false;
		sift_f2_scope_file_read(obj->file, phys, len, dst);
	}
	else
		memcpy(dst, obj->bytes.data + phys, len);
}

static void
packed_write_at(void *arg, uint64 off, const void *bytes, uint64 n)
{
	PackedObjectOutput *obj = arg;
	const uint64 phys = logical_to_phys(obj, off);

	if (obj->file != NULL)
	{
		obj->file_at_end = false;
		sift_f2_scope_file_seek(obj->file, phys);
		BufFileWrite(obj->file, bytes, (Size) n);
	}
	else
		memcpy(obj->bytes.data + phys, bytes, n);
}

void
sift_f2s_obj_init(ScopeObjectOutput *obj, uint64 limit)
{
	obj->limit = limit;
	sift_scpool_init_blk(&obj->pool, CurrentMemoryContext, limit, SIFT_SCOPE_SPILL_BLK, SIFT_SCOPE_SPILL_SLOTS);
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

static bool
scope_write_spent(void)
{
	return sift_maint_step_spent(sift_f2_step_budget());
}

static bool
scope_fits_inline(uint64 len)
{
	return MAXALIGN(len) <= SIFT_PAGE_PAYLOAD - sizeof(SiftPartHeaderData) - sizeof(SiftSecDirEntry);
}

static uint64
scope_part_cost(Relation rel, uint64 len, bool inline_section)
{
	const uint32 ninline = (SIFT_PAGE_PAYLOAD - sizeof(SiftPartHeaderData) - sizeof(SiftSecDirEntry)) / sizeof(SiftExtent);

	return sift_part_write_cost(rel, inline_section ? 0 : SIFT_PAYLOAD_PAGES(len), ninline);
}

static void
enable_measure_only(Relation rel, uint32 smeta_flags)
{
	uint64		add = (smeta_flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 ? SIFT_F21_L1_MEAS_ONLY : 0;
	uint16		minor;

	if (RelationGetNumberOfBlocks(rel) == 0 || !sift_meta_is_f2(rel))
		return;
	minor = sift_meta_resolve_minor(rel);
	if (smeta_flags & SIFT_SMETA_NATIVE_V3)
		add |= SIFT_F23_SCOPE_NATIVE;
	if (minor >= SIFT_F2_FMT_2_3 || (add & SIFT_F23_SCOPE_NATIVE))
	{
		uint16		need_minor = minor >= SIFT_F2_FMT_2_4 ? SIFT_F2_FMT_2_4 : SIFT_F2_FMT_2_3;

		add |= SIFT_F23_PAIR_JOURNAL | (minor >= SIFT_F2_FMT_2_4 ? SIFT_F24_SMP2 : 0);
		if (minor < need_minor || (sift_col_meta_read(rel).common.compat_flags & add) != add)
			sift_col_meta_upgrade_minor(rel, need_minor, add);
	}
	else if (add != 0 && (sift_col_meta_read(rel).common.compat_flags & add) != add)
		sift_col_meta_upgrade_minor(rel, SIFT_F2_FMT_2_1, add);
}

static SiftManifestScopeRef write_root(Relation rel, int ord, SiftScopeWrite *packed, ScopeChunkReader *old, uint64 gen,
									  uint32 nkeys, uint32 smeta_flags, SiftPartDesc *part, uint64 started, ScopeChunkTreeHdr tree);

static SiftManifestScopeRef
write_derived_root(const SiftScopeStorage *storage, int ord, SiftScopeWrite *packed, ScopeChunkReader *old,
				   PackedObjectOutput *obj, PackedObjectOutput *local, uint64 gen, uint32 nkeys, uint32 flags,
				   SiftPartDesc *part, uint64 started)
{
	Relation	rel = storage->summaries;
	SiftSecInput sections[2] = {{.tag = SEC_SCOPE_HDR,.flags = SIFT_SEC_FLAG_REQUIRED}};
	uint64		cost = 0;
	SiftScopeWrite lw = {.append = packed_append,.arg = local};
	ScopeCowDir *dir;

	local->limit = obj->limit;
	local->mcxt = obj->mcxt;
	if (!sift_f2s_reserve_publication(storage, started))
		return (SiftManifestScopeRef) {0};
	initStringInfo(&local->bytes);
	dir = sift_scope_cow_plan(rel, packed, old, obj->spans, obj->nspans, &lw, &cost);
	sections[0].len = lw.len;
	sections[1] = (SiftSecInput) {.tag = SEC_SCOPE_COW_DIR,.flags = SIFT_SEC_FLAG_REQUIRED,
		.len = sift_scope_cow_size(dir->n)};
	if (local->file != NULL)
		sections[0].fill = sift_f2_scope_file_read, sections[0].fill_arg = local->file;
	else
		sections[0].data = local->bytes.data;
	const uint64 pages = SIFT_PAYLOAD_PAGES(lw.len + MAXALIGN(sections[1].len));
	const uint32 ninline = (SIFT_PAGE_PAYLOAD - sizeof(SiftPartHeaderData) - sizeof(sections)) / sizeof(SiftExtent);

	cost += sift_part_write_cost(rel, pages, ninline) + storage->publication_cost;
	if (!sift_maint_step_can_write_since(sift_f2_step_budget(), cost, true, started))
		return (SiftManifestScopeRef) {0};
	const bool	f24 = sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_4;
	ScopeChunkTreeHdr tree = {0};

	packed->read(packed->arg, 0, sizeof(tree), &tree);
	const bool	opt_v2 = tree.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT;
	const uint64 compat = SIFT_F21_SCOPE_COW_V2 | SIFT_F23_PAIR_JOURNAL | SIFT_F24_REVERSE_DEP_POSTINGS |
		(f24 ? SIFT_F24_SMP2 : 0) | (opt_v2 ? SIFT_F25_SCOPE_OPT_SPLIT : 0) |
		((flags & SIFT_SMETA_L1_MEAS_ONLY) != 0 ? SIFT_F21_L1_MEAS_ONLY : 0) |
		((flags & SIFT_SMETA_NATIVE_V3) != 0 ? SIFT_F23_SCOPE_NATIVE : 0);

	sift_col_meta_upgrade_minor(rel, opt_v2 && sift_f25_write_allowed() ? SIFT_F2_FMT_2_5 : SIFT_F2_FMT_2_4, compat);
	if (gen == 0)
		gen = sift_manifest_new_gen(rel, 1);
	sift_scope_cow_write(rel, storage->build, packed, dir);
	if (storage->build != NULL)
		storage->build->cow_clean = true;
	sections[1].data = sift_scope_cow_encode(dir, &sections[1].len);
	{
		SiftPartDesc root_desc = {0};
		SiftManifestScopeRef out_ref = sift_f2s_write_sections(rel, ord, sections, lengthof(sections), gen, nkeys, &root_desc);

		if (part != NULL)
			*part = root_desc;
#ifdef SIFT_TESTING
		sift_f2_scope_chunk_stats.packed_temp_bytes = (int64) obj->phys_len;
		sift_f2_scope_chunk_stats.cow_bytes_written += (int64) root_desc.nbytes;
		elog(DEBUG1,
			 "scope derived cow: clean_reencoded=%lld early_spans=%lld late_spans=%lld "
			 "em_reused=%lld em_rebuilt=%lld em_cubes_reencoded=%lld "
			 "packed_temp=%lld written=%lld reused_chunks=%lld total_chunks=%lld rewritten_chunks=%lld",
			 (long long) sift_f2_scope_chunk_stats.clean_payload_bytes_reencoded,
			 (long long) sift_f2_scope_chunk_stats.cow_spans_reused_early,
			 (long long) sift_f2_scope_chunk_stats.cow_spans_deduped_late,
			 (long long) sift_f2_scope_chunk_stats.em_spans_reused_early,
			 (long long) sift_f2_scope_chunk_stats.em_spans_rebuilt,
			 (long long) sift_f2_scope_chunk_stats.em_cubes_reencoded,
			 (long long) sift_f2_scope_chunk_stats.packed_temp_bytes,
			 (long long) sift_f2_scope_chunk_stats.cow_bytes_written,
			 (long long) sift_f2_scope_chunk_stats.last_reused_chunks,
			 (long long) sift_f2_scope_chunk_stats.last_total_chunks,
			 (long long) sift_f2_scope_chunk_stats.scope_chunks_rewritten);
#endif
		return out_ref;
	}
}

bool
sift_f2s_reserve_publication(const SiftScopeStorage *storage, uint64 started)
{
	const uint64 min_cost = scope_part_cost(storage->summaries, 1, true) + storage->publication_cost;

	return !sift_maint_step_active() ||
		sift_maint_step_can_reserve_since(sift_f2_step_budget(), min_cost, true, started);
}

/* The object in obj packed into chunks and written as the summary of scope ord; obj is closed before the packed bytes go to the relation */
SiftManifestScopeRef
sift_f2s_write_object(const SiftScopeStorage *storage, int ord, ScopeObjectOutput *obj, uint64 gen, uint32 nkeys,
					  uint32 smeta_flags, ScopeChunkReader *old_ctree, const bool *chunk_dirty, bool prebuilt, SiftPartDesc *part, uint64 started)
{
	Relation rel = storage->summaries;
	SiftDerivedBuild *build = storage->build;
	SiftSecInput section = {.tag = SEC_SCOPE_HDR,.flags = SIFT_SEC_FLAG_REQUIRED};
	PackedObjectOutput *local;
	PackedObjectOutput *packed;
	SiftScopeSection raw = sift_scpool_section(&obj->pool);
	SiftScopeWrite pw = {.append = packed_append, .read = packed_read, .write_at = packed_write_at, .stop = scope_write_spent,
		.mark = build != NULL ? packed_mark : NULL,
		.mark_reused = (build != NULL && old_ctree != NULL && old_ctree->cow != NULL) ? packed_mark_reused : NULL};
	SiftManifestScopeRef ref = {0};
	MemoryContext cx = CurrentMemoryContext;

	if (!sift_f2s_reserve_publication(storage, started))
	{
		sift_f2s_obj_close(obj);
		return ref;
	}
	local = build != NULL ? palloc0(sizeof(*local)) : NULL;
	packed = palloc0(sizeof(PackedObjectOutput));
	pw.arg = packed;

	const bool cow = build == NULL && rel->rd_rel->relam != sift_catalog()->scope_am && sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_1;

	pw.reference_reused = cow;
	packed->limit = Max(obj->limit, sift_scope_inline_pool_cap((uint64) sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 2, 1)));
	packed->mcxt = cx;
	packed->prior = old_ctree != NULL ? old_ctree->cow : NULL;
	initStringInfo(&packed->bytes);
	PG_TRY();
	{
		const bool complete = prebuilt ? sift_scope_ctree_pack_prebuilt(&raw, &pw) : sift_scope_ctree_pack(&raw, &pw, old_ctree, chunk_dirty);

		sift_f2s_obj_close(obj);
		if (complete && local != NULL)
			ref = write_derived_root(storage, ord, &pw, old_ctree, packed, local, gen, nkeys, smeta_flags, part, started);
		else if (complete)
		{
			ScopeChunkTreeHdr tree;

			pw.read(pw.arg, 0, sizeof(tree), &tree);
			const uint64 header_bytes = (uint64) (tree.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT ? SIFT_SCOPE_EXTENT_SLOTS_OPT_SPLIT(tree.nchunks) : SIFT_SCOPE_EXTENT_SLOTS(tree.nchunks)) * BLCKSZ;

			const uint64 root_min_bytes = prebuilt ? 2 * header_bytes : Min(2 * SIFT_SCOPE_COMPACT_BYTES, 2 * header_bytes);

			if (cow && (pw.len >= Max(SIFT_SCOPE_COMPACT_BYTES, root_min_bytes) || (old_ctree != NULL && old_ctree->nextents != 0)))
				ref = write_root(rel, ord, &pw, old_ctree, gen, nkeys, smeta_flags, part, started, tree);
			else if (sift_maint_step_can_write_since(sift_f2_step_budget(),
						   scope_part_cost(rel, pw.len, packed->file == NULL && scope_fits_inline(pw.len)) + storage->publication_cost, true, started))
			{
				enable_measure_only(rel, smeta_flags);
				if (tree.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT)
					sift_col_meta_upgrade_minor(rel, sift_f25_write_allowed() ? SIFT_F2_FMT_2_5 : SIFT_F2_FMT_2_4, SIFT_F25_SCOPE_OPT_SPLIT);
				if (gen == 0)
					gen = sift_manifest_new_gen(rel, 1);
				section.len = pw.len;
				if (packed->file != NULL)
					section.fill = sift_f2_scope_file_read, section.fill_arg = packed->file;
				else
					section.data = packed->bytes.data;
				ref = sift_f2s_write_summary(rel, ord, &section, gen, nkeys, part);
			}
		}
		if (local != NULL)
			packed_close(local, sift_buffile_close);
		packed_close(packed, sift_buffile_close);
	}
	PG_CATCH();
	{
		ErrorData  *e = sift_error_take(cx);

		sift_scpool_close_unwind(&obj->pool);
		if (local != NULL)
			packed_close(local, sift_buffile_close_unwind);
		packed_close(packed, sift_buffile_close_unwind);
		sift_error_rethrow(e);
	}
	PG_END_TRY();
	if (local != NULL)
		pfree(local);
	pfree(packed);
	return ref;
}

bool
sift_f2s_publish_borrowed_object(const SiftScopeStorage *storage, int ord, const SiftScopeMeta *old,
								 ScopeObjectOutput *out, uint32 smeta_flags, bool allow_borrow,
								 SiftManifestScopeRef *ref, SiftPartDesc *summary, uint64 started)
{
	bool	   *chunk_dirty = NULL;
	bool		written = false;

	if (old->chunk_reader != NULL && allow_borrow)
	{
		const ScopeChunkReader *ocr = (const ScopeChunkReader *) old->chunk_reader;

		chunk_dirty = palloc0(sizeof(bool) * Max(ocr->hdr.nchunks, 1));
	}
	if (sift_maint_step_lock_waiter())
	{
		sift_f2s_obj_close(out);
		*ref = (SiftManifestScopeRef) {0};
	}
	else
	{
		*ref = sift_f2s_write_object(storage, ord, out, 0, old->hdr.nkeys, smeta_flags,
									 (ScopeChunkReader *) old->chunk_reader, chunk_dirty, false, summary, started);
		written = true;
	}
	if (chunk_dirty != NULL)
		pfree(chunk_dirty);
	return written;
}

#define SIFT_SCOPE_ROOT_MAGIC	0x53435232U

typedef struct ScopeRootHeader
{
	uint32		magic;
	uint32		nextents;
	uint32		crc;
	uint32		reserved;
	uint64		owner_gen;
	uint64		first_gen;
} ScopeRootHeader;

static uint32
root_crc(const ScopeRootHeader *hdr, const ScopeChunkExtent *exts)
{
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	COMP_CRC32C(crc, &hdr->owner_gen, sizeof(hdr->owner_gen));
	COMP_CRC32C(crc, &hdr->first_gen, sizeof(hdr->first_gen));
	COMP_CRC32C(crc, exts, hdr->nextents * sizeof(*exts));
	FIN_CRC32C(crc);
	return crc;
}

static ScopeRootHeader
read_root(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, ScopeChunkExtent **out)
{
	ScopeRootHeader hdr;
	uint32		len;

	if (sec->len < sizeof(hdr))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Truncated scope root.");
	sift_part_read_section_bytes(rel, part, sec, 0, sizeof(hdr), &hdr);
	if (hdr.magic != SIFT_SCOPE_ROOT_MAGIC || hdr.nextents < SIFT_SCOPE_EXTENT_SLOTS_V4(1) ||
		hdr.nextents > SIFT_SCOPE_EXTENT_SLOTS_OPT_SPLIT(SIFT_SCOPE_CTREE_MAX_CHUNKS) || hdr.first_gen == 0 || hdr.owner_gen == 0)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Invalid scope root.");
	len = hdr.nextents * sizeof(ScopeChunkExtent);
	if (sizeof(hdr) + len > sec->len)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Truncated scope extent directory.");
	*out = palloc(len);
	sift_part_read_section_bytes(rel, part, sec, sizeof(hdr), len, *out);
	if (root_crc(&hdr, *out) != hdr.crc)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Scope extent directory checksum mismatch.");
	return hdr;
}

uint32
sift_scope_root_read(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, ScopeChunkExtent **out, uint32 *count)
{
	const ScopeRootHeader hdr = read_root(rel, part, sec, out);

	*count = hdr.nextents;
	return sizeof(hdr) + hdr.nextents * sizeof(ScopeChunkExtent);
}

SiftPart *
sift_scope_extent_open(Relation rel, const ScopeChunkExtent *ext)
{
	SiftPart   *part = sift_part_open(rel, ext->header_blk, ext->chunk_gen, 0);
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_SCOPE_CHUNK);

	if (sec == NULL || sec->len != ext->len || part->hdr.total_extents != ext->extent_count)
		SIFT_SEG_CORRUPT(rel, ext->chunk_gen, "Invalid scope chunk extent.");
	return part;
}

void
sift_scope_extent_read(ScopeChunkReader *r, uint64 off, uint64 len, void *dst)
{
	const uint32 slot = sift_scope_extent_slot(off);
	const uint32 local = (uint32) off;
	ScopeExtentReader *reader = &r->extent_readers[slot % lengthof(r->extent_readers)];
	SiftPart   *part;

	if (slot >= r->nextents || r->extents[slot].len == 0 || !sift_range_within(local, len, r->extents[slot].len))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope extent read out of range.");
	if (reader->part == NULL || reader->slot != slot)
	{
		MemoryContext old;

		if (reader->cx == NULL)
			reader->cx = sift_mem_allocset_create(r->cx, "sift scope extent reader");
		else
		{
			reader->part = NULL;
			MemoryContextReset(reader->cx);
		}
		old = MemoryContextSwitchTo(reader->cx);
		reader->part = sift_scope_extent_open(r->rel, &r->extents[slot]);
		reader->slot = slot;
		MemoryContextSwitchTo(old);
	}
	part = reader->part;
	part->read_uncached = r->verify;
	sift_part_read_section_bytes(r->rel, part, sift_part_section(part, SEC_SCOPE_CHUNK), local, len, dst);
}

typedef struct ScopePackedSlice
{
	SiftScopeWrite *packed;
	uint64		start;
} ScopePackedSlice;

static void
fill_slice(void *arg, uint64 off, uint64 len, char *dst)
{
	ScopePackedSlice *slice = arg;

	slice->packed->read(slice->packed->arg, slice->start + off, len, dst);
}

#ifdef SIFT_TESTING
static void
note_written_part(const SiftPart *part)
{
	uint64		blocks = 1 + part->nextlist_pages;

	for (uint32 i = 0; i < part->hdr.total_extents; i++)
		blocks += part->extents[i].nblocks;
	sift_f2_scope_chunk_stats.extent_bytes_written += blocks * BLCKSZ;
}
#endif

static void
store_extent(Relation rel, int ord, uint64 gen, uint32 slot, ScopeChunkExtent *extents,
			 SiftScopeWrite *packed, ScopeChunkReader *old, uint64 *off, uint64 len)
{
	if (len == 0)
	{
		*off = 0;
		return;
	}
	if (*off & SIFT_SCOPE_EXTENT_BIT)
	{
		uint32		prev = sift_scope_extent_slot(*off);

		SIFT_INVARIANT(old != NULL && prev < old->nextents && old->extents[prev].len == len, "invalid scope chunk reuse");
		extents[slot] = old->extents[prev];
#ifdef SIFT_TESTING
		sift_f2_scope_chunk_stats.extent_reuses++;
#endif
	}
	else
	{
		ScopePackedSlice slice = {.packed = packed,.start = *off};
		SiftSecInput sec = {.tag = SEC_SCOPE_CHUNK,.flags = SIFT_SEC_FLAG_REQUIRED,.len = len,.fill = fill_slice,.fill_arg = &slice};
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope extent write");
		MemoryContext prev = MemoryContextSwitchTo(cx);
		SiftManifestScopeRef ref;
		const SiftPart *part;

		if (scope_fits_inline(len))
		{
			char	   *bytes = palloc(len);

			fill_slice(&slice, 0, len, bytes);
			sec.data = bytes;
			sec.fill = NULL;
		}
		ref = sift_f2s_write_summary(rel, ord, &sec, gen + slot, 0, NULL);
#ifdef SIFT_TESTING
		sift_f2_scope_chunk_stats.extent_writes++;
		sift_f2_scope_chunk_stats.extent_payload_written += len;
#endif
		part = sift_part_open(rel, ref.header_blk, ref.meta_gen, 0);
#ifdef SIFT_TESTING
		note_written_part(part);
#endif
		extents[slot] = (ScopeChunkExtent) {ref.meta_gen, len, ref.header_blk, part->hdr.total_extents};
		MemoryContextSwitchTo(prev);
		MemoryContextDelete(cx);
	}
	*off = SIFT_SCOPE_EXTENT_BIT | ((uint64) slot << 32);
}

typedef struct ScopeRootOutput
{
	ScopeRootHeader hdr;
	ScopeChunkExtent *extents;
	SiftScopeWrite *packed;
} ScopeRootOutput;

static void
fill_root(void *arg, uint64 off, uint64 len, char *dst)
{
	ScopeRootOutput *root = arg;
	const uint64 ext_len = root->hdr.nextents * sizeof(ScopeChunkExtent);
	const uint64 prefix = sizeof(root->hdr) + ext_len;

	if (off < sizeof(root->hdr))
	{
		uint64		n = Min(len, sizeof(root->hdr) - off);

		memcpy(dst, (const char *) &root->hdr + off, n);
		off += n;
		dst += n;
		len -= n;
	}
	if (len > 0 && off < prefix)
	{
		uint64		n = Min(len, prefix - off);

		memcpy(dst, (const char *) root->extents + off - sizeof(root->hdr), n);
		off += n;
		dst += n;
		len -= n;
	}
	if (len > 0)
		root->packed->read(root->packed->arg, off - prefix, len, dst);
}

static uint64
new_extent_cost(Relation rel, uint64 off, uint64 len)
{
	return len == 0 || (off & SIFT_SCOPE_EXTENT_BIT) != 0 ? 0 : scope_part_cost(rel, len, scope_fits_inline(len));
}

static SiftManifestScopeRef
write_root(Relation rel, int ord, SiftScopeWrite *packed, ScopeChunkReader *old, uint64 gen,
		   uint32 nkeys, uint32 smeta_flags, SiftPartDesc *part, uint64 started, ScopeChunkTreeHdr tree)
{
	ScopeRootOutput root = {.hdr = {.magic = SIFT_SCOPE_ROOT_MAGIC},.packed = packed};
	ScopeKeyRangeChunk *chunks = palloc(tree.nchunks * sizeof(*chunks));
	const uint64 aux_at = tree.chunks_off + tree.nchunks * sizeof(*chunks) + 5 * sizeof(uint64) + sizeof(int);
	const uint64 opt_at = aux_at + 5 * sizeof(uint64);
	uint64		aux[2][2];
	const int	nopt = tree.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT ? 3 : (tree.version >= SIFT_SCOPE_CTREE_VER ? 2 : 0);
	ScopePackedRange opt_rng[3] = {{0}, {0}, {0}};
	SiftSecInput sec = {.tag = SEC_SCOPE_ROOT,.flags = SIFT_SEC_FLAG_REQUIRED,.fill = fill_root,.fill_arg = &root};

	root.hdr.nextents = tree.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT ? SIFT_SCOPE_EXTENT_SLOTS_OPT_SPLIT(tree.nchunks) : SIFT_SCOPE_EXTENT_SLOTS(tree.nchunks);
	sec.len = sizeof(root.hdr) + root.hdr.nextents * sizeof(*root.extents) + tree.hot_hdr_off + tree.hot_hdr_len;
	packed->read(packed->arg, tree.chunks_off, tree.nchunks * sizeof(*chunks), chunks);
	for (int i = 0; i < lengthof(aux); i++)
		packed->read(packed->arg, aux_at + i * 3 * sizeof(uint64), sizeof(aux[i]), aux[i]);
	if (nopt > 0)
		packed->read(packed->arg, opt_at, (uint64) nopt * sizeof(opt_rng[0]), opt_rng);
	if (sift_maint_step_active())
	{
		uint64		cost = scope_part_cost(rel, sec.len, false) + new_extent_cost(rel, tree.reserved[0], tree.reserved[1]);

		for (uint32 c = 0; c < tree.nchunks; c++)
			cost += new_extent_cost(rel, chunks[c].hot_off, chunks[c].hot_len) + new_extent_cost(rel, chunks[c].cold_off, chunks[c].cold_len);
		for (int i = 0; i < lengthof(aux); i++)
			cost += new_extent_cost(rel, aux[i][0], aux[i][1]);
		for (int i = 0; i < nopt; i++)
			cost += new_extent_cost(rel, opt_rng[i].blob_off, opt_rng[i].blob_len);
		if (!sift_maint_step_can_write_since(sift_f2_step_budget(), cost, true, started))
		{
			pfree(chunks);
			return (SiftManifestScopeRef) {0};
		}
	}
	enable_measure_only(rel, smeta_flags);
	if (gen == 0)
		gen = sift_manifest_new_gen(rel, 1);
	root.hdr.owner_gen = gen;
	root.hdr.first_gen = sift_manifest_new_gen(rel, root.hdr.nextents);
	root.extents = palloc0(root.hdr.nextents * sizeof(*root.extents));
	if (sift_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_3 &&
		(sift_col_meta_read(rel).common.compat_flags & SIFT_F23_PAIR_JOURNAL) == 0)
		sift_col_meta_upgrade_minor(rel, SIFT_F2_FMT_2_3, SIFT_F23_PAIR_JOURNAL);
	for (uint32 c = 0; c < tree.nchunks; c++)
	{
		ScopeKeyRangeChunk *ch = &chunks[c];

		store_extent(rel, ord, root.hdr.first_gen, 2 * c, root.extents, packed, old, &ch->hot_off, ch->hot_len);
		store_extent(rel, ord, root.hdr.first_gen, 2 * c + 1, root.extents, packed, old, &ch->cold_off, ch->cold_len);
	}
	packed->write_at(packed->arg, tree.chunks_off, chunks, tree.nchunks * sizeof(*chunks));
	for (int i = 0; i < lengthof(aux); i++)
	{
		store_extent(rel, ord, root.hdr.first_gen, 2 * tree.nchunks + i, root.extents, packed, old, &aux[i][0], aux[i][1]);
		packed->write_at(packed->arg, aux_at + i * 3 * sizeof(uint64), aux[i], sizeof(aux[i]));
	}
	store_extent(rel, ord, root.hdr.first_gen, 2 * tree.nchunks + 2, root.extents, packed, old, &tree.reserved[0], tree.reserved[1]);
	if (nopt > 0)
	{
		for (int i = 0; i < nopt; i++)
			store_extent(rel, ord, root.hdr.first_gen, 2 * tree.nchunks + 3 + i, root.extents, packed, old, &opt_rng[i].blob_off, opt_rng[i].blob_len);
		packed->write_at(packed->arg, opt_at, opt_rng, (uint64) nopt * sizeof(opt_rng[0]));
	}
	if (tree.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT)
		sift_col_meta_upgrade_minor(rel, sift_f25_write_allowed() ? SIFT_F2_FMT_2_5 : SIFT_F2_FMT_2_4, SIFT_F25_SCOPE_OPT_SPLIT);
	packed->write_at(packed->arg, 0, &tree, sizeof(tree));
	root.hdr.crc = root_crc(&root.hdr, root.extents);
	SiftManifestScopeRef ref = sift_f2s_write_summary(rel, ord, &sec, gen, nkeys, part);

#ifdef SIFT_TESTING
	sift_f2_scope_chunk_stats.root_payload_written += sec.len;
	note_written_part(sift_part_open(rel, ref.header_blk, ref.meta_gen, 0));
#endif
	return ref;
}

SiftManifestScopeRef
sift_f2s_write_root_header(Relation rel, int ord, ScopeChunkReader *old, const ScopeChunkTreeHdr *tree,
							   const char *hot, uint64 gen, uint32 nkeys)
{
	StringInfoData image;
	SiftSecInput sec = {.tag = SEC_SCOPE_ROOT,.flags = SIFT_SEC_FLAG_REQUIRED};
	const uint32 prefix = old->hdr.hot_hdr_off;
	char	   *bytes;
	ScopeRootHeader hdr;

	initStringInfo(&image);
	enlargeStringInfo(&image, old->root_prefix + prefix);
	bytes = image.data;
	sift_part_read_section_bytes(rel, old->part, old->sec, 0, old->root_prefix + prefix, bytes);
	memcpy(&hdr, bytes, sizeof(hdr));
	hdr.crc = root_crc(&hdr, old->extents);
	memcpy(bytes, &hdr, sizeof(hdr));
	memcpy(bytes + sizeof(hdr), old->extents, hdr.nextents * sizeof(*old->extents));
	memcpy(bytes + old->root_prefix, tree, sizeof(*tree));
	image.len = old->root_prefix + prefix;
	appendBinaryStringInfo(&image, hot, tree->hot_hdr_len);
	sec.data = image.data;
	sec.len = image.len;
	return sift_f2s_write_summary(rel, ord, &sec, gen, nkeys, NULL);
}

typedef struct ScopeRootHdrWrite
{
	Relation	rel;
	uint32		ord;
	ScopeChunkReader *r;
	const void *hdr;
	const void *hot;
	uint64		gen;
	uint32		nrows;
	SiftManifestScopeRef upd;
} ScopeRootHdrWrite;

static void
scope_root_hdr_write_cb(void *arg)
{
	ScopeRootHdrWrite *w = (ScopeRootHdrWrite *) arg;

	w->upd = sift_f2s_write_root_header(w->rel, w->ord, w->r, w->hdr, w->hot, w->gen, w->nrows);
}

bool
sift_f2_scope_move_chunk(Relation rel, int ord, uint32 slot, uint64 gen, BlockNumber header, BlockNumber cut,
						 const SiftExtent *to, int nto, const SiftExtent *root_to, int nroot_to)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope chunk move");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftColMetaPageData meta;
	SiftManifestScopeRef *refs;
	int			nrefs;
	SiftScopeMeta *m = palloc_object(SiftScopeMeta);
	volatile bool opened = false;
	volatile bool consumed = false;
	volatile bool applied = false;

	sift_horizon_vacuum_read_begin(rel);
	PG_TRY();
	{
		meta = sift_col_meta_read(rel);
		refs = sift_manifest_read_scopes(rel, &meta, &nrefs);
		for (int i = 0; i < nrefs; i++)
		{
			SiftManifestScopeRef cur = refs[i];
			const SiftPart *part;
			ScopeChunkReader *r;
			ScopeChunkExtent *ext;
			SiftPartMove mv;
			SiftManifestScopeRef upd;
			SiftExtVec release;
			char	   *hot;

			if (cur.scope_ord != ord || !(cur.flags & SIFT_SCOPEREF_ACTIVE))
				continue;
			part = sift_part_open(rel, cur.header_blk, cur.meta_gen, 0);
			opened = sift_f2_scope_open_part(rel, part, m, SIFT_SMETA_OPEN_LAZY_TOPK);
			if (!opened)
				break;
			r = m->chunk_reader;
			if (slot >= r->nextents)
				break;
			ext = &r->extents[slot];
			uint64		root_blocks = 0;
			uint64		reserved = 0;

			for (uint32 j = 0; j < part->hdr.total_extents; j++)
				root_blocks += part->extents[j].nblocks;
			for (int j = 0; j < nroot_to; j++)
				reserved += root_to[j].nblocks;
			if (ext->chunk_gen != gen || ext->header_blk != header || root_blocks != reserved)
				break;

			sift_f2s_unnamed_written(rel);
			mv = sift_part_move_tail(rel, sift_scope_extent_open(rel, ext), cut, to, nto);
			ext->header_blk = mv.header_blk;
			ext->extent_count = sift_part_open(rel, mv.header_blk, gen, 0)->hdr.total_extents;
			hot = palloc(r->hdr.hot_hdr_len);
			sift_scope_ctree_packed_read(r, r->hdr.hot_hdr_off, r->hdr.hot_hdr_len, hot);
			{
				ScopeRootHdrWrite w = {
					.rel = rel,
					.ord = ord,
					.r = r,
					.hdr = &r->hdr,
					.hot = hot,
					.gen = sift_manifest_new_gen(rel, 1),
					.nrows = (uint32) part->hdr.nrows
				};

				sift_tail_write_preferred(rel, root_to, nroot_to, scope_root_hdr_write_cb, &w);
				upd = w.upd;
			}
			consumed = true;
			release.ext = sift_part_blocks(part, &release.n);
			release.cap = release.n;
			for (int j = 0; j < mv.nfreed; j++)
				sift_ext_vec_add(&release, &mv.freed[j]);
			(void) sift_manifest_commit_directory(rel, &(SiftManifestEdit) {.update_scopes = &upd,.nupdate_scopes = 1,
				.expect_scopes = &cur,.scope_applied = &applied,.release = release.ext,.nrelease = release.n});
			if (!applied)
			{
				int			nmade;
				SiftExtent *made = sift_part_blocks(sift_part_open(rel, upd.header_blk, upd.meta_gen, 0), &nmade);

				sift_fsm_release(rel, made, nmade, InvalidFullTransactionId);
				sift_fsm_release(rel, mv.made, mv.nmade, InvalidFullTransactionId);
			}
			sift_f2s_unnamed_named(rel);
			break;
		}
	}
	PG_FINALLY();
	{
		MemoryContextSwitchTo(old);
		if (opened)
			sift_scope_meta_close(m);
		MemoryContextDelete(cx);
		sift_horizon_vacuum_read_end(rel);
	}
	PG_END_TRY();
	if (!consumed)
	{
		if (nto > 0)
			sift_fsm_release(rel, to, nto, InvalidFullTransactionId);
		if (nroot_to > 0)
			sift_fsm_release(rel, root_to, nroot_to, InvalidFullTransactionId);
	}
	return applied;
}

static inline uint32
extent_hash_slot(BlockNumber blk, uint64 gen, uint32 mask)
{
	uint64		h = (gen * UINT64_C(0x9E3779B97F4A7C15)) ^ ((uint64) blk * UINT64_C(0xBF58476D1CE4E5B9));

	return (uint32) ((h ^ (h >> 32)) & mask);
}

static bool
extent_retained(const ScopeChunkExtent *ext, const ScopeChunkExtent *kept, const uint32 *kept_htab, uint32 kept_mask)
{
	if (kept_htab == NULL)
		return false;
	for (uint32 at = extent_hash_slot(ext->header_blk, ext->chunk_gen, kept_mask); kept_htab[at] != 0; at = (at + 1) & kept_mask)
	{
		const ScopeChunkExtent *k = &kept[kept_htab[at] - 1];

		if (k->header_blk == ext->header_blk && k->chunk_gen == ext->chunk_gen)
			return true;
	}
	return false;
}

SiftExtent *
sift_scope_part_blocks(Relation rel, const SiftPart *part, const SiftPart *keep, bool owned_only, int *n)
{
	SiftExtent *xext = NULL;
	int			xn = 0;

	if (!owned_only && sift_transform_part_blocks(rel, part, keep, &xext, &xn))
	{
		*n = xn;
		return xext;
	}
	SiftExtent *blocks = sift_part_blocks(part, n);
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_SCOPE_ROOT);
	const SiftSecDirEntry *new_sec = keep == NULL ? NULL : sift_part_section(keep, SEC_SCOPE_ROOT);
	ScopeChunkExtent *extents, *kept = NULL;
	uint32		nkept = 0;
	uint32	   *kept_htab = NULL;
	uint32		kept_mask = 0;
	ScopeRootHeader hdr;
	SiftExtVec	vec = {.ext = blocks,.n = *n,.cap = *n};
	MemoryContext cx;

	if (sec == NULL)
		return blocks;
	hdr = read_root(rel, part, sec, &extents);
	if (new_sec != NULL)
		(void) sift_scope_root_read(rel, keep, new_sec, &kept, &nkept);
	if (nkept > 0)
	{
		uint32		cap = 16;

		while (cap < nkept * 2)
			cap *= 2;
		kept_mask = cap - 1;
		kept_htab = palloc0((Size) cap * sizeof(uint32));
		for (uint32 i = 0; i < nkept; i++)
			if (kept[i].len > 0)
			{
				uint32		at = extent_hash_slot(kept[i].header_blk, kept[i].chunk_gen, kept_mask);

				while (kept_htab[at] != 0)
					at = (at + 1) & kept_mask;
				kept_htab[at] = i + 1;
			}
	}
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope extent blocks");
	for (uint32 i = 0; i < hdr.nextents; i++)
	{
		const ScopeChunkExtent *ext = &extents[i];

		if (ext->len > 0 && (!owned_only || (hdr.owner_gen == part->hdr.part_gen && ext->chunk_gen == hdr.first_gen + i)) && !extent_retained(ext, kept, kept_htab, kept_mask))
		{
			int			nb;
			MemoryContext prev = MemoryContextSwitchTo(cx);
			SiftExtent *data = sift_part_blocks(sift_scope_extent_open(rel, ext), &nb);

			MemoryContextSwitchTo(prev);
			for (int j = 0; j < nb; j++)
				sift_ext_vec_add(&vec, &data[j]);
			MemoryContextReset(cx);
		}
	}
	MemoryContextDelete(cx);
	pfree(extents);
	if (kept_htab != NULL)
		pfree(kept_htab);
	if (kept != NULL)
		pfree(kept);
	*n = vec.n;
	return vec.ext;
}
