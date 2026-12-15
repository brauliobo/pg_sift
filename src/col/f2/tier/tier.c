/*
 * col/f2/tier/tier.c - what the host does with a part and an object store (col/f2/tier/tier.h): the upload of a part with its checks, the check of a stored object against its ref, the open and the
 * reads of a part that lives in the store, and the removal of the objects that no directory names.
 */
#include "core/host.h"

#include <ctype.h>

#include "miscadmin.h"

#include "core/bounds.h"
#include "col/f2/tier/int.h"
#include "col/f2/part/format.h"
#include "core/limits.h"
#include "core/span.h"

bool
sift_tier_part_eligible(const SiftPartDesc *d, int slot, int64 cutoff)
{
	return d->level == 2 && !(d->ext_flags & (SIFT_PART_EXT_REMOTE | SIFT_PART_EXT_EXPIRED)) &&
		(d->flags & SIFT_PART_FLAG_ALL_VISIBLE) && !(d->flags & (SIFT_PART_FLAG_UNFROZEN | SIFT_PART_FLAG_PACKED_SLOT)) &&
		d->dv_blk == InvalidBlockNumber && d->header_blk != InvalidBlockNumber &&
		sift_part_has_time(d, slot) && d->time_max[slot] < cutoff;
}

static void
ref_hash(const uint8 sha[SIFT_SHA256_LEN], uint64 hash[2])
{
	memcpy(hash, sha, sizeof(uint64) * 2);
}

/* The bytes at [off, off + n) of the object as put compared with the ones the store returns */
static SiftTierStatus
same_bytes(SiftTierBackend *be, const char *key, const SiftTierSrc *src, uint64 off, uint64 n, SiftTierErr *err)
{
	char	   *want = palloc(n),
			   *got = palloc(n);
	SiftTierStatus st;

	src->read(src->arg, off, n, want);
	st = be->ops->get(be, key, off, n, got, err);
	if (st == SIFT_TIER_OK && memcmp(want, got, n) != 0)
		st = sift_tier_fail(err, SIFT_TIER_E_MISMATCH, "the store returned other bytes than were put at offset %llu", (unsigned long long) off);
	pfree(want);
	pfree(got);
	return st;
}

/* The whole object, hashed as the store returns it */
static SiftTierStatus
digest_stored(SiftTierBackend *be, const char *key, uint64 len, uint32 *crc, uint8 sha[SIFT_SHA256_LEN], SiftTierErr *err)
{
	char	   *buf = palloc(SIFT_TIER_CHUNK);
	SiftSha256	c;
	SiftTierStatus st = SIFT_TIER_OK;

	sift_sha256_init(&c);
	*crc = 0;
	for (uint64 off = 0; off < len && st == SIFT_TIER_OK;)
	{
		uint64		n = Min(SIFT_TIER_CHUNK, len - off);

		CHECK_FOR_INTERRUPTS();
		st = be->ops->get(be, key, off, n, buf, err);
		if (st != SIFT_TIER_OK)
			break;
		sift_sha256_update(&c, buf, n);
		*crc = sift_tier_crc32c_extend(*crc, buf, n);
		off += n;
	}
	sift_sha256_final(&c, sha);
	pfree(buf);
	return st;
}

