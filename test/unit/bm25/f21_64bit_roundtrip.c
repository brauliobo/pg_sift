/*
 * test/unit/bm25/f21_64bit_roundtrip.c - Format 2.1 64-bit BM25 (>4 GiB uint64 offsets),
 * 128-doc BMW exact upper-bound tightening, FST automaton dict intersection, and compact
 * SiftTidBridge page-mask round-trip unit tests.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf

#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "bm25/dict/dict.h"
#include "bm25/dict/fst.h"
#include "bm25/dict/fst_int.h"
#include "bm25/posting/posting.h"
#include "bm25/posting/int.h"
#include "bm25/bitmap/bitmap.h"
#include "core/memtrack.h"
#include "core/spool.h"
#include "core/tidbridge.h"

/* In-memory stream writer & reader backing SiftDictWriter / SiftDict */
typedef struct MemBuf
{
	uint8	   *data;
	Size		len;
	Size		cap;
} MemBuf;

static MemBuf g_buf;

static void
membuf_reset(void)
{
	if (g_buf.data)
		pfree(g_buf.data);
	g_buf.data = NULL;
	g_buf.len = 0;
	g_buf.cap = 0;
}

void
sift_sw_write(SiftStreamWriter *sw, const void *data, size_t len)
{
	if (g_buf.len + len > g_buf.cap)
	{
		g_buf.cap = Max(Max((Size) 4096, g_buf.cap * 2), g_buf.len + len);
		g_buf.data = g_buf.data ? repalloc_huge(g_buf.data, g_buf.cap) : MemoryContextAllocHuge(CurrentMemoryContext, g_buf.cap);
	}
	memcpy(g_buf.data + g_buf.len, data, len);
	g_buf.len += len;
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	SIFT_CHECK(cls == SIFT_BUDGET_MAINT_MEM && nparticipants == 1 && noperators == 1);
	return (Size) 64 << 20;
}

void
sift_sw_write_spool(SiftStreamWriter *sw, SiftSpool *sp)
{
	uint64		rem = sift_spool_len(sp);
	uint8		buf[4096];

	sift_spool_rewind(sp);
	while (rem > 0)
	{
		Size		n = (Size) Min(rem, sizeof(buf));

		sift_spool_read(sp, buf, n);
		sift_sw_write(sw, buf, n);
		rem -= n;
	}
	sift_spool_close(sp);
}

uint64
sift_sw_tell(const SiftStreamWriter *sw)
{
	return (uint64) g_buf.len;
}

const void *
sift_sr_get(SiftStreamReader *sr, uint64 offset, size_t len, void *scratch)
{
	SIFT_CHECKF(offset + len <= (uint64) g_buf.len,
				"sift_sr_get out of bounds: off=%llu len=%zu total=%zu",
				(unsigned long long) offset, len, (size_t) g_buf.len);
	return g_buf.data + offset;
}

void
sift_sr_unlock(SiftStreamReader *sr)
{
}

void
sift_sr_release(SiftStreamReader *sr)
{
}

