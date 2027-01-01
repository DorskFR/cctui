//! A macro's `<redacted>` text at rest: the prompt is stored masked, the real one beside it under
//! the vault key. Clients read and write the real text.

use std::sync::atomic::{AtomicBool, Ordering};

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

/// Stored settings as anybody but their owner reads them: the masked text alone.
pub fn mask(data: &mut Value) {
    items(data).for_each(|item| drop(item.remove(SEALED)));
}

fn fits(sealed: &str) -> bool {
    let key = vault_key();
    !key.is_empty() && cctui_crypto::opens(sealed, &key)
}

/// Whether the vault key opens every sealed macro of `data`.
#[must_use]
pub fn all_open(data: &Value) -> bool {
    let macros = data.pointer(ITEMS).and_then(Value::as_array).into_iter().flatten();
    macros.filter_map(|item| item.get(SEALED)?.as_str()).all(fits)
}

/// The seal and the masked text of the `stored` macro `item` still is, unchanged or as a client
/// saw it that could not have the real text. Of macros of one id that look alike, the one at
/// the same position `at` is it, then one whose seal is not in `taken`.
fn kept(
    item: &Item,
    at: usize,
    stored: Option<&Value>,
    taken: &[String],
    key: impl Fn() -> Vec<u8>,
) -> Option<(String, String)> {
    let prompt = text(item, "prompt");
    let before = stored?.pointer(ITEMS)?.as_array()?;
    let same = |b: &Value| {
        let b = b.as_object().filter(|b| text(b, "id") == text(item, "id"))?;
        let sealed = b.get(SEALED)?.as_str()?;
        let shown = text(b, "prompt");
        let same = shown == prompt || unseal(sealed, &key).as_deref() == Some(prompt);
        same.then(|| (shown.to_owned(), sealed.to_owned()))
    };
    if let Some(here) = before.get(at).and_then(same) {
        return Some(here);
    }
    let mut alike = before.iter().filter_map(same);
    let first = alike.next()?;
    if !taken.contains(&first.1) {
        return Some(first);
    }
    Some(alike.find(|(_, sealed)| !taken.contains(sealed)).unwrap_or(first))
}

/// Settings as they are stored. An unchanged text keeps its seal, so a save of the same settings
/// changes nothing. Without a vault key a text stays as typed: refusing it would block every
/// other setting.
pub fn seal(data: &mut Value, stored: Option<&Value>, key: impl Fn() -> Vec<u8>) {
    let mut taken = Vec::new();
    for (at, item) in items(data).enumerate() {
        let sealed = kept(item, at, stored, &taken, &key).or_else(|| {
            let (shown, sealed) = seal_redacted(text(item, "prompt"), &key).ok()?;
            Some((shown, sealed?))
        });
        if let Some((shown, sealed)) = sealed {
            taken.push(sealed.clone());
            item.insert("prompt".to_owned(), Value::String(shown));
            item.insert(SEALED.to_owned(), Value::String(sealed));
        }
    }
}

const BATCH: i64 = 50;
const PAUSE: std::time::Duration = std::time::Duration::from_millis(200);
/// Whether this server has warned of a table already: a pass an hour finds the same.
static WARNED: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

/// The macros of one table after a pass.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tally {
    pub sealed: usize,
    /// Sealed ones the vault key does not open: kept as they are.
    pub unopenable: usize,
    /// With a `<redacted>` part that is still stored as typed.
    pub readable: usize,
}

impl Tally {
    fn add(&mut self, data: &mut Value) {
        for item in items(data) {
            match item.get(SEALED).and_then(Value::as_str) {
                Some(sealed) if !fits(sealed) => self.unopenable += 1,
                Some(_) => self.sealed += 1,
                None if cctui_crypto::redact::has_user_spans(text(item, "prompt")) => {
                    self.readable += 1;
                }
                None => {}
            }
        }
    }
}

/// How many stored values prove the vault key.
const SAMPLE: i64 = 50;

