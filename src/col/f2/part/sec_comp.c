#include "core/host.h"

#include "miscadmin.h"
#include "port/pg_crc32c.h"

#include "col/codec/codec.h"
#include "col/compress.h"
#include "col/f2/lookup/sec.h"
#include "col/f2/meta.h"
#include "col/f2/part/format.h"
#include "core/limits.h"
#include "core/memtrack.h"
#include "core/page_io.h"
#include "core/sift.h"

typedef struct SiftSecCompression
{
	uint64		raw_len;
	uint8		alg;
	uint8		reserved[7];
} SiftSecCompression;

StaticAssertDecl(sizeof(SiftSecCompression) == 16, "SiftSecCompression must be 16 bytes");

#define SIFT_SEC_BLK_CACHE_SLOTS 4

struct SiftSecBlockDir
{
	MemoryContext cx;
	SiftSecBlockHdr hdr;
	SiftSecBlockDesc *descs;
	uint32		cached_blk[SIFT_SEC_BLK_CACHE_SLOTS];
	uint32		cached_age[SIFT_SEC_BLK_CACHE_SLOTS];
	char	   *cached_data[SIFT_SEC_BLK_CACHE_SLOTS];
	uint32		cache_tick;
};

#ifdef SIFT_TESTING
static SiftBlockedSecStats blocked_stats;

const SiftBlockedSecStats *
sift_blocked_sec_stats(void)
{
	return &blocked_stats;
}

void
sift_blocked_sec_stats_reset(void)
{
	memset(&blocked_stats, 0, sizeof(blocked_stats));
}
#endif

static bool
compress_section_blocked(SiftSecInput *sec, int alg, MemoryContext *cxp)
{
	const uint32 blk_sz = SIFT_SEC_BLOCK_SIZE;
	const uint32 nblocks = (uint32) ((sec->len + blk_sz - 1) / blk_sz);
	const uint64 dir_bytes = sizeof(SiftSecBlockHdr) + (uint64) nblocks * sizeof(SiftSecBlockDesc);
	const uint64 max_out = dir_bytes + sec->len;
	const Size	comp_bound = sift_colz_bound(alg, blk_sz);
	char	   *out;
	char	   *comp_buf;
	char	   *fill_buf = NULL;
	SiftSecBlockDesc *descs;
	SiftSecBlockHdr hdr;
	pg_crc32c	dcrc;
	uint64		pos = dir_bytes;

	if (!AllocSizeIsValid(max_out) || comp_bound == 0)
		return false;
	if (*cxp == NULL)
		*cxp = sift_mem_allocset_create(CurrentMemoryContext, "sift compressed sections");
	out = MemoryContextAlloc(*cxp, max_out);
	descs = (SiftSecBlockDesc *) (out + sizeof(SiftSecBlockHdr));
	comp_buf = palloc(comp_bound + (sec->fill != NULL ? blk_sz : 0));
	if (sec->fill != NULL)
		fill_buf = comp_buf + comp_bound;

	for (uint32 b = 0; b < nblocks; b++)
	{
		const uint64 raw_off = (uint64) b * blk_sz;
		const uint32 raw_len = (uint32) Min((uint64) blk_sz, sec->len - raw_off);
		const char *src;
		Size		clen;
		uint32		store_len;
		uint16		store_alg;

		if (fill_buf != NULL)
		{
			CHECK_FOR_INTERRUPTS();
			sec->fill(sec->fill_arg, raw_off, raw_len, fill_buf);
			src = fill_buf;
		}
		else
			src = (const char *) sec->data + raw_off;
		clen = sift_colz_compress(alg, 0, src, raw_len, comp_buf, comp_bound);

		if (clen > 0 && clen < raw_len)
		{
			memcpy(out + pos, comp_buf, clen);
			store_len = (uint32) clen;
			store_alg = (uint16) alg;
		}
		else
		{
			memcpy(out + pos, src, raw_len);
			store_len = raw_len;
			store_alg = SIFT_CC_ALG_NONE;
		}
		descs[b] = (SiftSecBlockDesc) {
			.off = pos,
			.comp_len = store_len,
			.raw_len = raw_len,
			.crc32c = sift_crc32c(out + pos, store_len),
			.alg = store_alg,
			.flags = 0
		};
		pos += store_len;
	}
	pfree(comp_buf);

	hdr = (SiftSecBlockHdr) {
		.magic = SIFT_SEC_BLK_MAGIC,
		.version = SIFT_SEC_BLK_VER,
		.alg = (uint16) alg,
		.block_size = blk_sz,
		.nblocks = nblocks,
		.raw_len = sec->len,
		.dir_crc32c = 0,
		.reserved = 0
	};
	INIT_CRC32C(dcrc);
	COMP_CRC32C(dcrc, &hdr, sizeof(hdr));
	COMP_CRC32C(dcrc, descs, (Size) nblocks * sizeof(SiftSecBlockDesc));
	FIN_CRC32C(dcrc);
	hdr.dir_crc32c = dcrc;
	memcpy(out, &hdr, sizeof(hdr));

	sec->data = out;
	sec->len = pos;
	sec->fill = NULL;
	sec->fill_arg = NULL;
	sec->flags = (sec->flags & ~(SIFT_SEC_FLAG_NO_CRC | SIFT_SEC_FLAG_COMPRESSED)) | SIFT_SEC_FLAG_BLOCKED;
	return true;
}

