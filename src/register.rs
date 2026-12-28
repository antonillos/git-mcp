mod codex;
mod opencode;

#[cfg(test)]
mod register_tests;

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const NAME: &str = "git-mcp";
const WRITE: &str = "--allow-write";
const SCOPE: &str = "--allow-write=";
const ROOT: &str = "--root";
const SIGNER: &str = "--pre-push-signer";
const UNEXPECTED: &str = "Unexpected git-mcp command. Review the existing registration.";
const SYMLINK: &str = "Refusing symlinked configuration";

#[derive(Default)]
struct Flags {
    roots: Vec<String>,
    writes: Vec<String>,
    signers: Vec<String>,
}

fn argument_label(flag: &str) -> String {
    let name = flag.split('=').next().unwrap_or_default();
    if name.starts_with('-') {
        return format!("{:?}", name.chars().take(64).collect::<String>());
    }
    "<positional value>".into()
}

impl Flags {
    fn parse(args: &[String]) -> Result<Self> {
        let mut flags = Self::default();
        let mut tokens = args.iter().peekable();
        while let Some(flag) = tokens.next() {
            let index = args.len() - tokens.len();
            flags.parse_flag(flag, &mut tokens).map_err(|reason| {
                let label = argument_label(flag);
                format!("Unexpected git-mcp command. Argument #{index} {label}: {reason}")
            })?;
        }
        Ok(flags)
    }

    fn parse_flag(
        &mut self,
        flag: &str,
        tokens: &mut std::iter::Peekable<std::slice::Iter<'_, String>>,
    ) -> Result<()> {
        match flag {
            ROOT | SIGNER => {
                let value = tokens
                    .next_if(|s| operand(s))
                    .ok_or("expected a non-empty value after this option, not another flag")?;
                match flag {
                    ROOT => self.roots.push(value.clone()),
                    _ => self.signers.push(value.clone()),
                }
            }
            WRITE => self.writes.push(
                tokens
                    .next_if(|s| operand(s))
                    .map_or_else(|| WRITE.to_owned(), |scope| format!("{SCOPE}{scope}")),
            ),
            scoped if scoped.starts_with(SCOPE) => self.writes.push(flag.to_owned()),
            _ => return self.parse_inline_path(flag),
        }
        self.validate()
    }

    fn parse_inline_path(&mut self, flag: &str) -> Result<()> {
        let (paths, kind, value) = match flag.split_once('=') {
            Some((ROOT, value)) => (&mut self.roots, "root", value),
            Some((SIGNER, value)) => (&mut self.signers, "signer", value),
            _ => return Err("unrecognized argument".into()),
        };
        if !operand(value) {
            return Err(format!("expected a non-empty {kind} path, not another flag").into());
        }
        paths.push(value.to_owned());
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        if self.global() && self.writes.iter().any(|flag| flag.starts_with(SCOPE)) {
            return Err("cannot combine global and scoped --allow-write".into());
        }
        Ok(())
    }

    fn global(&self) -> bool {
        self.writes.iter().any(|flag| flag == WRITE)
    }
}

fn operand(token: &str) -> bool {
    !token.is_empty() && !token.starts_with('-')
}

struct Registration {
    binary: String,
    flags: Flags,
}

impl Registration {
    fn command(&self, binary: &str, args: &[String]) -> Result<Vec<String>> {
        if Path::new(binary).file_name().and_then(|p| p.to_str()) != Some(NAME) {
            return Err("Expected command[0] to name the git-mcp executable".into());
        }
        let existing = Flags::parse(args)?;
        self.check_roots(&existing)?;
        let roots = ordered_unique(existing.roots.iter().chain(&self.flags.roots).cloned());
        if roots.is_empty() {
            return Err("Expected at least one root directory".into());
        }
        let flags = if self.flags.writes.is_empty() {
            &existing.writes
        } else {
            &self.flags.writes
        };
        let writes = flags
            .iter()
            .map(|flag| normalize_flag(flag, &roots))
            .collect::<Result<Vec<_>>>()?;
        Ok(std::iter::once(self.binary.clone())
            .chain(ordered_unique(writes))
            .chain(
                ordered_unique(existing.signers)
                    .into_iter()
                    .flat_map(|signer| [SIGNER.to_owned(), signer]),
            )
            .chain(roots.into_iter().flat_map(|root| [ROOT.to_owned(), root]))
            .collect())
    }

    fn check_roots(&self, existing: &Flags) -> Result<()> {
        if self.flags.global() && !contains_all(&self.flags.roots, &existing.roots) {
            return Err("List every existing root explicitly to enable writes".into());
        }
        if existing.global()
            && self.flags.writes.is_empty()
            && !contains_all(&existing.roots, &self.flags.roots)
        {
            return Err(
                "Cannot add roots to a writable registration without explicit --allow-write".into(),
            );
        }
        Ok(())
    }
}

