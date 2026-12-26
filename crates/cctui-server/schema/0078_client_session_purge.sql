-- Sessions of a client key can be deleted for good some hours after their last
-- activity. Everything here is off until a key gets the field and a person
-- confirms it.
SET LOCAL lock_timeout = '10s';

ALTER TABLE client_keys
    ADD COLUMN IF NOT EXISTS delete_after_hours INTEGER
        CHECK (delete_after_hours BETWEEN 1 AND 8760),
    ADD COLUMN IF NOT EXISTS purge_changed_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS purge_armed_at TIMESTAMPTZ;

-- A session from before the last change of its key is never deleted, so the
-- time of that change is not left to the code that makes it.
CREATE OR REPLACE FUNCTION public.client_keys_purge_changed() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF TG_OP = 'INSERT'
       OR (NEW.profile_id, NEW.machine_id, NEW.working_dir, NEW.delete_after_hours)
          IS DISTINCT FROM (OLD.profile_id, OLD.machine_id, OLD.working_dir, OLD.delete_after_hours)
    THEN
        NEW.purge_changed_at := clock_timestamp();
        NEW.purge_armed_at := NULL;
    END IF;
    RETURN NEW;
END;
$$;
CREATE OR REPLACE TRIGGER client_keys_purge_changed
    BEFORE INSERT OR UPDATE ON client_keys
    FOR EACH ROW EXECUTE FUNCTION public.client_keys_purge_changed();

-- `sends_recorded`: every message the key ever sent is in client_messages.
-- `person_at`: a person last had a hand in the session through this server.
ALTER TABLE client_sessions
    ADD COLUMN IF NOT EXISTS sends_recorded BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN IF NOT EXISTS person_at TIMESTAMPTZ;

-- What the key said, by hash: a turn of the user that is not in here was
-- written by somebody else.
CREATE TABLE IF NOT EXISTS client_messages (
    session_id TEXT NOT NULL REFERENCES client_sessions (session_id) ON DELETE CASCADE,
    turn       UUID NOT NULL,
    digest     BYTEA NOT NULL,
    sent_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (session_id, turn)
);

-- NULL: the daemon is too old to delete a session's files.
ALTER TABLE machines ADD COLUMN IF NOT EXISTS session_purge BOOLEAN;

