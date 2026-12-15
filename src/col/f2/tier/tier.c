/*
 * col/f2/tier/tier.c - what the host does with a part and an object store (col/f2/tier/tier.h):
 * v1 and Format 2.4 v2 upload (with single-pass multipart streaming), object checks, 1-GET cold open,
 * cache-slot-generation bound range verification (verify-before-publish), and safe GC fencing.
 */
#include "core/host.h"

#include <ctype.h>

#include "miscadmin.h"

#include "core/bounds.h"
#include "col/f2/tier/int.h"
#include "col/f2/tier/prefetch.h"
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

	if (st != SIFT_TIER_OK)
		return st;
	if (info.len != obj->src.len || (put_info->etag[0] != '\0' && info.etag[0] != '\0' && strcmp(info.etag, put_info->etag) != 0))
		return sift_tier_fail(err, SIFT_TIER_E_MISMATCH, "the store holds %llu bytes (ETag differs: %s), %llu were put", (unsigned long long) info.len,
							  strcmp(info.etag, put_info->etag) != 0 ? "yes" : "no", (unsigned long long) obj->src.len);
	if (obj->is_v2)
	{
		if ((st = same_bytes(be, key, &obj->src, obj->root_off, obj->root_len, err)) != SIFT_TIER_OK)
			return st;
	}
	else
	{
		SiftRemoteRange *ranges = NULL;

		if ((st = same_bytes(be, key, &obj->src, 0, sizeof(SiftRemotePartHeader), err)) != SIFT_TIER_OK)
			return st;
		if ((st = same_bytes(be, key, &obj->src, obj->hdr.footer_off, obj->tail_len, err)) != SIFT_TIER_OK)
			return st;
		if ((st = sift_tier_obj_parse_tail(&obj->hdr, obj->tail, &ranges, err)) != SIFT_TIER_OK)
			return st;
		if (ranges != NULL)
			pfree(ranges);
	}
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
sift_tier_upload_opts(SiftTierBackend *be, const char *key, const SiftTierPartSrc *part, uint32 policy_id, TimestampTz now, bool v2, SiftTierPartRef *ref, SiftTierErr *err)
{
	SiftTierObj obj;
	SiftTierObjInfo info;
	uint32		crc = 0;
	uint8		sha[SIFT_SHA256_LEN];
	char		hex[SIFT_SHA256_HEX];
	SiftTierStatus st;

	if (!sift_tier_key_ok(key))
		return sift_tier_fail(err, SIFT_TIER_E_ARG, "%s is not an object name", key);
	st = v2 ? sift_tier_obj_build_v2(&obj, part, err) : sift_tier_obj_build(&obj, part, err);
	if (st != SIFT_TIER_OK)
		return st;
	if (obj.src.len > (uint64) sift_limit(tier_single_put_max, SIFT_TIER_SINGLE_PUT_MAX) && be->ops->multipart != NULL)
	{
		/* Single-pass multipart: obj_read / obj_read_v2 computes range CRCs and builds the footer on the fly */
		st = be->ops->multipart(be, key, &obj.src, &crc, sha, &info, err);
	}
	else
	{
		sift_tier_obj_digest(&obj, &crc, sha);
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
		ref->flags = SIFT_TIER_REMOTE_ONLY | (v2 ? SIFT_TIER_OBJ_V2 : 0);
		ref->byte_len = obj.src.len;
		ref->header_len = part->image_len;
		ref->stream_crc32c = crc;
		ref_hash(sha, ref->obj_hash);
		ref->policy_id = policy_id;
		ref->tiered_at = now;
		if (v2)
		{
			ref->v2.root_off = obj.root_off;
			ref->v2.root_len = obj.root_len;
			ref->v2.root_crc32c = obj.root_crc32c;
			ref->v2.root_digest = obj.root_digest;
		}
		else
			memcpy(ref->etag, info.etag, Min(strlen(info.etag), sizeof(ref->etag)));
	}
	sift_tier_obj_free(&obj);
	return st;
}

