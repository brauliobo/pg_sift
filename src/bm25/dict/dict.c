/*
 * bm25/dict/dict.c - term dictionary reader: open, block decoding, lookups, scans and expansion matchers
 * (layout in bm25/dict/dict.h).
 */
#include "bm25/dict/int.h"
#include "core/alloc_simd.h"
#include "bm25/dict/fst.h"

#ifdef SIFT_TESTING
int			sift_test_dict_max = 0;
#endif
static const uint8 *
get_varint(const uint8 *p, const uint8 *end, uint64 *x)
{
	if ((p = sift_get_varint64_n(p, end, x)) == NULL)
		corrupt("Truncated varint in a dictionary block.");
	return p;
}

/* A varint that the dictionary stores for a 32-bit field */
static const uint8 *
get_u32(const uint8 *p, const uint8 *end, uint32 *x)
{
	uint64		v;

	p = get_varint(p, end, &v);
	if (v > PG_UINT32_MAX)
		corrupt("Dictionary value %llu is past 32 bits.", (unsigned long long) v);
	*x = (uint32) v;
	return p;
}

SiftDict *
sift_dict_open_fmt(SiftStreamReader *sr, const SiftSegHeaderData *hdr, bool fmt64, MemoryContext mcxt)
{
	SiftDict   *d = MemoryContextAllocZero(mcxt, sizeof(SiftDict));
	const SiftSectionRef *dict = &hdr->sections[SIFT_SEC_DICT];
	const SiftSectionRef *idx = &hdr->sections[SIFT_SEC_DICTIDX];
	Size		ent_sz = fmt64 ? sizeof(SiftDictIdx64) : sizeof(SiftDictIdx);
	Size		rootlen = (Size) hdr->dictroot_n * sizeof(uint64);
	const void *src;

	d->sr = sr;
	d->mcxt = mcxt;
	d->fmt64 = fmt64;
	d->dict_off = dict->off;
	d->dict_len = dict->len;
	d->idx_off = idx->off;
	d->nblocks = idx->len / ent_sz;
	d->nterms = hdr->nterms;
	d->nroot = hdr->dictroot_n;
	if (idx->len % ent_sz != 0 || idx->off != dict->off + dict->len ||
		hdr->dictroot_off != idx->off + idx->len ||
		d->nroot != (d->nblocks + SIFT_DICT_ROOT_FANOUT - 1) / SIFT_DICT_ROOT_FANOUT ||
		d->nblocks != (d->nterms + SIFT_DICT_BLOCK - 1) / SIFT_DICT_BLOCK)
		corrupt("Sections DICT %llu+%llu, DICTIDX %llu+%llu, root %llu (%u) for %llu terms.",
				(unsigned long long) dict->off, (unsigned long long) dict->len,
				(unsigned long long) idx->off, (unsigned long long) idx->len,
				(unsigned long long) hdr->dictroot_off, d->nroot, (unsigned long long) d->nterms);
	d->root = MemoryContextAlloc(mcxt, Max(rootlen, 1));
	src = sift_sr_get(sr, hdr->dictroot_off, rootlen, d->root);
	if (src != d->root)
		memcpy(d->root, src, rootlen);
	if (fmt64)
	{
		uint64		after = hdr->dictroot_off + rootlen;
		uint64		stream_end = SIFT_PAYLOAD_BYTES(sr->npages);

		if (after + sizeof(SiftFstHeader) <= stream_end)
		{
			SiftFstHeader fhdr;
			const void *fsrc = sift_sr_get(sr, after, sizeof(fhdr), &fhdr);

			if (fsrc != &fhdr)
				memcpy(&fhdr, fsrc, sizeof(fhdr));
			if (fhdr.magic == SIFT_FST_MAGIC && fhdr.version == SIFT_FST_VERSION &&
				fhdr.fst_bytes >= sizeof(uint64) && after + sizeof(fhdr) + fhdr.fst_bytes <= stream_end)
			{
				d->fst_off = after + sizeof(fhdr);
				d->fst_len = fhdr.fst_bytes;
#ifdef SIFT_TESTING
				if (fhdr.fst_bytes > sift_dict_fst_bytes_seen)
					sift_dict_fst_bytes_seen = fhdr.fst_bytes;
#endif
			}
		}
	}
	sift_sr_unlock(sr);
	return d;
}

void
sift_dict_set_fmt11(SiftDict *d)
{
	d->fmt11 = true;
}

