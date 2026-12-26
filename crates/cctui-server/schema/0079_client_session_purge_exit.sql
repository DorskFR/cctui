-- The latest sign of life of a session, whoever gave it. That it ended after its
-- machine was told to delete it is none: the deletion ends it. Nor is the sum of
-- its cost, which Claude Code writes as it exits.
CREATE OR REPLACE FUNCTION public.session_last_activity(p_session text) RETURNS timestamptz
    LANGUAGE sql STABLE
    AS $$
    SELECT GREATEST(s.registered_at, s.last_tool_at, s.archived_at, s.todo_updated_at,
        s.pinned_at, s.last_keepalive_at,
        CASE WHEN s.ended_at < COALESCE(p.first_asked_at, 'infinity') THEN s.ended_at END,
        (SELECT max(created_at) FROM stream_events WHERE session_id = p_session
            AND (created_at < COALESCE(p.first_asked_at, 'infinity')
                 OR NOT (event_type = 'session_ended'
                         OR event_type = 'message' AND payload->>'role' = 'system_marker'
                            AND payload->>'marker' = 'cost-state'))),
        (SELECT max(created_at) FROM session_token_usage WHERE session_id = p_session),
        (SELECT max(occurred_at) FROM events WHERE session_id = p_session
            AND (kind <> 'session.ended' OR occurred_at < COALESCE(p.first_asked_at, 'infinity'))),
        (SELECT max(issued_at) FROM commands WHERE session_id = p_session),
        (SELECT max(sent_at) FROM client_messages WHERE session_id = p_session),
        (SELECT person_at FROM client_sessions WHERE session_id = p_session))
      FROM sessions s LEFT JOIN session_purges p ON p.session_id = s.id AND p.state <> 'kept'
     WHERE s.id = p_session
$$;
