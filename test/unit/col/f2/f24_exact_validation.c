/*
 * test/unit/col/f2/f24_exact_validation.c - fault-injection tests for Format 2.4
 * exact incremental-refresh validation:
 *   1. cube/mpost_read.c: member absence vs malformed payload, coverage only after validation,
 *      and merge/refresh-merge rejection of corrupt postings.
 *   2. lookup/deps.c: strict codec enumeration (0, 1, 3; reject 2 and unknown),
 *      derived-list spec cross-check, and closed bypass short-circuit.
 *   3. scope/lineage.c: exact byte consumption, known flag masks, event ordering,
 *      and flag/count consistency.
 */
#include "postgres.h"

#undef printf
#undef fprintf
#undef snprintf
#undef qsort

#include "test/common/check.h"
#include "test/common/cube.h"
#include "test/common/pgshim.h"

#include "col/f2/cube/int.h"
#include "col/f2/ffi.h"
#include "col/f2/meta.h"
#include "col/skip/skip.h"
#include "col/f2/journal.h"
#include "core/cachebudget.h"
#include "storage/fd.h"

static inline uint64
sift_kj_make_spec(AttrNumber lk_attr, AttrNumber key0, AttrNumber key1)
{
	return (SIFT_KJ_SPEC_ENC_TAG << 48) |
		((uint64) (uint16) lk_attr << 32) |
		((uint64) (uint16) key0 << 16) |
		(uint64) (uint16) key1;
}


#define SIFT_LOOKUP_DEPS_VERSION	UINT16_C(1)
#define SIFT_LDEP_CODEC_BLOOM_ONLY	UINT16_C(3)

volatile sig_atomic_t InterruptPending = false;
int			temp_file_limit = -1;

void
ProcessInterrupts(void)
{
}


Size
sift_mem_budget_bytes(SiftBudgetClass cls, int nparticipants, int noperators)
{
	(void) cls;
	return (Size) (32 << 20) / Max(nparticipants * noperators, 1);
}

uint64
sift_scope_inline_pool_cap(uint64 maint_eighth)
{
	return maint_eighth;
}

typedef struct TestHitVec
{
	int64		member[32];
	uint32		gidx[32];
	uint32		n;
} TestHitVec;

static void
test_hit_cb(void *arg, int64 member, uint32 gidx)
{
	TestHitVec *v = arg;

	if (v->n < 32)
	{
		v->member[v->n] = member;
		v->gidx[v->n] = gidx;
	}
	v->n++;
}

static void
build_valid_mpost(SiftScopePool *pool, SiftScopeSection *sec,
				  SiftScopePartMapEntry parts[2], uint64 part_ids[2])
{
	const MemberNote notes[] = {{10, 100, 0}, {10, 100, 2}, {10, 200, 1}, {10, 300, 3}, {20, 400, 4}, {20, 500, 6}};

	parts[0] = (SiftScopePartMapEntry) {.part_gen = 11, .base_granule_idx = 0, .ngranules = 4};
	parts[1] = (SiftScopePartMapEntry) {.part_gen = 12, .base_granule_idx = 4, .ngranules = 4};
	part_ids[0] = 10;
	part_ids[1] = 20;

	sift_test_pool_init(pool, SIFT_SCOPE_POOL_INLINE);
	sift_test_mpost_build(parts, part_ids, 2, notes, lengthof(notes), true, pool, sec);
}

static void
assert_mpost_rejected(const char *label, const char *buf, uint64 len,
					  const SiftScopePartMapEntry *parts, const uint64 *part_ids, uint32 nparts)
{
	SiftScopeSection bad_sec = {.p = buf, .len = len};
	SiftScopeMeta old = {0};
	bool		covered[2] = {false, false};
	TestHitVec	hits = {0};
	const int64 query[4] = {100, 150, 300, 400};

	old.member_postings = bad_sec;
	SIFT_CHECKF(!sift_test_mpost_check(&bad_sec), "%s: sift_mpost_check must reject", label);
	SIFT_CHECKF(!sift_mpost_lookup_parts(&old, parts, part_ids, nparts, query, 4, covered, test_hit_cb, &hits),
				"%s: sift_mpost_lookup_parts must return false", label);
	SIFT_CHECKF(!covered[0] && !covered[1], "%s: no partition may be marked covered on rejection", label);
	SIFT_CHECKF(hits.n == 0, "%s: no hits may be emitted on rejection (got %u)", label, hits.n);
}

