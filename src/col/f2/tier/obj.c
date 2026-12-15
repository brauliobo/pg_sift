/*
 * col/f2/tier/obj.c - the .siftpart object (v1 and Format 2.4 v2): its layout in bytes,
 * hierarchical CRC-protected index blocks, single-pass streaming CRC calculation,
 * and header/root/tail verification (col/f2/tier/tier.h).
 */
#include "core/host.h"

#include "miscadmin.h"

#include "col/f2/tier/int.h"
#include "core/span.h"

#define DIGEST_CHUNK	(UINT32_C(1) << 20)
#define MAX_RANGES_BASE	(UINT32_C(1) << 24)

int
sift_tier_object_key_ver(char *out, size_t cap, uint64 scope_id, uint32 rel_number, uint32 part_id, uint64 part_gen, bool v2)
{
	int			n = snprintf(out, cap, v2 ? "r%016llx/n%u-p%u-g%llu-v2.siftpart" : "r%016llx/n%u-p%u-g%llu.siftpart",
							 (unsigned long long) scope_id, rel_number, part_id, (unsigned long long) part_gen);

	return n > 0 && (size_t) n < cap ? n : -1;
}

int
sift_tier_object_key(char *out, size_t cap, uint64 scope_id, uint32 rel_number, uint32 part_id, uint64 part_gen)
{
	return sift_tier_object_key_ver(out, cap, scope_id, rel_number, part_id, part_gen, false);
}

int
sift_tier_ref_key(char *out, size_t cap, uint64 scope_id, const SiftTierPartRef *ref)
{
	return sift_tier_object_key_ver(out, cap, scope_id, ref->rel_number, ref->part_id, ref->part_gen,
									(ref->flags & SIFT_TIER_OBJ_V2) != 0);
}

static uint32
header_crc(const SiftRemotePartHeader *h)
{
	SiftRemotePartHeader c = *h;

	c.hdr_crc32c = 0;
	return sift_tier_crc32c_extend(0, &c, sizeof(c));
}

/* Update per-range CRC32Cs for a sequential stream chunk [off, off + n). */
static void
stream_crc_feed(SiftTierObj *o, uint64 off, const char *buf, uint64 n)
{
	uint64		end = off + n;
	SiftRemoteRange *ranges = o->work_ranges;
	uint32		nranges = o->part->nranges;

	Assert(off == o->stream_hashed);
	while (o->range_cursor < nranges && ranges[o->range_cursor].off < end)
	{
		SiftRemoteRange *range = &ranges[o->range_cursor];
		uint64		from = Max(off, range->off);
		uint64		to = Min(end, range->off + range->len);

		range->crc32c = sift_tier_crc32c_extend(range->crc32c, buf + (from - off), to - from);
		if (to == range->off + range->len)
			o->range_cursor++;
		else
			break;
	}
	o->stream_hashed = end;
}

/* Compute v2 hierarchical index geometry: levels, external index byte size, and root entry count. */
static void
v2_index_plan(uint32 nranges, uint16 *levels_out, uint64 *idx_bytes_out, uint32 *root_nentries_out)
{
	uint64		idx_bytes = 0;
	uint32		cur;
	uint16		level = 0;

	if (nranges <= SIFT_REMOTE_V2_INLINE_RANGES)
	{
		*levels_out = 0;
		*idx_bytes_out = 0;
		*root_nentries_out = nranges;
		return;
	}
	/* Level 0: leaf blocks of SiftRemoteRange */
	cur = (nranges + SIFT_REMOTE_V2_LEAF_RANGES - 1) / SIFT_REMOTE_V2_LEAF_RANGES;
	idx_bytes += (uint64) cur * sizeof(SiftRemoteIdxBlockHdr) + (uint64) nranges * sizeof(SiftRemoteRange);
	level = 1;
	/* Higher levels: interior blocks of SiftRemoteIdxEntry until entries fit in the bounded root */
	while (cur > SIFT_REMOTE_V2_INT_FANOUT)
	{
		uint32		parents = (cur + SIFT_REMOTE_V2_INT_FANOUT - 1) / SIFT_REMOTE_V2_INT_FANOUT;

		idx_bytes += (uint64) parents * sizeof(SiftRemoteIdxBlockHdr) + (uint64) cur * sizeof(SiftRemoteIdxEntry);
		cur = parents;
		level++;
	}
	*levels_out = level;
	*idx_bytes_out = idx_bytes;
	*root_nentries_out = cur;
}

