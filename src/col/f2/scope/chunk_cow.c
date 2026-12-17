#include "postgres.h"
#include "core/bounds.h"

#include "access/transam.h"
#include "port/pg_crc32c.h"

#include "col/codec/codec.h"
#include "col/f2/derived/derived.h"
#include "col/f2/scope/chunk_cow.h"
#include "core/span.h"
#include "core/page_io.h"
#include "core/maint/sched.h"

#define SIFT_SCOPE_COW_VERSION 2

uint64
sift_scope_cow_size(uint32 n)
{
	return offsetof(ScopeCowDir, spans) + (uint64) n * sizeof(ScopeCowSpan);
}

void *
sift_scope_cow_encode(const ScopeCowDir *dir, uint64 *len)
{
	const Size	hdr = sift_scope_cow_size(0);
	const Size	raw = sift_scope_cow_size(dir->n) - hdr;
	const Size	bound = sift_colz_bound(SIFT_CC_ALG_ZSTD, raw);
	const Size	cap = bound <= MaxAllocSize - hdr ? bound : 0;
	char	   *bytes = palloc(hdr + Max(raw, cap));
	Size		n = cap > 0 ? sift_colz_compress(SIFT_CC_ALG_ZSTD, SIFT_SCOPE_PACK_LEVEL,
											  (const char *) dir->spans, raw, bytes + hdr, cap) : 0;

	memcpy(bytes, dir, hdr);
	if (n == 0 || n >= raw)
	{
		memcpy(bytes + hdr, dir->spans, raw);
		n = raw;
	}
	*len = hdr + n;
	return bytes;
}

const ScopeCowDir *
sift_scope_cow_open(Relation rel, const SiftPart *root, const SiftSecDirEntry *data)
{
	const SiftSecDirEntry *sec = sift_part_section(root, SEC_SCOPE_COW_DIR);
	ScopeCowDir *dir;
	uint64		bytes,
				end = 0,
				nlocal;

	if (sec == NULL)
		return NULL;
	if (sec->len < sift_scope_cow_size(0) || sec->len > MaxAllocSize || data == NULL)
		SIFT_SEG_CORRUPT(rel, root->hdr.part_gen, "Invalid scope chunk directory size.");
	dir = (ScopeCowDir *) sift_part_read_section(rel, root, SEC_SCOPE_COW_DIR, &bytes);
	if (dir->version != SIFT_SCOPE_COW_VERSION || sec->len > sift_scope_cow_size(dir->n) ||
		sift_scope_cow_size(dir->n) > MaxAllocSize)
		SIFT_SEG_CORRUPT(rel, root->hdr.part_gen, "Invalid scope chunk directory.");
	else if (sec->len < sift_scope_cow_size(dir->n))
	{
		ScopeCowDir *packed = dir;
		const uint64 hdr = sift_scope_cow_size(0);
		const uint64 size = sift_scope_cow_size(dir->n);

		if (!sift_colz_available(SIFT_CC_ALG_ZSTD))
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
							errmsg("sift index \"%s\" has a scope chunk directory compressed with Zstandard", RelationGetRelationName(rel)),
							errhint("Install the Zstandard library and rebuild pg_sift without SIFT_NO_ZSTD.")));
		dir = palloc(size);
		memcpy(dir, packed, hdr);
		if (!sift_colz_decompress(SIFT_CC_ALG_ZSTD, (const char *) packed->spans, sec->len - hdr,
								  (char *) dir->spans, size - hdr))
			SIFT_SEG_CORRUPT(rel, root->hdr.part_gen, "Invalid compressed scope chunk directory.");
		pfree(packed);
	}
	nlocal = dir->len;
	for (uint32 i = 0; i < dir->n; i++)
	{
		const ScopeCowSpan *s = &dir->spans[i];

		if (s->off < end || s->len == 0 || !sift_range_within(s->off, s->len, dir->len) ||
			s->part_gen == 0 || s->part_gen == root->hdr.part_gen || s->header_blk == root->header_blk ||
			s->part_slot > i || dir->spans[s->part_slot].part_gen != s->part_gen ||
			dir->spans[s->part_slot].header_blk != s->header_blk || dir->spans[s->part_slot].tag != s->tag ||
			dir->spans[s->part_slot].part_len != s->part_len ||
			!BlockNumberIsValid(s->header_blk) || (s->tag < SEC_SCOPE_COW_CHUNK || s->tag > SEC_SCOPE_COW_MM))
			SIFT_SEG_CORRUPT(rel, root->hdr.part_gen, "Invalid scope chunk reference.");
		end = s->off + s->len;
		nlocal -= s->len;
	}
	if (nlocal != data->len)
		SIFT_SEG_CORRUPT(rel, root->hdr.part_gen, "Scope chunk directory does not match the root stream.");
	return dir;
}

