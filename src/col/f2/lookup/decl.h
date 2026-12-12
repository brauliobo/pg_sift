#ifndef SIFT_LIST_LOOKUP_DECL_H
#define SIFT_LIST_LOOKUP_DECL_H

#include "postgres.h"
#include "nodes/bitmapset.h"
#include "utils/relcache.h"
#include "col/api/schema.h"

typedef struct SiftListLookupDecl
{
	char	   *list_path;
	char	   *fk;
	char	   *schema[2];
	char	   *relation[2];
	char	   *entity_pk;
	char	   *entity_attr;
	char	   *lk_attr;
	char	   *key[2];
	char	   *raw[2];
	char	   *out[2];
	char	   *where;
	char	   *bypass;
} SiftListLookupDecl;

typedef struct SiftListLookupResolved
{
	Relation	heap[2];
	Relation	journal[2];
	Oid			unique;
	AttrNumber	entity_pk, entity_attr, lk_attr, key[2], out[2];
	int			fk, group, raw[2], bypass;
	List	   *qual;
	List	   *where_columns;
	Bitmapset  *where_value_atts;
	const char *where;
} SiftListLookupResolved;

typedef struct SiftListLookupSource
{
	Relation index;
	Relation base;
	const SiftColSchema *schema;
	const SiftListLookupDecl *decl;
} SiftListLookupSource;

extern bool sift_list_lookup_resolve(const SiftListLookupSource *source, SiftListLookupResolved *r, bool ddl, const Oid *journals);
extern void sift_list_lookup_resolved_close(SiftListLookupResolved *r, LOCKMODE lock);
extern bool sift_list_lookup_open_index(Oid oid, bool ddl, Relation *index);
extern bool sift_list_lookup_prepare_error(int code);
extern void sift_list_lookup_journal_alter(Relation index, Datum before);
extern void sift_list_lookup_ddl(const SiftListLookupSource *source);
extern Node *sift_list_lookup_raw_index_expr(Relation index, AttrNumber att);
extern bool sift_list_lookup_predicate(Relation index, Relation lookup, const char *text, List **qual);
extern bool sift_list_lookup_journal(Relation idx, Oid heap);

extern const char *sift_list_lookup_option(Relation index);
extern SiftListLookupDecl *sift_list_lookup_parse(const char *value, const char *unnest);
extern SiftListLookupSource sift_list_lookup_source(Relation index);
extern void sift_list_lookup_validate(const char *value);

#endif