/* ---- 1. >4 GiB uint64 offset round-trip in Format 2.1 vs 32-bit Format 1.9 ---- */
static void
test_dict_64bit_offsets(void)
{
	const uint64 gib = UINT64CONST(1024) * 1024 * 1024;
	static uint64 dummy_sw[8];
	SiftDictWriter *dw;
	SiftStreamWriter *sw = (SiftStreamWriter *) dummy_sw;
	SiftStreamReader sr;
	SiftSegHeaderData hdr;
	SiftDict   *dict;
	SiftSpoolPool pool = {.budget = (Size) 64 << 20};
	char		term[32];
	uint64		cur_off = 0;

	membuf_reset();
	memset(&hdr, 0, sizeof(hdr));
	memset(&sr, 0, sizeof(sr));
	dw = sift_dict_writer_begin_fmt(sw, true, true, true, &pool, NULL);
	for (int i = 0; i < 64; i++)
	{
		SiftTermInfo in = {0};
		int			tlen = snprintf(term, sizeof(term), "term_%04d", i);
		uint64		plen = (uint64) 4 * gib + (uint64) i * 65536ULL + 77ULL;
		uint64		clen = (uint64) 2 * gib + (uint64) i * 4096ULL + 33ULL;
		uint64		poslen = (uint64) 1 * gib + (uint64) i * 8192ULL + 19ULL;

		cur_off = (cur_off + 3ULL) & ~3ULL;
		in.df = (uint32) (1000 + i * 17);
		in.ldf = in.df;
		in.max_bound = (uint8) (10 + (i % 200));
		in.flags = SIFT_TERM_POS | SIFT_TERM_BMW128;
		in.post_off = cur_off;
		in.post_len = plen;
		in.codec_len = clen;
		in.pos_len = poslen;
		in.nnib = (uint32) (i * 5);
		sift_dict_add(dw, term, tlen, &in);
		cur_off += plen;
	}
	sift_dict_writer_finish(dw, &hdr);
	SIFT_CHECK(hdr.nterms == 64);
	SIFT_CHECK(hdr.sections[SIFT_SEC_DICTIDX].len >= sizeof(SiftDictIdx64));
	SIFT_CHECK((uint64) g_buf.len > hdr.dictroot_off + (uint64) hdr.dictroot_n * sizeof(uint64));

	sr.npages = (uint32) ((g_buf.len + SIFT_PAGE_PAYLOAD - 1) / SIFT_PAGE_PAYLOAD);
	dict = sift_dict_open_fmt(&sr, &hdr, true, CurrentMemoryContext);
	cur_off = 0;
	for (int i = 0; i < 64; i++)
	{
		SiftTermInfo out = {0};
		int			tlen = snprintf(term, sizeof(term), "term_%04d", i);
		uint64		exp_len = (uint64) 4 * gib + (uint64) i * 65536ULL + 77ULL;
		uint64		exp_clen = (uint64) 2 * gib + (uint64) i * 4096ULL + 33ULL;
		uint64		exp_plen = (uint64) 1 * gib + (uint64) i * 8192ULL + 19ULL;
		uint64		exp_off;

		cur_off = (cur_off + 3ULL) & ~3ULL;
		exp_off = cur_off;
		cur_off += exp_len;

		SIFT_CHECKF(sift_dict_lookup(dict, term, tlen, &out), "missing %s", term);
		SIFT_CHECKF(out.post_off == exp_off, "post_off mismatch: got %llu exp %llu",
					(unsigned long long) out.post_off, (unsigned long long) exp_off);
		SIFT_CHECKF(out.post_len == exp_len, "post_len mismatch: got %llu exp %llu",
					(unsigned long long) out.post_len, (unsigned long long) exp_len);
		SIFT_CHECKF(out.codec_len == exp_clen, "codec_len mismatch: got %llu exp %llu",
					(unsigned long long) out.codec_len, (unsigned long long) exp_clen);
		SIFT_CHECKF(out.pos_len == exp_plen, "pos_len mismatch: got %llu exp %llu",
					(unsigned long long) out.pos_len, (unsigned long long) exp_plen);
		SIFT_CHECK(out.df == (uint32) (1000 + i * 17));
		SIFT_CHECK((out.flags & (SIFT_TERM_POS | SIFT_TERM_BMW128)) == (SIFT_TERM_POS | SIFT_TERM_BMW128));
	}
	/* Term 63 sits past 250 GiB total posting stream offset */
	SIFT_CHECK(cur_off > (uint64) 250 * gib);

	/* Verify Format 2.0 (32-bit) legacy dict round-trip alongside Format 2.1 */
	membuf_reset();
	memset(&hdr, 0, sizeof(hdr));
	dw = sift_dict_writer_begin_fmt(sw, true, true, false, &pool, NULL);
	cur_off = 0;
	for (int i = 0; i < 16; i++)
	{
		SiftTermInfo in = {0};
		int			tlen = snprintf(term, sizeof(term), "leg_%04d", i);
		uint64		plen = 256ULL + i;

		cur_off = (cur_off + 3ULL) & ~3ULL;
		in.df = 100 + i;
		in.ldf = in.df;
		in.post_off = cur_off;
		in.post_len = plen;
		in.codec_len = 128ULL + i;
		in.pos_len = 64ULL + i;
		in.flags = SIFT_TERM_POS;
		sift_dict_add(dw, term, tlen, &in);
		cur_off += plen;
	}
	sift_dict_writer_finish(dw, &hdr);
	SIFT_CHECK(hdr.nterms == 16);
	SIFT_CHECK((uint64) g_buf.len == hdr.dictroot_off + (uint64) hdr.dictroot_n * sizeof(uint64));
	sr.npages = (uint32) ((g_buf.len + SIFT_PAGE_PAYLOAD - 1) / SIFT_PAGE_PAYLOAD);
	dict = sift_dict_open_fmt(&sr, &hdr, false, CurrentMemoryContext);
	cur_off = 0;
	for (int i = 0; i < 16; i++)
	{
		SiftTermInfo out = {0};
		int			tlen = snprintf(term, sizeof(term), "leg_%04d", i);
		uint64		plen = 256ULL + i;

		cur_off = (cur_off + 3ULL) & ~3ULL;
		SIFT_CHECK(sift_dict_lookup(dict, term, tlen, &out));
		SIFT_CHECK(out.post_off == cur_off);
		SIFT_CHECK(out.post_len == plen);
		SIFT_CHECK(out.codec_len == 128ULL + i);
		SIFT_CHECK(out.pos_len == 64ULL + i);
		cur_off += plen;
	}
	membuf_reset();
}