/* Assemble v2 external index blocks (if any) and bounded metadata root + trailer from work_ranges. */
static void
v2_finalize_tail(SiftTierObj *o)
{
	const SiftTierPartSrc *part = o->part;
	uint16		levels = 0;
	uint64		idx_bytes = 0;
	uint32		root_n = 0;
	uint8	   *p = o->tail;
	uint64		cur_obj_off = part->stream_len;
	SiftRemoteIdxEntry *entries = NULL;
	uint32		nentries = 0;
	SiftRemoteRootMeta rmeta;
	SiftRemoteTrailerV2 tr;
	uint8	   *root_ptr;
	uint32		entries_bytes;
	SiftSha256	rsha;
	uint8		rdigest[SIFT_SHA256_LEN];

	if (o->tail_ready)
		return;
	v2_index_plan(part->nranges, &levels, &idx_bytes, &root_n);
	if (levels > 0)
	{
		uint32		nleaves = (part->nranges + SIFT_REMOTE_V2_LEAF_RANGES - 1) / SIFT_REMOTE_V2_LEAF_RANGES;

		entries = palloc((Size) nleaves * sizeof(SiftRemoteIdxEntry));
		nentries = nleaves;
		for (uint32 i = 0; i < nleaves; i++)
		{
			uint32		first = i * SIFT_REMOTE_V2_LEAF_RANGES;
			uint32		cnt = Min(SIFT_REMOTE_V2_LEAF_RANGES, part->nranges - first);
			uint32		pay_bytes = cnt * (uint32) sizeof(SiftRemoteRange);
			uint32		blk_len = (uint32) sizeof(SiftRemoteIdxBlockHdr) + pay_bytes;
			SiftRemoteIdxBlockHdr bh = {
				.magic = SIFT_REMOTE_IDX_BLK_MAGIC,
				.level = 0,
				.nentries = cnt,
				.payload_crc32c = sift_tier_crc32c_extend(0, o->work_ranges + first, pay_bytes)
			};

			memcpy(p, &bh, sizeof(bh));
			memcpy(p + sizeof(bh), o->work_ranges + first, pay_bytes);
			entries[i] = (SiftRemoteIdxEntry) {
				.first_off = o->work_ranges[first].off,
				.last_end = o->work_ranges[first + cnt - 1].off + o->work_ranges[first + cnt - 1].len,
				.blk_off = cur_obj_off,
				.blk_len = blk_len,
				.blk_crc32c = sift_tier_crc32c_extend(0, p, blk_len)
			};
			p += blk_len;
			cur_obj_off += blk_len;
		}
		for (uint16 lvl = 1; lvl < levels; lvl++)
		{
			uint32		np = (nentries + SIFT_REMOTE_V2_INT_FANOUT - 1) / SIFT_REMOTE_V2_INT_FANOUT;
			SiftRemoteIdxEntry *next = palloc((Size) np * sizeof(SiftRemoteIdxEntry));

			for (uint32 i = 0; i < np; i++)
			{
				uint32		first = i * SIFT_REMOTE_V2_INT_FANOUT;
				uint32		cnt = Min(SIFT_REMOTE_V2_INT_FANOUT, nentries - first);
				uint32		pay_bytes = cnt * (uint32) sizeof(SiftRemoteIdxEntry);
				uint32		blk_len = (uint32) sizeof(SiftRemoteIdxBlockHdr) + pay_bytes;
				SiftRemoteIdxBlockHdr bh = {
					.magic = SIFT_REMOTE_IDX_BLK_MAGIC,
					.level = lvl,
					.nentries = cnt,
					.payload_crc32c = sift_tier_crc32c_extend(0, entries + first, pay_bytes)
				};

				memcpy(p, &bh, sizeof(bh));
				memcpy(p + sizeof(bh), entries + first, pay_bytes);
				next[i] = (SiftRemoteIdxEntry) {
					.first_off = entries[first].first_off,
					.last_end = entries[first + cnt - 1].last_end,
					.blk_off = cur_obj_off,
					.blk_len = blk_len,
					.blk_crc32c = sift_tier_crc32c_extend(0, p, blk_len)
				};
				p += blk_len;
				cur_obj_off += blk_len;
			}
			pfree(entries);
			entries = next;
			nentries = np;
		}
		Assert(nentries == root_n);
	}
	Assert(cur_obj_off == o->root_off);
	root_ptr = p;
	memcpy(p, &o->hdr, sizeof(o->hdr));
	p += sizeof(o->hdr);
	memcpy(p, part->image, part->image_len);
	p += part->image_len;
	entries_bytes = levels == 0 ? root_n * (uint32) sizeof(SiftRemoteRange) : root_n * (uint32) sizeof(SiftRemoteIdxEntry);
	rmeta = (SiftRemoteRootMeta) {
		.magic = SIFT_REMOTE_V2_ROOT_MAGIC,
		.index_levels = levels,
		.nentries = root_n,
		.entries_crc32c = entries_bytes > 0 ? sift_tier_crc32c_extend(0, levels == 0 ? (const void *) o->work_ranges : (const void *) entries, entries_bytes) : 0,
		.idx_off = part->stream_len,
		.idx_len = idx_bytes
	};
	memcpy(p, &rmeta, sizeof(rmeta));
	p += sizeof(rmeta);
	if (entries_bytes > 0)
	{
		memcpy(p, levels == 0 ? (const void *) o->work_ranges : (const void *) entries, entries_bytes);
		p += entries_bytes;
	}
	if (entries != NULL)
		pfree(entries);
	tr = (SiftRemoteTrailerV2) {
		.magic = SIFT_REMOTE_TRAILER_V2_MAGIC,
		.version = SIFT_REMOTE_PART_VERSION_V2,
		.root_off = o->root_off,
		.root_len = o->root_len,
		.root_crc32c = sift_tier_crc32c_extend(0, root_ptr, (size_t) (p - root_ptr)),
		.total_len = o->hdr.total_len
	};
	memcpy(p, &tr, sizeof(tr));
	p += sizeof(tr);
	Assert((uint64) (p - root_ptr) == o->root_len);
	Assert((uint64) (p - o->tail) == o->tail_len);
	o->root_crc32c = sift_tier_crc32c_extend(0, root_ptr, o->root_len);
	sift_sha256_init(&rsha);
	sift_sha256_update(&rsha, root_ptr, o->root_len);
	sift_sha256_final(&rsha, rdigest);
	memcpy(&o->root_digest, rdigest, sizeof(o->root_digest));
	o->tail_ready = true;
}

