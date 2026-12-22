#include "postgres.h"
#include "core/bounds.h"

#include "access/transam.h"
#include "port/pg_crc32c.h"

#include "col/codec/codec.h"
#include "col/f2/derived/derived.h"
#include "col/f2/scope/build_int.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/scope/delta_journal.h"
#include "core/span.h"
#include "core/page_io.h"
#include "core/maint/pace.h"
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
		if (!r->verify && (*cached)->read_page == NULL && r->cow_read_page != NULL)
			sift_part_set_read_page(*cached, r->cow_read_page, 15);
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

bool
sift_scope_cow_has_range(const ScopeCowDir *dir, uint64 off, uint64 len, uint16 tag)
{
	uint64		pos = off;
	uint32		i;

	if (dir == NULL || dir->n == 0 || len == 0 || !sift_range_within(off, len, dir->len))
		return false;
	i = span_index(dir, off);
	while (pos < off + len && i < dir->n)
	{
		const ScopeCowSpan *s = &dir->spans[i++];

		if (s->off != pos || s->len == 0 || s->len > off + len - pos || s->tag != tag || s->part_gen == 0)
			return false;
		pos += s->len;
	}
	return pos == off + len;
}

bool
sift_scope_cow_copy_spans(const ScopeCowDir *prior, uint64 old_off, uint64 len, uint16 tag, uint64 new_off,
						  ScopeCowSpan **spans, uint64 **span_borrowed, uint32 *nspans, uint32 *cap,
						  uint64 *borrowed_total, MemoryContext mcxt)
{
	uint64		pos = old_off;
	uint32		i;

	if (!sift_scope_cow_has_range(prior, old_off, len, tag))
		return false;
	i = span_index(prior, old_off);
	while (pos < old_off + len)
	{
		ScopeCowSpan s = prior->spans[i++];

		if (*nspans == *cap)
		{
			const uint32 ncap = sift_alloc_grow(*cap * sizeof(**spans), (*nspans + 1) * sizeof(**spans),
												"scope chunk directory") / sizeof(**spans);

			*spans = *spans == NULL ? MemoryContextAlloc(mcxt, ncap * sizeof(**spans)) : repalloc_array(*spans, ScopeCowSpan, ncap);
			*span_borrowed = *span_borrowed == NULL ? MemoryContextAlloc(mcxt, ncap * sizeof(**span_borrowed)) :
				repalloc_array(*span_borrowed, uint64, ncap);
			*cap = ncap;
		}
		s.off = new_off + (s.off - old_off);
		*borrowed_total += s.len;
		(*spans)[*nspans] = s;
		(*span_borrowed)[*nspans] = *borrowed_total;
		(*nspans)++;
		pos += s.len;
	}
	return true;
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
	Relation	rel;
	const ScopeCowDir *src_dir;
	SiftPart  **parts;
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
		const ScopeCowSpan *s = &b->src_dir->spans[b->idxs[b->cur]];
		uint64		in_span,
					take;

		while (b->cur_off + s->len <= off)
		{
			b->cur_off += s->len;
			Assert(b->cur + 1 < b->n);
			s = &b->src_dir->spans[b->idxs[++b->cur]];
		}
		in_span = off - b->cur_off;
		take = Min(len, s->len - in_span);
		if (s->part_gen == 0)
			b->packed->read(b->packed->arg, s->off + in_span, take, dst);
		else
		{
			SiftPart   *part = b->parts[s->part_slot];

			if (part == NULL)
			{
				part = sift_part_open(b->rel, s->header_blk, s->part_gen, 0);
				b->parts[s->part_slot] = part;
			}
			sift_part_read_section_bytes(b->rel, part, payload_section(b->rel, part, s), s->part_off + in_span, take, dst);
		}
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
#ifdef SIFT_TESTING
	sift_f2_scope_chunk_stats.cow_bytes_written += (int64) d.nbytes;
#endif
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
flush_batch(Relation rel, SiftDerivedBuild *build, const SiftScopeWrite *packed,
			const ScopeCowDir *src_dir, SiftPart **parts, ScopeCowDir *dir,
			uint16 tag, const uint32 *idxs, uint32 nb, uint64 len)
{
	CowBatchInput input = {.packed = packed,.rel = rel,.src_dir = src_dir,.parts = parts,.idxs = idxs,.n = nb};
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

/* Aggregate live and dead bytes across distinct referenced COW backing parts */
static void
cow_dir_dead_bytes(const ScopeCowDir *dir, uint64 *live, uint64 *total_len, uint64 *dead_len)
{
	uint64	   *part_len = palloc0_array(uint64, dir->n);
	uint64		total = 0;
	uint64		live_sum = 0;

	for (uint32 i = 0; i < dir->n; i++)
	{
		const ScopeCowSpan *s = &dir->spans[i];

		if (s->part_gen != 0)
		{
			const uint64 plen = s->part_len > 0 ? s->part_len : s->len;

			live[s->part_slot] += s->len;
			if (part_len[s->part_slot] == 0)
			{
				part_len[s->part_slot] = plen;
				total += plen;
			}
			live_sum += s->len;
		}
	}
	pfree(part_len);
	*total_len = total;
	*dead_len = total > live_sum ? total - live_sum : 0;
}

/*
 * Spans to write: the new ones, every live span of a backing part below half
 * live utilization, and (when post-write index-wide dead bytes would reach
 * SIFT_SCOPE_COW_DEAD_PCT) every live span of any backing part with dead bytes.
 * Sparse parts already selected for repack contribute only their live bytes to
 * the post-write total so they do not spuriously trigger index-wide coalescing
 * of healthy backing parts.
 */
static bool
cow_dir_select(const ScopeCowDir *dir, bool *write)
{
	uint64	   *live = palloc0_array(uint64, dir->n);
	uint64	   *part_len = palloc0_array(uint64, dir->n);
	uint64		total_len = 0;
	uint64		dead_len = 0;
	bool		index_bloated;
	bool		sparse = false;

	for (uint32 i = 0; i < dir->n; i++)
	{
		const ScopeCowSpan *s = &dir->spans[i];

		if (s->part_gen != 0)
		{
			live[s->part_slot] += s->len;
			if (part_len[s->part_slot] == 0)
				part_len[s->part_slot] = s->part_len > 0 ? s->part_len : s->len;
		}
		else
			total_len += s->len;
	}
	for (uint32 i = 0; i < dir->n; i++)
	{
		if (part_len[i] == 0)
			continue;
		if (live[i] < part_len[i] / SIFT_SCOPE_COW_PART_LIVE_DENOM)
			total_len += live[i];
		else
		{
			total_len += part_len[i];
			if (part_len[i] > live[i])
				dead_len += part_len[i] - live[i];
		}
	}
	index_bloated = total_len > 0 && dead_len * 100 >= total_len * SIFT_SCOPE_COW_DEAD_PCT;
	for (uint32 i = 0; i < dir->n; i++)
	{
		const ScopeCowSpan *s = &dir->spans[i];
		const uint64 plen = s->part_len > 0 ? s->part_len : s->len;
		const bool	moved = s->part_gen != 0 &&
			(live[s->part_slot] < plen / SIFT_SCOPE_COW_PART_LIVE_DENOM ||
			 (index_bloated && live[s->part_slot] < plen));

		Assert(s->tag >= SEC_SCOPE_COW_CHUNK && s->tag <= SEC_SCOPE_COW_MM);
		sparse |= moved;
		if (write != NULL)
			write[i] = moved || s->part_gen == 0;
	}
	pfree(part_len);
	pfree(live);
	return sparse;
}

typedef void (*CowBatchFn) (void *arg, uint16 tag, const uint32 *idxs, uint32 n, uint64 len);

/* Groups the spans to write into batches of one tag in directory order, each up to the packing target */
static void
cow_dir_batches(const ScopeCowDir *dir, const bool *write, CowBatchFn fn, void *arg)
{
	uint32	   *idxs[SIFT_SCOPE_COW_TAGS];
	uint32		nb[SIFT_SCOPE_COW_TAGS] = {0};
	uint64		len[SIFT_SCOPE_COW_TAGS] = {0};

	for (uint32 t = 0; t < SIFT_SCOPE_COW_TAGS; t++)
		idxs[t] = palloc_array(uint32, Max(dir->n, 1));
	for (uint32 i = 0; i < dir->n; i++)
	{
		const ScopeCowSpan *s = &dir->spans[i];
		const uint32 t = s->tag - SEC_SCOPE_COW_CHUNK;

		if (!write[i])
			continue;
		if (batch_full(len[t], s->len))
		{
			fn(arg, s->tag, idxs[t], nb[t], len[t]);
			nb[t] = 0;
			len[t] = 0;
		}
		idxs[t][nb[t]++] = i;
		len[t] += s->len;
	}
	for (uint32 t = 0; t < SIFT_SCOPE_COW_TAGS; t++)
	{
		if (nb[t] > 0)
			fn(arg, (uint16) (SEC_SCOPE_COW_CHUNK + t), idxs[t], nb[t], len[t]);
		pfree(idxs[t]);
	}
}

typedef struct CowCost
{
	Relation	rel;
	uint64		cost;
} CowCost;

static void
add_batch_cost(void *arg, uint16 tag, const uint32 *idxs, uint32 n, uint64 len)
{
	CowCost    *c = arg;

	c->cost += batch_cost(c->rel, len);
}

static uint64
cow_dir_write_cost(Relation rel, const ScopeCowDir *dir, const bool *write)
{
	CowCost		c = {.rel = rel};

	cow_dir_batches(dir, write, add_batch_cost, &c);
	return c.cost;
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

	bool		need_prior_index = false;

	if (nspans > 0 && prior != NULL && prior->n > 0)
	{
		for (int i = 0; i < nspans; i++)
			if (spans[i].part_gen == 0)
			{
				need_prior_index = true;
				break;
			}
		if (need_prior_index)
			cow_prior_index_build(prior, &head, &next, &mask);
	}
	dir->len = packed->len;
	dir->n = nspans;
	dir->version = SIFT_SCOPE_COW_VERSION;
	for (int i = 0; i < nspans; i++)
	{
		ScopeCowSpan *s = &dir->spans[i];

		CHECK_FOR_INTERRUPTS();
		*s = spans[i];
		Assert(s->off >= at);
		copy_local(packed, local, at, s->off);
		at = s->off + s->len;
		if (s->part_gen != 0)
		{
			const uint32 prev_slot = s->part_slot;

			Assert(slots != NULL && prev_slot < prior->n);
			if (slots[prev_slot] == 0)
				slots[prev_slot] = i + 1;
			s->part_slot = slots[prev_slot] - 1;
#ifdef SIFT_TESTING
			sift_f2_scope_chunk_stats.cow_spans_reused_early++;
#endif
			continue;
		}
		{
			CowInput	input = {packed, spans[i].off};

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
#ifdef SIFT_TESTING
						sift_f2_scope_chunk_stats.cow_spans_deduped_late++;
#endif
						break;
					}
					link = &next[p];
				}
			}
		}
	}
	copy_local(packed, local, at, packed->len);
	{
		bool	   *write = palloc_array(bool, Max(dir->n, 1));

		(void) cow_dir_select(dir, write);
		*cost += cow_dir_write_cost(rel, dir, write);
		pfree(write);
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

typedef struct CowFlush
{
	Relation	rel;
	SiftDerivedBuild *build;
	const SiftScopeWrite *packed;
	const ScopeCowDir *src_dir;
	SiftPart  **parts;
	ScopeCowDir *dir;
} CowFlush;

static void
flush_batch_of(void *arg, uint16 tag, const uint32 *idxs, uint32 n, uint64 len)
{
	CowFlush   *f = arg;

	flush_batch(f->rel, f->build, f->packed, f->src_dir, f->parts, f->dir, tag, idxs, n, len);
}

static void
write_batches(Relation rel, SiftDerivedBuild *build, const SiftScopeWrite *packed, const ScopeCowDir *src_dir,
			  ScopeCowDir *dir, const bool *write)
{
	CowFlush	f = {.rel = rel,.build = build,.packed = packed,.src_dir = src_dir,.dir = dir};

	if (dir->n == 0)
		return;
	f.parts = palloc0_array(SiftPart *, dir->n);
	cow_dir_batches(src_dir, write, flush_batch_of, &f);
	pfree(f.parts);
}

void
sift_scope_cow_write(Relation rel, SiftDerivedBuild *build, const SiftScopeWrite *packed, ScopeCowDir *dir)
{
	bool	   *write = palloc_array(bool, Max(dir->n, 1));

	(void) cow_dir_select(dir, write);
	write_batches(rel, build, packed, dir, dir, write);
	pfree(write);
}

typedef struct OldHdrSrc
{
	Relation	rel;
	const SiftPart *part;
	const SiftSecDirEntry *sec;
} OldHdrSrc;

static void
fill_old_hdr(void *arg, uint64 off, uint64 len, char *dst)
{
	const OldHdrSrc *src = arg;

	sift_part_read_section_bytes(src->rel, src->part, src->sec, off, len, dst);
}

bool
sift_scope_cow_needs_repack(Relation rel, const SiftPartDesc *root)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope cow repack check");
	MemoryContext prev = MemoryContextSwitchTo(cx);
	SiftPart   *part = sift_part_open_desc(rel, root, 0);
	const ScopeCowDir *dir = sift_scope_cow_open(rel, part, sift_part_section(part, SEC_SCOPE_HDR));
	bool		need = dir != NULL && dir->n > 0 && cow_dir_select(dir, NULL);

	MemoryContextSwitchTo(prev);
	MemoryContextDelete(cx);
	return need;
}

