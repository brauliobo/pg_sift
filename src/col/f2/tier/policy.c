/*
 * col/f2/tier/policy.c - the policies of a relation (sift.tier_policies, sift.ttl_policies), read as the owner of those tables so that a reader of a tiered table needs no privilege on them, and
 * what a session keeps of them: the backend and the cache of each policy, and the tier directory of the last relation it read.
 *
 * A policy id never changes what it names: the location, the endpoint and the namespace of the objects are fixed for it, and sift.set_tier_policy gives a relation that changes them a new id. A
 * backend a session opened for an id is therefore right for as long as there is a ref that names the id.
 */
#include "postgres.h"
#include "core/bounds.h"

#include <sys/stat.h>

#include "catalog/namespace.h"
#include "common/int.h"
#include "executor/spi.h"
#include "miscadmin.h"
#include "storage/fd.h"
#include "utils/builtins.h"
#include "utils/datetime.h"
#include "utils/guc.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/syscache.h"
#include "utils/timestamp.h"

#include "col/f2/meta.h"
#include "col/f2/store/store.h"
#include "col/f2/tier/host.h"
#include "core/cachebudget.h"
#include "core/cache_lru.h"
#include "core/dispatch.h"
#include "core/owner_sql.h"
#include "core/page_io.h"

#define POLICY_SELECT \
	"SELECT policy_id, uri, endpoint, (extract(epoch FROM move_after) * 1000000)::int8, cache_mb, scope_id, db_oid FROM sift.tier_policies WHERE "

static uint32 policies_hash;	/* sift.tier_policies, as last read */

/* The SQL of an extension that is not yet updated to 6.0 has no policy tables: no relation of it has a policy, and only the functions of 6.0 write one */
static void
owner_execute(const SiftOwnerSql *q)
{
	Oid			relid = get_relname_relid("tier_policies", get_namespace_oid("sift", false));

	if (!OidIsValid(relid))
	{
		SIFT_INVARIANT(q->read_only, "sift: a policy write without sift.tier_policies");
		return;
	}
	policies_hash = GetSysCacheHashValue1(RELOID, ObjectIdGetDatum(relid));
	sift_owner_sql(relid, q);
	if (!q->read_only)
		sift_f2_rel_invalidate(relid);
}

static char *
text_col(MemoryContext cx, int col, bool *isnull)
{
	Datum		d = SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, col, isnull);

	return *isnull ? NULL : MemoryContextStrdup(cx, TextDatumGetCString(d));
}

static int64
int_col(int col)
{
	bool		isnull;
	Datum		d = SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, col, &isnull);

	return DatumGetInt64(d);
}

typedef struct PolicyRead
{
	MemoryContext cx;
	SiftTierPolicy *out;
	bool		found;
} PolicyRead;

static void
read_policy(void *arg)
{
	PolicyRead *r = arg;
	bool		isnull;

	r->found = SPI_processed == 1;
	if (r->found)
		*r->out = (SiftTierPolicy) {
			.policy_id = (uint32) DatumGetInt32(SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, 1, &isnull)),
			.uri = text_col(r->cx, 2, &isnull),
			.endpoint = text_col(r->cx, 3, &isnull),
			.move_after_us = int_col(4),
			.cache_mb = (uint32) DatumGetInt32(SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, 5, &isnull)),
			.scope_id = (uint64) int_col(6),
			.db_oid = DatumGetObjectId(SPI_getbinval(SPI_tuptable->vals[0], SPI_tuptable->tupdesc, 7, &isnull))
		};
}

static bool
policy_row(const char *where, Oid argtype, Datum arg, SiftTierPolicy *out)
{
	PolicyRead	r = {CurrentMemoryContext, out, false};
	SiftOwnerSql q = {.sql = psprintf("%s%s", POLICY_SELECT, where),.nargs = 1,.types = &argtype,.values = &arg,.read_only = true,.limit = 1,.expect = SPI_OK_SELECT,
	.rows = read_policy,.out = &r};

	owner_execute(&q);
	pfree((char *) q.sql);
	return r.found;
}

