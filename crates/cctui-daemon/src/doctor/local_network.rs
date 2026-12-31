//! Local Network attribution of the `claude` binary on macOS.
//!
//! macOS judges a launchd-started `claude` by the bundle id its Mach-O UUID is
//! registered to. With no UUID behind `com.anthropic.claude-code` it neither
//! prompts nor allows; opening `ClaudeCode.app` once through Launch Services
//! registers the mapping and the next connection prompts.

use std::io::{self, Read, Seek, SeekFrom};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use base64::Engine as _;
use uuid::Uuid;

pub const CLAUDE_BUNDLE_ID: &str = "com.anthropic.claude-code";
/// What macOS files the `codex` program under. It has no app to open, so there
/// is nothing to register: only its rule counts.
pub const CODEX_BUNDLE_ID: &str = "com.openai.codex.cli";
/// Its neighbour `…uuidcache.plist`, which maps UUIDs to bundle ids on macOS
/// 27, is an undocumented binary format and not a property list.
const RULE_PLIST: &str = "/Library/Preferences/com.apple.networkextension.plist";
const UUID_SEARCH_DEPTH: u8 = 4;
const MAX_FAT_ARCHS: u32 = 32;
const MAX_LOAD_COMMANDS_BYTES: u32 = 1 << 20;
const LC_UUID: u32 = 0x1b;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Dict(Vec<(String, Self)>),
    Array(Vec<Self>),
    String(String),
    Integer(i64),
    Bool(bool),
    Data(Vec<u8>),
    Uid(usize),
    Other,
}