/* ---- 2. 128-doc BMW exact bound tightening & tie preservation ---- */
static void
test_bmw128_bounds(void)
{
	SiftBmw128	hdrs[2] = {
		{.max_tf = 1,.min_dl = 500},	/* long doc, low tf */
		{.max_tf = 8,.min_dl = 10}		/* short doc, high tf */
	};
	SiftPostingCursor cur = {0};
	float4		k1 = 1.2f,
				b = 0.75f,
				avgdl = 50.0f,
				w = 3.5f * (k1 + 1.0f);
	float4		ub0,
				ub1,
				exact0,
				exact1;

	cur.info.df = 256;
	cur.bmw = hdrs;
	cur.nbmw = 2;

	ub0 = sift_post_bmw128_ub(&cur, 0, 128, k1, b, avgdl, w);
	ub1 = sift_post_bmw128_ub(&cur, 128, 256, k1, b, avgdl, w);
	exact0 = w * 1.0f / (1.0f + k1 * (1.0f - b + b * 500.0f / avgdl));
	exact1 = w * 8.0f / (8.0f + k1 * (1.0f - b + b * 10.0f / avgdl));

	SIFT_CHECKF(ub0 > exact0, "BMW block 0 ub %f must exceed exact %f for tie safety", ub0, exact0);
	SIFT_CHECKF(ub1 > exact1, "BMW block 1 ub %f must exceed exact %f for tie safety", ub1, exact1);
	SIFT_CHECKF(ub0 < exact0 * 1.001f, "BMW block 0 ub %f should stay tight near %f", ub0, exact0);
	SIFT_CHECKF(ub0 * 4.0f < ub1, "BMW block 0 (%f) must separate sharply from block 1 (%f)", ub0, ub1);
}

/* ---- 3. FST automaton intersection (prefix, wildcard, fuzzy, regex) ---- */
typedef struct BlockSet
{
	bool		seen[64];
	int			count;
} BlockSet;

static bool
fst_collect_cb(void *arg, uint64 block)
{
	BlockSet   *bs = arg;

	SIFT_CHECK(block < 64);
	if (!bs->seen[block])
	{
		bs->seen[block] = true;
		bs->count++;
	}
	return true;
}

