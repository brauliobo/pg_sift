/*
 * col/f2/scope/delta_journal.c - Format 2.5 persistent O(delta) journal
 *   (SEC_SCOPE_DELTA_JOURNAL, 0x0426).
 *
 * Stores a small LZ4-compressed flat SiftScopeMeta containing only the updated
 * scope keys (plus current part_map, absorbed tombstones, and journal stamps)
 * in a single inline SiftPart page referencing the immutable base SCT2 opt-split part.
 */
#include "postgres.h"

#include "lib/stringinfo.h"

#include "col/compress.h"
#include "col/f2/cube/native_v3.h"
#include "col/f2/cube/opt_stream.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/scope/chunk_tree.h"
#include "col/f2/scope/delta_journal.h"
#include "col/f2/scope/int.h"
#include "core/f2/meta.h"
#include "core/maint/pace.h"
#include "core/page_io.h"

bool
sift_scope_dj_read_hdr(Relation rel, const SiftPart *part, ScopeDeltaJournalHdr *out)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_SCOPE_DELTA_JOURNAL);

	if (sec == NULL || sec->len < sizeof(*out))
		return false;
	sift_part_read_section_bytes(rel, part, sec, 0, sizeof(*out), out);
	if (out->magic != SIFT_SCOPE_DELTA_MAGIC || out->version != SIFT_SCOPE_DELTA_VER ||
		(out->flags & ~(SIFT_SCOPE_DJ_LZ4 | SIFT_SCOPE_DJ_ZSTD)) != 0 ||
		!BlockNumberIsValid(out->base_header_blk) || out->base_part_gen == 0 ||
		out->raw_len == 0 || out->raw_len > MaxAllocSize ||
		sizeof(*out) + (uint64) out->comp_len != sec->len)
		return false;
	return true;
}

static char *
dj_decode_payload(Relation rel, const SiftPart *part, const ScopeDeltaJournalHdr *hdr)
{
	const SiftSecDirEntry *sec = sift_part_section(part, SEC_SCOPE_DELTA_JOURNAL);
	char	   *raw = palloc(hdr->raw_len);

	if ((hdr->flags & (SIFT_SCOPE_DJ_LZ4 | SIFT_SCOPE_DJ_ZSTD)) != 0)
	{
		const int	alg = (hdr->flags & SIFT_SCOPE_DJ_ZSTD) != 0 ? SIFT_CC_ALG_ZSTD : SIFT_CC_ALG_LZ4;
		char	   *comp = palloc(Max(hdr->comp_len, 1U));

		sift_part_read_section_bytes(rel, part, sec, sizeof(*hdr), hdr->comp_len, comp);
		sift_colz_require(alg, "scope delta journal");
		if (!sift_colz_decompress(alg, comp, hdr->comp_len, raw, hdr->raw_len))
		{
			pfree(comp);
			pfree(raw);
			return NULL;
		}
		pfree(comp);
	}
	else
	{
		if (hdr->comp_len != hdr->raw_len)
		{
			pfree(raw);
			return NULL;
		}
		sift_part_read_section_bytes(rel, part, sec, sizeof(*hdr), hdr->raw_len, raw);
	}
	if (sift_crc32c(raw, hdr->raw_len) != hdr->crc32c)
	{
		pfree(raw);
		return NULL;
	}
	return raw;
}

