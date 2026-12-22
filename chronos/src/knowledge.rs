//! Documents, split into passages and searched by key word with SQLite's FTS5 (BM25 ranking).
use crate::{
    db::{Db, Result},
    util,
};
use serde_json::{Value, json};

const CHUNK: usize = 1200;

/// Splits text into passages of about `CHUNK` characters, at paragraph or sentence ends where it can.
fn split(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut flush = |cur: &mut String| {
        if !cur.trim().is_empty() {
            out.push(cur.trim().to_owned());
        }
        cur.clear();
    };
    for para in text.replace("\r\n", "\n").split("\n\n") {
        for piece in para.split_inclusive(['.', '!', '?', '\n']) {
            // A single unbroken piece can still be longer than a passage.
            let chars: Vec<char> = piece.chars().collect();
            for part in chars.chunks(CHUNK) {
                if cur.chars().count() + part.len() > CHUNK {
                    flush(&mut cur);
                }
                cur.extend(part);
            }
        }
        cur.push_str("\n\n");
    }
    flush(&mut cur);
    out
}

pub fn add(db: &Db, name: &str, description: Option<&str>, kind: &str, origin: Option<&str>, metadata: Value, text: &str) -> Result<Value> {
    let id = util::new_id();
    let t = util::iso(util::now());
    let chunks = split(text);
    let doc = json!({
        "id": id, "name": name, "description": description, "type": kind, "size": text.len().to_string(),
        "linked_to": origin, "metadata": metadata, "access_count": 0, "status": if chunks.is_empty() { "failed" } else { "completed" },
        "status_message": if chunks.is_empty() { "No text was found" } else { "" }, "created_at": t, "updated_at": t,
        "chunks": chunks.len(),
    });
    {
        let mut conn = db.conn();
        let tx = conn.transaction()?;
        for (i, c) in chunks.iter().enumerate() {
            tx.execute("INSERT INTO chunks(content,content_id,name,position) VALUES(?1,?2,?3,?4)", (c, &id, name, i as i64))?;
        }
        tx.commit()?;
    }
    db.put("content", &id, &doc)?;
    Ok(doc)
}

pub fn delete(db: &Db, id: &str) -> Result<bool> {
    db.exec("DELETE FROM chunks WHERE content_id=?1", &[json!(id)])?;
    db.delete("content", id)
}

pub fn search(db: &Db, query: &str, limit: i64) -> Result<Vec<Value>> {
    // Every word is quoted, so characters with a meaning in FTS5 queries are treated as text.
    let words: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && !STOP.contains(&w.to_lowercase().as_str()))
        .map(|w| format!("\"{w}\""))
        .collect();
    if words.is_empty() {
        return Ok(vec![]);
    }
    db.rows(
        "SELECT rowid AS id, content, name, content_id, position, -bm25(chunks) AS score FROM chunks
         WHERE chunks MATCH ?1 ORDER BY bm25(chunks) LIMIT ?2",
        &[json!(words.join(" OR ")), json!(limit)],
    )
}

const STOP: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "do", "does", "for", "from", "how", "i", "in", "is", "it", "of", "on", "or",
    "that", "the", "this", "to", "was", "what", "when", "where", "which", "who", "why", "with", "you",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_finds_and_ranks_and_tolerates_syntax() {
        let db = Db::memory();
        add(&db, "tea", None, "text/plain", None, json!({}), "Green tea steeps for two minutes.").unwrap();
        add(&db, "bread", None, "text/plain", None, json!({}), "Bread needs flour and water.").unwrap();
        let hits = search(&db, "how long does TEA steep?", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["name"], "tea");
        assert!(search(&db, "\" OR ( * NEAR", 5).is_ok());
        assert!(search(&db, "the ?", 5).unwrap().is_empty());
    }

    #[test]
    fn long_text_is_split_without_loss() {
        let text = "word ".repeat(2000);
        let parts = split(&text);
        assert!(parts.iter().all(|p| p.chars().count() <= CHUNK));
        assert_eq!(parts.join(" ").split_whitespace().count(), 2000);
        assert!(split("é".repeat(3000).as_str()).len() >= 3);
    }
}
