use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::ast::{Ident, Import, Program, Target, Use, UseItems, UsePath};
use crate::diag::{Diagnostic, Source, Span};
use crate::token::TokenKind;
use crate::{lexer, parser};

/// The stdlib in this repo, used when `VIZ_STD` isn't set.
const REPO_STD: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/std");

/// Loads the root file `root` and every module it imports, directly or not, each once. Fails
/// only if the root file can't be read; every other problem is a diagnostic.
pub fn load(
    root: &Path,
    shown: String,
    diags: &mut Vec<Diagnostic>,
) -> Result<(Program, Vec<Source>), String> {
    let text = fs::read_to_string(root)
        .map_err(|e| format!("vzc: error: cannot read '{shown}': {e}\n"))?;
    let real =
        fs::canonicalize(root).map_err(|e| format!("vzc: error: cannot read '{shown}': {e}\n"))?;
    let name = root
        .file_stem()
        .expect("the driver checked the .vz extension")
        .to_string_lossy()
        .into_owned();
    let mut l = Loader {
        program: Program::default(),
        files: Vec::new(),
        real: Vec::new(),
        modules: HashMap::new(),
        std: env::var_os("VIZ_STD").map_or_else(|| PathBuf::from(REPO_STD), PathBuf::from),
        diags,
    };
    l.add(real, shown, name, text);
    // Loading a module adds its `use`s to the end, so this reaches every module.
    let mut u = 0;
    while u < l.program.uses.len() {
        let Use {
            module,
            path,
            items,
        } = l.program.uses[u].clone();
        match path {
            UsePath::File(text, span) => l.file_use(module, &text, span, items),
            UsePath::Std(path) => l.std_use(module, &path, items),
        }
        u += 1;
    }
    Ok((l.program, l.files))
}

struct Loader<'a> {
    program: Program,
    files: Vec<Source>,
    /// Each module's real path, indexed like `files`.
    real: Vec<PathBuf>,
    /// Each loaded module by its real path, so a file reached through two paths is one module.
    modules: HashMap<PathBuf, usize>,
    /// The stdlib folder.
    std: PathBuf,
    diags: &'a mut Vec<Diagnostic>,
}

