/*
 * col/f1_engine/store_ops_scope.c - SiftScopeOps of Format 1: the scopes a sift_col index of format major 1 declares (col/scope/scope.h) for the scope planner (agg/scope/plan.c). Format 1 keeps
 * no cubes of a scope (exec NULL), so a join of the facts with the pairs of a key is the scan of the facts of the members the pairs give the key under the snapshot (agg/scope/scan.c), the
 * members read by the pairs reader of the scope (col/f1/scan/scope.c). Its scans are not routed: the granules of the facts hold the rows of every key (route_key and build_router NULL).
 */
/* check-memory: allow-allocs the codes of the keys of one statement and their members */
#include "postgres.h"
#include "core/bounds.h"

#include "catalog/pg_class_d.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"

#include "agg/scope/scope.h"
#include "col/scope/scope.h"
#include "col/f1/conn/conn.h"
#include "col/f1/store_ops.h"

static bool
scope_readable(Relation rel)
{
	return rel->rd_rel->relkind == RELKIND_INDEX && sift_scope_specs(rel) != NULL;
}

static int
scope_count(Relation rel)
{
	return sift_scope_specs(rel)->n;
}

/* The index column of the member key of the facts, an integer the pairs reader codes as itself: 0 when there is none */
static int
member_col(Relation index, int ord)
{
	const AttrNumber fk = get_attnum(index->rd_index->indrelid, sift_scope_specs(index)->s[ord]->fk);

	for (int i = 0; i < index->rd_index->indnatts; i++)
		if (index->rd_index->indkey.values[i] == fk)
			return sift_conn_integer_type(TupleDescAttr(RelationGetDescr(index), i)->atttypid) ? i + 1 : 0;
	return 0;
}

static bool
scope_layout(Relation rel, int ord, SiftScopeLayout *out)
{
	*out = (SiftScopeLayout) {.member_col = member_col(rel, ord)};
	return out->member_col > 0;
}

static bool
scope_key_codes(Oid key_type, Oid typid)
{
	return sift_conn_integer_type(key_type) && sift_conn_integer_type(typid);
}

/* The members the pairs give the keys under snap, as values of member_type, each with how many of the keys it has a pair with */
static void
scope_key_members(Relation heap, Relation rel, int ord, Snapshot snap, Oid key_type, const Datum *keys, int nkeys, Oid member_type, const ScanKeyData *quals, int nquals, MemoryContext cx, bool by_key, SiftScopeMembers *out,
				  const struct SiftScopeRouter **router)
{
	sift_phase_visit(sift_resource_id(scope_members_lookup, f1_scope_key_members_visits, count));
	int64	   *codes = palloc(Max(nkeys, 1) * sizeof(int64));

	for (int i = 0; i < nkeys; i++)
		codes[i] = sift_scope_key_code(key_type, NULL, keys[i]);
	for (int g = 0; g < (by_key ? nkeys : 1); g++, out++, router++)
	{
		uint32		n;
		SiftScopePair *pairs = sift_scope_key_pairs(heap, rel, sift_scope_specs(rel)->s[ord]->key_name, NULL, snap, codes + g, by_key ? 1 : nkeys, &n);

		out->member = palloc(Max(n, 1) * sizeof(Datum));
		out->nkeys = palloc(Max(n, 1) * sizeof(uint32));
		out->n = 0;
		for (uint32 i = 0; i < n; i++)
		{
			if (i == 0 || pairs[i].member != pairs[i - 1].member)
			{
				out->member[out->n] = sift_scope_key_datum(member_type, NULL, pairs[i].member);
				out->nkeys[out->n++] = 0;
			}
			out->nkeys[out->n - 1]++;
		}
		*router = NULL;
	}
}

static void
scope_upper_paths(PlannerInfo *root, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	sift_agg_scope_upper_paths(&sift_f1_scope_ops, root, input_rel, output_rel, extra);
}

const SiftScopeOps sift_f1_scope_ops = {
	.readable = scope_readable,
	.nscopes = scope_count,
	.layout = scope_layout,
	.key_codes = scope_key_codes,
	.key_members = scope_key_members,
	.upper_paths = scope_upper_paths
};
