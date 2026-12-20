/*
 * col/f2/format_test.c - test-only helpers for Format 2.0 / 2.1 versioning, capability bits and mixed-part compatibility.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "col/f2/test_int.h"
#include "col/f2/part/format.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/manifest/source.h"

PG_FUNCTION_INFO_V1(sift_test_f2_upgrade_format);
PG_FUNCTION_INFO_V1(sift_test_f2_meta_caps);
PG_FUNCTION_INFO_V1(sift_test_f2_unallocated_compat_bit);
PG_FUNCTION_INFO_V1(sift_test_f2_part_versions);
PG_FUNCTION_INFO_V1(sift_test_f23_section_known);
PG_FUNCTION_INFO_V1(sift_test_f23_part_meta);
PG_FUNCTION_INFO_V1(sift_test_f2_set_meta_flags);
PG_FUNCTION_INFO_V1(sift_test_f2_clear_meta_flags);
PG_FUNCTION_INFO_V1(sift_test_f2_corrupt_cost_synopsis);
PG_FUNCTION_INFO_V1(sift_test_source_pages);

Datum
sift_test_source_pages(PG_FUNCTION_ARGS)
{
	Relation rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftStructRead read;
	SiftSourceCursor cursor;
	SiftSourcePage page;
	int count = 0;
	int pages = 0;

	sift_struct_read_begin(rel, &read);
	PG_TRY();
	{
		SiftPartitionEntry entry;
		int n;
		const SiftPartDesc *expected = f2t_find_parts(rel, fcinfo, 1, 2, &n, &entry);

		sift_source_begin(&cursor, &entry);
		while (sift_source_next(rel, &entry, &cursor, &page))
		{
			SIFT_INVARIANT(page.first == count && page.n > 0 && page.n <= lengthof(page.parts) && count + page.n <= n &&
						   memcmp(expected + count, page.parts, page.n * sizeof(*expected)) == 0, "match the captured part list");
			count += page.n;
			pages++;
		}
		SIFT_INVARIANT(count == n, "read all live descriptors");
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	index_close(rel, NoLock);
	return f2t_record_result(fcinfo, (Datum[]) {Int32GetDatum(count), Int32GetDatum(pages), Int32GetDatum(cursor.depth)}, (bool[3]) {0});
}

/* (rel, target_minor, add_compat_flags): monotonically upgrades format_minor and returns 'major.minor' */
Datum
sift_test_f2_upgrade_format(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, ShareUpdateExclusiveLock);
	int32		target_minor = PG_GETARG_INT32(1);
	int64		add_flags = PG_GETARG_INT64(2);
	SiftColMetaPageData m;

	if (target_minor < 0 || target_minor > UINT16_MAX)
	{
		relation_close(rel, ShareUpdateExclusiveLock);
		ereport(ERROR, (errcode(ERRCODE_INVALID_PARAMETER_VALUE),
						errmsg("sift: invalid target_minor %d", target_minor)));
	}
	sift_col_meta_upgrade_minor(rel, (uint16) target_minor, (uint64) add_flags);
	m = sift_col_meta_read(rel);
	relation_close(rel, ShareUpdateExclusiveLock);
	PG_RETURN_TEXT_P(cstring_to_text(psprintf("%u.%u", m.common.format_major, m.common.format_minor)));
}

/* (rel): returns (format_major, format_minor, compat_flags, ro_compat_flags) from block 0 */
Datum
sift_test_f2_meta_caps(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftColMetaPageData m = sift_col_meta_read(rel);
	Datum		v[4] = {
		Int32GetDatum(m.common.format_major),
		Int32GetDatum(m.common.format_minor),
		Int64GetDatum((int64) m.common.compat_flags),
		Int64GetDatum((int64) m.common.ro_compat_flags)
	};
	bool		n[4] = {false, false, false, false};

	relation_close(rel, AccessShareLock);
	return f2t_record_result(fcinfo, v, n);
}

/* (): the lowest capability bit this release has not allocated */
Datum
sift_test_f2_unallocated_compat_bit(PG_FUNCTION_ARGS)
{
	uint64		free_bits = ~SIFT_KNOWN_COMPAT_MASK;

	PG_RETURN_INT64((int64) (free_bits & -free_bits));
}

typedef void (*FormatPartCb) (Relation rel, const SiftPartDesc *d, SiftPart *p, ReturnSetInfo *rsi);

static void
scan_live_parts(FunctionCallInfo fcinfo, FormatPartCb cb)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	ReturnSetInfo *rsi = f2t_srf_begin(fcinfo);
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);

	for (int i = 0; i < mr.n; i++)
	{
		const SiftPartitionEntry *e = &mr.entries[i];
		int			np = 0;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);

		/* check-complexity: allow nested-rescan: test-only SRF iterating each partition's parts once */
		for (int j = 0; j < np; j++)
			cb(rel, &parts[j], sift_part_open_desc(rel, &parts[j], (uint32) e->part_id), rsi);
		if (parts != NULL)
			pfree(parts);
	}
	if (mr.entries != NULL)
		pfree(mr.entries);
	relation_close(rel, AccessShareLock);
}