static void
test_fst_automata(void)
{
	static uint64 dummy_sw[8];
	SiftFstBuilder *fb = sift_fst_builder_begin();
	SiftStreamWriter *sw = (SiftStreamWriter *) dummy_sw;
	SiftFst    *fst;
	SiftFstHeader hdr;
	char		term[32];
	uint64		total,
				blk;
	BlockSet	bs;
	SiftQNode	leaf;

	membuf_reset();
	/* 64 blocks * 32 sorted terms/block = 2048 terms */
	for (uint32 b = 0; b < 64; b++)
	{
		for (int j = 0; j < 32; j++)
		{
			int			tlen = snprintf(term, sizeof(term), "k%02u_item_%02d", b, j);

			sift_fst_builder_add(fb, term, tlen, (uint64) b);
		}
	}
	total = sift_fst_builder_finish(fb, sw);
	SIFT_CHECK(total > sizeof(SiftFstHeader) && total == (uint64) g_buf.len);
	memcpy(&hdr, g_buf.data, sizeof(hdr));
	SIFT_CHECK(hdr.magic == SIFT_FST_MAGIC && hdr.version == SIFT_FST_VERSION);
	SIFT_CHECK(hdr.fst_bytes == total - sizeof(SiftFstHeader));
	fst = sift_fst_open_mem(g_buf.data + sizeof(SiftFstHeader), hdr.fst_bytes, CurrentMemoryContext);

	/* Exact lookup */
	SIFT_CHECK(sift_fst_lookup(fst, "k07_item_15", 11, &blk) && blk == 7);
	SIFT_CHECK(sift_fst_lookup(fst, "k63_item_31", 11, &blk) && blk == 63);
	SIFT_CHECK(!sift_fst_lookup(fst, "k07_item_99", 11, &blk));

	/* Prefix automaton: visits only 1 of 64 blocks */
	memset(&bs, 0, sizeof(bs));
	memset(&leaf, 0, sizeof(leaf));
	leaf.kind = SQ_PREFIX;
	leaf.text = "k42_";
	leaf.textlen = 4;
	SIFT_CHECK(sift_fst_scan_blocks(fst, &leaf, 0, fst_collect_cb, &bs));
	SIFT_CHECK(bs.count == 1 && bs.seen[42]);

	/* Wildcard automaton: k1?_item_05 hits blocks 10..19 only */
	memset(&bs, 0, sizeof(bs));
	memset(&leaf, 0, sizeof(leaf));
	leaf.kind = SQ_WILDCARD;
	leaf.text = "k1?_item_05";
	leaf.textlen = 11;
	SIFT_CHECK(sift_fst_scan_blocks(fst, &leaf, 0, fst_collect_cb, &bs));
	SIFT_CHECK(bs.count == 10 && bs.seen[10] && bs.seen[19] && !bs.seen[20]);

	/* Fuzzy Levenshtein d=1: k05_item_00 matches k05_item_0* and k0*_item_00 */
	{
		pg_wchar	tail[16];
		const char *q = "k05_item_00";

		for (int i = 1; i < 11; i++)
			tail[i - 1] = (pg_wchar) (unsigned char) q[i];
		memset(&bs, 0, sizeof(bs));
		memset(&leaf, 0, sizeof(leaf));
		leaf.kind = SQ_FUZZY;
		leaf.text = (char *) q;
		leaf.textlen = 11;
		leaf.fuzzy = 1;
		leaf.headlen = 1;
		leaf.tail = tail;
		leaf.ntail = 10;
		SIFT_CHECK(sift_fst_scan_blocks(fst, &leaf, 0, fst_collect_cb, &bs));
		SIFT_CHECK(bs.seen[5] && bs.count < 20);
	}

	/* Regex automaton: ^k(03|59)_item_1[0-5]$ hits exactly blocks 3 and 59 */
	memset(&bs, 0, sizeof(bs));
	memset(&leaf, 0, sizeof(leaf));
	leaf.kind = SQ_REGEX;
	leaf.text = "^k(03|59)_item_1[0-5]$";
	leaf.textlen = 22;
	SIFT_CHECK(sift_fst_scan_blocks(fst, &leaf, 0, fst_collect_cb, &bs));
	SIFT_CHECK(bs.count == 2 && bs.seen[3] && bs.seen[59]);

	membuf_reset();
}

/* ---- 3b. FST suffix dedup under forced hash collisions (exact memcmp prevents false merges) ---- */
static uint64
fst_const_hash(const uint8 *p, Size n)
{
	(void) p;
	(void) n;
	return UINT64CONST(42);
}

static uint64
fst_two_bucket_hash(const uint8 *p, Size n)
{
	return n > 0 ? (uint64) ((p[0] ^ p[n - 1]) & 1u) : 1u;
}

