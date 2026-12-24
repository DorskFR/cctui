pub mod cron;
pub mod from_draft;
pub mod store;
#[cfg(test)]
pub mod store_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod tz;

use cctui_proto::adapter::PermissionMode;
use cctui_proto::api::presets::{LaunchPresetRequest, OnStale, Overlap, SpawnTemplate};
use uuid::Uuid;

pub const FRESH_SECS_DEFAULT: i32 = 900;
pub const FRESH_SECS_MIN: i32 = 60;
pub const FRESH_SECS_MAX: i32 = 2700;
pub const MAX_BATCH_DEFAULT: i32 = 20;
pub const MAX_BATCH_MAX: i32 = 100;
const MAX_NAME_CHARS: usize = 120;
const MAX_PROMPT_BYTES: usize = 64 * 1024;
const MAX_NOTIFY_URL_CHARS: usize = 2048;
const MAX_TIMEZONE_CHARS: usize = 64;
const MAX_TEMPLATE_LIST: usize = 64;

/// `Auto` binds the matching account with the most allocation left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountPick {
    Auto,
    Account(Uuid),
    Pool(Uuid),
    Unbound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Machine {
        machine_id: Uuid,
        working_dir: String,
        adapter_id: String,
        model: Option<String>,
        permission_mode: Option<PermissionMode>,
        account: AccountPick,
    },
    Container {
        dispatcher_id: Uuid,
        profile: String,
    },
}

/// What a write does to the preset's sealed env.
#[derive(Clone, PartialEq, Eq)]
pub enum EnvEdit {
    Unchanged,
    Edit { keep: Vec<String>, set: crate::sealed_env::EnvMap },
}

impl std::fmt::Debug for EnvEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unchanged => f.write_str("Unchanged"),
            Self::Edit { keep, set } => f
                .debug_struct("Edit")
                .field("keep", keep)
                .field("set", &set.keys().collect::<Vec<_>>())
                .finish(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidPreset {
    pub name: String,
    pub prompt: String,
    pub target: Target,
    pub external_sources: bool,
    pub fresh_secs: i32,
    pub on_stale: OnStale,
    pub max_batch: i32,
    pub cron: Option<String>,
    pub timezone: String,
    pub enabled: bool,
    pub overlap: Overlap,
    pub then_preset_id: Option<Uuid>,
    pub notify_url: Option<String>,
    pub env: EnvEdit,
    /// `None` keeps the stored template.
    pub template: Option<SpawnTemplate>,
}

fn trimmed(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim).filter(|s| !s.is_empty()).map(ToOwned::to_owned)
}

#[must_use]
pub fn clamp_fresh_secs(raw: Option<i32>) -> i32 {
    raw.unwrap_or(FRESH_SECS_DEFAULT).clamp(FRESH_SECS_MIN, FRESH_SECS_MAX)
}

#[must_use]
pub fn clamp_max_batch(raw: Option<i32>) -> i32 {
    raw.unwrap_or(MAX_BATCH_DEFAULT).clamp(1, MAX_BATCH_MAX)
}

fn account_pick(req: &LaunchPresetRequest) -> Result<AccountPick, String> {
    match (req.account_id, req.pool_id, req.no_account) {
        (None, None, false) => Ok(AccountPick::Auto),
        (Some(id), None, false) => Ok(AccountPick::Account(id)),
        (None, Some(id), false) => Ok(AccountPick::Pool(id)),
        (None, None, true) => Ok(AccountPick::Unbound),
        _ => Err("pick at most one of account_id, pool_id and no_account".into()),
    }
}

fn machine_target(req: &LaunchPresetRequest, machine_id: Uuid) -> Result<Target, String> {
    if req.dispatcher_id.is_some() || trimmed(req.profile.as_deref()).is_some() {
        return Err("a preset targets a machine or a dispatcher, not both".into());
    }
    let working_dir = trimmed(req.working_dir.as_deref())
        .ok_or("working_dir is required for a machine target")?;
    if !working_dir.starts_with('/') && !working_dir.starts_with('~') {
        return Err("working_dir must be an absolute path".into());
    }
    let adapter_id = trimmed(req.adapter_id.as_deref()).unwrap_or_else(|| "claude-code".to_owned());
    Ok(Target::Machine {
        machine_id,
        working_dir,
        adapter_id,
        model: trimmed(req.model.as_deref()),
        permission_mode: req.permission_mode,
        account: account_pick(req)?,
    })
}