SiftTierStatus
sift_tier_upload(SiftTierBackend *be, const char *key, const SiftTierPartSrc *part, uint32 policy_id, TimestampTz now, SiftTierPartRef *ref, SiftTierErr *err)
{
	return sift_tier_upload_opts(be, key, part, policy_id, now, false, ref, err);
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
	SiftRemotePartHeader hdr;
	SiftTierObjInfo info;
	SiftTierStatus st = be->ops->head(be, key, &info, err);

	if (st != SIFT_TIER_OK)
		return st;
	if ((ref->flags & SIFT_TIER_OBJ_V2) != 0)
	{
		uint8	   *root,
				   *image = NULL;
		SiftRemoteRootMeta rmeta;
		SiftRemoteRange *iranges = NULL;
		SiftRemoteIdxEntry *rentries = NULL;

		if (info.len != ref->byte_len || ref->v2.root_len > SIFT_REMOTE_V2_ROOT_MAX ||
			ref->v2.root_off + ref->v2.root_len != ref->byte_len)
			return sift_tier_fail(err, SIFT_TIER_E_MISMATCH, "v2 object %s has invalid size or root locator", key);
		root = palloc(ref->v2.root_len);
		st = be->ops->get(be, key, ref->v2.root_off, ref->v2.root_len, root, err);
		if (st == SIFT_TIER_OK)
			st = sift_tier_obj_parse_v2_root(root, ref->v2.root_len, ref, &hdr, &image, &rmeta, &iranges, &rentries, err);
		if (st == SIFT_TIER_OK)
			st = header_names_ref(&hdr, ref, key, err);
		if (image)
			pfree(image);
		if (iranges)
			pfree(iranges);
		if (rentries)
			pfree(rentries);
		pfree(root);
		if (st != SIFT_TIER_OK)
			return st;
		return sift_tier_verify_object(be, key, ref, err);
	}
	else
	{
		uint8		first[sizeof(SiftRemotePartHeader)];

		if (info.len < sizeof(first))
			return sift_tier_fail(err, SIFT_TIER_E_MISMATCH, "object %s holds %llu bytes, fewer than its header", key, (unsigned long long) info.len);
		if ((st = be->ops->get(be, key, 0, sizeof(first), first, err)) != SIFT_TIER_OK ||
			(st = sift_tier_obj_parse_header(first, &hdr, err)) != SIFT_TIER_OK ||
			(st = header_names_ref(&hdr, ref, key, err)) != SIFT_TIER_OK)
			return st;
		return sift_tier_verify_object(be, key, ref, err);
	}
}

static SiftTierStatus
remote_load_v2(const SiftTierVia *via, SiftTierRemote *r, SiftTierErr *err)
{
	SiftTierReadStage stage = {0};
	SiftRemoteRootMeta rmeta;
	uint8	   *root;
	SiftTierStatus st;

	if (r->ref.v2.root_len == 0 || r->ref.v2.root_len > SIFT_REMOTE_V2_ROOT_MAX ||
		r->ref.v2.root_off + r->ref.v2.root_len != r->ref.byte_len)
		return sift_tier_fail(err, SIFT_TIER_E_MISMATCH, "the directory names a v2 object with an invalid metadata root");
	root = palloc(r->ref.v2.root_len);
	st = sift_tier_cache_read_staged(via->cache, via->be, r->key, &r->ref, r->ref.v2.root_off, r->ref.v2.root_len, root, &stage, err);
	if (st == SIFT_TIER_OK)
		st = sift_tier_obj_parse_v2_root(root, r->ref.v2.root_len, &r->ref, &r->hdr, &r->image, &rmeta, &r->ranges, &r->root_entries, err);
	if (st == SIFT_TIER_OK)
		st = header_names_ref(&r->hdr, &r->ref, r->key, err);
	if (st == SIFT_TIER_OK)
	{
		sift_tier_cache_stage_commit(via->cache, &r->ref, &stage);
		r->index_levels = rmeta.index_levels;
		r->root_nentries = rmeta.nentries;
		if (r->index_levels == 0 && r->hdr.nranges > 0)
			r->verified_gen = palloc0((Size) r->hdr.nranges * sizeof(uint64));
	}
	else
		sift_tier_cache_stage_abort(via->cache, &r->ref, &stage, r->ref.v2.root_off, r->ref.v2.root_len);
	pfree(root);
	return st;
}

