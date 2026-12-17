/*
 * col/f2/journal_identity.c - the key column a Format 2 key journal identifies rows by (col/api/journal.h): the explicit track_changes column, the key a connection references,
 * the primary key, or the sole non-null integer unique column; bound when the journal is made, kept in its header and guarded against a DROP NOT NULL.
 */
#include "core/host.h"
#include "core/bounds.h"

#include "access/table.h"
#include "catalog/dependency.h"
#include "catalog/index.h"
#include "storage/lmgr.h"
#include "utils/lsyscache.h"

#include "col/am.h"
#include "col/f2/f2.h"
#include "col/f2/journal.h"
#include "core/catalog.h"
#include "core/catname.h"
#include "core/depend.h"
#include "core/f2/meta.h"
#include "core/page_io.h"
#include "core/quarantine/quarantine.h"
#include "core/steps.h"

/* Non-quarantining peek of the persisted journal key attribute (for binding/routing over possibly damaged siblings). */
static AttrNumber
peek_bound_att(Relation index)
{
	sift_phase_visit(sift_resource_id(col_journal_connect, peek_bound_att_visits, count));
	BlockNumber nblocks;
	BlockNumber jrnl_blk = InvalidBlockNumber;
	BlockNumber high_water = 0;
	Buffer		buf;
	Page		page;
	const SiftKeyJrnlHeader *jh;
	AttrNumber	key_att = InvalidAttrNumber;
	const SiftColRel *r;

	if (sift_index_quarantined(index))
		return InvalidAttrNumber;
	r = sift_col_rel_built(index);
	if (r != NULL && r->journal_known)
		return r->journal_lineage != 0 ? r->journal_key_att : InvalidAttrNumber;
	nblocks = RelationGetNumberOfBlocks(index);
	if (nblocks == 0)
		return InvalidAttrNumber;
	buf = ReadBuffer(index, SIFT_METAPAGE_BLKNO);
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	page = BufferGetPage(buf);
	if (!PageIsNew(page) && sift_page_layout_ok(page) &&
		SiftPageGetOpaque(page)->type == SIFT_PT_META &&
		SiftPageGetUsed(page) >= sizeof(SiftColMetaPageData))
	{
		const SiftColMetaPageData *m = SIFT_COL_META(page);

		if (m->common.magic == SIFT_MAGIC &&
			m->common.format_major == SIFT_FORMAT2_MAJOR &&
			m->common.struct_size >= sizeof(SiftColMetaPageData) &&
			m->common.struct_size <= SiftPageGetUsed(page) &&
			m->common.crc32c == sift_crc32c((const char *) &m->common + SIFT_META_CRC_FROM,
											m->common.struct_size - SIFT_META_CRC_FROM))
		{
			jrnl_blk = m->jrnl_blk;
			high_water = m->high_water;
		}
	}
	UnlockReleaseBuffer(buf);
	if (jrnl_blk == InvalidBlockNumber || jrnl_blk >= high_water || jrnl_blk >= nblocks)
		return InvalidAttrNumber;
	buf = ReadBuffer(index, jrnl_blk);
	LockBuffer(buf, BUFFER_LOCK_SHARE);
	page = BufferGetPage(buf);
	jh = (const SiftKeyJrnlHeader *) SiftPageGetData(page);
	if (!PageIsNew(page) && sift_page_layout_ok(page) &&
		SiftPageGetOpaque(page)->type == SIFT_PT_KEYJRNL &&
		SiftPageGetUsed(page) == sizeof(SiftKeyJrnlHeader) &&
		jh->magic == SIFT_KJ_MAGIC &&
		sift_page_sum_ok(page) &&
		jh->lineage != 0)
		key_att = sift_kj_hdr_key_att(jh->flags);
	UnlockReleaseBuffer(buf);
	return key_att;
}

AttrNumber
sift_f2_journal_bound_att(Relation index)
{
	return peek_bound_att(index);
}