static void
run_fst_collision_case(SiftFstHashFn hfn)
{
	static uint64 dummy_sw[8];
	SiftFstBuilder *fb = sift_fst_builder_begin();
	SiftStreamWriter *sw = (SiftStreamWriter *) dummy_sw;
	SiftFst    *fst;
	SiftFstHeader hdr;
	char		term[32];
	uint64		total,
				blk;

	membuf_reset();
	sift_fst_builder_set_hash(fb, hfn);

	/*
	 * 32 prefixes x 64 suffixes = 2,048 sorted terms with identical byte-length suffixes
	 * and distinct values; half share identical suffix patterns, half have unique suffixes.
	 * Without memcmp in compile_node(), every equal-length state collides on the same slot
	 * and silently merges distinct branches.
	 */
	for (int p = 0; p < 32; p++)
	{
		for (int c = 0; c < 4; c++)
		{
			for (int s = 0; s < 16; s++)
			{
				int			tlen = snprintf(term, sizeof(term), "p%02d_%c%02d", p, 'a' + c, s);
				uint64		val = (uint64) p * 1000ULL + (uint64) ((c * 16 + s) * 7 + (p & 3));

				sift_fst_builder_add(fb, term, tlen, val);
			}
		}
	}
	total = sift_fst_builder_finish(fb, sw);
	SIFT_CHECK(total > sizeof(SiftFstHeader) && total == (uint64) g_buf.len);
	memcpy(&hdr, g_buf.data, sizeof(hdr));
	SIFT_CHECK(hdr.magic == SIFT_FST_MAGIC && hdr.version == SIFT_FST_VERSION);
	fst = sift_fst_open_mem(g_buf.data + sizeof(SiftFstHeader), hdr.fst_bytes, CurrentMemoryContext);

	/* Every inserted term must resolve to its exact value with zero false merges */
	for (int p = 0; p < 32; p++)
	{
		for (int c = 0; c < 4; c++)
		{
			for (int s = 0; s < 16; s++)
			{
				int			tlen = snprintf(term, sizeof(term), "p%02d_%c%02d", p, 'a' + c, s);
				uint64		exp = (uint64) p * 1000ULL + (uint64) ((c * 16 + s) * 7 + (p & 3));

				SIFT_CHECKF(sift_fst_lookup(fst, term, tlen, &blk) && blk == exp,
							"collision lookup failed for %s: got %llu exp %llu",
							term, (unsigned long long) blk, (unsigned long long) exp);
			}
		}
		/* Non-existent sibling with same length must NOT match */
		{
			int			tlen = snprintf(term, sizeof(term), "p%02d_z99", p);

			SIFT_CHECKF(!sift_fst_lookup(fst, term, tlen, &blk),
						"collision false positive for %s", term);
		}
	}
	membuf_reset();
}

static void
test_fst_hash_collision_dedup(void)
{
	run_fst_collision_case(fst_const_hash);
	run_fst_collision_case(fst_two_bucket_hash);
}

/* ---- 3c. FST NFA UTF-8 quantifiers, negated class escapes, and ARE escape fallback ---- */
static uint64
fst_scan_mask(const SiftFst *fst, SiftQKind kind, const char *pat, bool *handled)
{
	BlockSet	bs;
	SiftQNode	leaf;
	uint64		mask = 0;

	memset(&bs, 0, sizeof(bs));
	memset(&leaf, 0, sizeof(leaf));
	leaf.kind = kind;
	leaf.text = (char *) pat;
	leaf.textlen = (int) strlen(pat);
	*handled = sift_fst_scan_blocks(fst, &leaf, 0, fst_collect_cb, &bs);
	for (int i = 0; i < 64; i++)
		if (bs.seen[i])
			mask |= UINT64CONST(1) << i;
	return mask;
}