void
sift_scope_cow_dead_bytes(Relation rel, const SiftPartDesc *root, uint64 *dead_bytes, uint64 *total_bytes)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope cow dead bytes");
	MemoryContext prev = MemoryContextSwitchTo(cx);
	SiftPart   *part = sift_part_open_desc(rel, root, 0);
	const ScopeCowDir *dir = sift_scope_cow_open(rel, part, sift_part_section(part, SEC_SCOPE_HDR));
	uint64		dead = 0;
	uint64		total = 0;

	if (dir != NULL && dir->n > 0)
	{
		uint64	   *live = palloc0_array(uint64, dir->n);

		cow_dir_dead_bytes(dir, live, &total, &dead);
		pfree(live);
	}
	MemoryContextSwitchTo(prev);
	MemoryContextDelete(cx);
	*dead_bytes = dead;
	*total_bytes = total;
}

bool
sift_scope_cow_repack(Relation rel, SiftDerivedBuild *build, SiftPartDesc *root,
					  uint64 publication_cost, uint64 started)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope cow repack");
	MemoryContext prev = MemoryContextSwitchTo(cx);
	SiftPart   *old_part = sift_part_open_desc(rel, root, 0);
	const SiftSecDirEntry *hdr_sec = sift_part_section(old_part, SEC_SCOPE_HDR);
	const ScopeCowDir *old_dir = sift_scope_cow_open(rel, old_part, hdr_sec);
	bool	   *repack;
	uint64		cost = publication_cost;
	ScopeCowDir *dir;
	OldHdrSrc	hdr_src = {.rel = rel, .part = old_part, .sec = hdr_sec};
	SiftSecInput sections[2] = {
		{.tag = SEC_SCOPE_HDR, .flags = SIFT_SEC_FLAG_REQUIRED, .len = hdr_sec != NULL ? hdr_sec->len : 0,
		 .fill = fill_old_hdr, .fill_arg = &hdr_src},
		{.tag = SEC_SCOPE_COW_DIR, .flags = SIFT_SEC_FLAG_REQUIRED}
	};
	uint64		dir_size,
				pages;
	const uint32 ninline = (SIFT_PAGE_PAYLOAD - sizeof(SiftPartHeaderData) - sizeof(sections)) / sizeof(SiftExtent);

	if (old_dir == NULL || old_dir->n == 0 || hdr_sec == NULL)
	{
		MemoryContextSwitchTo(prev);
		MemoryContextDelete(cx);
		return true;
	}
	repack = palloc0_array(bool, old_dir->n);
	if (!cow_dir_select(old_dir, repack))
	{
		MemoryContextSwitchTo(prev);
		MemoryContextDelete(cx);
		return true;
	}
	cost += cow_dir_write_cost(rel, old_dir, repack);
	dir_size = sift_scope_cow_size(old_dir->n);
	pages = SIFT_PAYLOAD_PAGES(hdr_sec->len + MAXALIGN(dir_size));
	cost += sift_part_write_cost(rel, pages, ninline);
	if (!sift_maint_step_can_write_since(sift_f2_step_budget(), cost, true, started))
	{
		MemoryContextSwitchTo(prev);
		MemoryContextDelete(cx);
		return false;
	}
	dir = palloc(dir_size);
	memcpy(dir, old_dir, dir_size);
	write_batches(rel, build, NULL, old_dir, dir, repack);
	sections[1].data = sift_scope_cow_encode(dir, &sections[1].len);
	(void) sift_f2s_write_sections(rel, 0, sections, lengthof(sections), sift_manifest_new_gen(rel, 1),
								   (uint32) old_part->hdr.nrows, root);
	MemoryContextSwitchTo(prev);
	MemoryContextDelete(cx);
	return true;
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
	ScopeDeltaJournalHdr dj;

	if (sift_scope_dj_read_hdr(rel, p1, &dj))
	{
		const FullTransactionId frozen = sift_xid_to_fxid(FrozenTransactionId);
		SiftDerivedRecord base_rec = {.link = {.src_gen = dj.base_part_gen + 1, .derived_gen = dj.base_part_gen},
			.part = {.part_gen = dj.base_part_gen, .header_blk = dj.base_header_blk, .nbytes = dj.base_nbytes,
				.flags = SIFT_PART_FLAG_SCOPE,
				.dv_blk = InvalidBlockNumber, .col_delta_blk = InvalidBlockNumber, .min_xid = frozen, .max_xid = frozen}};

		sift_derived_append(build, &base_rec);
		p1 = sift_part_open(rel, dj.base_header_blk, dj.base_part_gen, 0);
	}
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
