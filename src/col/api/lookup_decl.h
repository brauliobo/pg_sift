#ifndef SIFT_COL_API_LOOKUP_DECL_H
#define SIFT_COL_API_LOOKUP_DECL_H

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

extern SiftListLookupDecl *sift_list_lookup_parse(const char *value, const char *unnest);

#endif
