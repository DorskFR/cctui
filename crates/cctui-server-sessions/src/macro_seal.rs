//! A macro's `<redacted>` text at rest: the prompt is stored masked, the real one beside it under
//! the vault key. Clients read and write the real text.

use serde_json::{Map, Value};
use sqlx::PgPool;

use crate::crypto::{decrypt, vault_key};
use crate::routes::spawn::seal_redacted;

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

/// Settings as they are stored. An unchanged text keeps its seal, so a save of the same settings
/// changes nothing. Without a vault key a text stays as typed: refusing it would block every
/// other setting.
pub fn seal(data: &mut Value, stored: Option<&Value>, key: impl Fn() -> Vec<u8>) {
    for item in items(data) {
        let sealed = kept(item, stored, &key).or_else(|| {
            let (shown, sealed) = seal_redacted(text(item, "prompt"), &key).ok()?;
            Some((shown, sealed?))
        });
        if let Some((shown, sealed)) = sealed {
            item.insert("prompt".to_owned(), Value::String(shown));
            item.insert(SEALED.to_owned(), Value::String(sealed));
        }
    }
}

/// Seals what was stored readable, earlier versions included. A row saved meanwhile is left alone.
pub async fn seal_stored(pool: &PgPool) {
    let tables = [
        (
            "SELECT user_id::text, data FROM user_settings \
              WHERE data #>> '{macros,items}' ILIKE '%</redacted>%'",
            "UPDATE user_settings SET data = $2 WHERE user_id::text = $1 AND data = $3",
        ),
        (
            "SELECT id::text, data FROM user_settings_history \
              WHERE data #>> '{macros,items}' ILIKE '%</redacted>%'",
            "UPDATE user_settings_history SET data = $2 WHERE id::text = $1 AND data = $3",
        ),
    ];
    for (select, update) in tables {
        if let Err(err) = seal_rows(pool, select, update).await {
            tracing::warn!(%err, "sealing stored macros failed");
        }
    }
}

async fn seal_rows(
    pool: &PgPool,
    select: &'static str,
    update: &'static str,
) -> Result<(), sqlx::Error> {
    let rows: Vec<(String, Value)> = sqlx::query_as(select).fetch_all(pool).await?;
    for (id, readable) in rows {
        let mut sealed = readable.clone();
        seal(&mut sealed, None, vault_key);
        if sealed != readable {
            sqlx::query(update).bind(id).bind(sealed).bind(readable).execute(pool).await?;
        }
    }
    Ok(())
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
        json!({ "nav": "top", "macros": { "enabled": true, "items": [
            { "id": "a", "title": "Log in", "prompt": prompt },
            { "id": "b", "title": "Tidy", "prompt": "tidy up" },
        ] } })
    }

    fn sealed(prompt: &str, stored: Option<&Value>) -> Value {
        let mut data = settings(prompt);
        seal(&mut data, stored, key);
        data
    }

    fn opened(mut data: Value) -> Value {
        open(&mut data, key);
        data
    }

    #[test]
    fn a_redacted_macro_is_stored_masked_and_read_real() {
        let stored = sealed(TYPED, None);
        assert_eq!(stored["macros"]["items"][0]["prompt"], SHOWN);
        assert!(!stored.to_string().contains("hunter2"), "{stored}");
        assert!(stored["macros"]["items"][1].get(SEALED).is_none(), "nothing to hide");
        assert_eq!(opened(stored), settings(TYPED));
    }

    #[test]
    fn an_unchanged_text_keeps_its_seal_and_a_changed_one_gets_its_own() {
        let stored = sealed(TYPED, None);
        assert_eq!(sealed(TYPED, Some(&stored)), stored);
        let changed = TYPED.replace("hunter2", "hunter3");
        assert_eq!(opened(sealed(&changed, Some(&stored))), settings(&changed));
        assert_eq!(sealed("just look", Some(&stored)), settings("just look"));
    }

    #[test]
    fn a_text_only_seen_masked_does_not_lose_the_real_one() {
        let stored = sealed(TYPED, None);
        let mut other_key = stored.clone();
        open(&mut other_key, || vec![8; 32]);
        assert_eq!(other_key, settings(SHOWN));
        assert_eq!(sealed(SHOWN, Some(&stored)), stored);
    }

    #[test]
    fn without_a_vault_key_a_macro_stays_as_typed() {
        let mut data = settings(TYPED);
        seal(&mut data, None, Vec::new);
        assert_eq!(data, settings(TYPED));
        open(&mut data, Vec::new);
        assert_eq!(data, settings(TYPED));
        let mut stored = sealed(TYPED, None);
        open(&mut stored, Vec::new);
        assert_eq!(stored, settings(SHOWN), "never the cipher text");
    }

    #[test]
    fn settings_without_macros_are_left_alone() {
        for data in [
            json!({}),
            json!(null),
            json!({ "macros": "on" }),
            json!({ "macros": { "items": [1] } }),
        ] {
            let mut same = data.clone();
            seal(&mut same, Some(&data), key);
            open(&mut same, key);
            assert_eq!(same, data);
        }
    }
}