static const SiftSecDirEntry *
payload_section(Relation rel, const SiftPart *part, const ScopeCowSpan *span)
{
	const SiftSecDirEntry *sec = sift_part_section(part, span->tag);
	const uint64 len = span->part_len > 0 ? span->part_len : span->len;

	if (sec == NULL || sec->len != len || !sift_range_within(span->part_off, span->len, len))
		SIFT_SEG_CORRUPT(rel, span->part_gen, "Invalid scope chunk payload.");
	return sec;
}

static SiftPart *
span_part(ScopeChunkReader *r, const ScopeCowSpan *s)
{
	SiftPart  **cached = &r->cow_parts[s->part_slot];

	if (*cached == NULL)
	{
		MemoryContext prev = MemoryContextSwitchTo(r->cx);

		*cached = sift_part_open(r->rel, s->header_blk, s->part_gen, 0);
		MemoryContextSwitchTo(prev);
	}
	return *cached;
}

static uint32
span_index(const ScopeCowDir *dir, uint64 off)
{
	const ScopeCowSpan *spans = dir->spans;
	uint32		lo = 0, hi = dir->n;

	sift_phase_visit(sift_resource_id(scope_refresh_incremental, span_index_visits, count));
	while (lo < hi)
	{
		const uint32 mid = lo + (hi - lo) / 2;

		if (spans[mid].off + spans[mid].len <= off)
			lo = mid + 1;
		else
			hi = mid;
	}
	return lo;
}

void
sift_scope_cow_key(const ScopeCowDir *dir, uint64 off, uint64 len, ScopeHotSubKey *key)
{
	const uint32 i = span_index(dir, off);

	if (i < dir->n && dir->spans[i].off == off && dir->spans[i].len == len)
	{
		key->chunk_gen = dir->spans[i].part_gen;
		key->stream_id = dir->spans[i].part_off;
	}
}

void
sift_scope_cow_read(ScopeChunkReader *r, uint64 off, uint64 len, void *dst)
{
	const ScopeCowDir *dir = r->cow;
	const ScopeCowSpan *spans = dir->spans;
	const uint32 lo = span_index(dir, off);
	uint64		external = lo > 0 ? r->cow_ends[lo - 1] : 0;
	char	   *to = dst;

	sift_phase_visit(sift_resource_id(scope_refresh_incremental, scope_cow_read_visits, count));
	if (!sift_range_within(off, len, dir->len))
		SIFT_SEG_CORRUPT(r->rel, r->part->hdr.part_gen, "Scope chunk read out of range.");
	for (uint32 i = lo; len > 0 && i < dir->n; i++)
	{
		const ScopeCowSpan *s = &spans[i];

		if (off < s->off)
		{
			const uint64 n = Min(len, s->off - off);

			sift_part_read_section_bytes(r->rel, r->part, r->sec, off - external, n, to);
			off += n, len -= n, to += n;
		}
		if (len > 0 && off < s->off + s->len)
		{
			const uint64 n = Min(len, s->off + s->len - off);
			SiftPart   *part = span_part(r, s);

			sift_part_read_section_bytes(r->rel, part, payload_section(r->rel, part, s), s->part_off + off - s->off, n, to);
			off += n, len -= n, to += n;
		}
		external = r->cow_ends[i];
	}
	if (len > 0)
		sift_part_read_section_bytes(r->rel, r->part, r->sec, off - external, len, to);
}