bool
sift_scope_dj_open(Relation rel, const SiftPart *part, SiftScopeMeta *m, uint32 flags)
{
	ScopeDeltaJournalHdr hdr;
	SiftPart   *base_part;
	char	   *raw;
	SiftScopeMeta *dm;
	SiftScopeSection dsec;

	if (!sift_scope_dj_read_hdr(rel, part, &hdr))
		return false;
	raw = dj_decode_payload(rel, part, &hdr);
	if (raw == NULL)
		return false;
	base_part = sift_part_open(rel, hdr.base_header_blk, hdr.base_part_gen, 0);
	if (!sift_scope_ctree_open(rel, base_part, m, flags))
	{
		pfree(raw);
		return false;
	}
	dm = palloc0(sizeof(*dm));
	dsec = (SiftScopeSection) {.p = raw, .len = hdr.raw_len};
	if (!sift_scope_meta_open_range(dm, &dsec, flags))
	{
		sift_scope_meta_close(m);
		pfree(dm);
		pfree(raw);
		return false;
	}
	if (sift_scope_is_native_v3(m) != sift_scope_is_native_v3(dm))
	{
		sift_scope_meta_close(dm);
		sift_scope_meta_close(m);
		pfree(dm);
		pfree(raw);
		return false;
	}
	if (dm->l0.len == 0 && m->l0.len > 0)
	{
		dm->l0 = m->l0;
		dm->slices_off = m->slices_off;
		dm->l0_off64 = m->l0_off64;
		dm->hdr.nl0_slices = m->hdr.nl0_slices;
	}
	m->delta_overlay = dm;
	m->delta_buf = raw;
	m->delta_base_gen = hdr.base_part_gen;
	m->delta_base_blk = hdr.base_header_blk;
	m->delta_base_nbytes = hdr.base_nbytes;
	m->delta_journal_bytes = sizeof(hdr) + (uint64) hdr.comp_len;
	m->hdr.nparts = dm->hdr.nparts;
	m->hdr.max_part_gen = dm->hdr.max_part_gen;
	m->hdr.total_granules = dm->hdr.total_granules;
	m->hdr.meta_epoch = dm->hdr.meta_epoch;
	memcpy(m->hdr.stamps, dm->hdr.stamps, sizeof(m->hdr.stamps));
	m->parts = dm->parts;
	m->partmap = dm->partmap;
	if (dm->part_owner.len > 0)
		m->part_owner = dm->part_owner;
	if (dm->part_dir.len > 0)
	{
		m->part_dir = dm->part_dir;
		m->root_v3 = dm->root_v3;
	}
	if (dm->dict.len > 0)
	{
		m->dict = dm->dict;
		m->hdr.flags = (m->hdr.flags & ~SIFT_SMETA_DICT64) | (dm->hdr.flags & SIFT_SMETA_DICT64);
	}
	m->absorbed = dm->absorbed;
	return true;
}

void
sift_scope_dj_verify(Relation rel, const SiftPart *part)
{
	ScopeDeltaJournalHdr hdr;
	char	   *raw;
	SiftScopeMeta dm = {0};
	SiftScopeSection dsec;
	SiftPart   *base_part;

	if (!sift_scope_dj_read_hdr(rel, part, &hdr))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Invalid scope delta journal header.");
	raw = dj_decode_payload(rel, part, &hdr);
	if (raw == NULL)
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Damaged scope delta journal payload.");
	dsec = (SiftScopeSection) {.p = raw, .len = hdr.raw_len};
	if (!sift_scope_meta_open_range(&dm, &dsec, 0))
		SIFT_SEG_CORRUPT(rel, part->hdr.part_gen, "Invalid scope delta journal object.");
	sift_scope_meta_close(&dm);
	pfree(raw);
	base_part = sift_part_open(rel, hdr.base_header_blk, hdr.base_part_gen, 0);
	sift_scope_ctree_verify(rel, base_part);
}