-- A deletion under way. `asked`: the machine was told and has not said done.
-- `kept`: it said why not, and is asked again at next_try_at. `machine_done`:
-- nothing of the session is left on the machine.
CREATE TABLE IF NOT EXISTS session_purges (
    session_id     TEXT PRIMARY KEY,
    key_id         UUID NOT NULL REFERENCES auth_keys (id) ON DELETE CASCADE,
    machine_id     UUID NOT NULL REFERENCES machines (id) ON DELETE CASCADE,
    state          TEXT NOT NULL CHECK (state IN ('asked', 'kept', 'machine_done')),
    command_id     UUID NOT NULL,
    reason         TEXT,
    attempts       INTEGER NOT NULL DEFAULT 1,
    first_asked_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    sent_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    next_try_at    TIMESTAMPTZ NOT NULL,
    answered_at    TIMESTAMPTZ,
    files          BIGINT NOT NULL DEFAULT 0,
    bytes          BIGINT NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS session_purges_key_idx ON session_purges (key_id);

-- The latest sign of life of a session, whoever gave it. That it ended after its
-- machine was told to delete it is none: the deletion ends it.
CREATE OR REPLACE FUNCTION public.session_last_activity(p_session text) RETURNS timestamptz
    LANGUAGE sql STABLE
    AS $$
    SELECT GREATEST(s.registered_at, s.last_tool_at, s.archived_at, s.todo_updated_at,
        s.pinned_at, s.last_keepalive_at,
        CASE WHEN s.ended_at < COALESCE(p.first_asked_at, 'infinity') THEN s.ended_at END,
        (SELECT max(created_at) FROM stream_events WHERE session_id = p_session
            AND (event_type <> 'session_ended' OR created_at < COALESCE(p.first_asked_at, 'infinity'))),
        (SELECT max(created_at) FROM session_token_usage WHERE session_id = p_session),
        (SELECT max(occurred_at) FROM events WHERE session_id = p_session
            AND (kind <> 'session.ended' OR occurred_at < COALESCE(p.first_asked_at, 'infinity'))),
        (SELECT max(issued_at) FROM commands WHERE session_id = p_session),
        (SELECT max(sent_at) FROM client_messages WHERE session_id = p_session),
        (SELECT person_at FROM client_sessions WHERE session_id = p_session))
      FROM sessions s LEFT JOIN session_purges p ON p.session_id = s.id AND p.state <> 'kept'
     WHERE s.id = p_session
$$;

-- Why the row of this session may not go; NULL for no reason known here. The
-- missing confirmation comes last: before it, everything else says what would
-- be deleted. Asked by the sweep and again by purge_session.
CREATE OR REPLACE FUNCTION public.session_purge_blocker(p_session text) RETURNS text
    LANGUAGE plpgsql STABLE
    AS $$
DECLARE
    s sessions%ROWTYPE;
    c client_keys%ROWTYPE;
    cs client_sessions%ROWTYPE;
    k auth_keys%ROWTYPE;
    last timestamptz;
BEGIN
    SELECT * INTO s FROM sessions WHERE id = p_session;
    IF NOT FOUND THEN RETURN 'unknown_session'; END IF;
    SELECT * INTO cs FROM client_sessions WHERE session_id = p_session;
    IF NOT FOUND THEN RETURN 'not_of_a_key'; END IF;
    SELECT * INTO c FROM client_keys WHERE key_id = cs.key_id;
    IF NOT FOUND THEN RETURN 'key_ended'; END IF;
    SELECT * INTO k FROM auth_keys WHERE id = cs.key_id AND kind = 'client';
    IF NOT FOUND OR k.revoked_at IS NOT NULL OR k.expires_at IS NULL OR k.expires_at <= now()
       OR EXISTS (SELECT 1 FROM users u WHERE u.id = k.user_id
                   AND (u.revoked_at IS NOT NULL OR u.disabled_at IS NOT NULL)) THEN
        RETURN 'key_ended';
    END IF;
    IF c.delete_after_hours IS NULL THEN RETURN 'not_wanted'; END IF;
    IF s.user_id IS DISTINCT FROM k.user_id OR s.machine_uuid IS DISTINCT FROM c.machine_id
       OR NOT EXISTS (SELECT 1 FROM machines m WHERE m.id = c.machine_id
                       AND m.revoked_at IS NULL AND m.deleted_at IS NULL) THEN
        RETURN 'other_machine';
    END IF;
    IF s.adapter_id <> 'claude-code' THEN RETURN 'other_harness'; END IF;
    IF s.pinned THEN RETURN 'pinned'; END IF;
    IF cs.person_at IS NOT NULL THEN RETURN 'person_wrote'; END IF;
    IF NOT cs.sends_recorded THEN RETURN 'not_recorded'; END IF;
    IF EXISTS (SELECT 1 FROM open_prompts o WHERE o.session_id = p_session) THEN
        RETURN 'open_prompt';
    END IF;
    IF NOT COALESCE(s.status IN ('ended', 'failed', 'archived')
                    OR s.tempo IN ('idle', 'hibernated', 'dead')
                    OR (s.tempo IS NULL AND s.agent_state IN ('done', 'idle')), FALSE) THEN
        RETURN 'running';
    END IF;
    IF s.room_id IS NOT NULL OR s.parent_id IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM client_sessions p WHERE p.session_id = s.parent_id AND p.key_id = cs.key_id)
       OR EXISTS (SELECT 1 FROM bookmarks WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM session_message_pins WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM inbox_lanes WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM inbox_events
                   WHERE p_session IN (delivered_session_id, parent_session_id))
       OR EXISTS (SELECT 1 FROM scheduled_turns WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM schedule_proposals WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM session_timers WHERE session_id = p_session AND timer_at IS NOT NULL)
       OR EXISTS (SELECT 1 FROM session_user_actions WHERE session_id = p_session AND status = 'open')
       OR EXISTS (SELECT 1 FROM room_messages WHERE sender_session_id = p_session)
       OR EXISTS (SELECT 1 FROM session_rooms WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM cctuiverse_links WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM cold_holds
                   WHERE p_session IN (target_session_id, sender_session_id))
       OR EXISTS (SELECT 1 FROM voice_handovers WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM spawn_tree_grants WHERE p_session IN (root_id, parent_id, child_id))
       OR EXISTS (SELECT 1 FROM auth_keys WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM archive_index WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM archive_manifest WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM dispatch_handles WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM dispatch_identities WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM dispatch_pending WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM dispatch_policy_uses WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM dispatch_records WHERE session_id = p_session)
       OR EXISTS (SELECT 1 FROM dispatch_record_dismissals WHERE session_id = p_session)
    THEN
        RETURN 'in_use';
    END IF;
    last := public.session_last_activity(p_session);
    IF c.purge_changed_at IS NULL OR last IS NULL OR last <= c.purge_changed_at THEN
        RETURN 'key_changed';
    END IF;
    IF last > now() - make_interval(hours => c.delete_after_hours) THEN RETURN 'not_quiet'; END IF;
    IF c.purge_armed_at IS NULL THEN RETURN 'not_confirmed'; END IF;
    RETURN NULL;