static MemoryContext
compress_sections_impl(SiftSecInput *secs, int nsec, bool allow_blocked, bool allow_f24_comp)
{
	const int	alg = sift_colz_available(SIFT_CC_ALG_ZSTD) ? SIFT_CC_ALG_ZSTD : SIFT_CC_ALG_LZ4;
	MemoryContext cx = NULL;

	if (!sift_colz_available(alg))
		return NULL;
	for (int i = 0; i < nsec; i++)
	{
		SiftSecInput *sec = &secs[i];
		Size		bound,
					len;
		char	   *data;

		if (!sift_section_allows_compress(sec->tag) ||
			(!allow_f24_comp && sec->tag == SEC_LOOKUP_DEPS) ||
			(sec->flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) ||
			sec->len <= sizeof(SiftSecCompression) ||
			!AllocSizeIsValid(sec->len) || sec->len > SIFT_SEC_DECOMP_MAX)
			continue;
		if (allow_blocked && sift_section_allows_blocked(sec->tag) && sec->len > SIFT_SEC_BLOCK_SIZE &&
			(sec->tag != SEC_LOOKUP_DEPS || sec->fill != NULL))
		{
			if (compress_section_blocked(sec, alg, &cx))
				continue;
		}
		if (sec->fill != NULL)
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
		*(SiftSecCompression *) data = (SiftSecCompression) {.raw_len = sec->len,.alg = alg};
		sec->data = data;
		sec->len = len + sizeof(SiftSecCompression);
		sec->flags = (sec->flags & ~SIFT_SEC_FLAG_NO_CRC) | SIFT_SEC_FLAG_COMPRESSED;
	}
	return cx;
}

MemoryContext
sift_part_compress_sections(SiftSecInput *secs, int nsec, bool allow_blocked)
{
	return compress_sections_impl(secs, nsec, allow_blocked, true);
}

static void
read_sec_raw(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, uint64 off, uint64 len, void *dst)
{
	if (!sift_range_within(off, len, sec->len))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x raw read [%llu, +%llu) exceeds %llu bytes.",
						 sec->tag, (unsigned long long) off, (unsigned long long) len, (unsigned long long) sec->len);
	if (len == 0)
		return;
	if (sec->flags & SIFT_SEC_FLAG_INLINE)
		memcpy(dst, part->inline_payload + sec->off + off, len);
	else
		sift_part_read_bytes(rel, part, sec->off + off, len, dst);
}

