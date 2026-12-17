/*
 * test/unit/col/f2/f24_d_compact_encodings.c - unit tests for Format 2.4 Lane F24-D:
 *   1. Compact mixed-txn SEC_VERS (palette + bit-packed indices, 1/2/16/256/300 distinct pairs)
 *   2. PJD2 8-byte CRC32C header extension + PJD1 compat + CRC fault detection
 *   3. LDEP v2 base + bit-packed offsets for clustered entity IDs + explicit all-bypass header + v1 compat
 *   4. SMP2 tagged singleton granule encoding + SMP1 compat + exact-to-coarse avoidance
 */
#define SIFT_S49_STANDALONE 1

#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/pgshim.h"

#include "col/granule/part/vers_codec.h"
#include "col/f2/lookup/deps.h"
#include "col/f2/cube/mpost.h"
#include "core/f1/tomb/tomb.h"
#include "core/memtrack.h"

volatile sig_atomic_t InterruptPending = false;
int			temp_file_limit = -1;

MemoryContext
sift_mem_allocset_create(MemoryContext parent, const char *name)
{
	return AllocSetContextCreateInternal(parent, name, ALLOCSET_DEFAULT_SIZES);
}

Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	return (Size) (64 << 20) / Max(nparticipants * noperators, 1);
}

uint64
sift_scope_inline_pool_cap(uint64 maint_eighth)
{
	return maint_eighth > 0 ? maint_eighth : SIFT_SCOPE_POOL_INLINE;
}

/* --- 1. Compact Mixed-Txn SEC_VERS --- */
static void
test_compact_sec_vers(void)
{
	const uint32 distinct_cases[] = {1, 2, 16, 256, 300};
#if defined(__SANITIZE_THREAD__) || defined(__SANITIZE_ADDRESS__)
	const uint32 nrows = 4000;
#else
	const uint32 nrows = 8192;
#endif
	SiftRowVer *rows = palloc_array(SiftRowVer, nrows);
	SiftRowVer *decoded = palloc_array(SiftRowVer, nrows);

	for (size_t ci = 0; ci < lengthof(distinct_cases); ci++)
	{
		uint32		nd = distinct_cases[ci];
		char	   *enc = NULL;
		uint64		enc_len = 0;
		SiftVersV2Hdr hdr;
		const char *err;
		const SiftRowVer *pal;
		const uint8 *packed;
		uint32		pos = 0;
		const uint32 slices[] = {1, 7, 13, 37, 128, 513, 1025, nrows - 1724};

		for (uint32 r = 0; r < nrows; r++)
		{
			uint32		k = (r * 13 + 1) % nd;

			rows[r] = (SiftRowVer) {(TransactionId) (1000 + k), (CommandId) (k % 11)};
		}
		SIFT_CHECKF(sift_vers_v2_encode(rows, nrows, &enc, &enc_len),
					"SEC_VERS v2 encode failed for nd=%u", nd);
		err = sift_vers_v2_validate(enc, enc_len, nrows);
		SIFT_CHECKF(err == NULL, "SEC_VERS v2 validate failed for nd=%u: %s", nd, err);
		SIFT_CHECK(sift_vers_v2_validate_hdr(enc, enc_len, nrows, &hdr) == NULL);
		SIFT_CHECKF(hdr.palette_n == nd, "nd=%u got palette_n=%u", nd, hdr.palette_n);
		SIFT_CHECK(hdr.total_rows == nrows);

		/* Verify byte-size reduction */
		if (nd == 2)
			SIFT_CHECKF(enc_len * 50 < (uint64) nrows * sizeof(SiftRowVer),
						"nd=2 expected >98%% reduction, got %llu vs %llu",
						(unsigned long long) enc_len, (unsigned long long) (nrows * sizeof(SiftRowVer)));
		else if (nd == 16)
			SIFT_CHECKF(enc_len * 14 < (uint64) nrows * sizeof(SiftRowVer),
						"nd=16 expected >92%% reduction, got %llu", (unsigned long long) enc_len);
		else if (nd == 256)
			SIFT_CHECKF(enc_len * (nrows >= 8192 ? 6 : 5) < (uint64) nrows * sizeof(SiftRowVer),
						"nd=256 expected >80%% reduction, got %llu", (unsigned long long) enc_len);

		/* Verify arbitrary non-aligned slice decoding */
		pal = (const SiftRowVer *) (enc + sizeof(SiftVersV2Hdr));
		packed = (const uint8 *) (enc + sift_vers_v2_indices_off(hdr.palette_n));
		for (size_t si = 0; si < lengthof(slices); si++)
		{
			uint32		cnt = slices[si];
			uint64		start_bit = (uint64) pos * hdr.bit_width;
			uint64		byte_off = start_bit >> 3;
			uint32		bit_off = (uint32) (start_bit & 7);

			SIFT_CHECK(sift_vers_v2_decode_slice(pal, hdr.palette_n, hdr.bit_width,
												 hdr.bit_width == 0 ? NULL : packed + byte_off,
												 bit_off, cnt, decoded + pos));
			pos += cnt;
		}
		SIFT_CHECK(pos == nrows);
		SIFT_CHECK(memcmp(rows, decoded, nrows * sizeof(SiftRowVer)) == 0);

		/* Fault check: corrupt header length & out-of-range index */
		SIFT_CHECK(sift_vers_v2_validate(enc, enc_len - 1, nrows) != NULL);
		if (nd == 300)
		{
			uint16		bad = 500;

			memcpy(enc + sift_vers_v2_indices_off(hdr.palette_n), &bad, sizeof(bad));
			SIFT_CHECK(sift_vers_v2_validate(enc, enc_len, nrows) != NULL);
		}
		pfree(enc);
	}
	pfree(rows);
	pfree(decoded);
}

