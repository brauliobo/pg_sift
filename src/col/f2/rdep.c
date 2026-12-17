/*
 * col/f2/rdep.c - Format 2.4 shared reverse dependency postings directory.
 *
 * Encodes (domain, binding_id, canonical_dep_key) -> sorted uint32 slice IDs
 * using the smallest of 4 adaptive representations:
 *   - SIFT_RDEP_ENC_SINGLETON: inline in SiftRdepEntry.post_off (0 extra bytes)
 *   - SIFT_RDEP_ENC_DELTA:     varint count + delta-varint slice IDs
 *   - SIFT_RDEP_ENC_RUNS:      varint nruns + (gap, rlen - 1) varint pairs
 *   - SIFT_RDEP_ENC_BITMAP:    varint base + varint nbits + packed bitset
 */
#include "postgres.h"
#include "core/bounds.h"

#include "col/f2/preagg/stats_test.h"
#include "col/f2/rdep.h"
#include "core/span.h"
#include "core/steps.h"
#include "utils/memutils.h"

#define RDEP_MAX_CANON_KEY	UINT16_MAX

static inline uint32
varint_size(uint64 v)
{
	uint32		n = 1;

	while (v >= 0x80)
	{
		v >>= 7;
		n++;
	}
	return n;
}

uint32
sift_varint_put(uint8 *dst, uint64 v)
{
	uint32		n = 0;

	sift_phase_visit(sift_resource_id(col_lookup_deps_v2, varint_put_visits, count));
	while (v >= 0x80)
	{
		dst[n++] = (uint8) ((v & 0x7FU) | 0x80U);
		v >>= 7;
	}
	dst[n++] = (uint8) v;
	return n;
}

bool
sift_varint_get(const uint8 **p, const uint8 *end, uint64 *out)
{
	uint64		v = 0;
	unsigned	shift = 0;

	sift_phase_visit(sift_resource_id(col_lookup_deps_v2, varint_get_visits, count));
	while (*p < end && shift < 64)
	{
		uint8		b = *(*p)++;

		if (shift == 63 && b > 1)
			return false;
		v |= (uint64) (b & 0x7FU) << shift;
		if ((b & 0x80U) == 0)
		{
			*out = v;
			return true;
		}
		shift += 7;
	}
	return false;
}

static inline uint32
varint_put(uint8 *dst, uint64 v)
{
	return sift_varint_put(dst, v);
}

static inline bool
varint_get(const uint8 **p, const uint8 *end, uint64 *out)
{
	return sift_varint_get(p, end, out);
}

uint32
sift_rdep_encode_composite(const char *p0, uint32 len0,
						   const char *p1, uint32 len1,
						   const char *p2, uint32 len2,
						   char *dst, uint32 dst_cap)
{
	const char *ps[3] = {p0, p1, p2};
	const uint32 lens[3] = {len0, len1, len2};
	uint64		need = 3 * sizeof(uint32);
	uint32		off = 0;

	for (int i = 0; i < 3; i++)
		if (ps[i] != NULL)
			need += lens[i];
	if (need > dst_cap || need > RDEP_MAX_CANON_KEY)
		return 0;
	for (int i = 0; i < 3; i++)
	{
		uint32		tag = ps[i] != NULL ? lens[i] : PG_UINT32_MAX;

		memcpy(dst + off, &tag, sizeof(tag));
		off += sizeof(tag);
		if (ps[i] != NULL && lens[i] > 0)
		{
			memcpy(dst + off, ps[i], lens[i]);
			off += lens[i];
		}
	}
	return off;
}

void
sift_rdep_builder_init(SiftRdepBuilder *b, MemoryContext cx, uint64 max_bytes)
{
	memset(b, 0, sizeof(*b));
	b->cx = cx;
	b->max_bytes = max_bytes;
}

void
sift_rdep_builder_free(SiftRdepBuilder *b)
{
	if (b->recs != NULL)
		pfree(b->recs);
	if (b->keys != NULL)
		pfree(b->keys);
	memset(b, 0, sizeof(*b));
}

