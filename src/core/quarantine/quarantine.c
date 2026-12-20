/*
 * core/quarantine/quarantine.c - see quarantine.h: the record of a damaged index, the registry the backends share and the rule that tells a standby's passing mix of pages from damage.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/xact.h"
#include "access/xlog.h"
#include "catalog/pg_class.h"
#include "funcapi.h"
#include "lib/stringinfo.h"
#include "miscadmin.h"
#include "storage/lmgr.h"
#include "utils/hsearch.h"
#include "utils/inval.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/resowner.h"
#include "utils/timestamp.h"
#include "utils/tuplestore.h"

#include "core/damage.h"
#include "core/dispatch.h"
#include "core/shm/dsmreg.h"
#include "core/cachebudget.h"
#include "core/errctx.h"
#include "core/limits.h"
#include "core/maint/sched.h"
#include "core/page_io.h"
#include "core/progress.h"
#include "core/meta_peek.h"
#include "core/quarantine/quarantine.h"
#include "core/quarantine/flags.h"
#include "core/quarantine/int.h"
#include "core/sift.h"
#include "core/sql/inspect_ops.h"
#include "core/sql/sql.h"
#include "core/worker.h"

#define QUAR_NAME		"sift_quarantine_2"

/* The worker that flags a metapage is asked for again, by the next plan or write that meets the index, when this long has passed and the flag is still not there (no slot was free) */
#define QUAR_ASK_RETRY_US		(10 * USECS_PER_SEC)

int			sift_on_corruption = SIFT_ON_CORRUPTION_QUARANTINE;

static const struct config_enum_entry on_corruption_options[] = {
	{"quarantine", SIFT_ON_CORRUPTION_QUARANTINE, false},
	{"error", SIFT_ON_CORRUPTION_ERROR, false},
	{NULL, 0, false}
};

static QuarShm *shared;
static bool unavailable;
static bool damage_unseen;		/* damage of a sift index was recorded since a catch last looked, and the SQLSTATE of the last */
static int	damage_code;
/* MEM[MEM-CORE-02]: backend BSS local quarantine + asks (3296 B; COW clean until error) */
QuarEntry	sift_quar_local[QUAR_LOCAL];
static bool unpublished;

void
sift_quarantine_define_gucs(void)
{
	DefineCustomEnumVariable("sift.on_corruption",
							 "What a sift index does when it finds its own damage: quarantine (leave service, queries run on the heap) or error.",
							 "quarantine records the damage, raises the error once, and takes the index out of service: statements plan without it and give the answers of the plain "
							 "plans, writes and VACUUM skip it with a warning, until REINDEX rebuilds it. error only raises the damage and records nothing (the behaviour before 5.0): "
							 "an index that is out of service stays out of service until REINDEX, whatever this says.",
							 &sift_on_corruption, SIFT_ON_CORRUPTION_QUARANTINE, on_corruption_options,
							 PGC_SUSET, 0, NULL, NULL, NULL);
}

static void
quar_init(SIFT_DSM_INIT_ARGS)
{
	QuarShm    *q = ptr;

	memset(q, 0, sizeof(*q));
	LWLockInitialize(&q->lock, sift_tranche_new(QUAR_NAME));
	pg_atomic_init_u32(&q->active_count, 0);
	pg_atomic_init_u32(&q->overflowed, 0);
	pg_atomic_init_u32(&q->nspill, 0);
	pg_atomic_init_u64(&q->gen, 1);
}

QuarShm *
sift_quar_table(void)
{
	if (shared == NULL && !unavailable)
	{
		/* MEM[MEM-SHM-07]: DSM quarantine table sift_quarantine_1 (about 256 kB fixed) */
		unavailable = (shared = sift_dsm_try(QUAR_NAME, sizeof(QuarShm), quar_init)) == NULL;
		if (shared != NULL)
			sift_tranche_register(shared->lock.tranche, QUAR_NAME);
	}
	return shared;
}

bool
sift_quar_is_sift_index(Relation rel)
{
	const SiftCatalog *cat;
	Oid			am;

	if (rel->rd_rel->relkind != RELKIND_INDEX)
		return false;
	cat = sift_catalog();
	am = rel->rd_rel->relam;
	return am == cat->am || am == cat->col_am || am == cat->preagg_am || am == cat->proj_am || am == cat->scope_am;
}

static bool same_file(const QuarEntry *e, const QuarKey *key) { return e->used && e->file.rel == key->rel && e->file.db == key->db && e->file.spc == key->spc; }

/* The entries of the registry in use: the flag in the metapage of a persisted index holds it out of service when its entry is taken, an unpersisted one has only the entry */
int sift_quar_entries(void) { return (int) sift_limit(quarantine_entries, QUAR_ENTRIES); }