/// Whether the vault key is the one this database was written under. A mistaken key would
/// seal every macro, and their readable text is the only copy.
///
/// The credentials decide, with the environment of the accounts and the web push key, and only
/// without any the macros sealed so far: more of them must open than not. One may be left from an
/// older key, or be added under a mistaken one.
#[tracing::instrument(target = "otel", skip_all)]
async fn key_is_proven(pool: &PgPool, key: &[u8]) -> Result<bool, sqlx::Error> {
    for sql in [
        "(SELECT encrypted_key FROM api_keys WHERE encrypted_key LIKE 'v1:%' LIMIT $1) \
         UNION ALL (SELECT encrypted_refresh_token FROM account_providers \
                     WHERE encrypted_refresh_token LIKE 'v1:%' LIMIT $1) \
         UNION ALL (SELECT encrypted_access_token FROM account_providers \
                     WHERE encrypted_access_token LIKE 'v1:%' LIMIT $1) \
         UNION ALL (SELECT env_json FROM accounts WHERE env_json LIKE 'v1:%' LIMIT $1) \
         UNION ALL (SELECT value->>'encrypted_key' FROM instance_settings \
                     WHERE key = 'web_push_vapid' AND value->>'encrypted_key' LIKE 'v1:%')",
        "SELECT sealed #>> '{}' FROM user_settings, \
                jsonb_path_query(data, '$.macros.items[*].sealed_prompt') AS sealed LIMIT $1",
    ] {
        let stored: Vec<String> = sqlx::query_scalar(sql).bind(SAMPLE).fetch_all(pool).await?;
        if stored.is_empty() {
            continue;
        }
        let open = stored.iter().filter(|value| cctui_crypto::opens(value, key)).count();
        if open * 2 > stored.len() {
            return Ok(true);
        }
        tracing::error!(
            open,
            of = stored.len(),
            "stored macros are not sealed: the vault key does not open most of what this server \
             has stored. Either CCTUI_VAULT_KEY is mistaken, or credentials are left from an \
             older key: enter those again or delete them"
        );
        return Ok(false);
    }
    Ok(true)
}

/// Seals what was stored readable, earlier versions included. `None` when it was not tried,
/// see [`key_is_proven`].
///
/// One pass over each table in key order, a batch at a time. It keeps no place: a
/// pass that is cut off starts over, and what it had sealed costs only a read.
#[tracing::instrument(target = "otel", skip_all)]
pub async fn seal_stored(pool: &PgPool) -> Option<[Tally; 2]> {
    let key = vault_key();
    if !key.is_empty() {
        match key_is_proven(pool, &key).await {
            Ok(true) => {}
            Ok(false) => return None,
            Err(err) => {
                tracing::warn!(%err, "stored macros are not sealed: the vault key was not checked");
                return None;
            }
        }
    }
    // The text form has a name of its own: ORDER BY would sort by it, not by the
    // column, and the next batch would skip rows.
    let tables = [
        (
            "user_settings",
            "SELECT user_id::text AS key, data FROM user_settings \
              WHERE ($1::text IS NULL OR user_id > $1::text::uuid) \
                AND data @? '$.macros.items[0]' ORDER BY user_id LIMIT $2",
            "UPDATE user_settings SET data = $2 WHERE user_id = $1::text::uuid AND data = $3",
            "SELECT data FROM user_settings WHERE user_id = $1::text::uuid",
        ),
        (
            "user_settings_history",
            "SELECT id::text AS key, data FROM user_settings_history \
              WHERE ($1::text IS NULL OR id > $1::text::bigint) \
                AND data @? '$.macros.items[0]' ORDER BY id LIMIT $2",
            "UPDATE user_settings_history SET data = $2 WHERE id = $1::text::bigint AND data = $3",
            "SELECT data FROM user_settings_history WHERE id = $1::text::bigint",
        ),
    ];
    let mut tallies = [Tally::default(); 2];
    for (((table, select, update, again), tally), warned) in
        tables.into_iter().zip(&mut tallies).zip(&WARNED)
    {
        match seal_rows(pool, select, update, again).await {
            Ok(done) => *tally = done,
            Err(err) => {
                tracing::warn!(%err, table, "sealing stored macros broke off, it starts over in an hour");
                continue;
            }
        }
        let Tally { sealed, unopenable, readable } = *tally;
        if (unopenable > 0 || readable > 0) && !warned.swap(true, Ordering::Relaxed) {
            tracing::warn!(table, sealed, unopenable, readable, "stored macros");
        } else {
            tracing::info!(table, sealed, unopenable, readable, "stored macros");
        }
    }
    Some(tallies)
}

