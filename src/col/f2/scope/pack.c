#include "postgres.h"

#include "fmgr.h"
#include "storage/buffile.h"
#include "utils/memutils.h"

#include "col/compress.h"
#include "col/codec/codec.h"
#include "col/f2/scope/scope.h"
#include "core/f2/meta.h"
#include "core/memtrack.h"
#include "core/page_io.h"

#define SCOPE_PACK_RAW		0
#define SCOPE_PACK_ZSTD		1			/* the object as it is (summaries written before the planes) */
#define SCOPE_PACK_PLANES	2			/* the object with its record arrays in byte planes */
/* STOR[STOR-SCOPE-05]: scope object zstd level 19 (level 22 measured equal at 160k rows) */
#define SCOPE_PACK_CHUNKED	3
#define SCOPE_PACK_CHUNKED64	4
#define SCOPE_CHUNK_PLANES	(UINT32_C(1) << 31)
#define SCOPE_CHUNK_BYTES	(64U * 1024)
#define SCOPE_CHUNK_SLOTS	64
#define SCOPE_PIN_SLOTS		16
#define SCOPE_INDEX_SLOTS	128
#define SCOPE_PACK_LEVEL	19
/* the footer of a section of records: their count, a zero, the length of the pool before them (col/f2/cube/object.c) */
#define SCOPE_FOOTER_BYTES	16

typedef struct ScopePackHdr
{
	uint8		alg;
	uint8		nspans;
	uint8		pad[2];
	uint32		rawlen;
} ScopePackHdr;

StaticAssertDecl(sizeof(ScopePackHdr) == 8, "the header keeps the object 8-byte aligned");

typedef struct PlaneSpan
{
	uint32		off;
	uint32		nrec;
	uint32		width;
} PlaneSpan;

/* The records of a section whose footer counts them (levels 0, 1 and 2): they end where the footer begins */
static bool
footer_span(const char *obj, const SiftScopeSecEntry *e, uint32 width, PlaneSpan *span)
{
	uint32		nrec;

	if (e->len < SCOPE_FOOTER_BYTES)
		return false;
	memcpy(&nrec, obj + e->off + e->len - SCOPE_FOOTER_BYTES, sizeof(nrec));
	if ((uint64) nrec * width > e->len - SCOPE_FOOTER_BYTES)
		return false;
	*span = (PlaneSpan) {.off = e->off + e->len - SCOPE_FOOTER_BYTES - (uint64) nrec * width,.nrec = nrec,.width = width};
	return true;
}

/*
 * The record arrays of the object of len bytes, from its trailer, its section directory and its header, which no plane covers: the packed object tells them as the object does.
 * At most one a section; -1 when the object is not one (a damaged section of a part reads as no summary).
 */