static SiftDictIdx64
read_idx(SiftDict *d, uint64 b)
{
	if (d->fmt64)
	{
		SiftDictIdx64 e64;
		const void *src = sift_sr_get(d->sr, d->idx_off + b * sizeof(SiftDictIdx64), sizeof(e64), &e64);

		if (src != &e64)
			memcpy(&e64, src, sizeof(e64));
		sift_sr_unlock(d->sr);
		return e64;
	}
	else
	{
		SiftDictIdx e;
		const void *src = sift_sr_get(d->sr, d->idx_off + b * sizeof(SiftDictIdx), sizeof(e), &e);

		if (src != &e)
			memcpy(&e, src, sizeof(e));
		sift_sr_unlock(d->sr);
		return (SiftDictIdx64) {e.prefix, e.block_off, e.slot_base, 0};
	}
}

/* Copies the dictionary block into the reader's scratch space. */
static void
block_begin(SiftDict *d, uint64 off, uint32 slot_base, DictBlock *block, MemoryContext cx, BlockIter *it)
{
	const uint8 *src;
	uint32		len;
	uint64		post;
	uint8		lenbuf[2],
			   *buf;

	if (off + 3 > d->dict_len)
		corrupt("Block at %llu lies past the dictionary end %llu.",
				(unsigned long long) off, (unsigned long long) d->dict_len);
	src = sift_sr_get(d->sr, d->dict_off + off, 2, lenbuf);
	len = src[0] | src[1] << 8;
	if (len < 4 || off + len > d->dict_len)
		corrupt("Block at %llu has length %u.", (unsigned long long) off, len);
	if (len > block->cap)
	{
		uint32		cap = Max(len, Max(256, 2 * block->cap));

		sift_regrow_safe(cx, block->data, block->cap, cap, 1);
	}
	buf = block->data;
	src = sift_sr_get(d->sr, d->dict_off + off, len, buf);
	if (src != buf)
		memcpy(buf, src, len);
	sift_sr_unlock(d->sr);
	it->end = buf + len;
	it->left = buf[2] & ~(SIFT_DICT_PACKED | SIFT_DICT_POS2);
	it->packed = (buf[2] & SIFT_DICT_PACKED) != 0;
	it->pos2 = (buf[2] & SIFT_DICT_POS2) != 0;
	it->fmt64 = d->fmt64;
	it->fmt11 = d->fmt11;
	it->p = get_varint(buf + 3, it->end, &post);
	it->post = post;
	it->slot = slot_base;
	it->len = 0;
	if (it->left < 1 || it->left > SIFT_DICT_BLOCK)
		corrupt("Block at %llu holds %d terms.", (unsigned long long) off, it->left);
}