static void
validate_blocked_hdr(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, const SiftSecBlockHdr *hdr)
{
	uint64		expect_blocks;
	uint64		dir_bytes;

	if (hdr->magic != SIFT_SEC_BLK_MAGIC || hdr->version != SIFT_SEC_BLK_VER ||
		hdr->block_size != SIFT_SEC_BLOCK_SIZE || hdr->reserved != 0 ||
		hdr->raw_len == 0 || !AllocSizeIsValid(hdr->raw_len) || hdr->raw_len > SIFT_SEC_DECOMP_MAX ||
		hdr->nblocks == 0)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x has an invalid blocked header.", sec->tag);
	expect_blocks = (hdr->raw_len + hdr->block_size - 1) / hdr->block_size;
	dir_bytes = sizeof(SiftSecBlockHdr) + (uint64) hdr->nblocks * sizeof(SiftSecBlockDesc);
	if (expect_blocks != hdr->nblocks || dir_bytes > sec->len)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x blocked directory bounds are invalid.", sec->tag);
}

SiftSecBlockDir *
sift_part_blocked_dir_open(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, MemoryContext cx)
{
	SiftSecBlockHdr hdr,
				hdr_check;
	SiftSecBlockDir *dir;
	uint64		dir_bytes;
	Size		descs_bytes;
	pg_crc32c	dcrc;

	if (sec->len < sizeof(hdr))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x has a truncated blocked header.", sec->tag);
	read_sec_raw(rel, part, sec, 0, sizeof(hdr), &hdr);
	validate_blocked_hdr(rel, part, sec, &hdr);

	descs_bytes = (Size) hdr.nblocks * sizeof(SiftSecBlockDesc);
	dir_bytes = sizeof(hdr) + descs_bytes;
	dir = MemoryContextAllocZero(cx, sizeof(*dir) + descs_bytes);
	dir->cx = cx;
	dir->hdr = hdr;
	dir->descs = (SiftSecBlockDesc *) (dir + 1);
	for (int s = 0; s < SIFT_SEC_BLK_CACHE_SLOTS; s++)
		dir->cached_blk[s] = UINT32_MAX;
	read_sec_raw(rel, part, sec, sizeof(hdr), descs_bytes, dir->descs);

	hdr_check = hdr;
	hdr_check.dir_crc32c = 0;
	INIT_CRC32C(dcrc);
	COMP_CRC32C(dcrc, &hdr_check, sizeof(hdr_check));
	COMP_CRC32C(dcrc, dir->descs, descs_bytes);
	FIN_CRC32C(dcrc);
	if (!EQ_CRC32C(dcrc, hdr.dir_crc32c))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x blocked directory checksum mismatch.", sec->tag);

	for (uint32 b = 0; b < hdr.nblocks; b++)
	{
		const SiftSecBlockDesc *bd = &dir->descs[b];
		const uint32 expect_raw = b + 1 < hdr.nblocks ? hdr.block_size :
			(uint32) (hdr.raw_len - (uint64) b * hdr.block_size);

		if (bd->flags != 0 || bd->raw_len != expect_raw ||
			(bd->alg != SIFT_CC_ALG_NONE && bd->alg != SIFT_CC_ALG_LZ4 && bd->alg != SIFT_CC_ALG_ZSTD) ||
			(bd->alg == SIFT_CC_ALG_NONE ? bd->comp_len != bd->raw_len : bd->comp_len == 0) ||
			bd->off < dir_bytes || !sift_range_within(bd->off, bd->comp_len, sec->len))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x block %u descriptor is invalid.", sec->tag, b);
	}
#ifdef SIFT_TESTING
	blocked_stats.dir_opens++;
#endif
	return dir;
}

uint64
sift_part_blocked_dir_raw_len(const SiftSecBlockDir *dir)
{
	return dir->hdr.raw_len;
}