static uint32
quar_hash(const QuarKey *key)
{
	uint64		x = (uint64) key->db * UINT64CONST(0x9E3779B97F4A7C15) ^ (uint64) key->spc * UINT64CONST(0xC2B2AE3D27D4EB4F) ^ (uint64) key->rel * UINT64CONST(0x165667B19E3779F9);

	return (uint32) (x >> 40) & (QUAR_HASH_SLOTS - 1);
}

static uint32 quar_next(uint32 p) { return (p + 1) & (QUAR_HASH_SLOTS - 1); }

static uint32
quar_probe(const QuarShm *q, const QuarKey *key)
{
	uint32 p = quar_hash(key);

	while (q->index[p] != 0 && !same_file(&q->entry[q->index[p] - 1], key))
		p = quar_next(p);
	return p;
}

static QuarEntry *
quar_find_raw(QuarShm *q, const QuarKey *key)
{
	int i = q->index[quar_probe(q, key)] - 1;

	return i >= 0 && i < q->nused ? &q->entry[i] : NULL;
}

static QuarEntry *
quar_find(QuarShm *q, const QuarKey *key)
{
	QuarEntry *e = quar_find_raw(q, key);

	return e != NULL && (e - q->entry) < sift_quar_entries() ? e : NULL;
}

static void
quar_unindex(QuarShm *q, QuarEntry *e)
{
	uint32 hole = quar_probe(q, &e->file);
	uint32 mask = QUAR_HASH_SLOTS - 1;

	for (uint32 p = quar_next(hole); q->index[p] != 0; p = quar_next(p))
	{
		uint32 home = quar_hash(&q->entry[q->index[p] - 1].file);

		if (((hole - home) & mask) < ((p - home) & mask))
		{
			q->index[hole] = q->index[p];
			hole = p;
		}
	}
	q->index[hole] = 0;
}

/* The entry of the file in the n entries of list, or the one to take: a free one, else the oldest persisted, else the oldest (only when allow_unpersisted). No allocation and no error: it also runs inside an error */
static QuarEntry *
slot_for(QuarEntry *list, int n, const QuarKey *key, bool allow_unpersisted)
{
	QuarEntry  *free = NULL,
			   *oldest = NULL,
			   *oldest_persisted = NULL;

	for (int i = 0; i < n; i++)
	{
		if (same_file(&list[i], key))
			return &list[i];
		if (!list[i].used && free == NULL)
			free = &list[i];
		if (list[i].used && (oldest == NULL || list[i].detected_at < oldest->detected_at))
			oldest = &list[i];
		if (list[i].used && list[i].persisted && !list[i].unflaggable &&
			(oldest_persisted == NULL || list[i].detected_at < oldest_persisted->detected_at))
			oldest_persisted = &list[i];
	}
	return free ? free : oldest_persisted ? oldest_persisted : (allow_unpersisted ? oldest : NULL);
}

static QuarEntry *slot(QuarEntry *list, int n, const QuarKey *key) { return slot_for(list, n, key, true); }

/* Takes what src holds into the list: a first sighting, another one of the same file, or the counters of the skips since the last hand-over (src's are left zero); true if the file is in force.
 * A replay applies a record of several pages one page at a time, so damage seen during recovery is not taken for damage: only a flag the primary wrote puts an index out of service on a standby */
static bool
take(QuarEntry *e, QuarEntry *src, bool recovery, bool *changed)
{
	bool		was = e->used && e->confirmed;
	bool		replaced = !same_file(e, &src->file);

	if (replaced)
	{
		*e = *src;
		e->confirmed = false;
		e->detections = 0;
		e->skipped_writes = e->skipped_vacuums = e->refused_scans = 0;
	}
	else if (e->sqlerrcode == 0 && e->reason[0] == '\0' && (src->sqlerrcode != 0 || src->reason[0] != '\0'))
		e->sqlerrcode = src->sqlerrcode, strlcpy(e->reason, src->reason, sizeof(e->reason));
	e->detections += src->detections;
	e->skipped_writes += src->skipped_writes;
	e->skipped_vacuums += src->skipped_vacuums;
	e->refused_scans += src->refused_scans;
	e->persisted |= src->persisted;
	e->confirmed |= src->confirmed || (src->detections > 0 && !recovery);
	src->detections = 0;
	src->skipped_writes = src->skipped_vacuums = src->refused_scans = 0;
	*changed |= replaced ? was || e->confirmed : was != e->confirmed;
	return e->confirmed;
}

static bool has_counts(const QuarEntry *e) { return e->used && (e->detections > 0 || e->skipped_writes > 0 || e->skipped_vacuums > 0 || e->refused_scans > 0); }

static QuarEntry *
quar_slot(QuarShm *q, const QuarKey *key)
{
	QuarEntry *e = quar_find_raw(q, key);

	if (e != NULL)
		return e;
	e = q->nused < sift_quar_entries() ? &q->entry[q->nused++] : slot_for(q->entry, sift_quar_entries(), key, false);
	if (e == NULL)
		return NULL;
	if (e->used)
		quar_unindex(q, e);
	q->index[quar_probe(q, key)] = e - q->entry + 1;
	return e;
}