bool
sift_tier_policy_of(Relation rel, SiftTierPolicy *out)
{
	return policy_row("relid::oid = $1", OIDOID, ObjectIdGetDatum(RelationGetRelid(rel)), out);
}

typedef struct TtlRead
{
	MemoryContext cx;
	SiftTtlPolicy *out;
	bool		found;
} TtlRead;

static void
read_ttl(void *arg)
{
	TtlRead    *r = arg;
	bool		isnull;

	r->found = SPI_processed == 1;
	if (r->found)
		*r->out = (SiftTtlPolicy) {.col = text_col(r->cx, 1, &isnull),.retention_us = int_col(2)};
}

bool
sift_ttl_policy_of(Relation rel, SiftTtlPolicy *out)
{
	Datum		arg = ObjectIdGetDatum(RelationGetRelid(rel));
	Oid			argtype = OIDOID;
	TtlRead		r = {CurrentMemoryContext, out, false};
	SiftOwnerSql q = {.sql = "SELECT col, (extract(epoch FROM retention) * 1000000)::int8 FROM sift.ttl_policies WHERE relid::oid = $1",.nargs = 1,.types = &argtype,.values = &arg,
	.read_only = true,.limit = 1,.expect = SPI_OK_SELECT,.rows = read_ttl,.out = &r};

	owner_execute(&q);
	return r.found;
}

/* ---- what a session keeps ---- */

typedef struct Opened
{
	uint32		policy_id;
	bool		loaded;
	bool		retired;		/* the id names another location now: what it opened is closed once no statement of the transaction may read through it */
	SiftTierPolicy policy;
	SiftTierBackend *backend;
	SiftTierCache *cache;
	MemoryContext cx;			/* the policy strings, the backend and the cache: dropping the policy gives them back */
	uint64		used;			/* sift_cache_tick() of the last ask */
	dlist_node	node;
} Opened;

static SiftPinLru opened;
static MemoryContext policy_cx;
static uint64 policies_changes;	/* the invalidations of sift.tier_policies seen; the opened ids were checked against the catalog as of policies_checked of them */
static uint64 policies_checked;

typedef struct CachedRefs
{
	RelFileLocator locator;
	uint64		gen;
	uint64		used;
	int			n;
	SiftTierPartRef *refs;
} CachedRefs;

static CachedRefs cached[8];
static uint64 refs_clock;

static void
refs_drop(CachedRefs *slot)
{
	if (slot->refs != NULL)
		pfree(slot->refs);
	*slot = (CachedRefs) {0};
}

void
sift_tier_refs_forget(const RelFileLocator *locator)
{
	for (int i = 0; i < lengthof(cached); i++)
		if (cached[i].refs != NULL && RelFileLocatorEquals(cached[i].locator, *locator))
			refs_drop(&cached[i]);
}

static void
opened_close(Opened *o)
{
	if (o->cache != NULL)
		sift_tier_cache_close(o->cache);
	if (o->backend != NULL)
		sift_tier_close(o->backend);
	if (o->cx != NULL)
		sift_cache_delete_context(o->cx);
}

/* A statement of the transaction may read through what a policy opened: the budget drops only a policy no statement of it asked for, the one asked for longest ago */
static Opened *
policies_victim(void)
{
	Opened	   *o = sift_lru_first(&opened, Opened, node);

	return o && !sift_cache_used_in_xact(o->used) ? o : NULL;
}

static uint64
policies_oldest(void *ctx pg_attribute_unused())
{
	Opened	   *victim = policies_victim();

	return victim != NULL ? victim->used : UINT64_MAX;
}

static bool
policies_evict_one(void *ctx pg_attribute_unused())
{
	Opened	   *victim = policies_victim();

	if (victim == NULL)
		return false;
	opened_close(victim);
	dlist_delete(&victim->node);
	pfree(victim);
	return true;
}