static AttrNumber
explicit_key_att(Relation index)
{
	sift_phase_visit(sift_resource_id(col_journal_connect, explicit_key_att_visits, count));
	const char *rk = sift_col_options_row_key(index);

	if (!sift_col_row_key_on(index))
		return InvalidAttrNumber;
	for (int i = 0; i < IndexRelationGetNumberOfKeyAttributes(index); i++)
		if (strcmp(NameStr(TupleDescAttr(RelationGetDescr(index), i)->attname), rk) == 0)
			return index->rd_index->indkey.values[i];
	return InvalidAttrNumber;
}

static SiftJournalIdentityStatus
check_eligible_att(Relation heap, AttrNumber att, bool require_notnull, Oid *unique_out)
{
	TupleDesc	desc = RelationGetDescr(heap);
	Form_pg_attribute a;
	Oid			uoid;

	*unique_out = InvalidOid;
	if (att <= 0 || att > desc->natts)
		return SIFT_JID_NONE;
	a = TupleDescAttr(desc, att - 1);
	if (a->attisdropped)
		return SIFT_JID_NONE;
	if (!sift_conn_integer_type(a->atttypid))
		return SIFT_JID_NOT_INTEGER;
	if (require_notnull && !sift_col_row_key_notnull(heap, att))
		return SIFT_JID_NONE;
	uoid = sift_col_row_key_unique(heap, att);
	if (!OidIsValid(uoid))
		return SIFT_JID_NONE;
	*unique_out = uoid;
	return SIFT_JID_OK;
}

static SiftJournalIdentityStatus
sole_eligible_unique(Relation heap, AttrNumber *att_out, Oid *oid_out)
{
	List	   *oids = RelationGetIndexList(heap);
	AttrNumber	found_att = InvalidAttrNumber;
	Oid			found_oid = InvalidOid;
	SiftJournalIdentityStatus status = SIFT_JID_NONE;

	*att_out = InvalidAttrNumber;
	*oid_out = InvalidOid;
	SIFT_LINEAR_WALK(walk, list_length(oids));
	foreach_oid(ioid, oids)
	{
		AttrNumber	att = sift_col_unique_key_att(ioid, NULL);

		SIFT_WALK_STEP(walk);
		if (!sift_col_row_key_notnull(heap, att) || !sift_conn_integer_type(TupleDescAttr(RelationGetDescr(heap), att - 1)->atttypid))
			continue;
		if (found_att == InvalidAttrNumber)
		{
			found_att = att;
			found_oid = ioid;
			status = SIFT_JID_OK;
		}
		else if (att != found_att)
		{
			status = SIFT_JID_AMBIGUOUS;
			found_att = InvalidAttrNumber;
			found_oid = InvalidOid;
			break;
		}
	}
	list_free(oids);
	*att_out = found_att;
	*oid_out = found_oid;
	return status;
}

/* The identity on att: a conflict when the explicit column or the referenced key names another one */
static SiftJournalIdentity
identity_on(Relation heap, AttrNumber att, AttrNumber explicit_att, AttrNumber referenced_key)
{
	SiftJournalIdentity res = {.status = SIFT_JID_NONE};

	if ((explicit_att != InvalidAttrNumber && explicit_att != att) || (referenced_key != InvalidAttrNumber && referenced_key != att))
		return (SiftJournalIdentity) {.status = SIFT_JID_CONFLICT, .bound_attnum = att};
	res.status = check_eligible_att(heap, att, explicit_att == InvalidAttrNumber, &res.unique_oid);
	if (res.status == SIFT_JID_OK)
		res.attnum = att;
	return res;
}