static void set_changed(QuarShm *q, int delta) { pg_atomic_fetch_add_u32(&q->active_count, delta); pg_write_barrier(); pg_atomic_fetch_add_u64(&q->gen, 1); }

/* The n entries of gone leave the backend's own registry and the shared one (q, NULL: none), which holds the files no index has any more (a REINDEX gave the index another, a DROP took it) */
void
sift_quar_reap(QuarShm *q, const QuarEntry *gone, int n)
{
	int			delta = 0;
	bool		reaped = false;

	for (int i = 0; i < n; i++)
		for (int j = 0; j < QUAR_LOCAL; j++)
			if (same_file(&sift_quar_local[j], &gone[i].file) && (!OidIsValid(gone[i].indexoid) || sift_quar_local[j].indexoid == gone[i].indexoid))
				sift_quar_local[j] = (QuarEntry) {0};
	if (q == NULL)
		return;
	LWLockAcquire(&q->lock, LW_EXCLUSIVE);
	for (int i = 0; i < n; i++)
	{
		QuarEntry  *e = quar_find_raw(q, &gone[i].file);

		reaped |= sift_quar_spill_del(q, &gone[i].file);
		if (e == NULL || e->indexoid != gone[i].indexoid)
			continue;
		delta -= e->confirmed;
		quar_unindex(q, e);
		*e = (QuarEntry) {0};
		reaped = true;
	}
	if (reaped)
		set_changed(q, delta);
	LWLockRelease(&q->lock);
}

/* Hands the shared registry what this backend recorded since (q NULL: it has none) */
void
sift_quar_publish(QuarShm *q)
{
	bool		recovery = RecoveryInProgress();
	bool		changed = false, any_unpub = false;
	int			delta = 0;

	if (q == NULL || !unpublished)
		return;
	LWLockAcquire(&q->lock, LW_EXCLUSIVE);
	for (int i = 0; i < QUAR_LOCAL; i++)
		if (has_counts(&sift_quar_local[i]))
		{
			QuarEntry	copy = sift_quar_local[i];
			QuarEntry  *e = quar_slot(q, &copy.file);
			bool		before;

			if (e == NULL)
			{
				pg_atomic_fetch_add_u32(&q->overflowed, 1);
				if (copy.confirmed || !recovery)
					sift_quar_spill_add(q, &copy.file);
				any_unpub = true;
				continue;
			}
			before = e->confirmed;
			sift_quar_spill_del(q, &copy.file);
			delta += (int) take(e, &copy, recovery, &changed) - before;
			sift_quar_local[i].detections = 0;
			sift_quar_local[i].skipped_writes = sift_quar_local[i].skipped_vacuums = sift_quar_local[i].refused_scans = 0;
		}
	if (changed)
		set_changed(q, delta);
	LWLockRelease(&q->lock);
	unpublished = any_unpub;
}

/*
 * The flag SIFT_META_QUARANTINED of the metapage is written by a worker, not by the statement that found the damage (the transaction of a statement that fails rolls its writes back, and
 * a write inside an error is no place for page changes). The ask is made where the damage is recorded, or where a write or VACUUM first skips an index no worker has flagged (a
 * promoted standby, a server that restarted), and the worker is started when the transaction ends, whichever way it ends. A server with no slot for it keeps the registry alone:
 * sift.quarantine says persisted = false, and the next statement that meets the index asks again.
 */
static void key_of(Relation index, QuarKey *key);
static bool overlay_has(Relation index);

#define QUAR_ASKS	8

typedef struct PersistAsk
{
	Oid			index;
	QuarKey		file;
	char		subject[2 * NAMEDATALEN + 2];
} PersistAsk;

static PersistAsk asks[QUAR_ASKS];
static int	nasks;
static bool xact_hooked;
static bool persisting;

/*
 * Whether the worker is to be asked for now: the registry holds the index out of service with no flag in the metapage, none was asked for in the last QUAR_ASK_RETRY_US (a server with
 * no free slot is asked again by the next plan or write), and the metapage can be written. A server with no registry asks every time.
 */
static bool
ask_due(const QuarKey *key)
{
	QuarShm    *q = sift_quar_table();
	QuarEntry  *e;
	TimestampTz now = GetCurrentTimestamp();
	bool		due;

	if (q == NULL)
		return true;
	LWLockAcquire(&q->lock, LW_EXCLUSIVE);
	e = quar_find(q, key);
	due = e != NULL ? (e->confirmed && !e->persisted && !e->unflaggable && now - e->asked_at >= QUAR_ASK_RETRY_US)
		: sift_quar_spill_has(q, key);
	if (due && e != NULL)
		e->asked_at = now;
	LWLockRelease(&q->lock);
	return due;
}