static void
test_fst_nfa_utf8_and_escapes(void)
{
	static uint64 dummy_sw[8];
	static const char *const terms[] = {
		"alpha",				/* 0 */
		"caf",					/* 1 */
		"caf0",					/* 2 */
		"cafa",					/* 3 */
		"caf\xC3\xA9",			/* 4: café (2-byte UTF-8) */
		"caf\xC3\xA9\xC3\xA9",	/* 5: caféé */
		"caf\xE2\x82\xAC",		/* 6: caf€ (3-byte UTF-8) */
		"caf\xE2\x82\xAC\xE2\x82\xAC",	/* 7: caf€€ */
		"caf\xF0\x9F\x98\x80",	/* 8: caf😀 (4-byte UTF-8) */
		"caf\xF0\x9F\x98\x80\xF0\x9F\x98\x80",	/* 9: caf😀😀 */
		"na\xC3\xAFve",			/* 10: naïve */
		"\xC3\xBC" "ber"		/* 11: über */
	};
	SiftFstBuilder *fb = sift_fst_builder_begin();
	SiftStreamWriter *sw = (SiftStreamWriter *) dummy_sw;
	SiftFst    *fst;
	SiftFstHeader hdr;
	uint64		total;
	bool		handled;
	uint64		m;

	membuf_reset();
	for (uint64 i = 0; i < (uint64) (sizeof(terms) / sizeof(terms[0])); i++)
		sift_fst_builder_add(fb, terms[i], (int) strlen(terms[i]), i);
	total = sift_fst_builder_finish(fb, sw);
	SIFT_CHECK(total > sizeof(SiftFstHeader) && total == (uint64) g_buf.len);
	memcpy(&hdr, g_buf.data, sizeof(hdr));
	fst = sift_fst_open_mem(g_buf.data + sizeof(SiftFstHeader), hdr.fst_bytes, CurrentMemoryContext);

	/* 1. Quantified multi-byte UTF-8 literals (2-, 3-, and 4-byte codepoints) */
	m = fst_scan_mask(fst, SQ_REGEX, "caf\xC3\xA9?", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 1) | (1ULL << 4)), "café? mask=%#llx", (unsigned long long) m);
	m = fst_scan_mask(fst, SQ_REGEX, "caf\xC3\xA9+", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 4) | (1ULL << 5)), "café+ mask=%#llx", (unsigned long long) m);
	m = fst_scan_mask(fst, SQ_REGEX, "caf\xC3\xA9*", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 1) | (1ULL << 4) | (1ULL << 5)), "café* mask=%#llx", (unsigned long long) m);

	m = fst_scan_mask(fst, SQ_REGEX, "caf\xE2\x82\xAC?", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 1) | (1ULL << 6)), "caf€? mask=%#llx", (unsigned long long) m);
	m = fst_scan_mask(fst, SQ_REGEX, "caf\xE2\x82\xAC+", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 6) | (1ULL << 7)), "caf€+ mask=%#llx", (unsigned long long) m);

	m = fst_scan_mask(fst, SQ_REGEX, "caf\xF0\x9F\x98\x80?", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 1) | (1ULL << 8)), "4B? mask=%#llx", (unsigned long long) m);
	m = fst_scan_mask(fst, SQ_REGEX, "caf\xF0\x9F\x98\x80+", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 8) | (1ULL << 9)), "4B+ mask=%#llx", (unsigned long long) m);

	/* Malformed UTF-8 and non-ASCII bracket classes fall back cleanly */
	fst_scan_mask(fst, SQ_REGEX, "caf\xC3?", &handled);
	SIFT_CHECK(!handled);
	fst_scan_mask(fst, SQ_REGEX, "caf\xFF", &handled);
	SIFT_CHECK(!handled);
	fst_scan_mask(fst, SQ_REGEX, "caf[\xC3\xA9]", &handled);
	SIFT_CHECK(!handled);

	/* 2. Negated shorthand escapes \D, \S, \W (standalone, bracketed, and double-negated) */
	m = fst_scan_mask(fst, SQ_REGEX, "caf\\D", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 3) | (1ULL << 4) | (1ULL << 6) | (1ULL << 8)),
				"caf\\D mask=%#llx", (unsigned long long) m);
	m = fst_scan_mask(fst, SQ_REGEX, "caf\\S", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 2) | (1ULL << 3) | (1ULL << 4) | (1ULL << 6) | (1ULL << 8)),
				"caf\\S mask=%#llx", (unsigned long long) m);
	m = fst_scan_mask(fst, SQ_REGEX, "caf\\W", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 4) | (1ULL << 6) | (1ULL << 8)),
				"caf\\W mask=%#llx", (unsigned long long) m);

	m = fst_scan_mask(fst, SQ_REGEX, "caf[\\D]", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 3) | (1ULL << 4) | (1ULL << 6) | (1ULL << 8)),
				"caf[\\D] mask=%#llx", (unsigned long long) m);
	m = fst_scan_mask(fst, SQ_REGEX, "caf[\\S]", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 2) | (1ULL << 3) | (1ULL << 4) | (1ULL << 6) | (1ULL << 8)),
				"caf[\\S] mask=%#llx", (unsigned long long) m);
	m = fst_scan_mask(fst, SQ_REGEX, "caf[\\W]", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 4) | (1ULL << 6) | (1ULL << 8)),
				"caf[\\W] mask=%#llx", (unsigned long long) m);
	m = fst_scan_mask(fst, SQ_REGEX, "caf[^\\D]", &handled);
	SIFT_CHECKF(handled && m == (1ULL << 2), "caf[^\\D] mask=%#llx", (unsigned long long) m);
	m = fst_scan_mask(fst, SQ_REGEX, "caf\\D+", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 3) | (1ULL << 4) | (1ULL << 5) | (1ULL << 6) | (1ULL << 7) | (1ULL << 8) | (1ULL << 9)),
				"caf\\D+ mask=%#llx", (unsigned long long) m);

	/* 3. PostgreSQL ARE escapes reject cleanly so caller falls back to PG regex */
	{
		static const char *const fallback_pats[] = {
			"\\x61lpha", "caf\\u00e9", "caf\\U000000e9", "\\a", "\\t", "\\n", "\\r",
			"\\f", "\\v", "\\e", "\\0", "\\cA", "\\m", "\\M", "\\y", "\\Y", "\\A",
			"\\Z", "\\b", "\\B", "\\1", "[\\x61]lpha", "caf[\\u00e9]", "[\\t]", "[a-\\x63]"
		};

		for (size_t i = 0; i < sizeof(fallback_pats) / sizeof(fallback_pats[0]); i++)
		{
			fst_scan_mask(fst, SQ_REGEX, fallback_pats[i], &handled);
			SIFT_CHECKF(!handled, "expected fallback for ARE escape pattern %s", fallback_pats[i]);
		}
	}

	/* Punctuation escapes remain FST-handled */
	m = fst_scan_mask(fst, SQ_REGEX, "caf\\.", &handled);
	SIFT_CHECK(handled && m == 0);

	/* UTF-8 wildcards */
	m = fst_scan_mask(fst, SQ_WILDCARD, "caf?", &handled);
	SIFT_CHECKF(handled && m == ((1ULL << 2) | (1ULL << 3) | (1ULL << 4) | (1ULL << 6) | (1ULL << 8)),
				"caf? mask=%#llx", (unsigned long long) m);
	m = fst_scan_mask(fst, SQ_WILDCARD, "na*ve", &handled);
	SIFT_CHECKF(handled && m == (1ULL << 10), "na*ve mask=%#llx", (unsigned long long) m);

	membuf_reset();
}

