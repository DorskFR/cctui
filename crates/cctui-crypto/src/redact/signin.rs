//! Sign-in URLs of known providers: their PKCE and client parameters are
//! public by design, so the high-entropy detectors leave them alone.

use super::floor_boundary;

const SCHEME: &str = "https://";

const ALLOWED: &[(&str, &str)] = &[
    ("claude.com", "/cai/oauth/authorize"),
    ("claude.ai", "/oauth/authorize"),
    ("platform.claude.com", "/oauth/authorize"),
    ("console.anthropic.com", "/oauth/authorize"),
    ("auth.openai.com", "/oauth/authorize"),
    ("github.com", "/login/device"),
    ("github.com", "/login/oauth/authorize"),
];

const EXEMPT_PARAMS: &[&str] = &["code_challenge", "state", "client_id", "redirect_uri", "scope"];

const LOOKBACK: usize = 4096;

#[must_use]
pub const fn is_url_char(c: u8) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            b'-' | b'.'
                | b'_'
                | b'~'
                | b':'
                | b'/'
                | b'?'
                | b'#'
                | b'@'
                | b'!'
                | b'$'
                | b'&'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b'%'
        )
}

#[must_use]
pub fn is_sign_in_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix(SCHEME) else { return false };
    let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let host = &rest[..host_end];
    let path = &rest[host_end..];
    let path = &path[..path.find(['?', '#']).unwrap_or(path.len())];
    ALLOWED.iter().any(|(h, p)| {
        host.eq_ignore_ascii_case(h)
            && path.strip_prefix(p).is_some_and(|tail| tail.is_empty() || tail == "/")
    })
}

#[must_use]
pub fn sign_in_urls(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find(SCHEME) {
        let start = from + at;
        let end = url_end(bytes, start);
        let url = text[start..end].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        if is_sign_in_url(url) {
            out.push(url);
        }
        from = end.max(start + SCHEME.len());
    }
    out
}

fn url_end(bytes: &[u8], from: usize) -> usize {
    bytes[from..].iter().position(|&c| !is_url_char(c)).map_or(bytes.len(), |n| from + n)
}

pub fn in_public_oauth_param(hay: &str, start: usize, end: usize) -> bool {
    let lo = floor_boundary(hay, start.saturating_sub(LOOKBACK));
    let Some(at) = hay[lo..start].rfind(SCHEME) else { return false };
    let url_start = lo + at;
    let bytes = hay.as_bytes();
    if !bytes[url_start..start].iter().all(|&c| is_url_char(c)) {
        return false;
    }
    let url_end = url_end(bytes, start);
    if end > url_end || !is_sign_in_url(&hay[url_start..url_end]) {
        return false;
    }
    let url = &hay[url_start..url_end];
    let (start, end) = (start - url_start, end - url_start);
    let Some(query) = url.find('?') else { return false };
    if start <= query {
        return false;
    }
    let seg_start = url[..start].rfind(['?', '&']).map_or(query, |i| i) + 1;
    let seg_end = url[seg_start..].find(['&', '#']).map_or(url.len(), |i| seg_start + i);
    let Some(eq) = url[seg_start..seg_end].find('=') else { return false };
    let name = &url[seg_start..seg_start + eq];
    start > seg_start + eq && end <= seg_end && EXEMPT_PARAMS.contains(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUTHORIZE: &str = "https://claude.com/cai/oauth/authorize?code=true&client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e&response_type=code&redirect_uri=https%3A%2F%2Fplatform.claude.com%2Foauth%2Fcode%2Fcallback&scope=org%3Acreate_api_key+user%3Aprofile&code_challenge=Xk3vQ9pLm2RtYw8ZbNc4HdFg7JsKe1UaVo6IqTxyPz0&code_challenge_method=S256&state=Qm8vT2xRk9LpWn3ZcYb7HdFs4JgKe1UaVo6IqTxyPzA";

    #[test]
    fn allow_listed_hosts_and_paths_are_sign_in_urls() {
        assert!(is_sign_in_url(AUTHORIZE));
        assert!(is_sign_in_url("https://github.com/login/device"));
        assert!(is_sign_in_url("https://auth.openai.com/oauth/authorize?client_id=x"));
        assert!(is_sign_in_url("https://platform.claude.com/oauth/authorize?x=1"));
    }

    #[test]
    fn other_hosts_paths_and_schemes_are_not() {
        assert!(!is_sign_in_url("http://claude.com/cai/oauth/authorize?x=1"));
        assert!(!is_sign_in_url("https://claude.com.evil.example/cai/oauth/authorize"));
        assert!(!is_sign_in_url("https://evil.example/?u=https://claude.com/cai/oauth/authorize"));
        assert!(!is_sign_in_url("https://claude.com/cai/oauth/authorizex"));
        assert!(!is_sign_in_url("https://user@claude.com/cai/oauth/authorize"));
        assert!(!is_sign_in_url("https://github.com/settings/tokens"));
    }

    #[test]
    fn sign_in_urls_are_found_in_prose_without_trailing_punctuation() {
        let text = format!("Browser didn't open? Use the URL below to sign in:\n\n{AUTHORIZE}.\n");
        assert_eq!(sign_in_urls(&text), vec![AUTHORIZE]);
        assert!(sign_in_urls("see https://example.com/oauth/authorize?x=1").is_empty());
    }

    fn span_of(hay: &str, needle: &str) -> (usize, usize) {
        let start = hay.find(needle).unwrap();
        (start, start + needle.len())
    }

    #[test]
    fn public_oauth_params_of_a_sign_in_url_are_exempt() {
        let hay = format!("open {AUTHORIZE} now");
        for v in [
            "Xk3vQ9pLm2RtYw8ZbNc4HdFg7JsKe1UaVo6IqTxyPz0",
            "Qm8vT2xRk9LpWn3ZcYb7HdFs4JgKe1UaVo6IqTxyPzA",
        ] {
            let (s, e) = span_of(&hay, v);
            assert!(in_public_oauth_param(&hay, s, e), "{v}");
        }
    }

    #[test]
    fn other_params_and_other_hosts_are_not_exempt() {
        let secret = "Xk3vQ9pLm2RtYw8ZbNc4HdFg7JsKe1UaVo6IqTxyPz0";
        for url in [
            format!("https://claude.com/cai/oauth/authorize?code={secret}"),
            format!("https://evil.example/oauth/authorize?code_challenge={secret}"),
            format!("https://claude.com/cai/oauth/authorize/{secret}?state=x"),
        ] {
            let (s, e) = span_of(&url, secret);
            assert!(!in_public_oauth_param(&url, s, e), "{url}");
        }
    }
}