fn contains_all(haystack: &[String], needles: &[String]) -> bool {
    needles.iter().all(|root| haystack.contains(root))
}

fn ordered_unique(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|item| seen.insert(item.clone()))
        .collect()
}

fn normalize_flag(flag: &str, roots: &[String]) -> Result<String> {
    let Some(directory) = flag.strip_prefix(SCOPE).map(Path::new) else {
        return Ok(flag.to_owned());
    };
    if !directory.is_absolute() {
        return Err("Expected an absolute write directory".into());
    }
    let scope = fs::canonicalize(directory)?;
    if !scope.is_dir() {
        return Err("Expected an absolute write directory".into());
    }
    if !roots
        .iter()
        .any(|root| scope.starts_with(resolve_root(Path::new(root))))
    {
        return Err("Write directory must be at or below a configured root".into());
    }
    Ok(format!("{SCOPE}{}", scope.display()))
}

// Resolve a missing legacy root through its existing ancestors as well.
fn resolve_root(path: &Path) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(path) {
        return canonical;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => resolve_root(parent).join(name),
        _ => path.to_owned(),
    }
}

pub fn run(binary: OsString, args: Vec<OsString>) -> Result<()> {
    let args = args
        .into_iter()
        .map(|arg| arg.into_string().map_err(|_| UNEXPECTED));
    let binary = binary.into_string().map_err(|_| UNEXPECTED)?;
    let mut flags = Flags::parse(&args.collect::<std::result::Result<Vec<_>, _>>()?)?;
    if !flags.signers.is_empty() {
        return Err(UNEXPECTED.into());
    }
    flags.roots = flags
        .roots
        .iter()
        .map(|root| directory(root))
        .collect::<Result<_>>()?;
    Registration { binary, flags }.apply()
}

fn directory(root: &str) -> Result<String> {
    let root = Path::new(root);
    if !root.is_absolute() {
        return Err("Expected an absolute root directory".into());
    }
    let root = fs::canonicalize(root).map_err(|_| "Expected a directory")?;
    if !root.is_dir() {
        return Err("Expected a directory".into());
    }
    Ok(root
        .into_os_string()
        .into_string()
        .map_err(|_| UNEXPECTED)?)
}

fn config_home(variable: &str, default: &str) -> Result<PathBuf> {
    env::var_os(variable)
        .map(PathBuf::from)
        .or_else(|| env::home_dir().map(|home| home.join(default)))
        .ok_or_else(|| "Could not determine the home directory".into())
}

impl Registration {
    fn apply(&self) -> Result<()> {
        let selected =
            opencode::select(&config_home("XDG_CONFIG_HOME", ".config")?.join("opencode"))?;
        let codex = config_home("CODEX_HOME", ".codex")?.join("config.toml");
        let plans = [
            Plan::new(codex, "", self, codex::merge)?,
            Plan::new(selected, "{}", self, opencode::merge)?,
        ];
        plans.into_iter().try_for_each(Plan::apply)
    }
}

fn symlink(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|metadata| metadata.is_symlink())
}

fn check_parents(path: &Path) -> Result<()> {
    if std::path::absolute(path)?.ancestors().any(symlink) {
        return Err(SYMLINK.into());
    }
    Ok(())
}

fn snapshot(path: &Path, default: &str) -> io::Result<String> {
    match fs::read_to_string(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(default.to_owned()),
        result => result,
    }
}

fn prepare_parent(path: &Path) -> Result<()> {
    check_parents(path)?;
    fs::create_dir_all(path)?;
    check_parents(path)
}

struct Plan {
    path: PathBuf,
    default: &'static str,
    old: String,
    new: String,
}

impl Plan {
    fn new(
        path: PathBuf,
        default: &'static str,
        input: &Registration,
        merge: fn(&str, &Registration) -> Result<String>,
    ) -> Result<Self> {
        check_parents(&path)?;
        let old = snapshot(&path, default)?;
        let new = merge(&old, input)
            .map_err(|error| format!("Cannot process configuration {}: {error}", path.display()))?;
        if merge(&new, input)? != new {
            return Err("Unstable registration".into());
        }
        Ok(Self {
            path,
            default,
            old,
            new,
        })
    }

    fn apply(self) -> Result<()> {
        if self.old == self.new {
            return Ok(());
        }
        let parent = self
            .path
            .parent()
            .ok_or("Expected a configuration directory")?;
        prepare_parent(parent)?;
        let mut pending = tempfile::NamedTempFile::new_in(parent)?;
        pending.write_all(self.new.as_bytes())?;
        self.confirm_snapshot()?;
        pending.persist(&self.path)?;
        Ok(())
    }

    fn confirm_snapshot(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            check_parents(parent)?;
        }
        if symlink(&self.path) || snapshot(&self.path, self.default)? != self.old {
            return Err("Configuration changed during registration".into());
        }
        Ok(())
    }
}