static pg_attribute_always_inline bool
block_next_impl(BlockIter *it, SiftTermInfo *info, bool slots)
{
	uint64		v,
				first;
	int			shared,
				suffix;

	if (it->left == 0)
	{
		if (it->p != it->end)
			corrupt("Dictionary block has %d trailing bytes.", (int) (it->end - it->p));
		return false;
	}
	it->left--;
	if (it->end - it->p < 2)
		corrupt("Truncated dictionary entry.");
	if (it->packed)
	{
		shared = *it->p & 15;
		suffix = (*it->p++ >> 4) + 1;
		if (shared == 15 && it->p < it->end)
			shared = *it->p++;
		if (suffix == 16 && it->p < it->end)
			suffix = *it->p++ + 1;
	}
	else
	{
		shared = it->p[0];
		suffix = it->p[1];
		it->p += 2;
	}
	if (shared > it->len || shared + suffix > SIFT_MAX_TERM_BYTES || suffix == 0 ||
		it->end - it->p < suffix + 2)
		corrupt("Dictionary entry with prefix %d and suffix %d after a term of %d bytes.",
				shared, suffix, it->len);
	memcpy(it->term + shared, it->p, suffix);
	it->len = shared + suffix;
	it->p += suffix;
	memset(info, 0, sizeof(SiftTermInfo));
	if (it->packed)
	{
		info->flags = *it->p & 15;
		info->df = *it->p++ >> 4;
		if (info->df == 15)
		{
			it->p = get_varint(it->p, it->end, &v);
			if (v > PG_UINT32_MAX - 15)
				corrupt("Dictionary df %llu is past 32 bits.", (unsigned long long) v);
			info->df += (uint32) v;
		}
		if (info->df == 0 || it->p >= it->end)
			corrupt("Truncated dictionary entry.");
		info->max_bound = *it->p++;
	}
	else
	{
		it->p = get_u32(it->p, it->end, &info->df);
		if (info->df == 0 || it->end - it->p < 2)
			corrupt("Truncated dictionary entry.");
		info->flags = *it->p++;
		info->max_bound = *it->p++;
	}
	if (info->flags & SIFT_TERM_INLINE)
	{
		if (info->df < 1 || info->df > SIFT_INLINE_MAX)
			corrupt("Inline term with df %u and flags %u.", info->df, info->flags);
		it->p = get_varint(it->p, it->end, &first);
		info->inline_keys[0] = it->packed ? sift_dict_unpack_key(first) : first;
		if (info->df > 1)
		{
			it->p = get_varint(it->p, it->end, &v);
			info->inline_keys[1] = it->packed ? sift_dict_unpack_key(first + v) : info->inline_keys[0] + v;
		}
		if (info->flags & SIFT_TERM_ALL_TF1)
			memset(info->inline_tf, 1, info->df);
		else
		{
			if (it->end - it->p < info->df)
				corrupt("Truncated inline postings.");
			memcpy(info->inline_tf, it->p, info->df);
			it->p += info->df;
		}
		if (info->flags & SIFT_TERM_POS)
		{
			it->p = get_varint(it->p, it->end, &v);
			if (v == 0 || (uint64) (it->end - it->p) < v)
				corrupt("Truncated inline positions.");
			info->pos_len = v;
			info->inline_pos = it->p;
			it->p += v;
		}
		return true;
	}
	it->p = get_varint(it->p, it->end, &info->post_len);
	if (!it->fmt64 && info->post_len > PG_UINT32_MAX)
		corrupt("Dictionary posting length %llu is past 32 bits.", (unsigned long long) info->post_len);
	it->p = get_varint(it->p, it->end, &v);
	if (v > info->post_len)
		corrupt("Sidecar of %llu bytes in a term blob of %llu.", (unsigned long long) v, (unsigned long long) info->post_len);
	info->codec_len = info->post_len - v;
	if (!(info->flags & SIFT_TERM_ALL_TF1))
		it->p = get_u32(it->p, it->end, &info->nnib);
	if (info->flags & SIFT_TERM_POS)
	{
		it->p = get_varint(it->p, it->end, &v);
		if (v == 0 || v > info->post_len - info->codec_len)
			corrupt("Position stream of %llu bytes in a term blob of %llu.", (unsigned long long) v, (unsigned long long) info->post_len);
		info->pos_len = v;
		if (it->pos2)
			info->flags |= SIFT_TERM_POS2;
		if (it->fmt64)
			info->flags |= SIFT_TERM_POS64;
	}
	if (it->fmt64 && info->df >= 128)
		info->flags |= SIFT_TERM_BMW128;
	if (it->fmt11)
		info->flags |= SIFT_TERM_FMT11;
	info->post_off = ALIGN4(it->post);
	it->post = info->post_off + info->post_len;
	it->slot += slots;
	return true;
}

static bool
block_next(BlockIter *it, SiftTermInfo *info)
{
	return block_next_impl(it, info, false);
}

static bool
block_next_slots(BlockIter *it, SiftTermInfo *info)
{
	return block_next_impl(it, info, true);
}

/* The live df and the slot of the entry block_next returned, for the callers that keep it (the others do not pay for them) */
static pg_attribute_always_inline void
entry_stats(const BlockIter *it, SiftTermInfo *info, bool slots)
{
	info->ldf = info->df;
	info->slot = (slots && !(info->flags & SIFT_TERM_INLINE)) ? (int32) it->slot - 1 : -1;
}

void
sift_dict_track_slots(SiftDict *d)
{
	d->slots = true;
}

#ifdef SIFT_TESTING
uint64		sift_dict_probes;
uint64		sift_dict_scan_blocks;
uint64		sift_dict_fst_queries;
uint64		sift_dict_fst_bytes_seen;
#endif

/*
 * Index of the block where term would be: the last block whose first term
 * is <= term, or -1 when term precedes every term.
 */