static bool
rdep_grow_recs(SiftRdepBuilder *b)
{
	MemoryContext old;
	uint32		next;

	if (b->nrecs < b->rcap)
		return true;
	next = b->rcap == 0 ? 64 : b->rcap * 2;
	if (b->max_bytes > 0 && (uint64) next * sizeof(SiftRdepRec) + b->keys_len > b->max_bytes)
	{
		b->overflow = true;
		return false;
	}
	old = MemoryContextSwitchTo(b->cx);
	b->recs = b->recs == NULL ? palloc_array(SiftRdepRec, next) : repalloc_array(b->recs, SiftRdepRec, next);
	MemoryContextSwitchTo(old);
	b->rcap = next;
	return true;
}

void
sift_rdep_add_hash(SiftRdepBuilder *b, uint8 domain, uint64 binding_id, uint64 key_hash, uint32 slice_id)
{
	if (b->overflow || !rdep_grow_recs(b))
		return;
	b->recs[b->nrecs++] = (SiftRdepRec) {
		.binding_id = binding_id,
		.key_hash = key_hash,
		.key_off = 0,
		.slice_id = slice_id,
		.key_len = 0,
		.domain = domain,
		.pad = 0
	};
}

void
sift_rdep_add_i64(SiftRdepBuilder *b, uint8 domain, uint64 binding_id, int64 key, uint32 slice_id)
{
	sift_rdep_add_hash(b, domain, binding_id, sift_rdep_i64_key(key), slice_id);
}

void
sift_rdep_add_composite(SiftRdepBuilder *b, uint8 domain, uint64 binding_id, uint64 key_hash,
						const char *p0, uint32 len0,
						const char *p1, uint32 len1,
						const char *p2, uint32 len2,
						uint32 slice_id)
{
	const char *ps[3] = {p0, p1, p2};
	const uint32 lens[3] = {len0, len1, len2};
	uint64		need = 3 * sizeof(uint32);
	uint32		off;

	if (b->overflow)
		return;
	for (int i = 0; i < 3; i++)
		if (ps[i] != NULL)
			need += lens[i];
	if (need > RDEP_MAX_CANON_KEY || b->keys_len + need > PG_UINT32_MAX ||
		(b->max_bytes > 0 && (uint64) (b->nrecs + 1) * sizeof(SiftRdepRec) + b->keys_len + need > b->max_bytes))
	{
		b->overflow = true;
		return;
	}
	if (!rdep_grow_recs(b))
		return;
	if (b->keys_len + need > b->keys_cap)
	{
		MemoryContext old = MemoryContextSwitchTo(b->cx);
		uint64		next = b->keys_cap == 0 ? 256 : b->keys_cap * 2;

		while (next < b->keys_len + need)
			next *= 2;
		b->keys = b->keys == NULL ? palloc(next) : repalloc(b->keys, next);
		MemoryContextSwitchTo(old);
		b->keys_cap = next;
	}
	off = (uint32) b->keys_len;
	(void) sift_rdep_encode_composite(p0, len0, p1, len1, p2, len2, b->keys + off, (uint32) need);
	b->keys_len += need;
	b->recs[b->nrecs++] = (SiftRdepRec) {
		.binding_id = binding_id,
		.key_hash = key_hash,
		.key_off = off,
		.slice_id = slice_id,
		.key_len = (uint16) need,
		.domain = domain,
		.pad = 0
	};
}

static int
rdep_rec_cmp(const void *a, const void *b, void *arg)
{
	const char *keys = (const char *) arg;
	const SiftRdepRec *x = (const SiftRdepRec *) a;
	const SiftRdepRec *y = (const SiftRdepRec *) b;

	if (x->domain != y->domain)
		return x->domain < y->domain ? -1 : 1;
	if (x->binding_id != y->binding_id)
		return x->binding_id < y->binding_id ? -1 : 1;
	if (x->key_hash != y->key_hash)
		return x->key_hash < y->key_hash ? -1 : 1;
	if (x->key_len != y->key_len)
		return x->key_len < y->key_len ? -1 : 1;
	if (x->key_len > 0)
	{
		int			c = memcmp(keys + x->key_off, keys + y->key_off, x->key_len);

		if (c != 0)
			return c;
	}
	if (x->slice_id != y->slice_id)
		return x->slice_id < y->slice_id ? -1 : 1;
	return 0;
}