static SiftTierStatus
check_stored(SiftTierBackend *be, const char *key, const SiftTierObj *obj, const SiftTierObjInfo *put_info, uint32 crc, const uint8 sha[SIFT_SHA256_LEN], SiftTierErr *err)
{
	SiftTierObjInfo info;
	SiftTierStatus st = be->ops->head(be, key, &info, err);
	SiftRemoteRange *ranges = NULL;

	if (st != SIFT_TIER_OK)
		return st;
	if (info.len != obj->src.len || (put_info->etag[0] != '\0' && info.etag[0] != '\0' && strcmp(info.etag, put_info->etag) != 0))
		return sift_tier_fail(err, SIFT_TIER_E_MISMATCH, "the store holds %llu bytes (ETag differs: %s), %llu were put", (unsigned long long) info.len,
							  strcmp(info.etag, put_info->etag) != 0 ? "yes" : "no", (unsigned long long) obj->src.len);
	if ((st = same_bytes(be, key, &obj->src, 0, sizeof(SiftRemotePartHeader), err)) != SIFT_TIER_OK)
		return st;
	if ((st = same_bytes(be, key, &obj->src, obj->hdr.footer_off, obj->tail_len, err)) != SIFT_TIER_OK)
		return st;
	if ((st = sift_tier_obj_parse_tail(&obj->hdr, obj->tail, &ranges, err)) != SIFT_TIER_OK)
		return st;
	if (ranges != NULL)
		pfree(ranges);
	if (be->is_local)
	{
		uint32		got_crc;
		uint8		got_sha[SIFT_SHA256_LEN];

		if ((st = digest_stored(be, key, obj->src.len, &got_crc, got_sha, err)) != SIFT_TIER_OK)
			return st;
		if (got_crc != crc || memcmp(got_sha, sha, SIFT_SHA256_LEN) != 0)
			return sift_tier_fail(err, SIFT_TIER_E_MISMATCH, "the object read back does not have the digest of the object put");
	}
	return SIFT_TIER_OK;
}

SiftTierStatus
sift_tier_upload(SiftTierBackend *be, const char *key, const SiftTierPartSrc *part, uint32 policy_id, TimestampTz now, SiftTierPartRef *ref, SiftTierErr *err)
{
	SiftTierObj obj;
	SiftTierObjInfo info;
	uint32		crc;
	uint8		sha[SIFT_SHA256_LEN];
	char		hex[SIFT_SHA256_HEX];
	SiftTierStatus st;

	if (!sift_tier_key_ok(key))
		return sift_tier_fail(err, SIFT_TIER_E_ARG, "%s is not an object name", key);
	if ((st = sift_tier_obj_build(&obj, part, err)) != SIFT_TIER_OK)
		return st;
	sift_tier_obj_digest(&obj, &crc, sha);
	if (obj.src.len > (uint64) sift_limit(tier_single_put_max, SIFT_TIER_SINGLE_PUT_MAX) && be->ops->multipart != NULL)
		st = be->ops->multipart(be, key, &obj.src, &crc, sha, &info, err);
	else
	{
		sift_hex(sha, sizeof(sha), hex);
		st = be->ops->put(be, key, &obj.src, hex, &info, err);
	}
	if (st == SIFT_TIER_OK)
		st = check_stored(be, key, &obj, &info, crc, sha, err);
	if (st == SIFT_TIER_OK)
	{
		memset(ref, 0, sizeof(*ref));
		ref->part_gen = part->part_gen;
		ref->part_id = part->part_id;
		ref->flags = SIFT_TIER_REMOTE_ONLY;
		ref->byte_len = obj.src.len;
		ref->header_len = part->image_len;
		ref->stream_crc32c = crc;
		ref_hash(sha, ref->obj_hash);
		ref->policy_id = policy_id;
		ref->tiered_at = now;
		memcpy(ref->etag, info.etag, Min(strlen(info.etag), sizeof(ref->etag)));
	}
	sift_tier_obj_free(&obj);
	return st;
}

static SiftTierStatus
sift_tier_verify_object(SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, SiftTierErr *err)
{
	SiftTierObjInfo info;
	uint32		crc;
	uint8		sha[SIFT_SHA256_LEN];
	uint64		hash[2];
	SiftTierStatus st = be->ops->head(be, key, &info, err);

	if (st != SIFT_TIER_OK)
		return st;
	if (info.len != ref->byte_len)
		return sift_tier_fail(err, SIFT_TIER_E_MISMATCH, "object %s holds %llu bytes, the directory says %llu", key, (unsigned long long) info.len, (unsigned long long) ref->byte_len);
	if ((st = digest_stored(be, key, info.len, &crc, sha, err)) != SIFT_TIER_OK)
		return st;
	ref_hash(sha, hash);
	if (crc != ref->stream_crc32c || hash[0] != ref->obj_hash[0] || hash[1] != ref->obj_hash[1])
		return sift_tier_fail(err, SIFT_TIER_E_MISMATCH, "object %s is not the object the directory names (checksum or SHA-256 differs)", key);
	return SIFT_TIER_OK;
}