/* ---- 4. Compact SiftTidBridge page-mask round-trip ---- */
static void
test_tidbridge_compact_pages(void)
{
	SiftTidBridge *br = sift_tidbridge_create(CurrentMemoryContext, SIZE_MAX, SIFT_TBR_COMPACT);
	uint64		mask[SIFT_OFFMASK_WORDS];
	uint64		tids[64];
	uint64		live_out[1];
	int			kept;

	memset(mask, 0, sizeof(mask));
	mask[0] = UINT64CONST(0xAAAAAAAAAAAAAAAA);	/* 32 even offsets per page */
	mask[1] = UINT64CONST(0x5555555555555555);	/* 32 odd offsets per page */

	/* 4,096 pages = 262,144 TIDs across 16 superblocks */
	for (BlockNumber blk = 0; blk < 4096; blk++)
		sift_tidbridge_add_page_mask(br, blk, mask);
	sift_tidbridge_finalize(br);

	SIFT_CHECK(!(br->flags & SIFT_TBR_HAS_LOSSY));
	SIFT_CHECK(br->ntids == (uint64) 4096 * 64);
	/* Compact page-mask footprint: ~76 B/page (~310 KB for 262K TIDs vs 50 MB at 192 B/hit!) */
	SIFT_CHECKF(sift_tidbridge_bytes(br) < 512 * 1024,
				"compact bridge too large: %zu bytes", (size_t) sift_tidbridge_bytes(br));

	/* Granule pruning: disjoint range [5000..5100] must be skipped */
	SIFT_CHECK(!sift_tidbridge_granule_may_match(br, (uint64) 5000 << 16 | 1, (uint64) 5100 << 16 | 64,
												 sift_tid_bloom_bit(5000)));
	/* Matching range must pass */
	SIFT_CHECK(sift_tidbridge_granule_may_match(br, (uint64) 100 << 16 | 1, (uint64) 100 << 16 | 128,
												sift_tid_bloom_bit(100)));

	/* Vector probe on page 100 offsets 1..64 -> exactly 32 hits (even offsets) */
	for (int i = 0; i < 64; i++)
		tids[i] = ((uint64) 100 << 16) | (uint64) (i + 1);
	kept = sift_tidbridge_probe_vec(br, tids, NULL, 64, live_out, NULL);
	SIFT_CHECK(kept == 32 && live_out[0] == UINT64CONST(0xAAAAAAAAAAAAAAAA));
}