/* What a transaction ended with is handed to the registry, and the workers asked for are started: a session that skips an index and ends (an autovacuum worker) leaves nothing behind in its own memory */
static void
quarantine_xact(XactEvent event, void *arg)
{
	if (!sift_xact_is_end(event))
		return;
	sift_quar_publish(sift_quar_table());
	for (int i = 0; i < nasks; i++)
		if (ask_due(&asks[i].file) && !sift_maint_register_worker_oid(asks[i].index, SIFT_WK_QUARANTINE, asks[i].subject))
			(void) sift_maint_enqueue_here(&(SiftMaintReq) {.db = MyDatabaseId,.rel = asks[i].index,.kind = SIFT_MK_QUARANTINE_MARK,.tier = SIFT_MAINT_TIER_DEFAULT});
	nasks = 0;
}

static void
hook_xact(void)
{
	sift_xact_touch();
	if (!xact_hooked)
	{
		sift_xact_callback(quarantine_xact, NULL);
		xact_hooked = true;
	}
}

static void
ask_persist(Relation index)
{
	PersistAsk *a;

	if (persisting || RecoveryInProgress() || !IsUnderPostmaster || IsParallelWorker() || index->rd_rel->relpersistence == RELPERSISTENCE_TEMP)
		return;
	for (int i = 0; i < nasks; i++)
		if (asks[i].index == RelationGetRelid(index))
			return;
	if (nasks == QUAR_ASKS)
		return;
	hook_xact();
	a = &asks[nasks++];
	a->index = RelationGetRelid(index);
	key_of(index, &a->file);
	snprintf(a->subject, sizeof(a->subject), "%s", sift_worker_subject(index));
}

static bool
shared_flag(const QuarKey *key, bool unflaggable)
{
	QuarShm    *q = sift_quar_table();
	QuarEntry  *e;
	bool		v;

	if (q == NULL)
		return false;
	LWLockAcquire(&q->lock, LW_SHARED);
	e = quar_find(q, key);
	v = e != NULL && (unflaggable ? e->unflaggable : e->persisted);
	LWLockRelease(&q->lock);
	return v;
}

static bool shared_persisted(const QuarKey *key) { return shared_flag(key, false); }
static bool shared_unflaggable(const QuarKey *key) { return shared_flag(key, true); }

static bool
local_persisted(const QuarKey *key)
{
	for (int i = 0; i < QUAR_LOCAL; i++)
		if (same_file(&sift_quar_local[i], key) && sift_quar_local[i].persisted)
			return true;
	return false;
}

static void
mark_persisted(Relation index)
{
	QuarKey		key;
	QuarEntry  *e;
	QuarShm    *q = sift_quar_table();
	int			code = 0;
	char		reason[QUAR_REASON_LEN] = "";
	bool		has_info;

	if (q == NULL)
		return;
	has_info = sift_quar_meta_info(index, &code, reason, sizeof(reason));
	key_of(index, &key);
	LWLockAcquire(&q->lock, LW_EXCLUSIVE);
	sift_quar_spill_del(q, &key);
	if ((e = quar_slot(q, &key)) != NULL)
	{
		if (!same_file(e, &key))
		{
			int delta = !e->confirmed;

			*e = (QuarEntry) {.used = true,.confirmed = true,.file = key,.indexoid = RelationGetRelid(index),.detected_at = GetCurrentTimestamp()};
			set_changed(q, delta);
		}
		if (has_info && e->sqlerrcode == 0 && e->reason[0] == '\0')
			e->sqlerrcode = code, strlcpy(e->reason, reason, sizeof(e->reason));
		e->persisted = true;
	}
	LWLockRelease(&q->lock);
}

static void
mark_unflaggable(const QuarKey *key)
{
	QuarShm    *q = sift_quar_table();
	QuarEntry  *e;

	if (q == NULL)
		return;
	LWLockAcquire(&q->lock, LW_EXCLUSIVE);
	e = quar_find(q, key);
	if (e != NULL)
		e->unflaggable = true;
	LWLockRelease(&q->lock);
}

/* The ops of a metapage that holds the flag: a block 0 that is no metapage is damage, and one of a format this build does not read cannot be flagged by it */
static const SiftInspectOps *
flag_ops(Relation index, SiftMetaPeek peek)
{
	if (peek.status == SIFT_FMT_BAD)
		SIFT_CORRUPT(index, "Block 0 is not a metapage.");
	if (peek.status != SIFT_FMT_KNOWN)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						errmsg("the metapage of sift index \"%s\" cannot hold the quarantine flag", RelationGetRelationName(index)),
						errhint("REINDEX INDEX %s rebuilds it in a format this release reads.", sift_index_ident(index))));
	return sift_meta_quarantine_ops(peek);
}

