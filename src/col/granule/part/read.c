/*
 * col/granule/part/read.c - the dictionaries and the granules of an opened part read back: the directory, the chunks of the columns wanted, the versions and the time strides.
 */
#include "core/host.h"

#include "access/transam.h"
#include "lib/stringinfo.h"
#include "storage/bufmgr.h"
#include "storage/read_stream.h"

#include "col/compress.h"
#include "col/dictshm/dictshm.h"
#include "col/fsst.h"
#include "col/granule/part/int.h"
#include "col/f2/preagg/delta.h"
#include "agg/stats.h"
#include "core/cachebudget.h"
#include "core/compat.h"
#include "core/f2/io_stream.h"
#include "core/maint/pacer.h"
#include "core/page_io.h"
#include "core/ring.h"

/* The strings of a dictionary of the part (SIFT_DICT_KIND_STR), decoded from their lists of SIFT_DICTS_CHUNK */
static void
read_str_dict(Relation rel, const SiftPart *part, MemoryContext cx, const char *sec, const SiftDictsEntry *e, SiftPartDict *d)
{
	uint64		at = 0;
	uint32		total = 0;
	uint64		cap = e->len > MaxAllocSize / 4 ? MaxAllocSize : Max(e->len, 1) * 4,
				used = 0;
	/* check-memory: allow one part dictionary, bounded by SEC_DICTS */
	char	   *bytes = MemoryContextAllocHuge(CurrentMemoryContext, (Size) cap);

	if (e->n == 0)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A dictionary of the part lies outside its section.");
	d->n = e->n;
	/* check-memory: allow one entry per string in the part dictionary */
	d->off = MemoryContextAllocHuge(CurrentMemoryContext, ((Size) e->n + 1) * sizeof(uint32));
	d->off[0] = 0;
	for (uint32 ch = 0; ch < SIFT_DICT_ENTRY_NCHUNKS(e->nchunks); ch++)
	{
		uint32		hdr[2],
				   *coff;
		char	   *cbytes;

		if (at + 8 > e->len)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A dictionary of the part is cut short.");
		memcpy(hdr, sec + at, 8);
		if (at + 8 + hdr[0] > e->len || total + hdr[1] > e->n)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A chunk of a dictionary of the part does not fit it.");
		sift_cc_decode_strs(cx, (const uint8 *) sec + at + 8, hdr[0], hdr[1], hdr[1], 0, &coff, &cbytes);
		if (used + coff[hdr[1]] > cap)
		{
			uint64 need = used + coff[hdr[1]];

			if (need > PG_UINT32_MAX)
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A dictionary of the part exceeds the maximum allocation size.");
			while (cap < need)
				cap = cap > PG_UINT32_MAX / 2 ? PG_UINT32_MAX : cap * 2;
			/* check-memory: allow one part dictionary, bounded by SEC_DICTS */
			bytes = repalloc_huge(bytes, (Size) cap);
		}
		memcpy(bytes + used, cbytes, coff[hdr[1]]);
		for (uint32 j = 1; j <= hdr[1]; j++)
			d->off[total + j] = used + coff[j];
		used += coff[hdr[1]];
		total += hdr[1];
		pfree(coff);
		pfree(cbytes);
		at += 8 + MAXALIGN(hdr[0]);
	}
	if (total != e->n)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A dictionary of the part holds %u strings, its table says %u.", total, e->n);
	d->bytes = bytes;
}

/* The table of symbols all the chunks of a column of the part are coded by (SIFT_DICT_KIND_FSST) */
static void
read_fsst_dict(Relation rel, const SiftPart *part, const char *sec, const SiftDictsEntry *e, SiftPartDict *d)
{
	d->fsst = palloc(sizeof(SiftFsst));
	if (e->len > UINT32_MAX || sift_fsst_read_table(d->fsst, (const uint8 *) sec, (uint32) e->len) == 0)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The table of symbols of a column of the part is damaged.");
	d->n = d->fsst->nsym;
}

/* The zstd dictionary the string bytes of all the chunks of a column of the part are compressed with (SIFT_DICT_KIND_ZSTD); its handle goes with the memory context of the dictionaries */
static void
read_zstd_dict(Relation rel, const SiftPart *part, MemoryContext cx, char *sec, const SiftDictsEntry *e, SiftPartDict *d)
{

	if (e->len != e->n || e->len < SIFT_ZSTD_DICT_MIN_BYTES || e->len > SIFT_ZSTD_DICT_MAX_BYTES)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The zstd dictionary of a column of the part has a length of %llu.", (unsigned long long) e->len);
	d->bytes = sec;
	d->n = e->n;
	d->zstd_ddict = sift_colz_zstd_create_ddict(cx, d->bytes, e->len);
	if (d->zstd_ddict == NULL)
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift part requires zstd dictionary support"),
						errhint("Install, on every node that reads the index, the pg_sift release that wrote it (built with zstd).")));
}

