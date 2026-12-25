use super::*;

/// What needs machines.
const ON_MACHINES: [Feature; 5] =
    [Feature::Files, Feature::Uploads, Feature::Drafts, Feature::Profiles, Feature::Terminal];

/// A listed feature is as listed, any other as the default says; what needs machines goes off with
/// them, and is refused when it is listed as on. Every way to list, or not list, machines, what
/// needs them, and one feature that stands alone, under both defaults; each other feature alone.
#[test]
fn a_feature_file_switches_what_it_lists() {
    let mut cases = 0;
    let alone = || Feature::ALL.into_iter().filter(|f| !ON_MACHINES.contains(f));
    let mut files: Vec<Vec<Feature>> = alone().map(|f| vec![f]).collect();
    files.push([Feature::MachineSpawn, Feature::Voice].into_iter().chain(ON_MACHINES).collect());
    for listable in &files {
        for picked in 0..3_usize.pow(u32::try_from(listable.len()).unwrap()) {
            let listed: Vec<(Feature, bool)> = (0_u32..)
                .zip(listable)
                .map(|(i, f)| (*f, picked / 3_usize.pow(i) % 3))
                .filter(|(_, how)| *how > 0)
                .map(|(f, how)| (f, how == 1))
                .collect();
            for default in [None, Some(true), Some(false)] {
                cases += 1;
                let mut text = default.map_or_else(String::new, |on| format!("default = {on}\n"));
                text.push_str("[features]\n");
                for (feature, on) in &listed {
                    text.push_str(feature.name());
                    text.push_str(if *on { " = true\n" } else { " = false\n" });
                }
                let got = toml::from_str::<FeatureFile>(&text).unwrap().resolve();

                let says = |f: Feature| listed.iter().find(|(l, _)| *l == f).map(|(_, on)| *on);
                let otherwise = default != Some(false);
                let asked = |f: Feature| says(f).unwrap_or(otherwise);
                let machines = asked(Feature::MachineSpawn);
                let orphans = || ON_MACHINES.into_iter().filter(|f| !machines && asked(*f));
                if let Some(feature) = orphans().find(|f| says(*f) == Some(true)) {
                    let Err(FeatureFileError::Unmet { requires, .. }) = &got else {
                        panic!("{feature} without machines: {got:?} for {text}")
                    };
                    assert_eq!(*requires, Feature::MachineSpawn, "{text}");
                    let said = got.unwrap_err().to_string();
                    let named = ON_MACHINES.iter().any(|f| said.contains(&format!("`{f}`")));
                    assert!(named && said.contains("`machine_spawn`"), "{said}");
                    continue;
                }
                let got = got.unwrap();
                let on = |f: &Feature| asked(*f) && !orphans().any(|orphan| orphan == *f);
                let (want, off): (Vec<_>, Vec<_>) = Feature::ALL.into_iter().partition(on);
                assert_eq!(got.set.enabled().collect::<Vec<_>>(), want, "{text}");
                assert_eq!(got.set.disabled().collect::<Vec<_>>(), off, "{text}");
                assert_eq!(got.set.is_all(), off.is_empty(), "{text}");
                let forced: Vec<_> = orphans().map(|f| (f, Feature::MachineSpawn)).collect();
                assert_eq!(got.forced_off, forced, "{text}");
                let names =
                    |of: &[Feature]| of.iter().map(|f| f.name()).collect::<Vec<_>>().join(",");
                let line = format!("on=[{}] off=[{}]", names(&want), names(&off));
                assert_eq!(got.set.to_string(), line);
                for feature in Feature::ALL {
                    assert_eq!(got.set.allows(Some(feature)), want.contains(&feature), "{text}");
                }
                assert!(got.set.allows(None), "the core is always there");
            }
        }
    }
    println!("akashi: {{\"cases\": {cases}, \"complete\": true}}");
}

/// What the file does not know stops the start and is named: a misspelt feature or key, a value
/// that is no switch.
#[test]
fn a_feature_file_with_a_mistake_is_refused() {
    for (text, named) in [
        ("[features]\nteleport = false", "unknown feature `teleport`"),
        ("[features]\nVoice = false", "unknown feature `Voice`"),
        ("defaults = false", "defaults"),
        ("[feature]\nvoice = false", "feature"),
        ("[features]\nvoice = \"off\"", "invalid type"),
        ("[features]\nvoice = 0", "invalid type"),
        ("default = 1", "invalid type"),
    ] {
        let read = toml::from_str::<FeatureFile>(text).map_err(|e| e.to_string());
        let said = read.and_then(|f| f.resolve().map_err(|e| e.to_string())).unwrap_err();
        assert!(said.contains(named), "{said}");
    }
    assert_eq!(FeatureFile::default(), toml::from_str("").unwrap());
}
