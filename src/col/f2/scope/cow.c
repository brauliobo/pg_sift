#include "postgres.h"

#include "col/f2/scope/build_int.h"
#include "core/catalog.h"
#include "core/sift.h"
#include "core/tempfile.h"
#include "core/f2/meta.h"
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

static SiftPart *
open_extent(Relation rel, const ScopeChunkExtent *ext)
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

		r->extent_parts[slot] = open_extent(r->rel, &r->extents[slot]);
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
#endif
		part = sift_part_open(rel, ref.header_blk, ref.meta_gen, 0);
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
	return sift_f2s_write_summary(rel, ord, &sec, gen, nkeys, part);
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
			SiftExtent *data = sift_part_blocks(open_extent(rel, ext), &nb);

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