static int64
find_block(SiftDict *d, const char *term, int len)
{
	uint64		p = prefix8(term, len);
	int64		lo = 0,
				hi = d->nroot,
				rlo,
				rhi,
				blo,
				bhi;

	/* root entries [rlo, rhi) may hold the block: rlo after the last < p */
	SIFT_BISECT(int64, mid, lo, hi, d->root[mid] < p);
	rlo = Max(lo - 1, 0);
	rhi = lo;
	if (lo < d->nroot && d->root[lo] == p)
	{
		int64		step = 1,
					from = lo;

		while (from + step < d->nroot && d->root[from + step] == p)
			from += step, step *= 2;
		rhi = from + 1;
		bhi = Min(from + step, (int64) d->nroot);
		SIFT_BISECT(int64, mid, rhi, bhi, d->root[mid] == p);
	}
	if (rhi == 0)
		return -1;
	blo = rlo * SIFT_DICT_ROOT_FANOUT;
	bhi = Min((uint64) rhi * SIFT_DICT_ROOT_FANOUT, d->nblocks);
	/* first block in [blo, bhi) with prefix >= p */
	lo = blo;
	hi = bhi;
	SIFT_BISECT(int64, mid, lo, hi, read_idx(d, mid).prefix < p);
	/*
	 * The blocks of the run with prefix p (fixed-width ids share it for thousands of blocks) are ordered by
	 * their first term: the run ends where a doubling step then a bisection of the prefixes finds it, and
	 * the last block of it whose first term is <= term is found by bisection.
	 */
	blo = Max(lo - 1, 0);
	rhi = lo;
	if (lo < (int64) d->nblocks && read_idx(d, lo).prefix == p)
	{
		int64		step = 1,
					from = lo;

		while (from + step < (int64) d->nblocks && read_idx(d, from + step).prefix == p)
			from += step, step *= 2;
		for (rhi = from + 1, bhi = Min(from + step, (int64) d->nblocks); rhi < bhi;)
		{
			int64		mid = (rhi + bhi) / 2;

			if (read_idx(d, mid).prefix == p)
				rhi = mid + 1;
			else
				bhi = mid;
		}
	}
	for (bhi = lo; bhi < rhi;)
	{
		int64		mid = (bhi + rhi) / 2;
		BlockIter	it;
		SiftTermInfo info;

		block_begin(d, read_idx(d, mid).block_off, 0, &d->blk, d->mcxt, &it);
#ifdef SIFT_TESTING
		sift_dict_probes++;
#endif
		block_next(&it, &info);
		if (sift_term_cmp(it.term, it.len, term, len) > 0)
			rhi = mid;
		else
			bhi = mid + 1;
	}
	if (bhi > lo)
		blo = bhi - 1;
	if (blo == 0 && lo == 0 && bhi == 0)
		return -1;
	return blo;
}

static pg_attribute_always_inline bool
lookup_in_block(BlockIter *it, const char *term, int len, SiftTermInfo *info, bool slots)
{
	while (block_next_impl(it, info, slots))
	{
		int			c = sift_term_cmp(it->term, it->len, term, len);

		if (c >= 0)
		{
			if (c == 0)
				entry_stats(it, info, slots);
			return c == 0;
		}
	}
	return false;
}

bool
sift_dict_lookup(SiftDict *d, const char *term, int len, SiftTermInfo *info)
{
	int64		b = d->nblocks ? find_block(d, term, len) : -1;
	BlockIter	it;
	SiftDictIdx64 e;

	if (b < 0)
		return false;
	e = read_idx(d, b);
	block_begin(d, e.block_off, e.slot_base, &d->blk, d->mcxt, &it);
	return d->slots ? lookup_in_block(&it, term, len, info, true) : lookup_in_block(&it, term, len, info, false);
}

void
sift_dict_scan(SiftDict *d, const char *lo, int lolen, const char *hi, int hilen,
			   SiftDictVisit fn, void *arg)
{
	sift_dict_scan_skipping(d, lo, lolen, hi, hilen, NULL, fn, arg);
}

void
sift_dict_scan_skipping(SiftDict *d, const char *lo, int lolen, const char *hi, int hilen,
					   SiftDictSkip skip, SiftDictVisit fn, void *arg)
{
	SiftDictIter *it = sift_dict_iter(d, lo, lolen, CurrentMemoryContext);
	const char *term;
	int			len;
	SiftTermInfo info;

	while (sift_dict_iter_next_skipping(it, hi, hilen, skip, arg, &term, &len, &info) && fn(arg, term, len, &info))
		;
	sift_dict_iter_close(it);
}