/* --- 2. PJD2 CRC32C Header Extension --- */
static void
test_pjd2_crc(void)
{
	PGAlignedBlock blk1,
				blk2;
	Page		p1 = blk1.data,
				p2 = blk2.data;
	PairJournalPageSummaryV1 sum = {
		.block = 42,
		.next = 43,
		.min_xid = 100,
		.max_xid = 200,
		.nent = 12,
		.jcount = 12,
		.flags = 0,
		.tag_bits = {1, 2, 4, 8}
	};

	/* PJD1 page */
	memset(p1, 0, BLCKSZ);
	((PageHeader) p1)->pd_lower = SizeOfPageHeaderData;
	((PageHeader) p1)->pd_upper = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	((PageHeader) p1)->pd_special = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	SiftPageSetUsed(p1, SIFT_PJDIR_INIT);
	SIFT_PJDIR_PAGE(p1)->head.flags = SIFT_WBUFPAGE_PJDIR;
	SIFT_PJDIR_PAGE(p1)->magic = SIFT_PJDIR_MAGIC;
	SIFT_PJDIR_PAGE(p1)->version = SIFT_PJDIR_VERSION;
	SIFT_CHECK(!sift_pjdir_is_v2(p1));
	sift_pjdir_ents(p1)[0] = sum;
	SiftLaneHead(p1)->nrecs = 1;
	SIFT_CHECK(sift_pjdir_ents(p1)[0].block == 42);

	/* PJD2 page */
	memset(p2, 0, BLCKSZ);
	((PageHeader) p2)->pd_lower = SizeOfPageHeaderData;
	((PageHeader) p2)->pd_upper = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	((PageHeader) p2)->pd_special = BLCKSZ - MAXALIGN(sizeof(SiftPageOpaqueData));
	SiftPageSetUsed(p2, SIFT_PJDIR_V2_INIT);
	SIFT_PJDIR_PAGE(p2)->head.flags = SIFT_WBUFPAGE_PJDIR;
	SIFT_PJDIR_PAGE(p2)->magic = SIFT_PJDIR_V2_MAGIC;
	SIFT_PJDIR_PAGE(p2)->version = SIFT_PJDIR_V2_VERSION;
	SIFT_CHECK(sift_pjdir_is_v2(p2));
	sift_pjdir_ents(p2)[0] = sum;
	SiftLaneHead(p2)->nrecs = 1;
	SiftPageSetUsed(p2, SIFT_PJDIR_V2_INIT + sizeof(sum));
	sift_pjdir_seal(p2);
	SIFT_CHECK(sift_pjdir_crc_ok(p2));

	/* Flip 1 bit in payload -> CRC must fail */
	sift_pjdir_ents(p2)[0].max_xid ^= 1;
	SIFT_CHECK(!sift_pjdir_crc_ok(p2));
	sift_pjdir_ents(p2)[0].max_xid ^= 1;
	SIFT_CHECK(sift_pjdir_crc_ok(p2));

	/* Flip 1 bit in CRC -> CRC must fail */
	SIFT_PJDIR_V2_PAGE(p2)->crc32c ^= 1;
	SIFT_CHECK(!sift_pjdir_crc_ok(p2));
}

