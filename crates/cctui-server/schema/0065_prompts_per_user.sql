-- A prompt's name and scope are its owner's own: two users may pick the same
-- ones. An ordinary prompt is not resolved by scope, so a user may keep any
-- number of them; every other kind keeps one prompt per scope.
SET LOCAL lock_timeout = '10s';
CREATE UNIQUE INDEX IF NOT EXISTS prompts_user_name_uniq ON prompts (user_id, name);
CREATE UNIQUE INDEX IF NOT EXISTS prompts_user_kind_global_uniq
    ON prompts (user_id, kind)
    WHERE scope_owner IS NULL AND scope_repo IS NULL AND kind <> 'general';
CREATE UNIQUE INDEX IF NOT EXISTS prompts_user_kind_owner_uniq
    ON prompts (user_id, kind, scope_owner)
    WHERE scope_owner IS NOT NULL AND scope_repo IS NULL AND kind <> 'general';
CREATE UNIQUE INDEX IF NOT EXISTS prompts_user_kind_repo_uniq
    ON prompts (user_id, kind, scope_owner, scope_repo)
    WHERE scope_repo IS NOT NULL AND kind <> 'general';
ALTER TABLE prompts DROP CONSTRAINT IF EXISTS prompts_name_key;
DROP INDEX IF EXISTS prompts_kind_global_uniq;
DROP INDEX IF EXISTS prompts_kind_owner_uniq;
DROP INDEX IF EXISTS prompts_kind_repo_uniq;
