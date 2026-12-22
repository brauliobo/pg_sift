/*
 * col/granule/part/read.c - the dictionaries and the granules of an opened part read back: the directory, the chunks of the columns wanted, the versions and the time strides.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "access/transam.h"
#include "lib/stringinfo.h"
#include "storage/bufmgr.h"
#include "storage/read_stream.h"

#include "col/compress.h"
#include "col/f2/gbuf/int.h"
#include "col/fsst.h"
#include "col/granule/part/int.h"
#include "col/granule/part/vers_codec.h"
#include "col/f2/preagg/delta.h"
#include "agg/stats.h"
#include "core/cachebudget.h"
#include "core/compat.h"
#include "core/f2/io_stream.h"
#include "core/maint/pacer.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/ring.h"
#include "core/span.h"

/* The strings of a dictionary of the part (SIFT_DICT_KIND_STR), decoded from their lists of SIFT_DICTS_CHUNK */
static Size
str_chunks(Relation rel, const SiftPart *part, const SiftDictsEntry *e, SiftPartDict *d, Size capacity)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_DICTS);
	uint64		pos = 0;
	uint32		total = 0;
	Size		used = 0;

	sift_phase_visit(sift_resource_id(col_dictionary_decode, str_chunks_visits, count));
	for (uint32 ch = 0; ch < SIFT_DICT_ENTRY_NCHUNKS(e->nchunks); ch++)
	{
		uint32		head[2], blen, nstr;
		uint8	   *blob;
		Size		len;

		if (e->len - pos < sizeof(head))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A dictionary of the part is cut short.");
		sift_part_read_section_bytes(rel, part, sec, e->off + pos, sizeof(head), head);
		pos += sizeof(head);
		blen = head[0];
		nstr = head[1];
		if (MAXALIGN((uint64) blen) > e->len - pos || nstr > Min(SIFT_DICTS_CHUNK, e->n - total))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A chunk of a dictionary of the part does not fit it.");
		blob = palloc(blen);
		sift_part_read_section_bytes(rel, part, sec, e->off + pos, blen, blob);
		len = sift_cc_strs_bytes(blob, blen, nstr);
		if (len > capacity - used)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A dictionary of the part exceeds the maximum allocation size.");
		if (d)
		{
			sift_cc_decode_strs_into(blob, blen, nstr, d->off + total, d->bytes + used, len + 1);
			for (uint32 j = 0; j <= nstr; j++)
				d->off[total + j] += used;
		}
		total += nstr;
		used += len;
		pos += MAXALIGN((uint64) blen);
		pfree(blob);
	}
	if (!total || total != e->n)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A dictionary of the part holds %u strings, its table says %u.", total, e->n);
	return used;
}

static void
read_str_dict(Relation rel, const SiftPart *part, MemoryContext dst, const SiftDictsEntry *e, SiftPartDict *d)
{
	Size		len = str_chunks(rel, part, e, NULL, PG_UINT32_MAX);
	Size		offsets = ((Size) e->n + 1) * sizeof(uint32);
	Size		bytes = offsets + len + 1;
	char	   *buf;

	sift_phase_visit(sift_resource_id(col_dictionary_decode, read_str_dict_visits, count));
	if (part->pin && dst == part->pin->cx && !sift_cache_room(bytes))
		sift_f2_pin_uncache(part->pin);
	/* check-memory: allow exact offsets and decoded bytes of one admitted dictionary */
	buf = MemoryContextAllocHuge(dst, bytes);
	d->off = (uint32 *) buf;
	d->bytes = buf + offsets;
	d->n = e->n;
	str_chunks(rel, part, e, d, len);
}

/* The table of symbols all the chunks of a column of the part are coded by (SIFT_DICT_KIND_FSST) */
static void
read_fsst_dict(Relation rel, const SiftPart *part, MemoryContext dst, const char *sec, const SiftDictsEntry *e, SiftPartDict *d)
{
	SiftFsst	tmp;

	if (e->len > UINT32_MAX || sift_fsst_read_table(&tmp, (const uint8 *) sec, (uint32) e->len) == 0)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The table of symbols of a column of the part is damaged.");
	d->fsst = MemoryContextAlloc(dst, sizeof(SiftFsst));
	memcpy(d->fsst, &tmp, sizeof(SiftFsst));
	d->n = d->fsst->nsym;
}