static void
obj_read(void *arg, uint64 off, uint64 n, void *dst)
{
	SiftTierObj *o = arg;
	uint64		image_at = sizeof(SiftRemotePartHeader),
				stream_at = image_at + o->hdr.header_len,
				tail_at = o->hdr.footer_off;
	char	   *out = dst;

	Assert(off + n <= o->src.len);
	while (n > 0)
	{
		uint64		take;

		if (off < image_at)
		{
			take = Min(n, image_at - off);
			memcpy(out, (const char *) &o->hdr + off, take);
		}
		else if (off < stream_at)
		{
			take = Min(n, stream_at - off);
			memcpy(out, (const char *) o->part->image + (off - image_at), take);
		}
		else if (off < tail_at)
		{
			take = Min(n, tail_at - off);
			o->part->read_stream(o->part->arg, off - stream_at, take, out);
			if (!o->tail_ready && o->work_ranges != NULL && off - stream_at == o->stream_hashed)
				stream_crc_feed(o, off - stream_at, out, take);
		}
		else
		{
			if (!o->tail_ready && o->work_ranges != NULL)
			{
				Size		table_len = o->part->nranges * sizeof(SiftRemoteRange);
				SiftRemoteFooter *foot = (SiftRemoteFooter *) (o->tail + table_len);

				if (table_len > 0)
					memcpy(o->tail, o->work_ranges, table_len);
				foot->table_crc32c = sift_tier_crc32c_extend(0, o->tail, table_len);
				o->tail_ready = true;
			}
			take = n;
			memcpy(out, o->tail + (off - tail_at), take);
		}
		out += take;
		off += take;
		n -= take;
	}
}

static void
obj_read_v2(void *arg, uint64 off, uint64 n, void *dst)
{
	SiftTierObj *o = arg;
	uint64		stream_len = o->part->stream_len;
	char	   *out = dst;

	Assert(off + n <= o->src.len);
	while (n > 0)
	{
		uint64		take;

		if (off < stream_len)
		{
			take = Min(n, stream_len - off);
			o->part->read_stream(o->part->arg, off, take, out);
			if (!o->tail_ready && off == o->stream_hashed)
				stream_crc_feed(o, off, out, take);
		}
		else
		{
			if (!o->tail_ready)
				v2_finalize_tail(o);
			take = n;
			memcpy(out, o->tail + (off - stream_len), take);
		}
		out += take;
		off += take;
		n -= take;
	}
}