/* The header of an object read from the store is the one of the part the directory names for that key */
static SiftTierStatus
header_names_ref(const SiftRemotePartHeader *hdr, const SiftTierPartRef *ref, const char *key, SiftTierErr *err)
{
	if (hdr->total_len != ref->byte_len || hdr->header_len != ref->header_len || hdr->part_gen != ref->part_gen || hdr->part_id != ref->part_id)
		return sift_tier_fail(err, SIFT_TIER_E_MISMATCH, "object %s is not part %llu of the directory", key, (unsigned long long) ref->part_gen);
	return SIFT_TIER_OK;
}

SiftTierStatus
sift_tier_check_object(SiftTierBackend *be, const char *key, const SiftTierPartRef *ref, SiftTierErr *err)
{
	uint8		first[sizeof(SiftRemotePartHeader)];
	SiftRemotePartHeader hdr;
	SiftTierObjInfo info;
	SiftTierStatus st = be->ops->head(be, key, &info, err);

	if (st != SIFT_TIER_OK)
		return st;
	if (info.len < sizeof(first))
		return sift_tier_fail(err, SIFT_TIER_E_MISMATCH, "object %s holds %llu bytes, fewer than its header", key, (unsigned long long) info.len);
	if ((st = be->ops->get(be, key, 0, sizeof(first), first, err)) != SIFT_TIER_OK || (st = sift_tier_obj_parse_header(first, &hdr, err)) != SIFT_TIER_OK ||
		(st = header_names_ref(&hdr, ref, key, err)) != SIFT_TIER_OK)
		return st;
	return sift_tier_verify_object(be, key, ref, err);
}

typedef struct HeaderVerifyCtx
{
	SiftTierRemote *r;
} HeaderVerifyCtx;

static SiftTierStatus
verify_header_cb(const void *buf, uint64 off pg_attribute_unused(), uint64 len pg_attribute_unused(), void *arg, SiftTierErr *err)
{
	SiftTierRemote *r = ((HeaderVerifyCtx *) arg)->r;
	SiftTierStatus st = sift_tier_obj_parse_header(buf, &r->hdr, err);

	if (st == SIFT_TIER_OK)
		st = header_names_ref(&r->hdr, &r->ref, r->key, err);
	return st;
}

static SiftTierStatus
verify_image_cb(const void *buf, uint64 off pg_attribute_unused(), uint64 len, void *arg, SiftTierErr *err)
{
	SiftTierRemote *r = ((HeaderVerifyCtx *) arg)->r;

	if (sift_tier_crc32c_extend(0, buf, len) != r->hdr.image_crc32c)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the header image of object %s has the wrong checksum", r->key);
	return SIFT_TIER_OK;
}

static SiftTierStatus
verify_tail_cb(const void *buf, uint64 off pg_attribute_unused(), uint64 len pg_attribute_unused(), void *arg, SiftTierErr *err)
{
	SiftTierRemote *r = ((HeaderVerifyCtx *) arg)->r;

	return sift_tier_obj_parse_tail(&r->hdr, buf, &r->ranges, err);
}