static void
policies_evict_all(void *ctx pg_attribute_unused())
{
	dlist_mutable_iter it;

	dlist_foreach_modify(it, &opened.eligible)
	{
		Opened	   *o = dlist_container(Opened, node, it.cur);

		opened_close(o);
		dlist_delete(&o->node);
	}
	memset(cached, 0, sizeof(cached));
	if (policy_cx != NULL)
		MemoryContextReset(policy_cx);
}

static const SiftCacheKind policies_kind = {"tier_policies", policies_oldest, policies_evict_one, policies_evict_all};

/*
 * A change to sift.tier_policies, or its drop with the extension, may have given the ids a session opened to other locations: a write of a policy invalidates the table for every session
 * (owner_execute), as DDL does
 */
static void
policies_invalidated(Datum arg pg_attribute_unused(), int cacheid pg_attribute_unused(), uint32 hashvalue)
{
	if (hashvalue == 0 || hashvalue == policies_hash)
		policies_changes++;
}

static MemoryContext
policy_context(void)
{
	if (policy_cx == NULL)
	{
		policy_cx = sift_cache_create_context("sift cache tier policies");
		sift_cache_register(&policies_kind);
		sift_syscache_register(RELOID, policies_invalidated, (Datum) 0);
	}
	return policy_cx;
}

static bool
same_policy(const SiftTierPolicy *a, const SiftTierPolicy *b)
{
	return a->scope_id == b->scope_id && a->move_after_us == b->move_after_us && a->cache_mb == b->cache_mb && strcmp(a->uri, b->uri) == 0 &&
		(a->endpoint == NULL ? b->endpoint == NULL : b->endpoint != NULL && strcmp(a->endpoint, b->endpoint) == 0);
}

/*
 * The catalog says again what each id a session opened names. An id whose row changed (a new move_after or cache size, or another location: DROP EXTENSION and CREATE EXTENSION start the ids
 * again at 1) is another policy: what was opened for the old one is closed once no statement of the transaction may read through it, and the id is opened afresh. A slot whose policy was never
 * read has nothing to check.
 */
static void
revalidate(void)
{
	const uint64 seen = policies_changes;

	dlist_iter it;

	dlist_foreach(it, &opened.eligible)
	{
		Opened	   *o = dlist_container(Opened, node, it.cur);
		SiftTierPolicy now;

		if (!o->loaded)
			continue;
		if (!policy_row("policy_id = $1", INT4OID, Int32GetDatum((int32) o->policy_id), &now))
		{
			o->retired = true;
			continue;
		}
		o->retired |= !same_policy(&now, &o->policy);
		pfree(now.uri);
		if (now.endpoint != NULL)
			pfree(now.endpoint);
	}
	policies_checked = seen;
}

/* The slots of ids that name another location, closed when the transaction no longer reads through them */
static Opened *
opened_for(uint32 policy_id)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, opened_for_visits, count));
	dlist_mutable_iter it;
	Opened	   *o = NULL;

	if (policies_checked != policies_changes)
		revalidate();
	dlist_foreach_modify(it, &opened.eligible)
	{
		Opened	   *entry = dlist_container(Opened, node, it.cur);

		if (entry->retired && !sift_cache_used_in_xact(entry->used))
		{
			opened_close(entry);
			dlist_delete(&entry->node);
			pfree(entry);
		}
		else if (entry->policy_id == policy_id && !entry->retired)
			o = entry;
	}
	if (o == NULL)
	{
		o = MemoryContextAlloc(policy_context(), sizeof(*o));
		*o = (Opened) {.policy_id = policy_id,.cx = sift_cache_create_context_in(policy_context(), "sift cache tier policy")};
		sift_lru_add(&opened, &o->node, false);
	}
	else
		sift_lru_move(&opened, &o->node, false);
	o->used = sift_cache_tick();
	return o;
}