END;
$$;

-- The sessions that came out of this one: children, forks and follow-ups.
CREATE OR REPLACE FUNCTION public.session_offspring(p_session text) RETURNS SETOF text
    LANGUAGE sql STABLE
    AS $$
    SELECT id FROM sessions WHERE (parent_id = p_session OR thread_root_id = p_session) AND id <> p_session
    UNION
    SELECT x FROM session_followup_ops o, unnest(ARRAY[o.target_session_id, o.queued_session_id]) x
     WHERE o.source_session_id = p_session AND x IS NOT NULL AND x <> p_session
       AND EXISTS (SELECT 1 FROM sessions WHERE id = x)
    UNION
    SELECT 'followup:' || o.id::text FROM session_followup_ops o
     WHERE o.source_session_id = p_session AND o.settled_at IS NULL
    UNION
    SELECT 'followup:' || i.spawn_key FROM session_followup_intents i
     WHERE i.parent_session_id = p_session
$$;

-- The only way a session is deleted. It refuses by itself unless the session is
-- one of a key that wants it and the machine has said that its files are gone,
-- so no caller can delete another one by mistake. All or nothing.
CREATE OR REPLACE FUNCTION public.purge_session(p_session text) RETURNS jsonb
    LANGUAGE plpgsql
    AS $$
DECLARE
    s sessions%ROWTYPE;
    p session_purges%ROWTYPE;
    why text;
    keys text[];
    key_label text;
    counts jsonb;
    bound jsonb;
