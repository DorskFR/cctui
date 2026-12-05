-- Named sets of machines a context item's filter can target.
CREATE TABLE IF NOT EXISTS machine_groups (
    id          UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id     UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name        TEXT NOT NULL,
    machine_ids UUID[] NOT NULL DEFAULT '{}',
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX IF NOT EXISTS machine_groups_owner_name
    ON machine_groups (user_id, lower(name));

-- Every saved version of an item's spec, so an edit can be read back and restored.
CREATE TABLE IF NOT EXISTS context_item_revisions (
    item_id    UUID NOT NULL REFERENCES context_items(id) ON DELETE CASCADE,
    version    INTEGER NOT NULL,
    spec       JSONB NOT NULL,
    by_session TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (item_id, version)
);

INSERT INTO context_item_revisions (item_id, version, spec, by_session, created_at)
SELECT id, version,
       jsonb_build_object(
           'kind', kind, 'name', name, 'title', title, 'body', body, 'scope', scope,
           'scope_ref', scope_ref, 'match', filters, 'tags', to_jsonb(tags), 'enabled', enabled),
       updated_by_session, updated_at
  FROM context_items
 WHERE NOT (pending IS NOT NULL AND created_by_session IS NOT NULL AND version = 1
            AND NOT enabled AND body = '')
ON CONFLICT DO NOTHING;