const SiftPartDicts *
sift_part_dicts(Relation rel, const SiftPart *cpart)
{
	SiftPart   *part = (SiftPart *) cpart;
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_DICTS);
	SiftPartDicts *out;
	MemoryContext cx;
	uint32		hdr[2];
	Size		len;

	if (sec == NULL || part->dicts != NULL)
		return part->dicts;
	if (sec->len < sizeof(hdr))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The dictionaries of the part are shorter than their table.");
	sift_part_read_section_bytes(rel, part, sec, 0, sizeof(hdr), hdr);
	len = (uint64) hdr[0] * sizeof(SiftDictsEntry);
	if (hdr[0] > part->hdr.ncols || len > sec->len - sizeof(hdr))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The dictionaries of the part are shorter than their table.");
	cx = GetMemoryChunkContext(part);
	out = MemoryContextAllocZero(cx, sizeof(SiftPartDicts));
	out->n = hdr[0];
	out->dir = MemoryContextAlloc(cx, Max(len, 1));
	out->d = MemoryContextAllocZero(cx, Max(out->n, 1) * sizeof(SiftPartDict));
	sift_part_read_section_bytes(rel, part, sec, sizeof(hdr), len, out->dir);
	for (int i = 0; i < out->n; i++)
	{
		const SiftDictsEntry *e = &out->dir[i];

		if (e->col >= part->hdr.ncols || e->off < sizeof(hdr) + len || e->off > sec->len || e->len > sec->len - e->off)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A dictionary of the part lies outside its section.");
		out->d[i].col = e->col;
		out->d[i].kind = SIFT_DICT_ENTRY_KIND(e->nchunks);
		if (out->d[i].kind > SIFT_DICT_KIND_ZSTD)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A dictionary of the part is of the kind %d, which this release does not know.", out->d[i].kind);
	}
	part->dicts = out;
	return out;
}

const SiftPartDict *
sift_part_dict_load(Relation rel, const SiftPart *part, int col, SiftDictKind kind)
{
	const SiftPartDicts *ds = sift_part_dicts(rel, part);

	for (int i = 0; ds != NULL && i < ds->n; i++)
	{
		SiftPartDict *d = &ds->d[i];
		const SiftDictsEntry *e = &ds->dir[i];
		const SiftSecDirEntry *sec;
		MemoryContext cx,
					old;
		SiftPartDict decoded;
		char	   *bytes;

		if (d->col != col || d->kind != kind)
			continue;
		if (d->n != 0)
			return d;
		if (kind == SIFT_DICT_KIND_STR && rel != NULL && part->hdr.part_gen != 0)
		{
			DictKey		k = {0};
			SiftCDict  *shared;

			k.rel = rel->rd_locator;
			k.header_blk = part->header_blk;
			k.gen = part->hdr.part_gen;
			k.ndocs = part->hdr.nrows;
			k.col = col;
			k.unit = UINT32_MAX;
			shared = sift_dictshm_read_cached(&k, GetMemoryChunkContext((void *) part));
			if (shared != NULL && shared->n == e->n)
			{
				sift_stat_add(SIFT_STAT_DICT_SHARED_HITS, 1);
				d->off = shared->off;
				d->bytes = shared->bytes;
				d->n = shared->n;
				return d;
			}
		}
		sec = sift_part_section(part, SEC_DICTS);
		cx = sift_cache_create_context_in(CurrentMemoryContext, "sift cache f2 part dictionary");
		old = MemoryContextSwitchTo(cx);
		/* check-memory: allow one part dictionary, bounded by SEC_DICTS */
		bytes = MemoryContextAllocHuge(CurrentMemoryContext, Max(e->len, 1));
		sift_part_read_section_bytes(rel, part, sec, e->off, e->len, bytes);
		decoded = *d;
		switch (kind)
		{
			case SIFT_DICT_KIND_STR:
				read_str_dict(rel, part, cx, bytes, e, &decoded);
				break;
			case SIFT_DICT_KIND_FSST:
				read_fsst_dict(rel, part, bytes, e, &decoded);
				break;
			case SIFT_DICT_KIND_ZSTD:
				read_zstd_dict(rel, part, cx, bytes, e, &decoded);
				break;
		}
		if (kind != SIFT_DICT_KIND_ZSTD)
			pfree(bytes);
		MemoryContextSwitchTo(old);
		if (kind == SIFT_DICT_KIND_STR && rel != NULL && part->hdr.part_gen != 0 && decoded.n > 0)
		{
			DictKey		k = {0};
			SiftCDict	cd = {.n = decoded.n,.cap = decoded.n,.off = decoded.off,.nbytes = decoded.off[decoded.n],
				.bytescap = decoded.off[decoded.n],.bytes = decoded.bytes};
			SiftCDict  *shared;

			k.rel = rel->rd_locator;
			k.header_blk = part->header_blk;
			k.gen = part->hdr.part_gen;
			k.ndocs = part->hdr.nrows;
			k.col = col;
			k.unit = UINT32_MAX;
			if (sift_dictshm_write(&k, &cd) == SIFT_DICTSHM_KEPT &&
				(shared = sift_dictshm_read_cached(&k, GetMemoryChunkContext((void *) part))) != NULL &&
				shared->n == e->n)
			{
				MemoryContextDelete(cx);
				d->off = shared->off;
				d->bytes = shared->bytes;
				d->n = shared->n;
				return d;
			}
		}
		MemoryContextSetParent(cx, GetMemoryChunkContext((void *) part));
		d->off = decoded.off;
		d->bytes = decoded.bytes;
		d->fsst = decoded.fsst;
		d->zstd_ddict = decoded.zstd_ddict;
		d->n = decoded.n;
		sift_cache_commit();
		return d;
	}
	return NULL;
}

const SiftPartDicts *
sift_part_codec_dicts(Relation rel, const SiftPart *part)
{
	const SiftPartDicts *ds = sift_part_dicts(rel, part);

	for (int i = 0; ds != NULL && i < ds->n; i++)
		if (ds->d[i].kind != SIFT_DICT_KIND_STR)
			(void) sift_part_dict_load(rel, part, ds->d[i].col, ds->d[i].kind);
	return ds;
}

