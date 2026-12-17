#include "postgres.h"

#include "col/f2/cube/int.h"
#include "col/f2/cube/wire.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/scope/chunk_tree.h"
#include "core/cmp.h"
#include "core/memtrack.h"

#define EM_MEMBER_RANGE 64
#define EM_ENTRY_WINDOW (SIFT_SCOPE_CHUNK_BYTES / sizeof(SiftScopeEntityMonthEntry))

typedef struct EmPack
{
	const SiftScopeSection *raw;
	ScopeChunkReader *old_ctree;
	SiftScopeWrite *out;
	uint64		em_start;
	uint64		packed_start;
	uint64		old_cubes_off;
	uint32		old_ent_lo;
	uint32		old_ent_hi;
	uint16		tag;
	ScopeEmSpan *spans;
	uint32		n;
	Size		cap;
} EmPack;

static void
push_span(EmPack *p, ScopeEmSpan s)
{
	if (p->n * sizeof(*p->spans) == p->cap)
	{
		const Size	cap = sift_alloc_grow(p->cap, (p->n + 1) * sizeof(*p->spans), "entity-month chunk directory");

		p->spans = p->spans != NULL ? repalloc(p->spans, cap) : palloc(cap);
		p->cap = cap;
	}
	p->spans[p->n++] = s;
}

static const ScopeEmSpan *
old_span_at(const ScopeChunkReader *old, uint64 old_raw_off, uint32 raw_len, bool want_entries)
{
	uint32		lo = 0,
				hi;

	if (old == NULL || old->nem_spans == 0)
		return NULL;
	hi = old->nem_spans;
	SIFT_BISECT(uint32, mid, lo, hi, old->em_spans[mid].raw_off < old_raw_off);
	if (lo < old->nem_spans && old->em_spans[lo].raw_off == old_raw_off &&
		old->em_spans[lo].raw_len == raw_len && (old->em_spans[lo].entries != 0) == want_entries)
		return &old->em_spans[lo];
	return NULL;
}

static const ScopeEmSpan *
old_entry_by_cube(const EmPack *p, uint64 old_cube_base, uint32 raw_len)
{
	const ScopeChunkReader *old = p->old_ctree;
	uint32		lo = p->old_ent_lo,
				hi = p->old_ent_hi;

	if (old == NULL || lo >= hi)
		return NULL;
	SIFT_BISECT(uint32, mid, lo, hi, old->em_spans[mid].cube_base < old_cube_base);
	if (lo < p->old_ent_hi && old->em_spans[lo].entries &&
		old->em_spans[lo].cube_base == old_cube_base && old->em_spans[lo].raw_len == raw_len)
		return &old->em_spans[lo];
	return NULL;
}

static bool
try_reuse_span(EmPack *p, const ScopeEmSpan *old_s, uint64 raw_off, uint32 raw_len, uint64 cube_base)
{
	const uint64 off = p->out->len;

	if (old_s == NULL || p->out->mark_reused == NULL || p->old_ctree == NULL || p->old_ctree->cow == NULL)
		return false;
	if (!p->out->mark_reused(p->out->arg, p->old_ctree->em_off + old_s->blob_off, old_s->blob_len, p->tag))
		return false;
	p->out->len += old_s->blob_len;
	push_span(p, (ScopeEmSpan) {
		.raw_off = raw_off, .raw_len = raw_len, .blob_off = off - p->packed_start, .blob_len = old_s->blob_len,
		.encoded_len = old_s->encoded_len, .entries = old_s->entries, .cube_base = cube_base
	});
#ifdef SIFT_TESTING
	sift_f2_scope_chunk_stats.em_spans_reused_early++;
#endif
	return true;
}

static void
emit_span(EmPack *p, uint64 raw_off, uint32 raw_len, const SiftScopeSection *encoded, uint64 cube_base)
{
	StringInfoData packed;
	const uint64 off = p->out->len;
	const SiftScopeSection *src = encoded != NULL ? encoded : p->raw;
	const uint32 len = encoded != NULL ? (uint32) encoded->len : raw_len;
	const uint64 src_off = encoded != NULL ? 0 : p->em_start + raw_off;

	sift_scope_pack_subs(src, src_off, len, NULL, 0, SIFT_SCOPE_BULK_LEVEL, &packed, NULL);
	push_span(p, (ScopeEmSpan) {
		.raw_off = raw_off,.raw_len = raw_len,.blob_off = off - p->packed_start,.blob_len = packed.len,
		.encoded_len = len,.entries = encoded != NULL,.cube_base = cube_base
	});
	sift_scope_write(p->out, packed.data, packed.len);
	p->out->mark(p->out->arg, off, packed.len, p->tag);
#ifdef SIFT_TESTING
	sift_f2_scope_chunk_stats.em_spans_rebuilt++;
#endif
	pfree(packed.data);
}