static SiftTierStatus
remote_load(const SiftTierVia *via, SiftTierRemote *r, SiftTierErr *err)
{
	uint8		first[sizeof(SiftRemotePartHeader)];
	SiftTierReadStage stage = {0};
	SiftTierStatus st;
	char	   *tail;

	if ((r->ref.flags & SIFT_TIER_OBJ_V2) != 0)
		return remote_load_v2(via, r, err);
	if (r->ref.byte_len < sizeof(first))
		return sift_tier_fail(err, SIFT_TIER_E_MISMATCH, "the directory names an object shorter than its header");
	st = sift_tier_cache_read_staged(via->cache, via->be, r->key, &r->ref, 0, sizeof(first), first, &stage, err);
	if (st == SIFT_TIER_OK)
		st = sift_tier_obj_parse_header(first, &r->hdr, err);
	if (st == SIFT_TIER_OK)
		st = header_names_ref(&r->hdr, &r->ref, r->key, err);
	if (st != SIFT_TIER_OK)
	{
		sift_tier_cache_stage_abort(via->cache, &r->ref, &stage, 0, sizeof(first));
		return st;
	}
	sift_tier_cache_stage_commit(via->cache, &r->ref, &stage);
	r->image = palloc(r->hdr.header_len);
	st = sift_tier_cache_read_staged(via->cache, via->be, r->key, &r->ref, sizeof(first), r->hdr.header_len, r->image, &stage, err);
	if (st == SIFT_TIER_OK && sift_tier_crc32c_extend(0, r->image, r->hdr.header_len) != r->hdr.image_crc32c)
		st = sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "the header image of object %s has the wrong checksum", r->key);
	if (st != SIFT_TIER_OK)
	{
		sift_tier_cache_stage_abort(via->cache, &r->ref, &stage, sizeof(first), r->hdr.header_len);
		return st;
	}
	sift_tier_cache_stage_commit(via->cache, &r->ref, &stage);
	tail = palloc(r->hdr.total_len - r->hdr.footer_off);
	st = sift_tier_cache_read_staged(via->cache, via->be, r->key, &r->ref, r->hdr.footer_off, r->hdr.total_len - r->hdr.footer_off, tail, &stage, err);
	if (st == SIFT_TIER_OK)
		st = sift_tier_obj_parse_tail(&r->hdr, tail, &r->ranges, err);
	if (st == SIFT_TIER_OK)
	{
		sift_tier_cache_stage_commit(via->cache, &r->ref, &stage);
		if (r->hdr.nranges > 0)
			r->verified_gen = palloc0((Size) r->hdr.nranges * sizeof(uint64));
	}
	else
		sift_tier_cache_stage_abort(via->cache, &r->ref, &stage, r->hdr.footer_off, r->hdr.total_len - r->hdr.footer_off);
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
	if (r->pf != NULL)
		sift_tier_pf_close(r->pf);
	if (r->image)
		pfree(r->image);
	if (r->ranges)
		pfree(r->ranges);
	if (r->verified_gen)
		pfree(r->verified_gen);
	if (r->root_entries)
		pfree(r->root_entries);
	for (int i = 0; i < lengthof(r->leaf_cache); i++)
		if (r->leaf_cache[i].ranges)
			pfree(r->leaf_cache[i].ranges);
	pfree(r);
}

static uint64
stream_base(const SiftTierRemote *r)
{
	return (r->ref.flags & SIFT_TIER_OBJ_V2) != 0 ? 0 : sizeof(SiftRemotePartHeader) + r->hdr.header_len;
}