struct SiftDictIter
{
	SiftDict   *d;
	MemoryContext cx;
	char		lo[SIFT_MAX_TERM_BYTES + 1];
	int			lolen;
	DictBlock	buf;
	BlockIter	it;
	uint64		off;
	uint32		slot;
	bool		open;
};

SiftDictIter *
sift_dict_iter(SiftDict *d, const char *lo, int lolen, MemoryContext mcxt)
{
	SiftDictIter *it = MemoryContextAllocZero(mcxt, sizeof(SiftDictIter));

	it->d = d;
	it->cx = mcxt;
	if (d->nblocks > 0)
	{
		SiftDictIdx64 e = read_idx(d, lo ? Max(find_block(d, lo, lolen), 0) : 0);

		sift_sr_unlock(d->sr);
		SIFT_INVARIANT(lolen >= 0 && lolen <= (int) sizeof(it->lo),
					   "sift: dictionary iterator lower bound %d exceeds %d bytes", lolen, (int) sizeof(it->lo));
		if (lo)
			memcpy(it->lo, lo, lolen);
		it->lolen = lolen;
		it->off = e.block_off;
		it->slot = e.slot_base;
	}
	return it;
}

void
sift_dict_iter_close(SiftDictIter *it)
{
	if (it->buf.data)
		pfree(it->buf.data);
	pfree(it);
}

bool
sift_dict_iter_next_skipping(SiftDictIter *it, const char *hi, int hilen, SiftDictSkip skip, void *arg,
						   const char **term, int *len, SiftTermInfo *info)
{
	SiftDict   *d = it->d;
	bool		sought = false;

	for (;;)
	{
		while (it->open && block_next_slots(&it->it, info))
		{
			const char *next;
			int			nextlen;

			if (it->lolen && sift_term_cmp(it->it.term, it->it.len, it->lo, it->lolen) < 0)
				continue;
			if (hi && sift_term_cmp(it->it.term, it->it.len, hi, hilen) >= 0)
				return false;
			if (skip && skip(arg, it->it.term, it->it.len, &next, &nextlen))
			{
				if (nextlen == 0)
					return false;
				SIFT_INVARIANT(nextlen > 0 && nextlen <= (int) sizeof(it->lo),
							   "sift: dictionary iterator skip bound %d exceeds %d bytes", nextlen, (int) sizeof(it->lo));
				memcpy(it->lo, next, nextlen);
				it->lolen = nextlen;
				sought = true;
				continue;
			}
			entry_stats(&it->it, info, true);
			*term = it->it.term;
			*len = it->it.len;
			return true;
		}
		if (it->off >= d->dict_len)
			return false;
		if (it->open)
			it->slot = it->it.slot;
		if (sought)
		{
			SiftDictIdx64 e = read_idx(d, Max(find_block(d, it->lo, it->lolen), 0));

			if (e.block_off > it->off)
				it->off = e.block_off, it->slot = e.slot_base;
			sought = false;
		}
		block_begin(d, it->off, it->slot, &it->buf, it->cx, &it->it);
		it->off += it->it.end - it->buf.data;
		it->open = true;
#ifdef SIFT_TESTING
		sift_dict_scan_blocks++;
#endif
		sift_sr_unlock(d->sr);
		CHECK_FOR_INTERRUPTS();
	}
}

bool
sift_dict_iter_next(SiftDictIter *it, const char **term, int *len, SiftTermInfo *info)
{
	return sift_dict_iter_next_skipping(it, NULL, 0, NULL, NULL, term, len, info);
}

void
sift_dict_samples(SiftDict *d, int max_samples, SiftDictSample fn, void *arg)
{
	uint64		every = Max(1, (d->nblocks + max_samples - 1) / max_samples);

	for (uint64 b = 0; b < d->nblocks; b += every)
	{
		BlockIter	it;
		SiftTermInfo info;
		SiftDictIdx64 e = read_idx(d, b);
		uint64		first = b * SIFT_DICT_BLOCK;

		block_begin(d, e.block_off, e.slot_base, &d->blk, d->mcxt, &it);
		block_next(&it, &info);
		fn(arg, it.term, it.len, (info.flags & SIFT_TERM_INLINE) ? it.post : info.post_off, Min(first + every * SIFT_DICT_BLOCK, d->nterms) - first);
	}
}