static SiftTierStatus
remote_load(const SiftTierVia *via, SiftTierRemote *r, SiftTierErr *err)
{
	uint8		first[sizeof(SiftRemotePartHeader)];
	HeaderVerifyCtx hctx = {.r = r};
	SiftTierStatus st;
	char	   *tail;

	if (r->ref.byte_len < sizeof(first))
		return sift_tier_fail(err, SIFT_TIER_E_MISMATCH, "the directory names an object shorter than its header");
	if ((st = sift_tier_cache_read_verified(via->cache, via->be, r->key, &r->ref, 0, sizeof(first), first, verify_header_cb, &hctx, err)) != SIFT_TIER_OK)
		return st;
	r->image = palloc(r->hdr.header_len);
	if ((st = sift_tier_cache_read_verified(via->cache, via->be, r->key, &r->ref, sizeof(first), r->hdr.header_len, r->image, verify_image_cb, &hctx, err)) != SIFT_TIER_OK)
		return st;
	tail = palloc(r->hdr.total_len - r->hdr.footer_off);
	st = sift_tier_cache_read_verified(via->cache, via->be, r->key, &r->ref, r->hdr.footer_off, r->hdr.total_len - r->hdr.footer_off, tail, verify_tail_cb, &hctx, err);
	if (st == SIFT_TIER_OK)
	{
		r->verified = palloc0(Max((r->hdr.nranges + 7) / 8, 1));
		r->verified_gen = sift_tier_cache_generation(via->cache);
	}
	pfree(tail);
	return st;
}

SiftTierStatus
sift_tier_remote_open(const SiftTierVia *via, const char *key, const SiftTierPartRef *ref, SiftTierRemote **out, SiftTierErr *err)
{
	SiftTierRemote *r = palloc0(sizeof(SiftTierRemote));
	SiftTierStatus st;

	*out = NULL;
	if (!sift_tier_key_ok(key))
	{
		pfree(r);
		return sift_tier_fail(err, SIFT_TIER_E_ARG, "%s is not an object name", key);
	}
	snprintf(r->key, sizeof(r->key), "%s", key);
	r->ref = *ref;
	st = remote_load(via, r, err);
	if (st != SIFT_TIER_OK)
	{
		sift_tier_remote_close(r);
		return st;
	}
	*out = r;
	return SIFT_TIER_OK;
}

void
sift_tier_remote_close(SiftTierRemote *r)
{
	if (r->image)
		pfree(r->image);
	if (r->ranges)
		pfree(r->ranges);
	if (r->verified)
		pfree(r->verified);
	pfree(r);
}

static uint64
stream_base(const SiftTierRemote *r)
{
	return sizeof(SiftRemotePartHeader) + r->hdr.header_len;
}

static void
sync_verified_gen(SiftTierRemote *r, const SiftTierCache *cache)
{
	uint64		cur = sift_tier_cache_generation(cache);

	if (r->verified_gen != cur)
	{
		memset(r->verified, 0, Max((r->hdr.nranges + 7) / 8, 1));
		r->verified_gen = cur;
	}
}

static bool
range_verified(const SiftTierRemote *r, uint32 i)
{
	return (r->verified[i / 8] & (1 << (i % 8))) != 0;
}

typedef struct RunVerifyCtx
{
	const SiftTierRemote *r;
	uint32		first;
	uint32		last;
	uint64		start;
} RunVerifyCtx;

static SiftTierStatus
verify_run_cb(const void *buf, uint64 off pg_attribute_unused(), uint64 len pg_attribute_unused(), void *arg, SiftTierErr *err)
{
	const RunVerifyCtx *ctx = (const RunVerifyCtx *) arg;
	const char *whole = (const char *) buf;

	for (uint32 i = ctx->first; i <= ctx->last; i++)
	{
		const SiftRemoteRange *g = &ctx->r->ranges[i];

		if (sift_tier_crc32c_extend(0, whole + (g->off - ctx->start), g->len) != g->crc32c)
			return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "range %u of object %s has the wrong checksum", i, ctx->r->key);
	}
	return SIFT_TIER_OK;
}