static void
test_mpost_validation(void)
{
	SiftScopePool pool;
	SiftScopeSection sec = {0};
	SiftScopePartMapEntry parts[2];
	uint64		part_ids[2];
	SiftScopeMeta old = {0};
	bool		covered[2] = {false, false};
	TestHitVec	hits = {0};
	const int64 query[4] = {100, 150, 300, 400};
	char	   *copy;
	SiftMemberPostHdr hdr;
	SiftMemberPostPart *pp;
	SiftMemberPostBlock *pb;

	build_valid_mpost(&pool, &sec, parts, part_ids);
	SIFT_CHECK(sec.len > sizeof(SiftMemberPostHdr));
	SIFT_CHECK(sift_test_mpost_check(&sec));

	/* Valid lookup distinguishes absent member 150 from present members cleanly. */
	old.member_postings = sec;
	SIFT_CHECK(sift_mpost_lookup_parts(&old, parts, part_ids, 2, query, 4, covered, test_hit_cb, &hits));
	SIFT_CHECK(covered[0] && covered[1]);
	SIFT_CHECK(hits.n == 4);
	SIFT_CHECK(hits.member[0] == 100 && hits.gidx[0] == 0);
	SIFT_CHECK(hits.member[1] == 100 && hits.gidx[1] == 2);
	SIFT_CHECK(hits.member[2] == 300 && hits.gidx[2] == 3);
	SIFT_CHECK(hits.member[3] == 400 && hits.gidx[3] == 4);

	copy = palloc(sec.len + 16);

	/* 1. Truncated payload on second partition: partition 1 must NOT become covered or emit hits. */
	memcpy(copy, sec.p, sec.len);
	memcpy(&hdr, copy, sizeof(hdr));
	pb = (SiftMemberPostBlock *) (copy + hdr.blocks_off);
	pb[1].data_len -= 1;
	assert_mpost_rejected("mpost_truncated_part2_block", copy, sec.len, parts, part_ids, 2);

	/* 2. Truncated varint inside block (unterminated continuation byte). */
	memcpy(copy, sec.p, sec.len);
	memcpy(&hdr, copy, sizeof(hdr));
	pb = (SiftMemberPostBlock *) (copy + hdr.blocks_off);
	copy[hdr.data_off + pb[0].data_off + pb[0].data_len - 1] |= (char) 0x80;
	assert_mpost_rejected("mpost_truncated_varint", copy, sec.len, parts, part_ids, 2);

	/* 3. Trailing unconsumed byte inside block. */
	memcpy(copy, sec.p, sec.len);
	memcpy(&hdr, copy, sizeof(hdr));
	pb = (SiftMemberPostBlock *) (copy + hdr.blocks_off);
	pb[1].data_len += 1;
	assert_mpost_rejected("mpost_trailing_block_byte", copy, sec.len + 1, parts, part_ids, 2);

	/* 4. Unknown partition flag bit. */
	memcpy(copy, sec.p, sec.len);
	memcpy(&hdr, copy, sizeof(hdr));
	pp = (SiftMemberPostPart *) (copy + hdr.parts_off);
	pp[0].flags |= (uint16) 0x0080;
	assert_mpost_rejected("mpost_unknown_part_flag", copy, sec.len, parts, part_ids, 2);

	/* 5. Non-zero header reserved field. */
	memcpy(copy, sec.p, sec.len);
	((SiftMemberPostHdr *) copy)->reserved = 1;
	assert_mpost_rejected("mpost_nonzero_hdr_reserved", copy, sec.len, parts, part_ids, 2);

	/* 6. Refresh-merge and merge-sources reject malformed postings without emitting output. */
	{
		SiftScopeMeta bad_old = {0};
		SiftScopeMeta fresh = {0};
		SiftRefreshJob rjob = {0};
		SiftScopePool out_pool;
		SiftScopeSection out_sec = {0};
		SiftScopeMergeJob mjob = {0};
		SiftScopeMergeSrc msrc = {0};
		SiftScopeBuildSpec mspec = {0};

		memcpy(copy, sec.p, sec.len);
		memcpy(&hdr, copy, sizeof(hdr));
		pb = (SiftMemberPostBlock *) (copy + hdr.blocks_off);
		pb[0].data_len -= 1;

		bad_old.member_postings = (SiftScopeSection) {.p = copy, .len = sec.len};
		rjob.parts = parts;
		rjob.part_ids = part_ids;
		rjob.nparts = 2;
		sift_test_pool_init(&out_pool, SIFT_SCOPE_POOL_INLINE);
		SIFT_CHECK(!sift_mpost_refresh_merge(&bad_old, &fresh, &rjob, &out_pool, &out_sec));
		SIFT_CHECK(out_sec.len == 0);
		sift_scpool_close(&out_pool);

		msrc.meta = &bad_old;
		mjob.src = &msrc;
		mjob.nsrc = 1;
		mjob.parts = parts;
		mjob.part_ids = part_ids;
		mjob.nparts = 2;
		mjob.spec = &mspec;
		sift_test_pool_init(&out_pool, SIFT_SCOPE_POOL_INLINE);
		SIFT_CHECK(!sift_mpost_merge_sources(&mjob, &out_pool, &out_sec));
		SIFT_CHECK(out_sec.len == 0);
		sift_scpool_close(&out_pool);
	}

	pfree(copy);
	sift_scpool_close(&pool);
}

