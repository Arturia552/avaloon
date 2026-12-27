use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::{self, Error},
    path::{Path, PathBuf},
    process::{Command, ExitCode},
};

fn git(tree: &Path, args: &[&str]) -> io::Result<String> {
    let output = Command::new("git").current_dir(tree).args(args).output()?;
    if !output.status.success() {
        return Err(Error::other(String::from_utf8_lossy(&output.stderr)));
    }
    String::from_utf8(output.stdout).map_err(Error::other)
}

fn manifest_for(path: &Path, tree: &Path) -> Option<PathBuf> {
    path.ancestors()
        .filter(|dir| dir.starts_with(tree))
        .map(|dir| dir.join("Cargo.toml"))
        .find(|file| file.is_file())
}

fn join_git_path(tree: &Path, relative: &str) -> PathBuf {
    let mut path = tree.to_path_buf();
    for segment in relative.split('/') {
        path.push(segment);
    }
    path
}

fn matches_crate_file(tree: &Path, manifest: &Path, files: &str) -> bool {
    files.split_terminator('\0').any(|name| {
        let file = name.rsplit('/').next().unwrap_or(name);
        if !(Path::new(file).extension().is_some_and(|ext| ext == "rs")
            || matches!(file, "Cargo.toml" | "Cargo.lock"))
        {
            return false;
        }
        let path = join_git_path(tree, name);
        manifest_for(path.parent().unwrap_or(tree), tree).as_deref() == Some(manifest)
    })
}

fn changed_crate_for_bases(tree: &Path, manifest: &Path, bases: &[String]) -> io::Result<bool> {
    let mut checked_added = false;
    for base in bases {
        let tracked = git(
            tree,
            &["diff", "--name-only", "--no-renames", "-z", base, "--"],
        )?;
        if matches_crate_file(tree, manifest, &tracked) {
            return Ok(true);
        }
        if !checked_added {
            checked_added = true;
            let added = git(tree, &["ls-files", "--others", "--exclude-standard", "-z"])?;
            if matches_crate_file(tree, manifest, &added) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn executable_name(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.strip_suffix(".exe")
        .or_else(|| name.strip_suffix(".cmd"))
        .or_else(|| name.strip_suffix(".bat"))
        .unwrap_or(name)
}

fn help(args: &[&str]) -> bool {
    matches!(args, ["--version" | "-V" | "--help" | "-h"] | ["help", ..])
        || matches!(args, [sub, "--help" | "-h"] if !sub.starts_with('-'))
}

fn cargo_subcommand<'a>(mut args: &[&'a str]) -> Option<&'a str> {
    while let Some((&arg, rest)) = args.split_first() {
        args = match arg {
            "--color" | "--config" | "--manifest-path" | "-Z" | "-C" => rest.get(1..)?,
            _ if arg.starts_with(['+', '-']) => rest,
            _ => return Some(arg),
        };
    }
    None
}

fn python_test(mut args: &[&str]) -> bool {
    while let Some((&arg, rest)) = args.split_first() {
        args = match arg {
            "-m" => return matches!(rest, ["unittest" | "pytest", tail @ ..] if !info_only(tail)),
            "-W" | "-X" => rest.get(1..).unwrap_or_default(),
            "-c" | "-" | "--" => return false,
            _ if arg.starts_with("-m") => {
                return matches!(&arg[2..], "unittest" | "pytest") && !info_only(rest);
            }
            _ if arg.starts_with("-c") || !arg.starts_with('-') => return false,
            _ => rest,
        };
    }
    false
}

fn info_only(args: &[&str]) -> bool {
    args.iter()
        .take_while(|&&arg| arg != "--")
        .any(|&arg| matches!(arg, "--version" | "--help" | "-h"))
}

