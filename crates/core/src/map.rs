//! The skeleton of a repository for mapping it into the wiki, and how much of it the wiki covers.
//!
//! `units` cuts the repository into units: a whole file, or, for a file larger than the split
//! budget, its symbols. Rust files are parsed with tree-sitter, which also gives each unit the
//! units it uses (`deps`) as far as names can be resolved without a compiler. Any other file is a
//! single `file` unit (cut into line chunks when it is too large), so every language is covered
//! at file level. Prose, lock files and binaries are left out: mapping works from code alone.
//!
//! The units are kept in `units.tsv` in the wiki folder:
//!
//! ```text
//! id  path  first_line  last_line  kind  tokens  deps
//! ```
//!
//! `coverage` reads `units.tsv`, the wiki's `entries.tsv` and, when there is one, the mapping
//! ledger `map-jobs.tsv`, and tells which units no valid entry cites.

use crate::run::est_tokens;
use crate::wiki;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::process::Command;
use tree_sitter::{Node, Parser};

/// The units file in the wiki folder.
pub const UNITS: &str = "units.tsv";
/// The mapping ledger in the wiki folder, written by `map run`.
pub const JOBS: &str = "map-jobs.tsv";
const HEADER: &str = "id\tpath\tfirst_line\tlast_line\tkind\ttokens\tdeps";
/// A file estimated above this many tokens is cut into symbol units (`ISSUE2PR_MAP_SPLIT`).
pub const DEFAULT_SPLIT: usize = 50_000;

/// A piece of the repository that a mapping agent maps as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// `path` for a whole file, `path#symbol` for a symbol, `path#L<first>-<last>` for a chunk.
    /// Never holds a tab or a comma.
    pub id: String,
    /// The file, relative to the repository root.
    pub path: String,
    /// The first line, counted from 1, with the item's attributes and doc comments.
    pub first_line: usize,
    /// The last line, inclusive.
    pub last_line: usize,
    /// file, module, fn, type, impl, test, manifest or item (const, static, macro).
    pub kind: String,
    /// The estimated tokens of the unit's lines (characters / 4).
    pub tokens: usize,
    /// The ids of the units this one uses, as far as they could be resolved.
    pub deps: Vec<String>,
}

/// The units of a repository and what was left out.
#[derive(Debug, Default)]
pub struct Skeleton {
    pub units: Vec<Unit>,
    /// Files left out, with the reason: prose, lock, binary, empty, unreadable or name.
    pub skipped: Vec<(String, &'static str)>,
    /// Units still above the split budget, which could not be cut further.
    pub oversized: Vec<String>,
}

/// Why a file is left out by its name alone: `prose` (docs are not trusted when mapping) or
/// `lock` (generated). None for a file that is mapped.
pub fn skip_by_name(path: &str) -> Option<&'static str> {
    let name = path.rsplit('/').next().unwrap_or(path);
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".lock") || matches!(lower.as_str(), "package-lock.json" | "pnpm-lock.yaml" | "go.sum" | "npm-shrinkwrap.json") {
        return Some("lock");
    }
    if is_manifest(path) {
        return None;
    }
    is_prose(path).then_some("prose")
}

/// Whether the file is prose, which mapping agents never see: Markdown, reStructuredText,
/// AsciiDoc, Org and plain text files, README, LICENSE and the like, and anything under a
/// `docs` or `doc` folder.
pub fn is_prose(path: &str) -> bool {
    if is_manifest(path) {
        return false;
    }
    let mut parts: Vec<&str> = path.split('/').collect();
    let name = parts.pop().unwrap_or_default().to_ascii_lowercase();
    if parts.iter().any(|p| matches!(p.to_ascii_lowercase().as_str(), "docs" | "doc")) {
        return true;
    }
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    if matches!(ext, "md" | "markdown" | "mdx" | "rst" | "adoc" | "asciidoc" | "org" | "txt" | "rtf") {
        return true;
    }
    let stem = name.split('.').next().unwrap_or("");
    ["readme", "license", "licence", "copying", "changelog", "changes", "contributing", "authors", "notice", "history"]
        .iter()
        .any(|p| stem.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '_'])))
}

fn is_manifest(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    matches!(
        name,
        "Cargo.toml" | "package.json" | "pyproject.toml" | "setup.cfg" | "go.mod" | "pom.xml" | "build.gradle"
            | "build.gradle.kts" | "Gemfile" | "CMakeLists.txt" | "Makefile" | "meson.build" | "composer.json"
    ) || (name.starts_with("requirements") && name.ends_with(".txt"))
}