SiftGranuleDesc *
sift_part_granule_dir(Relation rel, const SiftPart *part)
{
	uint64		len;
	SiftGranuleDesc *dir = sift_part_read_section(rel, part, SEC_GRANULE_DIR, &len);

	if (dir == NULL || len != (uint64) part->hdr.ngranules * sizeof(SiftGranuleDesc))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The granule directory of the part holds %llu bytes for %u granules.", (unsigned long long) len, part->hdr.ngranules);
	return dir;
}

SiftGranuleDesc
sift_part_read_gdesc(Relation rel, const SiftPart *part, uint32 g)
{
	const SiftSecDirEntry *ds = sift_part_section(part, SEC_GRANULE_DIR);
	SiftGranuleDesc d;

	if (ds == NULL || ds->len != (uint64) part->hdr.ngranules * sizeof(d) || g >= part->hdr.ngranules)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The granule directory of the part does not hold granule %u.", g);
	sift_part_read_section_bytes(rel, part, ds, (uint64) g * sizeof(d), sizeof(d), &d);
	return d;
}

static uint32
granule_prefix_len(uint64 base, uint32 hdrlen, uint32 len)
{
	return hdrlen + Min(len - hdrlen, SIFT_PAGE_PAYLOAD - SIFT_PAYLOAD_OFF(base + hdrlen - 1) - 1);
}

static int
granule_range_cmp(const void *av, const void *bv)
{
	const SiftByteRange *a = av, *b = bv;

	return a->off < b->off ? -1 : a->off > b->off;
}

static void
read_granule_ranges(Relation rel, const SiftPart *part, SiftByteRange *ranges, int n, char *rec)
{
	int			nr = 0;

	if (n > 1)
		qsort(ranges, n, sizeof(*ranges), granule_range_cmp);
	for (int i = 0; i < n; i++)
	{
		SiftByteRange *prev = nr > 0 ? &ranges[nr - 1] : NULL;
		uint64		prev_end = prev != NULL ? prev->off + prev->len : 0;

		if (prev != NULL && (ranges[i].off <= prev_end || SIFT_PAYLOAD_PAGE(ranges[i].off) == SIFT_PAYLOAD_PAGE(prev_end - 1)))
			prev->len = Max(prev_end, ranges[i].off + ranges[i].len) - prev->off;
		else
			ranges[nr++] = ranges[i];
	}
	if (nr > 0)
		sift_part_read_ranges(rel, part, ranges, nr, rec, SIFT_IOS_SELECTIVE);
}

/* The header of granule g and the chunks wanted (want[c] for leaf c; NULL: every chunk) into rec, the data_len bytes of the record of d */
void
sift_part_read_granule_into(Relation rel, const SiftPart *part, uint32 g, const bool *want, const SiftGranuleDesc *d, char *rec)
{
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	uint32		nchunks = part->hdr.ncols + 1,
				hdrlen = offsetof(SiftGranuleHeader, chunks) + nchunks * sizeof(SiftChunkRef);
	const SiftGranuleHeader *h;
	uint64		base;
	uint32		prefix;

	if (gs == NULL || d->data_off + d->data_len > gs->len || hdrlen > d->data_len)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Granule %u of the part is outside its section.", g);
	base = gs->off + d->data_off;
	prefix = want == NULL ? d->data_len : hdrlen;
	if (want != NULL && part->remote == NULL)
		prefix = granule_prefix_len(base, hdrlen, d->data_len);
	sift_part_read_bytes(rel, part, base, prefix, rec);
	h = (const SiftGranuleHeader *) rec;
	if (want != NULL)
	{
		SiftByteRange *ranges = palloc(nchunks * sizeof(SiftByteRange));
		int			nr = 0;

		if (h->magic != SIFT_GRANULE_MAGIC || h->nchunks != nchunks)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Granule %u of the part does not start with its header.", g);
		for (uint32 c = 0; c < nchunks; c++)
		{
			const SiftChunkRef *ref = &h->chunks[c];
			uint64		end = (uint64) ref->off + ref->len;
			uint32		from = Max(ref->off, prefix);

			if (c > 0 && !want[c - 1])
				continue;
			if (end > d->data_len || ref->off < hdrlen)
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Chunk %u of granule %u lies outside it.", c, g);
			if (from < end)
				ranges[nr++] = (SiftByteRange) {.off = base + from,.len = end - from,.dst_off = from};
		}
		read_granule_ranges(rel, part, ranges, nr, rec);
		pfree(ranges);
	}
}

char *
sift_part_read_granule_cols(Relation rel, const SiftPart *part, uint32 g, const bool *want, SiftGranuleDesc *desc)
{
	SiftGranuleDesc d = sift_part_read_gdesc(rel, part, g);
	/* check-memory: allow one granule record, bounded by its rows */
	char	   *rec = MemoryContextAllocHuge(CurrentMemoryContext, d.data_len);

	sift_part_read_granule_into(rel, part, g, want, &d, rec);
	*desc = d;
	return rec;
}

