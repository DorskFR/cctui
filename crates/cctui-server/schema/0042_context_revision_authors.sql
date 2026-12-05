ALTER TABLE context_item_revisions
    ADD COLUMN IF NOT EXISTS by_user UUID REFERENCES users(id) ON DELETE SET NULL;

-- Only an item's owner could write it, so a human revision is the owner's.
UPDATE context_item_revisions r
   SET by_user = i.user_id
  FROM context_items i
 WHERE r.item_id = i.id AND r.by_session IS NULL AND r.by_user IS NULL;