/* The zstd dictionary the string bytes of all the chunks of a column of the part are compressed with (SIFT_DICT_KIND_ZSTD); its handle goes with the memory context of the dictionaries */
static void
read_zstd_dict(Relation rel, const SiftPart *part, MemoryContext dst, const char *sec, const SiftDictsEntry *e, SiftPartDict *d)
{
	char	   *zbytes;

	if (e->len != e->n || e->len < SIFT_ZSTD_DICT_MIN_BYTES || e->len > SIFT_ZSTD_DICT_MAX_BYTES)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The zstd dictionary of a column of the part has a length of %llu.", (unsigned long long) e->len);
	/* check-memory: allow one part dictionary, bounded by SEC_DICTS */
	zbytes = MemoryContextAllocHuge(dst, (Size) e->len);
	memcpy(zbytes, sec, (Size) e->len);
	d->zstd_ddict = sift_colz_zstd_create_ddict(dst, zbytes, e->len);
	if (d->zstd_ddict == NULL)
	{
		pfree(zbytes);
		if (sift_colz_available(SIFT_CC_ALG_ZSTD))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The zstd dictionary of a column of the part does not load.");
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("sift part requires zstd dictionary support"),
						errhint("Install, on every node that reads the index, the pg_sift release that wrote it (built with zstd).")));
	}
	d->bytes = zbytes;
	d->n = e->n;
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

/* The strings of the dictionary of the part of each column (0: none), NULL when the part has no dictionary: what the codes of its pre-aggregates lie below */
uint32 *
sift_part_dict_strings(Relation rel, const SiftPart *part)
{
	const SiftPartDicts *ds = sift_part_dicts(rel, part);
	uint32	   *n;

	if (ds == NULL)
		return NULL;
	n = palloc0(Max(part->hdr.ncols, 1) * sizeof(uint32));
	for (int i = 0; i < ds->n; i++)
		if (ds->d[i].kind == SIFT_DICT_KIND_STR)
			n[ds->dir[i].col] = ds->dir[i].n;
	return n;
}

/* The strings of a dictionary of the part are distinct and in byte order, as the codes of its chunks and the pruning of its zones need them */
static void
str_dict_ascends(Relation rel, const SiftPart *part, const SiftPartDict *d)
{
	for (uint32 i = 1; i < d->n; i++)
	{
		const uint32 la = d->off[i] - d->off[i - 1],
					lb = d->off[i + 1] - d->off[i];
		const int	cmp = memcmp(d->bytes + d->off[i - 1], d->bytes + d->off[i], Min(la, lb));

		if (cmp > 0 || (cmp == 0 && la >= lb))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The strings of the dictionary of column %u of the part do not ascend at string %u.", (unsigned) d->col, i);
	}
}

