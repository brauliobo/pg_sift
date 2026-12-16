-- Derived indexes (sift_preagg, sift_proj, sift_scope) join the quarantine registry and metapage-flag fallback view.
CREATE OR REPLACE VIEW sift.quarantine AS
	SELECT q.index::regclass AS index, q.detected_at, q.persisted, q.error_code, q.reason, q.detections, q.skipped_writes, q.skipped_vacuums, q.refused_scans
	FROM sift._quarantine() q
	JOIN pg_catalog.pg_class c ON c.oid = q.index AND pg_catalog.pg_relation_filenode(c.oid) = q.filenode
	JOIN pg_catalog.pg_index i ON i.indexrelid = c.oid
	WHERE q.confirmed AND sift._may_inspect(i.indrelid)
	UNION ALL
	SELECT c.oid::regclass, NULL::timestamptz, true, NULL::text, 'flagged out of service in its metapage'::text, 0::int8, 0::int8, 0::int8, 0::int8
	FROM pg_catalog.pg_class c
	JOIN pg_catalog.pg_am a ON a.oid = c.relam AND a.amname IN ('sift', 'sift_col', 'sift_preagg', 'sift_proj', 'sift_scope')
	JOIN pg_catalog.pg_index i ON i.indexrelid = c.oid
	WHERE c.relkind = 'i' AND sift._may_inspect(i.indrelid) AND sift._meta_quarantined(c.oid)
	  AND NOT EXISTS (SELECT 1 FROM sift._quarantine() q WHERE q.index = c.oid AND q.confirmed AND pg_catalog.pg_relation_filenode(c.oid) = q.filenode);
COMMENT ON VIEW sift.quarantine IS 'The sift, sift_col, sift_preagg, sift_proj and sift_scope indexes of the database that are out of service because they found their own damage: when, the SQLSTATE and the first error text, how many times the damage was seen and what was skipped since (writes, vacuums and scans that did not use the index). REINDEX puts an index back in service.';