/* Binary search SiftRemoteIdxEntry array for the first entry with last_end > off. */
static uint32
idx_entry_find(const SiftRemoteIdxEntry *ents, uint32 n, uint64 off)
{
	uint32		lo = 0,
				hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (ents[mid].last_end <= off)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

/* Load and CRC-verify the v2 hierarchical index leaf covering stream offset off. */
static SiftTierStatus
v2_find_leaf(const SiftTierVia *via, SiftTierRemote *r, uint64 off,
			 const SiftRemoteRange **ranges_out, uint32 *nranges_out, SiftTierErr *err)
{
	const SiftRemoteIdxEntry *ents = r->root_entries;
	uint32		nents = r->root_nentries;
	SiftRemoteIdxEntry *owned = NULL;
	SiftTierStatus st = SIFT_TIER_OK;

	for (uint16 lvl = r->index_levels; lvl >= 1; lvl--)
	{
		uint32		idx = idx_entry_find(ents, nents, off);
		SiftRemoteIdxEntry target;
		SiftTierReadStage stage = {0};
		char	   *buf;
		void	   *items = NULL;
		uint32		nitems = 0;

		if (idx >= nents || ents[idx].first_off > off)
		{
			if (owned)
				pfree(owned);
			return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "bytes at %llu of v2 object %s are in no index leaf", (unsigned long long) off, r->key);
		}
		target = ents[idx];
		if (lvl == 1)
		{
			/* Check 4-slot leaf cache first */
			for (int i = 0; i < lengthof(r->leaf_cache); i++)
			{
				if (r->leaf_cache[i].ranges != NULL && r->leaf_cache[i].blk_off == target.blk_off)
				{
					r->leaf_cache[i].used = ++r->leaf_clock;
					if (owned)
						pfree(owned);
					*ranges_out = r->leaf_cache[i].ranges;
					*nranges_out = r->leaf_cache[i].nranges;
					return SIFT_TIER_OK;
				}
			}
		}
		buf = palloc(target.blk_len);
		st = sift_tier_cache_read_staged(via->cache, via->be, r->key, &r->ref, target.blk_off, target.blk_len, buf, &stage, err);
		if (st == SIFT_TIER_OK)
			st = sift_tier_obj_parse_v2_idx_block(buf, target.blk_len, lvl - 1, target.blk_crc32c, r->hdr.stream_len, &nitems, &items, err);
		if (st == SIFT_TIER_OK)
			sift_tier_cache_stage_commit(via->cache, &r->ref, &stage);
		else
			sift_tier_cache_stage_abort(via->cache, &r->ref, &stage, target.blk_off, target.blk_len);
		pfree(buf);
		if (owned)
		{
			pfree(owned);
			owned = NULL;
		}
		if (st != SIFT_TIER_OK)
			return st;
		if (lvl == 1)
		{
			int			slot = 0;

			for (int i = 1; i < lengthof(r->leaf_cache); i++)
				if (r->leaf_cache[i].used < r->leaf_cache[slot].used)
					slot = i;
			if (r->leaf_cache[slot].ranges != NULL)
				pfree(r->leaf_cache[slot].ranges);
			r->leaf_cache[slot] = (SiftTierIdxLeafCache) {
				.blk_off = target.blk_off, .nranges = nitems, .ranges = (SiftRemoteRange *) items, .used = ++r->leaf_clock
			};
			*ranges_out = r->leaf_cache[slot].ranges;
			*nranges_out = nitems;
			return SIFT_TIER_OK;
		}
		owned = (SiftRemoteIdxEntry *) items;
		ents = owned;
		nents = nitems;
	}
	return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "v2 index traversal failed");
}

/* True only if range i was verified AND every cache chunk covering it still holds the exact same slot generation */
static bool
range_verified_resident(const SiftTierVia *via, const SiftTierRemote *r, uint32 i)
{
	uint64		cur;

	if (r->verified_gen == NULL || r->verified_gen[i] == 0)
		return false;
	cur = sift_tier_cache_slot_gen(via->cache, &r->ref, stream_base(r) + r->ranges[i].off, r->ranges[i].len);
	return cur != 0 && cur == r->verified_gen[i];
}

/* Read and verify [first..last] from ranges[]; commit staged chunks to cache ONLY after every range CRC passes */
static SiftTierStatus
verify_run_ranges(const SiftTierVia *via, SiftTierRemote *r, const SiftRemoteRange *ranges,
				  uint32 first, uint32 last, bool track_gen, uint64 from, uint64 to, char *dst, SiftTierErr *err)
{
	uint64		start = ranges[first].off;
	uint64		bytes = ranges[last].off + ranges[last].len - start;
	char	   *whole = from == start && to - from == bytes ? dst : palloc(bytes);
	SiftTierReadStage stage = {0};
	SiftTierStatus st = sift_tier_cache_read_staged(via->cache, via->be, r->key, &r->ref, stream_base(r) + start, bytes, whole, &stage, err);

	for (uint32 i = first; st == SIFT_TIER_OK && i <= last; i++)
	{
		const SiftRemoteRange *g = &ranges[i];

		if (sift_tier_crc32c_extend(0, whole + (g->off - start), g->len) != g->crc32c)
			st = sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "range %u of object %s has the wrong checksum", i, r->key);
	}
	if (st == SIFT_TIER_OK)
	{
		sift_tier_cache_stage_commit(via->cache, &r->ref, &stage);
		if (track_gen && r->verified_gen != NULL)
		{
			for (uint32 i = first; i <= last; i++)
				r->verified_gen[i] = sift_tier_cache_slot_gen(via->cache, &r->ref, stream_base(r) + ranges[i].off, ranges[i].len);
		}
		if (whole != dst)
			memcpy(dst, whole + (from - start), to - from);
	}
	else
		sift_tier_cache_stage_abort(via->cache, &r->ref, &stage, stream_base(r) + start, bytes);
	if (whole != dst)
		pfree(whole);
	return st;
}

