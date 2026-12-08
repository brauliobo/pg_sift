/*
 * col/f2/part/wide_test.c - test-only SQL helpers for Format 2.1 WAL-logged wide parts
 * and persisted SEC_DYN_JSONB inspection via SiftF2PartPin.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "access/relation.h"
#include "access/xloginsert.h"
#include "funcapi.h"
#include "storage/bufmgr.h"
#include "storage/lockdefs.h"
#include "utils/builtins.h"
#include "utils/jsonb.h"

#include "col/f2/meta.h"
#include "col/f2/part/pin_scan.h"
#include "col/f2/part/wide_int.h"
#include "col/f2/test_int.h"
#include "col/shred/dyn.h"
#include "core/catname.h"
#include "core/f2/io_stream.h"
#include "core/f2/manifest/manifest.h"

PG_FUNCTION_INFO_V1(sift_test_wide_io_stats);
PG_FUNCTION_INFO_V1(sift_test_wide_part_bytes);
PG_FUNCTION_INFO_V1(sift_test_meta_compat_flags);
PG_FUNCTION_INFO_V1(sift_test_part_dyn_inspect);
PG_FUNCTION_INFO_V1(sift_test_part_desc_flags);
PG_FUNCTION_INFO_V1(sift_test_part_corrupt);

Datum
sift_test_wide_io_stats(PG_FUNCTION_ARGS)
{
	bool		reset = PG_GETARG_BOOL(0);
	const SiftWideIoStats *st = sift_ios_wide_stats();
	ReturnSetInfo *rsinfo = (ReturnSetInfo *) fcinfo->resultinfo;
	TupleDesc	td;
	Datum		v[6];
	bool		n[6] = {false, false, false, false, false, false};

	if (rsinfo == NULL || !IsA(rsinfo, ReturnSetInfo))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("set-valued function called in context that cannot accept a set")));
	InitMaterializedSRF(fcinfo, 0);
	td = rsinfo->setDesc;

	v[0] = Int64GetDatum((int64) st->blocks_read);
	v[1] = Int64GetDatum((int64) st->disk_bytes_read);
	v[2] = Int64GetDatum((int64) st->raw_bytes_served);
	v[3] = Int64GetDatum((int64) st->streams_opened);
	v[4] = Int64GetDatum((int64) st->cache_hits);
	v[5] = Int64GetDatum((int64) st->cache_misses);

	if (reset)
		sift_ios_wide_stats_reset();

	tuplestore_putvalues(rsinfo->setResult, td, v, n);
	return (Datum) 0;
}

Datum
sift_test_wide_part_bytes(PG_FUNCTION_ARGS)
{
	Oid			relid = sift_rel_must_exist(PG_GETARG_OID(0));
	Relation	rel = relation_open(relid, AccessShareLock);
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	uint64		total = 0;

	for (int i = 0; i < mr.n; i++)
	{
		int			np = 0;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, &mr.entries[i], &np);

		for (int j = 0; j < np; j++)
		{
			SiftPart   *p;

			if ((parts[j].ext_flags & SIFT_PART_EXT_REMOTE) != 0 ||
				(parts[j].section_flags & SIFT_PART_DESC_F21_WIDE) == 0)
				continue;
			p = sift_part_open_desc(rel, &parts[j], (uint32) mr.entries[i].part_id);
			total += sift_wide_disk_bytes(p->wide);
		}
	}
	relation_close(rel, AccessShareLock);
	PG_RETURN_INT64((int64) total);
}

Datum
sift_test_meta_compat_flags(PG_FUNCTION_ARGS)
{
	Oid			relid = sift_rel_must_exist(PG_GETARG_OID(0));
	Relation	rel = relation_open(relid, AccessShareLock);
	SiftColMetaPageData m = sift_col_meta_read(rel);

	relation_close(rel, AccessShareLock);
	PG_RETURN_INT64((int64) m.common.compat_flags);
}

Datum
sift_test_part_dyn_inspect(PG_FUNCTION_ARGS)
{
	Oid			relid = sift_rel_must_exist(PG_GETARG_OID(0));
	text	   *key_t = PG_GETARG_TEXT_PP(1);
	int64		probe_lo = PG_GETARG_INT64(2);
	int64		probe_hi = PG_GETARG_INT64(3);
	int64		probe_val = PG_GETARG_INT64(4);
	text	   *str_t = PG_GETARG_TEXT_PP(5);
	const char *key = VARDATA_ANY(key_t);
	uint32		klen = (uint32) VARSIZE_ANY_EXHDR(key_t);
	const char *sval = VARDATA_ANY(str_t);
	uint32		slen = (uint32) VARSIZE_ANY_EXHDR(str_t);
	Relation	rel = relation_open(relid, AccessShareLock);
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	ReturnSetInfo *rsinfo = (ReturnSetInfo *) fcinfo->resultinfo;
	TupleDesc	td;
	int32		n_dyn_parts = 0,
				total_rows = 0,
				max_subcols = 0,
				max_distinct = 0,
				mixed_subcols = 0,
				blob_values = 0,
				zone_pruned = 0,
				skip_i64_pruned = 0,
				skip_str_pruned = 0;
	int64		subcol_bytes = 0,
				residual_bytes = 0;
	bool		recon_ok = true;
	Datum		v[12];
	bool		n[12] = {false};

	if (rsinfo == NULL || !IsA(rsinfo, ReturnSetInfo))
		ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED), errmsg("set-valued function called in context that cannot accept a set")));
	InitMaterializedSRF(fcinfo, 0);
	td = rsinfo->setDesc;

	for (int i = 0; i < mr.n; i++)
	{
		int			np = 0;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, &mr.entries[i], &np);

		for (int j = 0; j < np; j++)
		{
			SiftF2PartPin *pin = sift_f2_pin_hold(sift_f2_scan_pin(rel, &parts[j], (uint32) mr.entries[i].part_id));
			const SiftDynPart *dp = sift_f2_pin_dyn(rel, pin);

			if (dp != NULL)
			{
				SiftDynStats st = sift_dyn_part_stats(dp);
				int			sc = sift_dyn_find_subcol(dp, key, klen);

				n_dyn_parts++;
				total_rows += (int32) st.nrows;
				if ((int32) st.n_subcols > max_subcols)
					max_subcols = (int32) st.n_subcols;
				if ((int32) st.n_distinct_keys > max_distinct)
					max_distinct = (int32) st.n_distinct_keys;
				mixed_subcols += (int32) st.mixed_type_subcols;
				blob_values += (int32) st.blob_values;
				subcol_bytes += (int64) st.subcol_bytes;
				residual_bytes += (int64) st.residual_bytes;
				if (sc >= 0)
				{
					for (uint32 g = 0; g < st.ngranules; g++)
					{
						const SiftDynZone *z = sift_dyn_subcol_zone(dp, sc, g);

						if (!sift_dyn_zone_may_match_i64(z, probe_lo, probe_hi))
							zone_pruned++;
						if (!sift_dyn_skip_may_match_i64(z, probe_val))
							skip_i64_pruned++;
						if (!sift_dyn_skip_may_match_str(z, sval, slen))
							skip_str_pruned++;
					}
				}
				if (st.nrows > 0 && sift_dyn_reconstruct_jsonb(dp, 0) == NULL)
					recon_ok = false;
			}
			sift_f2_pin_unhold(pin);
		}
	}
	relation_close(rel, AccessShareLock);

	v[0] = Int32GetDatum(n_dyn_parts);
	v[1] = Int32GetDatum(total_rows);
	v[2] = Int32GetDatum(max_subcols);
	v[3] = Int32GetDatum(max_distinct);
	v[4] = Int32GetDatum(mixed_subcols);
	v[5] = Int32GetDatum(blob_values);
	v[6] = Int64GetDatum(subcol_bytes);
	v[7] = Int64GetDatum(residual_bytes);
	v[8] = Int32GetDatum(zone_pruned);
	v[9] = Int32GetDatum(skip_i64_pruned);
	v[10] = Int32GetDatum(skip_str_pruned);
	v[11] = BoolGetDatum(recon_ok && n_dyn_parts > 0);
	tuplestore_putvalues(rsinfo->setResult, td, v, n);
	return (Datum) 0;
}

/* (rel): the part_gen, remote state and descriptor section_flags of every part */
Datum
sift_test_part_desc_flags(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	ReturnSetInfo *rsi = f2t_srf_begin(fcinfo);
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);

	for (int i = 0; i < mr.n; i++)
	{
		int			np = 0;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, &mr.entries[i], &np);

		for (int j = 0; j < np; j++)
		{
			Datum		v[3] = {Int64GetDatum((int64) parts[j].part_gen), BoolGetDatum((parts[j].ext_flags & SIFT_PART_EXT_REMOTE) != 0),
			Int32GetDatum((int32) parts[j].section_flags)};
			bool		n[3] = {false, false, false};

			f2t_srf_put(rsi, v, n);
		}
	}
	relation_close(rel, AccessShareLock);
	return (Datum) 0;
}

