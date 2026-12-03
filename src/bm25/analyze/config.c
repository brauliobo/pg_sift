/*
 * bm25/analyze/config.c - analyzer configuration: options, stemmer names, field names, the configuration hash.
 */

#include <ctype.h>

#include "bm25/analyze/analyze.h"

static const struct
{
	const char *name;
	SiftStemmer id;
}			stem_names[] = {
	{"", SIFT_STEM_NONE}, {"none", SIFT_STEM_NONE},
	{"en", SIFT_STEM_EN}, {"english", SIFT_STEM_EN}, {"english_stem", SIFT_STEM_EN},
};

/* Stemmer names the built-in stemmers answer to; any other name is a text search configuration */
static bool
builtin_stemmer(const char *name, SiftStemmer *id)
{
	for (int i = 0; i < lengthof(stem_names); i++)
		if (pg_strcasecmp(name, stem_names[i].name) == 0)
		{
			*id = stem_names[i].id;
			return true;
		}
	return false;
}

/* Configuration */

bool
sift_fields_next(const char **s, const char **name, int *len)
{
	if (*s == NULL)
		return false;
	*name = *s;
	*len = strcspn(*s, ",");
	*s = (*s)[*len] ? *s + *len + 1 : NULL;
	return true;
}

static void
bad_field_names(const char *names)
{
	ereport(ERROR,
			(errcode(ERRCODE_INVALID_PARAMETER_VALUE),
			 errmsg("invalid sift field names \"%s\"", names),
			 errhint("Use lowercase identifiers separated by commas.")));
}

void
sift_analyze_validate_fields(const char *names)
{
	const char *s = *names ? names : NULL,
			   *name;
	int			n = 0,
				len;

	while (sift_fields_next(&s, &name, &len))
	{
		const char *o = names,
				   *prev;
		int			plen;

		if (len == 0 || !(islower((unsigned char) *name) || *name == '_'))
			bad_field_names(names);
		for (int i = 0; i < len; i++)
			if (!(islower((unsigned char) name[i]) || isdigit((unsigned char) name[i]) || name[i] == '_'))
				bad_field_names(names);
		for (int k = 0; k < n && sift_fields_next(&o, &prev, &plen); k++)
			if (plen == len && strncmp(prev, name, len) == 0)
				ereport(ERROR,
						(errcode(ERRCODE_INVALID_PARAMETER_VALUE),
						 errmsg("duplicate sift field \"%.*s\"", len, name)));
		n++;
	}
	if (n > SIFT_MAX_FIELDS || strlen(names) >= SIFT_FIELDS_BYTES)
		ereport(ERROR,
				(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
				 errmsg("a sift index has at most %d fields of at most %d bytes of names", SIFT_MAX_FIELDS,
						SIFT_FIELDS_BYTES - 1),
				 errhint("Index fewer sections, or give them shorter names; sift.field_query weighs the ones that remain.")));
}

static void
config_hash(SiftAnalyzerConfig *cfg)
{
	uint8		key[12 + SIFT_TSCONFIG_BYTES] = {SIFT_ANALYZER_VERSION, cfg->case_fold, cfg->accent_fold, cfg->stemmer};
	int			n = 4;

	if (cfg->stemmer == SIFT_STEM_TS)
	{
		memcpy(key + n, cfg->tsconfig, strlen(cfg->tsconfig) + 1);
		n += strlen(cfg->tsconfig) + 1;
	}

	if (cfg->prefix_len)
	{
		key[n++] = 2;
		key[n++] = cfg->prefix_len;
	}
	if (cfg->nfields)
	{
		key[n++] = 3;
		key[n++] = cfg->nfields;
	}
	if (cfg->keyword)
		key[n++] = 4;
	cfg->hash = sift_term_hash((const char *) key, n);
}

