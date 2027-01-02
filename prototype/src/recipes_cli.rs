//! Find a checked example, its rejected variant and the corresponding fix offline.

use crate::mcp::json_escape;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: caiman recipe [list | search <query> | show <id_or_slug>] [--json]";

// Include the original documents so the verifier and a standalone binary always
// see the same examples, diagnostics and capability summaries (Goal and Tags).
macro_rules! embedded {
    ($($id:literal),+ $(,)?) => {
        &[$(($id, include_str!(concat!("../../docs/recipes/", $id, ".md")))),+]
    };
}

const EMBEDDED: &[(&str, &str)] = embedded!(
    "001-read-file-by-lines",
    "002-parse-a-csv-line-into-a-record",
    "003-missing-key-or-bad-number-with-result",
    "004-sum-a-field-over-json-objects",
    "005-lend-a-buffer-to-a-helper",
    "006-write-a-file-and-close-it-on-every-path",
    "007-spawn-riverflows-and-collect-results",
    "008-structs-enums-match",
    "009-vectors-and-maps",
    "010-bounded-channel-and-cancel",
    "011-json-read-and-write",
    "012-package-manifest-and-import",
    "013-test-with-check",
    "014-arena-lexical-and-slice",
    "015-acl-opaque-witnesses-and-sod",
    "016-http-parser-and-typed-router",
    "017-streaming-json-over-1mib",
    "018-with-linear-resource-and-try",
    "019-idempotent-and-safe-retry",
    "020-deterministic-seed-simulation",
    "021-distributed-fanout-backpressure",
);

type Catalog = BTreeMap<String, Cow<'static, str>>;

// Resolve data from the SDK or the source tree that owns this binary. Do not
// let an arbitrary project's working directory inject instructions into MCP.
fn recipe_dir(exe: &Path) -> Option<PathBuf> {
    let prefix = exe.parent()?.parent()?;
    let installed = prefix.join("share/caiman/docs/recipes");
    if installed.is_dir() {
        return Some(installed);
    }
    let repo = exe
        .ancestors()
        .find(|p| p.ends_with("prototype/target"))?
        .parent()?
        .parent()?;
    let docs = repo.join("docs/recipes");
    (repo.join("prototype/Cargo.toml").is_file() && docs.is_dir()).then_some(docs)
}

fn valid_id(id: &str) -> bool {
    let Some((number, slug)) = id.split_once('-') else {
        return false;
    };
    number.len() == 3
        && number.bytes().all(|b| b.is_ascii_digit())
        && slug.split('-').all(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

// Check the document structure when reading an installed catalog. The
// recipe checker verifies the program, diagnostic and diff separately.
fn complete_recipe(text: &str) -> bool {
    let mut lines = text.lines();
    if !lines
        .next()
        .is_some_and(|line| line.starts_with("# ") && !line[2..].trim().is_empty())
    {
        return false;
    }
    let mut tags = false;
    let mut goal = false;
    for line in lines.by_ref() {
        if line == "## Program" {
            break;
        }
        tags |= line
            .strip_prefix("Tags:")
            .is_some_and(|s| !s.trim().is_empty());
        goal |= line
            .strip_prefix("Goal:")
            .is_some_and(|s| !s.trim().is_empty());
    }
    if !tags || !goal {
        return false;
    }
    for marker in [
        "Source:",
        "Output:",
        "## Wrong attempt",
        "Wrong source:",
        "Message:",
        "## Fix",
        "Fix diff:",
    ] {
        if marker.starts_with("##") {
            if !lines.any(|line| line == marker) {
                return false;
            }
        } else if !lines.any(|line| line.starts_with(marker))
            || lines.next() != Some("```")
            || !lines.next().is_some_and(|line| line != "```")
            || !lines.any(|line| line == "```")
        {
            return false;
        }
    }
    true
}

fn matches_id(id: &str, key: &str) -> bool {
    id == key || &id[4..] == key || &id[..3] == key
}

// An exact lookup can skip unrelated files before opening them. Keep every
// matching name so ambiguous numeric ids and slugs still produce an error.
fn catalog(exact: Option<&str>) -> Result<Catalog, String> {
    let wanted = |id: &str| exact.is_none_or(|key| matches_id(id, key));
    let mut entries: Catalog = EMBEDDED
        .iter()
        .filter(|(id, _)| wanted(id))
        .map(|&(id, text)| (id.to_owned(), Cow::Borrowed(text)))
        .collect();
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| recipe_dir(&exe))
    else {
        return Ok(entries);
    };
    let io_error = |e| format!("cannot read recipe catalog {}: {e}", dir.display());
    for file in fs::read_dir(&dir).map_err(io_error)? {
        let file = file.map_err(io_error)?;
        let name = file.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_suffix(".md"))
            .filter(|s| valid_id(s) && wanted(s))
        else {
            continue;
        };
        if !file.file_type().map_err(io_error)?.is_file() {
            continue;
        }
        let text = fs::read_to_string(file.path()).map_err(io_error)?;
        if !complete_recipe(&text) {
            return Err(format!("incomplete recipe: {id}"));
        }
        entries.insert(id.to_owned(), Cow::Owned(text));
    }
    Ok(entries)
}