/// The files of the repository at `repo` (its root): tracked ones and untracked ones git does
/// not ignore, that still exist, sorted.
pub fn files(repo: &Path) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard"])
        .output()
        .map_err(|e| format!("git ls-files: {e}"))?;
    if !out.status.success() {
        return Err(format!("git ls-files: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let set: BTreeSet<String> = out
        .stdout
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .filter(|p| repo.join(p).is_file())
        .collect();
    Ok(set.into_iter().collect())
}

// ---------------------------------------------------------------------------------------------
// Rust: crates, modules and the items of a file.

/// Where a Rust file sits: the crate it belongs to and its module path in that crate.
#[derive(Debug, Clone)]
struct Place {
    krate: String,
    module: Vec<String>,
}

/// The crates of the repository, from its Cargo.toml files: each package's directory and the
/// name its library is used by.
fn packages(repo: &Path, files: &[String]) -> Vec<(String, String)> {
    let mut found = vec![];
    for f in files.iter().filter(|f| f.rsplit('/').next() == Some("Cargo.toml")) {
        let Ok(text) = std::fs::read_to_string(repo.join(f)) else { continue };
        let Ok(value) = text.parse::<toml::Table>() else { continue };
        let lib = value.get("lib").and_then(|l| l.get("name")).and_then(|n| n.as_str());
        let Some(name) = lib.or_else(|| value.get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str())) else {
            continue;
        };
        let dir = f.strip_suffix("Cargo.toml").unwrap_or("").trim_end_matches('/').to_string();
        found.push((dir, name.replace('-', "_")));
    }
    // The deepest package directory first, so a file finds its own package.
    found.sort_by_key(|(dir, _)| std::cmp::Reverse(dir.len()));
    found
}

/// The crate and module of a Rust file. A file under a package's `src/` belongs to its library
/// (or binary) crate; any other file (tests, examples, build scripts) is a crate of its own.
fn place(path: &str, packages: &[(String, String)], has_lib: &HashSet<String>) -> Place {
    for (dir, name) in packages {
        let src = if dir.is_empty() { "src/".to_string() } else { format!("{dir}/src/") };
        let Some(rel) = path.strip_prefix(&src) else { continue };
        if rel == "lib.rs" || rel == "main.rs" {
            // With both, main.rs is a binary crate that uses the library by its name.
            let krate = if rel == "main.rs" && has_lib.contains(dir) { format!("{name}#bin") } else { name.clone() };
            return Place { krate, module: vec![] };
        }
        if rel.starts_with("bin/") {
            return Place { krate: path.to_string(), module: vec![] };
        }
        let mut module: Vec<String> = rel.trim_end_matches(".rs").split('/').map(String::from).collect();
        if module.last().map(String::as_str) == Some("mod") {
            module.pop();
        }
        return Place { krate: name.clone(), module };
    }
    Place { krate: path.to_string(), module: vec![] }
}

/// A top-level or nested item of a Rust file.
struct Item<'t> {
    /// The name within the file: `Foo`, `Foo::new`, `impl Display for Foo`, `tests::helper`.
    name: String,
    kind: &'static str,
    /// The item's node; `start` includes its attributes and doc comments.
    node: Node<'t>,
    start: usize,
    /// The inline modules the item is in.
    scope: Vec<String>,
    /// The names it defines, as keys of the file's symbol table.
    symbols: Vec<String>,
    /// Its own items: an impl's or trait's functions, an inline module's items.
    children: Vec<Item<'t>>,
}

fn text<'s>(node: Node, src: &'s [u8]) -> &'s str {
    node.utf8_text(src).unwrap_or("")
}

fn join(scope: &[String], name: &str) -> String {
    if scope.is_empty() {
        name.to_string()
    } else {
        format!("{}::{name}", scope.join("::"))
    }
}

/// The plain name of a type: `Foo` for `Foo<T>`, `a::Foo`, `&Foo` and `&mut Foo<T>`.
fn type_name(node: Node, src: &[u8]) -> String {
    match node.kind() {
        "generic_type" | "reference_type" | "pointer_type" => {
            node.child_by_field_name("type").map(|t| type_name(t, src)).unwrap_or_default()
        }
        "scoped_type_identifier" | "scoped_identifier" => {
            node.child_by_field_name("name").map(|n| text(n, src).to_string()).unwrap_or_default()
        }
        _ => text(node, src).split_whitespace().collect::<Vec<_>>().join(""),
    }
}

/// The items directly in `container` (a source file or a declaration list), in order.
/// `prefix` is put before function names (`Type::` in an impl or trait).
fn items<'t>(container: Node<'t>, src: &[u8], scope: &[String], prefix: &str) -> Vec<Item<'t>> {
    let mut out = vec![];
    // The attributes and comments just above the next item: where they start, and their text.
    let mut lead: Option<usize> = None;
    let mut attrs = String::new();
    let mut last_row: Option<usize> = None;
    let mut cursor = container.walk();
    for child in container.named_children(&mut cursor) {
        let kind = child.kind();
        if matches!(kind, "attribute_item" | "line_comment" | "block_comment") {
            // A blank line between a comment and the item breaks the run.
            let adjacent = last_row.is_some_and(|r| child.start_position().row <= r + 1);
            if lead.is_none() || !adjacent {
                lead = Some(child.start_byte());
                attrs.clear();
            }
            if kind == "attribute_item" {
                attrs.push_str(text(child, src));
            }
            last_row = Some(child.end_position().row);
            continue;
        }
        let adjacent = last_row.is_some_and(|r| child.start_position().row <= r + 1);
        let start = if adjacent { lead.unwrap_or(child.start_byte()) } else { child.start_byte() };
        let is_test = attrs.contains("test") && (attrs.contains("#[test") || attrs.contains("::test") || attrs.contains("cfg(test"));
        lead = None;
        attrs.clear();
        last_row = Some(child.end_position().row);
        let name_of = |n: Node<'t>| n.child_by_field_name("name").map(|n| text(n, src).to_string());
        let item = |name: String, kind: &'static str, symbols: Vec<String>, children: Vec<Item<'t>>| Item {
            name,
            kind,
            node: child,
            start,
            scope: scope.to_vec(),
            symbols,
            children,
        };
        match kind {
            "function_item" | "function_signature_item" => {
                let Some(name) = name_of(child) else { continue };
                let local = format!("{prefix}{name}");
                let key = join(scope, &local);
                out.push(item(key.clone(), if is_test { "test" } else { "fn" }, vec![key], vec![]));
            }
            "struct_item" | "enum_item" | "union_item" | "type_item" => {
                let Some(name) = name_of(child) else { continue };
                let key = join(scope, &name);
                out.push(item(key.clone(), "type", vec![key], vec![]));
            }
            "trait_item" => {
                let Some(name) = name_of(child) else { continue };
                let key = join(scope, &name);
                let children = child.child_by_field_name("body").map(|b| items(b, src, scope, &format!("{name}::"))).unwrap_or_default();
                let mut symbols = vec![key.clone()];
                symbols.extend(children.iter().flat_map(all_symbols));
                out.push(item(key, "type", symbols, children));
            }
            "impl_item" => {
                let Some(ty) = child.child_by_field_name("type").map(|t| type_name(t, src)).filter(|t| !t.is_empty()) else {
                    continue;
                };
                let local = match child.child_by_field_name("trait") {
                    Some(tr) => format!("impl {} for {ty}", type_name(tr, src)),
                    None => format!("impl {ty}"),
                };
                let children = child.child_by_field_name("body").map(|b| items(b, src, scope, &format!("{ty}::"))).unwrap_or_default();
                let symbols = children.iter().flat_map(all_symbols).collect();
                out.push(item(join(scope, &local), "impl", symbols, children));
            }
            "mod_item" => {
                // `mod foo;` only declares a file module, which is a unit of its own.
                let (Some(name), Some(body)) = (name_of(child), child.child_by_field_name("body")) else { continue };
                let mut inner = scope.to_vec();
                inner.push(name.clone());
                let children = items(body, src, &inner, "");
                let key = join(scope, &name);
                let mut symbols = vec![key.clone()];
                symbols.extend(children.iter().flat_map(all_symbols));
                out.push(item(key, if is_test { "test" } else { "module" }, symbols, children));
            }
            "const_item" | "static_item" | "macro_definition" => {
                let Some(name) = name_of(child) else { continue };
                let key = join(scope, &format!("{prefix}{name}"));
                out.push(item(key.clone(), "item", vec![key], vec![]));
            }
            _ => {}
        }
    }
    out
}