static inline bool
rdep_same_key(const char *keys, const SiftRdepRec *x, const SiftRdepRec *y)
{
	if (x->domain != y->domain || x->binding_id != y->binding_id ||
		x->key_hash != y->key_hash || x->key_len != y->key_len)
		return false;
	return x->key_len == 0 || memcmp(keys + x->key_off, keys + y->key_off, x->key_len) == 0;
}

typedef struct RdepBuf
{
	uint8	   *data;
	uint64		len;
	uint64		cap;
} RdepBuf;

static void
rdep_buf_reserve(RdepBuf *buf, uint64 extra)
{
	if (buf->len + extra <= buf->cap)
		return;
	{
		uint64		next = buf->cap == 0 ? 256 : buf->cap * 2;

		while (next < buf->len + extra)
			next *= 2;
		buf->data = buf->data == NULL ? palloc(next) : repalloc(buf->data, next);
		buf->cap = next;
	}
}

static inline uint32
rdep_next_run(const uint32 *slices, uint32 n, uint32 *i_io, uint32 *start_out)
{
	uint32		i = *i_io;
	uint32		start = slices[i];
	uint32		end = start + 1;

	while (i + 1 < n && slices[i + 1] == end)
	{
		end++;
		i++;
	}
	*i_io = i + 1;
	*start_out = start;
	return end;
}

static void
rdep_encode_posting(const uint32 *slices, uint32 n, SiftRdepEntry *e, RdepBuf *post)
{
	uint64		delta_sz;
	uint64		runs_sz;
	uint64		bm_sz;
	uint32		nruns = 0;
	uint32		base;
	uint32		nbits;
	uint32		nbytes;

	if (n == 1)
	{
		e->enc = SIFT_RDEP_ENC_SINGLETON;
		e->post_off = slices[0];
		e->post_len = 0;
		return;
	}
	delta_sz = varint_size(n) + varint_size(slices[0]);
	for (uint32 i = 1; i < n; i++)
		delta_sz += varint_size((uint64) (slices[i] - slices[i - 1] - 1));

	{
		uint32		prev_end = 0;
		uint64		rbody = 0;

		for (uint32 i = 0; i < n;)
		{
			uint32		start;
			uint32		end = rdep_next_run(slices, n, &i, &start);

			rbody += varint_size(nruns == 0 ? start : (start - prev_end - 1));
			rbody += varint_size((uint64) (end - start - 1));
			prev_end = end;
			nruns++;
		}
		runs_sz = varint_size(nruns) + rbody;
	}

	base = slices[0];
	nbits = (slices[n - 1] - base) + 1;
	nbytes = (nbits + 7) / 8;
	bm_sz = (uint64) varint_size(base) + varint_size(nbits) + nbytes;

	e->post_off = (uint32) post->len;
	if (bm_sz <= delta_sz && bm_sz <= runs_sz && nbits <= (1U << 24))
	{
		uint8	   *dst;

		e->enc = SIFT_RDEP_ENC_BITMAP;
		rdep_buf_reserve(post, bm_sz);
		dst = post->data + post->len;
		dst += varint_put(dst, base);
		dst += varint_put(dst, nbits);
		memset(dst, 0, nbytes);
		for (uint32 i = 0; i < n; i++)
		{
			uint32		bit = slices[i] - base;

			dst[bit >> 3] |= (uint8) (1U << (bit & 7));
		}
		post->len += bm_sz;
		e->post_len = (uint32) bm_sz;
	}
	else if (runs_sz <= delta_sz)
	{
		uint8	   *dst;
		uint32		prev_end = 0;
		uint32		r = 0;

		e->enc = SIFT_RDEP_ENC_RUNS;
		rdep_buf_reserve(post, runs_sz);
		dst = post->data + post->len;
		dst += varint_put(dst, nruns);
		for (uint32 i = 0; i < n;)
		{
			uint32		start;
			uint32		end = rdep_next_run(slices, n, &i, &start);

			dst += varint_put(dst, r == 0 ? start : (start - prev_end - 1));
			dst += varint_put(dst, (uint64) (end - start - 1));
			prev_end = end;
			r++;
		}
		post->len += runs_sz;
		e->post_len = (uint32) runs_sz;
	}
	else
	{
		uint8	   *dst;

		e->enc = SIFT_RDEP_ENC_DELTA;
		rdep_buf_reserve(post, delta_sz);
		dst = post->data + post->len;
		dst += varint_put(dst, n);
		dst += varint_put(dst, slices[0]);
		for (uint32 i = 1; i < n; i++)
			dst += varint_put(dst, (uint64) (slices[i] - slices[i - 1] - 1));
		post->len += delta_sz;
		e->post_len = (uint32) delta_sz;
	}
}