static int
plane_spans(const char *obj, uint64 len, PlaneSpan *spans)
{
	SiftScopeTrailer tr;
	SiftScopeSecEntry dir[SIFT_SCOPE_SECTIONS_CAP];
	SiftScopeMetaHeader hdr = {0};
	uint32		ring;
	int			n = 0;

	if (len < sizeof(tr))
		return -1;
	memcpy(&tr, obj + len - sizeof(tr), sizeof(tr));
	if (tr.magic != SIFT_SCOPE_META_MAGIC || tr.nsec > SIFT_SCOPE_SECTIONS_CAP || tr.dir_off > len - sizeof(tr) || len - sizeof(tr) - tr.dir_off != (uint64) tr.nsec * sizeof(*dir))
		return -1;
	memcpy(dir, obj + tr.dir_off, tr.nsec * sizeof(*dir));
	for (uint32 i = 0; i < tr.nsec; i++)
	{
		if (dir[i].off > tr.dir_off || dir[i].len > tr.dir_off - dir[i].off)
			return -1;
		if (dir[i].tag == SEC_SCOPE_HDR && dir[i].len >= sizeof(hdr))
			memcpy(&hdr, obj + dir[i].off, sizeof(hdr));
	}
	if (hdr.magic != SIFT_SCOPE_META_MAGIC)
		return -1;
	ring = hdr.flags & SIFT_SMETA_TOPK_WIDE ? sizeof(SiftScopeTopKEntryWide) : sizeof(SiftScopeTopKEntry);
	for (uint32 i = 0; i < tr.nsec; i++)
	{
		bool		ok = true;

		switch (dir[i].tag)
		{
			case SEC_SCOPE_L0_SLICE:
				ok = footer_span(obj, &dir[i], sizeof(SiftScopeL0SliceEntry), &spans[n++]);
				break;
			case SEC_SCOPE_L1:
				ok = footer_span(obj, &dir[i], sizeof(SiftScopeL1Node), &spans[n++]);
				break;
			case SEC_SCOPE_L2:
				ok = footer_span(obj, &dir[i], sizeof(SiftScopeL2Root), &spans[n++]);
				break;
			case SEC_SCOPE_TOPK:
				if (dir[i].flags == 0)
					spans[n++] = (PlaneSpan) {.off = dir[i].off,.nrec = dir[i].len / ring,.width = ring};
				else if (dir[i].flags == SIFT_SEC_TOPK_BLOCKS && dir[i].len >= sizeof(SiftScopeTopKBlock))
				{
					SiftScopeTopKBlock end;
					const uint64 body = dir[i].len - ((hdr.nkeys + SIFT_SCOPE_KEY_BLOCK - 1) / SIFT_SCOPE_KEY_BLOCK + 1) * sizeof(end);

					memcpy(&end, obj + dir[i].off + dir[i].len - sizeof(end), sizeof(end));
					if (end.raw_off == body && end.stored_off == body)
						spans[n++] = (PlaneSpan) {.off = dir[i].off,.nrec = body / ring,.width = ring};
				}
				break;
		}
		if (!ok)
			return -1;
	}
	return n;
}

/* to: the planes of the records of from (put), or the records of the planes of from */
static void
planes_move(char *to, const char *from, const PlaneSpan *s, bool put)
{
	for (uint64 r = 0; r < s->nrec; r++)
		for (uint32 b = 0; b < s->width; b++)
		{
			const uint64 rec = r * s->width + b,
						plane = b * s->nrec + r;

			to[put ? plane : rec] = from[put ? rec : plane];
		}
}

/* to: the object of len bytes from with its record arrays in planes (put), or from in planes with them as records; false when from is no object */
static bool
planes_apply(char *to, const char *from, uint64 len, bool put)
{
	PlaneSpan	spans[SIFT_SCOPE_SECTIONS_CAP];
	const int	n = plane_spans(from, len, spans);

	memcpy(to, from, len);
	for (int i = 0; i < n; i++)
		planes_move(to + spans[i].off, from + spans[i].off, &spans[i], put);
	return n >= 0;
}

static void
pack_small(const StringInfoData *obj, StringInfo out)
{
	ScopePackHdr h = {.alg = SCOPE_PACK_RAW,.rawlen = obj->len};
	Size		clen = 0;
	char	   *packed = NULL;

	if (sift_colz_available(SIFT_CC_ALG_ZSTD))
	{
		Size		cap = sift_colz_bound(SIFT_CC_ALG_ZSTD, obj->len);
		char	   *planes = palloc(obj->len);
		const bool	whole = planes_apply(planes, obj->data, obj->len, true);

		SIFT_INVARIANT(whole, "scope summary: the object it packs has no trailer");
		packed = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_ZSTD, SCOPE_PACK_LEVEL, planes, obj->len, packed, cap);
		pfree(planes);
	}
	if (clen > 0 && clen < (Size) obj->len)
		h.alg = SCOPE_PACK_PLANES;
	initStringInfo(out);
	appendBinaryStringInfo(out, (char *) &h, sizeof(h));
	if (h.alg == SCOPE_PACK_PLANES)
		appendBinaryStringInfo(out, packed, clen);
	else
		appendBinaryStringInfo(out, obj->data, obj->len);
	if (packed != NULL)
		pfree(packed);
}