fn all_symbols(item: &Item) -> Vec<String> {
    item.symbols.clone()
}

/// The `use` declarations of a file, by the inline module they are in: each imported name with
/// the path it stands for (as written), and the paths of glob imports.
#[derive(Default)]
struct Uses {
    names: HashMap<(Vec<String>, String), Vec<String>>,
    globs: HashMap<Vec<String>, Vec<Vec<String>>>,
}

/// The segments of a path node: `a::b::C` gives `[a, b, C]`. None for paths that are not plain
/// names (a leading `::`, `<T as Trait>::x`).
fn segments(node: Node, src: &[u8]) -> Option<Vec<String>> {
    match node.kind() {
        "identifier" | "type_identifier" | "crate" | "self" | "super" => Some(vec![text(node, src).to_string()]),
        "scoped_identifier" | "scoped_type_identifier" => {
            let mut segs = segments(node.child_by_field_name("path")?, src)?;
            segs.push(text(node.child_by_field_name("name")?, src).to_string());
            Some(segs)
        }
        "generic_type" => segments(node.child_by_field_name("type")?, src),
        _ => None,
    }
}

fn collect_use(node: Node, src: &[u8], prefix: &[String], scope: &[String], uses: &mut Uses) {
    let with = |segs: Vec<String>| -> Vec<String> { prefix.iter().cloned().chain(segs).collect() };
    match node.kind() {
        "identifier" | "crate" | "super" | "scoped_identifier" => {
            let Some(segs) = segments(node, src) else { return };
            let path = with(segs);
            if let Some(name) = path.last().cloned() {
                uses.names.insert((scope.to_vec(), name), path);
            }
        }
        "self" => {
            // `use a::b::{self}` imports `b`.
            if let Some(name) = prefix.last() {
                uses.names.insert((scope.to_vec(), name.clone()), prefix.to_vec());
            }
        }
        "use_as_clause" => {
            let (Some(path), Some(alias)) = (node.child_by_field_name("path"), node.child_by_field_name("alias")) else { return };
            let Some(segs) = segments(path, src) else { return };
            let mut path = with(segs);
            if path.last().map(String::as_str) == Some("self") {
                path.pop();
            }
            if alias.kind() == "identifier" {
                uses.names.insert((scope.to_vec(), text(alias, src).to_string()), path);
            }
        }
        "scoped_use_list" => {
            let base = match node.child_by_field_name("path") {
                Some(p) => match segments(p, src) {
                    Some(segs) => with(segs),
                    None => return,
                },
                None => prefix.to_vec(),
            };
            if let Some(list) = node.child_by_field_name("list") {
                collect_use(list, src, &base, scope, uses);
            }
        }
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_use(child, src, prefix, scope, uses);
            }
        }
        "use_wildcard" => {
            let mut cursor = node.walk();
            let path = node.named_children(&mut cursor).find_map(|c| segments(c, src));
            let path = with(path.unwrap_or_default());
            uses.globs.entry(scope.to_vec()).or_default().push(path);
        }
        _ => {}
    }
}