impl Loader<'_> {
    fn error(&mut self, span: Span, message: impl Into<String>) {
        self.diags.push(Diagnostic::error(span, message));
    }

    /// Lexes and parses a new module, whose real path is `real`.
    fn add(&mut self, real: PathBuf, shown: String, name: String, text: String) -> usize {
        let module = self.files.len();
        let base = self.files.last().map_or(0, |f| f.base + f.text.len() + 1);
        let mut errors = Vec::new();
        let mut tokens = lexer::lex(&text, &mut errors);
        for t in &mut tokens {
            t.span.start += base;
            t.span.end += base;
        }
        for e in &mut errors {
            e.span.start += base;
            e.span.end += base;
        }
        // Like a single file, a file with lexer errors isn't parsed.
        let lexed = errors.is_empty();
        self.diags.append(&mut errors);
        self.modules.insert(real.clone(), module);
        self.real.push(real);
        self.program.modules.push(name);
        if lexed {
            parser::parse(&text, base, &tokens, self.diags, &mut self.program, module);
        }
        self.files.push(Source {
            path: shown,
            text,
            base,
        });
        module
    }

    /// The module in the file at `path`, loaded the first time. `at` is where a missing file is
    /// reported.
    fn module(&mut self, path: &Path, shown: String, name: String, at: Span) -> Option<usize> {
        let Ok(real) = fs::canonicalize(path) else {
            self.error(at, format!("cannot find '{shown}'"));
            return None;
        };
        if let Some(&m) = self.modules.get(&real) {
            return Some(m);
        }
        match fs::read_to_string(&real) {
            Ok(text) => Some(self.add(real, shown, name, text)),
            Err(e) => {
                self.error(at, format!("cannot read '{shown}': {e}"));
                None
            }
        }
    }

    fn bind(&mut self, module: usize, name: Ident, target: Target, file: Option<String>) {
        self.program.imports.push(Import {
            module,
            name,
            target,
            file,
        });
    }

    /// Binds a module or directory under `alias`, or else `name`, if it's a valid module name.
    fn bind_module(&mut self, module: usize, alias: Option<Ident>, name: Ident, target: Target) {
        let message = match &alias {
            Some(a) if !is_module_name(&a.name) => {
                format!("module name '{}' must match [a-z][A-Za-z0-9_]*", a.name)
            }
            None if !is_module_name(&name.name) => {
                format!(
                    "'{}' is not a valid module name; import it with 'as'",
                    name.name
                )
            }
            _ => {
                self.bind(module, alias.unwrap_or(name), target, None);
                return;
            }
        };
        let span = alias.map_or(name.span, |a| a.span);
        self.error(span, message);
    }

    /// `use "./a.vz"` or `use "./dir/*"` in module `module`, in the forms of `items`.
    fn file_use(&mut self, module: usize, text: &str, span: Span, items: UseItems) {
        if Path::new(text).is_absolute() {
            let message = "absolute paths are not allowed; use a path relative to this file";
            self.error(span, message);
            return;
        }
        if !text.starts_with("./") && !text.starts_with("../") {
            self.error(span, "a file path must start with './' or '../'");
            return;
        }
        let dir = self.real[module]
            .parent()
            .expect("a file is in a directory")
            .to_path_buf();
        let from = self.files[module].path.clone();
        if let Some(rel) = text.strip_suffix("/*") {
            return self.dir_use(module, &dir.join(rel), &shown(&from, rel), rel, span, items);
        }
        if !text.ends_with(".vz") {
            self.error(span, format!("'{text}' is not a .vz file"));
            return;
        }
        let stem = text[text.rfind('/').map_or(0, |i| i + 1)..text.len() - 3].to_string();
        let shown = shown(&from, text);
        let Some(m) = self.module(&dir.join(text), shown, stem.clone(), span) else {
            return;
        };
        match items {
            UseItems::Whole(alias) => {
                let name = Ident { name: stem, span };
                self.bind_module(module, alias, name, Target::Module(m));
            }
            UseItems::Names(names) => {
                for (name, alias) in names {
                    let target = Target::Item(m, name.clone());
                    self.bind(module, alias.unwrap_or(name), target, None);
                }
            }
            UseItems::All(_) => unreachable!("the parser only accepts '::*' for a directory"),
        }
    }

    /// `use "./dir/*"`, where `path` is the directory and `rel` its path as written.
    fn dir_use(
        &mut self,
        module: usize,
        path: &Path,
        shown_dir: &str,
        rel: &str,
        span: Span,
        items: UseItems,
    ) {
        let Ok(entries) = fs::read_dir(path) else {
            self.error(span, format!("cannot find directory '{rel}'"));
            return;
        };
        let mut files: Vec<String> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "vz"))
            .map(|p| {
                p.file_stem()
                    .expect("has an extension")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        files.sort();
        if files.is_empty() {
            self.error(span, format!("directory '{rel}' has no .vz files"));
            return;
        }
        let load = |l: &mut Self, stem: &str| {
            let file = format!("{stem}.vz");
            let shown = Path::new(shown_dir).join(&file).display().to_string();
            l.module(&path.join(&file), shown, stem.to_string(), span)
        };
        match items {
            UseItems::Whole(alias) => {
                let mut modules = Vec::new();
                for stem in &files {
                    if !is_module_name(stem) {
                        let message = format!(
                            "'{stem}.vz' in '{rel}' is not a valid module name; import it on its own with 'as'"
                        );
                        self.error(span, message);
                    } else if let Some(m) = load(self, stem) {
                        modules.push((stem.clone(), m));
                    }
                }
                let name = rel.rsplit('/').next().expect("split yields one part");
                let name = Ident {
                    name: name.to_string(),
                    span,
                };
                self.bind_module(module, alias, name, Target::Dir(modules));
            }
            UseItems::Names(names) => {
                for (name, alias) in names {
                    if !files.contains(&name.name) {
                        let message = format!("no file '{}.vz' in '{rel}'", name.name);
                        self.error(name.span, message);
                    } else if let Some(m) = load(self, &name.name) {
                        self.bind_module(module, alias, name, Target::Module(m));
                    }
                }
            }
            UseItems::All(star) => {
                for stem in &files {
                    if !is_module_name(stem) {
                        let message = format!(
                            "'{stem}.vz' in '{rel}' is not a valid module name; import it on its own with 'as'"
                        );
                        self.error(star, message);
                    } else if let Some(m) = load(self, stem) {
                        let file = self.files[m].path.clone();
                        let name = Ident {
                            name: stem.clone(),
                            span: star,
                        };
                        self.bind(module, name, Target::Module(m), Some(file));
                    }
                }
            }
        }
    }

    /// `use stdio`, `use stdio::fileio` or `use stdio::{print, read}` in module `module`.
    fn std_use(&mut self, module: usize, path: &[Ident], items: UseItems) {
        match items {
            UseItems::Whole(alias) if path.len() == 1 => {
                let name = &path[0];
                let file = self.std.join(format!("{}.vz", name.name));
                if !file.is_file() {
                    let message = format!("unknown stdlib module '{}'", name.name);
                    self.error(name.span, message);
                    return;
                }
                let shown = file.display().to_string();
                let Some(m) = self.module(&file, shown, name.name.clone(), name.span) else {
                    return;
                };
                self.bind_module(module, alias, name.clone(), Target::Module(m));
            }
            UseItems::Whole(alias) => {
                let (name, parent) = path.split_last().expect("a path has a name");
                if let Some(target) = self.std_name(parent, name) {
                    self.bind_std(module, alias, name.clone(), target);
                }
            }
            UseItems::Names(names) => {
                for (name, alias) in names {
                    if let Some(target) = self.std_name(path, &name) {
                        self.bind_std(module, alias, name, target);
                    }
                }
            }
            UseItems::All(_) => unreachable!("the parser rejects '::*' on a stdlib path"),
        }
    }

    fn bind_std(&mut self, module: usize, alias: Option<Ident>, name: Ident, target: Target) {
        match target {
            Target::Module(_) => self.bind_module(module, alias, name, target),
            _ => self.bind(module, alias.unwrap_or(name), target, None),
        }
    }

    /// What `name` in stdlib module `parent` is: its submodule if there's a file for one, or
    /// else its item. It may not be both.
    fn std_name(&mut self, parent: &[Ident], name: &Ident) -> Option<Target> {
        let rel: Vec<&str> = parent.iter().map(|i| i.name.as_str()).collect();
        let parent_name = rel.join("::");
        let parent_file = self.std.join(format!("{}.vz", rel.join("/")));
        let parent_module = if parent_file.is_file() {
            let shown = parent_file.display().to_string();
            let at = path_span(parent);
            Some(self.module(&parent_file, shown, parent_name.clone(), at)?)
        } else {
            None
        };
        let sub = self
            .std
            .join(rel.join("/"))
            .join(format!("{}.vz", name.name));
        if sub.is_file() {
            if let Some(p) = parent_module
                && self.has_pub(p, &name.name)
            {
                let message = format!(
                    "'{}' is both a module and an item of '{parent_name}'",
                    name.name
                );
                self.error(name.span, message);
                return None;
            }
            let shown = sub.display().to_string();
            let sub_name = format!("{parent_name}::{}", name.name);
            return self
                .module(&sub, shown, sub_name, name.span)
                .map(Target::Module);
        }
        match parent_module {
            Some(p) => Some(Target::Item(p, name.clone())),
            None => {
                let message = format!("unknown stdlib module '{parent_name}'");
                self.error(path_span(parent), message);
                None
            }
        }
    }

    /// Whether module `m` declares a `pub` item named `name`.
    fn has_pub(&self, m: usize, name: &str) -> bool {
        let p = &self.program;
        let is = |module: usize, is_pub: bool, n: &Ident| module == m && is_pub && n.name == name;
        p.funcs.iter().any(|f| is(f.module, f.is_pub, &f.name))
            || p.globals.iter().any(|g| is(g.module, g.is_pub, &g.name))
            || p.enums.iter().any(|e| is(e.module, e.is_pub, &e.name))
            || p.structs.iter().any(|s| is(s.module, s.is_pub, &s.name))
            || p.errors.iter().any(|e| is(e.module, e.is_pub, &e.name))
    }
}

/// The span from the first name of `path` to its last.
fn path_span(path: &[Ident]) -> Span {
    Span {
        start: path[0].span.start,
        end: path[path.len() - 1].span.end,
    }
}

/// Module names follow the function naming rule, and can't be keywords.
fn is_module_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && lexer::keyword(name) == TokenKind::Ident
}

/// The path diagnostics show for `rel`, written in the file shown as `from`: `from`'s directory
/// joined with `rel`, with `.` and `..` folded.
fn shown(from: &str, rel: &str) -> String {
    let mut out = Path::new(from)
        .parent()
        .unwrap_or(Path::new(""))
        .to_path_buf();
    for c in Path::new(rel).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else {
                    out.push("..");
                }
            }
            c => out.push(c),
        }
    }
    out.display().to_string()
}
