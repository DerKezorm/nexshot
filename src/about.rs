//! What the About page lists: the libraries built into nexshot with their
//! licences, and the programs it calls. The tests below compare both lists
//! with `cargo metadata`, so a new or changed library shows up as a failure.

use crate::i18n::Text;

/// The libraries nexshot names in Cargo.toml, with their SPDX licence.
pub const LIBS: &[(&str, &str)] = &[
    ("ab_glyph", "Apache-2.0"),
    ("anyhow", "MIT OR Apache-2.0"),
    ("ashpd", "MIT"),
    ("chrono", "MIT OR Apache-2.0"),
    ("dirs", "MIT OR Apache-2.0"),
    ("env_logger", "MIT OR Apache-2.0"),
    ("fontdb", "MIT"),
    ("futures-util", "MIT OR Apache-2.0"),
    ("libc", "MIT OR Apache-2.0"),
    ("log", "MIT OR Apache-2.0"),
    ("png", "MIT OR Apache-2.0"),
    ("rqrr", "(MIT OR Apache-2.0) AND ISC"),
    ("serde", "MIT OR Apache-2.0"),
    ("serde_json", "MIT OR Apache-2.0"),
    ("smithay-client-toolkit", "MIT"),
    ("tiny-skia", "BSD-3-Clause"),
    ("toml", "MIT OR Apache-2.0"),
    ("ureq", "MIT OR Apache-2.0"),
    ("wayland-client", "MIT"),
    ("wayland-protocols", "MIT"),
    ("wayland-protocols-plasma", "MIT"),
    ("zbus", "MIT"),
];

/// Every licence the libraries above bring along, beyond their own.
pub const MORE: &[&str] = &[
    "BSD-2-Clause",
    "0BSD",
    "Zlib",
    "Unicode-3.0",
    "MPL-2.0",
    "CC0-1.0",
    "CDLA-Permissive-2.0",
    "MIT-0",
    "Unlicense",
    "LLVM-exception",
];

/// Programs nexshot starts when they are there; none of them is built in.
pub const PROGRAMS: &[(&str, &str, Text)] = &[
    ("Tesseract", "Apache-2.0", Text::ProgOcr),
    ("GStreamer", "LGPL-2.1-or-later", Text::ProgVideo),
    ("FFmpeg", "LGPL / GPL", Text::ProgVideo),
    ("Fontconfig", "MIT", Text::ProgFont),
];

/// "MIT OR Apache-2.0" reads as "MIT / Apache-2.0".
pub fn licence_name(spdx: &str) -> String {
    spdx.replace(" OR ", " / ")
}

/// The libraries grouped by licence, the largest group first.
pub fn groups() -> Vec<(String, Vec<&'static str>)> {
    let mut groups: Vec<(String, Vec<&'static str>)> = Vec::new();
    for (name, licence) in LIBS {
        let licence = licence_name(licence);
        match groups.iter_mut().find(|(l, _)| *l == licence) {
            Some((_, names)) => names.push(name),
            None => groups.push((licence, vec![name])),
        }
    }
    groups.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn metadata() -> serde_json::Value {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        // Only what is built here: packagers fetch no crates for other systems.
        let target = format!("{}-unknown-linux-gnu", std::env::consts::ARCH);
        let out = std::process::Command::new(cargo)
            .args(["metadata", "--format-version", "1", "--locked", "--offline", "--filter-platform", &target])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .expect("cargo metadata runs");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// The single licence ids in an SPDX expression.
    fn ids(expr: &str) -> Vec<String> {
        expr.replace(['(', ')', '/'], " ")
            .split_whitespace()
            .filter(|w| !matches!(*w, "OR" | "AND" | "WITH"))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn the_page_names_every_library_with_its_licence() {
        let m = metadata();
        let packages = m["packages"].as_array().unwrap();
        let by_id = |id: &serde_json::Value| packages.iter().find(|p| p["id"] == *id).unwrap();
        let root = packages.iter().find(|p| p["name"] == "nexshot").unwrap();
        let node = m["resolve"]["nodes"].as_array().unwrap().iter().find(|n| n["id"] == root["id"]).unwrap();
        let direct: BTreeSet<(String, String)> = node["deps"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|d| d["dep_kinds"].as_array().unwrap().iter().any(|k| k["kind"].is_null()))
            .map(|d| {
                let p = by_id(&d["pkg"]);
                (p["name"].as_str().unwrap().to_string(), p["license"].as_str().unwrap_or("?").to_string())
            })
            .collect();
        let listed: BTreeSet<(String, String)> = LIBS.iter().map(|(n, l)| (n.to_string(), l.to_string())).collect();
        assert_eq!(listed, direct, "about.rs LIBS must match Cargo.toml");
    }

    #[test]
    fn the_page_names_every_licence_the_libraries_bring() {
        let m = metadata();
        let used: BTreeSet<String> = m["packages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["name"] != "nexshot")
            .flat_map(|p| ids(p["license"].as_str().unwrap_or("NOASSERTION")))
            .collect();
        let own: BTreeSet<String> = LIBS.iter().flat_map(|(_, l)| ids(l)).collect();
        let more: BTreeSet<String> = MORE.iter().map(|s| s.to_string()).collect();
        let missing: Vec<_> = used.iter().filter(|l| !own.contains(*l) && !more.contains(*l)).collect();
        assert!(missing.is_empty(), "add to about.rs MORE: {missing:?}");
        let stale: Vec<_> = more.iter().filter(|l| !used.contains(*l) || own.contains(*l)).collect();
        assert!(stale.is_empty(), "no longer used, drop from about.rs MORE: {stale:?}");
    }

    #[test]
    fn groups_put_the_largest_licence_first() {
        let g = groups();
        assert_eq!(g[0].0, "MIT / Apache-2.0");
        assert_eq!(g.iter().map(|(_, n)| n.len()).sum::<usize>(), LIBS.len());
    }
}