void *
sift_rdep_builder_finish(SiftRdepBuilder *b, uint32 max_slice, uint64 *len_out)
{
	SiftRdepEntry *entries = NULL;
	uint32		nentries = 0;
	uint32		ecap = 0;
	RdepBuf		kbuf = {0};
	RdepBuf		pbuf = {0};
	uint32	   *slices = NULL;
	uint32		scap = 0;
	uint64		entries_off;
	uint64		key_data_off;
	uint64		post_data_off;
	uint64		total;
	char	   *out;
	SiftRdepDirHdr hdr;

	*len_out = 0;
	if (b->overflow || b->nrecs == 0)
		return NULL;
	if (b->nrecs > 1)
		qsort_arg(b->recs, b->nrecs, sizeof(SiftRdepRec), rdep_rec_cmp, b->keys);

	for (uint32 i = 0; i < b->nrecs;)
	{
		const SiftRdepRec *first = &b->recs[i];
		uint32		ns = 0;
		SiftRdepEntry e = {0};

		while (i < b->nrecs && rdep_same_key(b->keys, first, &b->recs[i]))
		{
			uint32		sid = b->recs[i].slice_id;

			if (ns == 0 || slices[ns - 1] != sid)
			{
				if (ns == scap)
				{
					scap = scap == 0 ? 64 : scap * 2;
					slices = slices == NULL ? palloc_array(uint32, scap) : repalloc_array(slices, uint32, scap);
				}
				slices[ns++] = sid;
			}
			i++;
		}
		e.binding_id = first->binding_id;
		e.key_hash = first->key_hash;
		e.domain = first->domain;
		e.key_len = first->key_len;
		if (first->key_len > 0)
		{
			if (kbuf.len + first->key_len > PG_UINT32_MAX)
				goto fail;
			e.key_off = (uint32) kbuf.len;
			rdep_buf_reserve(&kbuf, first->key_len);
			memcpy(kbuf.data + kbuf.len, b->keys + first->key_off, first->key_len);
			kbuf.len += first->key_len;
		}
		if (pbuf.len > PG_UINT32_MAX - 64)
			goto fail;
		rdep_encode_posting(slices, ns, &e, &pbuf);
		if (nentries == ecap)
		{
			ecap = ecap == 0 ? 64 : ecap * 2;
			entries = entries == NULL ? palloc_array(SiftRdepEntry, ecap) : repalloc_array(entries, SiftRdepEntry, ecap);
		}
		entries[nentries++] = e;
	}

	entries_off = sizeof(SiftRdepDirHdr);
	key_data_off = entries_off + (uint64) nentries * sizeof(SiftRdepEntry);
	post_data_off = MAXALIGN(key_data_off + kbuf.len);
	total = MAXALIGN(post_data_off + pbuf.len);
	if (total > PG_UINT32_MAX)
		goto fail;

	hdr = (SiftRdepDirHdr) {
		.magic = SIFT_RDEP_MAGIC,
		.version = SIFT_RDEP_VERSION,
		.flags = 0,
		.nentries = nentries,
		.max_slice = max_slice,
		.entries_off = (uint32) entries_off,
		.key_data_off = (uint32) key_data_off,
		.post_data_off = (uint32) post_data_off,
		.total_bytes = (uint32) total
	};
	out = palloc0(total);
	memcpy(out, &hdr, sizeof(hdr));
	if (nentries > 0)
		memcpy(out + entries_off, entries, (uint64) nentries * sizeof(SiftRdepEntry));
	if (kbuf.len > 0)
		memcpy(out + key_data_off, kbuf.data, kbuf.len);
	if (pbuf.len > 0)
		memcpy(out + post_data_off, pbuf.data, pbuf.len);
	*len_out = total;
	goto done;

fail:
	out = NULL;
done:
	if (entries != NULL)
		pfree(entries);
	if (kbuf.data != NULL)
		pfree(kbuf.data);
	if (pbuf.data != NULL)
		pfree(pbuf.data);
	if (slices != NULL)
		pfree(slices);
	return out;
}