static void
decode_one_block(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
				 const SiftSecBlockDir *dir, uint32 blk, char *dst)
{
	const SiftSecBlockDesc *bd = &dir->descs[blk];

	if (bd->alg == SIFT_CC_ALG_NONE)
	{
		read_sec_raw(rel, part, sec, bd->off, bd->comp_len, dst);
		if (sift_crc32c(dst, bd->comp_len) != bd->crc32c)
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x block %u checksum mismatch.", sec->tag, blk);
	}
	else
	{
		char	   *comp;

		if (!sift_colz_available(bd->alg))
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
							errmsg("sift: section 0x%04x block %u uses unavailable compression algorithm %u",
								   sec->tag, blk, bd->alg),
							errhint("Build pg_sift with support for the compression library that wrote the section.")));
		comp = palloc(bd->comp_len);
		read_sec_raw(rel, part, sec, bd->off, bd->comp_len, comp);
		if (sift_crc32c(comp, bd->comp_len) != bd->crc32c)
		{
			pfree(comp);
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x block %u checksum mismatch.", sec->tag, blk);
		}
		if (!sift_colz_decompress(bd->alg, comp, bd->comp_len, dst, bd->raw_len))
		{
			pfree(comp);
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x block %u could not be decompressed.", sec->tag, blk);
		}
		pfree(comp);
	}
#ifdef SIFT_TESTING
	blocked_stats.blocks_decoded++;
	blocked_stats.bytes_decoded += bd->raw_len;
	blocked_stats.comp_bytes_read += bd->comp_len;
#endif
}

static int
sec_block_cache_find(const SiftSecBlockDir *dir, uint32 blk)
{
	for (int s = 0; s < SIFT_SEC_BLK_CACHE_SLOTS; s++)
		if (dir->cached_blk[s] == blk && dir->cached_data[s] != NULL)
			return s;
	return -1;
}

static char *
sec_block_cache_get(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
					SiftSecBlockDir *dir, uint32 blk)
{
	int			slot = sec_block_cache_find(dir, blk);

	if (slot >= 0)
	{
		dir->cached_age[slot] = ++dir->cache_tick;
#ifdef SIFT_TESTING
		blocked_stats.cache_hits++;
#endif
		return dir->cached_data[slot];
	}
	slot = 0;
	for (int s = 1; s < SIFT_SEC_BLK_CACHE_SLOTS; s++)
	{
		if (dir->cached_blk[s] == UINT32_MAX)
		{
			slot = s;
			break;
		}
		if (dir->cached_blk[slot] != UINT32_MAX && dir->cached_age[s] < dir->cached_age[slot])
			slot = s;
	}
	if (dir->cached_data[slot] == NULL)
		dir->cached_data[slot] = MemoryContextAlloc(dir->cx, dir->hdr.block_size);
	decode_one_block(rel, part, sec, dir, blk, dir->cached_data[slot]);
	dir->cached_blk[slot] = blk;
	dir->cached_age[slot] = ++dir->cache_tick;
	return dir->cached_data[slot];
}

void
sift_part_blocked_read_slice(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
							 SiftSecBlockDir *dir, uint64 off, uint64 len, void *dst)
{
	const uint32 blk_sz = dir->hdr.block_size;
	char	   *out = dst;

	if (!sift_range_within(off, len, dir->hdr.raw_len))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "A read of %llu bytes at %llu is past the %llu bytes of section 0x%04x.",
						 (unsigned long long) len, (unsigned long long) off,
						 (unsigned long long) dir->hdr.raw_len, sec->tag);
	if (len == 0)
		return;

	while (len > 0)
	{
		const uint32 blk = (uint32) (off / blk_sz);
		const uint32 in_blk = (uint32) (off % blk_sz);
		const uint32 take = (uint32) Min(len, (uint64) (dir->descs[blk].raw_len - in_blk));
		const char *data = sec_block_cache_get(rel, part, sec, dir, blk);

		memcpy(out, data + in_blk, take);
		out += take;
		off += take;
		len -= take;
	}
}