/// Walks `node` for `use` declarations and for the names it refers to, keeping track of the
/// inline module each is in. `refs` gets the paths that may name an item.
fn walk(node: Node, src: &[u8], scope: &mut Vec<String>, uses: Option<&mut Uses>, refs: &mut Vec<(Vec<String>, Vec<String>)>) {
    let mut uses = uses;
    match node.kind() {
        "use_declaration" => {
            if let (Some(u), Some(arg)) = (uses.as_deref_mut(), node.child_by_field_name("argument")) {
                collect_use(arg, src, &[], scope, u);
            }
            return;
        }
        "mod_item" => {
            if let (Some(name), Some(body)) = (node.child_by_field_name("name"), node.child_by_field_name("body")) {
                scope.push(text(name, src).to_string());
                walk(body, src, scope, uses, refs);
                scope.pop();
            }
            return;
        }
        "scoped_identifier" | "scoped_type_identifier" => {
            if let Some(segs) = segments(node, src) {
                refs.push((scope.clone(), segs));
                return;
            }
        }
        "type_identifier" => {
            refs.push((scope.clone(), vec![text(node, src).to_string()]));
            return;
        }
        "identifier" => {
            let parent = node.parent();
            let called = parent.is_some_and(|p| {
                matches!(p.kind(), "call_expression" | "generic_function")
                    && p.child_by_field_name("function").is_some_and(|f| f.id() == node.id())
            });
            let macro_name = parent.is_some_and(|p| p.kind() == "macro_invocation");
            let name = text(node, src);
            // A constant, a unit struct or an imported enum variant.
            let constant = name.starts_with(|c: char| c.is_ascii_uppercase());
            if called || macro_name || constant {
                refs.push((scope.clone(), vec![name.to_string()]));
            }
            return;
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        walk(child, src, scope, uses.as_deref_mut(), refs);
    }
}

/// What is known of a Rust file for resolving names.
struct RustFile {
    place: Place,
    uses: Uses,
    /// Symbol key (`Foo`, `Foo::new`, `tests::helper`) to the unit that holds it.
    symbols: HashMap<String, String>,
    /// The unit of the whole file, when it was not cut.
    whole: Option<String>,
}

/// The names the repository's Rust code can be resolved with.
struct Index<'a> {
    files: &'a HashMap<String, RustFile>,
    /// (crate, module path) to the file of that module.
    modules: HashMap<(String, Vec<String>), String>,
    /// The crate names code can `use` by name.
    crates: HashSet<String>,
}

impl Index<'_> {
    /// The path written in `file`, inside its inline modules `scope`, as (crate, absolute path).
    fn absolute(&self, file: &RustFile, scope: &[String], segs: &[String]) -> Option<(String, Vec<String>)> {
        let here: Vec<String> = file.place.module.iter().chain(scope).cloned().collect();
        let first = segs.first()?.as_str();
        match first {
            "crate" => Some((file.place.krate.clone(), segs[1..].to_vec())),
            "self" => Some((file.place.krate.clone(), here.into_iter().chain(segs[1..].iter().cloned()).collect())),
            "super" => {
                let mut base = here;
                let mut rest = segs;
                while rest.first().map(String::as_str) == Some("super") {
                    base.pop()?;
                    rest = &rest[1..];
                }
                base.extend(rest.iter().cloned());
                Some((file.place.krate.clone(), base))
            }
            _ if self.crates.contains(first) && !self.is_child(file, &here, first) => Some((first.to_string(), segs[1..].to_vec())),
            _ => {
                let mut abs = here;
                abs.extend(segs.iter().cloned());
                Some((file.place.krate.clone(), abs))
            }
        }
    }

    fn is_child(&self, file: &RustFile, here: &[String], name: &str) -> bool {
        let mut m = here.to_vec();
        m.push(name.to_string());
        self.modules.contains_key(&(file.place.krate.clone(), m))
    }

    /// The unit an absolute path names: the longest module prefix that is a file, then the
    /// longest symbol of that file the rest starts with.
    fn unit_of(&self, krate: &str, path: &[String]) -> Option<String> {
        for split in (0..=path.len()).rev() {
            let Some(module_file) = self.modules.get(&(krate.to_string(), path[..split].to_vec())) else { continue };
            let file = self.files.get(module_file)?;
            let rest = &path[split..];
            if rest.is_empty() {
                return file.whole.clone();
            }
            return (1..=rest.len()).rev().find_map(|n| file.symbols.get(&rest[..n].join("::")).cloned());
        }
        None
    }

    /// The unit a reference in `file` names, if it can be resolved.
    fn resolve(&self, file: &RustFile, scope: &[String], segs: &[String]) -> Option<String> {
        let first = segs.first()?;
        if first == "Self" {
            return None;
        }
        // A name imported with `use` in this scope.
        if let Some(path) = file.uses.names.get(&(scope.to_vec(), first.clone())) {
            let mut full = path.clone();
            full.extend(segs[1..].iter().cloned());
            let (krate, abs) = self.absolute(file, scope, &full)?;
            return self.unit_of(&krate, &abs);
        }
        // An item of this file in this scope (a local type, function or inline module).
        let local = join(scope, &segs.join("::"));
        let local_first = join(scope, first);
        if file.symbols.contains_key(&local_first) {
            let parts: Vec<&str> = local.split("::").collect();
            return (1..=parts.len()).rev().find_map(|n| file.symbols.get(&parts[..n].join("::")).cloned());
        }
        if segs.len() == 1 {
            // A name brought in by a glob import.
            for glob in file.uses.globs.get(scope).into_iter().flatten() {
                let mut full = glob.clone();
                full.push(first.clone());
                if let Some(unit) = self.absolute(file, scope, &full).and_then(|(k, abs)| self.unit_of(&k, &abs)) {
                    return Some(unit);
                }
            }
            return None;
        }
        let (krate, abs) = self.absolute(file, scope, segs)?;
        self.unit_of(&krate, &abs)
    }
}

// ---------------------------------------------------------------------------------------------
// Building the units.

/// The text of lines `first..=last` (counted from 1) of `lines`.
fn span_tokens(lines: &[&str], first: usize, last: usize) -> usize {
    est_tokens(&lines[first - 1..last].join("\n"))
}

fn row_of(src: &[u8], byte: usize) -> usize {
    src[..byte].iter().filter(|&&b| b == b'\n').count() + 1
}

/// Unit ids that are unique: a repeated one gets `~2`, `~3`, ...
#[derive(Default)]
struct Ids(HashMap<String, usize>);