#[tracing::instrument(target = "otel", skip_all)]
async fn seal_rows(
    pool: &PgPool,
    select: &'static str,
    update: &'static str,
    again: &'static str,
) -> Result<Tally, sqlx::Error> {
    let mut tally = Tally::default();
    let mut after: Option<String> = None;
    loop {
        let rows: Vec<(String, Value)> =
            sqlx::query_as(select).bind(after.as_deref()).bind(BATCH).fetch_all(pool).await?;
        let Some((last, _)) = rows.last() else { return Ok(tally) };
        after = Some(last.clone());
        for (id, mut stored) in rows {
            if let Some(sealed) = sealed_row(&stored, vault_key) {
                let done = sqlx::query(update).bind(&id).bind(&sealed).bind(&stored);
                if done.execute(pool).await?.rows_affected() == 1 {
                    stored = sealed;
                } else {
                    // Saved meanwhile, or sealed by another server: the next pass
                    // looks at it, this one counts what is there now.
                    let now = sqlx::query_scalar(again).bind(&id).fetch_optional(pool).await?;
                    let Some(now) = now else { continue };
                    stored = now;
                }
            }
            tally.add(&mut stored);
        }
        tokio::time::sleep(PAUSE).await;
    }
}

/// `stored` with its readable macros sealed; `None` when there is nothing to seal, or when it
/// would not read the same again: it holds the only copy of the text.
fn sealed_row(stored: &Value, key: impl Fn() -> Vec<u8>) -> Option<Value> {
    let mut sealed = stored.clone();
    seal(&mut sealed, None, &key);
    let read = |data: &Value| {
        let mut data = data.clone();
        open(&mut data, &key);
        data
    };
    (sealed != *stored && read(&sealed) == read(stored)).then_some(sealed)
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
    fn two_macros_of_one_id_keep_their_own_seal_under_a_key_that_does_not_fit() {
        let seal_of = |text: &str| crate::crypto::encrypt(text, &[8; 32]);
        let (one, two) = (seal_of("<redacted>one</redacted>"), seal_of("<redacted>two</redacted>"));
        let shown = |seal: Option<&str>| {
            let mut item = json!({ "id": "a", "prompt": "[REDACTED:user]" });
            if let Some(seal) = seal {
                item[SEALED] = json!(seal);
            }
            item
        };
        let stored = json!({ "macros": { "items": [shown(Some(&one)), shown(Some(&two))] } });
        let mut saved = json!({ "macros": { "items": [shown(None), shown(None)] } });
        seal(&mut saved, Some(&stored), key);
        assert_eq!(saved, stored);
        let mut copied = json!({ "macros": { "items": [shown(None), shown(None), shown(None)] } });
        seal(&mut copied, Some(&stored), key);
        assert_eq!(copied["macros"]["items"][2][SEALED], json!(one), "a copy has nothing better");

        let mut edited = json!({ "macros": { "items": [shown(None), shown(None)] } });
        edited["macros"]["items"][0]["prompt"] = json!("<redacted>new</redacted>");
        seal(&mut edited, Some(&stored), key);
        assert_eq!(edited["macros"]["items"][1][SEALED], json!(two), "the other one was edited");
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
    fn sealing_a_row_leaves_what_another_key_sealed() {
        let foreign = crate::crypto::encrypt("<redacted>old</redacted>", &[8; 32]);
        let mut stored = settings(TYPED);
        stored["macros"]["items"][1] =
            json!({ "id": "b", "prompt": "[REDACTED:user]", SEALED: foreign });
        let sealed = sealed_row(&stored, key).expect("one is readable");
        assert_eq!(sealed["macros"]["items"][1], stored["macros"]["items"][1]);
        assert!(!sealed.to_string().contains("hunter2"), "{sealed}");
        assert_eq!(opened(sealed.clone())["macros"]["items"][0]["prompt"], TYPED);
        assert_eq!(sealed_row(&sealed, key), None, "a second pass finds nothing to do");
        assert_eq!(sealed_row(&stored, Vec::new), None, "without a key nothing is touched");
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