void
sift_analyzer_config_set_synthetic(SiftAnalyzerConfig *cfg, int prefix_len, const char *fields)
{
	int			len;

	cfg->prefix_len = prefix_len;
	memset(cfg->field_names, 0, sizeof(cfg->field_names));
	strlcpy(cfg->field_names, fields, sizeof(cfg->field_names));
	cfg->nfields = 0;
	for (const char *s = *cfg->field_names ? cfg->field_names : NULL, *name; sift_fields_next(&s, &name, &len);)
		if (len == 0 || ++cfg->nfields > SIFT_MAX_FIELDS)
			ereport(ERROR,
					(errcode(ERRCODE_PROGRAM_LIMIT_EXCEEDED),
					 errmsg("sift fields \"%s\" name an empty section or more than %d sections", cfg->field_names, SIFT_MAX_FIELDS),
					 errhint("Recreate the index with at most %d field names and no empty one.", SIFT_MAX_FIELDS)));
	config_hash(cfg);
}

void
sift_analyzer_config_set_keyword(SiftAnalyzerConfig *cfg, bool keyword)
{
	cfg->keyword = keyword;
	config_hash(cfg);
}

void
sift_analyzer_config_set(SiftAnalyzerConfig *cfg, bool case_fold, bool accent_fold,
						 SiftStemmer stemmer)
{
	cfg->case_fold = case_fold;
	cfg->accent_fold = accent_fold;
	cfg->stemmer = stemmer;
	cfg->tsconfig[0] = '\0';
	cfg->keyword = false;
	sift_analyzer_config_set_synthetic(cfg, 0, "");
}

void
sift_analyzer_config_default(SiftAnalyzerConfig *cfg)
{
	sift_analyzer_config_set(cfg, true, true, SIFT_STEM_NONE);
}

void
sift_analyzer_config_set_accent_fold(SiftAnalyzerConfig *cfg, bool accent_fold)
{
	cfg->accent_fold = accent_fold;
	config_hash(cfg);
}

void
sift_analyzer_config_set_stemmer(SiftAnalyzerConfig *cfg, const char *name)
{
	SiftStemmer id;

	if (builtin_stemmer(name, &id))
		cfg->tsconfig[0] = '\0';
	else
	{
		id = SIFT_STEM_TS;
		strlcpy(cfg->tsconfig, name, sizeof(cfg->tsconfig));
	}
	cfg->stemmer = id;
	config_hash(cfg);
}

void
sift_analyzer_config_with_fields(const SiftOptions *opts, const char *fields, SiftAnalyzerConfig *cfg)
{
	sift_analyzer_config_set(cfg, opts->case_folding, opts->accent_folding, SIFT_STEM_NONE);
	sift_analyzer_config_set_stemmer(cfg, sift_options_stemmer(opts));
	/* a configuration's own dictionaries decide what is folded, as for to_tsvector */
	if (cfg->stemmer == SIFT_STEM_TS && !opts->accent_folding_set)
		sift_analyzer_config_set_accent_fold(cfg, false);
	sift_analyzer_config_set_synthetic(cfg, opts->prefix_index, fields);
	if (opts->analyzer == SIFT_ANALYZER_KEYWORD)
	{
		if (cfg->stemmer != SIFT_STEM_NONE || cfg->prefix_len || cfg->nfields)
			ereport(ERROR,
					(errcode(ERRCODE_INVALID_PARAMETER_VALUE),
					 errmsg("analyzer = keyword cannot be combined with stemmer, prefix_index or fields"),
					 errhint("Use analyzer = 'text' for stemming, prefixes or weighted fields, or drop those options for exact keyword matching.")));
		sift_analyzer_config_set_keyword(cfg, true);
	}
}

void
sift_analyzer_config_from_options(const SiftOptions *opts, SiftAnalyzerConfig *cfg)
{
	sift_analyzer_config_with_fields(opts, sift_options_fields(opts), cfg);
}

SiftStemmer
sift_analyze_stemmer(const char *name)
{
	SiftStemmer id;

	return builtin_stemmer(name, &id) ? id : SIFT_STEM_TS;
}

bool
sift_analyzer_config_agrees(const SiftAnalyzerConfig *a, const SiftAnalyzerConfig *b)
{
	return a->case_fold == b->case_fold && a->accent_fold == b->accent_fold && a->stemmer == b->stemmer && strcmp(a->tsconfig, b->tsconfig) == 0 &&
		a->keyword == b->keyword && strcmp(a->field_names, b->field_names) == 0;
}