static void
flag_index(Relation index)
{
	SiftMetaPeek peek = sift_meta_peek_format(index);
	QuarShm    *q = sift_quar_table();
	int			code = 0;
	char		reason[QUAR_REASON_LEN] = "";

	if (q != NULL)
	{
		QuarKey		key;
		QuarEntry  *e;

		key_of(index, &key);
		LWLockAcquire(&q->lock, LW_SHARED);
		if ((e = quar_find(q, &key)) != NULL)
			code = e->sqlerrcode, strlcpy(reason, e->reason, sizeof(reason));
		LWLockRelease(&q->lock);
	}
	flag_ops(index, peek)->quarantine_mark(index, (peek.flags & SIFT_META_QUARANTINED) != 0, code, reason);
	(void) GetCurrentTransactionId();
	CacheInvalidateRelcacheByRelid(RelationGetRelid(index));
	mark_persisted(index);
}

static bool damaged(const ErrorData *e) { return damage_unseen && e->sqlerrcode == damage_code; }

/*
 * The flag of the metapage of a Format 2 index is written by the first write that skips the index, in the transaction of that write, and not by the worker the damage asked for: a crash, a restart
 * or a server with no worker slot left before the worker runs would bring back an index whose entries went stale. A metapage that cannot be written (it is not one, a standby, a temporary index)
 * leaves the worker and the registry to hold the index, and the damage that the attempt finds in a metapage that is one fails the statement once, as any damage does. True when the flag is in the metapage.
 */
static bool
persist_before_write(Relation index, const QuarKey *key)
{
	MemoryContext cx = CurrentMemoryContext;
	SiftMetaPeek peek;

	if (shared_persisted(key))
		return true;
	if (persisting || RecoveryInProgress() || IsParallelWorker() || index->rd_rel->relpersistence == RELPERSISTENCE_TEMP || shared_unflaggable(key))
		return false;
	peek = sift_meta_peek_format(index);
	if ((peek.flags & SIFT_META_QUARANTINED) != 0)
	{
		mark_persisted(index);
		return true;
	}
	if (peek.status != SIFT_FMT_KNOWN || !sift_meta_quarantine_ops(peek)->quarantine_on_write)
		return false;
	persisting = true;
	PG_TRY();
	{
		flag_index(index);
	}
	PG_CATCH();
	{
		ErrorData  *e;

		persisting = false;
		MemoryContextSwitchTo(cx);
		e = CopyErrorData();
		if (damaged(e))
			mark_unflaggable(key);
		FreeErrorData(e);
		PG_RE_THROW();
	}
	PG_END_TRY();
	persisting = false;
	return true;
}

/*
 * The worker: flags the metapage of the index the registry holds out of service, once (a rebuilt index is another file the registry does not hold). A metapage or directory that
 * is damaged itself cannot be written: the registry alone holds the index out of service, said once with a LOG, and no worker is asked for it again.
 */
void
sift_quarantine_main(Datum main_arg)
{
	ErrorContextCallback errctx;
	Oid			indexoid = sift_maint_worker_connect(main_arg, &errctx);
	MemoryContext cx = CurrentMemoryContext;
	Relation	index;
	volatile bool unflaggable = false;

	persisting = true;
	SetCurrentStatementStartTimestamp();
	StartTransactionCommand();
	if ((index = sift_try_open_index(indexoid, RowExclusiveLock)) != NULL)
	{
		if (sift_quar_is_sift_index(index) && (overlay_has(index) || sift_quar_is_spilled(index)))
		{
			QuarKey		file;
			char	   *name = MemoryContextStrdup(cx, RelationGetRelationName(index));

			key_of(index, &file);
			PG_TRY();
			{
				flag_index(index);
			}
			PG_CATCH();
			{
				ErrorData  *e;

				MemoryContextSwitchTo(cx);
				e = CopyErrorData();
				if (!sift_damage_caught(e))
					sift_error_rethrow(e);
				FlushErrorState();
				AbortCurrentTransaction();
				mark_unflaggable(&file);
				ereport(LOG,
						(errmsg("sift index \"%s\" is out of service in the registry of the server only", name),
						 errdetail("Its metapage cannot be flagged: %s", e->detail ? e->detail : e->message),
						 errhint("A restart forgets it until the damage is read again. REINDEX INDEX puts the index back in service.")));
				FreeErrorData(e);
				unflaggable = true;
			}
			PG_END_TRY();
		}
		if (!unflaggable)
			index_close(index, RowExclusiveLock);
	}
	if (!unflaggable)
		CommitTransactionCommand();
}

void sift_damage_prepare(void) { if (sift_on_corruption == SIFT_ON_CORRUPTION_QUARANTINE) sift_quar_publish(sift_quar_table()); }

static void key_of(Relation index, QuarKey *key) { *key = (QuarKey) {.db = index->rd_locator.dbOid,.spc = index->rd_locator.spcOid,.rel = index->rd_locator.relNumber}; }

/* The reason a sift.quarantine row gives: what the error says is wrong, its detail where it has one. Called inside the error being raised, after its text is built */
static void
reason_of(QuarEntry *e)
{
	ErrorData  *ed = CopyErrorData();
	const char *text = ed->detail ? ed->detail : ed->message;

	e->sqlerrcode = ed->sqlerrcode;
	memcpy(e->reason, text, pg_mbcliplen(text, strlen(text), sizeof(e->reason) - 1));
	FreeErrorData(ed);
}