static void
lazy_granule_init(Relation rel, const SiftPart *part, const SiftSecDirEntry *gs, uint32 g, const SiftGranuleDesc *gd, SiftLazyGranule *lg)
{
	uint32		nchunks = part->hdr.ncols + 1,
				hdrlen = offsetof(SiftGranuleHeader, chunks) + nchunks * sizeof(SiftChunkRef);

	if (gs == NULL || gd->data_off + gd->data_len > gs->len || hdrlen > gd->data_len)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Granule %u of the part is outside its section.", g);
	lg->part = part;
	lg->gd = *gd;
	lg->base = gs->off + gd->data_off;
	lg->prefix_len = gd->data_len <= SIFT_PAGE_PAYLOAD * 2 ? gd->data_len : granule_prefix_len(lg->base, hdrlen, gd->data_len);
	lg->nchunks = nchunks;
	lg->loaded = palloc0(nchunks);
}

static void
lazy_granule_check(Relation rel, const SiftLazyGranule *lg, uint32 g)
{
	const SiftGranuleHeader *h = (const SiftGranuleHeader *) lg->rec;

	if (h->magic != SIFT_GRANULE_MAGIC || h->nchunks != lg->nchunks)
		SIFT_SEG_CORRUPT(rel, lg->part->hdr.part_gen, "Granule %u of the part does not start with its header.", g);
}

void
sift_lazy_granule_open_desc(Relation rel, const SiftPart *part, uint32 g, const SiftGranuleDesc *gd, SiftLazyGranule *lg)
{
	lazy_granule_init(rel, part, sift_part_section(part, SEC_GRANULES), g, gd, lg);
	/* check-memory: allow one granule record, bounded by its rows */
	lg->rec = MemoryContextAllocHuge(CurrentMemoryContext, gd->data_len);
	sift_part_read_bytes(rel, part, lg->base, lg->prefix_len, lg->rec);
	lazy_granule_check(rel, lg, g);
}

#define SIFT_GRANULE_BATCH_BYTES ((Size) 64 << 20)

void
sift_lazy_granule_open_batch(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const uint32 *granules, int n, SiftLazyGranule *batch)
{
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	SiftByteRange prefixes[SIFT_GRANULE_READ_BATCH];

	Assert(n >= 1 && n <= lengthof(prefixes));
	for (int i = 0; i < n; i++)
		lazy_granule_init(rel, part, gs, granules[i], &dir[granules[i]], &batch[i]);
	for (int from = 0; from < n;)
	{
		const uint32 g0 = granules[from];
		Size		first_sz = MAXALIGN((Size) dir[g0].data_len);

		if (first_sz > SIFT_GRANULE_BATCH_BYTES)
		{
			SiftByteRange r = {batch[from].base, batch[from].prefix_len, 0};

			/* check-memory: allow one granule record, bounded by its rows */
			batch[from].rec = MemoryContextAllocHuge(CurrentMemoryContext, dir[g0].data_len);
			sift_part_read_ranges(rel, part, &r, 1, batch[from].rec, SIFT_IOS_SELECTIVE);
			lazy_granule_check(rel, &batch[from], g0);
			from++;
		}
		else
		{
			Size		total = 0;
			int			to = from;
			char	   *records;

			for (; to < n; to++)
			{
				const uint32 g = granules[to];
				Size		sz = MAXALIGN((Size) dir[g].data_len);

				if (to > from && total + sz > SIFT_GRANULE_BATCH_BYTES)
					break;
				if (sz > SIFT_GRANULE_BATCH_BYTES)
					break;
				prefixes[to - from] = (SiftByteRange) {batch[to].base, batch[to].prefix_len, (uint32) total};
				total += sz;
			}
			/* check-memory: allow one bounded window of granule records */
			records = palloc(total);
			sift_part_read_ranges(rel, part, prefixes, to - from, records, SIFT_IOS_SELECTIVE);
			for (int j = from; j < to; j++)
			{
				batch[j].rec = records + prefixes[j - from].dst_off;
				lazy_granule_check(rel, &batch[j], granules[j]);
			}
			from = to;
		}
	}
}

void
sift_lazy_granule_open(Relation rel, const SiftPart *part, uint32 g, SiftLazyGranule *lg)
{
	SiftGranuleDesc d = sift_part_read_gdesc(rel, part, g);

	sift_lazy_granule_open_desc(rel, part, g, &d, lg);
}

uint64
sift_lazy_granule_load(Relation rel, SiftLazyGranule *lg, const int *chunks, int n)
{
	const SiftGranuleHeader *h = (const SiftGranuleHeader *) lg->rec;
	uint32		hdrlen = offsetof(SiftGranuleHeader, chunks) + lg->nchunks * sizeof(SiftChunkRef);
	SiftByteRange *ranges = palloc(Max(n, 1) * sizeof(SiftByteRange));
	int			nr = 0;
	uint64		bytes = 0;

	for (int i = 0; i < n; i++)
	{
		const SiftChunkRef *ref;
		uint64		end;
		uint32		from;

		if (chunks[i] < 0 || (uint32) chunks[i] >= lg->nchunks)
			SIFT_SEG_CORRUPT(rel, lg->part->hdr.part_gen, "Chunk %d is not in a granule of %u chunks.", chunks[i], lg->nchunks);
		if (lg->loaded[chunks[i]])
			continue;
		ref = &h->chunks[chunks[i]];
		end = (uint64) ref->off + ref->len;
		if (end > lg->gd.data_len || ref->off < hdrlen)
			SIFT_SEG_CORRUPT(rel, lg->part->hdr.part_gen, "Chunk %d of a granule lies outside it.", chunks[i]);
		lg->loaded[chunks[i]] = true;
		from = Max(ref->off, lg->prefix_len);
		if (from < end)
		{
			ranges[nr++] = (SiftByteRange) {.off = lg->base + from,.len = end - from,.dst_off = from};
			bytes += end - from;
		}
	}
	read_granule_ranges(rel, lg->part, ranges, nr, lg->rec);
	pfree(ranges);
	return bytes;
}