impl Ids {
    fn take(&mut self, id: String) -> String {
        let n = self.0.entry(id.clone()).or_insert(0);
        *n += 1;
        if *n == 1 {
            id
        } else {
            format!("{id}~{n}")
        }
    }
}

/// A unit before its deps are resolved: the references it makes, by inline module.
struct Pending {
    unit: Unit,
    refs: Vec<(Vec<String>, Vec<String>)>,
}

/// Cuts `items` into units: an item within `split` (or one that cannot be cut) is a unit; a
/// larger one with items of its own is cut into those.
#[allow(clippy::too_many_arguments)]
fn cut(
    items: &[Item],
    path: &str,
    src: &[u8],
    lines: &[&str],
    split: usize,
    ids: &mut Ids,
    symbols: &mut HashMap<String, String>,
    out: &mut Vec<Pending>,
    oversized: &mut Vec<String>,
) {
    for item in items {
        let first = row_of(src, item.start);
        let end = item.node.end_position();
        let last = if end.column == 0 && end.row > 0 { end.row } else { end.row + 1 };
        let tokens = span_tokens(lines, first, last);
        if tokens > split && !item.children.is_empty() {
            cut(&item.children, path, src, lines, split, ids, symbols, out, oversized);
            continue;
        }
        let id = ids.take(format!("{path}#{}", item.name.replace([',', '\t'], "")));
        if tokens > split {
            oversized.push(id.clone());
        }
        for s in &item.symbols {
            symbols.insert(s.clone(), id.clone());
        }
        let mut refs = vec![];
        let mut scope = item.scope.clone();
        walk(item.node, src, &mut scope, None, &mut refs);
        out.push(Pending {
            unit: Unit { id, path: path.to_string(), first_line: first, last_line: last, kind: item.kind.to_string(), tokens, deps: vec![] },
            refs,
        });
    }
}

/// The units of the files `files` of the repository at `repo`. A file estimated above `split`
/// tokens is cut: a Rust file into its items (and an item above it into its own items), any
/// other file into chunks of whole lines.
pub fn skeleton(repo: &Path, files: &[String], split: usize) -> Skeleton {
    let split = split.max(1);
    let mut sk = Skeleton::default();
    let pkgs = packages(repo, files);
    let has_lib: HashSet<String> = pkgs
        .iter()
        .filter(|(dir, _)| files.contains(&if dir.is_empty() { "src/lib.rs".into() } else { format!("{dir}/src/lib.rs") }))
        .map(|(dir, _)| dir.clone())
        .collect();
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_rust::LANGUAGE.into()).expect("the Rust grammar matches tree-sitter");
    let mut rust: HashMap<String, RustFile> = HashMap::new();
    // Units in file order; Rust ones wait for their deps.
    let mut pending: Vec<Pending> = vec![];
    let mut ids = Ids::default();
    for path in files {
        if path.contains(['\t', ',', '\n']) {
            sk.skipped.push((path.clone(), "name"));
            continue;
        }
        if let Some(why) = skip_by_name(path) {
            sk.skipped.push((path.clone(), why));
            continue;
        }
        let Ok(bytes) = std::fs::read(repo.join(path)) else {
            sk.skipped.push((path.clone(), "unreadable"));
            continue;
        };
        if bytes.iter().take(8192).any(|&b| b == 0) || std::str::from_utf8(&bytes).is_err() {
            sk.skipped.push((path.clone(), "binary"));
            continue;
        }
        let source = String::from_utf8(bytes).expect("checked above");
        if source.trim().is_empty() {
            sk.skipped.push((path.clone(), "empty"));
            continue;
        }
        let lines: Vec<&str> = source.strip_suffix('\n').unwrap_or(&source).split('\n').collect();
        let total = span_tokens(&lines, 1, lines.len());
        if path.ends_with(".rs") {
            let place = place(path, &pkgs, &has_lib);
            let src = source.as_bytes();
            let Some(tree) = parser.parse(src, None) else {
                sk.skipped.push((path.clone(), "unreadable"));
                continue;
            };
            let root = tree.root_node();
            let mut uses = Uses::default();
            let mut refs = vec![];
            walk(root, src, &mut vec![], Some(&mut uses), &mut refs);
            let found = items(root, src, &[], "");
            let mut symbols = HashMap::new();
            let mut whole = None;
            if total <= split || found.is_empty() {
                let id = ids.take(path.clone());
                for s in found.iter().flat_map(all_symbols) {
                    symbols.insert(s, id.clone());
                }
                if total > split {
                    sk.oversized.push(id.clone());
                }
                let test = path.split('/').any(|p| p == "tests" || p == "benches");
                let kind = if test { "test" } else { "module" };
                whole = Some(id.clone());
                pending.push(Pending {
                    unit: Unit { id, path: path.clone(), first_line: 1, last_line: lines.len(), kind: kind.into(), tokens: total, deps: vec![] },
                    refs,
                });
            } else {
                cut(&found, path, src, &lines, split, &mut ids, &mut symbols, &mut pending, &mut sk.oversized);
            }
            rust.insert(path.clone(), RustFile { place, uses, symbols, whole });
            continue;
        }
        let kind = if is_manifest(path) { "manifest" } else { "file" };
        if total <= split {
            let id = ids.take(path.clone());
            pending.push(Pending {
                unit: Unit { id, path: path.clone(), first_line: 1, last_line: lines.len(), kind: kind.into(), tokens: total, deps: vec![] },
                refs: vec![],
            });
            continue;
        }
        let mut first = 1;
        while first <= lines.len() {
            let mut last = first;
            let mut tokens = est_tokens(lines[first - 1]);
            while last < lines.len() {
                let more = tokens + 1 + est_tokens(lines[last]);
                if more > split {
                    break;
                }
                tokens = more;
                last += 1;
            }
            let id = ids.take(format!("{path}#L{first}-{last}"));
            if tokens > split {
                sk.oversized.push(id.clone());
            }
            let tokens = span_tokens(&lines, first, last);
            pending.push(Pending {
                unit: Unit { id, path: path.clone(), first_line: first, last_line: last, kind: kind.into(), tokens, deps: vec![] },
                refs: vec![],
            });
            first = last + 1;
        }
    }
    let modules = rust.iter().map(|(path, f)| ((f.place.krate.clone(), f.place.module.clone()), path.clone())).collect();
    let crates = pkgs.iter().map(|(_, name)| name.clone()).collect();
    let index = Index { files: &rust, modules, crates };
    for p in pending {
        let mut unit = p.unit;
        if let Some(file) = rust.get(&unit.path) {
            let deps: BTreeSet<String> = p
                .refs
                .iter()
                .filter_map(|(scope, segs)| index.resolve(file, scope, segs))
                .filter(|d| *d != unit.id)
                .collect();
            unit.deps = deps.into_iter().collect();
        }
        sk.units.push(unit);
    }
    sk
}