static SiftTierStatus
check_part(const SiftTierPartSrc *p, bool v2, SiftTierErr *err)
{
	uint64		end = 0;

	if (p->image == NULL || p->image_len == 0 || p->image_len > BLCKSZ || p->read_stream == NULL || p->part_gen == 0 ||
		(!v2 && p->nranges > MAX_RANGES_BASE) || (p->nranges > 0 && p->ranges == NULL))
		return sift_tier_fail(err, SIFT_TIER_E_ARG, "the part to tier has no image of at most a page, stream reader or generation");
	for (uint32 i = 0; i < p->nranges; i++)
	{
		if (p->ranges[i].len == 0 || p->ranges[i].len > SIFT_TIER_MAX_RUN_BYTES || p->ranges[i].off < end || !sift_range_within(p->ranges[i].off, p->ranges[i].len, p->stream_len))
			return sift_tier_fail(err, SIFT_TIER_E_ARG, "range %u of the part is empty, longer than a read run, overlaps the one before or ends past the stream", i);
		end = p->ranges[i].off + p->ranges[i].len;
	}
	if (!v2 && p->stream_len > SIFT_REMOTE_MAX_BYTES - sizeof(SiftRemotePartHeader) - p->image_len - (uint64) p->nranges * sizeof(SiftRemoteRange) - sizeof(SiftRemoteFooter))
		return sift_tier_fail(err, SIFT_TIER_E_TOO_LARGE, "the part is larger than one object (%llu bytes) can hold", (unsigned long long) SIFT_REMOTE_MAX_BYTES);
	return SIFT_TIER_OK;
}

SiftTierStatus
sift_tier_obj_build(SiftTierObj *obj, const SiftTierPartSrc *part, SiftTierErr *err)
{
	SiftRemoteFooter *foot;
	SiftTierStatus st = check_part(part, false, err);

	if (st != SIFT_TIER_OK)
		return st;
	memset(obj, 0, sizeof(*obj));
	obj->part = part;
	obj->tail_len = (uint64) part->nranges * sizeof(SiftRemoteRange) + sizeof(SiftRemoteFooter);
	obj->tail = palloc0(obj->tail_len);
	if (part->nranges > 0)
	{
		obj->work_ranges = palloc((Size) part->nranges * sizeof(SiftRemoteRange));
		memcpy(obj->work_ranges, part->ranges, (Size) part->nranges * sizeof(SiftRemoteRange));
		for (uint32 i = 0; i < part->nranges; i++)
			obj->work_ranges[i].crc32c = 0;
		memcpy(obj->tail, part->ranges, (Size) part->nranges * sizeof(SiftRemoteRange));
	}
	foot = (SiftRemoteFooter *) (obj->tail + (uint64) part->nranges * sizeof(SiftRemoteRange));
	foot->magic = SIFT_REMOTE_FOOTER_MAGIC;
	foot->nranges = part->nranges;
	obj->hdr = (SiftRemotePartHeader) {
		.magic = SIFT_REMOTE_PART_MAGIC, .version = SIFT_REMOTE_PART_VERSION, .hdr_size = sizeof(SiftRemotePartHeader), .header_len = part->image_len,
		.part_gen = part->part_gen, .part_id = part->part_id, .nranges = part->nranges, .stream_len = part->stream_len,
		.footer_off = sizeof(SiftRemotePartHeader) + part->image_len + part->stream_len, .image_crc32c = sift_tier_crc32c_extend(0, part->image, part->image_len)
	};
	obj->hdr.total_len = obj->hdr.footer_off + obj->tail_len;
	obj->hdr.hdr_crc32c = header_crc(&obj->hdr);
	obj->src = (SiftTierSrc) {.len = obj->hdr.total_len, .read = obj_read, .arg = obj};
	return SIFT_TIER_OK;
}

