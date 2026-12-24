/// Env keys are shell variable names; the server rejects anything else.
#[must_use]
pub fn env_key_valid(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else { return false };
    (first.is_ascii_uppercase() || first == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_keys_follow_the_shell_variable_shape() {
        for ok in ["A", "_", "GH_TOKEN", "A1", "_A_1"] {
            assert!(env_key_valid(ok), "{ok} should be valid");
        }
        for bad in ["", "1A", "a", "gh_token", "GH-TOKEN", "GH TOKEN", "GH.TOKEN"] {
            assert!(!env_key_valid(bad), "{bad} should be invalid");
        }
    }
}
