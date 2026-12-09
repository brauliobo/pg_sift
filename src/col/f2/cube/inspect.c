/*
 * col/f2/cube/inspect.c - sift.scope_stats(index): the Entity-Once scopes of a sift_col index or sift_table of Format 2.0, one row each, from the summary object each scope keeps as a part of the
 * index (col/f2/cube/meta.h): where it is, its keys, the levels of its summary, its bytes, the keys that wait for a refresh and whether the entity rows are clustered by the key.
 *
 * A scope has one level 2 root for each key; topk_keys counts the roots that keep a ring of the newest rows. dirty_keys is 0 for a summary that describes the parts and the pairs as they are
 * (sift_f2_scope_current) and NULL when it does not: the count of the keys that changed is known only to the refresh that makes them. The name of a scope is that of its declaration, in the
 * options of the index or of the table. No row for Format 1 or for a relation without a summary.
 */
#include "postgres.h"

#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_type_d.h"
#include "funcapi.h"
#include "storage/lmgr.h"

#include "col/f2/derived/derived.h"
#include "col/f2/meta.h"
#include "col/f2/scope/chunk_cow.h"
#include "col/f2/scope/scope.h"
#include "col/f2/scope/storage.h"
#include "col/scope/scope.h"
#include "core/catname.h"
#include "core/damage.h"
#include "core/horizon.h"
#include "core/sql/api.h"

PG_FUNCTION_INFO_V1(sift_scope_stats);
PG_FUNCTION_INFO_V1(sift_scope_section_sizes);

/* columns of sift.scope_stats, in the order of sql/6.0/15-unified-api.sql */
enum ScopeCol
{
	SC_SCOPE_ORD,
	SC_SCOPE_NAME,
	SC_HEADER_BLK,
	SC_META_GEN,
	SC_NKEYS,
	SC_L0_SLICES,
	SC_L1_NODES,
	SC_L2_ROOTS,
	SC_TOPK_KEYS,
	SC_BYTES,
	SC_DIRTY_KEYS,
	SC_CLUSTERED,
	SC_NCOLS
};

static const Oid scope_types[SC_NCOLS] = {
	INT2OID, TEXTOID, INT8OID, INT8OID, INT8OID, INT4OID, INT4OID, INT4OID, INT4OID, INT8OID, INT4OID, BOOLOID
};

static int32
roots_with_ring(const SiftScopeMeta *m)
{
	int32		n = 0;

	for (uint32 k = 0; k < m->hdr.nkeys; k++)
		n += sift_scope_root_at(m, k, &(SiftScopeL2Root) {0})->topk_count > 0;
	return n;
}

static void
section_sizes_row(ReturnSetInfo *rsi, int16 ord, const SiftScopeMeta *m)
{
	const ScopeChunkReader *packed = m->chunk_reader;
	Datum		v[] = {Int16GetDatum(ord), Int64GetDatum(m->monthmap.len), Int64GetDatum(packed->monthmap.blob_len),
		Int64GetDatum(m->entity_month.len), Int64GetDatum(packed->em_len)};
	bool		nulls[] = {false, false, packed->cow == NULL && m->monthmap.len > 0, false, false};

	tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
}