void
sift_part_dicts_verify(Relation rel, const SiftPart *part)
{
	const SiftPartDicts *ds = sift_part_dicts(rel, part);
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_DICTS);

	for (int i = 0; ds != NULL && i < ds->n; i++)
	{
		const SiftDictsEntry *e = &ds->dir[i];
		MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift f2 check dictionary");
		MemoryContext old = MemoryContextSwitchTo(cx);
		char	   *bytes = NULL;
		SiftPartDict d = {.col = e->col};

		CHECK_FOR_INTERRUPTS();
		if (ds->d[i].kind != SIFT_DICT_KIND_STR)
		{
			/* check-memory: allow one codec dictionary bounded by SEC_DICTS */
			bytes = MemoryContextAllocHuge(cx, Max(e->len, 1));
			sift_part_read_section_bytes(rel, part, sec, e->off, e->len, bytes);
		}
		switch (ds->d[i].kind)
		{
			case SIFT_DICT_KIND_STR:
				read_str_dict(rel, part, cx, e, &d);
				str_dict_ascends(rel, part, &d);
				break;
			case SIFT_DICT_KIND_FSST:
				read_fsst_dict(rel, part, cx, bytes, e, &d);
				break;
			case SIFT_DICT_KIND_ZSTD:
				read_zstd_dict(rel, part, cx, bytes, e, &d);
				break;
		}
		MemoryContextSwitchTo(old);
		MemoryContextDelete(cx);
	}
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
		MemoryContext part_cx;
		SiftPartDict decoded;
		char	   *bytes;

		if (d->col != col || d->kind != kind)
			continue;
		if (d->n != 0)
		{
			sift_cache_stats_note(SIFT_CACHE_CLS_DICT, true);
			return d;
		}
		sift_cache_stats_note(SIFT_CACHE_CLS_DICT, false);
		sec = sift_part_section(part, SEC_DICTS);
		part_cx = GetMemoryChunkContext((void *) part);
		bytes = NULL;
		if (kind != SIFT_DICT_KIND_STR)
		{
			/* check-memory: allow one codec dictionary bounded by SEC_DICTS */
			bytes = MemoryContextAllocHuge(CurrentMemoryContext, Max(e->len, 1));
			sift_part_read_section_bytes(rel, part, sec, e->off, e->len, bytes);
		}
		decoded = *d;
		switch (kind)
		{
			case SIFT_DICT_KIND_STR:
				read_str_dict(rel, part, part_cx, e, &decoded);
				break;
			case SIFT_DICT_KIND_FSST:
				read_fsst_dict(rel, part, part_cx, bytes, e, &decoded);
				break;
			case SIFT_DICT_KIND_ZSTD:
				read_zstd_dict(rel, part, part_cx, bytes, e, &decoded);
				break;
		}
		if (bytes)
			pfree(bytes);
		d->off = decoded.off;
		d->bytes = decoded.bytes;
		d->fsst = decoded.fsst;
		d->zstd_ddict = decoded.zstd_ddict;
		d->n = decoded.n;
		sift_cache_resync_context(part_cx);
		if (!sift_cache_commit() && part->pin)
			sift_f2_pin_uncache(part->pin);
		return d;
	}
	return NULL;
}

const SiftPartDicts *
sift_part_codec_dicts(Relation rel, const SiftPart *part)
{
	const SiftPartDicts *ds = sift_part_dicts(rel, part);

	for (int i = 0; ds != NULL && i < ds->n; i++)
		(void) sift_part_dict_load(rel, part, ds->d[i].col, ds->d[i].kind);
	return ds;
}

#ifdef SIFT_TESTING
uint64		sift_test_granule_dir_loads = 0;
#endif

SiftGranuleDesc *
sift_part_granule_dir(Relation rel, const SiftPart *part)
{
	uint64		len = 0;
	SiftGranuleDesc *dir = sift_part_read_section(rel, part, SEC_GRANULE_DIR, &len);

#ifdef SIFT_TESTING
	sift_test_granule_dir_loads++;
#endif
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

bool
sift_part_granule_fits(const SiftPart *part, const SiftSecDirEntry *gs, const SiftGranuleDesc *gd)
{
	return gs != NULL && sift_range_within(gd->data_off, gd->data_len, gs->len) && sift_part_granule_hdrlen(part) <= gd->data_len && gd->nrows > 0 &&
		gd->nrows <= SIFT_GRANULE_ROWS;
}

bool
sift_part_granule_head_ok(const SiftPart *part, const char *rec, const SiftGranuleDesc *gd)
{
	const SiftGranuleHeader *h = (const SiftGranuleHeader *) rec;

	return h->magic == SIFT_GRANULE_MAGIC && h->nchunks == part->hdr.ncols + 1 && h->nrows == gd->nrows;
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

		if (prev != NULL && (ranges[i].off <= prev_end ||
							 (part->wide == NULL && part->remote == NULL &&
							  SIFT_PAYLOAD_PAGE(ranges[i].off) == SIFT_PAYLOAD_PAGE(prev_end - 1))))
			prev->len = Max(prev_end, ranges[i].off + ranges[i].len) - prev->off;
		else
			ranges[nr++] = ranges[i];
	}
	if (nr > 0)
		sift_part_read_ranges(rel, part, ranges, nr, rec, SIFT_IOS_SELECTIVE);
}

/* The chunks of h a read of the leaves wanted takes: the first, those of the leaves, and the lengths of the arrays whose elements a wanted leaf holds */
static bool *
granule_chunks_taken(const SiftGranuleHeader *h, const bool *want)
{
	bool	   *take = palloc0(h->nchunks * sizeof(bool));

	take[0] = true;
	for (uint32 c = 1; c < h->nchunks; c++)
	{
		const uint32 group = (h->chunks[c].flags >> SIFT_CHUNK_GROUP_SHIFT) + 1;

		take[c] |= want[c - 1];
		if (want[c - 1] && (h->chunks[c].flags & SIFT_CHUNK_ELEMS) && group < h->nchunks)
			take[group] = true;
	}
	return take;
}