static SiftTierStatus
verify_run(const SiftTierVia *via, SiftTierRemote *r, uint32 first, uint32 last,
		   uint64 from, uint64 to, char *dst, SiftTierErr *err)
{
	uint64		start = r->ranges[first].off;
	uint64		bytes = r->ranges[last].off + r->ranges[last].len - start;
	char	   *whole = from == start && to - from == bytes ? dst : palloc(bytes);
	RunVerifyCtx vctx = {.r = r,.first = first,.last = last,.start = start};
	SiftTierStatus st = sift_tier_cache_read_verified(via->cache, via->be, r->key, &r->ref,
													  stream_base(r) + start, bytes, whole,
													  verify_run_cb, &vctx, err);

	if (st == SIFT_TIER_OK)
	{
		sync_verified_gen(r, via->cache);
		for (uint32 i = first; i <= last; i++)
			r->verified[i / 8] |= 1 << (i % 8);
		if (whole != dst)
			memcpy(dst, whole + (from - start), to - from);
	}
	else
	{
		for (uint32 i = first; i <= last; i++)
			r->verified[i / 8] &= ~(1 << (i % 8));
	}
	if (whole != dst)
		pfree(whole);
	return st;
}

SiftTierStatus
sift_tier_remote_read(const SiftTierVia *via, SiftTierRemote *r, uint64 off, uint64 len, void *dst, SiftTierErr *err)
{
	uint32		first = 0,
				n;
	uint64		at = off;

	if (!sift_range_within(off, len, r->hdr.stream_len))
		return sift_tier_fail(err, SIFT_TIER_E_ARG, "the range [%llu, +%llu) is outside the stream of %llu bytes", (unsigned long long) off, (unsigned long long) len,
							  (unsigned long long) r->hdr.stream_len);
	sync_verified_gen(r, via->cache);
	n = sift_tier_ranges_cover(r->ranges, r->hdr.nranges, off, len, &first);
	for (uint32 i = first; i < first + n && at < off + len && r->ranges[i].off <= at;)
	{
		uint32		last = i;
		uint64		end = r->ranges[i].off + r->ranges[i].len;
		bool		verified = range_verified(r, i);
		SiftTierStatus st;
		uint64		to;

		while (last + 1 < first + n && range_verified(r, last + 1) == verified &&
			   r->ranges[last + 1].off == end &&
			   end + r->ranges[last + 1].len - r->ranges[i].off <= SIFT_TIER_MAX_RUN_BYTES)
			end += r->ranges[++last].len;
		to = Min(off + len, end);
		if (verified && sift_tier_cache_read_resident(via->cache, &r->ref, stream_base(r) + at, to - at, (char *) dst + (at - off)))
			st = SIFT_TIER_OK;
		else
		{
			if (verified)
			{
				for (uint32 k = i; k <= last; k++)
					r->verified[k / 8] &= ~(1 << (k % 8));
			}
			st = verify_run(via, r, i, last, at, to, (char *) dst + (at - off), err);
		}
		if (st != SIFT_TIER_OK)
			return st;
		at = to;
		i = last + 1;
	}
	if (at < off + len)
		return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "bytes %llu to %llu of the stream of object %s are in no range with a checksum", (unsigned long long) at,
							  (unsigned long long) (off + len), r->key);
	return SIFT_TIER_OK;
}

typedef struct VerifySpan
{
	uint32		first, last;
} VerifySpan;

typedef struct BatchVerifyCtx
{
	const SiftTierRemote *r;
	const VerifySpan *spans;
	uint64		base;
} BatchVerifyCtx;

static SiftTierStatus
verify_batch_cb(const SiftTierReadReq *reads, int n, void *arg, SiftTierErr *err)
{
	const BatchVerifyCtx *ctx = (const BatchVerifyCtx *) arg;

	for (int i = 0; i < n; i++)
	{
		uint64		off = reads[i].off - ctx->base;
		const char *buf = (const char *) reads[i].dst;

		for (uint32 j = ctx->spans[i].first; j <= ctx->spans[i].last; j++)
		{
			const SiftRemoteRange *g = &ctx->r->ranges[j];

			if (sift_tier_crc32c_extend(0, buf + (g->off - off), g->len) != g->crc32c)
				return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "range %u of object %s has the wrong checksum", j, ctx->r->key);
		}
	}
	return SIFT_TIER_OK;
}