BEGIN
    SELECT * INTO s FROM sessions WHERE id = p_session FOR UPDATE;
    SELECT * INTO p FROM session_purges WHERE session_id = p_session FOR UPDATE;
    IF p.session_id IS NULL OR p.state <> 'machine_done' THEN
        RAISE EXCEPTION 'session % is kept: its machine has not said that its files are gone', p_session;
    END IF;
    why := public.session_purge_blocker(p_session);
    IF why IS NULL AND EXISTS (SELECT 1 FROM public.session_offspring(p_session)) THEN
        why := 'offspring';
    END IF;
    IF why IS NULL AND NOT EXISTS (SELECT 1 FROM client_sessions c
                                    WHERE c.session_id = p_session AND c.key_id = p.key_id) THEN
        why := 'not_of_a_key';
    END IF;
    IF why IS NOT NULL THEN
        RAISE EXCEPTION 'session % is kept: %', p_session, why;
    END IF;

    SELECT label INTO key_label FROM auth_keys WHERE id = p.key_id;
    keys := ARRAY[p_session] || ARRAY(
        SELECT l.session_id FROM machine_launches l
         WHERE l.registered_session_id = p_session AND l.session_id <> p_session
           AND NOT EXISTS (SELECT 1 FROM sessions o WHERE o.id = l.session_id));
    counts := jsonb_build_object(
        'messages', (SELECT count(*) FROM stream_events
                      WHERE session_id = p_session AND event_type = 'message'),
        'pictures', (SELECT count(*) FROM session_images WHERE session_id = p_session)
                  + (SELECT count(*) FROM session_blob_links WHERE session_id = p_session),
        'files', p.files);

    INSERT INTO purged_usage AS t
        (slot, user_id, charged, priced_by, model, session_model, used_at, requests,
         input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens)
    SELECT date_bin('15 minutes', u.created_at, 'epoch'), COALESCE(m.user_id, s.user_id),
           CASE WHEN u.provider_id IS NULL
                THEN ARRAY(SELECT DISTINCT st.account_id FROM session_tokens st
                            WHERE st.session_id = p_session ORDER BY 1)
                ELSE ARRAY[u.provider_id] END,
           COALESCE((SELECT st.account_id FROM session_tokens st WHERE st.session_id = p_session
                      ORDER BY st.created_at DESC LIMIT 1),
                    '00000000-0000-0000-0000-000000000000'),
           COALESCE(u.model, ''), COALESCE(s.model, ''), max(u.created_at), count(*),
           sum(u.input_tokens), sum(u.output_tokens), sum(u.cache_read_tokens),
           sum(u.cache_creation_tokens)
      FROM session_token_usage u LEFT JOIN machines m ON m.id = s.machine_uuid
     WHERE u.session_id = p_session
     GROUP BY 1, 2, 3, 4, 5, 6
     ORDER BY 1, 2, 3, 4, 5, 6
    ON CONFLICT (slot, user_id, charged, priced_by, model, session_model) DO UPDATE SET
        used_at               = GREATEST(t.used_at, EXCLUDED.used_at),
        requests              = t.requests              + EXCLUDED.requests,
        input_tokens          = t.input_tokens          + EXCLUDED.input_tokens,
        output_tokens         = t.output_tokens         + EXCLUDED.output_tokens,
        cache_read_tokens     = t.cache_read_tokens     + EXCLUDED.cache_read_tokens,
        cache_creation_tokens = t.cache_creation_tokens + EXCLUDED.cache_creation_tokens;

    -- The triggers of the two tables take the session out of its accounts'
    -- totals; it is put back below.
    SELECT jsonb_agg(to_jsonb(b)) INTO bound FROM (
        SELECT st.account_id AS provider_id, u.model, sum(u.input_tokens)::bigint AS input_tokens,
               sum(u.output_tokens)::bigint AS output_tokens,
               sum(u.cache_read_tokens)::bigint AS cache_read_tokens,
               sum(u.cache_creation_tokens)::bigint AS cache_creation_tokens
          FROM session_tokens st JOIN session_usage_totals u ON u.session_id = st.session_id
         WHERE st.session_id = p_session GROUP BY 1, 2) b;

    -- First: with the row of the session they would only lose their link to it.
    DELETE FROM events WHERE session_id = p_session;
    DELETE FROM session_tokens WHERE session_id = ANY (keys);
    DELETE FROM sessions WHERE id = p_session;
    DELETE FROM client_messages WHERE session_id = ANY (keys);
    DELETE FROM client_sessions WHERE session_id = ANY (keys);
    DELETE FROM context_tool_saves WHERE session_id = p_session;
    DELETE FROM execution_stops WHERE session_id = p_session;
    DELETE FROM gateway_blocks WHERE session_id = p_session;
    DELETE FROM machine_launches WHERE session_id = ANY (keys) OR registered_session_id = p_session;
    DELETE FROM previews WHERE session_id = p_session;
    DELETE FROM session_account_rebinds WHERE session_id = p_session;
    DELETE FROM session_attachments WHERE session_id = p_session;
    DELETE FROM session_auto_archive WHERE spawn_key = ANY (keys);
    DELETE FROM session_auto_followup_intents WHERE spawn_key = ANY (keys);
    DELETE FROM session_context WHERE spawn_key = ANY (keys);
    DELETE FROM session_detach_intents WHERE spawn_key = ANY (keys);
    DELETE FROM session_followup_intents WHERE spawn_key = ANY (keys);
    DELETE FROM session_hook_policies WHERE session_id = ANY (keys);
    DELETE FROM session_label_intents WHERE spawn_key = ANY (keys);
    DELETE FROM session_overrides WHERE session_key = ANY (keys);
    DELETE FROM session_room_intents WHERE spawn_key = ANY (keys);
    DELETE FROM session_runs WHERE spawn_key = ANY (keys);
    DELETE FROM session_short_cache WHERE session_id = p_session;
    DELETE FROM session_spawn_capabilities WHERE session_id = ANY (keys);
    DELETE FROM session_spawner_intents WHERE spawn_key = ANY (keys);
    DELETE FROM session_viewers WHERE session_id = p_session;
    DELETE FROM session_webhooks WHERE session_id = p_session;
    DELETE FROM storage_lifecycle_originals WHERE session_id = p_session;
    DELETE FROM session_purges WHERE session_id = p_session;

    INSERT INTO account_provider_usage_totals AS t
        (provider_id, model, input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens)
    SELECT b.* FROM jsonb_to_recordset(COALESCE(bound, '[]')) AS b
        (provider_id uuid, model text, input_tokens bigint, output_tokens bigint,
         cache_read_tokens bigint, cache_creation_tokens bigint)
    ORDER BY 1, 2
    ON CONFLICT (provider_id, model) DO UPDATE SET
        input_tokens          = t.input_tokens          + EXCLUDED.input_tokens,
        output_tokens         = t.output_tokens         + EXCLUDED.output_tokens,
        cache_read_tokens     = t.cache_read_tokens     + EXCLUDED.cache_read_tokens,
        cache_creation_tokens = t.cache_creation_tokens + EXCLUDED.cache_creation_tokens;

    INSERT INTO events (kind, machine_id, user_id, actor, summary, detail)
    VALUES ('session.deleted', p.machine_id, s.user_id, 'system',
            'session deleted some hours after its last activity, as its key says',
            counts || jsonb_build_object('deleted_session', p_session,
                'client_key', jsonb_build_object('id', p.key_id, 'label', key_label)));
    RETURN counts;
END;
$$;