static void
keep_policy(Opened *o, const SiftTierPolicy *p)
{
	MemoryContext cx = o->cx;

	o->policy = (SiftTierPolicy) {.policy_id = p->policy_id,.uri = MemoryContextStrdup(cx, p->uri),.endpoint = p->endpoint != NULL ? MemoryContextStrdup(cx, p->endpoint) : NULL,
	.move_after_us = p->move_after_us,.cache_mb = p->cache_mb,.scope_id = p->scope_id,.db_oid = p->db_oid};
	o->loaded = true;
}

/* The policy a ref names, read once per session and again after a write of sift.tier_policies (revalidate) */
void
sift_tier_policy_by_id(Relation rel, uint32 policy_id, SiftTierPolicy *out)
{
	Opened	   *o = opened_for(policy_id);

	if (!o->loaded)
	{
		MemoryContext old = MemoryContextSwitchTo(o->cx);
		bool		found = policy_row("policy_id = $1", INT4OID, Int32GetDatum((int32) policy_id), &o->policy);

		MemoryContextSwitchTo(old);
		if (!found)
			SIFT_CORRUPT(rel, "The tier directory names policy %u, which sift.tier_policies does not have.", policy_id);
		o->loaded = true;
	}
	*out = o->policy;
}

SiftTierBackend *
sift_tier_backend_try(const SiftTierPolicy *p, SiftTierErr *err)
{
	Opened	   *o = opened_for(p->policy_id);
	MemoryContext old;

	if (!o->loaded)
		keep_policy(o, p);
	if (o->backend == NULL)
	{
		old = MemoryContextSwitchTo(o->cx);
		o->backend = sift_tier_open(&(SiftTierOpen) {.uri = p->uri,.endpoint = p->endpoint}, err);
		MemoryContextSwitchTo(old);
	}
	return o->backend;
}

SiftTierBackend *
sift_tier_backend(const SiftTierPolicy *p)
{
	SiftTierErr err = {0};
	SiftTierBackend *be = sift_tier_backend_try(p, &err);

	if (be == NULL)
		sift_tier_raise(err.code, &err, "cannot open the object store of the tier policy");
	return be;
}

/* The cache is ephemeral by default: in the directory of the temporary files of the server, whose contents a base backup leaves out and a restart removes by this name. When sift.tier_cache_dir is set, cold-tier segments persist there outside PGDATA/backup trees. */
#define TIER_CACHE_PREFIX	"pgsql_tmp_sift_tier."

static char *sift_tier_cache_dir = NULL;

static bool
path_inside_dir(const char *path, const char *base)
{
	size_t		blen;

	if (base == NULL || base[0] == '\0')
		return false;
	blen = strlen(base);
	while (blen > 1 && base[blen - 1] == '/')
		blen--;
	return strncmp(path, base, blen) == 0 && (path[blen] == '\0' || path[blen] == '/');
}

static bool
check_tier_cache_dir(char **newval, void **extra pg_attribute_unused(), GucSource source pg_attribute_unused())
{
	const char *v = *newval;

	if (v == NULL || v[0] == '\0')
		return true;
	if (v[0] != '/' || strlen(v) >= 400)
	{
		GUC_check_errdetail("sift.tier_cache_dir must be empty or an absolute path shorter than 400 bytes.");
		return false;
	}
	if (strstr(v, "/..") != NULL)
	{
		GUC_check_errdetail("sift.tier_cache_dir must not contain \"..\" path components.");
		return false;
	}
	if (DataDir != NULL && path_inside_dir(v, DataDir))
	{
		GUC_check_errdetail("sift.tier_cache_dir must be outside the PostgreSQL data directory so base backups do not include it.");
		return false;
	}
	return true;
}

void
sift_tier_define_gucs(void)
{
	DefineCustomStringVariable("sift.tier_cache_dir",
							   "Optional persistent local NVMe cache root outside the data directory for cold-tier segments (empty: ephemeral pgsql_tmp).",
							   NULL,
							   &sift_tier_cache_dir, "",
							   PGC_SIGHUP, 0, check_tier_cache_dir, NULL, NULL);
}