struct SiftTermMatcher
{
	const SiftQNode *leaf;
	char	   *lo;
	int			lolen;
	char	   *hi;				/* NULL: unbounded */
	int			hilen;
	char		field;			/* terms of a field start with this byte, else 0 */
	char		skip[SIFT_MAX_TERM_BYTES + 1];	/* the key of the last sift_matcher_skip */
};

/* Smallest string above every string starting with s[0..len), made in r (room for len bytes): NULL if none */
static char *
successor_into(const char *s, int *len, char *r)
{
	memcpy(r, s, *len);
	while (*len > 0)
	{
		if ((uint8) r[*len - 1] < 0xFF)
		{
			r[*len - 1]++;
			return r;
		}
		(*len)--;
	}
	return NULL;
}

static char *
successor(const char *s, int *len)
{
	return successor_into(s, len, palloc(*len));
}

/* Unescaped literal prefix of a folded wildcard pattern */
static int
wildcard_prefix(const char *pat, int len, char *out)
{
	int			n = 0;

	for (int i = 0; i < len; i++)
	{
		if (pat[i] == '*' || pat[i] == '?')
			break;
		if (pat[i] == '\\' && i + 1 < len)
			i++;
		out[n++] = pat[i];
	}
	return n;
}

static int
regex_prefix(const SiftQNode *leaf, char **out)
{
	pg_wchar   *w;
	size_t		n;
	int			len;

	switch (pg_regprefix((regex_t *) leaf->re, &w, &n))
	{
		case REG_PREFIX:
		case REG_EXACT:
			*out = palloc(n * pg_database_encoding_max_length() + 1);
			len = pg_wchar2mb_with_len(w, *out, n);
			pfree(w);
			return len;
		default:
			return 0;
	}
}

SiftTermMatcher *
sift_matcher_create(const SiftQNode *leaf)
{
	SiftTermMatcher *m = palloc0(sizeof(SiftTermMatcher));

	m->leaf = leaf;
	switch (leaf->kind)
	{
		case SQ_TERM:
			m->lolen = leaf->textlen;
			m->lo = leaf->text;
			m->hilen = leaf->textlen + 1;
			m->hi = palloc0(m->hilen);
			memcpy(m->hi, leaf->text, leaf->textlen);
			return m;
		case SQ_PREFIX:
			/* from below the shortest start a hashed term keeps (a field's term keeps a byte less, a character's bytes stay whole) */
			m->lo = leaf->text;
			m->lolen = Min(leaf->textlen, SIFT_TERM_HEAD - 4);
			break;
		case SQ_WILDCARD:
			m->lo = palloc(leaf->textlen + 1);
			m->lolen = wildcard_prefix(leaf->text, leaf->textlen, m->lo);
			break;
		case SQ_FUZZY:
			m->lo = leaf->text;
			m->lolen = leaf->textlen ? pg_mblen(leaf->text) : 0;
			break;
		case SQ_REGEX:
			m->lolen = regex_prefix(leaf, &m->lo);
			if (m->lolen > SIFT_MAX_TERM_BYTES)
				m->lolen = pg_mbcliplen(m->lo, m->lolen, SIFT_MAX_TERM_BYTES);
			break;
		default:
			SIFT_INVARIANT(false, "sift: query node kind %d has no term matcher", leaf->kind);
	}
	if (leaf->field)
	{
		/* the field's words follow its byte; " " skips the field's prefix terms */
		char	   *lit = palloc(m->lolen + 2);

		m->field = lit[0] = SIFT_FIELD_BYTE(leaf->field);
		if (m->lolen > 0)
			memcpy(lit + 1, m->lo, m->lolen);
		m->hilen = m->lolen + 1;
		m->hi = successor(lit, &m->hilen);
		if (m->lolen == 0)
			lit[1] = ' ';
		m->lo = lit;
		m->lolen += 1 + (m->lolen == 0);
		return m;
	}
	m->hilen = m->lolen;
	m->hi = m->lolen ? successor(m->lo, &m->hilen) : NULL;
	if (m->lolen == 0)
	{
		/* every word starts above the prefix terms, which a scan must not walk */
		m->lo = " ";
		m->lolen = 1;
	}
	return m;
}

void
sift_matcher_bounds(const SiftTermMatcher *m, const char **lo, int *lolen,
					const char **hi, int *hilen)
{
	*lo = m->lo;
	*lolen = m->lolen;
	*hi = m->hi;
	*hilen = m->hilen;
}

bool
sift_matcher_skips(const SiftTermMatcher *m)
{
	return m->leaf->kind == SQ_FUZZY;
}

