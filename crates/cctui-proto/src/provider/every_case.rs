use super::*;

/// The picker lists six providers in this order, each with its names, its family and whether it
/// signs in with a fixed key. An id nobody knows is its own name and counts as Anthropic's, one
/// that starts with `openai` as `OpenAI`'s, one that ends in `-compatible` has a fixed key. Bound:
/// the six, and every known start with every ending. Assumed: no id holds `openai` further in,
/// where the database column would still say `openai`.
#[test]
fn a_provider_has_one_family_one_name_and_one_kind_of_key() {
    use ProviderFamily::{Anthropic, Fireworks, Google, Openai};
    let compatible = "-compatible endpoint";
    let known = [
        ("anthropic", "Claude", "Claude (anthropic)", Anthropic, false),
        ("openai", "Codex", "Codex (openai)", Openai, false),
        ("anthropic-compatible", "Anthropic-compatible", "Anthropic", Anthropic, true),
        ("openai-compatible", "OpenAI-compatible", "OpenAI", Openai, true),
        ("fireworks", "Fireworks", "Fireworks", Fireworks, true),
        ("google", "Gemini", "Gemini (google)", Google, true),
    ]
    .map(|(id, label, picker, family, static_credential)| ProviderInfo {
        id: id.into(),
        label: label.into(),
        picker_label: if id.contains("-compatible") {
            format!("{picker}{compatible}")
        } else {
            picker.into()
        },
        family,
        static_credential,
    });
    assert_eq!(provider_kinds(), known);
    let mut cases = 0;
    for start in ["", "anthropic", "openai", "fireworks", "google", "mystery"] {
        for end in ["", "-compatible", "-compatible-2", "2", " "] {
            cases += 1;
            let id = format!("{start}{end}");
            let info = known.iter().find(|p| p.id == id);
            let family = if start == "openai" { Openai } else { Anthropic };
            assert_eq!(provider_family(&id), info.map_or(family, |p| p.family), "{id}");
            assert_eq!(provider_label(&id), info.map_or(&id, |p| &p.label).as_str());
            let fixed = info.map_or(end == "-compatible", |p| p.static_credential);
            assert_eq!(is_static_credential(&id), fixed, "{id}");
        }
    }
    println!("akashi: {{\"cases\": {}, \"complete\": true}}", cases + known.len());
}