static void
make_dir(const char *path)
{
	if (MakePGDirectory(path) != 0 && errno != EEXIST)
		ereport(ERROR, (errcode(ERRCODE_IO_ERROR), errmsg("could not create directory \"%s\": %m", path)));
}

SiftTierCache *
sift_tier_cache_try(const SiftTierPolicy *p, SiftTierErr *err)
{
	Opened	   *o = opened_for(p->policy_id);
	char		root[MAXPGPATH],
				dir[MAXPGPATH];
	MemoryContext old;
	bool		persistent = sift_tier_cache_dir != NULL && sift_tier_cache_dir[0] != '\0';

	if (!o->loaded)
		keep_policy(o, p);
	if (o->cache == NULL)
	{
		if (persistent)
		{
			snprintf(dir, sizeof(dir), "%s/db%u-p%u", sift_tier_cache_dir, MyDatabaseId, p->policy_id);
		}
		else
		{
			snprintf(root, sizeof(root), "%s/base/pgsql_tmp", DataDir);
			snprintf(dir, sizeof(dir), "%s/%s%u-%u", root, TIER_CACHE_PREFIX, MyDatabaseId, p->policy_id);
			make_dir(root);
			make_dir(dir);
		}
		old = MemoryContextSwitchTo(o->cx);
		o->cache = sift_tier_cache_open_ext(dir, (uint64) p->cache_mb << 20, SIFT_TIER_CACHE_CHUNK, persistent, err);
		MemoryContextSwitchTo(old);
	}
	return o->cache;
}

SiftTierCache *
sift_tier_cache(const SiftTierPolicy *p)
{
	SiftTierErr err = {0};
	SiftTierCache *c = sift_tier_cache_try(p, &err);

	if (c == NULL)
		sift_tier_raise(err.code, &err, "cannot open the local cache of the tier policy");
	return c;
}

void
sift_tier_raise(SiftTierStatus st, const SiftTierErr *err, const char *what)
{
	int			code = st == SIFT_TIER_E_NO_CURL ? ERRCODE_FEATURE_NOT_SUPPORTED :
		st == SIFT_TIER_E_NO_CRED ? ERRCODE_INVALID_AUTHORIZATION_SPECIFICATION :
		(st == SIFT_TIER_E_ARG || st == SIFT_TIER_E_URI || st == SIFT_TIER_E_TOO_LARGE) ? ERRCODE_INVALID_PARAMETER_VALUE :
		(st == SIFT_TIER_E_CORRUPT || st == SIFT_TIER_E_MISMATCH) ? ERRCODE_DATA_CORRUPTED :
		st == SIFT_TIER_E_NOT_FOUND ? ERRCODE_UNDEFINED_OBJECT : ERRCODE_IO_ERROR;

	ereport(ERROR, (errcode(code), errmsg("sift: %s: %s", what, err->msg)));
}

const SiftTierPartRef *
sift_tier_refs(Relation rel, int *n)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	SiftTierPartRef *refs;
	CachedRefs *victim = &cached[0];

	*n = (int) meta.ntier_parts;
	if (meta.ntier_parts == 0)
		return NULL;
	for (int i = 0; i < lengthof(cached); i++)
	{
		CachedRefs *slot = &cached[i];

		if (slot->refs != NULL && RelFileLocatorEquals(slot->locator, rel->rd_locator))
		{
			if (slot->gen == meta.tier_dir_gen && slot->n == *n)
			{
				slot->used = ++refs_clock;
				return slot->refs;
			}
			victim = slot;
			break;
		}
		if (slot->used < victim->used)
			victim = slot;
	}
	refs = sift_manifest_read_tier(rel, &meta, n);
	refs_drop(victim);
	*victim = (CachedRefs) {.locator = rel->rd_locator, .gen = meta.tier_dir_gen, .used = ++refs_clock,
		.n = *n, .refs = MemoryContextAlloc(policy_context(), *n * sizeof(*refs))};
	memcpy(victim->refs, refs, *n * sizeof(*refs));
	pfree(refs);
	return victim->refs;
}