static SiftTierStatus
remote_read_v2_hier(const SiftTierVia *via, SiftTierRemote *r, uint64 off, uint64 len, void *dst, SiftTierErr *err)
{
	uint64		at = off;

	while (at < off + len)
	{
		const SiftRemoteRange *leaf = NULL;
		uint32		nleaf = 0,
					first = 0,
					n;
		SiftTierStatus st = v2_find_leaf(via, r, at, &leaf, &nleaf, err);

		if (st != SIFT_TIER_OK)
			return st;
		n = sift_tier_ranges_cover(leaf, nleaf, at, (off + len) - at, &first);
		if (n == 0 || leaf[first].off > at)
			return sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "bytes %llu to %llu of the stream of object %s are in no range with a checksum",
								  (unsigned long long) at, (unsigned long long) (off + len), r->key);
		for (uint32 i = first; i < first + n && at < off + len && leaf[i].off <= at;)
		{
			uint32		last = i;
			uint64		end = leaf[i].off + leaf[i].len;
			uint64		to;

			while (last + 1 < first + n && leaf[last + 1].off == end &&
				   end + leaf[last + 1].len - leaf[i].off <= SIFT_TIER_MAX_RUN_BYTES)
				end += leaf[++last].len;
			to = Min(off + len, end);
			st = verify_run_ranges(via, r, leaf, i, last, false, at, to, (char *) dst + (at - off), err);
			if (st != SIFT_TIER_OK)
				return st;
			at = to;
			i = last + 1;
		}
	}
	return SIFT_TIER_OK;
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
	if (r->pf != NULL)
	{
		bool		handled = false;
		SiftTierStatus pst = sift_tier_pf_read(r->pf, off, len, dst, &handled, err);

		if (handled)
			return pst;
	}
	if (r->index_levels > 0)
		return remote_read_v2_hier(via, r, off, len, dst, err);
	n = sift_tier_ranges_cover(r->ranges, r->hdr.nranges, off, len, &first);
	for (uint32 i = first; i < first + n && at < off + len && r->ranges[i].off <= at;)
	{
		uint32		last = i;
		uint64		end = r->ranges[i].off + r->ranges[i].len;
		bool		verified = range_verified_resident(via, r, i);
		SiftTierStatus st;
		uint64		to;

		while (last + 1 < first + n && range_verified_resident(via, r, last + 1) == verified &&
			   r->ranges[last + 1].off == end &&
			   end + r->ranges[last + 1].len - r->ranges[i].off <= SIFT_TIER_MAX_RUN_BYTES)
			end += r->ranges[++last].len;
		to = Min(off + len, end);
		if (verified)
		{
			SiftTierReadStage stage = {0};

			st = sift_tier_cache_read_staged(via->cache, via->be, r->key, &r->ref, stream_base(r) + at, to - at, (char *) dst + (at - off), &stage, err);
			if (st == SIFT_TIER_OK && stage.had_miss)
			{
				/* Chunk was evicted/invalidated mid-read: abort unverified stage and fall back to full CRC verification */
				sift_tier_cache_stage_abort(via->cache, &r->ref, &stage, stream_base(r) + at, to - at);
				for (uint32 k = i; k <= last; k++)
					r->verified_gen[k] = 0;
				st = verify_run_ranges(via, r, r->ranges, i, last, true, at, to, (char *) dst + (at - off), err);
			}
			else if (st != SIFT_TIER_OK)
				sift_tier_cache_stage_abort(via->cache, &r->ref, &stage, stream_base(r) + at, to - at);
		}
		else
			st = verify_run_ranges(via, r, r->ranges, i, last, true, at, to, (char *) dst + (at - off), err);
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

static SiftTierStatus
verify_batch(const SiftTierVia *via, SiftTierRemote *r, const SiftByteRange *reqs, int nreqs, char *dst,
			 const VerifySpan *spans, int n, SiftTierErr *err)
{
	SiftTierReadReq reads[SIFT_TIER_FETCH_BATCH] = {0};
	SiftTierReadStage stage = {0};
	SiftTierStatus st;
	uint64		base = stream_base(r);

	sift_phase_visit(sift_resource_id(col_tier_read, verify_batch_visits, count));
	for (int i = 0; i < n; i++)
	{
		const SiftRemoteRange *last = &r->ranges[spans[i].last];
		uint64		off = r->ranges[spans[i].first].off;
		uint64		len = last->off + last->len - off;

		reads[i] = (SiftTierReadReq) {base + off, len, palloc(len)};
	}
	st = sift_tier_cache_read_batch_staged(via->cache, via->be, r->key, &r->ref, reads, n, &stage, err);
	for (int i = 0; i < n; i++)
	{
		uint64		off = reads[i].off - base;
		char	   *buf = reads[i].dst;

		for (uint32 j = spans[i].first; st == SIFT_TIER_OK && j <= spans[i].last; j++)
		{
			const SiftRemoteRange *g = &r->ranges[j];

			if ((stage.had_miss || !range_verified_resident(via, r, j)) &&
				sift_tier_crc32c_extend(0, buf + (g->off - off), g->len) != g->crc32c)
				st = sift_tier_fail(err, SIFT_TIER_E_CORRUPT, "range %u of object %s has the wrong checksum", j, r->key);
		}
	}
	if (st == SIFT_TIER_OK)
	{
		sift_tier_cache_stage_commit(via->cache, &r->ref, &stage);
		for (int i = 0; i < n; i++)
		{
			uint64		off = reads[i].off - base;
			char	   *buf = reads[i].dst;

			if (r->verified_gen != NULL)
			{
				for (uint32 j = spans[i].first; j <= spans[i].last; j++)
					r->verified_gen[j] = sift_tier_cache_slot_gen(via->cache, &r->ref, base + r->ranges[j].off, r->ranges[j].len);
			}
			for (int j = 0; j < nreqs; j++)
			{
				uint64		a = Max(off, reqs[j].off);
				uint64		z = Min(off + reads[i].len, reqs[j].off + reqs[j].len);

				if (a < z)
					memcpy(dst + reqs[j].dst_off + (a - reqs[j].off), buf + (a - off), z - a);
			}
		}
	}
	else
	{
		sift_tier_cache_stage_abort(via->cache, &r->ref, &stage, 0, 0);
		for (int i = 0; i < n; i++)
			sift_tier_cache_forget(via->cache, &r->ref, reads[i].off, reads[i].len);
	}
	for (int i = 0; i < n; i++)
		pfree(reads[i].dst);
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
	if (r->pf != NULL)
	{
		bool all_handled = true;
		for (int i = 0; i < nreqs; i++)
		{
			bool handled = false;
			SiftTierStatus pst;
			if (reqs[i].len == 0) continue;
			if (!sift_range_within(reqs[i].off, reqs[i].len, r->hdr.stream_len))
				return sift_tier_fail(err, SIFT_TIER_E_ARG, "a read is outside the stream of object %s", r->key);
			pst = sift_tier_pf_read(r->pf, reqs[i].off, reqs[i].len, dst + reqs[i].dst_off, &handled, err);
			if (handled && pst != SIFT_TIER_OK) return pst;
			if (!handled) { all_handled = false; break; }
		}
		if (all_handled) return SIFT_TIER_OK;
	}
	if (r->index_levels > 0)
	{
		for (int i = 0; i < nreqs; i++)
		{
			SiftTierStatus st = sift_tier_remote_read(via, r, reqs[i].off, reqs[i].len, dst + reqs[i].dst_off, err);
			if (st != SIFT_TIER_OK) return st;
		}
		return SIFT_TIER_OK;
	}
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

/* Parse canonical v1 or v2 immutable versioned object key for a scope. */
static bool
key_part(uint64 scope_id, const char *key, SiftTierPartRef *k)
{
	char		canon[160];
	char	   *end;
	unsigned long long rel,
				id,
				gen;
	const char *at;
	bool		v2 = false;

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
	if (strcmp(end, "-v2.siftpart") == 0)
		v2 = true;
	else if (strcmp(end, ".siftpart") != 0)
		return false;
	if (sift_tier_object_key_ver(canon, sizeof(canon), scope_id, (uint32) rel, (uint32) id, gen, v2) <= 0 || strcmp(canon, key) != 0)
		return false;
	*k = (SiftTierPartRef) {.rel_number = (uint32) rel, .part_id = (uint32) id, .part_gen = gen, .flags = v2 ? SIFT_TIER_OBJ_V2 : 0};
	return true;
}

/*
 * Durable retirement ledger marker: "<object key>.orphan-<seconds>-<lsn>" (hex).
 * Physical deletion proceeds only once grace elapsed, every replication slot and physical standby
 * has replayed past lsn, and no active local reader holds a pin on the relation.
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

/* Known ephemeral staging/partial upload files or malformed retirement markers (never arbitrary unrecognized keys). */
static bool
key_is_disposable_artifact(const char *key)
{
	const char *slash = strrchr(key, '/');
	const char *base = slash ? slash + 1 : key;

	if (strstr(key, ".siftpart" MARK_INFIX) != NULL)
		return true;
	if (strncmp(base, "partial-", 8) == 0 || strstr(base, ".tmp.") != NULL)
		return true;
	return false;
}

bool
sift_tier_named(uint64 scope, const char *key, const SiftTierPartRef *refs, int n)
{
	SiftTierPartRef part;
	const SiftTierPartRef *ref;

	if (!key_part(scope, key, &part))
		return false;
	ref = sift_tier_refs_find(refs, n, part.part_gen);
	return ref && ref->rel_number == part.rel_number && ref->part_id == part.part_id &&
		((ref->flags & SIFT_TIER_OBJ_V2) == (part.flags & SIFT_TIER_OBJ_V2));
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
	if (g->readers_active)
		return false;
	if (g->now_s - seconds < g->grace_s)
		return false;
	if (g->slots_lsn != 0 && g->slots_lsn < lsn)
		return false;
	if (g->replay_lsn != 0 && g->replay_lsn != PG_UINT64_MAX && g->replay_lsn < lsn)
		return false;
	return true;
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
	size_t objlen; int64 seconds; uint64 lsn; SiftTierPartRef part;
	SiftTierObjInfo info; SiftTierStatus st; char objkey[160];

	if (key_part(scope, key, &part))
	{
		if (sift_tier_named(scope, key, refs, n)) return SIFT_TIER_OK;
		st = be->ops->head(be, key, &info, err);
		if (st == SIFT_TIER_E_NOT_FOUND) return SIFT_TIER_OK;
		if (st == SIFT_TIER_OK) { st = mark_put(be, key, gate, err); tally->marked += st == SIFT_TIER_OK; }
		return st;
	}
	if (!mark_parse(key, &objlen, &seconds, &lsn) || objlen >= sizeof(objkey))
	{
		/* Never delete unrecognized foreign/future-version object keys; only clean up known staging/malformed markers */
		if (!key_is_disposable_artifact(key)) return SIFT_TIER_OK;
		st = be->ops->del(be, key, err); tally->deleted += st == SIFT_TIER_OK; return st;
	}
	snprintf(objkey, sizeof(objkey), "%.*s", (int) objlen, key);
	if (!key_part(scope, objkey, &part) || sift_tier_named(scope, objkey, refs, n)) return be->ops->del(be, key, err);
	st = be->ops->head(be, objkey, &info, err);
	if (st == SIFT_TIER_E_NOT_FOUND) return be->ops->del(be, key, err);
	if (st != SIFT_TIER_OK) return st;
	if (!mark_due(gate, seconds, lsn)) { tally->waiting++; return SIFT_TIER_OK; }
	st = be->ops->del(be, objkey, err);
	if (st != SIFT_TIER_OK) return st;
	tally->deleted++;
	return be->ops->del(be, key, err);
}
