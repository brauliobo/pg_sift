#include "postgres.h"

#include "utils/inval.h"

#include "col/am/int.h"
#include "col/f2/rel_ops.h"
#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "core/limits.h"
#include "core/sift.h"

int
sift_f2_max_leaves(void)
{
	return (int) sift_limit(f2_leaves, SIFT_F2_MAX_COLS);
}

void
sift_f2_init_rel(Relation index, SiftColRel *r, const SiftColDef *defs, char **names)
{
	sift_col_parse_compression(index, names, r->schema->ncols, NULL);
	sift_col_validate_rollups(index, r, names);
}

bool
sift_f2_stored_layout(Relation index, uint32 *hash, uint32 *flags)
{
	SiftColMetaPageData meta;

	if (index->rd_rel->relkind == RELKIND_PARTITIONED_INDEX || RelationGetNumberOfBlocks(index) == 0)
		return false;
	(void) sift_col_open_meta(index, &meta);
	*hash = meta.schema_hash;
	*flags = (meta.state_flags & SIFT_META_FLAG_QUARANTINED) ? SIFT_META_QUARANTINED : 0;
	return true;
}

/*
 * The hash the leaves of the schema had while the column at attno was called from: the leaves kept under the name of a column begin with it (the paths of a jsonb column, the lengths of an
 * array, the flag of a connection), and a part names no column, so the hash is all a Format 2.0 index keeps of the names.
 */
static uint32
hash_named_before(MemoryContext cx, const SiftColSchema *s, int attno, const char *from, const char *to)
{
	SiftColDef *defs = MemoryContextAlloc(cx, s->ncols * sizeof(SiftColDef));
	size_t		tolen = strlen(to);

	memcpy(defs, s->cols, s->ncols * sizeof(SiftColDef));
	for (int i = 0; i < s->ncols; i++)
		if (defs[i].attno == attno && strncmp(defs[i].path, to, tolen) == 0)
			defs[i].path = psprintf("%s%s", from, defs[i].path + tolen);
	return sift_cschema_create(cx, defs, s->ncols)->hash;
}

bool
sift_f2_rekey_layout(Relation index, const SiftColSchema *schema, uint32 hash, int attno, const char *from, const char *to)
{
	if (hash_named_before(CurrentMemoryContext, schema, attno, from, to) != hash)
		return false;
	sift_col_meta_set_schema_hash(index, schema->hash);
	return true;
}

bool
sift_f2_take_leaves(Relation index)
{
	if (sift_f2_holds_rows(index))
		return false;
	sift_col_meta_set_schema_hash(index, sift_col_rel(index)->schema->hash);
	CacheInvalidateRelcache(index);
	return true;
}

void
sift_f2_alter_check(Relation index, Datum before)
{
	sift_col_warn_f2_deprecated_relopts(index, before);
	sift_col_alter_reconcile(index);
}