static void
test_group_windows(bool wide)
{
	enum { ng = 65 };
	sift_enc_opts opt = {.kind = SIFT_GROUPED, .ctype = SIFT_CT_BITMAP, .poff64 = wide};
	sift_tid   *tids = palloc(ng * SIFT_GROUP_PAGES * sizeof(sift_tid));
	SiftGroupScore scores[ng] = {0};
	uint32		base[ng + 1] = {0};
	SiftTermInfo info = {.flags = SIFT_TERM_ALL_TF1};
	SiftStreamReader sr = {0};
	SiftPostingCursor *c;
	uint32		groups, rows;

	for (uint32 i = 0; i < ng; i++)
	{
		uint32		pages = i % 2 ? 32 : SIFT_GROUP_PAGES;

		scores[i].flags = SIFT_GS_ALL_TF1 | (pages >= SIFT_BLKBOUND_MIN ? SIFT_GS_BLKBOUND : 0);
		scores[i].bound = i + 1;
		for (uint32 j = 0; j < pages; j++)
			tids[info.df++] = SIFT_TID(2 * i * SIFT_GROUP_PAGES + j, 1);
		base[i + 1] = info.df;
	}
	info.codec_len = sift_encode(tids, NULL, NULL, info.df, &opt, NULL);
	uint8	   *blob = palloc0(MAXALIGN(info.codec_len));
	Size		len = sift_encode(tids, NULL, NULL, info.df, &opt, blob);

	SIFT_CHECK(len == info.codec_len);
	sift_sw_write(NULL, blob, len);
	sift_sw_write(NULL, scores, sizeof(scores));
	for (uint32 i = 0; i < ng; i += 2)
	{
		uint8		row[SIFT_BLKS_PER_SB];

		memset(row, i, sizeof(row));
		sift_sw_write(NULL, row, sizeof(row));
	}
	info.post_len = g_buf.len;
	c = sift_post_open_stream(&sr, &info, CurrentMemoryContext);
	SIFT_CHECK(c->stream != NULL);
	sift_post_group_stats(c, &groups, &rows);
	SIFT_CHECK(groups == ng && rows == (ng + 1) / 2);
	for (uint32 k = 0; k < ng; k++)
	{
		uint32		i = (k * 23) % ng;
		uint32		target = 2 * i - (i != 0);
		const SiftGroupBounds *b;
		const sift_grp *g;

		sift_post_rewind(c);
		SIFT_CHECK(sift_post_window_seek(c, 0, target) == i);
		b = sift_post_window_bound(c, i);
		SIFT_CHECK(b->gid == 2 * i && b->bound == i + 1);
		SIFT_CHECK(b->blk_bound[SIFT_BLKS_PER_SB - 1] == i + (i % 2));
		SIFT_CHECK(sift_cur_peek_gid(sift_post_cursor(c), target) == 2 * i);
		g = sift_seek(sift_post_cursor(c), target);
		SIFT_CHECK(g && g->gid == 2 * i && g->base == base[i] && g->n == base[i + 1] - base[i]);
	}
	sift_post_rewind(c);
	for (uint32 i = 0; i < ng; i++)
	{
		const sift_grp *g = sift_next(sift_post_cursor(c));

		SIFT_CHECK(g && g->gid == 2 * i);
	}
	SIFT_CHECK(!sift_next(sift_post_cursor(c)));
	membuf_reset();
}

int
main(void)
{
	test_dict_64bit_offsets();
	test_bmw128_bounds();
	test_group_windows(false);
	test_group_windows(true);
	test_fst_automata();
	test_fst_hash_collision_dedup();
	test_fst_nfa_utf8_and_escapes();
	test_tidbridge_compact_pages();
	return sift_check_summary();
}

extern void pgshim_unreached(const char *what) __attribute__((noreturn));
void sift_mem_note_freed(Size bytes) { pgshim_unreached("sift_mem_note_freed"); }
void sift_mem_release_os(Size bytes) { pgshim_unreached("sift_mem_release_os"); }