static SiftTierStatus
verify_batch(const SiftTierVia *via, SiftTierRemote *r, const SiftByteRange *reqs, int nreqs, char *dst,
			 const VerifySpan *spans, int n, SiftTierErr *err)
{
	SiftTierReadReq reads[SIFT_TIER_FETCH_BATCH] = {0};
	SiftTierStatus st;
	uint64		base = stream_base(r);
	BatchVerifyCtx vctx = {.r = r,.spans = spans,.base = base};

	sift_phase_visit(sift_resource_id(col_tier_read, verify_batch_visits, count));
	sync_verified_gen(r, via->cache);
	for (int i = 0; i < n; i++)
	{
		const SiftRemoteRange *last = &r->ranges[spans[i].last];
		uint64		off = r->ranges[spans[i].first].off;
		uint64		len = last->off + last->len - off;

		reads[i] = (SiftTierReadReq) {base + off, len, palloc(len)};
	}
	st = sift_tier_cache_read_batch_verified(via->cache, via->be, r->key, &r->ref, reads, n, verify_batch_cb, &vctx, err);
	if (st == SIFT_TIER_OK)
		sync_verified_gen(r, via->cache);
	for (int i = 0; i < n; i++)
	{
		uint64		off = reads[i].off - base;
		char	   *buf = reads[i].dst;

		if (st == SIFT_TIER_OK)
		{
			for (uint32 j = spans[i].first; j <= spans[i].last; j++)
				r->verified[j / 8] |= 1 << (j % 8);
			for (int j = 0; j < nreqs; j++)
			{
				uint64		a = Max(off, reqs[j].off);
				uint64		z = Min(off + reads[i].len, reqs[j].off + reqs[j].len);

				if (a < z)
					memcpy(dst + reqs[j].dst_off + (a - reqs[j].off), buf + (a - off), z - a);
			}
		}
		pfree(buf);
	}
	return st;
}

static int
span_cmp(const void *a, const void *b)
{
	uint32		x = ((const VerifySpan *) a)->first, y = ((const VerifySpan *) b)->first;

	return x < y ? -1 : x > y;
}

static SiftTierStatus
ordered_covers(const SiftTierRemote *r, const SiftByteRange *reqs, int count, VerifySpan *covers, int *ncovers, SiftTierErr *err)
{
	int			n = 0;

	for (int i = 0; i < count; i++)
	{
		uint64		off = reqs[i].off, len = reqs[i].len, end = off;
		uint32		first, nr;

		if (!len)
			continue;
		if (!sift_range_within(off, len, r->hdr.stream_len))
			return sift_tier_fail(err, SIFT_TIER_E_ARG, "a read is outside the stream of object %s", r->key);
		nr = sift_tier_ranges_cover(r->ranges, r->hdr.nranges, off, len, &first);
		for (uint32 j = first; j < first + nr && r->ranges[j].off <= end; j++)
			end = r->ranges[j].off + r->ranges[j].len;
		if (end < off + len)
			return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "a read of object %s has bytes without a checksum", r->key);
		covers[n++] = (VerifySpan) {first, first + nr - 1};
	}
	qsort(covers, n, sizeof(VerifySpan), span_cmp);
	*ncovers = n;
	return SIFT_TIER_OK;
}