/* The error that raised the damage may be caught (a guard, an EXCEPTION block) and never reach the log: the first cause of an index leaving service is logged here */
static void
log_first_cause(Relation index, const QuarEntry *rec)
{
	ereport(LOG,
			(errmsg("sift index \"%s\" is out of service after damage", RelationGetRelationName(index)),
			 errdetail("First cause, SQLSTATE %s: %s", unpack_sql_state(rec->sqlerrcode), rec->reason)));
}

static void
record(Relation index)
{
	QuarEntry	rec;
	bool		was_out;

	rec = (QuarEntry) {.used = true,.indexoid = RelationGetRelid(index),.detected_at = GetCurrentTimestamp()};
	key_of(index, &rec.file);
	rec.detections = 1;
	reason_of(&rec);
	if (rec.sqlerrcode == ERRCODE_FEATURE_NOT_SUPPORTED || rec.sqlerrcode == ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE)
		return;
	damage_unseen = true;
	damage_code = rec.sqlerrcode;
	if (persisting)
		return;
	was_out = overlay_has(index);
	take(slot(sift_quar_local, QUAR_LOCAL, &rec.file), &rec, RecoveryInProgress(), &(bool) {false});
	unpublished = true;
	sift_quar_publish(sift_quar_table());
	if (!was_out && overlay_has(index))
		log_first_cause(index, &rec);
	ask_persist(index);
}

int
sift_damage_report(Relation index)
{
	Oid			scope;
	bool		diagnostic;
	bool		scoped = sift_errctx_scope(&scope, &diagnostic);
	Relation	rel = index;

	if (sift_on_corruption != SIFT_ON_CORRUPTION_QUARANTINE || diagnostic)
		return 0;
	if (rel == NULL)
	{
		if (!scoped || !IsTransactionState() || !RelationIsValid(rel = RelationIdGetRelation(scope)))
			return 0;
	}
	if (sift_quar_is_sift_index(rel))
		record(rel);
	if (rel != index)
		RelationClose(rel);
	return 0;
}

/*
 * A backend's copy of the files in force: while the generation of the registry is the one it was taken at, the answer is a hash probe with no lock
 */
static struct
{
	uint64		gen;
	QuarKey		key[QUAR_HASH_SLOTS];
	bool		used[QUAR_HASH_SLOTS];
}			confirmed_set;

static void
cache_add(const QuarKey *key)
{
	uint32		p = quar_hash(key);

	while (confirmed_set.used[p])
		p = (p + 1) & (QUAR_HASH_SLOTS - 1);
	confirmed_set.used[p] = true;
	confirmed_set.key[p] = *key;
}

static bool
cache_has(const QuarKey *key)
{
	for (uint32 p = quar_hash(key); confirmed_set.used[p]; p = (p + 1) & (QUAR_HASH_SLOTS - 1))
		if (confirmed_set.key[p].rel == key->rel && confirmed_set.key[p].db == key->db && confirmed_set.key[p].spc == key->spc)
			return true;
	return false;
}

static void
cache_refresh(QuarShm *q)
{
	QuarKey		keys[QUAR_ENTRIES + QUAR_SPILL];
	int			n = 0;
	uint32		ns;

	LWLockAcquire(&q->lock, LW_SHARED);
	confirmed_set.gen = pg_atomic_read_u64(&q->gen);
	for (int i = 0; i < Min(q->nused, sift_quar_entries()); i++)
		if (q->entry[i].confirmed)
			keys[n++] = q->entry[i].file;
	ns = Min(pg_atomic_read_u32(&q->nspill), QUAR_SPILL);
	for (uint32 i = 0; i < ns; i++)
		keys[n++] = q->spill[i];
	LWLockRelease(&q->lock);
	memset(confirmed_set.used, 0, sizeof(confirmed_set.used));
	for (int i = 0; i < n; i++)
		cache_add(&keys[i]);
}

static bool
overlay_has(Relation index)
{
	QuarKey		key;
	QuarShm    *q = sift_quar_table();

	key_of(index, &key);
	for (int i = 0; i < QUAR_LOCAL; i++)
		if (same_file(&sift_quar_local[i], &key) && sift_quar_local[i].confirmed)
			return true;
	if (q == NULL || (pg_atomic_read_u32(&q->active_count) == 0 && pg_atomic_read_u32(&q->nspill) == 0))
		return false;
	if (pg_atomic_read_u64(&q->gen) != confirmed_set.gen)
		cache_refresh(q);
	return cache_has(&key);
}

