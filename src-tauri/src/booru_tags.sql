
CREATE TABLE IF NOT EXISTS booru_tag_storage (enabled INTEGER PRIMARY KEY CHECK(enabled = 1));
CREATE TABLE IF NOT EXISTS booru_tag_names (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    uses INTEGER NOT NULL DEFAULT 0 CHECK(uses >= 0)
);
CREATE VIEW IF NOT EXISTS booru_post_tags_read AS
    SELECT b.booru, b.post_id, CASE WHEN b.tags_ids IS NULL THEN b.tags ELSE
        (SELECT json_group_array(t.name ORDER BY j.key)
         FROM json_each(b.tags_ids) j JOIN booru_tag_names t ON t.id = j.value)
        END AS tags FROM booru_posts b;
CREATE TRIGGER IF NOT EXISTS booru_pack_tags_insert AFTER INSERT ON booru_posts
WHEN NEW.tags <> '[]' AND NEW.tags_ids IS NULL AND EXISTS (SELECT 1 FROM booru_tag_storage)
BEGIN
    SELECT CASE WHEN NOT json_valid(NEW.tags) THEN RAISE(ABORT, 'invalid Booru tag JSON')
                WHEN json_type(NEW.tags) <> 'array' THEN RAISE(ABORT, 'invalid Booru tag list')
                WHEN EXISTS (SELECT 1 FROM json_each(NEW.tags) WHERE type <> 'text')
                    THEN RAISE(ABORT, 'invalid Booru tag name') END;
    INSERT INTO booru_tag_names(name)
        SELECT value FROM json_each(NEW.tags) WHERE type = 'text'
        ON CONFLICT(name) DO NOTHING;
    UPDATE booru_posts SET tags = '[]', tags_ids =
        (SELECT jsonb_group_array(t.id ORDER BY j.key)
         FROM json_each(NEW.tags) j JOIN booru_tag_names t ON t.name = j.value)
     WHERE rowid = NEW.rowid;
END;
CREATE TRIGGER IF NOT EXISTS booru_pack_tags_update AFTER UPDATE OF tags ON booru_posts
WHEN NEW.tags <> '[]' AND NEW.tags_ids IS NULL AND EXISTS (SELECT 1 FROM booru_tag_storage)
BEGIN
    SELECT CASE WHEN NOT json_valid(NEW.tags) THEN RAISE(ABORT, 'invalid Booru tag JSON')
                WHEN json_type(NEW.tags) <> 'array' THEN RAISE(ABORT, 'invalid Booru tag list')
                WHEN EXISTS (SELECT 1 FROM json_each(NEW.tags) WHERE type <> 'text')
                    THEN RAISE(ABORT, 'invalid Booru tag name') END;
    INSERT INTO booru_tag_names(name)
        SELECT value FROM json_each(NEW.tags) WHERE type = 'text'
        ON CONFLICT(name) DO NOTHING;
    UPDATE booru_posts SET tags = '[]', tags_ids =
        (SELECT jsonb_group_array(t.id ORDER BY j.key)
         FROM json_each(NEW.tags) j JOIN booru_tag_names t ON t.name = j.value)
     WHERE rowid = NEW.rowid;
END;
CREATE TRIGGER IF NOT EXISTS booru_tag_counts_update AFTER UPDATE OF tags_ids ON booru_posts
WHEN OLD.tags_ids IS NOT NEW.tags_ids AND EXISTS (SELECT 1 FROM booru_tag_storage)
BEGIN
    UPDATE booru_tag_names SET uses = uses - old_counts.n
        FROM (SELECT value, COUNT(*) AS n FROM json_each(OLD.tags_ids) GROUP BY value) old_counts
        WHERE id = old_counts.value;
    UPDATE booru_tag_names SET uses = uses + new_counts.n
        FROM (SELECT value, COUNT(*) AS n FROM json_each(NEW.tags_ids) GROUP BY value) new_counts
        WHERE id = new_counts.value;
END;
CREATE TRIGGER IF NOT EXISTS booru_tag_counts_delete AFTER DELETE ON booru_posts
WHEN OLD.tags_ids IS NOT NULL AND EXISTS (SELECT 1 FROM booru_tag_storage)
BEGIN
    UPDATE booru_tag_names SET uses = uses - old_counts.n
        FROM (SELECT value, COUNT(*) AS n FROM json_each(OLD.tags_ids) GROUP BY value) old_counts
        WHERE id = old_counts.value;
END;