SiftTierStatus
sift_tier_remote_read_ranges(const SiftTierVia *via, SiftTierRemote *r, const SiftByteRange *reqs, int nreqs, char *dst, SiftTierErr *err)
{
	VerifySpan	covers[64], spans[SIFT_TIER_FETCH_BATCH];

	sift_phase_visit(sift_resource_id(col_tier_read, remote_read_ranges_visits, count));
	if (nreqs == 1)
		return sift_tier_remote_read(via, r, reqs[0].off, reqs[0].len, dst + reqs[0].dst_off, err);
	while (nreqs > 0)
	{
		int			count = Min(nreqs, lengthof(covers));
		int			n = 0, used = 0;
		uint32		next = 0;
		uint64		bytes = 0;
		SiftTierStatus st = ordered_covers(r, reqs, count, covers, &n, err);

		if (st != SIFT_TIER_OK)
			return st;
		for (int i = 0; i < n; i++)
			for (uint32 j = Max(next, covers[i].first); j <= covers[i].last; j++)
			{
				const SiftRemoteRange *g = &r->ranges[j];
				bool		join = used && next == j && r->ranges[j - 1].off + r->ranges[j - 1].len == g->off;

				if (bytes + g->len > SIFT_TIER_MAX_RUN_BYTES || (!join && used == lengthof(spans)))
				{
					st = verify_batch(via, r, reqs, count, dst, spans, used, err);
					if (st != SIFT_TIER_OK)
						return st;
					used = 0;
					bytes = 0;
					join = false;
				}
				if (join)
					spans[used - 1].last = j;
				else
					spans[used++] = (VerifySpan) {j, j};
				bytes += g->len;
				next = j + 1;
			}
		if (used && (st = verify_batch(via, r, reqs, count, dst, spans, used, err)) != SIFT_TIER_OK)
			return st;
		reqs += count;
		nreqs -= count;
	}
	return SIFT_TIER_OK;
}

/* The object a key names of a scope: the key sift_tier_ref_key makes of that relfilenumber, partition and generation, and no other spelling of them (only those three fields of *k are set) */
static bool
key_part(uint64 scope_id, const char *key, SiftTierPartRef *k)
{
	char		canon[160];
	char	   *end;
	unsigned long long rel,
				id,
				gen;
	const char *at;	/* past "r" and the 16 hex digits of the scope and "/" */

	if (strlen(key) < 18)
		return false;
	at = key + 18;
	if (at[0] != 'n' || !isdigit((unsigned char) at[1]))
		return false;
	rel = strtoull(at + 1, &end, 10);
	if (rel > PG_UINT32_MAX || end[0] != '-' || end[1] != 'p' || !isdigit((unsigned char) end[2]))
		return false;
	id = strtoull(end + 2, &end, 10);
	if (id > PG_UINT32_MAX || end[0] != '-' || end[1] != 'g' || !isdigit((unsigned char) end[2]))
		return false;
	gen = strtoull(end + 2, &end, 10);
	if (sift_tier_object_key(canon, sizeof(canon), scope_id, (uint32) rel, (uint32) id, gen) <= 0 || strcmp(canon, key) != 0)
		return false;
	*k = (SiftTierPartRef) {.rel_number = (uint32) rel,.part_id = (uint32) id,.part_gen = gen};
	return true;
}

/*
 * The mark of an object that no commit names, "<object key>.orphan-<seconds>-<lsn>" (hex): when a sweep first found it and where the WAL was. The object is deleted by the sweep that finds the
 * mark old enough and every replication slot past that position, so that a standby that replays the rewrite of the relation, or a recovery that was started before it, still finds the object.
 */
#define MARK_INFIX		".orphan-"

static const char empty_sha256[] = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

static bool
mark_parse(const char *key, size_t *objlen, int64 *seconds, uint64 *lsn)
{
	const char *at = strstr(key, ".siftpart" MARK_INFIX);
	unsigned long long s,
				l;
	int			len = 0;

	if (at == NULL)
		return false;
	*objlen = (at - key) + strlen(".siftpart");
	if (sscanf(at + strlen(".siftpart" MARK_INFIX), "%llx-%llx%n", &s, &l, &len) != 2 || at[strlen(".siftpart" MARK_INFIX) + len] != '\0')
		return false;
	*seconds = (int64) s;
	*lsn = (uint64) l;
	return true;
}