char *
sift_part_blocked_decompress_all(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec,
								 SiftSecBlockDir *dir, MemoryContext cx, uint64 *len)
{
	const uint32 blk_sz = dir->hdr.block_size;
	char	   *data = MemoryContextAlloc(cx, dir->hdr.raw_len);

	for (uint32 b = 0; b < dir->hdr.nblocks; b++)
	{
		char	   *at = data + (uint64) b * blk_sz;
		int			slot = sec_block_cache_find(dir, b);

		CHECK_FOR_INTERRUPTS();
		if (slot >= 0)
		{
			memcpy(at, dir->cached_data[slot], dir->descs[b].raw_len);
#ifdef SIFT_TESTING
			blocked_stats.cache_hits++;
#endif
		}
		else
			decode_one_block(rel, part, sec, dir, b, at);
	}
	*len = dir->hdr.raw_len;
	return data;
}

void
sift_part_check_blocked_section(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	SiftSecBlockDir *dir;
	char	   *scratch;

	if (!(sec->flags & SIFT_SEC_FLAG_NO_CRC))
	{
		pg_crc32c	crc;
		char	   *buf = palloc(SIFT_SEC_BLOCK_SIZE);

		INIT_CRC32C(crc);
		for (uint64 off = 0; off < sec->len; off += SIFT_SEC_BLOCK_SIZE)
		{
			const uint64 n = Min((uint64) SIFT_SEC_BLOCK_SIZE, sec->len - off);

			CHECK_FOR_INTERRUPTS();
			read_sec_raw(rel, part, sec, off, n, buf);
			COMP_CRC32C(crc, buf, n);
		}
		FIN_CRC32C(crc);
		pfree(buf);
		if (!EQ_CRC32C(crc, sec->crc32c))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x of the part does not match its checksum.", sec->tag);
	}
	dir = sift_part_blocked_dir_open(rel, part, sec, CurrentMemoryContext);
	scratch = palloc(dir->hdr.block_size);
	for (uint32 b = 0; b < dir->hdr.nblocks; b++)
	{
		CHECK_FOR_INTERRUPTS();
		decode_one_block(rel, part, sec, dir, b, scratch);
	}
	pfree(scratch);
	pfree(dir);
}

static const SiftSecCompression *
compression_header(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec, const char *stored)
{
	const SiftSecCompression *hdr = (const SiftSecCompression *) stored;
	const uint8 reserved[sizeof(hdr->reserved)] = {0};

	if ((sec->flags & SIFT_SEC_FLAG_NO_CRC) || sec->len <= sizeof(*hdr) ||
		!AllocSizeIsValid(hdr->raw_len) || hdr->raw_len > SIFT_SEC_DECOMP_MAX || hdr->raw_len <= sec->len ||
		!sift_section_codec_valid(sec->tag, hdr->alg) ||
		memcmp(hdr->reserved, reserved, sizeof(reserved)) != 0)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x has an invalid compression header.", sec->tag);
	if (!sift_colz_available(hdr->alg))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
						errmsg("sift: section 0x%04x uses unavailable compression algorithm %u", sec->tag, hdr->alg),
						errhint("Build pg_sift with support for the compression library that wrote the section.")));
	return hdr;
}

