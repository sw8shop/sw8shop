//! Writes the licence file of a package: our own licence, what the file held before, and the texts of the
//! crates in the program:
//!   sw8-notices <file> <target triple> <folder of the program's Cargo.toml>...
//! It reads cargo's own data. A library that a script puts into an addon has its text in the addon's
//! package/LICENSES.txt.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

/// For a crate that brings no text of its own. The first one that its licence names counts: Apache-2.0 asks
/// for no copyright line, which such a crate does not have either.
const STANDARD: [(&str, &str); 4] = [
    ("Apache-2.0", include_str!("../texts/Apache-2.0.txt")),
    ("MIT", include_str!("../texts/MIT.txt")),
    ("Zlib", include_str!("../texts/Zlib.txt")),
    ("Unlicense", include_str!("../texts/Unlicense.txt")),
];

/// Of sw8shop and its official addons.
const OURS: &str = include_str!("../../../LICENSE");

/// What the build script of libghostty-vt-sys downloads and links.
const GHOSTTY: &str = include_str!("../texts/ghostty.txt");

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [file, triple, folders @ ..] = args.as_slice() else {
        bail!("usage: sw8-notices FILE TRIPLE FOLDER...")
    };
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut texts = Texts::new();
    for folder in folders {
        let output = Command::new(&cargo)
            .args([
                "metadata",
                "--locked",
                "--format-version",
                "1",
                "--filter-platform",
                triple,
                "--manifest-path",
            ])
            .arg(Path::new(folder).join("Cargo.toml"))
            .stderr(std::process::Stdio::inherit())
            .output()?;
        ensure!(output.status.success(), "cargo metadata failed for {folder}");
        collect(&serde_json::from_slice(&output.stdout)?, &mut texts)?;
    }
    let ghostty =
        texts.values().any(|(titles, _)| titles.iter().any(|title| title.starts_with("libghostty-vt-sys ")));
    let mut sections: Vec<_> = texts.into_values().collect();
    sections.sort();
    let by_hand = match std::fs::read_to_string(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        text => text?.replace('\r', ""),
    };
    let mut out = File::create(file)?;
    write!(out, "{OURS}\nIt also contains the work of others, under the licences below.\n\n{by_hand}\n")?;
    writeln!(
        out,
        "The Rust crates in this program. The source of each is at https://crates.io/crates/NAME/VERSION.\n"
    )?;
    let line = "=".repeat(100);
    for (titles, text) in sections {
        let titles = titles.into_iter().collect::<Vec<_>>().join("\n");
        write!(out, "{line}\n{titles}\n{line}\n\n{}\n\n", text.trim_matches('\n'))?;
    }
    if ghostty {
        out.write_all(GHOSTTY.as_bytes())?;
    }
    Ok(())
}

/// Equal texts stand once, under the names of all their crates.
type Texts = BTreeMap<String, (BTreeSet<String>, String)>;

fn collect(metadata: &Value, texts: &mut Texts) -> Result<()> {
    for package in shipped(metadata)? {
        let field = |name: &str| package[name].as_str().unwrap_or_default();
        let crate_folder = Path::new(field("manifest_path")).parent().context("a crate without a folder")?;
        let mut files = licence_files(crate_folder)?;
        // A crate from a git repository can leave its text at the root of it.
        if files.is_empty() && field("source").starts_with("git+") {
            for folder in crate_folder.ancestors().skip(1) {
                files = licence_files(folder)?;
                if !files.is_empty() || folder.join(".git").exists() {
                    break;
                }
            }
        }
        let title = format!("{} {}, {}", field("name"), field("version"), licence(package));
        let mut add = |title: String, text: String| {
            let key = text.split_whitespace().collect::<Vec<_>>().join(" ");
            texts.entry(key).or_insert_with(|| (BTreeSet::new(), text)).0.insert(title);
        };
        if files.is_empty() {
            let (_, text) = STANDARD
                .iter()
                .find(|(name, _)| licence(package).contains(name))
                .with_context(|| format!("{title}: no licence file, and no standard text"))?;
            let authors: Vec<&str> =
                package["authors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let by = if authors.is_empty() { String::new() } else { format!(", by {}", authors.join(", ")) };
            add(format!("{title}{by}"), (*text).to_owned());
        }
        parts(crate_folder, &mut files)?;
        for file in &files {
            let text = String::from_utf8_lossy(&std::fs::read(file)?).replace('\r', "");
            let place = file.strip_prefix(crate_folder).ok().and_then(Path::parent);
            let part = place
                .filter(|place| *place != Path::new(""))
                .map(|place| format!(", its part {}", place.display().to_string().replace('\\', "/")));
            add(format!("{title}{}", part.unwrap_or_default()), text);
        }
    }
    Ok(())
}

fn licence(package: &Value) -> &str {
    package["license"].as_str().unwrap_or("its own licence")
}

/// The crates from elsewhere that the program links, without those that only build or test it.
fn shipped(metadata: &Value) -> Result<Vec<&Value>> {
    let list = |value: &'_ Value| value.as_array().cloned().unwrap_or_default();
    let nodes: HashMap<&str, &Value> = metadata["resolve"]["nodes"]
        .as_array()
        .context("no dependencies in cargo's data")?
        .iter()
        .filter_map(|node| Some((node["id"].as_str()?, node)))
        .collect();
    let root = metadata["resolve"]["root"].as_str().context("the folder holds no crate of its own")?;
    let (mut seen, mut open) = (BTreeSet::new(), vec![root.to_owned()]);
    while let Some(id) = open.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        for dependency in list(&nodes[id.as_str()]["deps"]) {
            if list(&dependency["dep_kinds"]).iter().any(|kind| kind["kind"].is_null()) {
                open.extend(dependency["pkg"].as_str().map(str::to_owned));
            }
        }
    }
    let packages = metadata["packages"].as_array().context("no crates in cargo's data")?;
    Ok(packages
        .iter()
        .filter(|package| package["id"].as_str().is_some_and(|id| seen.contains(id)))
        .filter(|package| {
            !package["source"].is_null()
                && !package["name"].as_str().is_some_and(|name| name.starts_with("sw8-"))
        })
        .collect())
}

/// Adds the licence files of the foreign code inside a crate.
fn parts(folder: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        // Tests, examples and tools do not get into the program.
        let skip = ["tests", "test", "examples", "benches", "fuzz", "target", ".git"];
        if entry.file_type()?.is_dir() && !skip.contains(&&*entry.file_name().to_string_lossy()) {
            files.extend(licence_files(&entry.path())?);
            parts(&entry.path(), files)?;
        }
    }
    Ok(())
}

/// The licence files in a folder, without those of its subfolders.
fn licence_files(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_uppercase();
        let text = [".RS", ".PY", ".H", ".C", ".GO", ".JSON", ".TOML"].iter().all(|end| !name.ends_with(end));
        // Where a crate offers the GPL as a choice, the other licence is the one that counts.
        let named = ["LICEN", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE"]
            .iter()
            .any(|start| name.starts_with(start));
        if named && text && !name.contains("GPL") && entry.file_type()?.is_file() {
            files.push(entry.path());
        }
    }
    files.sort();
    Ok(files)
}