// ---------------------------------------------------------------------------------------------
// units.tsv

/// The units file's text.
pub fn render(units: &[Unit]) -> String {
    let mut text = format!("{HEADER}\n");
    for u in units {
        let row = [
            u.id.clone(),
            u.path.clone(),
            u.first_line.to_string(),
            u.last_line.to_string(),
            u.kind.clone(),
            u.tokens.to_string(),
            u.deps.join(","),
        ];
        text.push_str(&row.join("\t"));
        text.push('\n');
    }
    text
}

/// Replaces `units.tsv` in the wiki folder as a whole.
pub fn write_units(wiki: &Path, units: &[Unit]) -> Result<std::path::PathBuf, String> {
    std::fs::create_dir_all(wiki).map_err(|e| format!("{}: {e}", wiki.display()))?;
    let file = wiki.join(UNITS);
    let tmp = wiki.join(format!("{UNITS}.tmp.{}", std::process::id()));
    std::fs::write(&tmp, render(units)).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &file).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(file)
}

/// Parses the text of a units file.
pub fn parse_units(text: &str) -> Result<Vec<Unit>, String> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return Err(format!("1: the header is not `{}`", HEADER.replace('\t', " ")));
    }
    lines
        .enumerate()
        .filter(|(_, l)| !l.is_empty())
        .map(|(i, line)| {
            let at = |e: String| format!("{}: {e}", i + 2);
            let f: Vec<&str> = line.split('\t').collect();
            let [id, path, first, last, kind, tokens, deps] = f[..] else {
                return Err(at(format!("expected 7 fields, found {}", f.len())));
            };
            let num = |s: &str, what: &str| s.parse::<usize>().map_err(|_| at(format!("{what} `{s}` is not a number")));
            Ok(Unit {
                id: id.into(),
                path: path.into(),
                first_line: num(first, "first_line")?,
                last_line: num(last, "last_line")?,
                kind: kind.into(),
                tokens: num(tokens, "tokens")?,
                deps: deps.split(',').filter(|d| !d.is_empty() && *d != "-").map(String::from).collect(),
            })
        })
        .collect()
}

/// The units of the wiki folder `wiki`.
pub fn read_units(wiki: &Path) -> Result<Vec<Unit>, String> {
    let file = wiki.join(UNITS);
    let text = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e} (run `issue2pr map units` first)", file.display()))?;
    parse_units(&text).map_err(|e| format!("{}:{e}", file.display()))
}

// ---------------------------------------------------------------------------------------------
// Coverage

/// How much of the units the wiki covers.
#[derive(Debug, Default)]
pub struct Coverage {
    pub units: usize,
    /// Units cited by at least one valid entry.
    pub cited: usize,
    pub tokens: usize,
    pub cited_tokens: usize,
    pub valid_entries: usize,
    pub stale_entries: usize,
    /// Entries the claim checker found unsupported by their snippet, which do not count.
    pub unsupported_entries: usize,
    /// Valid entries that fall in no unit (a file left out, or lines between items).
    pub outside_entries: usize,
    /// The last state of each unit in `map-jobs.tsv`, when there is one.
    pub ledger: Option<BTreeMap<String, String>>,
    /// The units no valid entry cites, in file order.
    pub uncited: Vec<Unit>,
}

impl Coverage {
    /// Units the mapping run marked done or empty, though no entry cites them.
    pub fn mapped_uncited(&self) -> usize {
        self.uncited.iter().filter(|u| self.state(&u.id).is_some_and(|s| s == "done" || s == "empty")).count()
    }

    /// The unit's state in the ledger.
    pub fn state(&self, id: &str) -> Option<&str> {
        self.ledger.as_ref()?.get(id).map(String::as_str)
    }
}

/// The last state of each unit in the ledger text (header `unit\tstate\t...`).
fn parse_ledger(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let mut f = l.split('\t');
            Some((f.next()?.to_string(), f.next()?.to_string()))
        })
        .collect()
}

/// The rows (counted from 0 after the header) of `entries.tsv` whose `verdict` column, when the
/// file has one, is `unsupported`. Read from the text, so it works with or without that column.
fn unsupported_rows(wiki_dir: &Path) -> HashSet<usize> {
    let Ok(text) = std::fs::read_to_string(wiki_dir.join("entries.tsv")) else { return HashSet::new() };
    let mut lines = text.lines();
    let Some(col) = lines.next().and_then(|h| h.split('\t').position(|c| c == "verdict")) else { return HashSet::new() };
    lines.enumerate().filter(|(_, l)| l.split('\t').nth(col) == Some("unsupported")).map(|(i, _)| i).collect()
}