typedef struct CowInput
{
	const SiftScopeWrite *packed;
	uint64		off;
} CowInput;

static void
read_input(void *arg, uint64 off, uint64 len, char *dst)
{
	const CowInput *s = arg;

	s->packed->read(s->packed->arg, s->off + off, len, dst);
}

static uint32
span_crc(const CowInput *s, uint64 len)
{
	char		buf[BLCKSZ];
	pg_crc32c	crc;

	INIT_CRC32C(crc);
	for (uint64 off = 0; off < len;)
	{
		const uint64 n = Min(len - off, sizeof(buf));

		read_input((void *) s, off, n, buf);
		COMP_CRC32C(crc, buf, n);
		off += n;
	}
	FIN_CRC32C(crc);
	return crc;
}

static bool
same_payload(ScopeChunkReader *old, const ScopeCowSpan *s, const CowInput *src)
{
	Relation	rel = old->rel;
	SiftPart   *part = span_part(old, s);
	const SiftSecDirEntry *sec = payload_section(rel, part, s);
	char		a[BLCKSZ],
				b[BLCKSZ];

	for (uint64 off = 0; off < s->len;)
	{
		const uint64 n = Min(s->len - off, sizeof(a));

		sift_part_read_section_bytes(rel, part, sec, s->part_off + off, n, a);
		read_input((void *) src, off, n, b);
		if (memcmp(a, b, n) != 0)
			return false;
		off += n;
	}
	return true;
}

typedef struct CowBatchInput
{
	const SiftScopeWrite *packed;
	const ScopeCowDir *dir;
	const uint32 *idxs;
	uint32		n;
	uint32		cur;
	uint64		cur_off;
} CowBatchInput;

static void
read_batch(void *arg, uint64 off, uint64 len, char *dst)
{
	CowBatchInput *b = arg;

	if (off < b->cur_off)
	{
		b->cur = 0;
		b->cur_off = 0;
	}
	while (len > 0)
	{
		const ScopeCowSpan *s = &b->dir->spans[b->idxs[b->cur]];
		uint64		in_span,
					take;

		while (b->cur_off + s->len <= off)
		{
			b->cur_off += s->len;
			Assert(b->cur + 1 < b->n);
			s = &b->dir->spans[b->idxs[++b->cur]];
		}
		in_span = off - b->cur_off;
		take = Min(len, s->len - in_span);
		b->packed->read(b->packed->arg, s->off + in_span, take, dst);
		off += take;
		len -= take;
		dst += take;
	}
}

static SiftPartDesc
write_payload(Relation rel, SiftDerivedBuild *build, uint16 tag, uint64 len, CowBatchInput *src)
{
	SiftSecInput sec = {.tag = tag,.flags = SIFT_SEC_FLAG_REQUIRED,.len = len,.fill = read_batch,.fill_arg = src};
	SiftPartIn in = {.part_gen = sift_manifest_new_gen(rel, 1),.granule_rows = SIFT_GRANULE_ROWS,.sections = &sec,.nsections = 1,.inline_extent_cap = -1,
		.min_xid = sift_xid_to_fxid(FrozenTransactionId),.max_xid = sift_xid_to_fxid(FrozenTransactionId),.bulk_tail = true};
	SiftPartDesc d;

	if (MAXALIGN(len) <= SIFT_PAGE_PAYLOAD - MAXALIGN(sizeof(SiftPartHeaderData) + sizeof(SiftSecDirEntry)))
	{
		char	   *bytes = palloc(len);

		read_batch(src, 0, len, bytes);
		sec.data = bytes;
		sec.fill = NULL;
	}
	d = sift_part_write(rel, &in);
	sift_uncommitted_guard_track_part(&build->guard, &d, 0);
	sift_maint_objects(d.nbytes);
	if (sec.data != NULL)
		pfree((void *) sec.data);
	return d;
}

