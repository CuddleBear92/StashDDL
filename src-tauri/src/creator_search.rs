//! Local creator directory matching, shared by the site and All sites lists.

pub(crate) fn name_filter(term: &str, args: &mut Vec<String>, site_scope: &str) -> String {
    if term.is_empty() {
        return "1".into();
    }

    args.push(term.into());
    let raw = args.len();
    let mut sql = format!("c.rowid IN (SELECT rowid FROM creators WHERE id = ?{raw}");
    let long = term.chars().count() >= 3;
    if long {
        args.push(format!("\"{}\"", term.replace('"', "\"\"")));
        let phrase = args.len();
        sql.push_str(&format!(
            " UNION ALL SELECT rowid FROM creators_fts WHERE creators_fts MATCH ?{phrase}"
        ));
    } else {
        args.push(format!("{term}\u{10FFFF}"));
        let upper = args.len();
        sql.push_str(&format!(
            " UNION ALL SELECT rowid FROM creators WHERE {site_scope}
                AND name COLLATE NOCASE >= ?{raw} AND name COLLATE NOCASE < ?{upper}"
        ));
    }

    let folded: String = term
        .chars()
        .filter(|ch| !matches!(ch, ' ' | '_' | '-' | '.'))
        .collect();
    if folded.chars().count() >= 2 {
        // ponytail: scan only the creator directory, with a cheap ordered-letter
        // prefilter before folding each candidate. Index folded names if this
        // stops being fast enough; avoid a DB migration and extra index for now.
        let mut prefilter = String::from("%");
        for ch in folded.chars().take(16) {
            if matches!(ch, '%' | '\\') {
                prefilter.push('\\');
            }
            prefilter.push(ch);
            prefilter.push('%');
        }
        args.push(prefilter);
        let like = args.len();
        let comparison = if folded.chars().count() >= 3 {
            "> 0"
        } else {
            "= 1"
        };
        args.push(folded);
        let needle = args.len();
        sql.push_str(&format!(
            " UNION ALL SELECT rowid FROM creators NOT INDEXED WHERE {site_scope} AND ("
        ));
        for (i, col) in ["name", "display_name"].into_iter().enumerate() {
            if i > 0 {
                sql.push_str(" OR ");
            }
            sql.push_str(&format!(
                "CASE WHEN {col} LIKE ?{like} ESCAPE '\\' THEN
                 instr(lower(replace(replace(replace(replace({col}, ' ', ''), '_', ''), '-', ''), '.', '')),
                       lower(?{needle})) {comparison} END"
            ));
        }
        sql.push(')');
    }
    sql.push(')');
    sql
}

#[cfg(test)]
mod tests {
    use super::name_filter;
    use r2d2_sqlite::rusqlite::{params_from_iter, Connection};

    #[test]
    fn creator_matching_ignores_common_separators() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("schema.sql")).unwrap();
        db.execute_batch(
            "INSERT INTO creators (rowid, site, service, id, name, display_name) VALUES
             (1, 'pawchive', 'patreon', '12345', '| General Butch |', NULL),
             (2, 'kemono', 'patreon', 'xyz', 'another_handle', 'General.Butch'),
             (3, 'pawchive', 'patreon', '56789', 'General The Butch', NULL),
             (4, 'pawchive', 'patreon', '67890', 'AB', NULL),
             (5, 'pawchive', 'patreon', '78901', 'A.B', NULL),
             (6, 'coomer', 'onlyfans', 'abc', '100% Real', NULL);",
        )
        .unwrap();

        let search = |term: &str, scope: &str| -> Vec<i64> {
            let mut args = Vec::new();
            let filter = name_filter(term, &mut args, scope);
            db.prepare(&format!(
                "SELECT c.rowid FROM creators c WHERE {filter} AND {scope} ORDER BY c.rowid"
            ))
            .unwrap()
            .query_map(params_from_iter(args.iter()), |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
        };
        for term in [
            "generalbutch",
            "GENERAL BUTCH",
            "general_butch",
            "general-butch",
            "general.butch",
            "ralbut",
        ] {
            assert_eq!(search(term, "1"), [1, 2], "{term}");
            assert_eq!(search(term, "site = 'pawchive'"), [1], "{term}");
        }
        assert_eq!(search("12345", "1"), [1]);
        assert_eq!(search("another", "1"), [2]);
        assert_eq!(search("a b", "1"), [4, 5]);
        assert_eq!(search("100%.real", "1"), [6]);
        assert!(search("....", "1").is_empty());
    }
}