impl Value {
    fn get(&self, key: &str) -> Option<&Self> {
        match self {
            Self::Dict(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

enum Tag<'a> {
    Open(&'a str),
    Empty(&'a str),
    Close,
}

struct Parser<'a> {
    rest: &'a str,
}

impl<'a> Parser<'a> {
    fn skip_misc(&mut self) {
        loop {
            self.rest = self.rest.trim_start();
            let end = if self.rest.starts_with("<?") {
                "?>"
            } else if self.rest.starts_with("<!--") {
                "-->"
            } else if self.rest.starts_with("<!") {
                ">"
            } else {
                return;
            };
            self.rest = self.rest.find(end).map_or("", |i| &self.rest[i + end.len()..]);
        }
    }

    fn tag(&mut self) -> Option<Tag<'a>> {
        self.skip_misc();
        let body = self.rest.strip_prefix('<')?;
        let end = body.find('>')?;
        let inner = &body[..end];
        self.rest = &body[end + 1..];
        if inner.starts_with('/') {
            return Some(Tag::Close);
        }
        let (inner, empty) = inner.strip_suffix('/').map_or((inner, false), |i| (i, true));
        let name = inner.split_whitespace().next()?;
        Some(if empty { Tag::Empty(name) } else { Tag::Open(name) })
    }

    fn closes(&mut self, name: &str) -> bool {
        self.skip_misc();
        let Some(after) = self.rest.strip_prefix("</").and_then(|r| r.strip_prefix(name)) else {
            return false;
        };
        let Some(end) = after.find('>') else { return false };
        self.rest = &after[end + 1..];
        true
    }

    fn text(&mut self, name: &str) -> Option<String> {
        let close = format!("</{name}>");
        let end = self.rest.find(&close)?;
        let raw = &self.rest[..end];
        self.rest = &self.rest[end + close.len()..];
        Some(unescape(raw))
    }

    fn value(&mut self) -> Option<Value> {
        match self.tag()? {
            Tag::Empty(name) => Some(empty_value(name)),
            Tag::Open("dict") => self.dict(),
            Tag::Open("array") => self.array(),
            Tag::Open(name) => {
                let text = self.text(name)?;
                Some(scalar(name, &text))
            }
            Tag::Close => None,
        }
    }

    fn dict(&mut self) -> Option<Value> {
        let mut entries = Vec::new();
        while !self.closes("dict") {
            let key = match self.tag()? {
                Tag::Open("key") => self.text("key")?,
                Tag::Empty("key") => String::new(),
                _ => return None,
            };
            entries.push((key, self.value()?));
        }
        if let [(key, Value::Integer(n))] = entries.as_slice()
            && key == "CF$UID"
            && let Ok(n) = usize::try_from(*n)
        {
            return Some(Value::Uid(n));
        }
        Some(Value::Dict(entries))
    }

    fn array(&mut self) -> Option<Value> {
        let mut items = Vec::new();
        while !self.closes("array") {
            items.push(self.value()?);
        }
        Some(Value::Array(items))
    }
}

fn empty_value(name: &str) -> Value {
    match name {
        "true" => Value::Bool(true),
        "false" => Value::Bool(false),
        "string" | "key" => Value::String(String::new()),
        "dict" => Value::Dict(Vec::new()),
        "array" => Value::Array(Vec::new()),
        "data" => Value::Data(Vec::new()),
        _ => Value::Other,
    }
}

fn scalar(name: &str, text: &str) -> Value {
    match name {
        "string" => Value::String(text.to_owned()),
        "integer" => text.trim().parse().map_or(Value::Other, Value::Integer),
        "data" => {
            let compact: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
            base64::engine::general_purpose::STANDARD
                .decode(compact)
                .map_or(Value::Other, Value::Data)
        }
        _ => Value::Other,
    }
}

fn entity(name: &str) -> Option<char> {
    match name {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let num = name.strip_prefix('#')?;
            let code = num
                .strip_prefix(['x', 'X'])
                .map_or_else(|| num.parse().ok(), |hex| u32::from_str_radix(hex, 16).ok())?;
            char::from_u32(code)
        }
    }
}

fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        if let Some((c, end)) =
            rest.find(';').and_then(|end| entity(&rest[1..end]).map(|c| (c, end)))
        {
            out.push(c);
            rest = &rest[end + 1..];
        } else {
            out.push('&');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

#[must_use]
pub fn parse_plist(xml: &str) -> Option<Value> {
    let mut parser = Parser { rest: xml };
    match parser.tag()? {
        Tag::Open("plist") => parser.value(),
        _ => None,
    }
}

fn archive_objects(root: &Value) -> &[Value] {
    match root.get("$objects") {
        Some(Value::Array(objects)) => objects,
        _ => &[],
    }
}

fn resolve<'a>(objects: &'a [Value], value: &'a Value) -> &'a Value {
    match value {
        Value::Uid(i) => objects.get(*i).unwrap_or(value),
        _ => value,
    }
}

fn as_uuid(value: &Value) -> Option<Uuid> {
    match value {
        Value::String(s) => Uuid::parse_str(s).ok(),
        Value::Data(bytes) => Uuid::from_slice(bytes).ok(),
        _ => None,
    }
}

fn collect_uuids(objects: &[Value], value: &Value, depth: u8, out: &mut Vec<Uuid>) {
    let value = resolve(objects, value);
    if let Some(uuid) = as_uuid(value) {
        if !out.contains(&uuid) {
            out.push(uuid);
        }
        return;
    }
    let Some(depth) = depth.checked_sub(1) else { return };
    match value {
        Value::Dict(entries) => {
            for (key, child) in entries {
                if key != "$class" {
                    collect_uuids(objects, child, depth, out);
                }
            }
        }
        Value::Array(items) => {
            for child in items {
                collect_uuids(objects, child, depth, out);
            }
        }
        _ => {}
    }
}

fn contains_uuid(value: &Value) -> bool {
    match value {
        // An archived `NSUUID` names a configuration, never a binary.
        Value::Dict(entries) => {
            entries.iter().any(|(k, v)| k != "NS.uuidbytes" && contains_uuid(v))
        }
        Value::Array(items) => items.iter().any(contains_uuid),
        other => as_uuid(other).is_some(),
    }
}

fn each_dict<'a>(value: &'a Value, f: &mut impl FnMut(&'a Value)) {
    match value {
        Value::Dict(entries) => {
            f(value);
            for (_, child) in entries {
                each_dict(child, f);
            }
        }
        Value::Array(items) => {
            for child in items {
                each_dict(child, f);
            }
        }
        _ => {}
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RuleState {
    #[default]
    Absent,
    Undecided,
    Allow,
    Deny,
}

fn rule_state(objects: &[Value], rule: &Value) -> RuleState {
    let flag = |key: &str| match rule.get(key).map(|v| resolve(objects, v)) {
        Some(Value::Bool(b)) => Some(*b),
        Some(Value::Integer(n)) => Some(*n != 0),
        _ => None,
    };
    let decided = flag("MulticastPreferenceSet").or_else(|| flag("MultiCastPreferenceSet"));
    match (decided, flag("DenyMulticast")) {
        (Some(false), _) | (_, None) => RuleState::Undecided,
        (_, Some(true)) => RuleState::Deny,
        (_, Some(false)) => RuleState::Allow,
    }
}

#[derive(Debug, Default)]
pub struct Assessment {
    pub rule: RuleState,
    /// Executable UUIDs the rules tie to the identifier.
    pub mapped: Vec<Uuid>,
    /// Whether the rules hold any UUID at all: without one the mapping
    /// format was not understood and its absence proves nothing.
    pub mapping_readable: bool,
}

fn is_identifier(objects: &[Value], value: &Value, identifier: &str) -> bool {
    matches!(resolve(objects, value), Value::String(s) if s == identifier)
}

fn assess_dict(objects: &[Value], dict: &Value, identifier: &str, out: &mut Assessment) {
    let Value::Dict(entries) = dict else { return };
    let signed = entries
        .iter()
        .any(|(k, v)| k.ends_with("SigningIdentifier") && is_identifier(objects, v, identifier));
    if signed {
        out.rule = out.rule.max(rule_state(objects, dict));
        collect_uuids(objects, dict, UUID_SEARCH_DEPTH, &mut out.mapped);
    }
    for (key, value) in entries {
        if key == identifier {
            collect_uuids(objects, value, UUID_SEARCH_DEPTH, &mut out.mapped);
        }
    }
    if let (Some(Value::Array(keys)), Some(Value::Array(values))) =
        (dict.get("NS.keys"), dict.get("NS.objects"))
    {
        for (key, value) in keys.iter().zip(values) {
            if is_identifier(objects, key, identifier) {
                collect_uuids(objects, value, UUID_SEARCH_DEPTH, &mut out.mapped);
            }
        }
    }
}

/// The Local Network rule and UUID mapping for `identifier`, read from
/// `NEPathRule` archives and plain identifier → UUID maps alike.
#[must_use]
pub fn assess(trees: &[Value], identifier: &str) -> Assessment {
    let mut out = Assessment::default();
    for root in trees {
        out.mapping_readable |= contains_uuid(root);
        let objects = archive_objects(root);
        each_dict(root, &mut |dict| assess_dict(objects, dict, identifier, &mut out));
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    Denied,
    /// The binary's UUID maps to no rule for the bundle id: macOS denies it
    /// without ever prompting.
    Unregistered,
    /// Registered, no decision yet: the next connection prompts.
    Pending,
    NoRule,
}

#[must_use]
pub fn verdict(assessment: &Assessment, binary: &[Uuid]) -> Verdict {
    if assessment.rule == RuleState::Deny {
        return Verdict::Denied;
    }
    let registered = binary.iter().any(|u| assessment.mapped.contains(u));
    if assessment.mapping_readable && !binary.is_empty() && !registered {
        return Verdict::Unregistered;
    }
    match assessment.rule {
        RuleState::Allow => Verdict::Allowed,
        RuleState::Undecided => Verdict::Pending,
        RuleState::Absent | RuleState::Deny if registered => Verdict::Pending,
        RuleState::Absent | RuleState::Deny => Verdict::NoRule,
    }
}

fn read_at<R: Read + Seek>(r: &mut R, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    r.seek(SeekFrom::Start(offset))?;
    r.read_exact(buf)
}

fn read_prefix<R: Read + Seek>(r: &mut R, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
    r.seek(SeekFrom::Start(offset))?;
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn u32_at(bytes: &[u8], offset: usize, big_endian: bool) -> Option<u32> {
    let b: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(if big_endian { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) })
}

fn thin_uuid<R: Read + Seek>(r: &mut R, base: u64) -> io::Result<Option<Uuid>> {
    let mut header = [0u8; 28];
    let read = read_prefix(r, base, &mut header[..4])?;
    let header_len: u64 = match u32_at(&header[..read], 0, false) {
        Some(0xfeed_facf) => 32,
        Some(0xfeed_face) => 28,
        _ => return Ok(None),
    };
    read_at(r, base, &mut header)?;
    let ncmds = u32_at(&header, 16, false).unwrap_or(0);
    let size = u32_at(&header, 20, false).unwrap_or(0).min(MAX_LOAD_COMMANDS_BYTES);
    let mut cmds = vec![0u8; size as usize];
    read_at(r, base + header_len, &mut cmds)?;
    let mut off = 0usize;
    for _ in 0..ncmds {
        let (Some(cmd), Some(len)) = (u32_at(&cmds, off, false), u32_at(&cmds, off + 4, false))
        else {
            break;
        };
        if cmd == LC_UUID {
            return Ok(cmds.get(off + 8..off + 24).and_then(|b| Uuid::from_slice(b).ok()));
        }
        if len < 8 {
            break;
        }
        off += len as usize;
    }
    Ok(None)
}

/// The `LC_UUID` of every slice of a thin or fat Mach-O; empty when the
/// file is not one.
///
/// # Errors
/// When the file is shorter than its headers claim.
pub fn macho_uuids<R: Read + Seek>(r: &mut R) -> io::Result<Vec<Uuid>> {
    let mut head = [0u8; 8];
    let read = read_prefix(r, 0, &mut head)?;
    let magic = u32_at(&head[..read], 0, true).unwrap_or(0);
    if magic != 0xcafe_babe && magic != 0xcafe_babf {
        return Ok(thin_uuid(r, 0)?.into_iter().collect());
    }
    read_at(r, 0, &mut head)?;
    let wide = magic == 0xcafe_babf;
    let entry_len: u64 = if wide { 32 } else { 20 };
    let mut out = Vec::new();
    for i in 0..u64::from(u32_at(&head, 4, true).unwrap_or(0).min(MAX_FAT_ARCHS)) {
        let mut entry = [0u8; 32];
        let entry = &mut entry[..usize::try_from(entry_len).unwrap_or(32)];
        read_at(r, 8 + i * entry_len, entry)?;
        let offset = if wide {
            entry.get(8..16).and_then(|b| b.try_into().ok()).map(u64::from_be_bytes)
        } else {
            u32_at(entry, 8, true).map(u64::from)
        };
        if let Some(uuid) = thin_uuid(r, offset.unwrap_or(0))?
            && !out.contains(&uuid)
        {
            out.push(uuid);
        }
    }
    Ok(out)
}

/// `dwarfdump --uuid` output: `UUID: <uuid> (<arch>) <path>` per slice.
#[must_use]
pub fn parse_dwarfdump_uuids(output: &str) -> Vec<Uuid> {
    output
        .lines()
        .filter_map(|line| line.trim().strip_prefix("UUID:")?.split_whitespace().next())
        .filter_map(|raw| Uuid::parse_str(raw).ok())
        .collect()
}

#[must_use]
pub const fn is_local_network(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_unique_local() || v6.is_unicast_link_local(),
    }
}

async fn server_on_local_network(server_url: &str) -> bool {
    let Some((host, port)) = reqwest::Url::parse(server_url).ok().and_then(|url| {
        let host = url.host_str()?.trim_start_matches('[').trim_end_matches(']').to_owned();
        Some((host, url.port_or_known_default()?))
    }) else {
        return false;
    };
    if host.to_ascii_lowercase().ends_with(".local") {
        return true;
    }
    tokio::time::timeout(super::PROBE_TIMEOUT, tokio::net::lookup_host((host.as_str(), port)))
        .await
        .ok()
        .and_then(Result::ok)
        .is_some_and(|mut addrs| addrs.any(|a| is_local_network(a.ip())))
}

fn claude_binary() -> Option<PathBuf> {
    std::env::split_paths(&crate::childenv::child_path())
        .map(|dir| dir.join("claude"))
        .find(|p| p.is_file())
        .and_then(|p| std::fs::canonicalize(p).ok())
}

fn claude_app(binary: Option<&Path>) -> Option<PathBuf> {
    binary
        .and_then(|b| b.ancestors().find(|a| a.extension().is_some_and(|e| e == "app")))
        .map(Path::to_path_buf)
        .or_else(|| {
            dirs::home_dir()
                .map(|home| home.join(".local/share/claude/ClaudeCode.app"))
                .filter(|app| app.is_dir())
        })
}

async fn binary_uuids(path: &Path) -> Vec<Uuid> {
    let native = std::fs::File::open(path).and_then(|mut f| macho_uuids(&mut f));
    if let Ok(uuids) = native
        && !uuids.is_empty()
    {
        return uuids;
    }
    let Some(path) = path.to_str() else { return Vec::new() };
    super::run("/usr/bin/dwarfdump", &["--uuid", path])
        .await
        .map(|out| parse_dwarfdump_uuids(&out))
        .unwrap_or_default()
}

async fn read_rules() -> Vec<Value> {
    let xml = super::run("/usr/bin/plutil", &["-convert", "xml1", "-o", "-", RULE_PLIST]).await;
    xml.as_deref().and_then(parse_plist).into_iter().collect()
}

pub struct Check {
    pub verdict: Verdict,
    pub binary: Option<PathBuf>,
    pub uuids: Vec<Uuid>,
    pub server_on_lan: bool,
}

/// `None` off macOS, or when the Local Network rules cannot be read.
pub async fn check(server_url: Option<&str>) -> Option<Check> {
    let check = inspect(server_url).await;
    if cfg!(target_os = "macos") && check.is_none() {
        println!("local network (claude): {RULE_PLIST} unreadable");
    }
    check
}

async fn inspect(server_url: Option<&str>) -> Option<Check> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let trees = read_rules().await;
    if trees.is_empty() {
        return None;
    }
    let binary = claude_binary();
    let uuids = match &binary {
        Some(path) => binary_uuids(path).await,
        None => Vec::new(),
    };
    let server_on_lan = match server_url {
        Some(url) => server_on_local_network(url).await,
        None => false,
    };
    let verdict = verdict(&assess(&trees, CLAUDE_BUNDLE_ID), &uuids);
    Some(Check { verdict, binary, uuids, server_on_lan })
}

const fn describe(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Allowed => "allowed",
        Verdict::Denied => "denied",
        Verdict::Unregistered => {
            "its binary UUID is not registered to com.anthropic.claude-code: macOS denies it \
             without a prompt"
        }
        Verdict::Pending => "registered, not decided yet",
        Verdict::NoRule => "no rule for com.anthropic.claude-code",
    }
}

const fn needs_registration(check: &Check) -> bool {
    check.server_on_lan && matches!(check.verdict, Verdict::Unregistered | Verdict::NoRule)
}

const GRANT_FIX: &str = "`cctui-daemon doctor --grant` registers ClaudeCode.app; then allow the \
                         Local Network prompt on claude's next connection. Adding the app by \
                         hand in System Settings does nothing";

/// The action a user must take, `None` when claude can reach the server.
#[must_use]
pub const fn fix(check: &Check) -> Option<&'static str> {
    match (check.verdict, check.server_on_lan) {
        (Verdict::Allowed, _) | (_, false) => None,
        (Verdict::Denied, true) => {
            Some("System Settings → Privacy & Security → Local Network: turn ClaudeCode on")
        }
        (Verdict::Pending, true) => {
            Some("allow the Local Network prompt for ClaudeCode on claude's next connection")
        }
        (Verdict::Unregistered | Verdict::NoRule, true) => Some(GRANT_FIX),
    }
}

/// A new claude binary carries a new Mach-O UUID that macOS has not mapped
/// yet: re-run the check and log what the user must do.
pub async fn recheck(server_url: Option<&str>) {
    let Some(check) = inspect(server_url).await else { return };
    let uuids = check.uuids.iter().map(|u| u.hyphenated().to_string()).collect::<Vec<_>>();
    if let Some(fix) = fix(&check) {
        tracing::warn!(
            verdict = describe(check.verdict),
            uuid = %uuids.join(" "),
            %fix,
            "claude changed: macOS Local Network blocks it from the server"
        );
    } else {
        tracing::info!(
            verdict = describe(check.verdict),
            uuid = %uuids.join(" "),
            "claude changed: Local Network check passed"
        );
    }
}

/// The state of codex's rule, and what to do about it. An undecided rule blocks
/// too: codex runs without a window, so macOS never asks.
#[must_use]
pub const fn codex_state(
    rule: RuleState,
    server_on_lan: bool,
) -> (&'static str, Option<&'static str>) {
    let state = match rule {
        RuleState::Allow => "allowed",
        RuleState::Deny => "denied",
        RuleState::Undecided => "not decided, which macOS treats as denied",
        RuleState::Absent => "no rule for com.openai.codex.cli",
    };
    let fix = match rule {
        RuleState::Deny | RuleState::Undecided if server_on_lan => {
            Some("System Settings → Privacy & Security → Local Network: turn Codex on")
        }
        _ => None,
    };
    (state, fix)
}

async fn codex(server_url: Option<&str>) -> Option<(&'static str, Option<&'static str>)> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let trees = read_rules().await;
    if trees.is_empty() {
        return None;
    }
    let on_lan = match server_url {
        Some(url) => server_on_local_network(url).await,
        None => false,
    };
    Some(codex_state(assess(&trees, CODEX_BUNDLE_ID).rule, on_lan))
}

pub async fn print_codex(server_url: Option<&str>) {
    let Some((state, fix)) = codex(server_url).await else { return };
    println!("local network (codex): {state}");
    if let Some(fix) = fix {
        println!("  fix: {fix}");
    }
}

pub async fn recheck_codex(server_url: Option<&str>) {
    if let Some((state, Some(fix))) = codex(server_url).await {
        tracing::warn!(state, fix, "codex changed: macOS Local Network blocks it from the server");
    }
}

pub fn print(check: &Check) {
    let binary =
        check.binary.as_ref().map_or_else(|| "not found".to_owned(), |p| p.display().to_string());
    let uuids =
        check.uuids.iter().map(|u| u.hyphenated().to_string().to_uppercase()).collect::<Vec<_>>();
    println!(
        "local network (claude {binary}, uuid {}): {}",
        uuids.join(" "),
        describe(check.verdict)
    );
    match (fix(check), check.verdict) {
        (Some(fix), _) => println!("  fix: {fix}"),
        (None, Verdict::Allowed) => {}
        (None, _) => println!("  the server is not on the local network: no grant needed"),
    }
}

/// Opens `ClaudeCode.app` through Launch Services, which registers the
/// binary's UUID under its bundle id. Never edits the system plists.
pub async fn register(check: &Check) {
    if !needs_registration(check) {
        return;
    }
    let Some(app) = claude_app(check.binary.as_deref()) else {
        println!("ClaudeCode.app: not found; open it once from Finder");
        return;
    };
    let mut cmd = tokio::process::Command::new("/usr/bin/open");
    cmd.arg("-g").arg(&app).stdin(Stdio::null()).kill_on_drop(true);
    match tokio::time::timeout(super::PROBE_TIMEOUT, cmd.status()).await {
        Ok(Ok(status)) if status.success() => {
            println!(
                "ClaudeCode.app: opened to register claude for Local Network ({})",
                app.display()
            );
        }
        Ok(Ok(status)) => println!("ClaudeCode.app: open exited with {status}"),
        Ok(Err(err)) => println!("ClaudeCode.app: open failed: {err}"),
        Err(_) => println!("ClaudeCode.app: open timed out"),
    }
}

pub fn print_after(check: &Check) {
    print(check);
    if needs_registration(check) {
        println!(
            "  still unregistered: in System Settings → Privacy & Security → Local Network, \
             right-click ClaudeCode → Show in Finder and double-click ClaudeCode.app, or switch \
             this machine's claude-code adapter to mode \"sdk\""
        );
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;

    const CLAUDE_UUID: &str = "4C4C4490-5555-3144-A1B2-0123456789AB";
    const UNREGISTERED: &str =
        include_str!("../../tests/fixtures/local_network/unregistered.plist");
    const REGISTERED: &str = include_str!("../../tests/fixtures/local_network/registered.plist");

    fn claude_uuid() -> Uuid {
        Uuid::parse_str(CLAUDE_UUID).unwrap()
    }

    fn tree(xml: &str) -> Value {
        parse_plist(xml).expect("fixture parses")
    }

    #[test]
    fn detects_missing_local_network_rule_for_claude_uuid() {
        let trees = [tree(UNREGISTERED)];
        let claude = assess(&trees, CLAUDE_BUNDLE_ID);
        assert_eq!(claude.rule, RuleState::Absent);
        assert!(claude.mapped.is_empty());
        assert!(claude.mapping_readable);
        assert_eq!(verdict(&claude, &[claude_uuid()]), Verdict::Unregistered);

        let handler = assess(&trees, "com.anthropic.claude-code-url-handler");
        assert_eq!(handler.rule, RuleState::Allow);
        assert_eq!(handler.mapped, vec![claude_uuid()], "the URL handler owns claude's UUID");
    }

    #[test]
    fn accepts_registered_claude_uuid() {
        let claude = assess(&[tree(REGISTERED)], CLAUDE_BUNDLE_ID);
        assert_eq!(claude.rule, RuleState::Allow);
        assert_eq!(claude.mapped, vec![claude_uuid()]);
        assert_eq!(verdict(&claude, &[claude_uuid()]), Verdict::Allowed);
        let updated = Uuid::from_u128(1);
        assert_eq!(
            verdict(&claude, &[updated]),
            Verdict::Unregistered,
            "an update ships a new UUID the mapping does not know"
        );
    }

    /// Recorded on macOS 27.2.1, other apps and the names removed.
    #[test]
    fn a_recorded_macos_plist_says_nothing_about_registration() {
        let trees = [tree(include_str!("../../tests/fixtures/local_network/recorded.plist"))];
        let claude = assess(&trees, CLAUDE_BUNDLE_ID);
        assert!(!claude.mapping_readable, "configuration UUIDs are not binaries");
        assert_eq!(claude.rule, RuleState::Undecided);
        assert_eq!(verdict(&claude, &[claude_uuid()]), Verdict::Pending);
        let handler = assess(&trees, "com.anthropic.claude-code-url-handler");
        assert_eq!(verdict(&handler, &[claude_uuid()]), Verdict::Allowed);
    }

    #[test]
    fn a_registered_uuid_without_a_decision_is_pending() {
        let mut claude = assess(&[tree(REGISTERED)], CLAUDE_BUNDLE_ID);
        claude.rule = RuleState::Absent;
        assert_eq!(verdict(&claude, &[claude_uuid()]), Verdict::Pending);
        claude.rule = RuleState::Deny;
        assert_eq!(verdict(&claude, &[claude_uuid()]), Verdict::Denied);
    }

    #[test]
    fn an_unreadable_mapping_falls_back_to_the_rule() {
        let xml = r#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>rule</key><dict>
              <key>MatchSigningIdentifier</key><string>com.anthropic.claude-code</string>
              <key>DenyMulticast</key><true/>
              <key>MultiCastPreferenceSet</key><true/>
            </dict></dict></plist>"#;
        let claude = assess(&[tree(xml)], CLAUDE_BUNDLE_ID);
        assert!(!claude.mapping_readable);
        assert_eq!(verdict(&claude, &[claude_uuid()]), Verdict::Denied);
        assert_eq!(verdict(&assess(&[], CLAUDE_BUNDLE_ID), &[claude_uuid()]), Verdict::NoRule);
    }

    /// As read on a Mac whose codex never reached a server on its own network.
    #[test]
    fn codex_is_blocked_by_a_rule_nobody_decided() {
        let xml = r#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>rule</key><dict>
              <key>MatchSigningIdentifier</key><string>com.openai.codex.cli</string>
              <key>DenyMulticast</key><true/>
              <key>MulticastPreferenceSet</key><false/>
            </dict></dict></plist>"#;
        let trees = [tree(xml)];
        let rule = assess(&trees, CODEX_BUNDLE_ID).rule;
        assert_eq!(rule, RuleState::Undecided);
        assert_eq!(assess(&trees, CLAUDE_BUNDLE_ID).rule, RuleState::Absent);
        let (state, fix) = codex_state(rule, true);
        assert!(state.contains("denied"), "{state}");
        assert!(fix.is_some_and(|f| f.contains("turn Codex on")));
        assert_eq!(codex_state(rule, false).1, None, "the server is on the internet");
        assert_eq!(codex_state(RuleState::Allow, true), ("allowed", None));
        assert_eq!(codex_state(RuleState::Absent, true).1, None, "nothing to turn on yet");
    }

    #[test]
    fn plist_text_is_unescaped() {
        let xml = "<plist><array><string>a&amp;b&lt;&#x41;&#66;</string><string/></array></plist>";
        assert_eq!(
            parse_plist(xml),
            Some(Value::Array(vec![Value::String("a&b<AB".into()), Value::String(String::new())]))
        );
    }

    fn thin_macho(uuid: Uuid) -> Vec<u8> {
        let segment = {
            let mut cmd = Vec::new();
            cmd.extend(0x19u32.to_le_bytes());
            cmd.extend(72u32.to_le_bytes());
            cmd.resize(72, 0);
            cmd
        };
        let mut lc_uuid = Vec::new();
        lc_uuid.extend(LC_UUID.to_le_bytes());
        lc_uuid.extend(24u32.to_le_bytes());
        lc_uuid.extend(uuid.as_bytes());
        let mut out = Vec::new();
        for word in [0xfeed_facf_u32, 0x0100_000c, 0, 2, 2, 96, 0, 0] {
            out.extend(word.to_le_bytes());
        }
        out.extend(segment);
        out.extend(lc_uuid);
        out
    }

    #[test]
    fn parses_macho_uuid_from_lc_uuid() {
        let arm = claude_uuid();
        let x86 = Uuid::from_u128(0x1111);
        assert_eq!(macho_uuids(&mut Cursor::new(thin_macho(arm))).unwrap(), vec![arm]);

        let slices = [thin_macho(x86), thin_macho(arm)];
        let mut fat = Vec::new();
        for word in [0xcafe_babe_u32, 2] {
            fat.extend(word.to_be_bytes());
        }
        let mut offset = 4096u32;
        for slice in &slices {
            for word in [0x0100_0007u32, 3, offset, u32::try_from(slice.len()).unwrap(), 12] {
                fat.extend(word.to_be_bytes());
            }
            offset += 4096;
        }
        for (i, slice) in slices.iter().enumerate() {
            fat.resize(4096 * (i + 1), 0);
            fat.extend(slice);
        }
        assert_eq!(macho_uuids(&mut Cursor::new(fat)).unwrap(), vec![x86, arm]);
        assert!(
            macho_uuids(&mut Cursor::new(b"#!/bin/sh\nexec claude\n".to_vec())).unwrap().is_empty()
        );
        assert!(macho_uuids(&mut Cursor::new(b"ab".to_vec())).unwrap().is_empty());
        assert!(macho_uuids(&mut Cursor::new(Vec::new())).unwrap().is_empty());
        let truncated = thin_macho(arm)[..20].to_vec();
        assert!(macho_uuids(&mut Cursor::new(truncated)).is_err());
        let mut truncated_fat = Vec::new();
        for word in [0xcafe_babe_u32, 2] {
            truncated_fat.extend(word.to_be_bytes());
        }
        assert!(macho_uuids(&mut Cursor::new(truncated_fat)).is_err());
    }

    #[test]
    fn parses_macho_uuid_from_dwarfdump_output() {
        let out = format!(
            "UUID: {CLAUDE_UUID} (arm64) /Users/u/.local/share/claude/versions/2.1.336\n\
             UUID: 00000000-0000-0000-0000-000000001111 (x86_64) /Users/u/.local/share/claude/versions/2.1.336\n"
        );
        assert_eq!(parse_dwarfdump_uuids(&out), vec![claude_uuid(), Uuid::from_u128(0x1111)]);
        assert!(parse_dwarfdump_uuids("error: no such file").is_empty());
    }

    #[test]
    fn only_private_and_link_local_addresses_are_the_local_network() {
        assert!(is_local_network(Ipv4Addr::new(192, 168, 1, 20).into()));
        assert!(is_local_network(Ipv4Addr::new(10, 0, 0, 5).into()));
        assert!(is_local_network(Ipv4Addr::new(169, 254, 3, 1).into()));
        assert!(is_local_network("fd00::1".parse::<Ipv6Addr>().unwrap().into()));
        assert!(!is_local_network(Ipv4Addr::new(1, 1, 1, 1).into()));
        assert!(!is_local_network(Ipv4Addr::LOCALHOST.into()));
    }
}