char *
sift_quarantine_reason(Relation index)
{
	QuarKey		key;
	QuarShm    *q = sift_quar_table();
	char		reason[QUAR_REASON_LEN] = "";

	key_of(index, &key);
	for (int i = 0; i < QUAR_LOCAL && reason[0] == '\0'; i++)
		if (same_file(&sift_quar_local[i], &key))
			strlcpy(reason, sift_quar_local[i].reason, sizeof(reason));
	if (reason[0] == '\0' && q != NULL && pg_atomic_read_u32(&q->active_count) != 0)
	{
		QuarEntry  *e;

		LWLockAcquire(&q->lock, LW_SHARED);
		if ((e = quar_find(q, &key)) != NULL)
			strlcpy(reason, e->reason, sizeof(reason));
		LWLockRelease(&q->lock);
	}
	if (reason[0] == '\0')
		(void) sift_quar_meta_info(index, NULL, reason, sizeof(reason));
	return reason[0] != '\0' ? pstrdup(reason) : NULL;
}

/* A plan that leaves a quarantined index out asks for the worker that flags its metapage when the registry holds it with no flag (a worker that found no slot, or damage a parallel worker found) */
void
sift_quarantine_planned(Relation index)
{
	QuarKey		key;
	QuarShm    *q = sift_quar_table();
	QuarEntry  *e;
	bool		unflagged;

	if (q == NULL || (pg_atomic_read_u32(&q->active_count) == 0 && pg_atomic_read_u32(&q->nspill) == 0))
		return;
	key_of(index, &key);
	LWLockAcquire(&q->lock, LW_SHARED);
	e = quar_find(q, &key);
	unflagged = (e != NULL && e->confirmed && !e->persisted && !e->unflaggable) || (e == NULL && sift_quar_spill_has(q, &key));
	LWLockRelease(&q->lock);
	if (unflagged)
		ask_persist(index);
}

bool sift_index_known_out(Relation index) { return overlay_has(index); }
bool sift_index_out(Relation index, uint32 meta_flags) { return (meta_flags & SIFT_META_QUARANTINED) != 0 || overlay_has(index); }

/* The relations the quarantine is about: a sift or sift_col index in service (a sift_table, or anything else, is never quarantined). sift.on_corruption does not ask: an index that is out of service stays out until REINDEX */
static bool guarded(Relation rel) { return sift_quar_is_sift_index(rel) && rel->rd_index->indisready; }

/* The index is out of service: recorded in this backend, shared registry, or metapage */
bool sift_index_quarantined(Relation index) { return guarded(index) && (overlay_has(index) || sift_quar_meta_flagged(index)); }

bool
sift_quarantine_cost(Relation index, double index_pages, Cost *startup, Cost *total, Selectivity *selectivity, double *correlation, double *pages)
{
	if (!sift_index_quarantined(index))
		return false;
	sift_quarantine_planned(index);
	*startup = *total = 1e30;
	*selectivity = 1.0;
	*correlation = 0.0;
	*pages = Max(index_pages, 1);
	return true;
}

static void
sift_quarantine_skip(Relation index, SiftQuarSkip kind)
{
	QuarKey		key;
	QuarEntry  *e;
	bool		persisted;

	key_of(index, &key);
	persisted = kind == SIFT_SKIP_WRITE && (local_persisted(&key) || persist_before_write(index, &key));
	e = slot(sift_quar_local, QUAR_LOCAL, &key);
	if (!same_file(e, &key))
	{
		*e = (QuarEntry) {.used = true,.confirmed = true,.file = key,.indexoid = RelationGetRelid(index),.detected_at = GetCurrentTimestamp()};
		(void) sift_quar_meta_info(index, &e->sqlerrcode, e->reason, sizeof(e->reason));
		if (!persisted && !shared_persisted(&key))
			ask_persist(index);
	}
	e->persisted |= persisted;
	e->skipped_writes += kind == SIFT_SKIP_WRITE;
	e->skipped_vacuums += kind == SIFT_SKIP_VACUUM;
	e->refused_scans += kind == SIFT_SKIP_SCAN;
	unpublished = true;
	hook_xact();
}

/* One notice for each index and a minute, whatever the writes and VACUUMs that skip it: the count is in sift.quarantine */
static bool
warn_due(Relation index)
{
	static struct
	{
		Oid			relid;
		TimestampTz at;
	}			seen[QUAR_LOCAL];
	TimestampTz now = GetCurrentTimestamp();
	int			at = 0;

	for (int i = 0; i < QUAR_LOCAL; i++)
	{
		if (seen[i].relid == RelationGetRelid(index))
		{
			at = i;
			break;
		}
		if (seen[i].at < seen[at].at)
			at = i;
	}
	if (seen[at].relid == RelationGetRelid(index) && now - seen[at].at < 60 * USECS_PER_SEC)
		return false;
	seen[at].relid = RelationGetRelid(index);
	seen[at].at = now;
	return true;
}