bool
sift_scope_dj_write(const SiftScopeStorage *storage, int ord, const SiftScopeMeta *old,
					const char *raw, uint32 raw_len, uint32 nkeys, uint64 gen, uint32 total_nkeys,
					SiftManifestScopeRef *ref_out, SiftPartDesc *summary, uint64 started)
{
	Relation	rel = storage->summaries;
	const ScopeChunkReader *ocr = (const ScopeChunkReader *) old->chunk_reader;
	uint64		base_gen;
	BlockNumber base_blk;
	uint32		base_nbytes;
	char	   *comp_buf = NULL;
	const char *pay_data = raw;
	uint32		pay_len = raw_len;
	uint16		comp_flag = 0;
	ScopeDeltaJournalHdr hdr = {0};
	uint64		sec_len;
	char	   *buf;
	SiftSecInput sec = {.tag = SEC_SCOPE_DELTA_JOURNAL, .flags = SIFT_SEC_FLAG_REQUIRED};
	uint64		cost;
	SiftPartDesc desc = {0};

	if (ocr == NULL || ocr->part == NULL || raw == NULL || raw_len == 0)
		return false;
	base_gen = old->delta_base_gen != 0 ? old->delta_base_gen : ocr->part->hdr.part_gen;
	base_blk = old->delta_base_gen != 0 ? old->delta_base_blk : ocr->part->header_blk;
	base_nbytes = old->delta_base_gen != 0 ? old->delta_base_nbytes :
		(uint32) Min(ocr->cow != NULL ? ocr->cow->len : (ocr->sec != NULL ? ocr->sec->len : ocr->hdr.raw_total_len),
					 (uint64) PG_UINT32_MAX);
	if (!BlockNumberIsValid(base_blk) || base_gen == 0)
		return false;

	if (sift_colz_available(SIFT_CC_ALG_ZSTD))
	{
		const Size	cap = sift_colz_bound(SIFT_CC_ALG_ZSTD, raw_len);
		Size		clen;

		comp_buf = palloc(cap);
		clen = sift_colz_compress(SIFT_CC_ALG_ZSTD, 3, raw, raw_len, comp_buf, cap);
		if (clen > 0 && clen < raw_len)
		{
			pay_data = comp_buf;
			pay_len = (uint32) clen;
			comp_flag = SIFT_SCOPE_DJ_ZSTD;
		}
	}
	else
	{
		StringInfoData lz4;

		sift_scope_lz4_pack(raw, raw_len, &lz4);
		if ((uint32) lz4.len < raw_len)
		{
			comp_buf = lz4.data;
			pay_data = comp_buf;
			pay_len = (uint32) lz4.len;
			comp_flag = SIFT_SCOPE_DJ_LZ4;
		}
		else
			pfree(lz4.data);
	}
	const uint64 inline_cap = SIFT_PAGE_PAYLOAD - sizeof(SiftPartHeaderData) - sizeof(SiftSecDirEntry) - 64U;

	sec_len = sizeof(hdr) + (uint64) pay_len;
	if (sec_len > inline_cap ||
		(base_nbytes > 0 && sec_len * 100 > (uint64) base_nbytes * 15 && sec_len > 2048))
	{
		if (comp_buf != NULL)
			pfree(comp_buf);
		return false;
	}
	cost = sift_part_write_cost(rel, 0, 1) + storage->publication_cost;
	if (!sift_maint_step_can_write_since(sift_f2_step_budget(), cost, true, started))
	{
		if (comp_buf != NULL)
			pfree(comp_buf);
		*ref_out = (SiftManifestScopeRef) {0};
		return true;
	}
	hdr.magic = SIFT_SCOPE_DELTA_MAGIC;
	hdr.version = SIFT_SCOPE_DELTA_VER;
	hdr.flags = comp_flag;
	hdr.base_part_gen = base_gen;
	hdr.base_header_blk = base_blk;
	hdr.base_nbytes = base_nbytes;
	hdr.nkeys = nkeys;
	hdr.raw_len = raw_len;
	hdr.comp_len = pay_len;
	hdr.crc32c = sift_crc32c(raw, raw_len);
	hdr.total_delta_bytes = sec_len;

	buf = palloc(sec_len);
	memcpy(buf, &hdr, sizeof(hdr));
	memcpy(buf + sizeof(hdr), pay_data, (Size) pay_len);
	if (comp_buf != NULL)
		pfree(comp_buf);

	sift_col_meta_upgrade_minor(rel, sift_f25_write_allowed() ? SIFT_F2_FMT_2_5 : SIFT_F2_FMT_2_4,
								SIFT_F25_SCOPE_OPT_SPLIT);
	if (gen == 0)
		gen = sift_manifest_new_gen(rel, 1);
	sec.data = buf;
	sec.len = sec_len;
	*ref_out = sift_f2s_write_sections(rel, ord, &sec, 1, gen, total_nkeys, &desc);
	if (summary != NULL)
		*summary = desc;
	pfree(buf);
	return true;
}