fn node_test(args: &[&str]) -> bool {
    let mut test = false;
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        match arg {
            "--" | "-" => break,
            "--test" => test = true,
            "--check" | "-c" | "--help" | "-h" | "--version" | "-v" | "--eval" | "-e"
            | "--print" | "-p" | "--run" => return false,
            "-r"
            | "--require"
            | "--import"
            | "--loader"
            | "--experimental-loader"
            | "-C"
            | "--conditions"
            | "--env-file"
            | "--env-file-if-exists"
            | "--title"
            | "--test-name-pattern"
            | "--test-skip-pattern"
            | "--test-reporter"
            | "--test-reporter-destination"
            | "--test-concurrency"
            | "--test-timeout"
            | "--input-type"
            | "--experimental-default-type" => {
                args.next();
            }
            _ if arg.starts_with("--eval=")
                || arg.starts_with("--print=")
                || arg.starts_with("-e")
                || arg.starts_with("-p") =>
            {
                return false;
            }
            _ if !arg.starts_with('-') => break,
            _ => (),
        }
    }
    test
}

enum CargoCheckTarget<'a> {
    CurrentDir,
    Manifest(&'a str),
}

fn allowed_cargo_check<'a>(args: &[&'a str]) -> Option<CargoCheckTarget<'a>> {
    match args {
        ["check"] | ["check", "--tests"] => Some(CargoCheckTarget::CurrentDir),
        ["check", "--manifest-path", manifest]
        | ["check", "--tests", "--manifest-path", manifest]
        | ["check", "--manifest-path", manifest, "--tests"]
            if !manifest.is_empty() && !manifest.starts_with('-') =>
        {
            Some(CargoCheckTarget::Manifest(manifest))
        }
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Restriction {
    Test,
    Build,
}

impl Restriction {
    fn error(self) -> Error {
        Error::other(match self {
            Self::Test => "测试由工作台在候选阶段运行。",
            Self::Build => {
                "重型验证已留到候选阶段。TS/TSX 由工作台运行 tsc。Rust 改动可运行 cargo check --tests --manifest-path <受影响的 Cargo.toml>。"
            }
        })
    }
}

fn direct(tool: &str, args: &[&str], nsh_restrictions: bool) -> Option<Restriction> {
    if matches!(tool, "cargo" | "nsh" | "go") && help(args) {
        return None;
    }
    let nsh = args
        .iter()
        .copied()
        .skip_while(|arg| matches!(*arg, "-v" | "--verbose"))
        .next();
    let test = match tool {
        "cargo" => matches!(cargo_subcommand(args), Some("test" | "t")),
        "node" => node_test(args),
        "nsh" => nsh == Some("test"),
        "go" => {
            matches!(args, ["test", ..] | ["-C", _, "test", ..])
                || matches!(args, [dir, "test", ..] if dir.starts_with("-C="))
        }
        "python" | "python3" | "py" => python_test(args),
        "pytest" | "py.test" => {
            !info_only(args)
                && !args
                    .iter()
                    .any(|arg| matches!(*arg, "--fixtures" | "--collect-only" | "--co"))
        }
        "jest" => {
            !info_only(args)
                && !args.iter().take_while(|&&arg| arg != "--").any(|arg| {
                    matches!(
                        *arg,
                        "-v" | "--showConfig" | "--listTests" | "--init" | "--clearCache"
                    )
                })
        }
        "vitest" => !info_only(args) && !matches!(args, ["-v"] | ["list" | "init" | "bench", ..]),
        _ => false,
    };
    if test {
        return Some(Restriction::Test);
    }
    if !nsh_restrictions {
        return None;
    }
    let build = match tool {
        "nsh" => matches!(
            args.iter().find(|arg| !arg.starts_with('-')).copied(),
            Some("check" | "dev" | "run" | "build" | "package" | "publish")
        ),
        "cargo" => match cargo_subcommand(args) {
            Some("check") => allowed_cargo_check(args).is_none(),
            Some(
                "c" | "build" | "b" | "run" | "r" | "bench" | "doc" | "rustc" | "rustdoc"
                | "clippy" | "fix" | "install" | "package" | "publish",
            ) => true,
            _ => false,
        },
        _ => false,
    };
    build.then_some(Restriction::Build)
}

// Only interpret literal shell commands and command separators. Leave shell programs opaque.
fn shell_commands(script: &str) -> Option<Vec<Vec<String>>> {
    let mut commands = Vec::new();
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut started = false;
    let mut needs_command = false;
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (None | Some('"'), '\\') => {
                let next = chars.next()?;
                if !matches!(next, ' ' | '\'' | '"' | '\\' | ';' | '&' | '|') {
                    return None;
                }
                started = true;
                word.push(next);
            }
            (None | Some('"'), '`') | (None, '(' | ')' | '{' | '}' | '<' | '>' | '#' | '^') => {
                return None;
            }
            (None | Some('"'), '$') if chars.peek() == Some(&'(') => return None,
            (None, c) if c.is_whitespace() || matches!(c, ';' | '&' | '|') => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
                if matches!(c, ';' | '&' | '|' | '\n') {
                    if words.is_empty() {
                        if c == '\n' {
                            continue;
                        }
                        return None;
                    }
                    let doubled = matches!(c, '&' | '|') && chars.next_if_eq(&c).is_some();
                    needs_command = c == '|' || doubled;
                    commands.push(std::mem::take(&mut words));
                }
            }
            _ => {
                started = true;
                word.push(c);
            }
        }
    }
    if quote.is_some() {
        return None;
    }
    if started {
        words.push(word);
    }
    if !words.is_empty() {
        commands.push(words);
    } else if needs_command {
        return None;
    }
    Some(commands)
}