static void
copy_local(const SiftScopeWrite *packed, SiftScopeWrite *local, uint64 from, uint64 to)
{
	char		buf[BLCKSZ];

	while (from < to)
	{
		const uint64 n = Min(to - from, sizeof(buf));

		packed->read(packed->arg, from, n, buf);
		sift_scope_write(local, buf, n);
		from += n;
	}
}

#define SIFT_SCOPE_COW_TAGS (SEC_SCOPE_COW_MM - SEC_SCOPE_COW_CHUNK + 1)

static void
flush_batch(Relation rel, SiftDerivedBuild *build, const SiftScopeWrite *packed, ScopeCowDir *dir,
			uint16 tag, const uint32 *idxs, uint32 nb, uint64 len)
{
	CowBatchInput input = {.packed = packed,.dir = dir,.idxs = idxs,.n = nb};
	const SiftPartDesc d = write_payload(rel, build, tag, len, &input);
	uint64		part_off = 0;

	for (uint32 k = 0; k < nb; k++)
	{
		ScopeCowSpan *s = &dir->spans[idxs[k]];

		s->part_gen = d.part_gen;
		s->part_bytes = d.nbytes;
		s->header_blk = d.header_blk;
		s->part_off = (uint32) part_off;
		s->part_slot = idxs[0];
		s->part_len = len;
		part_off += s->len;
	}
}

static uint32
batch_slot(const ScopeCowSpan *s)
{
	if (s->part_gen != 0)
		return SIFT_SCOPE_COW_TAGS;
	Assert(s->tag >= SEC_SCOPE_COW_CHUNK && s->tag <= SEC_SCOPE_COW_MM);
	return s->tag - SEC_SCOPE_COW_CHUNK;
}

static bool
batch_full(uint64 pending, uint64 len)
{
	return pending > 0 && (pending >= SIFT_SCOPE_COW_TARGET_PACKED ||
						   len > SIFT_SCOPE_COW_TARGET_PACKED - pending);
}

static uint64
batch_cost(Relation rel, uint64 len)
{
	const uint32 room = SIFT_PAGE_PAYLOAD - MAXALIGN(sizeof(SiftPartHeaderData) + sizeof(SiftSecDirEntry));

	return sift_part_write_cost(rel, MAXALIGN(len) <= room ? 0 : SIFT_PAYLOAD_PAGES(len), room / sizeof(SiftExtent));
}

static uint32
cow_span_bucket(uint16 tag, uint64 len, uint32 crc, uint32 mask)
{
	uint64		h = ((uint64) tag << 32) | (uint64) crc;

	h ^= len * UINT64CONST(0x9e3779b97f4a7c15);
	h ^= h >> 30;
	h *= UINT64CONST(0xbf58476d1ce4e5b9);
	h ^= h >> 27;
	h *= UINT64CONST(0x94d049bb133111eb);
	h ^= h >> 31;
	return (uint32) h & mask;
}

static void
cow_prior_index_build(const ScopeCowDir *prior, uint32 **head_out, uint32 **next_out, uint32 *mask_out)
{
	uint32		nbuckets = 16;
	uint32	   *head;
	uint32	   *next;

	while (nbuckets < prior->n * 2 && nbuckets < (1U << 24))
		nbuckets <<= 1;
	head = palloc_array(uint32, nbuckets);
	memset(head, 0xFF, (Size) nbuckets * sizeof(uint32));
	next = palloc_array(uint32, prior->n);
	for (uint32 p = prior->n; p > 0; p--)
	{
		const uint32 idx = p - 1;
		const ScopeCowSpan *prev = &prior->spans[idx];
		const uint32 b = cow_span_bucket(prev->tag, prev->len, prev->crc, nbuckets - 1);

		next[idx] = head[b];
		head[b] = idx;
	}
	*head_out = head;
	*next_out = next;
	*mask_out = nbuckets - 1;
}

