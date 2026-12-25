//! A macro's `<redacted>` text at rest: the prompt is stored masked, the real one beside it under
//! the vault key. Clients read and write the real text.

use serde_json::{Map, Value};

use crate::crypto::decrypt;

const SEALED: &str = "sealed_prompt";
const ITEMS: &str = "/macros/items";

type Item = Map<String, Value>;

fn items(data: &mut Value) -> impl Iterator<Item = &mut Item> {
    data.pointer_mut(ITEMS)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
}

fn text<'a>(item: &'a Item, field: &str) -> &'a str {
    item.get(field).and_then(Value::as_str).unwrap_or_default()
}

fn unseal(sealed: &str, key: impl Fn() -> Vec<u8>) -> Option<String> {
    let key = key();
    if key.is_empty() { None } else { decrypt(sealed, &key) }
}

/// Stored settings as their owner reads them. The masked text stays where the key does not fit.
pub fn open(data: &mut Value, key: impl Fn() -> Vec<u8>) {
    for item in items(data) {
        let Some(Value::String(sealed)) = item.remove(SEALED) else { continue };
        if let Some(prompt) = unseal(&sealed, &key) {
            item.insert("prompt".to_owned(), Value::String(prompt));
        }
    }
}

/// The seal and the masked text of the `stored` macro `item` still is, unchanged or as a client
/// saw it that could not have the real text.
fn kept(
    item: &Item,
    stored: Option<&Value>,
    key: impl Fn() -> Vec<u8>,
) -> Option<(String, String)> {
    let prompt = text(item, "prompt");
    let before = stored?.pointer(ITEMS)?.as_array()?.iter().filter_map(Value::as_object);
    before.filter(|b| text(b, "id") == text(item, "id")).find_map(|b| {
        let sealed = b.get(SEALED)?.as_str()?;
        let shown = text(b, "prompt");
        let same = shown == prompt || unseal(sealed, &key).as_deref() == Some(prompt);
        same.then(|| (shown.to_owned(), sealed.to_owned()))
    })
}

/// Puts the seals of `stored` back into settings a client sent, for every macro that did not
/// change. A changed text is stored as typed.
pub fn seal(data: &mut Value, stored: Option<&Value>, key: impl Fn() -> Vec<u8>) {
    for item in items(data) {
        if let Some((shown, sealed)) = kept(item, stored, &key) {
            item.insert("prompt".to_owned(), Value::String(shown));
            item.insert(SEALED.to_owned(), Value::String(sealed));
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const TYPED: &str = "log in with <redacted>hunter2-xyz</redacted> please";
    const SHOWN: &str = "log in with [REDACTED:user] please";

    fn key() -> Vec<u8> {
        vec![7; 32]
    }

    fn settings(prompt: &str) -> Value {
        json!({ "macros": { "enabled": true, "items": [
            { "id": "a", "title": "Log in", "prompt": prompt },
        ] } })
    }

    #[test]
    fn a_sealed_macro_is_read_real_and_keeps_its_seal() {
        let mut stored = settings(SHOWN);
        stored["macros"]["items"][0][SEALED] = json!(crate::crypto::encrypt(TYPED, &key()));
        let mut read = stored.clone();
        open(&mut read, key);
        assert_eq!(read, settings(TYPED));
        for sent in [TYPED, SHOWN] {
            let mut saved = settings(sent);
            seal(&mut saved, Some(&stored), key);
            assert_eq!(saved, stored, "{sent}");
        }
        let mut changed = settings("just look");
        seal(&mut changed, Some(&stored), key);
        assert_eq!(changed, settings("just look"));
        let mut no_key = stored;
        open(&mut no_key, Vec::new);
        assert_eq!(no_key, settings(SHOWN), "never the cipher text");
    }
}
