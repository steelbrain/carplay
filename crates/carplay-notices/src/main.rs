//! Writes the third-party notices that go with a release binary: the licence files of every
//! Rust crate linked into `carplay` for one target, and the licence texts of the C libraries
//! linked with it (given with `--extra`). Reads `cargo metadata`; prints to stdout.
//!
//! ```text
//! carplay-notices --target x86_64-unknown-linux-gnu --features vendored \
//!     --extra "FFmpeg 9.0.2 ...=/tmp/ffmpeg-9.0.2/COPYING.LGPLv2.1" \
//!     --extra "SDL 2 ...=crate:sdl2-sys/SDL/LICENSE.txt" > NOTICES.txt
//! ```
//!
//! An `--extra` file named `crate:NAME/PATH` is read from the package of linked crate NAME,
//! for the source of a C library a `-sys` crate bundles.
//!
//! Crates that only run while building (build dependencies, procedural macros) are left
//! out; so is the workspace's own code.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, bail};
use serde_json::Value;

/// The package whose binary the notices are for.
const ROOT: &str = "carplay";

struct Args {
    target: String,
    features: Option<String>,
    /// Sections before the crates: a title and the file with the licence text.
    extras: Vec<(String, String)>,
}

fn main() -> Result<()> {
    let args = parse_args(std::env::args().skip(1))?;
    let metadata = cargo_metadata(&args)?;
    let crates = linked_crates(&metadata, ROOT)?;
    let mut out = String::new();
    write_header(&mut out, &args.target);
    for (title, file) in &args.extras {
        let (path, from) = extra_path(file, &crates)?;
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let title = match from {
            Some(from) => format!("{title}\n(from {from})"),
            None => title.clone(),
        };
        section(&mut out, &title, &text);
    }
    let crates: Vec<Crate> = crates
        .iter()
        .map(|p| Crate::read(p))
        .collect::<Result<_>>()?;
    write_crates(&mut out, &crates);
    print!("{out}");
    Ok(())
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args> {
    let mut target = None;
    let mut features = None;
    let mut extras = Vec::new();
    while let Some(arg) = args.next() {
        let mut value = || args.next().with_context(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--target" => target = Some(value()?),
            "--features" => features = Some(value()?),
            "--extra" => {
                let extra = value()?;
                let (title, path) = extra.rsplit_once('=').context("--extra is TITLE=FILE")?;
                extras.push((title.to_owned(), path.to_owned()));
            }
            _ => bail!(
                "unknown argument {arg}; usage: --target TRIPLE [--features F] [--extra TITLE=FILE]..."
            ),
        }
    }
    Ok(Args {
        target: target.context("--target is required")?,
        features,
        extras,
    })
}

/// Where an `--extra` file is: a path, or `crate:NAME/PATH` inside the package of linked
/// crate NAME (then also says which, e.g. `sdl2-sys 0.39.0, SDL/LICENSE.txt`).
fn extra_path(file: &str, crates: &[&Value]) -> Result<(PathBuf, Option<String>)> {
    let Some(spec) = file.strip_prefix("crate:") else {
        return Ok((PathBuf::from(file), None));
    };
    let (name, relative) = spec
        .split_once('/')
        .with_context(|| format!("{file}: expected crate:NAME/PATH"))?;
    let package = crates
        .iter()
        .find(|p| p["name"] == name)
        .with_context(|| format!("{file}: {name} is not linked into {ROOT}"))?;
    let dir = package["manifest_path"]
        .as_str()
        .and_then(|m| Path::new(m).parent())
        .with_context(|| format!("{name} has no manifest path"))?;
    let version = package["version"].as_str().unwrap_or("?");
    Ok((
        dir.join(relative),
        Some(format!("{name} {version}, {relative}")),
    ))
}

/// `cargo metadata` for the workspace, resolved for `args.target` with `args.features`.
fn cargo_metadata(args: &Args) -> Result<Value> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../carplay/Cargo.toml");
    let mut command = Command::new(cargo);
    command
        .args([
            "metadata",
            "--format-version",
            "1",
            "--locked",
            "--filter-platform",
        ])
        .arg(&args.target)
        .arg("--manifest-path")
        .arg(manifest);
    if let Some(features) = &args.features {
        command.args(["--features", features]);
    }
    let output = command.output().context("running cargo metadata")?;
    if !output.status.success() {
        bail!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    serde_json::from_slice(&output.stdout).context("parsing cargo metadata")
}

/// The packages linked into `root`'s binary, by name: its normal dependencies, followed
/// through workspace members, leaving out procedural macros (they run in the compiler),
/// optional dependencies no enabled feature turns on ([`turned_on`]) and the workspace's
/// own packages.
fn linked_crates<'a>(metadata: &'a Value, root: &str) -> Result<Vec<&'a Value>> {
    let packages: BTreeMap<&str, &Value> = metadata["packages"]
        .as_array()
        .context("no packages")?
        .iter()
        .filter_map(|p| Some((p["id"].as_str()?, p)))
        .collect();
    let members: BTreeSet<&str> = metadata["workspace_members"]
        .as_array()
        .context("no workspace members")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let nodes: BTreeMap<&str, &Value> = metadata["resolve"]["nodes"]
        .as_array()
        .context("no dependency graph")?
        .iter()
        .filter_map(|n| Some((n["id"].as_str()?, n)))
        .collect();
    let root_id = members
        .iter()
        .copied()
        .find(|id| packages.get(id).is_some_and(|p| p["name"] == root))
        .with_context(|| format!("{root} is not in the workspace"))?;

    let mut seen = BTreeSet::from([root_id]);
    let mut queue = VecDeque::from([root_id]);
    let mut linked = Vec::new();
    while let Some(id) = queue.pop_front() {
        let (Some(node), Some(parent)) = (nodes.get(id), packages.get(id)) else {
            continue;
        };
        let features: BTreeSet<&str> = node["features"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        for dep in node["deps"].as_array().into_iter().flatten() {
            let normal = dep["dep_kinds"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|kind| kind["kind"].is_null());
            let Some(dep_id) = dep["pkg"].as_str() else {
                continue;
            };
            let Some(package) = packages.get(dep_id) else {
                continue;
            };
            if !normal || !turned_on(parent, &features, package) || !seen.insert(dep_id) {
                continue;
            }
            if is_proc_macro(package) {
                continue;
            }
            queue.push_back(dep_id);
            if !members.contains(dep_id) {
                linked.push(*package);
            }
        }
    }
    linked.sort_by(|a, b| {
        (a["name"].as_str(), a["version"].as_str())
            .cmp(&(b["name"].as_str(), b["version"].as_str()))
    });
    Ok(linked)
}

