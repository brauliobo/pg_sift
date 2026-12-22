/*
 * col/f2/scope/chunk_tree_open.c - open a chunked scope_meta tree reader.
 */
#include "postgres.h"

#include "utils/memutils.h"

#include "col/f2/scope/chunk_cow.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/store/store.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"

static void
sift_ctree_close(void *arg)
{
	(void) arg;
}

static void
sift_ctree_trim(void *arg)
{
	ScopeChunkReader *r = arg;

	if (r->lru_clock - r->trim_clock < SIFT_SCOPE_SUB_LRU_SLOTS)
		return;
	for (uint32 s = 0; s < SIFT_SCOPE_SUB_LRU_SLOTS; s++)
		if (r->lru[s].bytes != NULL && r->lru[s].used <= r->trim_clock)
		{
			pfree(r->lru[s].bytes);
			r->lru[s] = (ScopeSubLruSlot) {0};
		}
	r->trim_clock = r->lru_clock;
}

static void
sift_ctree_set_rel(void *arg, void *rel)
{
	ScopeChunkReader *r = arg;

	if (r != NULL)
	{
		r->rel = (Relation) rel;
		if (r->rel != NULL)
		{
			r->locator = r->rel->rd_locator;
			r->relhash = sift_f2_rel_hash(r->rel);
		}
	}
}

bool
sift_scope_ctree_open(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_SCOPE_HDR);
	const ScopeCowDir *cow = sift_part_section(part, SEC_SCOPE_COW_DIR) != NULL ? sift_scope_cow_open(rel, part, sec) : NULL;
	uint64		packed_len;
	uint32		root_prefix = 0, nextents = 0;
	ScopeChunkExtent *extents = NULL;
	ScopeChunkTreeHdr hdr;
	ScopeChunkReader *r;
	uint64		at,
				head_n,
				need;
	char		first[4096];
	char	   *hbuf = first;
	char	   *halloc = NULL;
	SiftScopeSection obj;
	uint32		nspans_i = 0;

#ifndef PGSHIM_H
	const SiftSecDirEntry *root = sift_part_section(part, SEC_SCOPE_ROOT);

	if (root != NULL)
	{
		sec = root;
		root_prefix = sift_scope_root_read(rel, part, sec, &extents, &nextents);
	}
#endif
	packed_len = cow != NULL ? cow->len : sec != NULL ? sec->len - root_prefix : 0;
	if (packed_len < sizeof(hdr))
		return false;
	const bool	want_cache = (flags & SIFT_SMETA_OPEN_NO_CACHE_PUT) != 0;

	r = palloc0(want_cache ? MAXALIGN(sizeof(*r)) + 16 * sizeof(SiftPartReadPage) : sizeof(*r));
	r->rel = rel;
	r->part = part;
	r->sec = sec;
	r->cow = cow;
	r->root_prefix = root_prefix;
	r->nextents = nextents;
	r->extents = extents;
	r->cx = CurrentMemoryContext;
	r->no_put = want_cache;
	r->nlru = SIFT_SCOPE_SUB_LRU_SLOTS;
	if (want_cache)
	{
		r->cow_read_page = (SiftPartReadPage *) ((char *) r + MAXALIGN(sizeof(*r)));
		if (part->read_page == NULL)
			sift_part_set_read_page((SiftPart *) part, r->cow_read_page, 15);
	}
	if (cow != NULL)
	{
		uint64		end = 0;

		r->cow_parts = palloc0_array(SiftPart *, cow->n);
		r->cow_ends = palloc_array(uint64, cow->n);
		for (uint32 i = 0; i < cow->n; i++)
			r->cow_ends[i] = (end += cow->spans[i].len);
	}
	head_n = Min(packed_len, (uint64) sizeof(first));
	sift_scope_ctree_packed_read(r, 0, head_n, first);
	memcpy(&hdr, first, sizeof(hdr));
	if (hdr.magic != SIFT_SCOPE_CTREE_MAGIC ||
		(hdr.version != SIFT_SCOPE_CTREE_VER_OPT_SPLIT && hdr.version != SIFT_SCOPE_CTREE_VER && hdr.version != SIFT_SCOPE_CTREE_VER_V4) ||
		hdr.nchunks == 0 || hdr.nchunks > SIFT_SCOPE_CTREE_MAX_CHUNKS)
		return false;
	if (hdr.chunks_off < sizeof(hdr) || hdr.chunks_off > hdr.hot_hdr_off || (hdr.chunks_off - sizeof(hdr)) % sizeof(ScopePlaneSpan) != 0)
		return false;
	need = hdr.chunks_off + (uint64) hdr.nchunks * sizeof(ScopeKeyRangeChunk) + 4 * sizeof(uint64) + sizeof(int) + 6 * sizeof(uint64);
	if (cow != NULL)
		need += sizeof(ScopePackedRange);
	if (hdr.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT)
		need += 3 * sizeof(ScopePackedRange);
	else if (hdr.version >= SIFT_SCOPE_CTREE_VER)
		need += 2 * sizeof(ScopePackedRange);
	if (hdr.hot_hdr_off < need || hdr.hot_hdr_off > packed_len || hdr.hot_hdr_off > MaxAllocSize)
		return false;
	nspans_i = (uint32) ((hdr.chunks_off - sizeof(hdr)) / sizeof(ScopePlaneSpan));
	if (nspans_i > SIFT_SCOPE_SECTIONS_CAP)
		return false;
	if (hdr.hot_hdr_off > head_n)
	{
		halloc = palloc(hdr.hot_hdr_off);
		memcpy(halloc, first, head_n);
		sift_scope_ctree_packed_read(r, head_n, hdr.hot_hdr_off - head_n, halloc + head_n);
		hbuf = halloc;
	}
	r->locator = rel->rd_locator;
	r->relhash = sift_f2_rel_hash(rel);
	if (nextents != 0 && nextents != (hdr.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT ? SIFT_SCOPE_EXTENT_SLOTS_OPT_SPLIT(hdr.nchunks) :
									  hdr.version >= SIFT_SCOPE_CTREE_VER ? SIFT_SCOPE_EXTENT_SLOTS(hdr.nchunks) : SIFT_SCOPE_EXTENT_SLOTS_V4(hdr.nchunks)))
		return false;
	r->hdr = hdr;
	r->rawlen = hdr.raw_total_len;
	r->chunks = palloc(hdr.nchunks * sizeof(ScopeKeyRangeChunk));
	r->nspans = nspans_i;
	if (nspans_i > 0)
		memcpy(r->spans, hbuf + sizeof(hdr), nspans_i * sizeof(ScopePlaneSpan));
	memcpy(r->chunks, hbuf + hdr.chunks_off, hdr.nchunks * sizeof(ScopeKeyRangeChunk));
	at = hdr.chunks_off + (uint64) hdr.nchunks * sizeof(ScopeKeyRangeChunk);
