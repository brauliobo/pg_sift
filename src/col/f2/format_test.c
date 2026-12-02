/*
 * col/f2/format_test.c - test-only helpers for Format 2.0 / 2.1 versioning, capability bits and mixed-part compatibility.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "col/f2/test_int.h"
#include "col/f2/part/format.h"
#include "core/f2/manifest/manifest.h"

PG_FUNCTION_INFO_V1(sift_test_f2_upgrade_format);
PG_FUNCTION_INFO_V1(sift_test_f2_meta_caps);
PG_FUNCTION_INFO_V1(sift_test_f2_part_versions);

/* (rel, target_minor, add_compat_flags): monotonically upgrades format_minor and returns 'major.minor' */
Datum
sift_test_f2_upgrade_format(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), ShareUpdateExclusiveLock);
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
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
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

/* (rel): inspects every live part across partitions and reports on-disk header version, fmt21_flags and descriptor Format 2.1 flag */
Datum
sift_test_f2_part_versions(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	ReturnSetInfo *rsi = f2t_srf_begin(fcinfo);
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);

	for (int i = 0; i < mr.n; i++)
	{
		const SiftPartitionEntry *e = &mr.entries[i];
		int			np = 0;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, e, &np);

		for (int j = 0; j < np; j++)
		{
			SiftPart   *p = sift_part_open_desc(rel, &parts[j], (uint32) e->part_id);
			Datum		v[4] = {
				Int64GetDatum((int64) parts[j].part_gen),
				Int32GetDatum((int32) p->hdr.version),
				Int32GetDatum((int32) p->hdr.fmt21_flags),
				BoolGetDatum((parts[j].section_flags & SIFT_PART_DESC_F21_FORMAT21) != 0)
			};
			bool		n[4] = {false, false, false, false};

			f2t_srf_put(rsi, v, n);
		}
		if (parts != NULL)
			pfree(parts);
	}
	if (mr.entries != NULL)
		pfree(mr.entries);
	relation_close(rel, AccessShareLock);
	return (Datum) 0;
}

#endif							/* SIFT_TESTING */
