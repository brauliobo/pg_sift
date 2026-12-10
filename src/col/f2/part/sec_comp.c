#include "core/host.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/part/format.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/page_io.h"

typedef struct SiftSecCompression
{
	uint64		raw_len;
	uint8		alg;
	uint8		reserved[7];
} SiftSecCompression;

StaticAssertDecl(sizeof(SiftSecCompression) == 16, "SiftSecCompression must be 16 bytes");

MemoryContext
sift_part_compress_sections(SiftSecInput *secs, int nsec)
{
	const int alg = sift_colz_available(SIFT_CC_ALG_ZSTD) ? SIFT_CC_ALG_ZSTD : SIFT_CC_ALG_LZ4;
	MemoryContext cx = NULL;

	if (!sift_colz_available(alg))
		return NULL;
	for (int i = 0; i < nsec; i++)
	{
		SiftSecInput *sec = &secs[i];
		Size		bound, len;
		char	   *data;

		if ((sec->tag != SEC_PREAGG && sec->tag != SEC_DERIVED_LIST) || sec->fill != NULL ||
			(sec->flags & SIFT_SEC_FLAG_COMPRESSED) || sec->len <= sizeof(SiftSecCompression) ||
			!AllocSizeIsValid(sec->len) || sec->len > SIFT_SEC_DECOMP_MAX)
			continue;
		bound = sift_colz_bound(alg, sec->len);
		if (bound == 0 || !AllocSizeIsValid(bound + sizeof(SiftSecCompression)))
			continue;
		if (cx == NULL)
			cx = sift_mem_allocset_create(CurrentMemoryContext, "sift compressed sections");
		data = MemoryContextAlloc(cx, bound + sizeof(SiftSecCompression));
		len = sift_colz_compress(alg, 0, sec->data, sec->len, data + sizeof(SiftSecCompression), bound);
		if (len == 0 || len + sizeof(SiftSecCompression) >= sec->len)
		{
			pfree(data);
			continue;
		}
		*(SiftSecCompression *) data = (SiftSecCompression) {.raw_len = sec->len, .alg = alg};
		sec->data = data;
		sec->len = len + sizeof(SiftSecCompression);
		sec->flags = (sec->flags & ~SIFT_SEC_FLAG_NO_CRC) | SIFT_SEC_FLAG_COMPRESSED;
	}
	return cx;
}

static const SiftSecCompression *
compression_header(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, const char *stored)
{
	const SiftSecCompression *hdr = (const SiftSecCompression *) stored;
	const uint8 reserved[sizeof(hdr->reserved)] = {0};

	if ((sec->flags & SIFT_SEC_FLAG_NO_CRC) || sec->len <= sizeof(*hdr) ||
		!AllocSizeIsValid(hdr->raw_len) || hdr->raw_len > SIFT_SEC_DECOMP_MAX || hdr->raw_len <= sec->len ||
		(hdr->alg != SIFT_CC_ALG_ZSTD && hdr->alg != SIFT_CC_ALG_LZ4) ||
		memcmp(hdr->reserved, reserved, sizeof(reserved)) != 0)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x has an invalid compression header.", sec->tag);
	if (!sift_colz_available(hdr->alg))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("sift: section 0x%04x uses unavailable compression algorithm %u", sec->tag, hdr->alg),
						errhint("Build pg_sift with support for the compression library that wrote the section.")));
	return hdr;
}

char *
sift_part_decompress_section(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
							 const char *stored, MemoryContext cx, uint64 *len)
{
	const SiftSecCompression *hdr = compression_header(rel, part, sec, stored);
	char	   *data = MemoryContextAlloc(cx, hdr->raw_len);

	if (!sift_colz_decompress(hdr->alg, stored + sizeof(*hdr), sec->len - sizeof(*hdr), data, hdr->raw_len))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x could not be decompressed.", sec->tag);
	*len = hdr->raw_len;
	return data;
}

void
sift_part_decompress_prefix(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
							const char *stored, void *dst, uint64 len)
{
	const SiftSecCompression *hdr = compression_header(rel, part, sec, stored);

	if (len > hdr->raw_len ||
		!sift_colz_decompress_prefix(hdr->alg, stored + sizeof(*hdr), sec->len - sizeof(*hdr), dst, len))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x could not be decompressed.", sec->tag);
}