static bool
rdep_decode_posting(const SiftRdepEntry *e, const uint8 *post_base, uint64 post_cap,
					SiftRdepSliceCb cb, void *arg)
{
	if (e->enc == SIFT_RDEP_ENC_SINGLETON)
	{
		if (e->post_len != 0)
			return false;
		if (cb != NULL)
			cb(arg, e->post_off);
		return true;
	}
	if (!sift_range_within(e->post_off, e->post_len, post_cap) || e->post_len == 0)
		return false;
	{
		const uint8 *p = post_base + e->post_off;
		const uint8 *end = p + e->post_len;
		uint64		cnt = 0;

		if (e->enc == SIFT_RDEP_ENC_DELTA || e->enc == SIFT_RDEP_ENC_RUNS)
		{
			uint64		prev = 0;

			if (!varint_get(&p, end, &cnt) || cnt == 0)
				return false;
			if (e->enc == SIFT_RDEP_ENC_DELTA)
			{
				for (uint64 i = 0; i < cnt; i++)
				{
					uint64		d = 0;

					if (!varint_get(&p, end, &d))
						return false;
					prev = (i == 0) ? d : prev + 1 + d;
					if (prev > PG_UINT32_MAX)
						return false;
					if (cb != NULL)
						cb(arg, (uint32) prev);
				}
				return p == end;
			}
			for (uint64 r = 0; r < cnt; r++)
			{
				uint64		gap = 0;
				uint64		rlen_m1 = 0;
				uint64		start;
				uint64		rlen;

				if (!varint_get(&p, end, &gap) || !varint_get(&p, end, &rlen_m1))
					return false;
				start = (r == 0) ? gap : prev + 1 + gap;
				rlen = rlen_m1 + 1;
				if (start > PG_UINT32_MAX || rlen > (uint64) PG_UINT32_MAX - start + 1)
					return false;
				if (cb != NULL)
					for (uint64 q = 0; q < rlen; q++)
						cb(arg, (uint32) (start + q));
				prev = start + rlen;
			}
			return p == end;
		}
		else if (e->enc == SIFT_RDEP_ENC_BITMAP)
		{
			uint64		base = 0;
			uint64		nbits = 0;
			uint64		nbytes;

			if (!varint_get(&p, end, &base) || !varint_get(&p, end, &nbits) || nbits == 0)
				return false;
			nbytes = (nbits + 7) / 8;
			if ((uint64) (end - p) != nbytes || base > PG_UINT32_MAX || nbits > (uint64) PG_UINT32_MAX - base + 1)
				return false;
			if (cb != NULL)
			{
				for (uint64 bi = 0; bi < nbytes; bi++)
				{
					uint8		v = p[bi];

					while (v != 0)
					{
						uint32		bit = (uint32) __builtin_ctz(v);
						uint64		idx = bi * 8 + bit;

						if (idx < nbits)
							cb(arg, (uint32) (base + idx));
						v &= (uint8) (v - 1);
					}
				}
			}
			return true;
		}
	}
	return false;
}

const char *
sift_rdep_validate_header(const void *data, uint64 len)
{
	SiftRdepDirHdr h;
	uint64		entries_end;

	if (data == NULL || len < sizeof(h))
		return "the reverse dependency directory header is truncated";
	memcpy(&h, data, sizeof(h));
	if (h.magic != SIFT_RDEP_MAGIC || h.version != SIFT_RDEP_VERSION || h.flags != 0 ||
		h.entries_off != sizeof(h) || h.total_bytes > len || h.total_bytes < sizeof(h))
		return "the reverse dependency directory header has invalid fields";
	if ((uint64) h.nentries > (h.total_bytes - h.entries_off) / sizeof(SiftRdepEntry))
		return "the reverse dependency entry table exceeds the section";
	entries_end = (uint64) h.entries_off + (uint64) h.nentries * sizeof(SiftRdepEntry);
	if (h.key_data_off != entries_end || h.post_data_off < h.key_data_off || h.post_data_off > h.total_bytes)
		return "the reverse dependency offsets are invalid";
	return NULL;
}

