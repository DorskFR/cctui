use std::collections::BTreeMap;

pub type EnvMap = BTreeMap<String, String>;

pub const MAX_VARS: usize = 64;
pub const MAX_VALUE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SealError {
    NeedsVaultKey,
    Unsealable,
}

impl SealError {
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::NeedsVaultKey => {
                "env values can only be stored when the server has a vault key (CCTUI_VAULT_KEY)"
            }
            Self::Unsealable => {
                "the stored env does not decrypt with the vault key; re-enter its values"
            }
        }
    }
}

#[must_use]
pub fn valid_name(name: &str) -> bool {
    name.bytes().next().is_some_and(|b| b == b'_' || b.is_ascii_uppercase())
        && name.bytes().all(|b| b == b'_' || b.is_ascii_uppercase() || b.is_ascii_digit())
}

pub fn check<'a>(names: impl IntoIterator<Item = &'a str>, set: &'a EnvMap) -> Result<(), String> {
    let mut all = std::collections::BTreeSet::new();
    for name in names.into_iter().chain(set.keys().map(String::as_str)) {
        if !valid_name(name) {
            return Err(format!("invalid env key {name:?} (want ^[A-Z_][A-Z0-9_]*$)"));
        }
        all.insert(name);
    }
    bounded(all.len(), set)
}

/// Size limits only: a draft may hold a name its launch will refuse.
pub fn bounded(count: usize, set: &EnvMap) -> Result<(), String> {
    if count > MAX_VARS {
        return Err(format!("at most {MAX_VARS} env vars"));
    }
    if set.values().any(|v| v.len() > MAX_VALUE_BYTES) {
        return Err(format!("an env value must be at most {MAX_VALUE_BYTES} bytes"));
    }
    Ok(())
}

pub fn seal(env: &EnvMap, key: impl FnOnce() -> Vec<u8>) -> Result<Option<String>, SealError> {
    if env.is_empty() {
        return Ok(None);
    }
    let key = key();
    if key.is_empty() {
        return Err(SealError::NeedsVaultKey);
    }
    let plain = serde_json::to_string(env).map_err(|_| SealError::Unsealable)?;
    Ok(Some(crate::crypto::encrypt(&plain, &key)))
}

pub fn unseal(sealed: Option<&str>, key: impl FnOnce() -> Vec<u8>) -> Result<EnvMap, SealError> {
    let Some(sealed) = sealed.filter(|s| !s.is_empty()) else { return Ok(EnvMap::new()) };
    let key = key();
    if key.is_empty() {
        return Err(SealError::Unsealable);
    }
    let plain = crate::crypto::decrypt(sealed, &key).ok_or(SealError::Unsealable)?;
    serde_json::from_str(&plain).map_err(|_| SealError::Unsealable)
}

/// The env after an edit: a name in `keep` keeps its stored value, a name in
/// `set` takes the new one, and every other stored name is dropped.
#[must_use]
pub fn edit(mut stored: EnvMap, keep: &[String], set: &EnvMap) -> EnvMap {
    stored.retain(|name, _| keep.contains(name));
    stored.extend(set.iter().map(|(k, v)| (k.clone(), v.clone())));
    stored
}

/// [`edit`] over a sealed map, opened only when a kept name needs its value.
pub fn apply_edit(
    sealed: Option<&str>,
    keep: &[String],
    set: &EnvMap,
    key: impl FnOnce() -> Vec<u8>,
) -> Result<EnvMap, SealError> {
    let stored = if keep.iter().any(|name| !set.contains_key(name)) {
        unseal(sealed, key)?
    } else {
        EnvMap::new()
    };
    Ok(edit(stored, keep, set))
}

/// `over` wins per name.
#[must_use]
pub fn overlay(mut base: EnvMap, over: EnvMap) -> EnvMap {
    base.extend(over);
    base
}

#[must_use]
pub fn names(env: &EnvMap) -> Vec<String> {
    env.keys().cloned().collect()
}

#[cfg(test)]
mod every_case;