struct Recipe<'a> {
    id: &'a str,
    text: &'a str,
}

impl Recipe<'_> {
    fn slug(&self) -> &str {
        &self.id[4..]
    }

    fn header(&self, field: &str) -> &str {
        self.text
            .lines()
            .take_while(|s| *s != "## Program")
            .find_map(|s| s.strip_prefix(field))
            .unwrap_or("")
            .trim()
    }

    fn json(&self) -> String {
        let tags = self
            .header("Tags:")
            .split(',')
            .map(|s| json_escape(s.trim()))
            .collect::<Vec<_>>();
        format!(
            r#"{{"id":"{}","slug":"{}","title":{},"goal":{},"tags":[{}],"markdown":{}}}"#,
            self.id,
            self.slug(),
            json_escape(self.header("# ")),
            json_escape(self.header("Goal:")),
            tags.join(","),
            json_escape(self.text)
        )
    }
}

fn search<'a>(catalog: &'a Catalog, query: Option<&str>) -> Vec<Recipe<'a>> {
    let query = query.unwrap_or_default().to_ascii_lowercase();
    catalog
        .iter()
        .filter_map(|(id, text)| {
            let recipe = Recipe { id, text };
            if !query.is_empty() && !matches_id(id, &query) {
                let body = text.to_ascii_lowercase();
                if !query
                    .split_whitespace()
                    .all(|term| id.contains(term) || body.contains(term))
                {
                    return None;
                }
            }
            Some(recipe)
        })
        .collect()
}

fn results_json(recipes: &[Recipe<'_>]) -> String {
    let rows = recipes.iter().map(Recipe::json).collect::<Vec<_>>();
    format!(r#"{{"recipes":[{}]}}"#, rows.join(","))
}

pub(crate) fn catalog_json(query: Option<&str>) -> Result<String, String> {
    Ok(results_json(&search(&catalog(None)?, query)))
}

pub fn main(args: &[String]) -> ExitCode {
    let mut json = false;
    let mut words = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--json" if !json => json = true,
            "--help" | "-h" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            arg => words.push(arg),
        }
    }
    let query = match words.as_slice() {
        [] | ["list"] => None,
        ["search" | "show", key] if !key.trim().is_empty() && !key.starts_with('-') => Some(*key),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let show = matches!(words.as_slice(), ["show", _]);
    let entries = match catalog(if show { query } else { None }) {
        Ok(entries) => entries,
        Err(e) => {
            eprintln!("{}", crate::loader::fatal_line(&e));
            return ExitCode::FAILURE;
        }
    };
    let recipes = search(&entries, if show { None } else { query });
    if let ["show", key] = words.as_slice() {
        let mut matches = recipes.iter();
        let Some(recipe) = matches.next() else {
            eprintln!("unknown recipe `{key}`; try caiman recipe list");
            return ExitCode::FAILURE;
        };
        if matches.next().is_some() {
            eprintln!("ambiguous recipe `{key}`; specify its full id");
            return ExitCode::FAILURE;
        }
        if json {
            println!("{}", recipe.json());
        } else {
            print!("{}", recipe.text);
        }
    } else if json {
        println!("{}", results_json(&recipes));
    } else if query.is_none() {
        for r in recipes {
            println!("{}\t{}\t{}", r.id, r.header("# "), r.header("Goal:"));
        }
    } else {
        for r in recipes {
            println!("{}\n{}", r.id, r.text);
        }
    }
    ExitCode::SUCCESS
}
