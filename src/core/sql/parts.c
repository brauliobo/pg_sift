/*
 * core/sql/parts.c - sift.parts(rel): the parts of a sift_col index or sift_table, one row each. A part of Format 2.0 is read from the manifest and the header page of the part (no data page); a segment
 * of Format 1 is listed as a part (level 0 a write buffer, level 1 an immutable segment), so that one query reads both formats. A sift (BM25) index has sift.segments.
 *
 * part_id is the partition of a part of Format 2.0 and NULL for Format 1, which has none; the buffer of a partition (its L0 slab) is a row with part_gen 0, as the buffer of Format 1 is.
 */
#include "postgres.h"

#include "access/transam.h"
#include "access/xact.h"
#include "catalog/pg_type_d.h"
#include "funcapi.h"
#include "storage/lmgr.h"
#include "utils/snapmgr.h"

#include "core/sql/inspect_ops.h"

PG_FUNCTION_INFO_V1(sift_parts);

/* columns of sift.parts, in the order of sql/6.0/15-unified-api.sql */
static const Oid part_types[PC_NCOLS] = {
	INT8OID, INT8OID, INT2OID, TEXTOID, INT8OID, INT8OID, INT8OID, INT4OID, INT4OID, BOOLOID, BOOLOID, XIDOID, XIDOID, INT8OID
};

Datum
sift_parts(PG_FUNCTION_ARGS)
{
	PartRow		row = {.rsi = (ReturnSetInfo *) fcinfo->resultinfo};
	SiftApiRel	r;
	Snapshot	snap;

	InitMaterializedSRF(fcinfo, 0);
	sift_api_check_desc(row.rsi->setDesc, part_types, PC_NCOLS, PC_NCOLS);
	r = sift_api_open(PG_GETARG_OID(0), AccessShareLock);
	if (r.am == SIFT_API_BM25)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is a sift index, which has segments, not parts", RelationGetRelationName(r.rel)), errhint("Use sift.segments.")));
	snap = RegisterSnapshot(GetTransactionSnapshot());
	if (r.inspect != NULL)
		r.inspect->parts(&row, r.rel);
	UnregisterSnapshot(snap);
	sift_api_close(&r, AccessShareLock);
	return (Datum) 0;
}