static char *
unpack_legacy(char *bytes, uint64 plen, uint64 *len)
{
	ScopePackHdr h;
	char	   *obj,
			   *planes;

	if (bytes == NULL || plen < sizeof(h))
		return NULL;
	memcpy(&h, bytes, sizeof(h));
	*len = h.rawlen;
	if (h.rawlen > MaxAllocSize)
		return NULL;
	if (h.alg == SCOPE_PACK_RAW)
	{
		return plen - sizeof(h) == h.rawlen ? bytes + sizeof(h) : NULL;
	}
	if (h.alg != SCOPE_PACK_ZSTD && h.alg != SCOPE_PACK_PLANES)
		return NULL;
	planes = palloc(h.rawlen);
	if (!sift_colz_decompress(SIFT_CC_ALG_ZSTD, bytes + sizeof(h), plen - sizeof(h), planes, h.rawlen))
		return NULL;
	pfree(bytes);
	if (h.alg == SCOPE_PACK_ZSTD)
		return planes;
	obj = palloc(h.rawlen);
	if (!planes_apply(obj, planes, h.rawlen, false))
		return NULL;
	pfree(planes);
	return obj;
}

typedef struct ScopeChunk
{
	uint32		off;
	uint32		len;
	uint32		crc;
} ScopeChunk;

typedef struct ScopeChunk64
{
	uint64		off;
	uint32		len;
	uint32		crc;
} ScopeChunk64;

typedef struct ScopeChunkSlot
{
	uint32		number;
	uint64		used;
	char	   *bytes;
} ScopeChunkSlot;

typedef struct ScopeReader
{
	Relation	rel;
	const SiftPart *part;
	const SiftSecDirEntry *sec;
	MemoryContext cx;
	uint64		rawlen;
	uint32		nchunks;
	bool		wide;
	uint32		nspans;
	PlaneSpan	spans[SIFT_SCOPE_SECTIONS_CAP];
	uint32		index_first;
	uint32		index_count;
	uint64		tick;
	ScopeChunk64 index[SCOPE_INDEX_SLOTS];
	ScopeChunkSlot slot[SCOPE_CHUNK_SLOTS];
	ScopeChunkSlot pinned[SCOPE_PIN_SLOTS];
	int			npinned;
	char	   *packed;
} ScopeReader;

static uint32
chunk_count(uint64 len)
{
	return len / SCOPE_CHUNK_BYTES + (len % SCOPE_CHUNK_BYTES != 0);
}

static uint64
index_offset(uint32 nspans)
{
	return sizeof(ScopePackHdr) + nspans * sizeof(PlaneSpan);
}

/* Transform only complete records in this chunk. The two fragments of a split record keep their original order. */
static bool
chunk_planes(char *to, const char *from, uint32 off, uint32 len, const PlaneSpan *spans, uint32 nspans, bool put)
{
	bool		moved = false;

	for (uint32 i = 0; i < nspans; i++)
	{
		const PlaneSpan *s = &spans[i];
		uint32		first,
					end;

		if (off + len <= s->off || off >= s->off + (uint64) s->nrec * s->width)
			continue;
		first = off <= s->off ? 0 : (off - s->off + s->width - 1) / s->width;
		end = Min(s->nrec, (off + len - s->off) / s->width);
		if (end <= first + 1)
			continue;
		if (!moved)
			memcpy(to, from, len);
		moved = true;
		{
			uint32		at = s->off + first * s->width - off;

			planes_move(to + at, from + at, &(PlaneSpan) {.nrec = end - first,.width = s->width}, put);
		}
	}
	return moved;
}