type Scripts = HashMap<String, String>;

// The guard is compiled by rustc as a standalone executable. Keep the manifest reader
// self-contained so package managers with an embedded runtime work on a minimal PATH.
struct Json<'a>(&'a str);

impl<'a> Json<'a> {
    fn space(&mut self) {
        self.0 = self.0.trim_start_matches([' ', '\t', '\r', '\n']);
    }

    fn take(&mut self, prefix: &str) -> bool {
        if let Some(rest) = self.0.strip_prefix(prefix) {
            self.0 = rest;
            true
        } else {
            false
        }
    }

    fn hex_quad(&mut self) -> Option<u16> {
        let digits = self.0.get(..4)?;
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let value = u16::from_str_radix(digits, 16).ok()?;
        self.0 = &self.0[4..];
        Some(value)
    }

    fn string(&mut self) -> Option<String> {
        self.0 = self.0.strip_prefix('"')?;
        let mut out = String::new();
        loop {
            let end = self
                .0
                .find(|c: char| c == '"' || c == '\\' || c <= '\u{1f}')?;
            out.push_str(&self.0[..end]);
            self.0 = &self.0[end..];
            if self.take("\"") {
                return Some(out);
            }
            self.0 = self.0.strip_prefix('\\')?;
            let escape = self.0.chars().next()?;
            self.0 = &self.0[escape.len_utf8()..];
            out.push(match escape {
                '"' | '\\' | '/' => escape,
                'b' => '\x08',
                'f' => '\x0c',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                'u' => {
                    let high = self.hex_quad()?;
                    if (0xd800..=0xdbff).contains(&high) {
                        self.0 = self.0.strip_prefix("\\u")?;
                        let low = self.hex_quad()?;
                        if !(0xdc00..=0xdfff).contains(&low) {
                            return None;
                        }
                        char::from_u32(
                            0x10000 + ((u32::from(high) - 0xd800) << 10) + u32::from(low) - 0xdc00,
                        )?
                    } else {
                        char::from_u32(high.into())?
                    }
                }
                _ => return None,
            });
        }
    }

    fn digits(&mut self) -> Option<()> {
        let rest = self.0.trim_start_matches(|c: char| c.is_ascii_digit());
        if rest.len() == self.0.len() {
            return None;
        }
        self.0 = rest;
        Some(())
    }