ScopeCowDir *
sift_scope_cow_plan(Relation rel, const SiftScopeWrite *packed, ScopeChunkReader *old,
					const ScopeCowSpan *spans, int nspans, SiftScopeWrite *local, uint64 *cost)
{
	const ScopeCowDir *prior = old != NULL ? old->cow : NULL;
	uint32	   *head = NULL;
	uint32	   *next = NULL;
	uint32		mask = 0;
	uint32	   *slots = prior != NULL && prior->n > 0 ? palloc0_array(uint32, prior->n) : NULL;
	ScopeCowDir *dir = palloc0(sift_scope_cow_size(nspans));
	uint64		at = 0;

	if (nspans > 0 && prior != NULL && prior->n > 0)
		cow_prior_index_build(prior, &head, &next, &mask);
	dir->len = packed->len;
	dir->n = nspans;
	dir->version = SIFT_SCOPE_COW_VERSION;
	for (int i = 0; i < nspans; i++)
	{
		ScopeCowSpan *s = &dir->spans[i];
		CowInput input = {packed, spans[i].off};

		CHECK_FOR_INTERRUPTS();
		*s = spans[i];
		Assert(s->off >= at);
		copy_local(packed, local, at, s->off);
		at = s->off + s->len;
		s->crc = span_crc(&input, s->len);
		if (head != NULL)
		{
			const uint32 b = cow_span_bucket(s->tag, s->len, s->crc, mask);

			for (uint32 *link = &head[b]; *link != UINT32_MAX;)
			{
				const uint32 p = *link;
				const ScopeCowSpan *prev = &prior->spans[p];

				if (prev->tag == s->tag && prev->len == s->len && prev->crc == s->crc &&
					same_payload(old, prev, &input))
				{
					s->part_gen = prev->part_gen;
					s->part_bytes = prev->part_bytes;
					s->header_blk = prev->header_blk;
					s->part_off = prev->part_off;
					s->part_len = prev->part_len;
					if (slots[prev->part_slot] == 0)
						slots[prev->part_slot] = i + 1;
					s->part_slot = slots[prev->part_slot] - 1;
					*link = next[p];
					break;
				}
				link = &next[p];
			}
		}
	}
	copy_local(packed, local, at, packed->len);
	/* Repack reused spans from any prior part that has fallen below 25% live so tiny spans cannot pin large dead parts. */
	if (prior != NULL && prior->n > 0 && dir->n > 0)
	{
		uint64	   *reused = palloc0_array(uint64, dir->n);

		for (uint32 i = 0; i < dir->n; i++)
		{
			const ScopeCowSpan *s = &dir->spans[i];

			if (s->part_gen != 0)
				reused[s->part_slot] += s->len;
		}
		for (uint32 i = 0; i < dir->n; i++)
		{
			ScopeCowSpan *s = &dir->spans[i];

			if (s->part_gen != 0)
			{
				const uint64 part_len = s->part_len > 0 ? s->part_len : s->len;

				if (reused[s->part_slot] < part_len / 4)
				{
					s->part_gen = 0;
					s->part_bytes = 0;
					s->header_blk = 0;
					s->part_off = 0;
					s->part_len = 0;
					s->part_slot = 0;
				}
			}
		}
		pfree(reused);
	}
	{
		uint64		pending[SIFT_SCOPE_COW_TAGS] = {0};

		for (uint32 i = 0; i < dir->n; i++)
		{
			const ScopeCowSpan *s = &dir->spans[i];
			const uint32 t = batch_slot(s);

			if (t == SIFT_SCOPE_COW_TAGS)
				continue;
			if (batch_full(pending[t], s->len))
			{
				*cost += batch_cost(rel, pending[t]);
				pending[t] = 0;
			}
			pending[t] += s->len;
		}
		for (uint32 t = 0; t < SIFT_SCOPE_COW_TAGS; t++)
			if (pending[t] > 0)
				*cost += batch_cost(rel, pending[t]);
	}
	if (head != NULL)
	{
		pfree(head);
		pfree(next);
	}
	if (slots != NULL)
		pfree(slots);
	return dir;
}