static void
emit_raw(EmPack *p, uint64 lo, uint64 hi, bool is_cube, uint64 unpadded_hi)
{
	while (lo < hi)
	{
		const uint32 n = (uint32) Min(hi - lo, (uint64) (16 * SIFT_SCOPE_CHUNK_BYTES));
		const uint32 check_n = (unpadded_hi > lo && unpadded_hi < lo + n && (lo + n) - unpadded_hi < 8)
			? (uint32) (unpadded_hi - lo) : n;
		uint64		src_off;

		if (p->old_ctree != NULL && p->old_ctree->nem_spans > 0 &&
			sift_scpool_find_source(p->raw, p->em_start + lo, check_n, p->old_ctree, &src_off) &&
			src_off >= p->old_ctree->em_start)
		{
			const ScopeEmSpan *old_s = old_span_at(p->old_ctree, src_off - p->old_ctree->em_start, n, false);

			if (try_reuse_span(p, old_s, lo, n, 0))
			{
				lo += n;
				continue;
			}
		}
		emit_span(p, lo, n, NULL, 0);
#ifdef SIFT_TESTING
		if (is_cube)
			sift_f2_scope_chunk_stats.em_cubes_reencoded++;
#endif
		lo += n;
	}
}

static SiftScopeEntityMonthEntry
entry_at(const EmPack *p, const SiftScopeEntityMonthHeader *h, uint32 i)
{
	SiftScopeEntityMonthEntry e;

	sift_scope_bytes_read(p->raw, p->em_start + h->entries_off + (uint64) i * sizeof(e), sizeof(e), &e);
	return e;
}

static uint64
member_range(int64 member)
{
	return ((uint64) member ^ (UINT64CONST(1) << 63)) / EM_MEMBER_RANGE;
}

static void
emit_entries(EmPack *p, const SiftScopeEntityMonthHeader *h)
{
	StringInfoData encoded;

	initStringInfo(&encoded);
	for (uint32 i = 0; i < h->nentries;)
	{
		const uint32 first = i;
		SiftScopeEntityMonthEntry e = entry_at(p, h, i);
		SiftScopeEntityMonthEntry last_e = e;
		const uint64 cube_base = e.cube_off;
		const uint64 range = member_range(e.entity_id);
		uint64		member = 0;
		int64		month = 0;
		bool		has_part = false;
		uint64		raw_off,
					cubes_len,
					src_off;
		uint32		raw_len;

		resetStringInfo(&encoded);
		do
		{
			last_e = e;
			if (e.part_slot != 0)
				has_part = true;
			if (!has_part)
			{
				const int64 month_base = (uint64) e.entity_id == member ? month : 0;

				wire_put_var(&encoded, (uint64) e.entity_id - member);
				wire_put_var(&encoded, wire_zig((int64) e.month_id - month_base));
				wire_put_var(&encoded, ((uint64) e.cube_len << 1) | e.is_excl);
				member = (uint64) e.entity_id;
				month = e.month_id;
			}
			if (++i == h->nentries)
				break;
			e = entry_at(p, h, i);
		} while (i - first < EM_ENTRY_WINDOW && member_range(e.entity_id) == range);

		raw_off = h->entries_off + (uint64) first * sizeof(e);
		raw_len = (i - first) * sizeof(e);
		cubes_len = (last_e.cube_off + last_e.cube_len) - cube_base;

		/* Delta-encoded entry spans omit part_slot; keep raw ZSTD spans when part ownership is present. */
		if (has_part)
		{
			if (p->old_ctree != NULL && p->old_ctree->nem_spans > 0 &&
				sift_scpool_find_source(p->raw, p->em_start + raw_off, raw_len, p->old_ctree, &src_off) &&
				src_off >= p->old_ctree->em_start)
			{
				const ScopeEmSpan *old_s = old_span_at(p->old_ctree, src_off - p->old_ctree->em_start, raw_len, false);

				if (try_reuse_span(p, old_s, raw_off, raw_len, 0))
					continue;
			}
			emit_span(p, raw_off, raw_len, NULL, 0);
		}
		else
		{
			if (cubes_len > 0 && p->old_ctree != NULL && p->old_ctree->nem_spans > 0 &&
				sift_scpool_find_source(p->raw, p->em_start + h->cubes_off + cube_base, cubes_len, p->old_ctree, &src_off) &&
				src_off >= p->old_ctree->em_start + p->old_cubes_off)
			{
				const uint64 old_cube_base = src_off - p->old_ctree->em_start - p->old_cubes_off;
				const ScopeEmSpan *old_s = old_entry_by_cube(p, old_cube_base, raw_len);

				if (try_reuse_span(p, old_s, raw_off, raw_len, cube_base))
					continue;
			}
			emit_span(p, raw_off, raw_len, &(SiftScopeSection) {.p = encoded.data,.len = encoded.len}, cube_base);
		}
	}
	pfree(encoded.data);
}