uint64
sift_part_decoded_size(Relation rel, const SiftPart *part, const SiftSecDirEntry *sec)
{
	SiftSecCompression hdr;

	if (sec->flags & SIFT_SEC_FLAG_BLOCKED)
	{
		SiftSecBlockHdr bhdr;

		if (sec->len < sizeof(bhdr))
			SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x has a truncated blocked header.", sec->tag);
		read_sec_raw(rel, part, sec, 0, sizeof(bhdr), &bhdr);
		validate_blocked_hdr(rel, part, sec, &bhdr);
		return bhdr.raw_len;
	}
	if (!(sec->flags & SIFT_SEC_FLAG_COMPRESSED))
		return sec->len;
	if (sec->len <= sizeof(hdr))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Section 0x%04x has a truncated compression header.", sec->tag);
	read_sec_raw(rel, part, sec, 0, sizeof(hdr), &hdr);
	return compression_header(rel, part, sec, (const char *) &hdr)->raw_len;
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

/*
 * Derive required-to-read preagg capability bits (46/47) from the uncompressed
 * PAG2 header version actually present in a section before compression.
 */
static uint64
preagg_section_compat(const SiftSecInput *sec)
{
	const char *raw;
	uint64		raw_len;
	SiftPreaggSecHdr hdr;

	if (sec->data == NULL || sec->fill != NULL ||
		(sec->flags & (SIFT_SEC_FLAG_COMPRESSED | SIFT_SEC_FLAG_BLOCKED)) != 0)
		return 0;

	if (sec->tag == SEC_PREAGG || sec->tag == SEC_PREAGG_ROLLUP)
	{
		raw = (const char *) sec->data;
		raw_len = sec->len;
	}
	else if (sec->tag == SEC_DERIVED_LIST)
	{
		SiftDerivedListHdr dlh;

		if (sec->len < sizeof(dlh))
			return 0;
		memcpy(&dlh, sec->data, sizeof(dlh));
		if (dlh.magic != SIFT_DERIVED_MAGIC || dlh.preagg_len < sizeof(hdr) ||
			dlh.preagg_off < sizeof(dlh) || (uint64) dlh.preagg_off + dlh.preagg_len > sec->len)
			return 0;
		raw = (const char *) sec->data + dlh.preagg_off;
		raw_len = dlh.preagg_len;
	}
	else
		return 0;

	if (raw_len < sizeof(hdr))
		return 0;
	memcpy(&hdr, raw, sizeof(hdr));
	if (hdr.magic != SIFT_PREAGG_MAGIC)
		return 0;
	if (hdr.version >= SIFT_PREAGG_SEEK_VERSION)
		return SIFT_F24_PAG2_COMPACT | SIFT_F24_SOA_PAG2 | SIFT_F25_PAG2_SEEK;
	if (hdr.version >= SIFT_PREAGG_SOA_VERSION)
		return SIFT_F24_PAG2_COMPACT | SIFT_F24_SOA_PAG2;
	if (hdr.version >= SIFT_PREAGG_VERSION)
		return SIFT_F24_PAG2_COMPACT;
	return 0;
}

/*
 * Shared section preparation across ordinary, streaming, packed, and derived part writers:
 * canonicalizes tags, validates against the tags.h wire registry, collects required
 * relation capability bits from the uncompressed payloads, and compresses eligible sections.
 */
MemoryContext
sift_part_prepare_sections(SiftSecInput *secs, int nsec, uint16 hdr_ver,
						   uint32 *fmt21_flags, uint64 *req_compat_out)
{
	MemoryContext compressed = NULL;
	uint64		req_compat = 0;

	for (int i = 0; i < nsec; i++)
		if (hdr_ver < SIFT_PARTHDR_VERSION_2_1 && secs[i].tag == SEC_GRANULE_SOURCE_GENS)
			secs[i].tag = SEC_COMPACT_SOURCE_GENS;
	qsort(secs, nsec, sizeof(SiftSecInput), sift_part_secin_cmp);
	for (int i = 0; i < nsec; i++)
	{
		if (i > 0 && secs[i].tag == secs[i - 1].tag)
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE),
							errmsg("sift: section 0x%04x given twice", secs[i].tag)));
#ifndef SIFT_TESTING
		if (!sift_section_known(secs[i].tag))
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE),
							errmsg("sift: unknown section tag 0x%04x", secs[i].tag)));