void
sift_f2_scope_pack(const StringInfoData *obj, StringInfo out)
{
	ScopePackHdr h = {.alg = SCOPE_PACK_CHUNKED,.rawlen = obj->len};
	ScopeChunk	empty = {0};
	PlaneSpan	spans[SIFT_SCOPE_SECTIONS_CAP];
	uint32		n = chunk_count(h.rawlen);
	int			nspans;
	Size		cap;
	char	   *packed,
			   *planes;

	if (n <= 1)
	{
		pack_small(obj, out);
		return;
	}

	cap = sift_colz_bound(SIFT_CC_ALG_ZSTD, SCOPE_CHUNK_BYTES);
	packed = cap != 0 ? palloc(cap) : NULL;
	planes = cap != 0 ? palloc(SCOPE_CHUNK_BYTES) : NULL;
	nspans = cap != 0 ? plane_spans(obj->data, obj->len, spans) : 0;
	SIFT_INVARIANT(nspans >= 0, "scope summary: invalid chunk plane layout");
	h.nspans = nspans;
	initStringInfo(out);
	appendBinaryStringInfo(out, (char *) &h, sizeof(h));
	appendBinaryStringInfo(out, (char *) spans, nspans * sizeof(*spans));
	for (uint32 i = 0; i < n; i++)
		appendBinaryStringInfo(out, (char *) &empty, sizeof(empty));
	for (uint32 i = 0; i < n; i++)
	{
		uint32		off = i * SCOPE_CHUNK_BYTES;
		uint32		len = Min(SCOPE_CHUNK_BYTES, h.rawlen - off);
		const char *raw = obj->data + off;
		bool		transposed = planes != NULL && chunk_planes(planes, raw, off, len, spans, nspans, true);
		Size		clen = packed != NULL ? sift_colz_compress(SIFT_CC_ALG_ZSTD, SCOPE_PACK_LEVEL, transposed ? planes : raw, len, packed, cap) : 0;
		bool		compressed = clen > 0 && clen < len;
		ScopeChunk	chunk = {.off = out->len,.len = compressed ? clen : len,.crc = sift_crc32c(raw, len)};

		if (compressed && transposed)
			chunk.len |= SCOPE_CHUNK_PLANES;
		memcpy(out->data + index_offset(nspans) + i * sizeof(chunk), &chunk, sizeof(chunk));
		appendBinaryStringInfo(out, compressed ? packed : raw, compressed ? clen : len);
	}
	if (packed != NULL)
	{
		pfree(planes);
		pfree(packed);
	}
}