/// Whether `parent`, built with `features`, uses its dependency `dep`. An optional one is
/// used only when an enabled feature turns it on (`dep:name` or `name/feature`): the graph
/// `cargo metadata` gives also has the optional dependencies that only a weak feature
/// (`name?/feature`) names, which the build leaves out.
fn turned_on(parent: &Value, features: &BTreeSet<&str>, dep: &Value) -> bool {
    let declared: Vec<&Value> = parent["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["kind"].is_null() && d["name"] == dep["name"])
        .collect();
    if declared.is_empty() || declared.iter().any(|d| d["optional"] != true) {
        return true;
    }
    let enabled: Vec<&str> = features
        .iter()
        .flat_map(|feature| {
            parent["features"][*feature]
                .as_array()
                .into_iter()
                .flatten()
        })
        .filter_map(Value::as_str)
        .collect();
    declared.iter().any(|d| {
        let Some(key) = d["rename"].as_str().or_else(|| d["name"].as_str()) else {
            return true;
        };
        enabled.iter().any(|value| {
            value.strip_prefix("dep:") == Some(key)
                || value
                    .strip_prefix(key)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    })
}

fn is_proc_macro(package: &Value) -> bool {
    package["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|target| {
            target["kind"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|kind| kind == "proc-macro")
        })
}

/// Licence files: name and text.
type Files = [(String, String)];

/// A crate and the licence files in its package.
struct Crate {
    /// `name version`.
    label: String,
    /// The SPDX expression from its manifest, or "not stated".
    license: String,
    /// Its manifest's authors.
    authors: Vec<String>,
    /// File name and text, by file name.
    files: Vec<(String, String)>,
}

impl Crate {
    fn read(package: &Value) -> Result<Self> {
        let name = package["name"].as_str().unwrap_or("?");
        let version = package["version"].as_str().unwrap_or("?");
        let manifest = package["manifest_path"]
            .as_str()
            .with_context(|| format!("{name} has no manifest path"))?;
        let dir = Path::new(manifest).parent().context("manifest path")?;
        let mut paths: BTreeSet<PathBuf> = std::fs::read_dir(dir)
            .with_context(|| format!("listing {}", dir.display()))?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| path.is_file() && path.file_name().is_some_and(is_licence_name))
            .collect();
        if let Some(file) = package["license_file"].as_str() {
            paths.insert(dir.join(file));
        }
        let mut files = Vec::new();
        for path in paths {
            let bytes =
                std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            files.push((name, String::from_utf8_lossy(&bytes).trim_end().to_owned()));
        }
        Ok(Self {
            label: format!("{name} {version}"),
            license: package["license"]
                .as_str()
                .unwrap_or("not stated")
                .to_owned(),
            authors: package["authors"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a.as_str().map(str::to_owned))
                .collect(),
            files,
        })
    }
}

/// LICENSE, LICENSE-MIT, LICENCE.txt, COPYING, NOTICE, COPYRIGHT, UNLICENSE and the like.
fn is_licence_name(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_uppercase();
    [
        "LICENSE",
        "LICENCE",
        "COPYING",
        "NOTICE",
        "COPYRIGHT",
        "UNLICENSE",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix))
}