SiftTierStatus
sift_tier_obj_build_v2(SiftTierObj *obj, const SiftTierPartSrc *part, SiftTierErr *err)
{
	SiftTierStatus st = check_part(part, true, err);
	uint16		levels = 0;
	uint64		idx_bytes = 0;
	uint32		root_n = 0;
	uint32		entries_bytes;
	uint32		root_len;

	if (st != SIFT_TIER_OK)
		return st;
	v2_index_plan(part->nranges, &levels, &idx_bytes, &root_n);
	if (levels > SIFT_REMOTE_V2_MAX_LEVELS)
		return sift_tier_fail(err, SIFT_TIER_E_TOO_LARGE, "the part exceeds the maximum Remote Object v2 index depth");
	entries_bytes = levels == 0 ? root_n * (uint32) sizeof(SiftRemoteRange) : root_n * (uint32) sizeof(SiftRemoteIdxEntry);
	root_len = (uint32) sizeof(SiftRemotePartHeader) + part->image_len + (uint32) sizeof(SiftRemoteRootMeta) +
		entries_bytes + (uint32) sizeof(SiftRemoteTrailerV2);
	if (root_len > SIFT_REMOTE_V2_ROOT_MAX)
		return sift_tier_fail(err, SIFT_TIER_E_TOO_LARGE, "the v2 metadata root (%u bytes) exceeds %u bytes", root_len, SIFT_REMOTE_V2_ROOT_MAX);
	if (part->stream_len > SIFT_REMOTE_MAX_BYTES || idx_bytes + root_len > SIFT_REMOTE_MAX_BYTES - part->stream_len)
		return sift_tier_fail(err, SIFT_TIER_E_TOO_LARGE, "the part is larger than one object (%llu bytes) can hold", (unsigned long long) SIFT_REMOTE_MAX_BYTES);
	memset(obj, 0, sizeof(*obj));
	obj->is_v2 = true;
	obj->part = part;
	obj->root_off = part->stream_len + idx_bytes;
	obj->root_len = root_len;
	obj->tail_len = idx_bytes + root_len;
	obj->tail = palloc0(obj->tail_len);
	if (part->nranges > 0)
	{
		obj->work_ranges = palloc((Size) part->nranges * sizeof(SiftRemoteRange));
		memcpy(obj->work_ranges, part->ranges, (Size) part->nranges * sizeof(SiftRemoteRange));
		for (uint32 i = 0; i < part->nranges; i++)
			obj->work_ranges[i].crc32c = 0;
	}
	obj->hdr = (SiftRemotePartHeader) {
		.magic = SIFT_REMOTE_PART_MAGIC, .version = SIFT_REMOTE_PART_VERSION_V2, .hdr_size = sizeof(SiftRemotePartHeader), .header_len = part->image_len,
		.part_gen = part->part_gen, .part_id = part->part_id, .nranges = part->nranges, .stream_len = part->stream_len,
		.footer_off = obj->root_off, .total_len = obj->root_off + root_len,
		.image_crc32c = sift_tier_crc32c_extend(0, part->image, part->image_len)
	};
	obj->hdr.hdr_crc32c = header_crc(&obj->hdr);
	obj->src = (SiftTierSrc) {.len = obj->hdr.total_len, .read = obj_read_v2, .arg = obj};
	return SIFT_TIER_OK;
}

void
sift_tier_obj_free(SiftTierObj *obj)
{
	if (obj->tail)
		pfree(obj->tail);
	if (obj->work_ranges)
		pfree(obj->work_ranges);
	obj->tail = NULL;
	obj->work_ranges = NULL;
}

static void
digest_bytes(SiftSha256 *sha, uint32 *crc, const void *bytes, Size len)
{
	sift_sha256_update(sha, bytes, len);
	*crc = sift_tier_crc32c_extend(*crc, bytes, len);
}

void
sift_tier_obj_digest(SiftTierObj *obj, uint32 *crc, uint8 sha[SIFT_SHA256_LEN])
{
	const SiftTierPartSrc *part = obj->part;
	char	   *buf = palloc(DIGEST_CHUNK);
	SiftSha256	c;

	sift_sha256_init(&c);
	*crc = 0;
	obj->stream_hashed = 0;
	obj->range_cursor = 0;
	obj->tail_ready = false;
	for (uint32 i = 0; i < part->nranges; i++)
		obj->work_ranges[i].crc32c = 0;
	if (!obj->is_v2)
	{
		digest_bytes(&c, crc, &obj->hdr, sizeof(obj->hdr));
		digest_bytes(&c, crc, part->image, part->image_len);
	}
	for (uint64 off = 0; off < part->stream_len;)
	{
		uint64		n = Min(DIGEST_CHUNK, part->stream_len - off);

		CHECK_FOR_INTERRUPTS();
		part->read_stream(part->arg, off, n, buf);
		digest_bytes(&c, crc, buf, n);
		stream_crc_feed(obj, off, buf, n);
		off += n;
	}
	if (obj->is_v2)
		v2_finalize_tail(obj);
	else
	{
		Size		table_len = (Size) part->nranges * sizeof(SiftRemoteRange);
		SiftRemoteFooter *foot = (SiftRemoteFooter *) (obj->tail + table_len);

		if (table_len > 0)
			memcpy(obj->tail, obj->work_ranges, table_len);
		foot->table_crc32c = sift_tier_crc32c_extend(0, obj->tail, table_len);
		obj->tail_ready = true;
	}
	digest_bytes(&c, crc, obj->tail, obj->tail_len);
	sift_sha256_final(&c, sha);
	pfree(buf);
}