SiftJournalIdentity
sift_f2_journal_resolve(Relation heap, Relation index, AttrNumber referenced_key, bool inspect_header)
{
	SiftJournalIdentity res = {.status = SIFT_JID_NONE};
	AttrNumber	explicit_att = explicit_key_att(index);
	AttrNumber	bound_att = inspect_header ? peek_bound_att(index) : InvalidAttrNumber;
	AttrNumber	named = bound_att != InvalidAttrNumber ? bound_att : explicit_att != InvalidAttrNumber ? explicit_att : referenced_key;
	AttrNumber	pk_att = InvalidAttrNumber;
	Oid			pk_oid;
	SiftJournalIdentityStatus pk_status = SIFT_JID_NONE;

	/* The bound attribute of the journal (never retargeted silently), else the explicit track_changes column, else the referenced key */
	if (named != InvalidAttrNumber)
		return identity_on(heap, named, explicit_att, referenced_key);

	/* An eligible primary key */
	pk_oid = sift_col_primary_key(heap, &pk_att);
	if (OidIsValid(pk_oid))
	{
		Oid			uoid;

		pk_status = check_eligible_att(heap, pk_att, true, &uoid);
		if (pk_status == SIFT_JID_OK)
		{
			res.status = SIFT_JID_OK;
			res.attnum = pk_att;
			res.unique_oid = pk_oid;
			return res;
		}
	}

	/* The sole eligible unique column */
	res.status = sole_eligible_unique(heap, &res.attnum, &res.unique_oid);
	if (res.status == SIFT_JID_NONE && pk_status == SIFT_JID_NOT_INTEGER)
		res.status = SIFT_JID_NOT_INTEGER;
	return res;
}

static void
report_identity_error(Relation heap, Relation index, const SiftJournalIdentity *id, const char *context)
{
	switch (id->status)
	{
		case SIFT_JID_AMBIGUOUS:
			ereport(ERROR, (errcode(ERRCODE_AMBIGUOUS_COLUMN),
							errmsg("%s: table \"%s\" has multiple eligible unique integer columns for journal index \"%s\"",
								   context, RelationGetRelationName(heap), RelationGetRelationName(index)),
							errhint("Set track_changes on \"%s\" to the key column, or add a primary key.",
									RelationGetRelationName(index))));
		case SIFT_JID_CONFLICT:
			ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
							errmsg("%s: journal on index \"%s\" is already bound to column \"%s\"",
								   context, RelationGetRelationName(index),
								   NameStr(TupleDescAttr(RelationGetDescr(heap), id->bound_attnum - 1)->attname)),
							errhint("Use a matching key or create another sift_col index on \"%s\".",
									RelationGetRelationName(heap))));
		case SIFT_JID_NOT_INTEGER:
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
							errmsg("index \"%s\" cannot be connected: its key column is not an integer",
								   RelationGetRelationName(index)),
							errhint("The key of the parent index is an int2, int4 or int8 column.")));
		default:
			ereport(ERROR, (errcode(ERRCODE_FEATURE_NOT_SUPPORTED),
							errmsg("index \"%s\" cannot be connected: it does not track a key column",
								   RelationGetRelationName(index)),
							errhint("Use a table with an integer primary key or a sole non-null integer unique column, or set track_changes.")));
	}
}

SiftJournalIdentity
sift_f2_journal_bind_lock(Relation heap, Relation index, AttrNumber referenced_key, const char *context)
{
	SiftJournalIdentity id = sift_f2_journal_resolve(heap, index, referenced_key, true);
	SiftJournalIdentity recheck;

	if (id.status != SIFT_JID_OK)
		report_identity_error(heap, index, &id, context);
	LockRelationOid(id.unique_oid, AccessShareLock);
	recheck = sift_f2_journal_resolve(heap, index, referenced_key, true);
	if (recheck.status != SIFT_JID_OK || recheck.attnum != id.attnum || recheck.unique_oid != id.unique_oid)
		ereport(ERROR, (errcode(ERRCODE_INVALID_OBJECT_DEFINITION),
						errmsg("%s: journal key of index \"%s\" changed during binding",
							   context, RelationGetRelationName(index))));
	return id;
}