fn container_target(req: &LaunchPresetRequest) -> Result<Target, String> {
    let Some(dispatcher_id) = req.dispatcher_id else {
        return Err("a preset needs a target: machine_id, or dispatcher_id and profile".into());
    };
    let profile =
        trimmed(req.profile.as_deref()).ok_or("profile is required for a dispatcher target")?;
    let machine_only = [&req.working_dir, &req.adapter_id, &req.model];
    let account = req.account_id.is_some() || req.pool_id.is_some() || req.no_account;
    if machine_only.iter().any(|f| trimmed(f.as_deref()).is_some())
        || req.permission_mode.is_some()
        || account
    {
        return Err("working_dir, adapter_id, model, permission_mode and the account pick apply \
                    to machine targets only"
            .into());
    }
    Ok(Target::Container { dispatcher_id, profile })
}

fn target(req: &LaunchPresetRequest) -> Result<Target, String> {
    req.machine_id
        .map_or_else(|| container_target(req), |machine_id| machine_target(req, machine_id))
}

/// External text reaching a machine session is prompt injection with a warm
/// context: only a session that asks before acting, or runs sandboxed, takes it.
fn guard_external(target: &Target, external_sources: bool) -> Result<(), String> {
    let guarded = match target {
        Target::Machine { permission_mode, .. } => {
            matches!(permission_mode, Some(PermissionMode::Ask | PermissionMode::Auto))
        }
        Target::Container { .. } => true,
    };
    if external_sources && !guarded {
        return Err("a machine preset that accepts external sources must run guarded: set \
                    permission_mode to ask or auto"
            .into());
    }
    Ok(())
}

/// The address is vetted again, with DNS, when a dispatch registers it.
fn notify_url(target: &Target, raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(url) = trimmed(raw) else { return Ok(None) };
    if matches!(target, Target::Machine { .. }) {
        return Err("notify_url applies to dispatcher targets only".into());
    }
    if !url.starts_with("https://") {
        return Err("notify_url must be an https URL".into());
    }
    if url.chars().count() > MAX_NOTIFY_URL_CHARS {
        return Err(format!("notify_url must be at most {MAX_NOTIFY_URL_CHARS} characters"));
    }
    Ok(Some(url))
}

/// A dispatcher refuses caller env that redirects egress or is its own; say so at save time.
fn env_edit(target: &Target, req: &LaunchPresetRequest) -> Result<EnvEdit, String> {
    if req.env_keys.is_none() && req.env.is_none() {
        return Ok(EnvEdit::Unchanged);
    }
    let keep = req.env_keys.clone().unwrap_or_default();
    let set = req.env.as_ref().map_or_else(crate::sealed_env::EnvMap::new, |e| e.0.clone());
    crate::sealed_env::check(keep.iter().map(String::as_str), &set)?;
    if matches!(target, Target::Container { .. })
        && let Some(name) = keep
            .iter()
            .chain(set.keys())
            .find(|n| n.ends_with("_BASE_URL") || cctui_proto::worker_env::is_reserved_env_key(n))
    {
        return Err(format!("env {name} is reserved on a dispatcher target"));
    }
    Ok(EnvEdit::Edit { keep, set })
}