/* The physical offset of the middle of the first block of the last column stream of a local wide part */
static uint64
wide_block_phys(Relation rel, const SiftPart *p)
{
	const SiftSecDirEntry *sec = sift_part_section(p, SEC_WIDE_STREAMS);
	SiftWideMeta m;
	SiftWideStreamLoc loc;
	SiftWideStreamHdr hdr;
	SiftWideBlockDesc bd;

	memcpy(&m, p->inline_payload + sec->off, sizeof(m));
	sift_part_read_phys_bytes(rel, p, m.idx_phys_off + sizeof(WideIdxHdr) + (uint64) m.nstreams * sizeof(loc), sizeof(loc), &loc);
	sift_part_read_phys_bytes(rel, p, loc.phys_off, sizeof(hdr), &hdr);
	sift_part_read_phys_bytes(rel, p, loc.phys_off + sizeof(hdr), sizeof(bd), &bd);
	return loc.phys_off + bd.file_off + bd.comp_len / 2;
}

/* (rel, target): flips one byte of the first local part holding the target, 'wide' (a non-key column stream block) or 'dyn' (SEC_DYN_JSONB) */
Datum
sift_test_part_corrupt(PG_FUNCTION_ARGS)
{
	Relation	rel = relation_open(sift_rel_must_exist(PG_GETARG_OID(0)), AccessShareLock);
	bool		wide = strcmp(text_to_cstring(PG_GETARG_TEXT_PP(1)), "wide") == 0;
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);

	for (int i = 0; i < mr.n; i++)
	{
		int			np = 0;
		SiftPartDesc *parts = sift_manifest_read_parts(rel, &mr.entries[i], &np);

		for (int j = 0; j < np; j++)
		{
			SiftPart   *p;
			const SiftSecDirEntry *dyn;
			uint64		phys;
			Buffer		buf;

			if ((parts[j].ext_flags & SIFT_PART_EXT_REMOTE) != 0)
				continue;
			p = sift_part_open_desc(rel, &parts[j], (uint32) mr.entries[i].part_id);
			dyn = sift_part_section(p, SEC_DYN_JSONB);
			if (wide ? p->wide == NULL : (p->wide != NULL || dyn == NULL || (dyn->flags & SIFT_SEC_FLAG_INLINE)))
				continue;
			phys = wide ? wide_block_phys(rel, p) : dyn->off + dyn->len / 2;
			buf = ReadBuffer(rel, sift_part_page_block(p, SIFT_PAYLOAD_PAGE(phys)));
			LockBuffer(buf, BUFFER_LOCK_EXCLUSIVE);
			START_CRIT_SECTION();
			SiftPageGetData(BufferGetPage(buf))[SIFT_PAYLOAD_OFF(phys)] ^= 0x5A;
			MarkBufferDirty(buf);
			log_newpage_buffer(buf, false);
			END_CRIT_SECTION();
			UnlockReleaseBuffer(buf);
			relation_close(rel, AccessShareLock);
			PG_RETURN_INT64((int64) parts[j].part_gen);
		}
	}
	relation_close(rel, AccessShareLock);
	PG_RETURN_NULL();
}

#endif