char *
sift_part_read_granule(Relation rel, const SiftPart *part, uint32 g, SiftGranuleDesc *desc)
{
	return sift_part_read_granule_cols(rel, part, g, NULL, desc);
}

uint16
sift_part_read_nonnull_rows(Relation rel, const SiftPart *part, const SiftGranuleDesc *gdesc, int col, uint16 *out, uint16 cap)
{
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	uint32		nchunks = part->hdr.ncols + 1,
				hdrlen = offsetof(SiftGranuleHeader, chunks) + nchunks * sizeof(SiftChunkRef),
				vlen;
	char	   *hdr;
	SiftChunkRef ref;
	char	   *bytes;

	if (col < 0 || (uint32) col + 1 >= nchunks || gs == NULL || gdesc->data_off + gdesc->data_len > gs->len || hdrlen > gdesc->data_len)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Column %d of a granule is outside the part.", col);
	hdr = palloc(hdrlen);
	sift_part_read_bytes(rel, part, gs->off + gdesc->data_off, hdrlen, hdr);
	memcpy(&ref, ((const SiftGranuleHeader *) hdr)->chunks + col + 1, sizeof(ref));
	vlen = sift_chunk_validity_len(&ref, gdesc->nrows);
	if ((uint64) ref.off + ref.len > gdesc->data_len || ref.off < hdrlen || ref.len < vlen || (ref.flags & SIFT_CHUNK_ELEMS))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Chunk %d of a granule lies outside it.", col + 1);
	if (!(ref.flags & (SIFT_CHUNK_ALL_VALID | SIFT_CHUNK_ALL_NULL)) && ref.nnonnull > cap)
		return cap + 1;
	if (ref.flags & SIFT_CHUNK_COMPRESSED)
	{
		/* check-memory: allow one granule record, bounded by its rows */
		char	   *rec = MemoryContextAllocHuge(CurrentMemoryContext, gdesc->data_len);

		memcpy(rec, hdr, hdrlen);
		sift_part_read_bytes(rel, part, gs->off + gdesc->data_off + ref.off, ref.len, rec + ref.off);
		return sift_granule_nonnull_rows(&(SiftGranuleView) {.rec = rec,.len = gdesc->data_len,.hdr = (const SiftGranuleHeader *) rec}, col, out, cap);
	}
	bytes = palloc(Max(vlen, 1));
	if (vlen > 0)
		sift_part_read_bytes(rel, part, gs->off + gdesc->data_off + ref.off, vlen, bytes);
	return sift_chunk_nonnull_rows(&ref, bytes, vlen, gdesc->nrows, out, cap);
}

typedef struct PartAux
{
	MemoryContext cx;
	uint64	   *vers_base;
	uint32	   *tstride_off;
	uint32		tstride_ng;
	uint64		tstride_data;
	uint32		tid_est_bytes;
} PartAux;

static PartAux *
part_aux(const SiftPart *part)
{
	SiftPart   *p = (SiftPart *) part;

	if (p->aux == NULL)
	{
		MemoryContext cx = GetMemoryChunkContext(p);

		p->aux = MemoryContextAllocZero(cx, sizeof(PartAux));
		p->aux->cx = cx;
	}
	return p->aux;
}

/* The rows of the granules before granule g that have bytes in SEC_VERS, for every g of the part: one pass over the directory for all of them */
static uint64
vers_before(const SiftPart *part, const SiftGranuleDesc *dir, uint32 g)
{
	PartAux    *a = part_aux(part);

	if (a->vers_base == NULL)
	{
		uint32		ng = part->hdr.ngranules;
		uint64		acc = 0;

		/* check-memory: allow one entry for each granule of one part */
		a->vers_base = MemoryContextAlloc(a->cx, ((Size) ng + 1) * sizeof(uint64));
		for (uint32 i = 0; i < ng; i++)
		{
			a->vers_base[i] = acc;
			if (!(dir[i].flags & (SIFT_GDESC_ALL_FROZEN | SIFT_GDESC_SINGLE_XACT)))
				acc += dir[i].nrows;
		}
		a->vers_base[ng] = acc;
	}
	return a->vers_base[g];
}

SiftRowVer *
sift_part_read_vers(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g)
{
	const SiftSecDirEntry *vs = sift_part_section(part, SEC_VERS);
	uint64		before = 0;
	SiftRowVer *out;

	if (dir[g].flags & SIFT_GDESC_ALL_FROZEN)
		return NULL;
	if (dir[g].flags & SIFT_GDESC_SINGLE_XACT)
	{
		/* check-memory: allow the rows of one granule, at most SIFT_GRANULE_ROWS */
		out = palloc(dir[g].nrows * sizeof(SiftRowVer));
		for (int r = 0; r < dir[g].nrows; r++)
			out[r] = (SiftRowVer) {XidFromFullTransactionId(dir[g].min_xid), dir[g].single_cmin};
		return out;
	}
	if (vs == NULL)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Granule %u is not frozen and the part has no version section.", g);
	before = vers_before(part, dir, g);
	/* check-memory: allow the rows of one granule, at most SIFT_GRANULE_ROWS */
	out = palloc(dir[g].nrows * sizeof(SiftRowVer));
	sift_part_read_bytes(rel, part, vs->off + before * sizeof(SiftRowVer), dir[g].nrows * sizeof(SiftRowVer), out);
	return out;
}

