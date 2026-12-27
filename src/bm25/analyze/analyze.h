#ifndef SIFT_ANALYZE_H
#define SIFT_ANALYZE_H
#include "core/sift.h"
#define SIFT_TERM_TAIL	(3 + 16)
typedef enum SiftStemmer
{
	SIFT_STEM_NONE = 0,
	SIFT_STEM_EN,				/* Snowball English (Porter2) */
	SIFT_STEM_TS				/* the dictionaries of a PostgreSQL text search configuration (cfg->tsconfig) */
} SiftStemmer;
typedef struct SiftAnalyzerConfig
{
	bool		case_fold;
	bool		accent_fold;
	uint8		stemmer;		/* SiftStemmer */
	uint8		prefix_len;		/* the bag also holds the first 1..prefix_len characters of every word, SEP prefix */
	uint8		nfields;		/* the bag also holds the words of the first nfields sections apart (SIFT_FIELD_BYTE) */
	char		field_names[SIFT_FIELDS_BYTES];	/* their names, comma separated; not part of the hash */
	char		tsconfig[SIFT_TSCONFIG_BYTES];	/* stemmer SIFT_STEM_TS: the text search configuration, as written in the option */
	bool		keyword;		/* the whole text, folded, is the only token (none when it folds to nothing) */
	uint32		hash;			/* of the version and the fields above (prefix_len, nfields, keyword only when set) */
} SiftAnalyzerConfig;
typedef struct SiftToken
{
	const char *str;
	uint16		len;
	uint32		pos;			/* token ordinal, 0-based */
	uint32		start;			/* byte offsets into the source text */
	uint32		end;
} SiftToken;
typedef struct SiftAnalyzer SiftAnalyzer;
typedef struct SiftTermFreq
{
	const char *term;
	uint16		len;
	uint8		tf;				/* saturated at SIFT_MAX_TF */
	uint32		hash;			/* sift_term_hash(term, len) */
	const uint8 *pos;			/* word terms with positions enabled: the occurrences, see sift_analyze_doc; else NULL */
	uint32		poslen;			/* bytes at pos */
	uint32		ref;			/* the inverted buffer's lookup of the term, see sift_inv_admit */
} SiftTermFreq;
typedef struct SiftTokenStream
{
	const char *text;
	int			len;
	int			off;
	uint32		pos;
} SiftTokenStream;
extern void sift_analyzer_config_set(SiftAnalyzerConfig *cfg, bool case_fold, bool accent_fold,
									 SiftStemmer stemmer);
extern void sift_analyzer_config_set_synthetic(SiftAnalyzerConfig *cfg, int prefix_len, const char *fields);
extern int	sift_analyzer_prefix_len(const SiftAnalyzer *a);
extern int	sift_analyzer_field(const SiftAnalyzer *a, const char *name, int len);
extern int	sift_analyzer_nfields(const SiftAnalyzer *a);
extern const char *sift_analyzer_field_names(const SiftAnalyzer *a);
extern int	sift_term_encode_field(char *dst, int field, const char *word, int n);
extern void sift_analyze_validate_fields(const char *names);
extern void sift_analyzer_config_default(SiftAnalyzerConfig *cfg);
extern void sift_analyzer_config_from_options(const SiftOptions *opts, SiftAnalyzerConfig *cfg);
extern SiftTermFreq *sift_analyzer_spare_terms(SiftAnalyzer *a, size_t n);
extern void sift_analyzer_config_from_index(Relation index, SiftAnalyzerConfig *cfg);
typedef struct SiftTsStem SiftTsStem;
extern SiftTsStem *sift_ts_open(const char *config, MemoryContext mcxt);
extern void sift_ts_begin(SiftTsStem *ts);
extern int	sift_ts_stem(SiftTsStem *ts, char *w, int len);
extern SiftAnalyzer *sift_analyzer_create(const SiftAnalyzerConfig *cfg, MemoryContext mcxt);
extern void sift_analyzer_reset(SiftAnalyzer *a);
extern int	sift_analyze_tokens(SiftAnalyzer *a, const char *text, int len, SiftToken **out);
extern void sift_analyze_begin(SiftTokenStream *ts, const char *text, int len);
extern bool sift_analyze_next(SiftAnalyzer *a, SiftTokenStream *ts, SiftToken *tok);
extern void sift_analyzer_set_positions(SiftAnalyzer *a, bool on);
extern int	sift_analyze_doc(SiftAnalyzer *a, const char *text, int len,
							 SiftTermFreq **out, uint32 *dl);
extern void sift_field_dl(const SiftTermFreq *terms, int nterms, int nfields, uint16 *dl);
extern int	sift_analyze_fold(SiftAnalyzer *a, const char *s, int len, char **out);
extern uint64 sift_term_hash64(const char *term, int len);
extern uint32 sift_term_hash(const char *term, int len);
extern int	sift_analyze_stem_en(char *w, int len);
#endif							/* SIFT_ANALYZE_H */