#endif
		if (!sift_section_flags_allowed(secs[i].tag, secs[i].flags))
			ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE),
							errmsg("sift: section 0x%04x has invalid flags 0x%x", secs[i].tag, secs[i].flags)));
		if (secs[i].tag == SEC_GRANULE_SOURCE_GENS)
			req_compat |= SIFT_F21_GRANULE_SOURCES;
		else if (secs[i].tag == SEC_PREAGG || secs[i].tag == SEC_PREAGG_ROLLUP || secs[i].tag == SEC_DERIVED_LIST)
			req_compat |= preagg_section_compat(&secs[i]);
		else if (secs[i].tag == SEC_MERGEABLE_STATS)
			req_compat |= SIFT_F24_MERGEABLE_STATS;
		else if (secs[i].tag == SEC_PREAGG_CELL_COUNTS)
			req_compat |= SIFT_F24_PREAGG_CELL_COUNTS;
	}
	if (hdr_ver >= SIFT_PARTHDR_VERSION_2_1)
	{
		compressed = compress_sections_impl(secs, nsec, hdr_ver >= SIFT_PARTHDR_VERSION_2_3,
											hdr_ver >= SIFT_PARTHDR_VERSION_2_4 && sift_format_version >= SIFT_F2_FMT_2_4);
		for (int i = 0; i < nsec; i++)
		{
			if (secs[i].flags & SIFT_SEC_FLAG_COMPRESSED)
				*fmt21_flags |= SIFT_PART_F21_SEC_COMP;
			if (secs[i].flags & SIFT_SEC_FLAG_BLOCKED)
				*fmt21_flags |= SIFT_PART_F24_BLOCKED_SEC;
		}
	}
	if (req_compat_out != NULL)
		*req_compat_out = req_compat;
	return compressed;
}

void
sift_part_publish_caps(Relation rel, uint16 hdr_ver, uint32 fmt21_flags, uint64 req_compat)
{
	uint64		add_bits = req_compat |
		((fmt21_flags & SIFT_PART_F21_WIDE) ? SIFT_F21_WIDE_PARTS : 0) |
		((fmt21_flags & SIFT_PART_F21_DYN_JSONB) ? SIFT_F21_DYN_JSONB : 0) |
		((fmt21_flags & SIFT_PART_F21_COPART_HYBRID) ? SIFT_F21_COPART_HYBRID : 0) |
		((fmt21_flags & SIFT_PART_F21_SEC_COMP) ? SIFT_F21_SEC_COMP : 0) |
		((fmt21_flags & SIFT_PART_F24_BLOCKED_SEC) ? SIFT_F24_BLOCKED_SECTIONS : 0) |
		((fmt21_flags & SIFT_PART_F24_COMPACT_VERS) ? SIFT_F24_COMPACT_VERS : 0);
	SiftColMetaPageData meta;
	uint16		target_minor;

	if (rel == NULL || add_bits == 0 || RelationGetNumberOfBlocks(rel) == 0 || !sift_meta_is_f2(rel))
		return;
	meta = sift_col_meta_read(rel);
	if ((req_compat & SIFT_F25_PAG2_SEEK) != 0 && sift_f25_write_allowed() &&
		meta.common.format_minor >= SIFT_F2_FMT_2_4)
		target_minor = SIFT_F2_FMT_2_5;
	else if ((fmt21_flags & SIFT_PART_F24_COMPACT_VERS) != 0 ||
			 (req_compat & (SIFT_F24_MERGEABLE_STATS | SIFT_F24_PREAGG_CELL_COUNTS | SIFT_F25_PAG2_SEEK)) != 0)
		target_minor = SIFT_F2_FMT_2_4;
	else if ((fmt21_flags & SIFT_PART_F24_BLOCKED_SEC) != 0)
		target_minor = SIFT_F2_FMT_2_3;
	else if (hdr_ver >= SIFT_PARTHDR_VERSION_2_1 &&
			 (add_bits & ~(SIFT_F24_PAG2_COMPACT | SIFT_F24_SOA_PAG2)) != 0)
		target_minor = SIFT_F2_FMT_2_1;
	else
		target_minor = SIFT_F2_FMT_2_0;
	if ((meta.common.compat_flags & add_bits) != add_bits ||
		(target_minor >= SIFT_F2_FMT_2_5 && meta.common.format_minor < target_minor))
		sift_col_meta_upgrade_minor(rel, target_minor, add_bits);
}