static void
scope_row(ReturnSetInfo *rsi, const SiftApiRel *r, Relation base, const SiftManifestScopeRef *ref, bool section_sizes)
{
	SiftPart   *part = sift_part_open(r->rel, ref->header_blk, ref->meta_gen, 0);
	SiftScopeMeta m;
	ScopeChunkReader *packed;
	SiftScopeSpecs *specs = sift_scope_specs(r->rel);
	uint64		bytes = part->hdr.stream_bytes;
	Datum		v[SC_NCOLS] = {0};
	bool		nulls[SC_NCOLS] = {false};

	if (!sift_f2_scope_open_part(r->rel, part, &m, SIFT_SMETA_OPEN_LAZY_TOPK))
		SIFT_DAMAGE_INDEX(r->rel, errmsg("the summary of scope %u of \"%s\" is not readable", ref->scope_ord, RelationGetRelationName(r->rel)));
	if (section_sizes)
	{
		section_sizes_row(rsi, ref->scope_ord, &m);
		sift_scope_meta_close(&m);
		return;
	}
	v[SC_SCOPE_ORD] = Int16GetDatum((int16) ref->scope_ord);
	nulls[SC_SCOPE_NAME] = specs == NULL || ref->scope_ord >= specs->n;
	if (!nulls[SC_SCOPE_NAME])
		v[SC_SCOPE_NAME] = CStringGetTextDatum(specs->s[ref->scope_ord]->key_name);
	v[SC_HEADER_BLK] = Int64GetDatum((int64) ref->header_blk);
	v[SC_META_GEN] = Int64GetDatum((int64) ref->meta_gen);
	v[SC_NKEYS] = Int64GetDatum((int64) m.hdr.nkeys);
	v[SC_L0_SLICES] = Int32GetDatum((int32) m.hdr.nl0_slices);
	v[SC_L1_NODES] = Int32GetDatum((int32) m.hdr.nl1_nodes);
	v[SC_L2_ROOTS] = Int32GetDatum((int32) m.hdr.nkeys);
	v[SC_TOPK_KEYS] = Int32GetDatum(roots_with_ring(&m));
	if (m.chunk_reader != NULL)
	{
		packed = m.chunk_reader;

		if (packed->cow != NULL)
			bytes = packed->cow->len;
		else if (packed->nextents > 0)
			bytes = packed->sec->len;
		for (uint32 i = 0; i < packed->nextents; i++)
			bytes += packed->extents[i].len;
	}
	v[SC_BYTES] = Int64GetDatum((int64) bytes);
	nulls[SC_DIRTY_KEYS] = base != NULL ? !sift_scope_am_current(base, r->rel, &m) : !sift_f2_scope_current(r->rel, ref->scope_ord);
	v[SC_DIRTY_KEYS] = Int32GetDatum(0);
	v[SC_CLUSTERED] = BoolGetDatum((m.hdr.flags & SIFT_SMETA_CLUSTERED) != 0);
	tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	sift_scope_meta_close(&m);
}

static Datum
scope_inspect(FunctionCallInfo fcinfo, bool section_sizes)
{
	static const Oid size_types[] = {INT2OID, INT8OID, INT8OID, INT8OID, INT8OID};
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	SiftApiRel	r;

	InitMaterializedSRF(fcinfo, 0);
	if (section_sizes)
		sift_api_check_desc(rsi->setDesc, size_types, lengthof(size_types), lengthof(size_types));
	else
		sift_api_check_desc(rsi->setDesc, scope_types, SC_NCOLS, SC_NCOLS);
	r = sift_api_open(PG_GETARG_OID(0), AccessShareLock);
	if (r.am == SIFT_API_BM25)
		ereport(ERROR, (errcode(ERRCODE_WRONG_OBJECT_TYPE), errmsg("\"%s\" is a sift index, which has no scopes", RelationGetRelationName(r.rel))));
	if (r.am == SIFT_API_SCOPE && r.peek.major == SIFT_FORMAT2_MAJOR)
	{
		Relation	heap = table_open(sift_rel_must_exist(IndexGetRelation(RelationGetRelid(r.rel), false)), NoLock);
		SiftDerivedBase base = sift_derived_bind(heap, r.rel);
		SiftManifestScopeRef ref;

		if (base.rel != NULL)
		{
			sift_horizon_vacuum_read_begin(r.rel);
			PG_TRY();
			{
				if (sift_scope_am_ref(&(SiftScopeStorage) {base.rel, r.rel}, &ref))
					scope_row(rsi, &r, base.rel, &ref, section_sizes);
			}
			PG_FINALLY();
			{
				sift_horizon_vacuum_read_end(r.rel);
			}
			PG_END_TRY();
		}
		sift_derived_base_close(&base, heap);
		table_close(heap, NoLock);
	}
	else if (!sift_api_am_is_derived(r.am) && r.peek.major == SIFT_FORMAT2_MAJOR)
	{
		SiftColMetaPageData meta = sift_col_meta_read(r.rel);
		int			nref;
		SiftManifestScopeRef *refs = sift_manifest_read_scopes(r.rel, &meta, &nref);

		for (int i = 0; i < nref; i++)
			if (refs[i].flags & SIFT_SCOPEREF_ACTIVE)
				scope_row(rsi, &r, NULL, &refs[i], section_sizes);
	}
	sift_api_close(&r, AccessShareLock);
	return (Datum) 0;
}


Datum
sift_scope_stats(PG_FUNCTION_ARGS)
{
	return scope_inspect(fcinfo, false);
}

Datum
sift_scope_section_sizes(PG_FUNCTION_ARGS)
{
	return scope_inspect(fcinfo, true);
}