SiftTierStatus
sift_tier_obj_parse_header(const void *buf, SiftRemotePartHeader *hdr, SiftTierErr *err)
{
	memcpy(hdr, buf, sizeof(*hdr));
	if (hdr->magic != SIFT_REMOTE_PART_MAGIC)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the object is not a .siftpart (wrong magic)");
	if ((hdr->version != SIFT_REMOTE_PART_VERSION && hdr->version != SIFT_REMOTE_PART_VERSION_V2) ||
		hdr->hdr_size != sizeof(*hdr) || hdr->flags != 0)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the object has a version or flags this build does not read");
	if (hdr->hdr_crc32c != header_crc(hdr))
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the header of the object has the wrong checksum");
	if (hdr->header_len == 0 || hdr->header_len > BLCKSZ || hdr->total_len > SIFT_REMOTE_MAX_BYTES || hdr->stream_len > SIFT_REMOTE_MAX_BYTES)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the header of the object holds lengths that do not add up");
	if (hdr->version == SIFT_REMOTE_PART_VERSION)
	{
		if (hdr->nranges > MAX_RANGES_BASE ||
			hdr->footer_off != sizeof(*hdr) + (uint64) hdr->header_len + hdr->stream_len ||
			hdr->total_len != hdr->footer_off + (uint64) hdr->nranges * sizeof(SiftRemoteRange) + sizeof(SiftRemoteFooter))
			return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the header of the object holds lengths that do not add up");
	}
	else if (hdr->footer_off < hdr->stream_len || hdr->total_len <= hdr->footer_off ||
			 hdr->total_len - hdr->footer_off > SIFT_REMOTE_V2_ROOT_MAX)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the v2 header of the object holds invalid root offsets");
	return SIFT_TIER_OK;
}

static SiftTierStatus
check_ranges_array(const SiftRemoteRange *ranges, uint32 n, uint64 stream_len, SiftTierErr *err)
{
	uint64		end = 0;

	for (uint32 i = 0; i < n; i++)
	{
		const SiftRemoteRange *r = &ranges[i];

		if (r->len == 0 || r->len > SIFT_TIER_MAX_RUN_BYTES || r->off < end || !sift_range_within(r->off, r->len, stream_len))
			return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "range %u of the object lies outside its stream or overlaps", i);
		end = r->off + r->len;
	}
	return SIFT_TIER_OK;
}

SiftTierStatus
sift_tier_obj_parse_tail(const SiftRemotePartHeader *hdr, const void *tail, SiftRemoteRange **ranges, SiftTierErr *err)
{
	uint64		table_len = (uint64) hdr->nranges * sizeof(SiftRemoteRange);
	SiftRemoteFooter foot;
	SiftTierStatus st;

	memcpy(&foot, (const char *) tail + table_len, sizeof(foot));
	if (foot.magic != SIFT_REMOTE_FOOTER_MAGIC || foot.nranges != hdr->nranges || foot.table_crc32c != sift_tier_crc32c_extend(0, tail, table_len))
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the range table of the object has the wrong footer or checksum");
	*ranges = NULL;
	if (hdr->nranges == 0)
		return SIFT_TIER_OK;
	*ranges = palloc(table_len);
	memcpy(*ranges, tail, table_len);
	st = check_ranges_array(*ranges, hdr->nranges, hdr->stream_len, err);
	if (st != SIFT_TIER_OK)
	{
		pfree(*ranges);
		*ranges = NULL;
	}
	return st;
}