static void
close_pool(void *arg)
{
	sift_scpool_close(arg);
}

/* The caller needs the file no more, so closing the pool ends well also on a full disk */
static void
test_pool_close_on_full_disk(void)
{
	const MemberNote note = {10, 100, 0};
	SiftScopePartMapEntry part = {.part_gen = 11, .base_granule_idx = 0, .ngranules = 4};
	uint64		part_id = 10;
	SiftScopePool pool;
	SiftScopeSection sec;

	sift_test_pool_init(&pool, 1);
	sift_test_mpost_build(&part, &part_id, 1, &note, 1, true, &pool, &sec);
	SIFT_CHECKF(pgshim_buffile_live() == 1, "the pool has a file (%zu)", pgshim_buffile_live());
	pgshim_buffile_close_raises = true;
	SIFT_CHECKF(pgshim_try(close_pool, &pool), "closing the pool raised: %s", pgshim_errmsg);
	pgshim_buffile_close_raises = false;
	SIFT_CHECKF(pgshim_buffile_live() == 0, "the file is closed (%zu)", pgshim_buffile_live());
}

static void
test_ldep_validation(void)
{
	SiftDerivedListHdr dlh = {0};
	uint8		dep_bits[1] = {0x01};	/* granule 0 dependent, granule 1 bypass */
	SiftGranDepsBuf gbuf = {0};
	SiftDerivedGranDeps gd;
	SiftDerivedListRefSpan spans[2] = {{0}, {0}};
	char		ref_buf[256] = {0};
	uint64		off = 0;
	uint64		dlen = 0;
	bool		has_refs = false;
	char	   *sec;
	char	   *copy;
	uint64		expected_spec;
	uint64		wrong_spec;
	SiftDerivedListPart dlp = {0};
	SiftLookupDirtyView dirty = {0};
	int64		dirty_miss[1] = {999};
	int64		dirty_hit[1] = {42};
	uint64		refs_off = 0;
	bool		corrupt = false;
	SiftLookupDepsHdr *dh;
	SiftLookupDepsSlot *slots;

	SiftLookupDepsWriter *w;
	SiftSecInput sec_in = {0};
	uint32		saved_ver = sift_format_version;

	dlh.lk_attr_attnum = 2;
	dlh.lk_key_attnum[0] = 3;
	dlh.lk_key_attnum[1] = 0;
	dlh.n_out = 1;
	expected_spec = sift_kj_make_spec(2, 3, 0);
	wrong_spec = sift_kj_make_spec(2, 4, 0);

	sift_gran_deps_add_fk(&gbuf, 42);
	sift_gran_deps_add_map(&gbuf, 7777);
	(void) sift_gran_deps_finish(&gbuf, &gd);
	/* Append 16 dummy ref bytes so slot 0 has HAS_REFS. */
	memset(ref_buf, 0x5A, 16);
	off = 16;

	sift_format_version = SIFT_F2_FMT_2_3;
	w = sift_deps_writer_begin(2, &dlh, 64 << 10);
	sift_deps_writer_add(w, 0, &gd, gbuf.fks, gbuf.maps, ref_buf, (uint32) off);
	sift_deps_writer_finish(w, 2, NULL, &sec_in, &has_refs);
	sift_format_version = saved_ver;
	pfree(gbuf.fks);
	pfree(gbuf.maps);
	sec = (char *) sec_in.data;
	dlen = sec_in.len;
	(void) spans;
	SIFT_CHECK(sec != NULL && dlen >= sizeof(SiftLookupDepsHdr) + 2 * sizeof(SiftLookupDepsSlot));
	SIFT_CHECK(has_refs);
	SIFT_CHECK(sift_deps_sec_validate(sec, dlen, 2) == NULL);
	SIFT_CHECK(sift_deps_sec_validate_spec(sec, dlen, 2, expected_spec) == NULL);

	/* Positive pruning checks. */
	dlp.hdr = dlh;
	dlp.dependent = dep_bits;
	dlp.deps_v2_hdr = (const SiftLookupDepsHdr *) sec;
	dlp.deps_v2_slots = (const SiftLookupDepsSlot *) (sec + sizeof(SiftLookupDepsHdr));
	dlp.deps_v2_data = sec;
	dlp.deps_v2_len = dlen;

	dirty.entity_exact = true;
	dirty.lookup_unchanged = true;
	dirty.entity_ids = (SiftConnKeys) {.keys = dirty_miss, .n = 1};
	SIFT_CHECK(sift_lookup_deps_pruned(&dlp, 0, &dirty, &refs_off, &corrupt) && !corrupt);
	SIFT_CHECK(sift_lookup_deps_pruned(&dlp, 1, &dirty, &refs_off, &corrupt) && !corrupt);
	dirty.entity_ids = (SiftConnKeys) {.keys = dirty_hit, .n = 1};
	SIFT_CHECK(!sift_lookup_deps_pruned(&dlp, 0, &dirty, &refs_off, &corrupt) && !corrupt);

	copy = palloc(dlen);
	dlp.deps_v2_hdr = (const SiftLookupDepsHdr *) copy;
	dlp.deps_v2_slots = (const SiftLookupDepsSlot *) (copy + sizeof(SiftLookupDepsHdr));
	dlp.deps_v2_data = copy;

	/* 1. Codec 2 rejected on v1 (fk_codec) and always rejected for map_codec; codec 4 rejected; codec 3 accepted when valid. */
	memcpy(copy, sec, dlen);
	((SiftLookupDepsHdr *) copy)->version = SIFT_LOOKUP_DEPS_VERSION;
	slots = (SiftLookupDepsSlot *) (copy + sizeof(SiftLookupDepsHdr));
	slots[0].fk_codec = 2;
	SIFT_CHECK(sift_deps_sec_validate(copy, dlen, 2) != NULL);
	SIFT_CHECK(!sift_lookup_deps_pruned(&dlp, 0, &dirty, &refs_off, &corrupt) && corrupt);

	memcpy(copy, sec, dlen);
	slots = (SiftLookupDepsSlot *) (copy + sizeof(SiftLookupDepsHdr));
	slots[0].map_codec = 2;
	SIFT_CHECK(sift_deps_sec_validate(copy, dlen, 2) != NULL);
	SIFT_CHECK(!sift_lookup_deps_pruned(&dlp, 0, &dirty, &refs_off, &corrupt) && corrupt);

	memcpy(copy, sec, dlen);
	slots = (SiftLookupDepsSlot *) (copy + sizeof(SiftLookupDepsHdr));
	slots[0].fk_codec = 4;
	SIFT_CHECK(sift_deps_sec_validate(copy, dlen, 2) != NULL);
	SIFT_CHECK(!sift_lookup_deps_pruned(&dlp, 0, &dirty, &refs_off, &corrupt) && corrupt);

	/* Valid codec 3 (BLOOM_ONLY) with fk_off == 0 is accepted. */
	memcpy(copy, sec, dlen);
	slots = (SiftLookupDepsSlot *) (copy + sizeof(SiftLookupDepsHdr));
	slots[0].fk_codec = SIFT_LDEP_CODEC_BLOOM_ONLY;
	slots[0].fk_off = 0;
	SIFT_CHECK(sift_deps_sec_validate_spec(copy, dlen, 2, expected_spec) == NULL);

	/* 2. Spec ID mismatch rejected by validator AND by sift_lookup_deps_pruned (even on bypass slot 1!). */
	memcpy(copy, sec, dlen);
	dh = (SiftLookupDepsHdr *) copy;
	dh->spec = wrong_spec;
	SIFT_CHECK(sift_deps_sec_validate_spec(copy, dlen, 2, expected_spec) != NULL);
	SIFT_CHECK(!sift_lookup_deps_pruned(&dlp, 0, &dirty, &refs_off, &corrupt) && corrupt);
	SIFT_CHECK(!sift_lookup_deps_pruned(&dlp, 1, &dirty, &refs_off, &corrupt) && corrupt);

	/* 3. Bypass short-circuit abuse: BYPASS flag on dependent slot with refs/fks rejected! */
	memcpy(copy, sec, dlen);
	slots = (SiftLookupDepsSlot *) (copy + sizeof(SiftLookupDepsHdr));
	slots[0].flags |= SIFT_LDEP_SLOT_BYPASS;
	SIFT_CHECK(sift_deps_sec_validate(copy, dlen, 2) != NULL);
	SIFT_CHECK(!sift_lookup_deps_pruned(&dlp, 0, &dirty, &refs_off, &corrupt) && corrupt);

	/* 4. Bypass slot contradicting derived-list dependent bitmap rejected! */
	memcpy(copy, sec, dlen);
	dep_bits[0] = 0x03;			/* mark granule 1 dependent in derived-list bitmap */
	SIFT_CHECK(!sift_lookup_deps_pruned(&dlp, 1, &dirty, &refs_off, &corrupt) && corrupt);
	dep_bits[0] = 0x01;

	pfree(copy);
	pfree(sec);
}