/* --- 3. LDEP v2 Base + Bit-Packed Offsets + All-Bypass Header --- */
static void
test_ldep_v2(void)
{
	const uint32 ng = 8;
	const uint32 nfks = 512;
	SiftDerivedListHdr dlh = {.lk_attr_attnum = 2, .lk_key_attnum = {3, 0}};
	uint8		dep_all[1] = {0xFF};
	uint8		dep_none[1] = {0x00};
	SiftDerivedListRefSpan spans[8] = {0};
	StringInfoData ref_data;
	void	   *base_sec,
			   *v2_sec,
			   *bp_base,
			   *bp_v2;
	uint64		base_len = 0,
				v2_len = 0,
				bp_base_len = 0,
				bp_v2_len = 0;

	initStringInfo(&ref_data);
	for (uint32 g = 0; g < ng; g++)
	{
		SiftGranDepsBuf gbuf = {0};
		SiftDerivedGranDeps gd;
		uint64		start = ref_data.len;

		for (uint32 k = 0; k < nfks; k++)
			sift_gran_deps_add_fk(&gbuf, (int64) (100000 + g * 1000 + k * 2));
		(void) sift_gran_deps_finish(&gbuf, &gd);
		appendBinaryStringInfo(&ref_data, (const char *) &gd, sizeof(gd));
		appendBinaryStringInfo(&ref_data, (const char *) gbuf.fks, (int) (gd.n_fks * sizeof(int64)));
		spans[g] = (SiftDerivedListRefSpan) {(uint32) start, (uint32) (ref_data.len - start)};
		pfree(gbuf.fks);
	}

	base_sec = sift_deps_sec_serialize_ver(&dlh, dep_all, spans, ref_data.data, ng,
										 SIFT_LOOKUP_DEPS_VERSION, &base_len, NULL);
	v2_sec = sift_deps_sec_serialize_ver(&dlh, dep_all, spans, ref_data.data, ng,
										 SIFT_LOOKUP_DEPS_VERSION_V2, &v2_len, NULL);
	SIFT_CHECK(sift_deps_sec_validate(base_sec, base_len, ng) == NULL);
	SIFT_CHECK(sift_deps_sec_validate(v2_sec, v2_len, ng) == NULL);

	/* Clustered offsets (10-bit vs 64-bit) -> total section >75% smaller */
	SIFT_CHECKF(v2_len * 4 < base_len, "LDEP v2 expected >75%% smaller, got %llu vs %llu",
				(unsigned long long) v2_len, (unsigned long long) base_len);

	/* Verify intersection parity between packed and fixed64 */
	{
		const SiftLookupDepsSlot *s1 = (const SiftLookupDepsSlot *) ((const char *) base_sec + sizeof(SiftLookupDepsHdr));
		const SiftLookupDepsSlot *s2 = (const SiftLookupDepsSlot *) ((const char *) v2_sec + sizeof(SiftLookupDepsHdr));
		int64		hit_k[1] = {100000 + 250 * 2};
		int64		miss_k[1] = {100000 + 250 * 2 + 1};
		int64		many_miss[12];
		SiftConnKeys q_hit = {.keys = hit_k, .n = 1};
		SiftConnKeys q_miss = {.keys = miss_k, .n = 1};
		SiftConnKeys q_many = {.keys = many_miss, .n = 12};

		for (int i = 0; i < 12; i++)
			many_miss[i] = 100001 + i * 2;
		SIFT_CHECK(s2[0].fk_codec == SIFT_LDEP_CODEC_PACKED_OFF);
		SIFT_CHECK(sift_i64_packed_sets_intersect((const uint8 *) v2_sec + s2[0].fk_off, s2[0].fk_min, s2[0].nfks, &q_hit) ==
				   sift_i64_sets_intersect((const uint8 *) base_sec + s1[0].fk_off, s1[0].nfks, &q_hit));
		SIFT_CHECK(sift_i64_packed_sets_intersect((const uint8 *) v2_sec + s2[0].fk_off, s2[0].fk_min, s2[0].nfks, &q_hit));
		SIFT_CHECK(!sift_i64_packed_sets_intersect((const uint8 *) v2_sec + s2[0].fk_off, s2[0].fk_min, s2[0].nfks, &q_miss));
		SIFT_CHECK(!sift_i64_packed_sets_intersect((const uint8 *) v2_sec + s2[0].fk_off, s2[0].fk_min, s2[0].nfks, &q_many));
	}

	/* Explicit all-bypass header */
	bp_base = sift_deps_sec_serialize_ver(&dlh, dep_none, NULL, NULL, ng,
										SIFT_LOOKUP_DEPS_VERSION, &bp_base_len, NULL);
	bp_v2 = sift_deps_sec_serialize_ver(&dlh, dep_none, NULL, NULL, ng,
										SIFT_LOOKUP_DEPS_VERSION_V2, &bp_v2_len, NULL);
	SIFT_CHECK(sift_deps_sec_validate(bp_base, bp_base_len, ng) == NULL);
	SIFT_CHECK(sift_deps_sec_validate(bp_v2, bp_v2_len, ng) == NULL);
	SIFT_CHECK(bp_v2_len == sizeof(SiftLookupDepsHdr));
	SIFT_CHECK(bp_v2_len < bp_base_len);

	/* Corrupt bit_width in v2 -> rejected */
	{
		const SiftLookupDepsSlot *s2 = (const SiftLookupDepsSlot *) ((const char *) v2_sec + sizeof(SiftLookupDepsHdr));

		((uint8 *) v2_sec)[s2[0].fk_off] = 64;
		SIFT_CHECK(sift_deps_sec_validate(v2_sec, v2_len, ng) != NULL);
	}

	/* Pooled refs v2: round-trip iterator + validation + fault injection */
	{
		const char *strs[3] = {"verbose_tag_0001", "verbose_code_0002", "lbl_a"};
		const uint32 lens[3] = {16, 17, 5};
		uint32		offs[4] = {0, 16, 33, 38};
		uint8		ref_stream[64];
		uint32		rlen = 0;
		const uint64 dir_end = sizeof(SiftLookupDepsHdr) + sizeof(SiftLookupDepsSlot);
		uint64		pad4;
		uint64		pool_off;
		uint64		pool_len;
		uint64		sec_len;
		char	   *psec;
		SiftLookupDepsHdr hdr = {0};
		SiftLookupDepsSlot slot = {0};
		SiftLookupDepsPoolTrailer tr;
		uint32		nstr = 3;
		SiftDepsRefIter it;
		SiftDepsRefRec rec;
		bool		corrupt = false;
		const uint32 *poffs = NULL;
		const char *pbytes = NULL;
		uint32		pnstr = 0;

		/* Ref 0: fk=42, key=("verbose_tag_0001", "verbose_code_0002"), out=("lbl_a", NULL) */
		rlen += ldep_put_svarint(ref_stream + rlen, 42);
		rlen += ldep_put_uvarint(ref_stream + rlen, 1);
		rlen += ldep_put_uvarint(ref_stream + rlen, 2);
		rlen += ldep_put_uvarint(ref_stream + rlen, 3);
		rlen += ldep_put_uvarint(ref_stream + rlen, 0);
		/* Ref 1: fk=17 (negative delta -25), key=("verbose_tag_0001", NULL), out=(NULL, NULL) */
		rlen += ldep_put_svarint(ref_stream + rlen, (int64) ((uint64) 17 - (uint64) 42));
		rlen += ldep_put_uvarint(ref_stream + rlen, 1);
		rlen += ldep_put_uvarint(ref_stream + rlen, 0);
		rlen += ldep_put_uvarint(ref_stream + rlen, 0);
		rlen += ldep_put_uvarint(ref_stream + rlen, 0);

		pad4 = (4 - ((dir_end + rlen) & 3)) & 3;
		pool_off = dir_end + rlen + pad4;
		pool_len = sizeof(uint32) + 4 * sizeof(uint32) + 38;
		sec_len = pool_off + pool_len + sizeof(tr);
		psec = palloc0(sec_len);

		hdr = (SiftLookupDepsHdr) {
			.magic = SIFT_LOOKUP_DEPS_MAGIC,
			.version = SIFT_LOOKUP_DEPS_VERSION_V2,
			.flags = SIFT_LDEP_HDR_HAS_REFS | SIFT_LDEP_HDR_REFS_POOLED,
			.ngranules = 1,
			.directory_off = sizeof(SiftLookupDepsHdr),
			.spec = ((const SiftLookupDepsHdr *) v2_sec)->spec,
			.data_bytes = sec_len - dir_end
		};
		slot = (SiftLookupDepsSlot) {
			.refs_off = (uint32) dir_end,
			.refs_len = rlen,
			.flags = SIFT_LDEP_SLOT_FK_COMPLETE | SIFT_LDEP_SLOT_MAP_COMPLETE | SIFT_LDEP_SLOT_HAS_REFS
		};
		tr = (SiftLookupDepsPoolTrailer) {.pool_off = pool_off, .pool_len = pool_len};

		memcpy(psec, &hdr, sizeof(hdr));
		memcpy(psec + sizeof(hdr), &slot, sizeof(slot));
		memcpy(psec + dir_end, ref_stream, rlen);
		memcpy(psec + pool_off, &nstr, sizeof(nstr));
		memcpy(psec + pool_off + sizeof(uint32), offs, sizeof(offs));
		for (int i = 0; i < 3; i++)
			memcpy(psec + pool_off + sizeof(uint32) + sizeof(offs) + offs[i], strs[i], lens[i]);
		memcpy(psec + pool_off + pool_len, &tr, sizeof(tr));

		SIFT_CHECK(sift_deps_sec_validate(psec, sec_len, 1) == NULL);
		SIFT_CHECK(sift_deps_pool_parse(psec, dir_end, hdr.data_bytes, true, NULL, &pnstr, &poffs, &pbytes) == NULL);
		SIFT_CHECK(pnstr == 3);

		sift_deps_ref_iter_init(&it, psec + slot.refs_off, slot.refs_len, true, 1, pnstr, poffs, pbytes);
		SIFT_CHECK(sift_deps_ref_iter_next(&it, &rec, &corrupt) && !corrupt);
		SIFT_CHECK(rec.fk == 42 && rec.key_len[0] == 16 && memcmp(rec.key[0], strs[0], 16) == 0);
		SIFT_CHECK(rec.key_len[1] == 17 && memcmp(rec.key[1], strs[1], 17) == 0);
		SIFT_CHECK(rec.out_len[0] == 5 && memcmp(rec.out[0], strs[2], 5) == 0 && rec.out_len[1] == PG_UINT32_MAX);
		SIFT_CHECK(sift_deps_ref_iter_next(&it, &rec, &corrupt) && !corrupt);
		SIFT_CHECK(rec.fk == 17 && rec.key_len[0] == 16 && rec.key_len[1] == PG_UINT32_MAX && rec.out_len[0] == PG_UINT32_MAX);
		SIFT_CHECK(!sift_deps_ref_iter_next(&it, &rec, &corrupt) && !corrupt);

		/* Fault injection: out-of-range string ID -> rejected */
		((uint8 *) psec)[dir_end + 1] = 9;
		SIFT_CHECK(sift_deps_sec_validate(psec, sec_len, 1) != NULL);
		((uint8 *) psec)[dir_end + 1] = 1;
		SIFT_CHECK(sift_deps_sec_validate(psec, sec_len, 1) == NULL);

		/* Fault injection: non-monotonic pool offset -> rejected */
		offs[1] = 35;
		memcpy(psec + pool_off + sizeof(uint32), offs, sizeof(offs));
		SIFT_CHECK(sift_deps_sec_validate(psec, sec_len, 1) != NULL);
		offs[1] = 16;
		memcpy(psec + pool_off + sizeof(uint32), offs, sizeof(offs));
		SIFT_CHECK(sift_deps_sec_validate(psec, sec_len, 1) == NULL);

		/* Fault injection: v1 header with REFS_POOLED flag -> rejected */
		hdr.version = SIFT_LOOKUP_DEPS_VERSION;
		memcpy(psec, &hdr, sizeof(hdr));
		SIFT_CHECK(sift_deps_sec_validate(psec, sec_len, 1) != NULL);

		pfree(psec);
	}

	pfree(base_sec);
	pfree(v2_sec);
	pfree(bp_base);
	pfree(bp_v2);
	pfree(ref_data.data);
}

