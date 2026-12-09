#include "postgres.h"

#include "col/f2/scope/build_int.h"
#include "core/catalog.h"
#include "core/sift.h"
#include "core/tempfile.h"
#include "core/f2/meta.h"
#include "core/f2/fsm/fsm.h"
#include "core/horizon.h"
#include "core/memtrack.h"
#include "core/page_io.h"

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
	if (hdr.magic != SIFT_SCOPE_ROOT_MAGIC || hdr.nextents < SIFT_SCOPE_EXTENT_SLOTS(1) ||
		hdr.nextents > SIFT_SCOPE_EXTENT_SLOTS(SIFT_SCOPE_CTREE_MAX_CHUNKS) || hdr.first_gen == 0 || hdr.owner_gen == 0)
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
	SiftPart   *part;

	if (slot >= r->nextents || r->extents[slot].len == 0 || !sift_range_within(local, len, r->extents[slot].len))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope extent read out of range.");
	if (r->extent_parts[slot] == NULL)
	{
		MemoryContext old = MemoryContextSwitchTo(r->cx);

		r->extent_parts[slot] = sift_scope_extent_open(r->rel, &r->extents[slot]);
		MemoryContextSwitchTo(old);
	}
	part = r->extent_parts[slot];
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

		if (MAXALIGN(len) <= SIFT_PAGE_PAYLOAD - sizeof(SiftPartHeaderData) - sizeof(SiftSecDirEntry))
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

static void
store_aux_extent(Relation rel, int ord, uint64 gen, uint32 slot, ScopeChunkExtent *extents, SiftScopeWrite *packed, ScopeChunkReader *old, uint64 at)
{
	uint64		image[2];

	packed->read(packed->arg, at, sizeof(image), image);
	store_extent(rel, ord, gen, slot, extents, packed, old, &image[0], image[1]);
	packed->write_at(packed->arg, at, image, sizeof(image));
}

SiftManifestScopeRef
sift_f2s_write_root(Relation rel, int ord, SiftScopeWrite *packed, ScopeChunkReader *old, uint64 gen, uint32 nkeys, SiftPartDesc *part)
{
	ScopeChunkTreeHdr tree;
	ScopeRootOutput root = {.hdr = {.magic = SIFT_SCOPE_ROOT_MAGIC},.packed = packed};
	ScopeKeyRangeChunk *chunks;
	uint64		aux_at;
	SiftSecInput sec = {.tag = SEC_SCOPE_ROOT,.flags = SIFT_SEC_FLAG_REQUIRED,.fill = fill_root,.fill_arg = &root};

	packed->read(packed->arg, 0, sizeof(tree), &tree);
	root.hdr.nextents = SIFT_SCOPE_EXTENT_SLOTS(tree.nchunks);
	root.hdr.owner_gen = gen;
	root.hdr.first_gen = sift_manifest_new_gen(rel, root.hdr.nextents);
	root.extents = palloc0(root.hdr.nextents * sizeof(ScopeChunkExtent));
	chunks = palloc(tree.nchunks * sizeof(*chunks));
	packed->read(packed->arg, tree.chunks_off, tree.nchunks * sizeof(*chunks), chunks);
	if (sift_meta_resolve_minor(rel) < SIFT_F2_FMT_2_2)
		sift_col_meta_upgrade_minor(rel, SIFT_F2_FMT_2_2, 0);
	for (uint32 c = 0; c < tree.nchunks; c++)
	{
		ScopeKeyRangeChunk *ch = &chunks[c];

		store_extent(rel, ord, root.hdr.first_gen, 2 * c, root.extents, packed, old, &ch->hot_off, ch->hot_len);
		store_extent(rel, ord, root.hdr.first_gen, 2 * c + 1, root.extents, packed, old, &ch->cold_off, ch->cold_len);
	}
	packed->write_at(packed->arg, tree.chunks_off, chunks, tree.nchunks * sizeof(*chunks));
	aux_at = tree.chunks_off + tree.nchunks * sizeof(*chunks) + 5 * sizeof(uint64) + sizeof(int);
	store_aux_extent(rel, ord, root.hdr.first_gen, 2 * tree.nchunks, root.extents, packed, old, aux_at);
	store_aux_extent(rel, ord, root.hdr.first_gen, 2 * tree.nchunks + 1, root.extents, packed, old, aux_at + 3 * sizeof(uint64));
	store_extent(rel, ord, root.hdr.first_gen, 2 * tree.nchunks + 2, root.extents, packed, old, &tree.reserved[0], tree.reserved[1]);
	packed->write_at(packed->arg, 0, &tree, sizeof(tree));
	root.hdr.crc = root_crc(&root.hdr, root.extents);
	sec.len = sizeof(root.hdr) + root.hdr.nextents * sizeof(ScopeChunkExtent) + tree.hot_hdr_off + tree.hot_hdr_len;
	SiftManifestScopeRef ref = sift_f2s_write_summary(rel, ord, &sec, gen, nkeys, part);

#ifdef SIFT_TESTING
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

bool
sift_f2_scope_move_chunk(Relation rel, int ord, uint32 slot, uint64 gen, BlockNumber header, BlockNumber cut,
						 const SiftExtent *to, int nto, const SiftExtent *root_to, int nroot_to)
{
	SiftColMetaPageData meta;
	SiftManifestScopeRef *refs;
	int			nrefs;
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
			SiftScopeMeta m;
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
			if (!sift_scope_ctree_open(rel, part, &m, SIFT_SMETA_OPEN_LAZY_TOPK))
				break;
			r = m.chunk_reader;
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
			if (nroot_to > 0)
				sift_part_prefer_extents(rel, root_to, nroot_to);
			upd = sift_f2s_write_root_header(rel, ord, r, &r->hdr, hot, sift_manifest_new_gen(rel, 1), (uint32) part->hdr.nrows);
			if (nroot_to > 0)
				sift_part_release_preferred(rel);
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

static bool
extent_retained(const ScopeChunkExtent *ext, const ScopeChunkExtent *kept, uint32 nkept)
{
	for (uint32 i = 0; i < nkept; i++)
		if (kept[i].len > 0 && kept[i].header_blk == ext->header_blk && kept[i].chunk_gen == ext->chunk_gen)
			return true;
	return false;
}

SiftExtent *
sift_scope_part_blocks(Relation rel, const SiftPart *part, const SiftPart *keep, bool owned_only, int *n)
{
	SiftExtent *blocks = sift_part_blocks(part, n);
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_SCOPE_ROOT);
	const SiftSecDirEntry *new_sec = keep == NULL ? NULL : sift_part_section(keep, SEC_SCOPE_ROOT);
	ScopeChunkExtent *extents, *kept = NULL;
	uint32		nkept = 0;
	ScopeRootHeader hdr;
	SiftExtVec	vec = {.ext = blocks,.n = *n,.cap = *n};
	MemoryContext cx;

	if (sec == NULL)
		return blocks;
	hdr = read_root(rel, part, sec, &extents);
	if (new_sec != NULL)
		(void) sift_scope_root_read(rel, keep, new_sec, &kept, &nkept);
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope extent blocks");
	for (uint32 i = 0; i < hdr.nextents; i++)
	{
		const ScopeChunkExtent *ext = &extents[i];

		if (ext->len > 0 && (!owned_only || (hdr.owner_gen == part->hdr.part_gen && ext->chunk_gen == hdr.first_gen + i)) && !extent_retained(ext, kept, nkept))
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
	if (kept != NULL)
		pfree(kept);
	*n = vec.n;
	return vec.ext;
}
