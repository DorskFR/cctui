-- What a preview saw, so that its apply rewrites nothing else.
ALTER TABLE privacy_scan_jobs
    ADD COLUMN patterns_hash TEXT,
    ADD COLUMN last_event_id BIGINT;