/* A term that starts with a dead prefix of the leaf: the next term the leaf can match is above every term with it (*nextlen 0: none) */
bool
sift_matcher_skip(SiftTermMatcher *m, const char *term, int len, const char **next, int *nextlen)
{
	int			skip = m->field ? 1 : 0,
				dead;

	if (len <= skip || (m->field && *term != m->field) || SIFT_SYNTHETIC_TERM(term + skip))
		return false;
	dead = sift_query_leaf_dead_prefix(m->leaf, term + skip, len - skip);
	if (dead == 0)
		return false;
	*nextlen = dead + skip;
	*next = successor_into(term, nextlen, m->skip);
	if (*next == NULL)
		*nextlen = 0;
	return true;
}

bool
sift_matcher_match(const SiftTermMatcher *m, const char *term, int len)
{
	/* prefix terms are not words: no expansion reaches them */
	if (m->field)
	{
		if (len < 2 || *term != m->field)
			return false;
		term++, len--;
	}
	return !SIFT_SYNTHETIC_TERM(term) && sift_query_leaf_match(m->leaf, term, len);
}

uint64
sift_dict_fst_bytes(const SiftDict *d)
{
	return d->fst_len > 0 ? sizeof(SiftFstHeader) + d->fst_len : 0;
}

typedef struct FstScanCtx
{
	SiftDict   *d;
	SiftTermMatcher *m;
	SiftDictVisit fn;
	void	   *arg;
	DictBlock	buf;
} FstScanCtx;

static bool
fst_visit_block(void *arg, uint64 block_id)
{
	FstScanCtx *ctx = arg;
	SiftDict   *d = ctx->d;
	SiftDictIdx64 e;
	BlockIter	it;
	SiftTermInfo info;

	if (block_id >= d->nblocks)
		return true;
	e = read_idx(d, block_id);
	block_begin(d, e.block_off, e.slot_base, &ctx->buf, CurrentMemoryContext, &it);
#ifdef SIFT_TESTING
	sift_dict_scan_blocks++;
#endif
	sift_sr_unlock(d->sr);
	CHECK_FOR_INTERRUPTS();
	while (block_next_slots(&it, &info))
	{
		if (!sift_matcher_match(ctx->m, it.term, it.len))
			continue;
		entry_stats(&it, &info, true);
		if (!ctx->fn(ctx->arg, it.term, it.len, &info))
			return false;
	}
	return true;
}

static bool
matcher_skip_cb(void *arg, const char *term, int len, const char **next, int *nextlen)
{
	return sift_matcher_skip((SiftTermMatcher *) arg, term, len, next, nextlen);
}

typedef struct FallbackCtx
{
	SiftTermMatcher *m;
	SiftDictVisit fn;
	void	   *arg;
} FallbackCtx;

static bool
fallback_skip(void *arg, const char *term, int len, const char **next, int *nextlen)
{
	return matcher_skip_cb(((FallbackCtx *) arg)->m, term, len, next, nextlen);
}

static bool
fallback_visit(void *arg, const char *term, int len, const SiftTermInfo *info)
{
	FallbackCtx *fc = arg;

	return fc->fn(fc->arg, term, len, info);
}

void
sift_dict_scan_matcher(SiftDict *d, SiftTermMatcher *m, SiftDictVisit fn, void *arg)
{
	if (d->fst_len > 0 && d->nblocks > 0)
	{
		if (d->fst == NULL)
			d->fst = sift_fst_open_stream(d->sr, d->fst_off, d->fst_len, d->mcxt);
		{
			FstScanCtx	ctx = {.d = d, .m = m, .fn = fn, .arg = arg};
			bool		handled = sift_fst_scan_blocks(d->fst, m->leaf, m->field, fst_visit_block, &ctx);

			if (ctx.buf.data)
				pfree(ctx.buf.data);
			if (handled)
			{
#ifdef SIFT_TESTING
				sift_dict_fst_queries++;
#endif
				return;
			}
		}
	}
	{
		const char *lo,
				   *hi;
		int			lolen,
					hilen;
		FallbackCtx fc = {.m = m, .fn = fn, .arg = arg};

		sift_matcher_bounds(m, &lo, &lolen, &hi, &hilen);
		sift_dict_scan_skipping(d, lo, lolen, hi, hilen, sift_matcher_skips(m) ? fallback_skip : NULL, fallback_visit, &fc);
	}
}