#define CTOPEN_READ(dst) do { memcpy(&(dst), hbuf + at, sizeof(dst)); at += sizeof(dst); } while (0)
	CTOPEN_READ(r->cold_end);
	CTOPEN_READ(r->hot_hdr_start);
	CTOPEN_READ(r->route_start);
	CTOPEN_READ(r->tail_start);
	at += sizeof(int);
	CTOPEN_READ(r->em_start);
	CTOPEN_READ(r->em_off);
	CTOPEN_READ(r->em_len);
	CTOPEN_READ(r->dict_start);
	CTOPEN_READ(r->dict_off);
	CTOPEN_READ(r->dict_len);
	if (cow != NULL)
		CTOPEN_READ(r->monthmap);
#undef CTOPEN_READ
	if (hdr.version >= SIFT_SCOPE_CTREE_VER)
	{
		memcpy(&r->dset_stream, hbuf + at, sizeof(r->dset_stream));
		at += sizeof(r->dset_stream);
		memcpy(&r->lazy_groups, hbuf + at, sizeof(r->lazy_groups));
		at += sizeof(r->lazy_groups);
		if (hdr.version >= SIFT_SCOPE_CTREE_VER_OPT_SPLIT)
			memcpy(&r->opt_dir, hbuf + at, sizeof(r->opt_dir));
	}
	if (halloc != NULL)
		pfree(halloc);
	if (r->cold_end > r->hot_hdr_start || r->hot_hdr_start > r->dict_start || r->dict_start > r->em_start ||
		r->em_start > r->route_start || r->route_start > r->tail_start || r->tail_start > r->rawlen)
		return false;
	r->hot_start = palloc0((hdr.nchunks + 1) * sizeof(uint64));
	r->cold_start = palloc0((hdr.nchunks + 1) * sizeof(uint64));
	r->key_chunks = palloc(hdr.nchunks * sizeof(uint16));
	r->key_chunk_max_hi = palloc(hdr.nchunks * sizeof(int64));
	r->nkey_chunks = 0;
	for (uint16 c = 0; c < hdr.nchunks; c++)
	{
		r->hot_start[c + 1] = r->hot_start[c] + r->chunks[c].hot_raw_len;
		r->cold_start[c + 1] = r->cold_start[c] + r->chunks[c].cold_raw_len;
		if (r->chunks[c].key_count > 0)
		{
			uint16		pos = r->nkey_chunks++;

			while (pos > 0 && r->chunks[r->key_chunks[pos - 1]].key_lo > r->chunks[c].key_lo)
			{
				r->key_chunks[pos] = r->key_chunks[pos - 1];
				pos--;
			}
			r->key_chunks[pos] = c;
		}
	}
	for (uint16 i = 0; i < r->nkey_chunks; i++)
	{
		const int64 hi = r->chunks[r->key_chunks[i]].key_hi;

		r->key_chunk_max_hi[i] = i == 0 ? hi : Max(r->key_chunk_max_hi[i - 1], hi);
	}
	if (r->hot_start[hdr.nchunks] != r->hot_hdr_start - r->cold_end || r->cold_start[hdr.nchunks] != r->cold_end)
		return false;
	if (hdr.hot_hdr_len > MaxAllocSize || hdr.hot_hdr_raw_len > MaxAllocSize || !sift_range_within(hdr.hot_hdr_off, hdr.hot_hdr_len, packed_len) ||
		(r->dict_start - r->hot_hdr_start) + (r->rawlen - r->tail_start) != hdr.hot_hdr_raw_len || !sift_scope_spans_valid(r->spans, r->nspans, r->rawlen))
		return false;

	if (!sift_scope_ctree_opt_blob_valid(r, &r->monthmap, r->cold_end, packed_len) ||
		!sift_scope_ctree_opt_blob_valid(r, &r->dset_stream, r->tail_start, packed_len) ||
		!sift_scope_ctree_opt_blob_valid(r, &r->lazy_groups, r->tail_start, packed_len) ||
		!sift_scope_ctree_opt_blob_valid(r, &r->opt_dir, r->tail_start, packed_len))
		return false;
	if (cow != NULL && r->em_start < r->route_start && !sift_scope_ctree_read_em_directory(r, packed_len))
		return false;
	obj = (SiftScopeSection) {.len = r->rawlen, .read = sift_ctree_read, .arg = r};
	if (!sift_scope_meta_open_range(m, &obj, flags))
		return false;
	m->chunk_reader = r;
	m->chunk_close = sift_ctree_close;
	m->chunk_rebind = sift_ctree_set_rel;
	m->chunk_trim = sift_ctree_trim;
	return true;
}