SiftTierStatus
sift_tier_obj_parse_v2_root(const void *buf, uint32 len, const SiftTierPartRef *ref,
							SiftRemotePartHeader *hdr, uint8 **image,
							SiftRemoteRootMeta *rmeta, SiftRemoteRange **inline_ranges,
							SiftRemoteIdxEntry **root_entries, SiftTierErr *err)
{
	const uint8 *p = buf;
	SiftRemoteTrailerV2 tr;
	SiftSha256	rsha;
	uint8		rdigest[SIFT_SHA256_LEN];
	uint64		got_digest;
	uint32		min_len = (uint32) sizeof(SiftRemotePartHeader) + (uint32) sizeof(SiftRemoteRootMeta) + (uint32) sizeof(SiftRemoteTrailerV2);
	uint32		entries_off,
				entries_bytes;
	SiftTierStatus st;

	*image = NULL;
	*inline_ranges = NULL;
	*root_entries = NULL;
	if (len < min_len || len > SIFT_REMOTE_V2_ROOT_MAX || len != ref->v2.root_len)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the v2 metadata root length %u is invalid", len);
	if (sift_tier_crc32c_extend(0, buf, len) != ref->v2.root_crc32c)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the v2 metadata root CRC32C does not match the directory ref");
	sift_sha256_init(&rsha);
	sift_sha256_update(&rsha, buf, len);
	sift_sha256_final(&rsha, rdigest);
	memcpy(&got_digest, rdigest, sizeof(got_digest));
	if (got_digest != ref->v2.root_digest)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the v2 metadata root digest does not match the directory ref");
	memcpy(&tr, p + len - sizeof(tr), sizeof(tr));
	if (tr.magic != SIFT_REMOTE_TRAILER_V2_MAGIC || tr.version != SIFT_REMOTE_PART_VERSION_V2 ||
		tr.root_off != ref->v2.root_off || tr.root_len != len || tr.total_len != ref->byte_len ||
		tr.root_crc32c != sift_tier_crc32c_extend(0, p, len - sizeof(tr)))
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the v2 metadata trailer is corrupt or mismatched");
	if ((st = sift_tier_obj_parse_header(p, hdr, err)) != SIFT_TIER_OK)
		return st;
	if (hdr->version != SIFT_REMOTE_PART_VERSION_V2 || hdr->footer_off != tr.root_off || hdr->total_len != tr.total_len)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the v2 metadata header disagrees with its trailer");
	if ((uint64) sizeof(*hdr) + hdr->header_len + sizeof(*rmeta) + sizeof(tr) > len)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the v2 metadata root is truncated");
	if (sift_tier_crc32c_extend(0, p + sizeof(*hdr), hdr->header_len) != hdr->image_crc32c)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the v2 header image has the wrong checksum");
	memcpy(rmeta, p + sizeof(*hdr) + hdr->header_len, sizeof(*rmeta));
	if (rmeta->magic != SIFT_REMOTE_V2_ROOT_MAGIC || rmeta->index_levels > SIFT_REMOTE_V2_MAX_LEVELS ||
		rmeta->idx_off != hdr->stream_len || rmeta->idx_off + rmeta->idx_len != tr.root_off)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the v2 root metadata header is invalid");
	entries_off = (uint32) sizeof(*hdr) + hdr->header_len + (uint32) sizeof(*rmeta);
	entries_bytes = len - (uint32) sizeof(tr) - entries_off;
	if (rmeta->index_levels == 0)
	{
		if (rmeta->nentries != hdr->nranges || (uint64) rmeta->nentries * sizeof(SiftRemoteRange) != entries_bytes)
			return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the v2 inline range count disagrees with root size");
	}
	else if (rmeta->nentries == 0 || rmeta->nentries > SIFT_REMOTE_V2_INT_FANOUT ||
			 (uint64) rmeta->nentries * sizeof(SiftRemoteIdxEntry) != entries_bytes)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the v2 index directory count disagrees with root size");
	if (entries_bytes > 0 && sift_tier_crc32c_extend(0, p + entries_off, entries_bytes) != rmeta->entries_crc32c)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the v2 root entries checksum is wrong");
	if (rmeta->index_levels == 0 && rmeta->nentries > 0)
	{
		*inline_ranges = palloc(entries_bytes);
		memcpy(*inline_ranges, p + entries_off, entries_bytes);
		st = check_ranges_array(*inline_ranges, rmeta->nentries, hdr->stream_len, err);
		if (st != SIFT_TIER_OK)
		{
			pfree(*inline_ranges);
			*inline_ranges = NULL;
			return st;
		}
	}
	else if (rmeta->index_levels > 0)
	{
		*root_entries = palloc(entries_bytes);
		memcpy(*root_entries, p + entries_off, entries_bytes);
		for (uint32 i = 0; i < rmeta->nentries; i++)
		{
			const SiftRemoteIdxEntry *e = &(*root_entries)[i];

			if (e->first_off >= e->last_end || e->last_end > hdr->stream_len ||
				(i > 0 && e->first_off < (*root_entries)[i - 1].last_end) ||
				e->blk_len < sizeof(SiftRemoteIdxBlockHdr) || e->blk_len > SIFT_REMOTE_V2_ROOT_MAX ||
				e->blk_off < rmeta->idx_off || !sift_range_within(e->blk_off, e->blk_len, tr.root_off))
			{
				pfree(*root_entries);
				*root_entries = NULL;
				return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "v2 root index entry %u is invalid", i);
			}
		}
	}
	*image = palloc(hdr->header_len);
	memcpy(*image, p + sizeof(*hdr), hdr->header_len);
	return SIFT_TIER_OK;
}