static void
warn_skipped(Relation index, SiftQuarSkip kind)
{
	if (kind == SIFT_SKIP_WRITE && index->rd_index != NULL && index->rd_index->indisunique)
		ereport(ERROR, (errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
						errmsg("sift unique index \"%s\" is quarantined; writes cannot be accepted without enforcing uniqueness", RelationGetRelationName(index)),
						errhint("REINDEX INDEX %s puts it back in service.", sift_index_ident(index))));
	if (!warn_due(index))
		return;
	ereport(WARNING,
			(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
			 errmsg("sift index \"%s\" is quarantined; %s", RelationGetRelationName(index),
					kind == SIFT_SKIP_WRITE ? "the write was not indexed" : "VACUUM skipped it"),
			 errhint("Queries and maintenance run without it. REINDEX INDEX %s puts it back in service.", sift_index_ident(index))));
}

/*
 * The flag of the metapage as a write or a VACUUM finds it now, not as the planner remembers it (sift_quar_meta_flagged): a metapage that went bad since is raised here by the reader that validates it,
 * the damage is recorded and the statement fails once, where the work would go on and write through the state it holds
 */
static bool
meta_flagged_now(Relation index)
{
	SiftMetaPeek peek = sift_meta_peek_format(index);
	const SiftInspectOps *ops = peek.status == SIFT_FMT_KNOWN || peek.status == SIFT_FMT_BAD ? flag_ops(index, peek) : NULL;
	uint32		flags = ops != NULL && ops->quarantine_flags != NULL ? ops->quarantine_flags(index) : peek.flags;

	return (flags & SIFT_META_QUARANTINED) != 0;
}

void
sift_quarantine_mark(Relation index)
{
	QuarKey			key;
	MemoryContext	cx = CurrentMemoryContext;

	if (!sift_quar_is_sift_index(index) || (!overlay_has(index) && !sift_quar_is_spilled(index)))
		return;
	key_of(index, &key);
	if (shared_unflaggable(&key))
		return;
	PG_TRY();
	{
		flag_index(index);
	}
	PG_CATCH();
	{
		ErrorData  *e;

		MemoryContextSwitchTo(cx);
		e = CopyErrorData();
		if (sift_damage_caught(e))
			mark_unflaggable(&key);
		FreeErrorData(e);
		PG_RE_THROW();
	}
	PG_END_TRY();
}

void
sift_quarantine_for_crash(Relation index, const char *reason)
{
	QuarKey key; QuarEntry *e;
	if (!sift_quar_is_sift_index(index)) return;
	key_of(index, &key);
	if ((e = slot(sift_quar_local, QUAR_LOCAL, &key)) == NULL) return;
	if (!same_file(e, &key)) *e = (QuarEntry) {.used = true,.file = key};
	e->confirmed = true; e->indexoid = RelationGetRelid(index); e->detected_at = GetCurrentTimestamp();
	e->sqlerrcode = 0; e->detections++; strlcpy(e->reason, reason, sizeof(e->reason));
	unpublished = true; sift_quar_publish(sift_quar_table()); sift_quarantine_mark(index);
}

bool sift_quarantine_run(Relation index, SiftQuarSkip kind, SiftGuarded fn, void *arg)
{
	if (guarded(index) && (overlay_has(index) || meta_flagged_now(index)))
	{ sift_quarantine_stopped(index, kind); return false; }
	fn(arg); return true;
}

bool sift_damage_caught(const ErrorData *e)
{
	bool damage = damaged(e);
	if (damage) damage_unseen = false;
	return damage;
}

void sift_quarantine_stopped(Relation index, SiftQuarSkip kind) { sift_quarantine_skip(index, kind); warn_skipped(index, kind); }
bool sift_quarantine_skips(Relation index, SiftQuarSkip kind) { if (!sift_index_quarantined(index)) return false; sift_quarantine_stopped(index, kind); return true; }

void
sift_quarantine_require(Relation index, const char *what)
{
	if (sift_index_quarantined(index))
		ereport(ERROR,
				(errcode(ERRCODE_OBJECT_NOT_IN_PREREQUISITE_STATE),
				 errmsg("sift index \"%s\" is quarantined; %s has no result without it", RelationGetRelationName(index), what),
				 errhint("REINDEX INDEX %s puts it back in service.", sift_index_ident(index))));
}

void
sift_quarantine_net(Relation index, uint32 meta_flags)
{
	SharedInvalidationMessage msg;

	if (!sift_index_out(index, meta_flags))
		return;
	sift_quarantine_skip(index, SIFT_SKIP_SCAN);
	msg.rc.id = SHAREDINVALRELCACHE_ID;
	msg.rc.dbId = MyDatabaseId;
	msg.rc.relId = RelationGetRelid(index);
	LocalExecuteInvalidationMessage(&msg);
	msg.rc.relId = index->rd_index->indrelid;
	LocalExecuteInvalidationMessage(&msg);
	ereport(ERROR,
			(errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
			 errmsg("sift index \"%s\" is out of service; the statement must be planned again", RelationGetRelationName(index)),
			 errhint("Run the statement again: it is planned without the index. REINDEX INDEX %s puts it back in service.", sift_index_ident(index))));
}
