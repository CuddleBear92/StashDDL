-- A single post event, expanded into the three table triggers once.
-- '' is the global union, not the sum of site uniques.
INSERT INTO booru_cache_count_deltas (booru, posts, files, missing)
SELECT scope, {posts},
    CASE WHEN hash IS NOT NULL
        AND NOT EXISTS (
            SELECT 1 FROM booru_posts
            WHERE md5 = hash AND (scope = '' OR booru = scope)
                AND rowid IS NOT {exclude}
            UNION ALL
            SELECT 1 FROM booru_posts
            WHERE md5 <> lower(md5) AND lower(md5) = hash
                AND (scope = '' OR booru = scope)
                AND rowid IS NOT {exclude}
        ) THEN {posts} ELSE 0 END,
    CASE WHEN hash IS NULL THEN {posts} ELSE 0 END
FROM (
    SELECT CASE
        WHEN typeof({row}.md5) = 'text' AND length(CAST({row}.md5 AS BLOB)) = 32
            AND length({row}.md5) = 32 AND {row}.md5 NOT GLOB '*[^0-9A-Fa-f]*'
        THEN lower({row}.md5) END AS hash
)
CROSS JOIN (SELECT '' AS scope WHERE {global} UNION ALL SELECT {row}.booru)
WHERE scope IS NOT NULL
ON CONFLICT(booru) DO UPDATE SET
    posts = posts + excluded.posts,
    files = files + excluded.files,
    missing = missing + excluded.missing;