/* Recover the bound key column from existing journal consumers during non-concurrent REINDEX. */
AttrNumber
sift_f2_journal_consumer_key(Oid journal_oid, Relation heap)
{
	sift_phase_visit(sift_resource_id(col_journal_connect, journal_consumer_key_visits, count));
	Oid			heap_oid = RelationGetRelid(heap);
	AttrNumber	found = InvalidAttrNumber;
	SiftDependScan scan;
	SiftDependEdge e;

	sift_depend_scan_begin(&scan, RelationRelationId, journal_oid, true);
	while (sift_depend_scan_next(&scan, &e))
	{
		SiftDependScan cscan;
		SiftDependEdge ce;

		if (!sift_conn_is_consumer_edge(&e, heap_oid))
			continue;
		sift_depend_scan_begin(&cscan, RelationRelationId, e.rel, false);
		while (sift_depend_scan_next(&cscan, &ce))
		{
			AttrNumber	att;

			if (ce.deptype != DEPENDENCY_NORMAL || ce.subid != 0 || ce.rel_subid != 0 ||
				ce.rel == journal_oid || get_rel_relkind(ce.rel) != RELKIND_INDEX ||
				IndexGetRelation(ce.rel, true) != heap_oid ||
				(att = sift_col_unique_key_att(ce.rel, NULL)) == InvalidAttrNumber)
				continue;
			if (found == InvalidAttrNumber)
				found = att;
			else if (found != att)
			{
				sift_depend_scan_end(&cscan);
				sift_depend_scan_end(&scan);
				return InvalidAttrNumber;
			}
		}
		sift_depend_scan_end(&cscan);
	}
	sift_depend_scan_end(&scan);
	return found;
}

void
sift_f2_journal_check_drop_notnull(Oid heap_oid, AttrNumber att)
{
	sift_phase_visit(sift_resource_id(col_journal_connect, journal_check_drop_notnull_visits, count));
	Relation	heap;
	List	   *oids;

	if (!AttributeNumberIsValid(att))
		return;
	heap = table_open(sift_rel_must_exist(heap_oid), NoLock);
	oids = RelationGetIndexList(heap);
	SIFT_LINEAR_WALK(walk, list_length(oids));
	foreach_oid(ioid, oids)
	{
		SiftDependScan scan;
		SiftDependEdge e;

		SIFT_WALK_STEP(walk);
		if (sift_col_unique_key_att(ioid, NULL) != att)
			continue;
		sift_depend_scan_begin(&scan, RelationRelationId, ioid, true);
		while (sift_depend_scan_next(&scan, &e))
			if (e.deptype == DEPENDENCY_NORMAL && e.subid == 0 && e.rel_subid == 0 &&
				(sift_col_is_index_oid(e.rel) ||
				 sift_relid_relam(e.rel) == sift_catalog()->preagg_am ||
				 sift_relid_relam(e.rel) == sift_catalog()->scope_am) &&
				IndexGetRelation(e.rel, true) != heap_oid)
			{
				Oid			dep = e.rel;
				char	   *col = pstrdup(NameStr(TupleDescAttr(RelationGetDescr(heap), att - 1)->attname));

				sift_depend_scan_end(&scan);
				list_free(oids);
				table_close(heap, NoLock);
				ereport(ERROR, (errcode(ERRCODE_DEPENDENT_OBJECTS_STILL_EXIST),
								errmsg("cannot drop NOT NULL on column \"%s\" used as a journal key", col),
								errdetail("Index \"%s\" depends on this journal key.", get_rel_name(dep))));
			}
		sift_depend_scan_end(&scan);
	}
	list_free(oids);
	table_close(heap, NoLock);
}

Oid
sift_f2_journal_key(Relation heap, Relation index, AttrNumber *key)
{
	SiftJournalIdentity id = sift_f2_journal_resolve(heap, index, InvalidAttrNumber, true);

	*key = id.status == SIFT_JID_OK ? id.attnum : InvalidAttrNumber;
	return id.status == SIFT_JID_OK ? id.unique_oid : InvalidOid;
}
