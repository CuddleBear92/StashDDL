//! Decoder for SvelteKit's `__data.json` payloads, which use the "devalue"
//! format: a flat array where values refer to other entries by index.
//! Used to read cum.st's account pages (bookmarks), which have no JSON API.

use serde_json::{Map, Value};

const UNDEFINED: i64 = -1;
const HOLE: i64 = -2;

/// Hydrate a devalue array (entry 0 is the root).
pub fn hydrate(data: &[Value]) -> Value {
    let mut memo: Vec<Option<Value>> = vec![None; data.len()];
    resolve(0, data, &mut memo, 0)
}

fn resolve(idx: i64, data: &[Value], memo: &mut Vec<Option<Value>>, depth: usize) -> Value {
    if idx == UNDEFINED || idx == HOLE || idx < 0 || depth > 256 {
        return Value::Null;
    }
    let i = idx as usize;
    if i >= data.len() {
        return Value::Null;
    }
    if let Some(v) = &memo[i] {
        return v.clone();
    }
    let out = match &data[i] {
        Value::Array(a) => match a.first() {
            // Typed values: ["Date", iso], ["Set", i…], ["Map", k, v…], ["null", k, v…]
            Some(Value::String(tag)) => match tag.as_str() {
                "Date" | "BigInt" | "RegExp" | "URL" => a.get(1).cloned().unwrap_or(Value::Null),
                "Set" => Value::Array(
                    a[1..]
                        .iter()
                        .map(|x| resolve(x.as_i64().unwrap_or(-1), data, memo, depth + 1))
                        .collect(),
                ),
                "Map" | "null" => {
                    let mut m = Map::new();
                    for pair in a[1..].chunks(2) {
                        if let [k, v] = pair {
                            let key = match k {
                                Value::String(s) if tag == "null" => s.clone(),
                                _ => resolve(k.as_i64().unwrap_or(-1), data, memo, depth + 1)
                                    .to_string()
                                    .trim_matches('"')
                                    .to_string(),
                            };
                            m.insert(
                                key,
                                resolve(v.as_i64().unwrap_or(-1), data, memo, depth + 1),
                            );
                        }
                    }
                    Value::Object(m)
                }
                _ => Value::Null,
            },
            _ => Value::Array(
                a.iter()
                    .map(|x| resolve(x.as_i64().unwrap_or(-1), data, memo, depth + 1))
                    .collect(),
            ),
        },
        Value::Object(o) => {
            let mut m = Map::new();
            for (k, v) in o {
                m.insert(
                    k.clone(),
                    resolve(v.as_i64().unwrap_or(-1), data, memo, depth + 1),
                );
            }
            Value::Object(m)
        }
        other => other.clone(),
    };
    memo[i] = Some(out.clone());
    out
}

/// Hydrate every data node of a SvelteKit `__data.json` response.
pub fn sveltekit_nodes(body: &Value) -> Vec<Value> {
    body.get("nodes")
        .and_then(|n| n.as_array())
        .map(|nodes| {
            nodes
                .iter()
                .filter_map(|n| n.get("data").and_then(|d| d.as_array()).map(|d| hydrate(d)))
                .collect()
        })
        .unwrap_or_default()
}

/// First array found under `key` anywhere in the value.
pub fn find_array<'a>(v: &'a Value, key: &str) -> Option<&'a Vec<Value>> {
    match v {
        Value::Object(m) => m
            .get(key)
            .and_then(|x| x.as_array())
            .or_else(|| m.values().find_map(|x| find_array(x, key))),
        Value::Array(a) => a.iter().find_map(|x| find_array(x, key)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hydrates_devalue() {
        // { posts: [{ id: "1", service: "onlyfans", when: Date }], total: 1 }
        let data = json!([
            {"posts": 1, "total": 5},
            [2],
            {"id": 3, "service": 4, "when": 6},
            "1",
            "onlyfans",
            1,
            ["Date", "2026-01-01T00:00:00.000Z"]
        ]);
        let v = hydrate(data.as_array().unwrap());
        assert_eq!(v["total"], json!(1));
        assert_eq!(v["posts"][0]["id"], json!("1"));
        assert_eq!(v["posts"][0]["when"], json!("2026-01-01T00:00:00.000Z"));
        let body = json!({"type": "data", "nodes": [null, {"type": "data", "data": data}]});
        let nodes = sveltekit_nodes(&body);
        assert_eq!(find_array(&nodes[0], "posts").unwrap().len(), 1);
    }
}