uint64 *
sift_part_read_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g)
{
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	uint32		hdrlen = offsetof(SiftGranuleHeader, chunks) + (part->hdr.ncols + 1) * sizeof(SiftChunkRef),
				end;
	char	   *rec;
	SiftGranuleView v;
	uint64	   *out;

	if (gs == NULL || dir[g].data_off + dir[g].data_len > gs->len || hdrlen > dir[g].data_len)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Granule %u of the part is outside its section.", g);
	rec = palloc(hdrlen);
	sift_part_read_bytes(rel, part, gs->off + dir[g].data_off, hdrlen, rec);
	end = ((SiftGranuleHeader *) rec)->chunks[SIFT_COL_TID_IDX].off + ((SiftGranuleHeader *) rec)->chunks[SIFT_COL_TID_IDX].len;
	if (end > dir[g].data_len || end < hdrlen)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The _tid chunk of granule %u lies outside it.", g);
	rec = repalloc(rec, end);
	sift_part_read_bytes(rel, part, gs->off + dir[g].data_off + hdrlen, end - hdrlen, rec + hdrlen);
	v = (SiftGranuleView) {.rec = rec,.len = end,.hdr = (const SiftGranuleHeader *) rec};
	/* check-memory: allow the rows of one granule, at most SIFT_GRANULE_ROWS */
	out = palloc(dir[g].nrows * sizeof(uint64));
	sift_granule_tids(&v, out);
	pfree(rec);
	return out;
}

#define SIFT_TID_VISIT_BATCH_GRANULES	1024
#define SIFT_TID_VISIT_BATCH_BYTES		(16u << 20)
#define SIFT_TID_VISIT_INIT_EST			12288u
#define SIFT_TID_VISIT_EST_LO			4096u
#define SIFT_TID_VISIT_EST_HI			65536u
#define SIFT_TID_VISIT_RING_KB			2048

typedef struct VisitStreamCtx
{
	const SiftBlockReq *reqs;
	uint32		nreqs;
	uint32		cursor;
} VisitStreamCtx;

static BlockNumber
visit_stream_cb(ReadStream *stream, void *cb_data, void *per_buf_data)
{
	VisitStreamCtx *st = cb_data;
	SiftIoBufMeta *meta = per_buf_data;

	if (st->cursor >= st->nreqs)
		return InvalidBlockNumber;
	meta->req_idx = st->cursor;
	meta->blkno = st->reqs[st->cursor++].blkno;
	return meta->blkno;
}

static void
visit_read_ranges(Relation rel, const SiftPart *part, const SiftByteRange *ranges, int n, char *dst_base, SiftIoMode mode)
{
	SiftByteRange *sorted;
	uint64		cap = 0;
	SiftBlockReq *reqs;
	SiftCopySlice *slices;
	uint32		nreqs = 0,
				nslices = 0;
	BufferAccessStrategy bas;
	ReadStream *rs;
	VisitStreamCtx st;
#ifdef SIFT_TESTING
	const bool	use_stream = sift_test_io_read_stream;
#else
	const bool	use_stream = true;
#endif

	if (n <= 0)
		return;
	if (mode != SIFT_IOS_FULL_SEQ || (part->hdr.flags & SIFT_PART_FLAG_INLINE_STREAM) != 0 || part->remote != NULL || n == 1)
	{
		sift_part_read_ranges(rel, part, ranges, n, dst_base, mode);
		return;
	}
	/* check-memory: allow bounded to one TID visit window (at most SIFT_TID_VISIT_BATCH_GRANULES) */
	sorted = palloc((Size) n * sizeof(SiftByteRange));
	memcpy(sorted, ranges, (Size) n * sizeof(SiftByteRange));
	qsort(sorted, n, sizeof(SiftByteRange), granule_range_cmp);
	for (int i = 0; i < n; i++)
		if (sorted[i].len > 0)
			cap += SIFT_PAYLOAD_PAGE(sorted[i].off + sorted[i].len - 1) - SIFT_PAYLOAD_PAGE(sorted[i].off) + 1;
	if (cap == 0)
	{
		pfree(sorted);
		return;
	}
	/* check-memory: allow bounded to one TID visit window (at most 16 MiB) */
	reqs = palloc((Size) cap * sizeof(SiftBlockReq));
	/* check-memory: allow bounded to one TID visit window (at most 16 MiB) */
	slices = palloc((Size) cap * sizeof(SiftCopySlice));
	for (int i = 0; i < n; i++)
	{
		uint64		off = sorted[i].off,
					len = sorted[i].len;
		uint32		done = 0;

		while (len > 0)
		{
			uint64		page = SIFT_PAYLOAD_PAGE(off),
						in_page = SIFT_PAYLOAD_OFF(off),
						k = Min(len, SIFT_PAGE_PAYLOAD - in_page);

			if (nreqs == 0 || reqs[nreqs - 1].logical_page != page)
				reqs[nreqs++] = (SiftBlockReq) {.blkno = sift_part_page_block(part, page),.logical_page = (uint32) page,.slice_first = nslices};
			reqs[nreqs - 1].slice_count++;
			slices[nslices++] = (SiftCopySlice) {.page_off = (uint16) in_page,.len = (uint16) k,.dst_off = sorted[i].dst_off + done};
			off += k;
			len -= k;
			done += k;
		}
	}
	if (nreqs <= 1)
	{
		pfree(sorted);
		pfree(reqs);
		pfree(slices);
		sift_part_read_ranges(rel, part, ranges, n, dst_base, mode);
		return;
	}
	bas = sift_maint_ring != NULL ? sift_maint_ring : GetAccessStrategyWithSize(BAS_BULKREAD, SIFT_TID_VISIT_RING_KB);
	st = (VisitStreamCtx) {.reqs = reqs,.nreqs = nreqs,.cursor = 0};
	rs = use_stream
		? read_stream_begin_relation(READ_STREAM_FULL | READ_STREAM_MAINTENANCE | READ_STREAM_SEQUENTIAL | SIFT_READ_STREAM_BATCHING,
									 bas, rel, MAIN_FORKNUM, visit_stream_cb, &st, sizeof(SiftIoBufMeta))
		: NULL;
	for (;;)
	{
		Buffer		buf;
		SiftIoBufMeta meta;
		const SiftBlockReq *r;

		if (rs != NULL)
		{
			void	   *per_buf = NULL;

			buf = read_stream_next_buffer(rs, &per_buf);
			if (!BufferIsValid(buf))
				break;
			meta = *(SiftIoBufMeta *) per_buf;
		}
		else
		{
			if (st.cursor >= st.nreqs)
				break;
			meta = (SiftIoBufMeta) {.req_idx = st.cursor,.blkno = st.reqs[st.cursor].blkno};
			st.cursor++;
			buf = ReadBufferExtended(rel, MAIN_FORKNUM, meta.blkno, RBM_NORMAL, bas);
		}
		LockBuffer(buf, BUFFER_LOCK_SHARE);
		sift_page_expect(rel, BufferGetPage(buf), meta.blkno, SIFT_PT_DATA, part->hdr.part_gen, part->hdr.part_id);
		r = &reqs[meta.req_idx];
		for (uint32 s = r->slice_first; s < r->slice_first + r->slice_count; s++)
			memcpy(dst_base + slices[s].dst_off, SiftPageGetData(BufferGetPage(buf)) + slices[s].page_off, slices[s].len);
		UnlockReleaseBuffer(buf);
	}
	if (rs != NULL)
		read_stream_end(rs);
	if (bas != NULL && bas != sift_maint_ring)
		FreeAccessStrategy(bas);
	pfree(sorted);
	pfree(reqs);
	pfree(slices);
}