static void
emit_part_version(Relation rel, const SiftPartDesc *d, SiftPart *p, ReturnSetInfo *rsi)
{
	Datum		v[4] = {
		Int64GetDatum((int64) d->part_gen),
		Int32GetDatum((int32) p->hdr.version),
		Int32GetDatum((int32) p->hdr.fmt21_flags),
		BoolGetDatum((d->section_flags & SIFT_PART_DESC_F21_FORMAT21) != 0)
	};
	bool		n[4] = {0};

	f2t_srf_put(rsi, v, n);
}

/* (rel): inspects every live part across partitions and reports on-disk header version, fmt21_flags and descriptor Format 2.1 flag */
Datum
sift_test_f2_part_versions(PG_FUNCTION_ARGS)
{
	scan_live_parts(fcinfo, emit_part_version);
	return (Datum) 0;
}

Datum
sift_test_f23_section_known(PG_FUNCTION_ARGS)
{
	int32		tag = PG_GETARG_INT32(0);

	if (tag < 0 || tag > UINT16_MAX)
		PG_RETURN_BOOL(false);
	PG_RETURN_BOOL(sift_section_known((uint16) tag));
}

static void
emit_part_meta(Relation rel, const SiftPartDesc *d, SiftPart *p, ReturnSetInfo *rsi)
{
	uint64		exlen = 0;
	SiftVariantExcSummary *ex = sift_part_read_section(rel, p, SEC_VARIANT_EXC, &exlen);
	int32		nex = ex != NULL ? (int32) (exlen / sizeof(SiftVariantExcSummary)) : 0;
	int32		nvalid = 0;

	for (int32 k = 0; k < nex; k++)
		if ((ex[k].class_flags & SIFT_EXC_CLS_VALID) != 0)
			nvalid++;
	if (ex != NULL)
		pfree(ex);
	{
		Datum		v[9] = {
			Int64GetDatum((int64) d->part_gen),
			Int32GetDatum((int32) p->hdr.version),
			Int32GetDatum((int32) d->section_flags),
			Int64GetDatum((int64) d->variant_exact_mask),
			Int64GetDatum((int64) d->dv_nrows),
			Int64GetDatum(d->dv_time_min),
			Int64GetDatum(d->dv_time_max),
			Int32GetDatum(nvalid),
			Int32GetDatum(nex)
		};
		bool		n[9] = {0};

		f2t_srf_put(rsi, v, n);
	}
}

/* (rel): inspects every live part descriptor and SEC_VARIANT_EXC class_flags */
Datum
sift_test_f23_part_meta(PG_FUNCTION_ARGS)
{
	scan_live_parts(fcinfo, emit_part_meta);
	return (Datum) 0;
}

static void
meta_flags_edit(Relation rel, uint64 compat_or, uint64 compat_clear, uint64 ro_or, uint64 ro_clear)
{
	Buffer		buf = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	SiftXlog	x = sift_xlog_start(rel);
	Page		page = sift_xlog_register(&x, buf, 0);
	SiftMetaCommon *hdr = (SiftMetaCommon *) SiftPageGetData(page);

	hdr->compat_flags = (hdr->compat_flags | compat_or) & ~compat_clear;
	hdr->ro_compat_flags = (hdr->ro_compat_flags | ro_or) & ~ro_clear;
	sift_meta_seal(page, hdr->struct_size);
	sift_xlog_done(&x);
	sift_meta_memo_inval(rel);
}

/* (rel, compat_or, ro_compat_or): directly ORs capability bits into block 0 metapage for negative compat testing */
Datum
sift_test_f2_set_meta_flags(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, ShareUpdateExclusiveLock);

	meta_flags_edit(rel, (uint64) PG_GETARG_INT64(1), 0, (uint64) PG_GETARG_INT64(2), 0);
	relation_close(rel, ShareUpdateExclusiveLock);
	PG_RETURN_VOID();
}

/* (rel, compat_clear, ro_compat_clear): directly clears capability bits in block 0 metapage to simulate unmarked HEAD relations */
Datum
sift_test_f2_clear_meta_flags(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, ShareUpdateExclusiveLock);

	meta_flags_edit(rel, 0, (uint64) PG_GETARG_INT64(1), 0, (uint64) PG_GETARG_INT64(2));
	relation_close(rel, ShareUpdateExclusiveLock);
	PG_RETURN_VOID();
}

/* (rel, byte_offset): flips one byte in the block-0 planner cost synopsis and re-seals block 0 */
Datum
sift_test_f2_corrupt_cost_synopsis(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, ShareUpdateExclusiveLock);
	const int32 off = PG_GETARG_INT32(1);
	Buffer		buf = sift_col_meta_lock(rel, BUFFER_LOCK_EXCLUSIVE);
	SiftXlog	x = sift_xlog_start(rel);
	Page		page = sift_xlog_register(&x, buf, 0);
	SiftColMetaPageData *m = SIFT_COL_META(page);
	const Size	base_end = sift_col_meta_base_size(m);
	bool		done = false;

	if ((m->common.compat_flags & SIFT_F24_PLANNER_COST_SYNOPSIS) != 0 &&
		off >= 0 && base_end + (Size) off < m->common.struct_size)
	{
		((uint8 *) m)[base_end + (Size) off] ^= 0xFF;
		sift_meta_seal(page, m->common.struct_size);
		done = true;
	}
	sift_xlog_done(&x);
	sift_meta_memo_inval(rel);
	relation_close(rel, ShareUpdateExclusiveLock);
	PG_RETURN_BOOL(done);
}

#endif							/* SIFT_TESTING */