fn write_header(out: &mut String, target: &str) {
    let _ = writeln!(
        out,
        "Third-party software in carplay ({target})\n\n\
         This program contains the software below. Each part is listed with the licence it \
         is used under\nand that licence's text, as the authors ship it."
    );
}

fn section(out: &mut String, title: &str, text: &str) {
    let rule = "=".repeat(78);
    let _ = write!(out, "\n{rule}\n{title}\n{rule}\n\n{}\n", text.trim_end());
}

/// The crates, grouped by identical licence files (most Apache-2.0 texts are the same),
/// each group under the crates that ship it.
fn write_crates(out: &mut String, crates: &[Crate]) {
    let mut groups: Vec<(&Files, Vec<&Crate>)> = Vec::new();
    for krate in crates {
        let texts: Vec<&str> = krate.files.iter().map(|(_, t)| t.as_str()).collect();
        match groups.iter_mut().find(|(files, _)| {
            files.len() == texts.len() && files.iter().zip(&texts).all(|((_, a), b)| a == b)
        }) {
            Some((_, members)) => members.push(krate),
            None => groups.push((&krate.files, vec![krate])),
        }
    }
    for (files, members) in groups {
        let mut title = String::new();
        for krate in &members {
            let _ = write!(title, "{} ({})", krate.label, krate.license);
            // Without a licence file, the authors stand in for its copyright line.
            if files.is_empty() && !krate.authors.is_empty() {
                let _ = write!(title, ", by {}", krate.authors.join(", "));
            }
            title.push('\n');
        }
        let mut text = String::new();
        if files.is_empty() {
            text.push_str(
                "These packages ship no licence file. Their manifests state the licences and \
                 authors above;\nthe texts of those licences appear with other parts of this \
                 file.",
            );
        }
        for (name, body) in files {
            let _ = write!(text, "--- {name} ---\n\n{body}\n\n");
        }
        section(out, title.trim_end(), &text);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn package(id: &str, name: &str, kinds: &[&str]) -> Value {
        json!({
            "id": id,
            "name": name,
            "version": "1.0.0",
            "license": "MIT",
            "manifest_path": format!("/nowhere/{name}/Cargo.toml"),
            "targets": [{ "kind": kinds }],
        })
    }

    fn dep(pkg: &str, kind: Option<&str>) -> Value {
        json!({ "pkg": pkg, "dep_kinds": [{ "kind": kind, "target": null }] })
    }

    #[test]
    fn only_what_the_binary_links_is_listed() {
        let metadata = json!({
            "workspace_members": ["root", "member"],
            "packages": [
                package("root", "carplay", &["bin"]),
                package("member", "carplay-media", &["lib"]),
                package("a", "linked-directly", &["lib"]),
                package("b", "through-a-member", &["lib"]),
                package("c", "through-a-crate", &["lib"]),
                package("m", "a-macro", &["proc-macro"]),
                package("mdep", "only-the-macro-uses", &["lib"]),
                package("d", "dev-only", &["lib"]),
                package("bd", "build-only", &["lib"]),
            ],
            "resolve": { "nodes": [
                { "id": "root", "deps": [
                    dep("member", None), dep("a", None), dep("m", None),
                    dep("d", Some("dev")), dep("bd", Some("build")),
                ]},
                { "id": "member", "deps": [dep("b", None)] },
                { "id": "a", "deps": [dep("c", None)] },
                { "id": "m", "deps": [dep("mdep", None)] },
                { "id": "b", "deps": [dep("a", None)] },
            ]},
        });
        let names: Vec<&str> = linked_crates(&metadata, "carplay")
            .unwrap()
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        assert_eq!(
            names,
            ["linked-directly", "through-a-crate", "through-a-member"]
        );
    }

    /// `cargo metadata`'s graph has an edge for every optional dependency a weak feature
    /// (`name?/feature`) names, though the build leaves it out.
    #[test]
    fn optional_dependencies_count_when_a_feature_turns_them_on() {
        let optional = |name: &str, rename: Option<&str>| json!({ "name": name, "kind": null, "optional": true, "rename": rename });
        let mut parent = package("p", "parent", &["lib"]);
        parent["dependencies"] = json!([
            optional("weak-only", None),
            optional("by-dep", None),
            optional("by-feature", None),
            optional("renamed", Some("alias")),
            optional("not-enabled", None),
            { "name": "required", "kind": null, "optional": false, "rename": null },
        ]);
        parent["features"] = json!({
            "std": ["weak-only?/std", "dep:by-dep"],
            "extra": ["by-feature/extra", "alias/x"],
            "unused": ["dep:not-enabled"],
        });
        let metadata = json!({
            "workspace_members": ["root"],
            "packages": [
                package("root", "carplay", &["bin"]),
                parent,
                package("w", "weak-only", &["lib"]),
                package("d", "by-dep", &["lib"]),
                package("f", "by-feature", &["lib"]),
                package("r", "renamed", &["lib"]),
                package("n", "not-enabled", &["lib"]),
                package("q", "required", &["lib"]),
            ],
            "resolve": { "nodes": [
                { "id": "root", "deps": [dep("p", None)] },
                { "id": "p", "features": ["extra", "std"], "deps": [
                    dep("w", None), dep("d", None), dep("f", None), dep("r", None),
                    dep("n", None), dep("q", None),
                ]},
            ]},
        });
        let names: Vec<&str> = linked_crates(&metadata, "carplay")
            .unwrap()
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        assert_eq!(
            names,
            ["by-dep", "by-feature", "parent", "renamed", "required"]
        );
    }

    #[test]
    fn identical_licence_texts_are_written_once() {
        let apache = ("LICENSE-APACHE".to_owned(), "Apache text".to_owned());
        let krate = |label: &str, files: Vec<(String, String)>| Crate {
            label: label.to_owned(),
            license: "MIT OR Apache-2.0".to_owned(),
            authors: vec!["Jane <jane@example.org>".to_owned()],
            files,
        };
        let crates = [
            krate("a 1.0.0", vec![apache.clone()]),
            krate(
                "b 2.0.0",
                vec![("LICENSE".to_owned(), "MIT, Jane".to_owned())],
            ),
            krate("c 3.0.0", vec![apache]),
            krate("d 4.0.0", Vec::new()),
        ];
        let mut out = String::new();
        write_crates(&mut out, &crates);
        assert_eq!(out.matches("Apache text").count(), 1, "{out}");
        assert!(out.contains("a 1.0.0 (MIT OR Apache-2.0)\nc 3.0.0 (MIT OR Apache-2.0)\n"));
        assert!(out.contains("--- LICENSE ---\n\nMIT, Jane"));
        assert!(out.contains("d 4.0.0 (MIT OR Apache-2.0), by Jane <jane@example.org>\n====="));
        assert!(out.contains("ship no licence file"));
    }

    #[test]
    fn licence_file_names() {
        for name in [
            "LICENSE",
            "LICENSE-MIT",
            "license.txt",
            "COPYING",
            "NOTICE",
            "UNLICENSE",
        ] {
            assert!(is_licence_name(std::ffi::OsStr::new(name)), "{name}");
        }
        for name in ["README.md", "Cargo.toml", "src"] {
            assert!(!is_licence_name(std::ffi::OsStr::new(name)), "{name}");
        }
    }
}
