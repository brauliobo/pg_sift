#ifndef SIFT_HOST_PG_REQUESTS_EXPR_H
#define SIFT_HOST_PG_REQUESTS_EXPR_H

/* === f2_expr_requests.h === */
/* === bm25_pg_a.h === */
typedef struct
{
	int64 kind;
	uint64 value;
} Bm25PgLimit;
extern SiftStatus bm25_pg_limit(Bm25PgLimit *a, SiftErrBuf *err);
typedef struct
{
	int64 setting;
} Bm25PgTestSetting;
extern SiftStatus bm25_pg_test_setting(Bm25PgTestSetting *a, SiftErrBuf *err);
typedef struct
{
	int64 resource;
} Bm25PgResourceId;
extern SiftStatus bm25_pg_resource_id(Bm25PgResourceId *a, SiftErrBuf *err);
typedef struct
{
	int64 phase;
} Bm25PgVisitPhase;
extern SiftStatus bm25_pg_visit_phase(Bm25PgVisitPhase *a, SiftErrBuf *err);
typedef struct
{
	void *relation;
	void *info;
} Bm25PgIndexInfo;
extern SiftStatus bm25_pg_index_info(Bm25PgIndexInfo *a, SiftErrBuf *err);
typedef struct
{
	void *state;
	uint64 flags, relid;
} Bm25PgIndexFlags;
extern SiftStatus bm25_pg_index_flags(Bm25PgIndexFlags *a, SiftErrBuf *err);
typedef struct
{
	bool valid;
	void *name;
	uint64 oid;
} Bm25PgRegConfig;
extern SiftStatus bm25_pg_reg_config(Bm25PgRegConfig *a, SiftErrBuf *err);
typedef struct
{
	int64 token, count;
	uint64 config;
	bool lookup_token;
} Bm25PgConfigMap;
extern SiftStatus bm25_pg_config_map(Bm25PgConfigMap *a, SiftErrBuf *err);
typedef struct
{
	int64 token, dictionary, length, count;
	void *word;
	void *lexemes;
	void *result;
	uint64 config;
} Bm25PgLexize;
extern SiftStatus bm25_pg_lexize(Bm25PgLexize *a, SiftErrBuf *err);
typedef struct
{
	bool success;
	int64 action, kind, count;
	void *context;
	void *name;
	const void *options;
	const char *fields;
	const char *index_name;
	uint64 value;
} Bm25PgCacheAction;
extern SiftStatus bm25_pg_cache_action(Bm25PgCacheAction *a, SiftErrBuf *err);
typedef struct
{
	void *slot;
	void *info;
	void *heap;
	void *estate;
	void *values;
	void *nulls;
} Bm25PgFormKeys;
extern SiftStatus bm25_pg_form_keys(Bm25PgFormKeys *a, SiftErrBuf *err);
typedef struct
{
	int64 keys, count;
	void *index;
	void *types;
	void *attributes;
} Bm25PgIncludedColumns;
extern SiftStatus bm25_pg_included_columns(Bm25PgIncludedColumns *a, SiftErrBuf *err);
typedef struct
{
	int64 rows, columns;
	void *heap;
	void *offsets;
	void *attributes;
	void *types;
	void *intlike;
	void *values;
	void *status;
	void *slot;
	uint64 block;
	bool use_table;
} Bm25PgReadAttributes;
extern SiftStatus bm25_pg_read_attributes(Bm25PgReadAttributes *a, SiftErrBuf *err);
typedef struct
{
	bool wait, conflict;
	uint64 relation;
} Bm25PgLockConflicts;
extern SiftStatus bm25_pg_lock_conflicts(Bm25PgLockConflicts *a, SiftErrBuf *err);
#endif