void
sift_f2_scope_file_read(void *arg, uint64 off, uint64 len, char *out)
{
	BufFile    *file = arg;

	if (BufFileSeek(file, 0, off, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in scope summary file: %m")));
	BufFileReadExact(file, out, len);
}

BufFile *
sift_f2_scope_pack_file(BufFile *raw, uint64 len, uint64 *packed_len)
{
	ScopePackHdr h = {.alg = SCOPE_PACK_CHUNKED64};
	uint32		count = chunk_count(len);
	Size		index_bytes = (Size) count * sizeof(ScopeChunk64);
	ScopeChunk64 *index = palloc(index_bytes);
	BufFile    *file = BufFileCreateTemp(false);
	Size		cap = sift_colz_bound(SIFT_CC_ALG_ZSTD, SCOPE_CHUNK_BYTES);
	char	   *packed = cap != 0 ? palloc(cap) : NULL;
	char	   *buf = palloc(SCOPE_CHUNK_BYTES);
	uint64		at = sizeof(h) + sizeof(len) + index_bytes;

	if (BufFileSeek(file, 0, at, SEEK_SET) != 0 || BufFileSeek(raw, 0, 0, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in scope summary file: %m")));
	for (uint32 i = 0; i < count; i++)
	{
		uint32		bytes = Min(SCOPE_CHUNK_BYTES, len - (uint64) i * SCOPE_CHUNK_BYTES);
		Size		n;

		CHECK_FOR_INTERRUPTS();
		BufFileReadExact(raw, buf, bytes);
		n = packed == NULL ? 0 : sift_colz_compress(SIFT_CC_ALG_ZSTD, SCOPE_PACK_LEVEL, buf, bytes, packed, cap);
		index[i] = (ScopeChunk64) {at, n > 0 && n < bytes ? n : bytes, sift_crc32c(buf, bytes)};
		BufFileWrite(file, index[i].len < bytes ? packed : buf, index[i].len);
		at += index[i].len;
	}
	if (BufFileSeek(file, 0, 0, SEEK_SET) != 0)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not seek in scope summary file: %m")));
	BufFileWrite(file, &h, sizeof(h));
	BufFileWrite(file, &len, sizeof(len));
	BufFileWrite(file, index, index_bytes);
	pfree(index);
	pfree(buf);
	if (packed != NULL)
		pfree(packed);
	*packed_len = at;
	return file;
}

static uint64
reader_index_offset(const ScopeReader *r)
{
	return r->wide ? sizeof(ScopePackHdr) + sizeof(uint64) : index_offset(r->nspans);
}

static ScopeChunk64
chunk_index(ScopeReader *r, uint32 number)
{
	if (number < r->index_first || number - r->index_first >= r->index_count)
	{
		uint64		base = reader_index_offset(r);

		r->index_first = number / SCOPE_INDEX_SLOTS * SCOPE_INDEX_SLOTS;
		r->index_count = Min(SCOPE_INDEX_SLOTS, r->nchunks - r->index_first);
		if (r->wide)
			sift_part_read_section_bytes(r->rel, r->part, r->sec, base + (uint64) r->index_first * sizeof(ScopeChunk64),
										 r->index_count * sizeof(ScopeChunk64), r->index);
		else
		{
			ScopeChunk entries[SCOPE_INDEX_SLOTS];

			sift_part_read_section_bytes(r->rel, r->part, r->sec, base + (uint64) r->index_first * sizeof(ScopeChunk),
										 r->index_count * sizeof(ScopeChunk), entries);
			for (uint32 i = 0; i < r->index_count; i++)
				r->index[i] = (ScopeChunk64) {entries[i].off, entries[i].len, entries[i].crc};
		}
	}
	return r->index[number - r->index_first];
}

static const char *
chunk_get(ScopeReader *r, uint32 number)
{
	ScopeChunkSlot *s = &r->slot[0];
	ScopeChunk64 c;
	uint32		len;
	uint64		data_start = reader_index_offset(r) + (uint64) r->nchunks * (r->wide ? sizeof(ScopeChunk64) : sizeof(ScopeChunk));
	bool		transposed;

	for (int i = 0; i < r->npinned; i++)
		if (r->pinned[i].bytes != NULL && r->pinned[i].number == number)
			return r->pinned[i].bytes;
	for (int i = 0; i < SCOPE_CHUNK_SLOTS; i++)
	{
		ScopeChunkSlot *at = &r->slot[i];

		if (at->bytes != NULL && at->number == number)
		{
			at->used = ++r->tick;
			return at->bytes;
		}
		if (at->used < s->used)
			s = at;
	}
	c = chunk_index(r, number);
	transposed = (c.len & SCOPE_CHUNK_PLANES) != 0;
	c.len &= ~SCOPE_CHUNK_PLANES;
	len = Min(SCOPE_CHUNK_BYTES, r->rawlen - (uint64) number * SCOPE_CHUNK_BYTES);
	if (c.off < data_start || c.off > r->sec->len || c.len == 0 || c.len > len || c.len > r->sec->len - c.off || (transposed && (c.len == len || r->wide)))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope chunk directory entry.");
	if (s->bytes == NULL)
		s->bytes = MemoryContextAlloc(r->cx, SCOPE_CHUNK_BYTES);
	if (c.len == len)
		sift_part_read_section_bytes(r->rel, r->part, r->sec, c.off, c.len, s->bytes);
	else
	{
		if (r->packed == NULL)
			r->packed = MemoryContextAlloc(r->cx, SCOPE_CHUNK_BYTES);
		sift_part_read_section_bytes(r->rel, r->part, r->sec, c.off, c.len, r->packed);
		if (!sift_colz_decompress(SIFT_CC_ALG_ZSTD, r->packed, c.len, s->bytes, len))
			SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid compressed scope chunk.");
		if (transposed)
		{
			memcpy(r->packed, s->bytes, len);
			if (!chunk_planes(s->bytes, r->packed, number * SCOPE_CHUNK_BYTES, len, r->spans, r->nspans, false))
				SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Invalid scope chunk plane layout.");
		}
	}
	if (c.crc != sift_crc32c(s->bytes, len))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope chunk checksum mismatch.");
	s->number = number;
	s->used = ++r->tick;
	return s->bytes;
}

static void
scope_read(void *arg, uint64 off, uint64 len, void *out)
{
	ScopeReader *r = arg;
	char	   *dst = out;

	while (len != 0)
	{
		uint32		local = off % SCOPE_CHUNK_BYTES;
		uint32		take = Min(len, SCOPE_CHUNK_BYTES - local);
		const char *chunk = chunk_get(r, off / SCOPE_CHUNK_BYTES);

		memcpy(dst, chunk + local, take);
		off += take;
		dst += take;
		len -= take;
	}
}

static bool
open_object(Relation rel, const SiftPart *part, SiftScopeSection *obj)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_SCOPE_HDR);
	ScopePackHdr h;
	ScopeReader *reader;
	uint32		n;
	uint64		rawlen;
	bool		wide;

	if (sec == NULL || sec->len < sizeof(h))
		return false;
	sift_part_read_section_bytes(rel, part, sec, 0, sizeof(h), &h);
	wide = h.alg == SCOPE_PACK_CHUNKED64;
	if (h.alg != SCOPE_PACK_CHUNKED && !wide)
	{
		uint64		packed_len;
		char	   *bytes = sift_part_read_section(rel, part, SEC_SCOPE_HDR, &packed_len);

		obj->p = unpack_legacy(bytes, packed_len, &obj->len);
		return obj->p != NULL;
	}
	rawlen = h.rawlen;
	if (wide)
	{
		if (h.nspans != 0 || sec->len < sizeof(h) + sizeof(rawlen))
			return false;
		sift_part_read_section_bytes(rel, part, sec, sizeof(h), sizeof(rawlen), &rawlen);
	}
	if (rawlen == 0 || rawlen / SCOPE_CHUNK_BYTES >= UINT32_MAX || h.nspans > SIFT_SCOPE_SECTIONS_CAP)
		return false;
	n = chunk_count(rawlen);
	reader = palloc0(sizeof(*reader));
	*reader = (ScopeReader) {.rel = rel,.part = part,.sec = sec,.cx = CurrentMemoryContext,.rawlen = rawlen,.nchunks = n,.nspans = h.nspans,.wide = wide};
	if (sec->len < reader_index_offset(reader) + (uint64) n * (wide ? sizeof(ScopeChunk64) : sizeof(ScopeChunk)))
		return false;
	if (reader->nspans > 0)
		sift_part_read_section_bytes(rel, part, sec, sizeof(h), reader->nspans * sizeof(PlaneSpan), reader->spans);
	for (uint32 i = 0; i < reader->nspans; i++)
	{
		const PlaneSpan *s = &reader->spans[i];

		if (s->width == 0 || s->width > SCOPE_CHUNK_BYTES || s->off + (uint64) s->nrec * s->width > h.rawlen)
			return false;
	}
	*obj = (SiftScopeSection) {.len = rawlen,.read = scope_read,.arg = reader};
	return true;
}

static void
pin_chunk(ScopeReader *r, uint32 number)
{
	const char *bytes;

	for (int i = 0; i < r->npinned; i++)
		if (r->pinned[i].number == number)
			return;
	if (r->npinned == SCOPE_PIN_SLOTS)
		return;
	bytes = chunk_get(r, number);
	for (int i = 0; i < SCOPE_CHUNK_SLOTS; i++)
		if (r->slot[i].bytes == bytes)
		{
			r->pinned[r->npinned++] = (ScopeChunkSlot) {.number = number,.bytes = r->slot[i].bytes};
			r->slot[i] = (ScopeChunkSlot) {0};
			return;
		}
}

static void
pin_range(ScopeReader *r, uint64 off, uint64 len)
{
	uint32		first,
				last;

	if (len == 0 || off >= r->rawlen)
		return;
	first = (uint32) (off / SCOPE_CHUNK_BYTES);
	last = (uint32) (Min(off + len, r->rawlen) - 1) / SCOPE_CHUNK_BYTES;
	for (uint32 c = first; c <= last && r->npinned < SCOPE_PIN_SLOTS; c++)
		pin_chunk(r, c);
}

bool
sift_f2_scope_open_part_here(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags)
{
	SiftScopeSection obj = {0};
	bool		ok = open_object(rel, part, &obj) && sift_scope_meta_open_range(m, &obj, flags);

	if (ok && obj.read == scope_read)
	{
		ScopeReader *r = obj.arg;

		pin_range(r, m->keydir.off, m->keydir.len);
		pin_range(r, 0, sizeof(m->hdr));
		pin_range(r, m->partmap.off, m->partmap.len);
	}
	return ok;
}

bool
sift_f2_scope_open_part(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope summary");
	MemoryContext old = MemoryContextSwitchTo(cx);
	bool		ok = sift_f2_scope_open_part_here(rel, part, m, flags);

	MemoryContextSwitchTo(old);
	if (ok)
		m->owner = cx;
	else
		MemoryContextDelete(cx);
	return ok;
}

const SiftManifestScopeRef *
sift_f2_scope_ref(const SiftPlanSnapshot *plan, int ord)
{
	for (int i = 0; i < plan->nscopes; i++)
		if (plan->scopes[i].scope_ord == ord && (plan->scopes[i].flags & SIFT_SCOPEREF_ACTIVE))
			return &plan->scopes[i];
	return NULL;
}

void
sift_f2_scope_open_ref(Relation rel, const SiftManifestScopeRef *ref, SiftScopeMeta *m, uint32 flags)
{
	if (!sift_f2_scope_open_part(rel, sift_part_open(rel, ref->header_blk, ref->meta_gen, 0), m, flags))
		SIFT_CORRUPT(rel, "The summary of scope %d is damaged.", ref->scope_ord);
}

#ifdef SIFT_TESTING

static bool
check_legacy_pack(void)
{
	typedef struct LegacyObject
	{
		SiftScopeMetaHeader hdr;
		SiftScopeTopKEntry ring[32];
		SiftScopeSecEntry dir[2];
		SiftScopeTrailer trailer;
	} LegacyObject;
	LegacyObject raw = {.hdr = {.magic = SIFT_SCOPE_META_MAGIC}};
	ScopePackHdr hdr = {.rawlen = sizeof(raw)};
	char	   *decoded;
	uint64		len = 0;
	StringInfoData packed;
	Size		cap = sift_colz_bound(SIFT_CC_ALG_ZSTD, sizeof(raw));
	char	   *bytes = palloc(sizeof(hdr) + Max(cap, sizeof(raw)));

	raw.dir[0] = (SiftScopeSecEntry) {.tag = SEC_SCOPE_HDR,.len = sizeof(raw.hdr)};
	raw.dir[1] = (SiftScopeSecEntry) {.tag = SEC_SCOPE_TOPK,.off = offsetof(LegacyObject, ring),.len = sizeof(raw.ring)};
	raw.trailer = (SiftScopeTrailer) {SIFT_SCOPE_META_MAGIC, 2, offsetof(LegacyObject, dir)};
	for (uint32 i = 0; i < lengthof(raw.ring); i++)
		raw.ring[i] = (SiftScopeTopKEntry) {i * 512, i * 8};

	memcpy(bytes, &hdr, sizeof(hdr));
	memcpy(bytes + sizeof(hdr), &raw, sizeof(raw));
	decoded = unpack_legacy(bytes, sizeof(hdr) + sizeof(raw), &len);
	if (decoded == NULL || len != sizeof(raw) || memcmp(decoded, &raw, len) != 0)
		return false;
	if (cap == 0)
		return true;

	hdr.alg = SCOPE_PACK_ZSTD;
	memcpy(bytes, &hdr, sizeof(hdr));
	cap = sift_colz_compress(SIFT_CC_ALG_ZSTD, SCOPE_PACK_LEVEL, &raw, sizeof(raw), bytes + sizeof(hdr), cap);
	decoded = unpack_legacy(bytes, sizeof(hdr) + cap, &len);
	if (decoded == NULL || len != sizeof(raw) || memcmp(decoded, &raw, len) != 0)
		return false;

	pack_small(&(StringInfoData) {.data = (char *) &raw,.len = sizeof(raw)}, &packed);
	if ((uint8) packed.data[0] != SCOPE_PACK_PLANES)
		return false;
	decoded = unpack_legacy(packed.data, packed.len, &len);
	return decoded != NULL && len == sizeof(raw) && memcmp(decoded, &raw, len) == 0;
}
PG_FUNCTION_INFO_V1(sift_test_scope_pack_legacy);

Datum
sift_test_scope_pack_legacy(PG_FUNCTION_ARGS)
{
	PG_RETURN_BOOL(check_legacy_pack());
}

#endif