void
sift_scope_cow_write(Relation rel, SiftDerivedBuild *build, const SiftScopeWrite *packed, ScopeCowDir *dir)
{
	uint32	   *idxs[SIFT_SCOPE_COW_TAGS];
	uint32		nb[SIFT_SCOPE_COW_TAGS] = {0};
	uint64		len[SIFT_SCOPE_COW_TAGS] = {0};

	if (dir->n == 0)
		return;
	for (uint32 t = 0; t < SIFT_SCOPE_COW_TAGS; t++)
		idxs[t] = palloc_array(uint32, dir->n);
	for (uint32 i = 0; i < dir->n; i++)
	{
		const ScopeCowSpan *s = &dir->spans[i];
		const uint32 t = batch_slot(s);

		if (t == SIFT_SCOPE_COW_TAGS)
			continue;
		if (batch_full(len[t], s->len))
		{
			flush_batch(rel, build, packed, dir, s->tag, idxs[t], nb[t], len[t]);
			nb[t] = 0;
			len[t] = 0;
		}
		idxs[t][nb[t]++] = i;
		len[t] += s->len;
	}
	for (uint32 t = 0; t < SIFT_SCOPE_COW_TAGS; t++)
	{
		if (nb[t] > 0)
			flush_batch(rel, build, packed, dir, (uint16) (SEC_SCOPE_COW_CHUNK + t), idxs[t], nb[t], len[t]);
		pfree(idxs[t]);
	}
}

static int
link_compare(const void *a, const void *b)
{
	const uint64 x = ((const ScopeCowSpan *) a)->part_gen;
	const uint64 y = ((const ScopeCowSpan *) b)->part_gen;

	return (x > y) - (x < y);
}

void
sift_scope_cow_link(Relation rel, const SiftPartDesc *root, const SiftPartDesc *staging, SiftDerivedBuild *build)
{
	SiftPart   *p1 = sift_part_open_desc(rel, root, 0);
	ScopeCowDir *d1 = (ScopeCowDir *) sift_scope_cow_open(rel, p1, sift_part_section(p1, SEC_SCOPE_HDR));
	SiftPart   *p2 = staging != NULL ? sift_part_open_desc(rel, staging, 0) : NULL;
	ScopeCowDir *d2 = p2 != NULL ? (ScopeCowDir *) sift_scope_cow_open(rel, p2, sift_part_section(p2, SEC_SCOPE_HDR)) : NULL;
	const uint32 n1 = d1 != NULL ? d1->n : 0;
	const uint32 n2 = d2 != NULL ? d2->n : 0;
	uint32		i1 = 0,
				i2 = 0;
	uint64		last_gen = 0;

	if (n1 > 1)
		qsort(d1->spans, n1, sizeof(*d1->spans), link_compare);
	if (n2 > 1)
		qsort(d2->spans, n2, sizeof(*d2->spans), link_compare);
	while (i1 < n1 || i2 < n2)
	{
		const ScopeCowSpan *s;

		if (i2 >= n2 || (i1 < n1 && d1->spans[i1].part_gen <= d2->spans[i2].part_gen))
			s = &d1->spans[i1++];
		else
			s = &d2->spans[i2++];
		if (s->part_gen == last_gen)
			continue;
		last_gen = s->part_gen;
		const FullTransactionId frozen = sift_xid_to_fxid(FrozenTransactionId);
		SiftDerivedRecord record = {.link = {.src_gen = s->part_gen + 1,.derived_gen = s->part_gen},
			.part = {.part_gen = s->part_gen,.header_blk = s->header_blk,.nbytes = s->part_bytes,
				.dv_blk = InvalidBlockNumber,.col_delta_blk = InvalidBlockNumber,.min_xid = frozen,.max_xid = frozen}};

		sift_derived_append(build, &record);
	}
}