static const CachedRefs *
cached_refs_match(const RelFileLocator *locator, uint64 gen, int n)
{
	for (int i = 0; i < lengthof(cached); i++)
	{
		CachedRefs *slot = &cached[i];

		if (slot->refs != NULL && RelFileLocatorEquals(slot->locator, *locator) &&
			slot->gen == gen && slot->n == n)
		{
			slot->used = ++refs_clock;
			return slot;
		}
	}
	return NULL;
}

bool
sift_tier_ref_find(Relation rel, uint64 part_gen, SiftTierPartRef *out)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	const CachedRefs *hit;

	if (meta.ntier_parts == 0)
		return false;
	hit = cached_refs_match(&rel->rd_locator, meta.tier_dir_gen, (int) meta.ntier_parts);
	if (hit != NULL)
	{
		const SiftTierPartRef *r = sift_tier_refs_find(hit->refs, hit->n, part_gen);

		if (r != NULL && out != NULL)
			*out = *r;
		return r != NULL;
	}
	return sift_manifest_find_tier(rel, &meta, part_gen, out, NULL);
}

int
sift_tier_ref_find_batch(Relation rel, const uint64 *part_gens, int n, SiftTierPartRef *out, bool *found)
{
	SiftColMetaPageData meta = sift_col_meta_read(rel);
	const CachedRefs *hit;

	if (n <= 0)
		return 0;
	if (meta.ntier_parts == 0)
	{
		for (int i = 0; i < n; i++)
			found[i] = false;
		return 0;
	}
	hit = cached_refs_match(&rel->rd_locator, meta.tier_dir_gen, (int) meta.ntier_parts);
	if (hit != NULL)
	{
		int			nfound = 0;

		for (int i = 0; i < n; i++)
		{
			const SiftTierPartRef *r = sift_tier_refs_find(hit->refs, hit->n, part_gens[i]);

			found[i] = (r != NULL);
			if (r != NULL)
			{
				out[i] = *r;
				nfound++;
			}
		}
		return nfound;
	}
	return sift_manifest_find_tier_batch(rel, &meta, part_gens, n, out, found, NULL);
}

int
sift_tier_time_slot(Relation rel, const SiftF2Store *store, const char *col)
{
	for (int s = 0; s < SIFT_MANIFEST_TIME_COLS; s++)
	{
		int			leaf = store->spec.time_cols[s] - 1;
		int			attno = leaf >= 0 ? store->leaf_attno[leaf] : 0;

		if (attno > 0 && strcmp(NameStr(TupleDescAttr(RelationGetDescr(rel), attno - 1)->attname), col) == 0)
			return s;
	}
	return -1;
}

int64
sift_tier_cutoff(const SiftF2Store *store, int slot, TimestampTz now, int64 span_us)
{
	int64		t,
				unit = store->time_unit[slot];

	if (pg_sub_s64_overflow(now, span_us, &t))
		t = PG_INT64_MIN;
	return t / unit + (t % unit > 0 ? 1 : 0);
}

/* ---- the writes of sift.set_tier_policy, sift.clear_tier_policy and sift.set_ttl ---- */

static void
write_as_owner(const char *sql, int nargs, const Oid *types, const Datum *values, const char *nulls, int expect)
{
	SiftOwnerSql q = {.sql = sql,.nargs = nargs,.types = types,.values = values,.nulls = nulls,.expect = expect};

	owner_execute(&q);
}