bool
sift_tier_named(uint64 scope, const char *key, const SiftTierPartRef *refs, int n)
{
	SiftTierPartRef part;
	const SiftTierPartRef *ref;

	if (!key_part(scope, key, &part))
		return false;
	ref = sift_tier_refs_find(refs, n, part.part_gen);
	return ref && ref->rel_number == part.rel_number && ref->part_id == part.part_id;
}

SiftTierStatus
sift_tier_mark_exists(SiftTierBackend *be, uint64 scope, const char *key, SiftTierListing *probe, SiftTierErr *err)
{
	char		prefix[200];
	SiftTierStatus st;
	SiftTierPartRef part;
	size_t		objlen;
	int64		seconds;
	uint64		lsn;

	sift_phase_visit(sift_resource_id(col_tier_sweep, mark_exists_visits, count));
	probe->n = 0;
	if (!key_part(scope, key, &part))
		return SIFT_TIER_OK;
	snprintf(prefix, sizeof(prefix), "%s" MARK_INFIX, key);
	do
	{
		st = be->ops->list(be, prefix, probe, err);
		while (probe->n && !mark_parse(probe->keys[probe->n - 1], &objlen, &seconds, &lsn))
			probe->n--;
	} while (st == SIFT_TIER_OK && !probe->n && probe->cursor);
	sift_tier_list_close(be, probe);
	return st;
}

static bool
mark_due(const SiftTierSweepGate *g, int64 seconds, uint64 lsn)
{
	return g->now_s - seconds >= g->grace_s && (g->slots_lsn == 0 || g->slots_lsn >= lsn);
}

static SiftTierStatus
mark_put(SiftTierBackend *be, const char *objkey, const SiftTierSweepGate *g, SiftTierErr *err)
{
	char		key[240];
	SiftTierSrc empty = {0};
	SiftTierObjInfo info;

	snprintf(key, sizeof(key), "%s" MARK_INFIX "%llx-%llx", objkey, (unsigned long long) g->now_s, (unsigned long long) g->lsn);
	return be->ops->put(be, key, &empty, empty_sha256, &info, err);
}

SiftTierStatus
sift_tier_sweep_key(SiftTierBackend *be, uint64 scope, const char *key, const SiftTierPartRef *refs, int n,
					const SiftTierSweepGate *gate, SiftTierSweepTally *tally, SiftTierErr *err)
{
	size_t		objlen;
	int64		seconds;
	uint64		lsn;
	SiftTierPartRef part;
	SiftTierObjInfo info;
	SiftTierStatus st;
	char		objkey[160];

	if (key_part(scope, key, &part))
	{
		if (sift_tier_named(scope, key, refs, n))
			return SIFT_TIER_OK;
		st = be->ops->head(be, key, &info, err);
		if (st == SIFT_TIER_E_NOT_FOUND)
			return SIFT_TIER_OK;
		if (st == SIFT_TIER_OK)
		{
			st = mark_put(be, key, gate, err);
			tally->marked += st == SIFT_TIER_OK;
		}
		return st;
	}
	if (!mark_parse(key, &objlen, &seconds, &lsn) || objlen >= sizeof(objkey))
	{
		st = be->ops->del(be, key, err);
		tally->deleted += st == SIFT_TIER_OK;
		return st;
	}
	snprintf(objkey, sizeof(objkey), "%.*s", (int) objlen, key);
	if (!key_part(scope, objkey, &part) || sift_tier_named(scope, objkey, refs, n))
		return be->ops->del(be, key, err);
	st = be->ops->head(be, objkey, &info, err);
	if (st == SIFT_TIER_E_NOT_FOUND)
		return be->ops->del(be, key, err);
	if (st != SIFT_TIER_OK)
		return st;
	if (!mark_due(gate, seconds, lsn))
	{
		tally->waiting++;
		return SIFT_TIER_OK;
	}
	st = be->ops->del(be, objkey, err);
	if (st != SIFT_TIER_OK)
		return st;
	tally->deleted++;
	return be->ops->del(be, key, err);
}
