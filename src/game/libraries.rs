use crate::profile::{LibraryKind, OsName, ProfileLibrary, RuleAction};

fn architecture(value: &str) -> &str {
    match value {
        "amd64" | "x64" | "x86_64" => "x86_64",
        "x32" | "x86" | "ia32" | "i386" | "i686" => "x86",
        "arm64" | "aarch64" => "aarch64",
        "arm32" | "arm" => "arm",
        other => other,
    }
}

pub fn matches(library: &ProfileLibrary) -> bool {
    let mut allowed = true;
    // Match the legacy ordered rule semantics, including an absent rules list.
    if let Some(rules) = &library.rules {
        for rule in rules {
            let matched = rule.os.as_ref().is_none_or(|os| {
                let platform = match os.name {
                    OsName::Windows => cfg!(windows),
                    OsName::Linux => cfg!(target_os = "linux"),
                    OsName::Osx => cfg!(target_os = "macos"),
                };
                platform
                    && os
                        .arch
                        .as_ref()
                        .is_none_or(|a| architecture(a) == architecture(std::env::consts::ARCH))
                // Legacy does not evaluate os.version expressions.
            });
            allowed = match rule.action {
                RuleAction::Allow => matched,
                RuleAction::Disallow => !matched,
            };
        }
    }
    if !allowed {
        return false;
    }
    if matches!(library.kind, LibraryKind::Native) {
        let path = library.path.to_lowercase();
        if let Some((_, classifier)) = path.rsplit_once("natives-") {
            if let Some(classifier) = classifier.strip_suffix(".jar") {
                let (os, arch) = classifier.split_once('-').unwrap_or((classifier, ""));
                let os_match = match os {
                    "windows" => cfg!(windows),
                    "linux" => cfg!(target_os = "linux"),
                    "macos" | "osx" => cfg!(target_os = "macos"),
                    _ => true,
                };
                return os_match
                    && (arch.is_empty()
                        || architecture(arch) == architecture(std::env::consts::ARCH));
            }
        }
    }
    true
}