const char *
sift_rdep_validate(const void *data, uint64 len)
{
	SiftRdepDirHdr h;
	uint64		key_cap;
	uint64		post_cap;
	const SiftRdepEntry *entries;
	const char *key_base;
	const uint8 *post_base;
	const char *herr = sift_rdep_validate_header(data, len);

	if (herr != NULL)
		return herr;
	memcpy(&h, data, sizeof(h));
	key_cap = h.post_data_off - h.key_data_off;
	post_cap = h.total_bytes - h.post_data_off;
	entries = (const SiftRdepEntry *) ((const char *) data + h.entries_off);
	key_base = (const char *) data + h.key_data_off;
	post_base = (const uint8 *) data + h.post_data_off;
	for (uint32 i = 0; i < h.nentries; i++)
	{
		const SiftRdepEntry *e = &entries[i];

		if (e->enc > SIFT_RDEP_ENC_BITMAP)
			return "a reverse dependency entry has an unknown encoding";
		if (e->key_len > 0 && !sift_range_within(e->key_off, e->key_len, key_cap))
			return "a reverse dependency canonical key lies outside the directory";
		if (!rdep_decode_posting(e, post_base, post_cap, NULL, NULL))
			return "a reverse dependency posting is malformed";
		if (i > 0)
		{
			const SiftRdepEntry *prev = &entries[i - 1];
			int			cmp = 0;

			if (prev->domain != e->domain)
				cmp = prev->domain < e->domain ? -1 : 1;
			else if (prev->binding_id != e->binding_id)
				cmp = prev->binding_id < e->binding_id ? -1 : 1;
			else if (prev->key_hash != e->key_hash)
				cmp = prev->key_hash < e->key_hash ? -1 : 1;
			else if (prev->key_len != e->key_len)
				cmp = prev->key_len < e->key_len ? -1 : 1;
			else if (prev->key_len > 0)
				cmp = memcmp(key_base + prev->key_off, key_base + e->key_off, prev->key_len);
			if (cmp >= 0)
				return "the reverse dependency directory is not strictly sorted";
		}
	}
	return NULL;
}

typedef struct RdepForEachCtx
{
	void		(*cb) (void *arg, uint8 domain, uint64 binding_id, uint64 key_hash, uint32 slice_id);
	void	   *arg;
	uint8		domain;
	uint64		binding_id;
	uint64		key_hash;
} RdepForEachCtx;

static void
rdep_for_each_slice(void *arg, uint32 slice_id)
{
	RdepForEachCtx *c = (RdepForEachCtx *) arg;

	c->cb(c->arg, c->domain, c->binding_id, c->key_hash, slice_id);
}

void
sift_rdep_for_each(const void *data, uint64 len,
				   void (*cb) (void *arg, uint8 domain, uint64 binding_id,
							   uint64 key_hash, uint32 slice_id),
				   void *arg)
{
	SiftRdepDirHdr h;
	const SiftRdepEntry *entries;
	const uint8 *post_base;
	uint64		post_cap;

	if (sift_rdep_validate_header(data, len) != NULL)
		return;
	memcpy(&h, data, sizeof(h));
	entries = (const SiftRdepEntry *) ((const char *) data + h.entries_off);
	post_base = (const uint8 *) data + h.post_data_off;
	post_cap = h.total_bytes - h.post_data_off;
	for (uint32 i = 0; i < h.nentries; i++)
	{
		const SiftRdepEntry *e = &entries[i];
		RdepForEachCtx ctx = {
			.cb = cb,
			.arg = arg,
			.domain = e->domain,
			.binding_id = e->binding_id,
			.key_hash = e->key_hash
		};

		if (e->enc > SIFT_RDEP_ENC_BITMAP)
			continue;
		(void) rdep_decode_posting(e, post_base, post_cap, rdep_for_each_slice, &ctx);
	}
}