/// Blank strings mean the harness default; stored files are never set here.
fn template(target: &Target, raw: Option<&SpawnTemplate>) -> Result<Option<SpawnTemplate>, String> {
    let Some(raw) = raw else { return Ok(None) };
    let mut label_ids: Vec<String> = Vec::with_capacity(raw.label_ids.len());
    for id in raw.label_ids.iter().map(|l| l.trim()).filter(|l| !l.is_empty()) {
        if !label_ids.iter().any(|kept| kept == id) {
            label_ids.push(id.to_owned());
        }
    }
    let context = raw.context.clone().filter(|c| !c.items.is_empty() || c.auto);
    if label_ids.len() > MAX_TEMPLATE_LIST
        || context.as_ref().is_some_and(|c| c.items.len() > MAX_TEMPLATE_LIST)
    {
        return Err(format!("at most {MAX_TEMPLATE_LIST} labels and context items"));
    }
    let template = SpawnTemplate {
        effort: trimmed(raw.effort.as_deref()),
        service_tier: trimmed(raw.service_tier.as_deref()),
        label_ids,
        context,
        profile_id: raw.profile_id,
        auto_archive: raw.auto_archive,
        attachment_names: Vec::new(),
    };
    if matches!(target, Target::Container { .. }) && !template.is_blank() {
        return Err("effort, service tier, labels, context, profile and auto-archive apply to \
                    machine targets only"
            .into());
    }
    Ok(Some(template))
}

pub fn validate(req: &LaunchPresetRequest) -> Result<ValidPreset, String> {
    let name = req.name.trim().to_owned();
    if name.is_empty() {
        return Err("name must not be empty".into());
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("name must be at most {MAX_NAME_CHARS} characters"));
    }
    if req.prompt.trim().is_empty() {
        return Err("prompt must not be empty".into());
    }
    if req.prompt.len() > MAX_PROMPT_BYTES {
        return Err(format!("prompt must be at most {MAX_PROMPT_BYTES} bytes"));
    }
    let target = target(req)?;
    guard_external(&target, req.external_sources)?;
    let notify_url = notify_url(&target, req.notify_url.as_deref())?;
    let env = env_edit(&target, req)?;
    let template = template(&target, req.template.as_ref())?;
    let cron = trimmed(req.cron.as_deref());
    if let Some(expr) = &cron {
        cron::validate(expr)?;
    }
    let timezone = trimmed(req.timezone.as_deref()).unwrap_or_else(|| tz::UTC.to_owned());
    if timezone.chars().count() > MAX_TIMEZONE_CHARS {
        return Err(format!("timezone must be at most {MAX_TIMEZONE_CHARS} characters"));
    }
    Ok(ValidPreset {
        name,
        prompt: req.prompt.clone(),
        target,
        external_sources: req.external_sources,
        fresh_secs: clamp_fresh_secs(req.fresh_secs),
        on_stale: req.on_stale.unwrap_or_default(),
        max_batch: clamp_max_batch(req.max_batch),
        cron,
        timezone,
        enabled: req.enabled.unwrap_or(true),
        overlap: req.overlap.unwrap_or_default(),
        then_preset_id: req.then_preset_id,
        notify_url,
        env,
        template,
    })
}

#[cfg(test)]
mod every_case;
#[cfg(test)]
mod tests {
    use cctui_proto::api::presets::LaunchPresetRequest;
    use uuid::Uuid;

    use super::{EnvEdit, validate};

    fn container() -> LaunchPresetRequest {
        LaunchPresetRequest {
            name: "worker".into(),
            prompt: "p".into(),
            dispatcher_id: Some(Uuid::nil()),
            profile: Some("default".into()),
            ..LaunchPresetRequest::default()
        }
    }

    fn env(pairs: &[(&str, &str)]) -> cctui_proto::api::presets::EnvValues {
        cctui_proto::api::presets::EnvValues(
            pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
        )
    }

    #[test]
    fn a_dispatcher_target_carries_env_but_not_a_reserved_name() {
        let carried = LaunchPresetRequest { env: Some(env(&[("FEED_TOKEN", "t")])), ..container() };
        assert!(matches!(validate(&carried).unwrap().env, EnvEdit::Edit { .. }));
        for name in ["ANTHROPIC_BASE_URL", "WORKER_NET_PROXY", "PATH", "WARM_REPO_DIR", "TASK_X"] {
            let reserved = LaunchPresetRequest { env: Some(env(&[(name, "x")])), ..container() };
            assert!(validate(&reserved).unwrap_err().contains("reserved"), "{name}");
            let kept = LaunchPresetRequest { env_keys: Some(vec![name.into()]), ..container() };
            assert!(validate(&kept).unwrap_err().contains("reserved"), "{name}");
        }
    }
}
