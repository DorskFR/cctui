-- Tools of MCP servers that the sessions of a client key use without asking, as
-- the person who made the key named them.
SET LOCAL lock_timeout = '10s';
ALTER TABLE client_keys ADD COLUMN IF NOT EXISTS allowed_tools TEXT[] NOT NULL DEFAULT '{}';
