#!/usr/bin/env bash
. "${SIFT_REPO:?}/test/t/lib/common.bash"

plan 14
node_init native 2 "autovacuum = off
sift.async_maintenance = off
sift.format_version = '2.1'
max_parallel_maintenance_workers = 0"
node_start native || bail "start failed"

sql native <<'SQL' || bail "non-text fixtures failed"
CREATE EXTENSION pg_sift;
CREATE EXTENSION pg_sift_test;
CREATE TABLE native_keys (id int, t text, j jsonb, v tsvector);
ALTER TABLE native_keys ALTER COLUMN j SET COMPRESSION pglz;
INSERT INTO native_keys VALUES
	(1, 'heading alpha beta', jsonb_build_object('verylong', repeat('élan alpha beta ', 131072)),
		(SELECT string_agg(quote_literal(rpad('lex' || lpad(i::text, 3, '0'), 1750, 'x')) || ':7C,19A', ' ')::tsvector FROM generate_series(1, 500) i)),
	(2, NULL, '{"aa": ["alpha", {"esc\tkey": "a\nb\u0001c", "truth": true}], "nul": null, "num": -12.3400}',
		'''beta'':7C,19A ''alpha'':3B ''foo''''bar'':8 ''slash\\name'':52'::tsvector),
	(3, 'heading omega', '"scalar alpha beta"', '''alpha beta'':9A ''élan'':1'),
	(4, 'only text', NULL, ''::tsvector),
	(5, NULL, NULL, NULL);
ALTER TABLE native_keys ALTER COLUMN j SET STORAGE EXTERNAL;
INSERT INTO native_keys VALUES
	(6, 'heading alpha', (repeat('[', 48) || '{"empty": {}, "arr": [], "omega": "alpha beta", "n": 1e131071, "f": -1e-16000}' ||
		repeat(']', 48))::jsonb, '''gamma'':1');
ALTER TABLE native_keys ALTER COLUMN j SET STORAGE EXTENDED;
ALTER TABLE native_keys ALTER COLUMN j SET COMPRESSION lz4;
INSERT INTO native_keys VALUES
	(7, 'heading beta', jsonb_build_array(repeat('omega beta café ', 8192), false), '''omega'':42D');
INSERT INTO native_keys
SELECT 8, 'wide object', jsonb_object_agg('key' || i, jsonb_build_array(i, NULL, 'entry' || i, repeat('bird ', 20))), NULL
FROM generate_series(1, 120) i;
CREATE TABLE text_keys AS SELECT id, t, j::text AS j, v::text AS v FROM native_keys;

CREATE INDEX native_ids ON native_keys USING sift ((id::text)) WITH (analyzer = 'keyword');
CREATE INDEX text_ids ON text_keys USING sift ((id::text)) WITH (analyzer = 'keyword');

CREATE FUNCTION responses(idx regclass, facet regclass, queries text[]) RETURNS text LANGUAGE sql AS $$
	SELECT string_agg('[' || hits || ']', '' ORDER BY ord)
	FROM unnest(queries) WITH ORDINALITY AS q(query, ord),
	LATERAL (
		SELECT coalesce(string_agg(value || ':' || count, ',' ORDER BY value), '') AS hits
		FROM sift.facets(idx, facet, query, NULL)
	) AS result
$$;
CREATE FUNCTION posting_digest(idx regclass, rel regclass) RETURNS text LANGUAGE plpgsql AS $$
DECLARE digest text;
BEGIN
	EXECUTE format('SELECT md5(string_agg((p.term, d.id, p.tf, p.dl)::text, E''\n'' ORDER BY p.term COLLATE "C", d.id))
		FROM sift._test_postings($1) p JOIN %s d ON d.ctid = p.tid', rel) INTO digest USING idx;
	RETURN digest;
END $$;
SQL

for mem in 1024 4096; do
	while IFS='|' read -r keys predicates; do
		peak=$(sql native "CREATE INDEX text_idx ON text_keys USING sift ($keys) WITH (prefix_index = 3)" \
			"SET maintenance_work_mem = '${mem}kB'" \
			"SET sift.test_build_peak = 0" \
			"CREATE INDEX native_idx ON native_keys USING sift ($keys) WITH (prefix_index = 3)" \
			"SELECT current_setting('sift.test_build_peak'), (SELECT count(*) FROM sift.check('native_idx', true))") ||
			bail "build failed for ($keys) at $mem KiB"
		diag "($keys) at $mem KiB (peak, check): $peak"
		check "($keys) fits at $mem KiB" bash -c \
			'[[ $1 =~ ^([1-9][0-9]*)kB\|0$ && ${BASH_REMATCH[1]} -le $2 ]]' _ "$peak" "$mem"
		parity=$(sql native "SELECT r = s AND r ~ '[0-9]+:' AND p = q, r, p FROM
			(SELECT responses('native_idx', 'native_ids', $predicates) r, responses('text_idx', 'text_ids', $predicates) s,
				posting_digest('native_idx', 'native_keys') p, posting_digest('text_idx', 'text_keys') q) comparison") ||
			bail "query failed for ($keys)"
		diag "($keys) at $mem KiB (text parity, query results, posting digest): $parity"
		check "($keys) answers with identical hits and postings at $mem KiB" test "${parity%%|*}" = t
		sql native "DROP INDEX native_idx, text_idx" || bail "drop failed"
	done <<'DATA'
j|ARRAY[$$alpha$$, $$"alpha beta"$$, $$"beta élan"$$, $$él*$$, $$veryl*$$, $$truth AND true$$, $$null$$, $$café OR scalar$$, $$empty OR omega$$, $$"esc tkey"$$, $$12.34*$$, $$u0001c$$, $$key119 AND entry119$$]
v|ARRAY[$$"alpha beta"$$, $$gamma$$, $$lex01*$$, $$"7c 19a"$$, $$3b$$, $$8 AND foo$$, $$52 AND slash$$, $$éla*$$, $$9a$$, $$omeg*$$]
t, j|ARRAY[$$t:heading$$, $$j:alpha$$, $$j:"alpha beta"$$, $$t:"heading alpha"$$, $$t:head* AND j:omeg*$$, $$t:heading AND j:él*$$, $$t:omega AND j:scalar$$, $$t:only$$, $$j:truth$$, $$j:empty$$, $$j:veryl*$$, $$t:heading AND j:beta NOT j:omega$$]
DATA
done

sql native "SET maintenance_work_mem = '1024kB'" \
	"CREATE TABLE converted (k bytea)" \
	"INSERT INTO converted VALUES (decode(repeat('61', 110000), 'hex'))" \
	"CREATE INDEX converted_idx ON converted USING sift (k)" \
	"DROP INDEX converted_idx" || bail "fitting type output failed"
check "a fitting converted key can be indexed" test "$(sql native "SELECT count(*) FROM converted")" = 1
refused=$(sql native "SET maintenance_work_mem = '1024kB'" \
	"INSERT INTO converted VALUES (decode(repeat('61', 600000), 'hex'))" \
	"DO \$\$ BEGIN
		CREATE INDEX converted_idx ON converted USING sift (k);
	EXCEPTION WHEN SQLSTATE '53000' THEN
		RETURN;
	END \$\$" "SELECT to_regclass('converted_idx') IS NULL") ||
	bail "oversized type output returned the wrong SQLSTATE"
check "one converted key larger than maintenance_work_mem raises 53000" test "$refused" = t