SiftTierStatus
sift_tier_obj_parse_v2_idx_block(const void *buf, uint32 len, uint16 expected_level,
								 uint32 expected_crc, uint64 stream_len,
								 uint32 *nentries, void **items_out, SiftTierErr *err)
{
	SiftRemoteIdxBlockHdr bh;
	uint32		pay_bytes;

	*nentries = 0;
	*items_out = NULL;
	if (len < sizeof(bh) || len > SIFT_REMOTE_V2_ROOT_MAX)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "v2 index block length %u is invalid", len);
	if (sift_tier_crc32c_extend(0, buf, len) != expected_crc)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "v2 index block CRC32C mismatch");
	memcpy(&bh, buf, sizeof(bh));
	pay_bytes = len - (uint32) sizeof(bh);
	if (bh.magic != SIFT_REMOTE_IDX_BLK_MAGIC || bh.level != expected_level || bh.nentries == 0 ||
		sift_tier_crc32c_extend(0, (const char *) buf + sizeof(bh), pay_bytes) != bh.payload_crc32c)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "v2 index block header or payload checksum is invalid");
	if (expected_level == 0)
	{
		SiftRemoteRange *ranges;
		SiftTierStatus st;

		if (bh.nentries > SIFT_REMOTE_V2_LEAF_RANGES || (uint64) bh.nentries * sizeof(SiftRemoteRange) != pay_bytes)
			return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "v2 leaf index block size mismatch");
		ranges = palloc(pay_bytes);
		memcpy(ranges, (const char *) buf + sizeof(bh), pay_bytes);
		st = check_ranges_array(ranges, bh.nentries, stream_len, err);
		if (st != SIFT_TIER_OK)
		{
			pfree(ranges);
			return st;
		}
		*nentries = bh.nentries;
		*items_out = ranges;
		return SIFT_TIER_OK;
	}
	else
	{
		SiftRemoteIdxEntry *ents;

		if (bh.nentries > SIFT_REMOTE_V2_INT_FANOUT || (uint64) bh.nentries * sizeof(SiftRemoteIdxEntry) != pay_bytes)
			return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "v2 interior index block size mismatch");
		ents = palloc(pay_bytes);
		memcpy(ents, (const char *) buf + sizeof(bh), pay_bytes);
		for (uint32 i = 0; i < bh.nentries; i++)
		{
			if (ents[i].first_off >= ents[i].last_end || ents[i].last_end > stream_len ||
				(i > 0 && ents[i].first_off < ents[i - 1].last_end) ||
				ents[i].blk_len < sizeof(SiftRemoteIdxBlockHdr) || ents[i].blk_len > SIFT_REMOTE_V2_ROOT_MAX)
			{
				pfree(ents);
				return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "v2 interior index entry %u is invalid", i);
			}
		}
		*nentries = bh.nentries;
		*items_out = ents;
		return SIFT_TIER_OK;
	}
}

uint32
sift_tier_ranges_cover(const SiftRemoteRange *ranges, uint32 n, uint64 off, uint64 len, uint32 *first)
{
	uint32		lo = 0,
				hi = n,
				cnt = 0;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (ranges[mid].off + ranges[mid].len <= off)
			lo = mid + 1;
		else
			hi = mid;
	}
	*first = lo;
	while (lo + cnt < n && len > 0 && ranges[lo + cnt].off < off + len)
		cnt++;
	return cnt;
}