static size_t
build_valid_lineage(char *buf, size_t cap)
{
	SiftLineageLogHdr hdr = {
		.magic = SIFT_LINEAGE_MAGIC,
		.version = SIFT_LINEAGE_VERSION,
		.nevents = 2,
		.next_seq = 3
	};
	SiftLineageEventHdr ev0 = {
		.seq = 1,
		.base_manifest_version = 10,
		.part_id = 1,
		.flags = SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP,
		.nold = 1,
		.nnew = 1,
		.nmap = 1
	};
	SiftLineagePartRef p0_old = {.part_gen = 1, .ngranules = 2, .nrows = 100};
	SiftLineagePartRef p0_new = {.part_gen = 2, .ngranules = 2, .nrows = 100};
	SiftLineageGranMap gm0 = {.old_gen = 1, .old_granule = 0, .ngranules = 2, .new_gen = 2, .new_granule = 0};

	SiftLineageEventHdr ev1 = {
		.seq = 2,
		.base_manifest_version = 11,
		.part_id = 1,
		.flags = SIFT_LINEAGE_F_FOLDED_DEL | SIFT_LINEAGE_F_FOLDED_DELTA,
		.nold = 1,
		.nnew = 1,
		.nmap = 0,
		.nfolded_del = 1,
		.nfolded_upd = 1
	};
	SiftLineagePartRef p1_old = {.part_gen = 2, .ngranules = 2, .nrows = 100, .ndead = 1};
	SiftLineagePartRef p1_new = {.part_gen = 3, .ngranules = 2, .nrows = 99};
	SiftLineageFoldedRow fr[2] = {
		{.old_gen = 2, .tid = 10, .old_granule = 0, .old_row = 1, .flags = SIFT_LINEAGE_ROW_DEL},
		{.old_gen = 2, .tid = 11, .old_granule = 0, .old_row = 2, .flags = SIFT_LINEAGE_ROW_DELTA}
	};
	size_t		off = 0;

	memcpy(buf + off, &hdr, sizeof(hdr));
	off += sizeof(hdr);
	memcpy(buf + off, &ev0, sizeof(ev0));
	off += sizeof(ev0);
	memcpy(buf + off, &p0_old, sizeof(p0_old));
	off += sizeof(p0_old);
	memcpy(buf + off, &p0_new, sizeof(p0_new));
	off += sizeof(p0_new);
	memcpy(buf + off, &gm0, sizeof(gm0));
	off += sizeof(gm0);
	memcpy(buf + off, &ev1, sizeof(ev1));
	off += sizeof(ev1);
	memcpy(buf + off, &p1_old, sizeof(p1_old));
	off += sizeof(p1_old);
	memcpy(buf + off, &p1_new, sizeof(p1_new));
	off += sizeof(p1_new);
	memcpy(buf + off, fr, sizeof(fr));
	off += sizeof(fr);
	SIFT_CHECK(off <= cap);
	return off;
}