/* --- 4. SMP2 Tagged Singleton Granule Encoding --- */
typedef struct HitList
{
	int64		members[256];
	uint32		grans[256];
	uint32		n;
} HitList;

static void
collect_hit(void *arg, int64 member, uint32 gidx)
{
	HitList    *hl = arg;

	if (hl->n < lengthof(hl->members))
	{
		hl->members[hl->n] = member;
		hl->grans[hl->n] = gidx;
		hl->n++;
	}
}

static void
test_smp2(void)
{
	SiftScopePartMapEntry part = {.part_gen = 1, .base_granule_idx = 0, .ngranules = 64};
	uint64		pid = 7;
	SiftScopePoolBudget budget = {.limit = 16 << 20};
	SiftMpostAcc a1,
				a2;
	SiftScopePool p1,
				p2;
	SiftScopeSection s1 = {0},
				s2 = {0};

	/* 1. Round-trip + byte-size reduction on singleton + multi-granule members */
	sift_mpost_init(&a1, CurrentMemoryContext, &budget);
	sift_mpost_init(&a2, CurrentMemoryContext, &budget);
	for (int64 m = 1; m <= 2000; m++)
	{
		uint32		g = (uint32) (m % 64);

		sift_mpost_note(&a1, pid, m, g);
		sift_mpost_note(&a2, pid, m, g);
	}
	/* Multi-granule run + bitmap members */
	for (uint32 g = 0; g < 10; g++)
	{
		sift_mpost_note(&a1, pid, 5000, g);
		sift_mpost_note(&a2, pid, 5000, g);
	}
	for (uint32 g = 0; g < 64; g += 2)
	{
		sift_mpost_note(&a1, pid, 6000, g);
		sift_mpost_note(&a2, pid, 6000, g);
	}
	sift_scpool_init(&p1, CurrentMemoryContext, SIFT_SCOPE_POOL_INLINE);
	sift_scpool_init(&p2, CurrentMemoryContext, SIFT_SCOPE_POOL_INLINE);
	sift_mpost_finish_ver(&a1, &part, &pid, 1, false, &p1, &s1);
	sift_mpost_finish_ver(&a2, &part, &pid, 1, true, &p2, &s2);
	SIFT_CHECK(sift_mpost_check(&s1));
	SIFT_CHECK(sift_mpost_check(&s2));
	SIFT_CHECKF(s2.len < s1.len, "SMP2 expected smaller than SMP1 (%llu vs %llu)",
				(unsigned long long) s2.len, (unsigned long long) s1.len);

	/* Exact lookup parity between SMP1 and SMP2 */
	{
		SiftScopeMeta m1 = {.member_postings = s1};
		SiftScopeMeta m2 = {.member_postings = s2};
		int64		probes[4] = {17, 1999, 5000, 6000};
		bool		c1 = false,
					c2 = false;
		HitList		h1 = {0},
					h2 = {0};

		sift_mpost_lookup_parts(&m1, &part, &pid, 1, probes, 4, &c1, collect_hit, &h1);
		sift_mpost_lookup_parts(&m2, &part, &pid, 1, probes, 4, &c2, collect_hit, &h2);
		SIFT_CHECK(c1 && c2);
		SIFT_CHECK(h1.n == h2.n && h1.n == 1 + 1 + 10 + 32);
		SIFT_CHECK(memcmp(h1.members, h2.members, h1.n * sizeof(int64)) == 0);
		SIFT_CHECK(memcmp(h1.grans, h2.grans, h1.n * sizeof(uint32)) == 0);
	}
	sift_scpool_close(&p1);
	sift_scpool_close(&p2);
	sift_mpost_close(&a1);
	sift_mpost_close(&a2);

	/* 2. Exact-to-coarse avoidance: for 64 granules (budget = 64 KiB), 20000 singletons in g=32..63 fit SMP2 (~40 KiB) but overflow SMP1 (~80 KiB) */
	{
		SiftScopePartMapEntry small_part = {.part_gen = 2, .base_granule_idx = 0, .ngranules = 64};
		SiftMemberPostHdr h1,
					h2;
		SiftMemberPostPart pp1,
					pp2;

		sift_mpost_init(&a1, CurrentMemoryContext, &budget);
		sift_mpost_init(&a2, CurrentMemoryContext, &budget);
		for (int64 m = 1; m <= 20000; m++)
		{
			uint32		g = (uint32) (32 + (m % 32));

			sift_mpost_note(&a1, pid, m, g);
			sift_mpost_note(&a2, pid, m, g);
		}
		sift_scpool_init(&p1, CurrentMemoryContext, SIFT_SCOPE_POOL_INLINE);
		sift_scpool_init(&p2, CurrentMemoryContext, SIFT_SCOPE_POOL_INLINE);
		sift_mpost_finish_ver(&a1, &small_part, &pid, 1, false, &p1, &s1);
		sift_mpost_finish_ver(&a2, &small_part, &pid, 1, true, &p2, &s2);
		sift_scope_bytes_read(&s1, 0, sizeof(h1), &h1);
		sift_scope_bytes_read(&s2, 0, sizeof(h2), &h2);
		sift_scope_bytes_read(&s1, h1.parts_off, sizeof(pp1), &pp1);
		sift_scope_bytes_read(&s2, h2.parts_off, sizeof(pp2), &pp2);
		SIFT_CHECK((pp1.flags & SIFT_MPOST_PART_COARSE) != 0);
		SIFT_CHECK((pp2.flags & SIFT_MPOST_PART_COARSE) == 0);
		sift_scpool_close(&p1);
		sift_scpool_close(&p2);
		sift_mpost_close(&a1);
		sift_mpost_close(&a2);
	}
}

int
main(void)
{
	pgshim_reset();
	test_compact_sec_vers();
	test_pjd2_crc();
	test_ldep_v2();
	test_smp2();
	return 0;
}