void
sift_tier_policy_put(Relation rel, const char *uri, Interval *move_after, const char *endpoint, uint64 scope_id)
{
	Oid			types[] = {OIDOID, TEXTOID, INTERVALOID, TEXTOID, INT8OID, OIDOID};
	Datum		values[] = {ObjectIdGetDatum(RelationGetRelid(rel)), CStringGetTextDatum(uri), IntervalPGetDatum(move_after),
	endpoint != NULL ? CStringGetTextDatum(endpoint) : (Datum) 0, Int64GetDatum((int64) scope_id), ObjectIdGetDatum(MyDatabaseId)};

	write_as_owner("INSERT INTO sift.tier_policies (relid, uri, move_after, endpoint, scope_id, db_oid) VALUES ($1, $2, $3, $4, $5, $6)", 6, types, values,
				   endpoint != NULL ? "      " : "   n  ", SPI_OK_INSERT);
}

void
sift_tier_policy_set_move_after(Relation rel, Interval *move_after)
{
	Oid			types[] = {OIDOID, INTERVALOID};
	Datum		values[] = {ObjectIdGetDatum(RelationGetRelid(rel)), IntervalPGetDatum(move_after)};

	write_as_owner("UPDATE sift.tier_policies SET move_after = $2 WHERE relid::oid = $1", 2, types, values, NULL, SPI_OK_UPDATE);
}

void
sift_tier_policy_delete(Relation rel)
{
	Oid			types[] = {OIDOID};
	Datum		values[] = {ObjectIdGetDatum(RelationGetRelid(rel))};

	write_as_owner("DELETE FROM sift.tier_policies WHERE relid::oid = $1", 1, types, values, NULL, SPI_OK_DELETE);
}

void
sift_ttl_policy_put(Relation rel, const char *col, Interval *retention)
{
	Oid			types[] = {OIDOID, TEXTOID, INTERVALOID};
	Datum		values[] = {ObjectIdGetDatum(RelationGetRelid(rel)), CStringGetTextDatum(col), IntervalPGetDatum(retention)};

	write_as_owner("INSERT INTO sift.ttl_policies (relid, col, retention) VALUES ($1, $2, $3) ON CONFLICT (relid) DO UPDATE SET col = $2, retention = $3", 3, types, values, NULL,
				   SPI_OK_INSERT);
}

void
sift_ttl_policy_delete(Relation rel)
{
	Oid			types[] = {OIDOID};
	Datum		values[] = {ObjectIdGetDatum(RelationGetRelid(rel))};

	write_as_owner("DELETE FROM sift.ttl_policies WHERE relid::oid = $1", 1, types, values, NULL, SPI_OK_DELETE);
}

typedef struct AllRead
{
	MemoryContext cx;
	SiftTierPolicyRow *rows;
	int			n;
} AllRead;

static void
read_all(void *arg)
{
	AllRead    *r = arg;

	r->n = (int) SPI_processed;
	r->rows = MemoryContextAlloc(r->cx, Max(r->n, 1) * sizeof(SiftTierPolicyRow));
	for (int i = 0; i < r->n; i++)
	{
		bool		isnull;
		HeapTuple	t = SPI_tuptable->vals[i];

		r->rows[i].relid = DatumGetObjectId(SPI_getbinval(t, SPI_tuptable->tupdesc, 1, &isnull));
		r->rows[i].uri = MemoryContextStrdup(r->cx, TextDatumGetCString(SPI_getbinval(t, SPI_tuptable->tupdesc, 2, &isnull)));
		r->rows[i].scope_id = (uint64) DatumGetInt64(SPI_getbinval(t, SPI_tuptable->tupdesc, 3, &isnull));
	}
}

SiftTierPolicyRow *
sift_tier_policy_all(int *n)
{
	AllRead		r = {CurrentMemoryContext, NULL, 0};
	SiftOwnerSql q = {.sql = "SELECT relid::oid, uri, scope_id FROM sift.tier_policies ORDER BY policy_id",.read_only = true,.expect = SPI_OK_SELECT,.rows = read_all,.out = &r};

	owner_execute(&q);
	*n = r.n;
	return r.rows;
}
