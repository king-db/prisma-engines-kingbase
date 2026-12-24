//! Transaction commands in simple-query batches, excluding quoted SQL and comments.

pub(super) fn statement_transitions(mut sql: &str, backslash_escapes: bool) -> Vec<Option<bool>> {
    fn finish(words: &mut Vec<String>, transitions: &mut Vec<Option<bool>>) {
        if words.is_empty() {
            return;
        }
        let words: Vec<_> = words.drain(..).collect();
        let words: Vec<_> = words.iter().map(String::as_str).collect();
        let transition = match words.as_slice() {
            ["BEGIN", ..] | ["START", "TRANSACTION", ..] => Some(true),
            ["COMMIT" | "END" | "ROLLBACK" | "ABORT", rest @ ..] => {
                // ROLLBACK [WORK | TRANSACTION] TO only restores a savepoint.
                if rest.contains(&"TO") {
                    None
                } else {
                    Some(rest.windows(2).any(|pair| pair == ["AND", "CHAIN"]))
                }
            }
            _ => None,
        };
        transitions.push(transition);
    }

    let mut words = Vec::new();
    let mut result = Vec::new();
    while !sql.is_empty() {
        if sql.starts_with("--") || sql.starts_with('#') {
            sql = sql.find('\n').map_or("", |end| &sql[end + 1..]);
        } else if let Some(rest) = sql.strip_prefix("/*") {
            sql = rest;
            let mut depth = 1;
            while !sql.is_empty() && depth > 0 {
                if let Some(rest) = sql.strip_prefix("/*") {
                    depth += 1;
                    sql = rest;
                } else if let Some(rest) = sql.strip_prefix("*/") {
                    depth -= 1;
                    sql = rest;
                } else {
                    sql = &sql[sql.chars().next().unwrap().len_utf8()..];
                }
            }
        } else if matches!(sql.as_bytes()[0], b'\'' | b'"' | b'`') || sql.starts_with("E'") || sql.starts_with("e'") {
            let escapes = sql.starts_with("E'") || sql.starts_with("e'");
            if escapes {
                sql = &sql[1..];
            }
            let quote = sql.as_bytes()[0] as char;
            let escapes = quote == '\'' && (escapes || backslash_escapes);
            sql = &sql[1..];
            // A quoted first token cannot be a transaction keyword.
            if words.is_empty() {
                words.push(String::new());
            }
            while !sql.is_empty() {
                let ch = sql.chars().next().unwrap();
                sql = &sql[ch.len_utf8()..];
                if escapes && ch == '\\' {
                    if let Some(next) = sql.chars().next() {
                        sql = &sql[next.len_utf8()..];
                    }
                } else if ch == quote {
                    if sql.starts_with(quote) {
                        sql = &sql[1..];
                    } else {
                        break;
                    }
                }
            }
        } else if sql.starts_with('$')
            && sql[1..]
                .find('$')
                .is_some_and(|end| sql[1..end + 1].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
        {
            let end = sql[1..].find('$').unwrap() + 1;
            let marker = &sql[..=end];
            if words.is_empty() {
                words.push(String::new());
            }
            sql = sql[end + 1..]
                .find(marker)
                .map_or("", |close| &sql[end + 1 + close + marker.len()..]);
        } else if let Some(rest) = sql.strip_prefix(';') {
            finish(&mut words, &mut result);
            sql = rest;
        } else {
            let ch = sql.chars().next().unwrap();
            if ch.is_alphabetic() || ch == '_' {
                let end = sql
                    .char_indices()
                    .find(|(_, ch)| !ch.is_alphanumeric() && !matches!(ch, '_' | '$'))
                    .map_or(sql.len(), |(offset, _)| offset);
                if words.len() < 8 {
                    words.push(sql[..end].to_ascii_uppercase());
                }
                sql = &sql[end..];
            } else {
                sql = &sql[ch.len_utf8()..];
            }
        }
    }
    finish(&mut words, &mut result);
    result
}

#[cfg(test)]
fn transitions(sql: &str, backslash_escapes: bool) -> Vec<bool> {
    statement_transitions(sql, backslash_escapes)
        .into_iter()
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    fn transitions(sql: &str) -> Vec<bool> {
        super::transitions(sql, false)
    }

    #[test]
    fn statement_positions_include_non_transaction_commands() {
        assert_eq!(
            super::statement_transitions("; BEGIN; SELECT 1; ROLLBACK TO SAVEPOINT s; COMMIT; ;", false),
            vec![Some(true), None, None, Some(false)]
        );
        assert_eq!(
            super::statement_transitions("DO $$ BEGIN RAISE NOTICE 'COMMIT'; END $$; BEGIN", false),
            vec![None, Some(true)]
        );
    }

    #[test]
    fn session_string_modes_do_not_expose_transaction_keywords() {
        assert!(super::transitions(r"SELECT 'it\'s; COMMIT; still a string'", true).is_empty());
        assert_eq!(super::transitions(r"SELECT 'C:\'; COMMIT", false), vec![false]);
        assert_eq!(super::transitions(r#"SELECT "C:\"; ROLLBACK"#, true), vec![false]);
    }

    #[test]
    fn recognizes_transaction_variants_and_batches() {
        for sql in [
            "START TRANSACTION",
            "BEGIN ISOLATION LEVEL READ COMMITTED",
            " /* outer /* inner */ */ -- line\n begin;",
        ] {
            assert_eq!(transitions(sql), vec![true], "{sql}");
        }
        for sql in [
            "COMMIT WORK",
            "ROLLBACK TRANSACTION",
            "END",
            "ABORT",
            "COMMIT AND NO CHAIN",
        ] {
            assert_eq!(transitions(sql), vec![false], "{sql}");
        }
        for sql in [
            "ROLLBACK TO SAVEPOINT s",
            "ROLLBACK WORK TO s",
            "ROLLBACK TRANSACTION TO s",
        ] {
            assert!(transitions(sql).is_empty(), "{sql}");
        }
        assert_eq!(transitions("BEGIN; SELECT 1; COMMIT;"), vec![true, false]);
        assert_eq!(transitions("COMMIT AND CHAIN; ROLLBACK AND CHAIN"), vec![true, true]);
        assert!(transitions(r#"SELECT 'x; BEGIN'; SELECT $body$; COMMIT;$body$; SELECT "ROLLBACK"; SELECT `BEGIN`; SELECT E'x\';BEGIN'; -- BEGIN
            /* COMMIT */ SELECT 1;"#).is_empty());
    }
}
