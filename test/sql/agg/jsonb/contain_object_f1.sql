-- `doc @> '{...}'` on an object document, as a condition of the WHERE: a member the leaf compares is a test of the leaf; a boolean on an astext leaf is its text and the JSON type
-- `boolean` (the chunks keep the kind of each value, so a string "true" does not pass); a JSON null is the type `null` (agg/plan_contains.c, contains_conjuncts). Every
-- statement runs with sift on and off and the rows are compared (md5 of the sorted rows); `engaged` says the scan ran. jd holds documents that are no object (an array, a
-- string, a number, a JSON null) and values of another type than the leaf says: the rows must still be the same. A path no leaf of the index holds is refused as
-- a condition of the WHERE the scan cannot test (where), naming it.
SET client_min_messages = warning;
-- Format 1: the statements of agg/jsonb/contain_object on a Format 1 index.
SET sift.test_create_format1 = on;
\ir test/common/sql/agg/jsonb/contain_object.sql