/*
 * The _tid column of granules [g0, g0 + n): adaptive single-pass prefix read capturing header + _tid chunk 0 in one pin/stream pass (~98%+),
 * with a minimal suffix fixup pass only for rare overflow tails.
 */
void
sift_part_visit_tids(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, uint32 g0, uint32 n,
					 SiftIoMode mode, SiftGranuleTidsVisit visit, void *arg)
{
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	uint32		hdrlen = offsetof(SiftGranuleHeader, chunks) + (part->hdr.ncols + 1) * sizeof(SiftChunkRef);
	PartAux    *aux = part_aux(part);
	uint32		est = aux->tid_est_bytes != 0 ? aux->tid_est_bytes : SIFT_TID_VISIT_INIT_EST;
	uint64		tids[SIFT_GRANULE_ROWS];

	if (n == 0)
		return;
	for (uint32 w0 = 0; w0 < n;)
	{
		uint32		wn = 0;
		Size		total_pref = 0;
		uint32	   *pref,
				   *pref_off,
				   *end,
				   *fix_idx,
				   *fix_off;
		SiftByteRange *ranges;
		char	   *buf,
				   *fix_buf = NULL;
		uint32		nfix = 0;
		Size		total_fix = 0;
		uint64		sum_tid = 0;

		while (w0 + wn < n && wn < SIFT_TID_VISIT_BATCH_GRANULES)
		{
			const SiftGranuleDesc *gd = &dir[g0 + w0 + wn];
			uint32		p;

			if (gs == NULL || gd->data_off + gd->data_len > gs->len || hdrlen > gd->data_len)
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Granule %u of the part is outside its section.", g0 + w0 + wn);
			p = Min(gd->data_len, hdrlen + est);
			if (wn > 0 && total_pref + p > SIFT_TID_VISIT_BATCH_BYTES)
				break;
			total_pref += p;
			wn++;
		}
		/* check-memory: allow bounded to SIFT_TID_VISIT_BATCH_GRANULES */
		pref = palloc((Size) wn * sizeof(uint32));
		/* check-memory: allow bounded to SIFT_TID_VISIT_BATCH_GRANULES */
		pref_off = palloc((Size) wn * sizeof(uint32));
		/* check-memory: allow bounded to SIFT_TID_VISIT_BATCH_GRANULES */
		end = palloc((Size) wn * sizeof(uint32));
		/* check-memory: allow bounded to SIFT_TID_VISIT_BATCH_GRANULES */
		ranges = palloc((Size) wn * sizeof(SiftByteRange));
		/* check-memory: allow bounded to SIFT_TID_VISIT_BATCH_BYTES */
		buf = palloc(Max(total_pref, 1));
		total_pref = 0;
		for (uint32 i = 0; i < wn; i++)
		{
			const SiftGranuleDesc *gd = &dir[g0 + w0 + i];

			pref[i] = Min(gd->data_len, hdrlen + est);
			pref_off[i] = (uint32) total_pref;
			ranges[i] = (SiftByteRange) {gs->off + gd->data_off, pref[i], pref_off[i]};
			total_pref += pref[i];
		}
		visit_read_ranges(rel, part, ranges, (int) wn, buf, mode);
		/* check-memory: allow bounded to SIFT_TID_VISIT_BATCH_GRANULES */
		fix_idx = palloc((Size) wn * sizeof(uint32));
		/* check-memory: allow bounded to SIFT_TID_VISIT_BATCH_GRANULES */
		fix_off = palloc((Size) wn * sizeof(uint32));
		for (uint32 i = 0; i < wn; i++)
		{
			const SiftGranuleHeader *hdr = (const SiftGranuleHeader *) (buf + pref_off[i]);
			const SiftChunkRef *tid = &hdr->chunks[SIFT_COL_TID_IDX];
			uint64		end64;

			if (hdr->magic != SIFT_GRANULE_MAGIC || hdr->nchunks != part->hdr.ncols + 1 ||
				hdr->nrows == 0 || hdr->nrows > SIFT_GRANULE_ROWS || hdr->nrows != dir[g0 + w0 + i].nrows)
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The row count of granule %u is invalid.", g0 + w0 + i);
			end64 = (uint64) tid->off + tid->len;
			if (tid->off < hdrlen || end64 > dir[g0 + w0 + i].data_len)
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The _tid chunk of granule %u lies outside it.", g0 + w0 + i);
			end[i] = (uint32) end64;
			sum_tid += (uint64) (end[i] - hdrlen);
			if (end[i] > pref[i])
			{
				fix_idx[nfix] = i;
				fix_off[nfix] = (uint32) total_fix;
				total_fix += end[i];
				nfix++;
			}
		}
		if (nfix > 0)
		{
			/* check-memory: allow bounded to overflow _tid granules in window */
			fix_buf = palloc(Max(total_fix, 1));
			for (uint32 k = 0; k < nfix; k++)
			{
				uint32		i = fix_idx[k];

				memcpy(fix_buf + fix_off[k], buf + pref_off[i], pref[i]);
				ranges[k] = (SiftByteRange) {
					gs->off + dir[g0 + w0 + i].data_off + pref[i],
					end[i] - pref[i],
					fix_off[k] + pref[i],
				};
			}
			visit_read_ranges(rel, part, ranges, (int) nfix, fix_buf, mode);
		}
		for (uint32 i = 0, k = 0; i < wn; i++)
		{
			char	   *rec = end[i] <= pref[i] ? buf + pref_off[i] : fix_buf + fix_off[k++];
			SiftGranuleView v = {.rec = rec,.len = end[i],.hdr = (const SiftGranuleHeader *) rec};

			sift_granule_tids(&v, tids);
			visit(arg, g0 + w0 + i, tids, dir[g0 + w0 + i].nrows);
		}
		{
			uint32		avg = (uint32) (sum_tid / wn);
			uint32		next_est = avg + avg / 4;

			est = Max(SIFT_TID_VISIT_EST_LO, Min(SIFT_TID_VISIT_EST_HI, next_est));
			aux->tid_est_bytes = est;
		}
		if (fix_buf != NULL)
			pfree(fix_buf);
		pfree(fix_off);
		pfree(fix_idx);
		pfree(buf);
		pfree(ranges);
		pfree(end);
		pfree(pref_off);
		pfree(pref);
		w0 += wn;
	}
}

