-- The machine's daemon fetches files that a frame only names (heartbeat).
ALTER TABLE machines ADD COLUMN IF NOT EXISTS blob_fetch boolean;

-- Files on their way into the blob store, sent in parts. Only names, sizes and
-- the store's tags are here, never content. A row goes with its upload: when it
-- is cancelled, or a day after its last sign of life.
CREATE TABLE public.file_uploads (
    id uuid PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES public.users(id) ON DELETE CASCADE,
    name text NOT NULL,
    size bigint NOT NULL CHECK (size > 0),
    content_type text,
    store_id text NOT NULL,
    hash text,
    touched_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX file_uploads_user_idx ON public.file_uploads (user_id);
CREATE INDEX file_uploads_touched_idx ON public.file_uploads (touched_at);

CREATE TABLE public.file_upload_parts (
    upload_id uuid NOT NULL REFERENCES public.file_uploads(id) ON DELETE CASCADE,
    part integer NOT NULL,
    tag text NOT NULL,
    sha256 text NOT NULL,
    PRIMARY KEY (upload_id, part)
);