static bool
try_reuse_whole_em(EmPack *p, uint64 section_len)
{
	const ScopeChunkReader *old = p->old_ctree;
	uint64		covered = 0;

	if (old == NULL || old->cow == NULL || old->nem_spans == 0 || p->out->mark_reused == NULL)
		return false;
	if (!sift_scpool_same_source(p->raw, p->em_start, section_len, old, old->em_start))
		return false;
	for (uint32 i = 0; i < old->nem_spans && covered < section_len; i++)
	{
		const ScopeEmSpan *old_s = &old->em_spans[i];

		if (old_s->raw_off != covered || old_s->raw_off + old_s->raw_len > section_len)
			return false;
		if (!sift_scope_cow_has_range(old->cow, old->em_off + old_s->blob_off, old_s->blob_len, p->tag))
			return false;
		covered += old_s->raw_len;
	}
	if (covered != section_len)
		return false;
	for (uint32 i = 0; i < old->nem_spans && old->em_spans[i].raw_off < section_len; i++)
	{
		const ScopeEmSpan *old_s = &old->em_spans[i];

		if (!try_reuse_span(p, old_s, old_s->raw_off, old_s->raw_len, old_s->cube_base))
			SIFT_INVARIANT(false, "entity-month pack: verified cow span missing");
	}
	return true;
}

static uint64
finish_em_pack(EmPack *p, uint64 entries_end, uint64 len, uint64 section_len, uint64 pair_data)
{
	if (pair_data != 0)
	{
		if (entries_end < section_len)
			emit_raw(p, entries_end, section_len, false, 0);
		p->tag = SEC_SCOPE_COW_CHUNK;
		emit_raw(p, section_len, pair_data - p->em_start, false, 0);
		entries_end = pair_data - p->em_start;
	}
	emit_raw(p, entries_end, len, false, 0);
	sift_scope_write(p->out, p->spans, (uint64) p->n * sizeof(*p->spans));
	sift_scope_write(p->out, &p->n, sizeof(p->n));
	pfree(p->spans);
	return p->out->len - p->packed_start;
}

uint64
sift_scope_em_pack(const SiftScopeSection *raw, uint64 start, uint64 len, uint64 section_len, uint64 pair_data,
				   ScopeChunkReader *old_ctree, SiftScopeWrite *out)
{
	EmPack		p = {.raw = raw, .old_ctree = old_ctree, .out = out, .em_start = start,
		.packed_start = out->len, .tag = SEC_SCOPE_COW_EM};
	SiftScopeEntityMonthHeader h;
	uint64		cube_start = 0,
				range = 0;

	if (try_reuse_whole_em(&p, section_len))
		return finish_em_pack(&p, section_len, len, section_len, pair_data);

	if (old_ctree != NULL && old_ctree->nem_spans > 0)
	{
		uint32		lo = 0;

		while (lo < old_ctree->nem_spans && !old_ctree->em_spans[lo].entries)
			lo++;
		p.old_ent_lo = lo;
		while (lo < old_ctree->nem_spans && old_ctree->em_spans[lo].entries)
			lo++;
		p.old_ent_hi = lo;
	}
	sift_scope_bytes_read(raw, start + section_len - sizeof(h), sizeof(h), &h);
	{
		uint64		last_cube_end = 0;

		for (uint32 i = 0; i < h.nentries; i++)
		{
			const SiftScopeEntityMonthEntry e = entry_at(&p, &h, i);
			const uint64 bucket = member_range(e.entity_id);

			if (i > 0 && bucket != range)
			{
				emit_raw(&p, cube_start, h.cubes_off + e.cube_off, true, 0);
				cube_start = h.cubes_off + e.cube_off;
			}
			last_cube_end = h.cubes_off + e.cube_off + e.cube_len;
			range = bucket;
		}
		emit_raw(&p, cube_start, h.fences_off, true, last_cube_end);
	}
	emit_raw(&p, h.fences_off, h.entries_off, false, 0);
	emit_entries(&p, &h);
	return finish_em_pack(&p, h.entries_off + (uint64) h.nentries * sizeof(SiftScopeEntityMonthEntry),
						  len, section_len, pair_data);
}

bool
sift_scope_em_decode(const ScopeEmSpan *s, const char *encoded, SiftScopeEntityMonthEntry *entries)
{
	WireCur		cur = {encoded, encoded + s->encoded_len};
	const uint32 n = s->raw_len / sizeof(*entries);
	uint64		member = 0,
				cube = s->cube_base;
	int64		month = 0;

	for (uint32 i = 0; i < n; i++)
	{
		const uint64 dm = wire_get_var(&cur);
		const int64 dt = wire_unzig(wire_get_var(&cur));
		const uint64 size_and_excl = wire_get_var(&cur);

		member += dm;
		if (dm != 0)
			month = 0;
		if (cur.bad || dt < PG_INT32_MIN - month || dt > PG_INT32_MAX - month ||
			(size_and_excl >> 1) > PG_UINT32_MAX || (size_and_excl >> 1) > PG_UINT64_MAX - cube)
			return false;
		month += dt;
		entries[i] = (SiftScopeEntityMonthEntry) {
			.entity_id = (int64) member,.month_id = (int32) month,.cube_len = (uint32) (size_and_excl >> 1),
			.cube_off = cube,.is_excl = size_and_excl & 1
		};
		cube += entries[i].cube_len;
	}
	return !cur.bad && cur.p == cur.end;
}