static const PartAux *
tstride_aux(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	PartAux    *a = part_aux(part);
	SiftTStrideHeader h;
	Size		off_len;

	if (a->tstride_off != NULL)
		return a;
	sift_part_read_section_bytes(rel, part, sec, 0, sizeof(h), &h);
	off_len = ((Size) h.ngranules + 1) * sizeof(uint32);
	a->tstride_data = MAXALIGN(sizeof(h) + off_len);
	if (h.ngranules != part->hdr.ngranules || sec->len != a->tstride_data + (uint64) h.total_strides * sizeof(SiftTimeStride))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The time stride index of the part does not hold its granules.");
	/* check-memory: allow one entry for each granule of one part */
	a->tstride_off = MemoryContextAlloc(a->cx, off_len);
	sift_part_read_section_bytes(rel, part, sec, sizeof(h), off_len, a->tstride_off);
	a->tstride_ng = h.ngranules;
	for (uint32 i = 0; i < h.ngranules; i++)
		if (a->tstride_off[i + 1] < a->tstride_off[i] || a->tstride_off[i + 1] > h.total_strides)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The time stride index of the part does not hold granule %u.", i);
	return a;
}

SiftTimeStride *
sift_part_read_tstride(Relation rel, const SiftPart *part, uint32 g, int *n)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_GRANULE_TSTRIDE);
	const PartAux *a;
	SiftTimeStride *out;

	if (sec == NULL)
		return NULL;
	a = tstride_aux(rel, part, sec);
	if (g >= a->tstride_ng)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The time stride index of the part does not hold granule %u.", g);
	*n = a->tstride_off[g + 1] - a->tstride_off[g];
	out = palloc(Max(*n, 1) * sizeof(SiftTimeStride));
	sift_part_read_section_bytes(rel, part, sec, a->tstride_data + (uint64) a->tstride_off[g] * sizeof(SiftTimeStride), (uint64) *n * sizeof(SiftTimeStride), out);
	return out;
}