    fn object(&mut self, depth: usize, mut field: impl FnMut(String, &'a str)) -> Option<()> {
        self.0 = self.0.strip_prefix('{')?;
        self.space();
        if self.take("}") {
            return Some(());
        }
        loop {
            let key = self.string()?;
            self.space();
            self.0 = self.0.strip_prefix(':')?;
            self.space();
            let start = self.0;
            self.value(depth + 1)?;
            field(key, &start[..start.len() - self.0.len()]);
            self.space();
            if self.take("}") {
                return Some(());
            }
            self.0 = self.0.strip_prefix(',')?;
            self.space();
        }
    }

    fn value(&mut self, depth: usize) -> Option<()> {
        if depth > 128 {
            return None;
        }
        match self.0.as_bytes().first()? {
            b'{' => self.object(depth, |_, _| ()),
            b'[' => {
                self.take("[");
                self.space();
                if self.take("]") {
                    return Some(());
                }
                loop {
                    self.value(depth + 1)?;
                    self.space();
                    if self.take("]") {
                        return Some(());
                    }
                    self.0 = self.0.strip_prefix(',')?;
                    self.space();
                }
            }
            b'"' => self.string().map(drop),
            b't' => self.take("true").then_some(()),
            b'f' => self.take("false").then_some(()),
            b'n' => self.take("null").then_some(()),
            b'-' | b'0'..=b'9' => {
                self.take("-");
                if !self.take("0") {
                    self.digits()?;
                }
                if self.take(".") {
                    self.digits()?;
                }
                if self.take("e") || self.take("E") {
                    if !self.take("-") {
                        self.take("+");
                    }
                    self.digits()?;
                }
                Some(())
            }
            _ => None,
        }
    }
}

fn read_scripts(package: &Path) -> Option<Scripts> {
    let data = fs::read_to_string(package).ok()?;
    let mut json = Json(data.trim_start_matches('\u{feff}'));
    json.space();
    let mut member = None;
    json.object(0, |name, value| {
        if name == "scripts" {
            member = Some(value);
        }
    })?;
    json.space();
    if !json.0.is_empty() {
        return None;
    }
    let mut scripts = Scripts::new();
    if let Some(value) = member {
        Json(value).object(0, |key, value| {
            if let Some(script) = Json(value).string() {
                scripts.insert(key, script);
            } else {
                scripts.remove(&key);
            }
        })?;
    }
    Some(scripts)
}

fn package_dir(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .find(|dir| dir.join("package.json").is_file())?
        .canonicalize()
        .ok()
}

fn manager_builtin(tool: &str, name: &str) -> bool {
    let commands = match tool {
        "pnpm" => "add adduser approve-builds audit bin bugs c cache cat-file cat-index ci clean-install
            completion config create dedupe deprecate dislink dist-tag dist-tags docs doctor env fetch
            find find-hash get help home i ic ignored-builds import info init install install-clean
            install-test it la licenses link list ll ln login logout ls m multi outdated owner owners pack
            pack-app patch patch-commit patch-remove peers ping pkg pm prune publish recursive remove
            repo rm root rt run run-script runtime s sbom se search self-update set set-script show ss stage star stars
            store un undeprecate uni uninstall unlink unpublish unstar up update upgrade v version
            view whoami why with",
        "yarn" => "access add audit autoclean bin builder cache check config constraints create dedupe
            dlx exec explain generate-lock-entry global help import info init install licenses link list
            lockfile login logout node npm outdated owner pack patch patch-commit plugin policies prune
            publish rebuild remove run search set stage tag team unlink unplug up upgrade upgrade-interactive
            version versions why workspace workspaces",
        _ => return false,
    };
    commands.split_ascii_whitespace().any(|cmd| cmd == name)
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ScriptCall {
    dir: PathBuf,
    name: String,
    args: Vec<String>,
    npm: bool,
    ignore_scripts: Option<bool>,
    fallback: Option<Restriction>,
}

enum Visit {
    Call(ScriptCall),
    Leave(PathBuf, String),
}

fn command(
    tool: &str,
    args: &[&str],
    cwd: &Path,
    nsh_restrictions: bool,
    mut ignore_scripts: Option<bool>,
    pending: &mut Vec<Visit>,
) -> Option<Restriction> {
    if tool.contains(['$', '%', '*', '?']) {
        return None;
    }
    let tool = executable_name(tool);
    if !matches!(tool, "npm" | "npx" | "pnpm" | "yarn") {
        return direct(tool, args, nsh_restrictions);
    }
    if (tool == "npm" && help(args))
        || matches!(args, ["help", ..] | ["--help" | "-h" | "--version" | "-V"])
    {
        return None;
    }
    let mut prefix = None;
    let mut workspace = false;
    let mut words = Vec::new();
    let mut iter = args.iter().copied().peekable();
    while let Some(arg) = iter.next() {
        match arg {
            "--" => {
                words.extend(iter);
                break;
            }
            "--package" | "-p" if matches!(tool, "npm" | "npx") => {
                iter.next()?;
            }
            _ if matches!(tool, "npm" | "npx") && arg.starts_with("--package=") => (),
            "--prefix" | "--dir" | "--cwd" | "-C" => prefix = Some(iter.next()?),
            _ if arg.starts_with("--prefix=") => prefix = arg.strip_prefix("--prefix="),
            "-w" | "--workspace" | "--filter" => {
                iter.next()?;
                workspace = true;
            }
            "--workspaces" | "-r" | "--recursive" => workspace = true,
            _ if arg.starts_with("--workspace=") || arg.starts_with("--filter=") => {
                workspace = true
            }
            "--ignore-scripts" if tool == "npm" => {
                ignore_scripts = Some(match iter.peek() {
                    Some(&"true" | &"false") => iter.next()? == "true",
                    _ => true,
                });
            }
            "--no-ignore-scripts" | "--ignore-scripts=false" if tool == "npm" => {
                ignore_scripts = Some(false)
            }
            "--ignore-scripts=true" if tool == "npm" => ignore_scripts = Some(true),
            "-s" | "--silent" | "--if-present" | "-y" | "--yes" | "--no-install" => (),
            _ if tool == "npm" && arg.starts_with('-') => {
                // npm consumes options before its delimiter. Unknown manager options
                // before the command can also consume the next positional argument.
                if matches!(words.as_slice(), [] | ["exec" | "run" | "run-script"]) {
                    return None;
                }
            }
            _ => {
                words.push(arg);
                if tool == "npx"
                    || (matches!(tool, "pnpm" | "yarn")
                        && (words.len() > 1
                            || !matches!(arg, "run" | "run-script" | "exec" | "dlx")))
                {
                    words.extend(iter);
                    break;
                }
            }
        }
    }
    let (&sub, rest) = words.split_first()?;
    let binary = match (tool, sub) {
        ("npx", _) => Some(words.as_slice()),
        ("npm" | "pnpm" | "yarn", "exec") | ("pnpm" | "yarn", "dlx") => Some(rest),
        ("yarn", "node") => return direct("node", rest, nsh_restrictions),
        _ => None,
    };
    if let Some(binary) = binary {
        let (name, args) = binary.split_first()?;
        return direct(executable_name(name), args, nsh_restrictions);
    }
    if workspace {
        return None;
    }
    let (name, args, fallback) = match (sub, rest) {
        ("run" | "run-script", [script, args @ ..]) if !script.starts_with('-') => {
            (*script, args, None)
        }
        ("test" | "start" | "restart" | "stop", _) => (sub, rest, None),
        ("t" | "tst", _) if tool == "npm" => ("test", rest, None),
        _ if matches!(tool, "pnpm" | "yarn")
            && !sub.starts_with('-')
            && !manager_builtin(tool, sub) =>
        {
            (sub, rest, direct(sub, rest, nsh_restrictions))
        }
        _ => return None,
    };
    let dir = match prefix {
        Some(prefix) => cwd.join(prefix).canonicalize().ok()?,
        None => package_dir(cwd)?,
    };
    pending.push(Visit::Call(ScriptCall {
        dir,
        name: name.to_owned(),
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        npm: tool == "npm",
        ignore_scripts,
        fallback,
    }));
    None
}

fn npm_ignore_scripts(dir: &Path) -> Option<bool> {
    let npm = fs::read_to_string(env::current_exe().ok()?.with_file_name("real-npm")).ok()?;
    let result = Command::new(npm)
        .current_dir(dir)
        .args(["config", "get", "ignore-scripts", "--workspaces=false"])
        .output()
        .ok()?;
    if !result.status.success() {
        return None;
    }
    std::str::from_utf8(&result.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()
}

fn restriction(
    tool: &str,
    args: &[&str],
    cwd: &Path,
    nsh_restrictions: bool,
) -> Option<Restriction> {
    let mut pending = Vec::new();
    let mut active = HashSet::new();
    let mut seen = HashSet::new();
    let mut packages = HashMap::new();
    let mut npm_config = HashMap::new();
    let ignore_scripts = env::var("npm_config_ignore_scripts")
        .or_else(|_| env::var("NPM_CONFIG_IGNORE_SCRIPTS"))
        .ok()
        .and_then(|s| s.parse::<bool>().ok());
    if let Some(rule) = command(
        tool,
        args,
        cwd,
        nsh_restrictions,
        ignore_scripts,
        &mut pending,
    ) {
        return Some(rule);
    }
    while let Some(visit) = pending.pop() {
        let call = match visit {
            Visit::Leave(dir, name) => {
                active.remove(&(dir, name));
                continue;
            }
            Visit::Call(call) => call,
        };
        let key = (call.dir.clone(), call.name.clone());
        if active.contains(&key) || !seen.insert(call.clone()) {
            continue;
        }
        let Some(scripts) = packages
            .entry(call.dir.clone())
            .or_insert_with(|| read_scripts(&call.dir.join("package.json")))
        else {
            continue;
        };
        let body =
            scripts
                .get(&call.name)
                .map(String::as_str)
                .or_else(|| match call.name.as_str() {
                    "restart" if call.npm => Some("npm stop --if-present && npm start"),
                    "start" if call.npm && call.dir.join("server.js").is_file() => {
                        Some("node server.js")
                    }
                    "env" if call.npm => Some("env"),
                    _ => None,
                });
        let Some(body) = body else {
            if call.fallback.is_some() {
                return call.fallback;
            }
            continue;
        };
        active.insert(key.clone());
        pending.push(Visit::Leave(key.0, key.1));
        let pre = scripts.get(&format!("pre{}", call.name));
        let post = scripts.get(&format!("post{}", call.name));
        let mut ignore = call.ignore_scripts;
        let hooks = call.npm && (pre.is_some() || post.is_some()) && {
            ignore = ignore.or_else(|| {
                *npm_config
                    .entry(call.dir.clone())
                    .or_insert_with(|| npm_ignore_scripts(&call.dir))
            });
            ignore == Some(false)
        };
        for (script, forwarded) in [
            (pre.filter(|_| hooks).map(String::as_str), &[][..]),
            (Some(body), call.args.as_slice()),
            (post.filter(|_| hooks).map(String::as_str), &[][..]),
        ] {
            let Some(mut commands) = script.and_then(|s| shell_commands(s)) else {
                continue;
            };
            if let Some(last) = commands.last_mut() {
                last.extend_from_slice(forwarded);
            }
            for words in &commands {
                let mut words = words.iter().map(String::as_str);
                let mut local_ignore = ignore;
                let Some(tool) = words.find(|word| {
                    let Some((key, value)) = word.split_once('=') else {
                        return true;
                    };
                    if key.eq_ignore_ascii_case("npm_config_ignore_scripts") {
                        local_ignore = value.parse().ok();
                    }
                    key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                }) else {
                    continue;
                };
                if matches!(tool, "cd" | "pushd" | "popd") {
                    break;
                }
                if let Some(rule) = command(
                    tool,
                    &words.collect::<Vec<_>>(),
                    &call.dir,
                    nsh_restrictions,
                    local_ignore,
                    &mut pending,
                ) {
                    return Some(rule);
                }
            }
        }
    }
    None
}

struct TreeScope {
    tree: PathBuf,
    bases: Vec<String>,
}

fn read_tree_entry(path: &Path) -> io::Result<Option<(PathBuf, String)>> {
    let data = match fs::read_to_string(path) {
        Ok(data) => data,
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || (cfg!(windows) && error.kind() == io::ErrorKind::PermissionDenied) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let mut json = Json(data.trim_start_matches('\u{feff}'));
    json.space();
    let mut tree = None;
    let mut base = None;
    let Some(()) = json.object(0, |key, value| match key.as_str() {
        "tree" => tree = Json(value).string(),
        "base" => base = Json(value).string(),
        _ => (),
    }) else {
        return Ok(None);
    };
    json.space();
    if !json.0.is_empty() {
        return Ok(None);
    }
    let (Some(tree), Some(base)) = (tree, base) else {
        return Ok(None);
    };
    match PathBuf::from(tree).canonicalize() {
        Ok(canonical) => Ok(Some((canonical, base))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn load_trees(bin: &Path) -> io::Result<Vec<(PathBuf, String)>> {
    let single = bin.join("tree");
    if single.is_file() {
        let tree = PathBuf::from(fs::read_to_string(single)?).canonicalize()?;
        let base = fs::read_to_string(bin.join("base"))?;
        return Ok(vec![(tree, base)]);
    }
    let trees_dir = bin.join("trees");
    let entries_iter = match fs::read_dir(&trees_dir) {
        Ok(iter) => iter,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut entries = Vec::new();
    for entry in entries_iter {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        if let Some(pair) = read_tree_entry(&entry.path())? {
            entries.push(pair);
        }
    }
    Ok(entries)
}

fn match_longest_tree(trees: &[(PathBuf, String)], path: &Path) -> Option<TreeScope> {
    let mut best_len = 0usize;
    let mut best_tree: Option<&Path> = None;
    let mut bases = Vec::new();
    for (tree, base) in trees {
        if !path.starts_with(tree) {
            continue;
        }
        if best_tree == Some(tree.as_path()) {
            bases.push(base.clone());
            continue;
        }
        let depth = tree.components().count();
        if best_tree.is_none() || depth > best_len {
            best_len = depth;
            best_tree = Some(tree.as_path());
            bases.clear();
            bases.push(base.clone());
        }
    }
    best_tree.map(|tree| TreeScope {
        tree: tree.to_path_buf(),
        bases,
    })
}

fn run() -> io::Result<i32> {
    let exe = env::current_exe()?;
    let bin = exe.parent().unwrap();
    let tool = executable_name(exe.file_name().and_then(|n| n.to_str()).unwrap_or(""));
    let args: Vec<_> = env::args_os().skip(1).collect();
    let words: Vec<_> = args.iter().map(|a| a.to_str().unwrap_or("")).collect();
    let cwd = env::current_dir()?;
    let nsh_restrictions = bin.join("tree").is_file() || bin.join("trees").is_dir();
    if let Some(rule) = restriction(tool, &words, &cwd, nsh_restrictions) {
        return Err(rule.error());
    }
    let blocked = || Restriction::Build.error();
    if tool == "compiler-guard"
        && matches!(
            words.as_slice(),
            [_, "-vV" | "-V" | "--version" | "--print=sysroot"] | [_, "--print", "sysroot"]
        )
    {
        return Ok(Command::new(&args[0])
            .args(&args[1..])
            .status()?
            .code()
            .unwrap_or(1));
    }
    if tool == "compiler-guard" {
        return Err(blocked());
    }
    let real = fs::read_to_string(bin.join(format!("real-{tool}")))?;
    let mut cmd = Command::new(real);
    cmd.args(&args);
    if nsh_restrictions && tool == "cargo" && !help(&words) {
        let (scope, manifest) = match allowed_cargo_check(&words) {
            Some(CargoCheckTarget::CurrentDir) => {
                let cwd = cwd.canonicalize()?;
                let trees = load_trees(bin)?;
                let scope = match_longest_tree(&trees, &cwd).ok_or_else(blocked)?;
                let manifest = manifest_for(&cwd, &scope.tree)
                    .ok_or_else(blocked)?
                    .canonicalize()?;
                if !manifest.starts_with(&scope.tree) {
                    return Err(blocked());
                }
                (scope, manifest)
            }
            Some(CargoCheckTarget::Manifest(manifest)) => {
                let manifest = PathBuf::from(manifest).canonicalize()?;
                let trees = load_trees(bin)?;
                let scope = match_longest_tree(&trees, &manifest).ok_or_else(blocked)?;
                (scope, manifest)
            }
            None => return Ok(cmd.status()?.code().unwrap_or(1)),
        };
        if !changed_crate_for_bases(&scope.tree, &manifest, &scope.bases)? {
            return Err(blocked());
        }
        match fs::read_to_string(bin.join("previous-wrapper")) {
            Ok(wrapper) => cmd.env("RUSTC_WRAPPER", wrapper),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                cmd.env_remove("RUSTC_WRAPPER")
            }
            Err(error) => return Err(error),
        };
    }
    Ok(cmd.status()?.code().unwrap_or(1))
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code as u8),
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