/* The header of granule g and the chunks wanted (want[c] for leaf c, with the lengths of its arrays; NULL: every chunk) into rec, the data_len bytes of the record of d */
void
sift_part_read_granule_into(Relation rel, const SiftPart *part, uint32 g, const bool *want, const SiftGranuleDesc *d, char *rec)
{
	const SiftSecDirEntry *gs = sift_part_section(part, SEC_GRANULES);
	uint32		nchunks = part->hdr.ncols + 1,
				hdrlen = sift_part_granule_hdrlen(part);
	const SiftGranuleHeader *h;
	uint64		base;
	uint32		prefix;

	if (!sift_part_granule_fits(part, gs, d))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Granule %u of the part is outside its section.", g);
	base = gs->off + d->data_off;
	prefix = want == NULL ? d->data_len : hdrlen;
	if (want != NULL && part->remote == NULL && part->wide == NULL)
		prefix = granule_prefix_len(base, hdrlen, d->data_len);
	sift_part_read_bytes(rel, part, base, prefix, rec);
	h = (const SiftGranuleHeader *) rec;
	if (want != NULL)
	{
		SiftByteRange *ranges = palloc(nchunks * sizeof(SiftByteRange));
		bool	   *take;
		int			nr = 0;

		if (!sift_part_granule_head_ok(part, rec, d))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Granule %u of the part does not start with its header.", g);
		take = granule_chunks_taken(h, want);
		for (uint32 c = 0; c < nchunks; c++)
		{
			const SiftChunkRef *ref = &h->chunks[c];
			uint64		end = (uint64) ref->off + ref->len;
			uint32		from = Max(ref->off, prefix);

			if (!take[c])
				continue;
			if (end > d->data_len || ref->off < hdrlen)
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Chunk %u of granule %u lies outside it.", c, g);
			if (from < end)
				ranges[nr++] = (SiftByteRange) {.off = base + from,.len = end - from,.dst_off = from};
		}
		read_granule_ranges(rel, part, ranges, nr, rec);
		pfree(take);
		pfree(ranges);
	}
}

char *
sift_part_read_granule_cols(Relation rel, const SiftPart *part, uint32 g, const bool *want, SiftGranuleDesc *desc)
{
	SiftGranuleDesc d = sift_part_read_gdesc(rel, part, g);
	char	   *rec;

	if (!sift_part_granule_fits(part, sift_part_section(part, SEC_GRANULES), &d))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Granule %u of the part is outside its section.", g);
	/* check-memory: allow one granule record, bounded by its rows */
	rec = MemoryContextAllocHuge(CurrentMemoryContext, d.data_len);
	sift_part_read_granule_into(rel, part, g, want, &d, rec);
	*desc = d;
	return rec;
}

static void
lazy_granule_init(Relation rel, const SiftPart *part, const SiftSecDirEntry *gs, uint32 g, const SiftGranuleDesc *gd, SiftLazyGranule *lg)
{
	uint32		nchunks = part->hdr.ncols + 1,
				hdrlen = sift_part_granule_hdrlen(part);

	if (!sift_part_granule_fits(part, gs, gd))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Granule %u of the part is outside its section.", g);
	lg->part = part;
	lg->gd = *gd;
	lg->base = gs->off + gd->data_off;
	lg->prefix_len = (part->remote != NULL || part->wide != NULL) ? hdrlen
		: (gd->data_len <= SIFT_PAGE_PAYLOAD * 2 ? gd->data_len : granule_prefix_len(lg->base, hdrlen, gd->data_len));
	lg->nchunks = nchunks;
	lg->loaded = palloc0(nchunks);
}