static void
assert_lineage_rejected(const char *label, char *buf, uint64 len)
{
	SiftLineageLog log;

	SIFT_CHECKF(!sift_f2s_lineage_parse_bytes(buf, len, &log), "%s: expected lineage parse failure", label);
	SIFT_CHECKF(log.nevents == 0 && log.events == NULL && log.raw == NULL,
				"%s: failed parse must leave log zeroed", label);
}

static void
test_lineage_validation(void)
{
	char		valid[1024] = {0};
	char		mut[1024] = {0};
	size_t		len = build_valid_lineage(valid, sizeof(valid));
	SiftLineageLog log;
	size_t		ev0_off = sizeof(SiftLineageLogHdr);
	size_t		ev1_off = ev0_off + sizeof(SiftLineageEventHdr) + 2 * sizeof(SiftLineagePartRef) + sizeof(SiftLineageGranMap);
	size_t		fr_off = ev1_off + sizeof(SiftLineageEventHdr) + 2 * sizeof(SiftLineagePartRef);

	/* Positive: valid 2-event log parses cleanly. */
	SIFT_CHECK(sift_f2s_lineage_parse_bytes(valid, len, &log));
	SIFT_CHECK(log.nevents == 2);
	pfree(log.events);

	/* Positive: empty 0-event log of exact header size parses cleanly. */
	{
		SiftLineageLogHdr empty = {.magic = SIFT_LINEAGE_MAGIC, .version = SIFT_LINEAGE_VERSION, .nevents = 0, .next_seq = 1};

		memcpy(mut, &empty, sizeof(empty));
		SIFT_CHECK(sift_f2s_lineage_parse_bytes(mut, sizeof(empty), &log));
		SIFT_CHECK(log.nevents == 0);
		/* Empty log with trailing byte rejected. */
		assert_lineage_rejected("lineage_empty_trailing_byte", mut, sizeof(empty) + 1);
	}

	/* 1. Truncated payload. */
	memcpy(mut, valid, len);
	assert_lineage_rejected("lineage_truncated", mut, len - 1);

	/* 2. Trailing unconsumed bytes. */
	memcpy(mut, valid, len);
	mut[len] = 0;
	assert_lineage_rejected("lineage_trailing_byte", mut, len + 1);

	/* 3. Unknown event flag bit. */
	memcpy(mut, valid, len);
	((SiftLineageEventHdr *) (mut + ev0_off))->flags |= (UINT32_C(1) << 15);
	assert_lineage_rejected("lineage_unknown_ev_flag", mut, len);

	/* 4. Event ordering: non-increasing seq and seq >= next_seq. */
	memcpy(mut, valid, len);
	((SiftLineageEventHdr *) (mut + ev1_off))->seq = 1;
	assert_lineage_rejected("lineage_duplicate_seq", mut, len);

	memcpy(mut, valid, len);
	((SiftLineageEventHdr *) (mut + ev1_off))->seq = 3;
	assert_lineage_rejected("lineage_seq_ge_next_seq", mut, len);

	/* 5. Flag/count consistency: PURE combined with FOLDED_DEL. */
	memcpy(mut, valid, len);
	((SiftLineageEventHdr *) (mut + ev0_off))->flags |= SIFT_LINEAGE_F_FOLDED_DEL;
	assert_lineage_rejected("lineage_pure_with_folded_flag", mut, len);

	/* 6. Flag/count consistency: nmap > 0 without GRANULE_MAP flag. */
	memcpy(mut, valid, len);
	((SiftLineageEventHdr *) (mut + ev0_off))->flags &= ~SIFT_LINEAGE_F_GRANULE_MAP;
	assert_lineage_rejected("lineage_nmap_without_flag", mut, len);

	/* 7. Flag/count consistency: nfolded_del > 0 without FOLDED_DEL flag. */
	memcpy(mut, valid, len);
	((SiftLineageEventHdr *) (mut + ev1_off))->flags &= ~SIFT_LINEAGE_F_FOLDED_DEL;
	assert_lineage_rejected("lineage_ndel_without_flag", mut, len);

	/* 8. Folded row flag mask and count mismatch. */
	memcpy(mut, valid, len);
	((SiftLineageFoldedRow *) (mut + fr_off))[0].flags |= (UINT16_C(1) << 5);
	assert_lineage_rejected("lineage_bad_row_flag", mut, len);

	memcpy(mut, valid, len);
	((SiftLineageFoldedRow *) (mut + fr_off))[1].flags = SIFT_LINEAGE_ROW_DEL;
	assert_lineage_rejected("lineage_row_count_mismatch", mut, len);
}

int
main(void)
{
	test_mpost_validation();
	test_pool_close_on_full_disk();
	test_ldep_validation();
	test_lineage_validation();
	return sift_check_summary();
}