/// Checks the wiki's entries against the code under `repo` and tells which units of
/// `units.tsv` they cite. An entry cites a unit when its lines (where its code is now) overlap
/// the unit's lines in the same file. Entries the claim checker marked unsupported do not count.
pub fn coverage(wiki_dir: &Path, repo: &Path) -> Result<Coverage, String> {
    let units = read_units(wiki_dir)?;
    let entries = wiki::read(wiki_dir)?;
    let unsupported = unsupported_rows(wiki_dir);
    let mut by_path: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, u) in units.iter().enumerate() {
        by_path.entry(u.path.as_str()).or_default().push(i);
    }
    let mut cited = vec![false; units.len()];
    let mut cov = Coverage { units: units.len(), tokens: units.iter().map(|u| u.tokens).sum(), ..Default::default() };
    for (row, e) in entries.iter().enumerate() {
        if unsupported.contains(&row) {
            cov.unsupported_entries += 1;
            continue;
        }
        let wiki::Status::Valid { line } = wiki::check(repo, e) else {
            cov.stale_entries += 1;
            continue;
        };
        cov.valid_entries += 1;
        let (first, last) = (line, line + e.lines.max(1) - 1);
        let mut hit = false;
        for &i in by_path.get(e.path.as_str()).into_iter().flatten() {
            if units[i].first_line <= last && first <= units[i].last_line {
                cited[i] = true;
                hit = true;
            }
        }
        if !hit {
            cov.outside_entries += 1;
        }
    }
    for (u, c) in units.into_iter().zip(cited) {
        if c {
            cov.cited += 1;
            cov.cited_tokens += u.tokens;
        } else {
            cov.uncited.push(u);
        }
    }
    let ledger = wiki_dir.join(JOBS);
    cov.ledger = match std::fs::read_to_string(&ledger) {
        Ok(text) => Some(parse_ledger(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", ledger.display())),
    };
    Ok(cov)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("issue2pr-map-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (path, text) in files {
            let p = dir.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        dir
    }

    fn names(files: &[(&str, &str)]) -> Vec<String> {
        let mut v: Vec<String> = files.iter().map(|(p, _)| p.to_string()).collect();
        v.sort();
        v
    }

    fn unit<'a>(sk: &'a Skeleton, id: &str) -> &'a Unit {
        sk.units.iter().find(|u| u.id == id).unwrap_or_else(|| panic!("no unit {id} in {:?}", sk.units.iter().map(|u| &u.id).collect::<Vec<_>>()))
    }

    const FILES: &[(&str, &str)] = &[
        ("Cargo.toml", "[workspace]\nmembers = [\"core\", \"cli\"]\n"),
        ("core/Cargo.toml", "[package]\nname = \"my-core\"\n"),
        ("core/src/lib.rs", "pub mod store;\npub mod util;\n"),
        (
            "core/src/store.rs",
            "use crate::util::helper;\n\n/// A store.\n#[derive(Debug)]\npub struct Store { n: usize }\n\nimpl Store {\n    pub fn new() -> Self {\n        Store { n: helper() }\n    }\n}\n",
        ),
        ("core/src/util.rs", "pub const LIMIT: usize = 3;\npub fn helper() -> usize {\n    LIMIT\n}\n"),
        ("cli/Cargo.toml", "[package]\nname = \"cli\"\n[dependencies]\nmy-core = { path = \"../core\" }\n"),
        ("cli/src/main.rs", "use my_core::store::Store;\nmod report;\nfn main() {\n    let s = Store::new();\n    report::show(&s);\n}\n"),
        ("cli/src/report.rs", "pub fn show<T: std::fmt::Debug>(t: &T) {\n    println!(\"{t:?}\");\n}\n"),
        ("README.md", "# docs are not input\n"),
        ("docs/design.rs", "fn not_mapped() {}\n"),
        ("Cargo.lock", "# generated\n"),
        ("data/blob.bin", "a\0b"),
        ("script.py", "print('hi')\n"),
    ];

    #[test]
    fn whole_files_with_deps_across_crates() {
        let dir = repo("whole", FILES);
        let sk = skeleton(&dir, &names(FILES), DEFAULT_SPLIT);
        let ids: Vec<&str> = sk.units.iter().map(|u| u.id.as_str()).collect();
        assert_eq!(
            ids,
            ["Cargo.toml", "cli/Cargo.toml", "cli/src/main.rs", "cli/src/report.rs", "core/Cargo.toml", "core/src/lib.rs", "core/src/store.rs", "core/src/util.rs", "script.py"]
        );
        assert_eq!(unit(&sk, "cli/src/main.rs").deps, ["cli/src/report.rs", "core/src/store.rs"]);
        assert_eq!(unit(&sk, "core/src/store.rs").deps, ["core/src/util.rs"]);
        assert_eq!(unit(&sk, "core/src/store.rs").kind, "module");
        assert_eq!(unit(&sk, "core/Cargo.toml").kind, "manifest");
        assert_eq!(unit(&sk, "script.py").kind, "file");
        let skipped: Vec<(&str, &str)> = sk.skipped.iter().map(|(p, w)| (p.as_str(), *w)).collect();
        assert_eq!(skipped, [("Cargo.lock", "lock"), ("README.md", "prose"), ("data/blob.bin", "binary"), ("docs/design.rs", "prose")]);
    }

    #[test]
    fn a_large_file_is_cut_into_items() {
        let dir = repo("cut", FILES);
        let sk = skeleton(&dir, &names(FILES), 20);
        let store = unit(&sk, "core/src/store.rs#Store");
        assert_eq!((store.first_line, store.last_line, store.kind.as_str()), (3, 5, "type"));
        let imp = unit(&sk, "core/src/store.rs#impl Store");
        assert_eq!((imp.first_line, imp.last_line), (7, 11));
        // util.rs is small enough to stay whole.
        assert_eq!(imp.deps, ["core/src/store.rs#Store", "core/src/util.rs"]);
        assert_eq!(unit(&sk, "cli/src/main.rs#main").deps, ["cli/src/report.rs", "core/src/store.rs#impl Store"]);
    }

    #[test]
    fn impls_are_cut_into_methods_and_tests_are_marked() {
        let src = "const N: u32 = 3;\npub struct A;\nimpl A {\n    pub fn one(&self) -> u32 { 1 }\n    pub fn two(&self) -> u32 { self.one() + Self::three() }\n    fn three() -> u32 { N }\n}\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn it() { assert_eq!(A.two(), 4); }\n}\n";
        let files = [("src/lib.rs", src), ("Cargo.toml", "[package]\nname = \"a\"\n")];
        let dir = repo("methods", &files);
        let sk = skeleton(&dir, &names(&files), 12);
        let ids: Vec<&str> = sk.units.iter().map(|u| u.id.as_str()).collect();
        assert_eq!(ids, ["Cargo.toml", "src/lib.rs#N", "src/lib.rs#A", "src/lib.rs#A::one", "src/lib.rs#A::two", "src/lib.rs#A::three", "src/lib.rs#tests::it"]);
        assert_eq!(unit(&sk, "src/lib.rs#tests::it").kind, "test");
        assert_eq!(unit(&sk, "src/lib.rs#tests::it").first_line, 11);
        assert_eq!(unit(&sk, "src/lib.rs#N").kind, "item");
        assert_eq!(unit(&sk, "src/lib.rs#A::three").deps, ["src/lib.rs#N"]);
        assert_eq!(unit(&sk, "src/lib.rs#tests::it").deps, ["src/lib.rs#A"]);
    }

    #[test]
    fn a_large_other_file_is_cut_into_line_chunks() {
        let text: String = (0..40).map(|i| format!("line number {i:03}\n")).collect();
        let files = [("big.txt.py", text.as_str())];
        let dir = repo("chunks", &files);
        let sk = skeleton(&dir, &names(&files), 30);
        assert!(sk.units.len() > 1);
        assert_eq!(sk.units[0].first_line, 1);
        assert_eq!(sk.units.last().unwrap().last_line, 40);
        for w in sk.units.windows(2) {
            assert_eq!(w[0].last_line + 1, w[1].first_line);
        }
        assert!(sk.units.iter().all(|u| u.tokens <= 30 && u.id.starts_with("big.txt.py#L")));
    }

    #[test]
    fn units_round_trip() {
        let dir = repo("trip", FILES);
        let sk = skeleton(&dir, &names(FILES), 20);
        assert_eq!(parse_units(&render(&sk.units)).unwrap(), sk.units);
    }

    #[test]
    fn coverage_counts_units_cited_by_valid_entries() {
        let dir = repo("cov", FILES);
        let wiki_dir = dir.join("wiki");
        let sk = skeleton(&dir, &names(FILES), 20);
        write_units(&wiki_dir, &sk.units).unwrap();
        let row = |path: &str, line: usize, snippet: &str| format!("{path}\t{line}\t1\t{snippet}\tclaim\tc0\tb\tr\t0\n");
        let entries = String::from("path\tline\tlines\tsnippet\tclaim\tcommit\tblock\trun\tadded\n")
            + &row("core/src/store.rs", 9, "Store { n: helper() }")
            + &row("core/src/util.rs", 1, "pub const LIMIT: usize = 3;")
            + &row("core/src/util.rs", 1, "gone from the code")
            + &row("core/src/lib.rs", 1, "pub mod store;");
        std::fs::write(wiki_dir.join("entries.tsv"), entries).unwrap();
        std::fs::write(wiki_dir.join(JOBS), "unit\tstate\tjob\trun\tattempts\tnote\nscript.py\tdone\t1\tr\t1\t\n").unwrap();
        let cov = coverage(&wiki_dir, &dir).unwrap();
        assert_eq!((cov.valid_entries, cov.stale_entries, cov.outside_entries), (3, 1, 0));
        assert_eq!(cov.cited, 3, "{:?}", cov.uncited.iter().map(|u| &u.id).collect::<Vec<_>>());
        assert!(cov.uncited.iter().all(|u| !u.id.starts_with("core/src/store.rs#impl") && u.id != "core/src/util.rs"));
        assert_eq!(cov.state("script.py"), Some("done"));
        assert_eq!(cov.mapped_uncited(), 1);
    }

    #[test]
    fn unsupported_verdicts_are_found_by_column() {
        let dir = repo("verdict", &[]);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("entries.tsv"), "path\tline\tverdict\na\t1\tsupported\nb\t2\tunsupported\nc\t3\t\n").unwrap();
        assert_eq!(unsupported_rows(&dir), HashSet::from([1]));
        std::fs::write(dir.join("entries.tsv"), "path\tline\nb\tunsupported\n").unwrap();
        assert!(unsupported_rows(&dir).is_empty());
    }

    #[test]
    fn prose_and_manifests() {
        assert!(is_prose("README.md") && is_prose("a/docs/x.rs") && is_prose("LICENSE-MIT") && is_prose("notes.txt"));
        assert!(!is_prose("requirements.txt") && !is_prose("CMakeLists.txt") && !is_prose("src/doc_gen.rs"));
        assert_eq!(skip_by_name("Cargo.lock"), Some("lock"));
        assert_eq!(skip_by_name("src/main.rs"), None);
    }
}