static void
lazy_granule_check(Relation rel, const SiftLazyGranule *lg, uint32 g)
{
	if (!sift_part_granule_head_ok(lg->part, lg->rec, &lg->gd))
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

uint64
sift_lazy_granule_load_framed(Relation rel, SiftLazyGranule *lg, const int *chunks, int n,
							  const uint16 *rows, int nrows, uint64 *sparse_decodes)
{
	const SiftGranuleHeader *h = (const SiftGranuleHeader *) lg->rec;
	uint32		hdrlen = offsetof(SiftGranuleHeader, chunks) + lg->nchunks * sizeof(SiftChunkRef);
	SiftByteRange *ranges;
	int			rcap = Max(n * 4, 32);
	int			nr = 0;
	uint64		bytes = 0;

	if (rows == NULL || nrows <= 0 || n <= 0)
		return sift_lazy_granule_load(rel, lg, chunks, n);
	ranges = palloc((Size) rcap * sizeof(SiftByteRange));
	for (int i = 0; i < n; i++)
	{
		const SiftChunkRef *ref;
		uint64		end;
		uint32		from;
		bool		partial = false;

		if (chunks[i] < 0 || (uint32) chunks[i] >= lg->nchunks)
			SIFT_SEG_CORRUPT(rel, lg->part->hdr.part_gen, "Chunk %d is not in a granule of %u chunks.", chunks[i], lg->nchunks);
		if (lg->loaded[chunks[i]])
			continue;
		ref = &h->chunks[chunks[i]];
		end = (uint64) ref->off + ref->len;
		if (end > lg->gd.data_len || ref->off < hdrlen)
			SIFT_SEG_CORRUPT(rel, lg->part->hdr.part_gen, "Chunk %d of a granule lies outside it.", chunks[i]);
		if ((ref->enc & SIFT_ENC_FRAMED) != 0 &&
			(ref->flags & SIFT_CHUNK_ALL_VALID) != 0 &&
			(ref->flags & (SIFT_CHUNK_COMPRESSED | SIFT_CHUNK_HAS_KINDS | SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_ELEMS | SIFT_CHUNK_ALL_NULL)) == 0 &&
			(ref->enc & SIFT_ENC_KEY_ANY) == 0 &&
			ref->len > 8192 && ref->nnonnull >= SIFT_FRAME_ROWS * 2)
		{
			uint32		nframes = (ref->nnonnull + SIFT_FRAME_ROWS - 1) / SIFT_FRAME_ROWS;
			uint32		table = 8 + MAXALIGN((nframes + 1) * sizeof(uint32));
			uint64		need[4] = {0, 0, 0, 0};
			uint32		nf_need = 0;

			if (nframes <= 256 && ref->len > table)
			{
				for (int j = 0; j < nrows; j++)
				{
					uint32		f = rows[j] / SIFT_FRAME_ROWS;

					if (f < nframes && !((need[f >> 6] >> (f & 63)) & 1))
					{
						need[f >> 6] |= UINT64CONST(1) << (f & 63);
						nf_need++;
					}
				}
				if (nf_need > 0 && nf_need * 2 < nframes)
				{
					SiftChunkFrameHdr fhdr;
					const uint32 *foff;

					if (ref->off + table > lg->prefix_len)
					{
						uint32		tfrom = Max(ref->off, lg->prefix_len);
						SiftByteRange tr = {.off = lg->base + tfrom,.len = (ref->off + table) - tfrom,.dst_off = tfrom};

						read_granule_ranges(rel, lg->part, &tr, 1, lg->rec);
						bytes += tr.len;
					}
					memcpy(&fhdr, lg->rec + ref->off, sizeof(fhdr));
					if (fhdr.frame_rows == SIFT_FRAME_ROWS && fhdr.nframes == nframes)
					{
						foff = (const uint32 *) (lg->rec + ref->off + 8);
						for (uint32 f = 0; f < nframes;)
						{
							uint32		f_end,
										lo,
										hi;

							if (!((need[f >> 6] >> (f & 63)) & 1))
							{
								f++;
								continue;
							}
							f_end = f + 1;
							while (f_end < nframes && ((need[f_end >> 6] >> (f_end & 63)) & 1))
								f_end++;
							lo = foff[f];
							hi = foff[f_end];
							if (lo <= hi && hi <= ref->len - table)
							{
								uint32		abs_lo = ref->off + table + lo;
								uint32		abs_hi = ref->off + table + hi;
								uint32		rfrom = Max(abs_lo, lg->prefix_len);

								if (rfrom < abs_hi)
								{
									if (nr == rcap)
									{
										rcap *= 2;
										ranges = repalloc(ranges, (Size) rcap * sizeof(SiftByteRange));
									}
									ranges[nr++] = (SiftByteRange) {.off = lg->base + rfrom,.len = abs_hi - rfrom,.dst_off = rfrom};
									bytes += abs_hi - rfrom;
								}
							}
							f = f_end;
						}
						partial = true;
						if (sparse_decodes != NULL)
							(*sparse_decodes)++;
					}
				}
			}
		}
		if (!partial)
		{
			lg->loaded[chunks[i]] = true;
			from = Max(ref->off, lg->prefix_len);
			if (from < end)
			{
				if (nr == rcap)
				{
					rcap *= 2;
					ranges = repalloc(ranges, (Size) rcap * sizeof(SiftByteRange));
				}
				ranges[nr++] = (SiftByteRange) {.off = lg->base + from,.len = end - from,.dst_off = from};
				bytes += end - from;
			}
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
	uint32		hdrlen = sift_part_granule_hdrlen(part),
				vlen;
	char	   *hdr;
	SiftChunkRef ref;
	char	   *bytes;

	if (col < 0 || (uint32) col >= part->hdr.ncols || !sift_part_granule_fits(part, gs, gdesc))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Column %d of a granule is outside the part.", col);
	hdr = palloc(hdrlen);
	sift_part_read_bytes(rel, part, gs->off + gdesc->data_off, hdrlen, hdr);
	if (!sift_part_granule_head_ok(part, hdr, gdesc))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A granule of the part does not start with its header.");
	memcpy(&ref, ((const SiftGranuleHeader *) hdr)->chunks + col + 1, sizeof(ref));
	vlen = sift_chunk_validity_len(&ref, gdesc->nrows);
	if ((uint64) ref.off + ref.len > gdesc->data_len || ref.off < hdrlen || (ref.flags & SIFT_CHUNK_ELEMS) || (!(ref.flags & SIFT_CHUNK_COMPRESSED) && ref.len < vlen))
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
	SiftRowVer *vers_palette;
	uint32		vers_palette_n;
	uint8		vers_bit_width;
	bool		vers_v2_loaded;
	uint64		vers_indices_off;
	uint32	   *tstride_off;
	SiftTimeStride *tstride_vals;
	uint32		tstride_ng;
	uint64		tstride_data;
	uint32	   *tid_end;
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

static PartAux *
vers_v2_aux(Relation rel, const SiftPart *part, const SiftGranuleDesc *dir, const SiftSecDirEntry *vs)
{
	PartAux    *a = part_aux(part);

	if (!a->vers_v2_loaded)
	{
		char		hdr_buf[sizeof(SiftVersV2Hdr)];
		SiftVersV2Hdr h;
		uint64		total_rows;
		const char *err;
		uint64		pal_bytes;

		(void) vers_before(part, dir, 0);
		total_rows = a->vers_base[part->hdr.ngranules];
		if (vs->len < sizeof(h))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The compact version section header is truncated.");
		sift_part_read_section_bytes(rel, part, vs, 0, sizeof(h), hdr_buf);
		err = sift_vers_v2_validate_hdr(hdr_buf, vs->len, total_rows, &h);
		if (err != NULL)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "%s.", err);
		pal_bytes = (uint64) h.palette_n * sizeof(SiftRowVer);
		/* check-memory: allow one version palette per opened part, bounded by SIFT_VERS_V2_PALETTE_MAX */
		a->vers_palette = MemoryContextAlloc(a->cx, pal_bytes);
		sift_part_read_section_bytes(rel, part, vs, sizeof(h), pal_bytes, a->vers_palette);
		a->vers_palette_n = h.palette_n;
		a->vers_bit_width = h.bit_width;
		a->vers_indices_off = sift_vers_v2_indices_off(h.palette_n);
		a->vers_v2_loaded = true;
	}
	return a;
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
	if (dir[g].nrows > SIFT_GRANULE_ROWS)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The versions of granule %u lie outside the version section of the part.", g);
	before = vers_before(part, dir, g);
	if ((part->hdr.fmt21_flags & SIFT_PART_F24_COMPACT_VERS) != 0)
	{
		PartAux    *a = vers_v2_aux(rel, part, dir, vs);
		uint8		bw = a->vers_bit_width;
		uint8	   *packed = NULL;
		uint32		bit_off = 0;

		/* check-memory: allow the rows of one granule, at most SIFT_GRANULE_ROWS */
		out = palloc(dir[g].nrows * sizeof(SiftRowVer));
		if (bw > 0)
		{
			uint64		start_bit = before * bw;
			uint64		byte_off = start_bit >> 3;
			uint64		nbytes;

			bit_off = (uint32) (start_bit & 7);
			nbytes = ((uint64) bit_off + (uint64) dir[g].nrows * bw + 7) / 8;
			if (!sift_range_within(a->vers_indices_off + byte_off, nbytes, vs->len))
				SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The compact versions of granule %u lie outside the version section of the part.", g);
			/* check-memory: allow packed version indices for one granule, at most 2 * SIFT_GRANULE_ROWS bytes */
			packed = palloc(Max(nbytes, 1));
			sift_part_read_section_bytes(rel, part, vs, a->vers_indices_off + byte_off, nbytes, packed);
		}
		if (!sift_vers_v2_decode_slice(a->vers_palette, a->vers_palette_n, bw, packed, bit_off, dir[g].nrows, out))
		{
			if (packed != NULL)
				pfree(packed);
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Granule %u has a compact version index past the palette.", g);
		}
		if (packed != NULL)
			pfree(packed);
		return out;
	}
	if (!sift_range_within(before * sizeof(SiftRowVer), (uint64) dir[g].nrows * sizeof(SiftRowVer), vs->len))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The versions of granule %u lie outside the version section of the part.", g);
	/* check-memory: allow the rows of one granule, at most SIFT_GRANULE_ROWS */
	out = palloc(dir[g].nrows * sizeof(SiftRowVer));
	sift_part_read_section_bytes(rel, part, vs, before * sizeof(SiftRowVer), dir[g].nrows * sizeof(SiftRowVer), out);
	return out;
}

/* SEC_TID_OFFSETS of a part, read once and kept with it */
const uint32 *
sift_part_tid_ends(Relation rel, const SiftPart *part)
{
	PartAux    *a = part_aux(part);
	const SiftSecDirEntry *sec;

	if (a->tid_end != NULL)
		return a->tid_end;
	sec = sift_part_section(part, SEC_TID_OFFSETS);
	if (sec == NULL || sec->len != (uint64) part->hdr.ngranules * sizeof(uint32))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The part has no _tid offset for each of its granules.");
	a->tid_end = sift_part_read_section_kept(rel, part, sec, 0, sec->len, a->cx);
	return a->tid_end;
}

static const PartAux *
tstride_aux(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	PartAux    *a = part_aux(part);
	SiftTStrideHeader h;
	Size		off_len,
				data;
	uint32	   *off;

	if (a->tstride_off != NULL)
		return a;
	sift_part_read_section_bytes(rel, part, sec, 0, sizeof(h), &h);
	off_len = ((Size) h.ngranules + 1) * sizeof(uint32);
	data = MAXALIGN(sizeof(h) + off_len);
	if (h.ngranules != part->hdr.ngranules || sec->len != data + (uint64) h.total_strides * sizeof(SiftTimeStride))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The time stride index of the part does not hold its granules.");
	off = palloc(off_len);
	sift_part_read_section_bytes(rel, part, sec, sizeof(h), off_len, off);
	for (uint32 i = 0; i < h.ngranules; i++)
		if (off[i + 1] < off[i] || off[i + 1] > h.total_strides)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "The time stride index of the part does not hold granule %u.", i);
	a->tstride_data = data;
	a->tstride_ng = h.ngranules;
	a->tstride_off = memcpy(MemoryContextAlloc(a->cx, off_len), off, off_len);
	pfree(off);
	if (h.total_strides > 0 && h.total_strides <= 4096)
		a->tstride_vals = sift_part_read_section_kept(rel, part, sec, data, (uint64) h.total_strides * sizeof(SiftTimeStride), a->cx);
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
	if (a->tstride_vals != NULL)
		memcpy(out, a->tstride_vals + a->tstride_off[g], (Size) *n * sizeof(SiftTimeStride));
	else
		sift_part_read_section_bytes(rel, part, sec, a->tstride_data + (uint64) a->tstride_off[g] * sizeof(SiftTimeStride), (uint64) *n * sizeof(SiftTimeStride), out);
	return out;
}
