/// `CCTUI_PREVIEW_HOST` pattern split around its `{id}` placeholder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewHost {
    prefix: String,
    suffix: String,
}

impl PreviewHost {
    pub fn parse(pattern: &str) -> anyhow::Result<Self> {
        let pattern = pattern.trim().to_ascii_lowercase();
        let Some((prefix, suffix)) = pattern.split_once("{id}") else {
            anyhow::bail!("CCTUI_PREVIEW_HOST must contain one `{{id}}` placeholder");
        };
        if suffix.contains("{id}") {
            anyhow::bail!("CCTUI_PREVIEW_HOST must contain `{{id}}` exactly once");
        }
        if suffix.is_empty() {
            anyhow::bail!("CCTUI_PREVIEW_HOST needs a suffix after `{{id}}` (a domain)");
        }
        if prefix.contains('/') || suffix.contains('/') || pattern.contains(':') {
            anyhow::bail!(
                "CCTUI_PREVIEW_HOST is a bare host pattern, without scheme or port; the port is \
                 taken from CCTUI_EXTERNAL_URL"
            );
        }
        Ok(Self { prefix: prefix.to_owned(), suffix: suffix.to_owned() })
    }

    /// The preview id embedded in a `Host` header value, ignoring any port.
    #[must_use]
    pub fn id_from_host(&self, host: &str) -> Option<String> {
        self.label(host).filter(|id| is_preview_id(id))
    }

    /// Whether `host` has the pattern's shape, whatever stands in for `{id}`.
    #[must_use]
    pub fn matches_host(&self, host: &str) -> bool {
        self.label(host).is_some()
    }

    fn label(&self, host: &str) -> Option<String> {
        let host = host.trim().to_ascii_lowercase();
        let host = host.rsplit_once(':').map_or(host.as_str(), |(h, port)| {
            if port.chars().all(|c| c.is_ascii_digit()) { h } else { host.as_str() }
        });
        let label = host.strip_prefix(&self.prefix)?.strip_suffix(&self.suffix)?;
        (!label.is_empty()).then(|| label.to_owned())
    }

    #[must_use]
    pub fn host_for(&self, id: &str) -> String {
        format!("{}{id}{}", self.prefix, self.suffix)
    }
}

#[must_use]
pub fn is_preview_id(id: &str) -> bool {
    id.len() >= 16 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::PreviewHost;

    #[test]
    fn any_label_in_the_id_slot_matches_the_pattern_but_only_ids_extract() {
        let host = PreviewHost::parse("{id}.cctui.example.test").unwrap();
        assert!(host.matches_host("zz-nonexistent.cctui.example.test"));
        assert!(host.matches_host("ZZ.cctui.example.test:443"));
        assert_eq!(host.id_from_host("zz-nonexistent.cctui.example.test"), None);
        assert!(host.matches_host("abcdefghijklmnop.cctui.example.test"));
        assert_eq!(
            host.id_from_host("abcdefghijklmnop.cctui.example.test").as_deref(),
            Some("abcdefghijklmnop")
        );
        assert!(!host.matches_host("cctui.example.test"));
        assert!(!host.matches_host(".cctui.example.test"));
        assert!(!host.matches_host("zz.cctui.example.test.evil"));
        assert!(!host.matches_host("other.example.test"));
    }
}