void
sift_rdep_for_each_key(const void *data, uint64 len,
					   void (*cb) (void *arg, uint8 domain, uint64 binding_id, uint64 key_hash),
					   void *arg)
{
	SiftRdepDirHdr h;
	const SiftRdepEntry *entries;

	if (sift_rdep_validate_header(data, len) != NULL)
		return;
	memcpy(&h, data, sizeof(h));
	entries = (const SiftRdepEntry *) ((const char *) data + h.entries_off);
	for (uint32 i = 0; i < h.nentries; i++)
		cb(arg, entries[i].domain, entries[i].binding_id, entries[i].key_hash);
}

static inline bool
rdep_entry_lt(const SiftRdepEntry *e, uint8 domain, uint64 binding_id, uint64 key_hash)
{
	if (e->domain != domain)
		return e->domain < domain;
	if (e->binding_id != binding_id)
		return e->binding_id < binding_id;
	return e->key_hash < key_hash;
}

static uint32
rdep_lower_bound(const SiftRdepEntry *entries, uint32 n, uint8 domain, uint64 binding_id, uint64 key_hash)
{
	uint32		lo = 0;
	uint32		hi = n;

	while (lo < hi)
	{
		uint32		mid = lo + (hi - lo) / 2;

		if (rdep_entry_lt(&entries[mid], domain, binding_id, key_hash))
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

void
sift_rdep_mark_bm(void *arg, uint32 slice_id)
{
	SiftRdepBmCtx *c = (SiftRdepBmCtx *) arg;

	if (slice_id < c->limit)
	{
		uint8		mask = (uint8) (1U << (slice_id & 7));

		if ((c->bm[slice_id >> 3] & mask) == 0)
		{
			c->bm[slice_id >> 3] |= mask;
			c->nset++;
		}
	}
}

bool
sift_rdep_lookup_hash(const void *data, uint64 len, uint8 domain, uint64 binding_id,
					  uint64 key_hash, const char *canon, uint32 canon_len,
					  SiftRdepSliceCb cb, void *arg)
{
	SiftRdepDirHdr h;
	const SiftRdepEntry *entries;
	const char *key_base;
	const uint8 *post_base;
	uint64		key_cap;
	uint64		post_cap;
	uint32		pos;
	bool		hit = false;

	if (sift_rdep_validate_header(data, len) != NULL)
		return false;
	memcpy(&h, data, sizeof(h));
	entries = (const SiftRdepEntry *) ((const char *) data + h.entries_off);
	key_base = (const char *) data + h.key_data_off;
	post_base = (const uint8 *) data + h.post_data_off;
	key_cap = h.post_data_off - h.key_data_off;
	post_cap = h.total_bytes - h.post_data_off;
	pos = rdep_lower_bound(entries, h.nentries, domain, binding_id, key_hash);
	{
		SIFT_LINEAR_WALK(rdep_w, h.nentries - pos);

		for (uint32 i = pos; i < h.nentries; i++)
		{
			const SiftRdepEntry *e = &entries[i];

			SIFT_WALK_STEP(rdep_w);
			if (e->domain != domain || e->binding_id != binding_id || e->key_hash != key_hash)
				break;
			if (e->enc > SIFT_RDEP_ENC_BITMAP)
				continue;
			if (e->key_len > 0 && !sift_range_within(e->key_off, e->key_len, key_cap))
				continue;
			if (canon != NULL &&
				(e->key_len != canon_len || (canon_len > 0 && memcmp(key_base + e->key_off, canon, canon_len) != 0)))
				continue;
			SIFT_PREAGG_STAT_ADD(dep_postings_decoded, 1);
			if (rdep_decode_posting(e, post_base, post_cap, cb, arg))
				hit = true;
		}
	}
	return hit;
}

bool
sift_rdep_lookup_i64(const void *data, uint64 len, uint8 domain, uint64 binding_id,
					 int64 key, SiftRdepSliceCb cb, void *arg)
{
	return sift_rdep_lookup_hash(data, len, domain, binding_id,
								 sift_rdep_i64_key(key), NULL, 0, cb, arg);
}
