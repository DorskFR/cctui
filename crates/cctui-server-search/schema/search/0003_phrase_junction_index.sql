-- Phrase search: for each pair of adjacent words, a hash of the last three
-- characters of the first and the first three of the second. A chunk holding a
-- phrase holds every junction the phrase is sure to keep, so these few rare
-- keys find its chunks without walking the trigram lists of its common words.
-- A hash collision only adds a candidate the phrase test then drops.
CREATE OR REPLACE FUNCTION public.search_junctions(body text) RETURNS int4[]
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE COST 1000
    AS $$
SELECT COALESCE(array_agg(hashtext(right(w, 3) || ' ' || left(n, 3))), '{}')
FROM (SELECT w, lead(w) OVER (ORDER BY i) AS n
      FROM string_to_table(lower(body), ' ') WITH ORDINALITY AS t(w, i)) p
WHERE n IS NOT NULL
$$;

-- The junctions of a phrase every chunk containing it holds too: an end word
-- may be cut short by the match, so it counts only with three characters.
CREATE OR REPLACE FUNCTION public.search_phrase_junctions(term text) RETURNS int4[]
    LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
    AS $$
SELECT COALESCE(array_agg(hashtext(right(w, 3) || ' ' || left(n, 3))), '{}')
FROM (SELECT w, i, lead(w) OVER (ORDER BY i) AS n, count(*) OVER () AS m
      FROM string_to_table(lower(term), ' ') WITH ORDINALITY AS t(w, i)) p
WHERE n IS NOT NULL AND (i > 1 OR length(w) >= 3) AND (i + 1 < m OR length(n) >= 3)
$$;

-- Built here only while the table is small. A populated table takes minutes
-- and would hold its writes that long, so it is built out of band with
-- CREATE INDEX CONCURRENTLY under the same name; search uses the junctions
-- once the index is valid.
SET LOCAL lock_timeout = '10s';
DO $$
BEGIN
    IF pg_catalog.to_regclass('public.idx_search_chunks_junctions') IS NULL
       AND (SELECT count(*) FROM (SELECT 1 FROM public.search_chunks LIMIT 20001) s) <= 20000 THEN
        CREATE INDEX idx_search_chunks_junctions ON public.search_chunks
            USING gin (public.search_junctions(body)) WITH (fastupdate=off);
    END IF;
END
$$;
