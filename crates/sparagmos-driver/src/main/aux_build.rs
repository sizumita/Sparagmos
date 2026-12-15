//! Auxiliary crates: scanning source declarations and compiling aux sources.

use super::Mode;


/// The crate type an auxiliary source declares for itself
/// (`#![crate_type = "..."]`), if any. When a source declares one,
/// the declaration decides the artifact kind and the driver passes
/// no `--crate-type` of its own.
pub(crate) fn declared_crate_type(src: &str) -> Option<String> {
    declared_inner_attr(src, "crate_type")
}

/// Every crate type an auxiliary source declares for itself, in
/// declaration order. A source may declare several crate types
/// (rustc builds one artifact per declared type): the
/// dylib-dep helper declares `cdylib` and then `rlib`, so the
/// first declaration alone does not decide whether the build
/// produced a linkable artifact.
pub(crate) fn declared_crate_types(src: &str) -> Vec<String> {
    declared_inner_attrs(src, "crate_type")
}

/// The crate name an auxiliary source declares for itself
/// (`#![crate_name = "..."]`), if any. When a source declares one,
/// the declaration is the crate's name (compiletest links the crate
/// under it, and the test refers to it by it), so the driver passes
/// no `--crate-name` of its own — rustc rejects a `--crate-name`
/// that differs from the declaration.
pub(crate) fn declared_crate_name(src: &str) -> Option<String> {
    declared_inner_attr(src, "crate_name")
}

/// Read an inner-attribute string value (`#![<attr> = "..."]`) from
/// a source file. Only a real inner attribute at the top of the
/// file counts — one written inside a comment does not (the
/// open-ns auxiliary `open-ns-my_api_core.rs` carries
/// `// #![crate_name = "my_api::core"]` as a comment, and treating
/// it as a declaration made the driver look for an artifact under
/// a namespaced name the build never produced).
fn declared_inner_attr(src: &str, attr: &str) -> Option<String> {
    declared_inner_attrs(src, attr).into_iter().next()
}

fn declared_inner_attrs(src: &str, attr: &str) -> Vec<String> {
    let mut values = Vec::new();
    for line in src.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if !line.starts_with("#![") {
            break;
        }
        let Some(rest) = line[3..].trim_start().strip_prefix(attr) else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('"') else {
            continue;
        };
        let Some(end) = rest.find('"') else {
            continue;
        };
        values.push(rest[..end].to_string());
    }
    values
}

/// First `error` line of a compiler's stderr, for failure reasons.
fn first_error_line(stderr: &str) -> String {
    for line in stderr.lines() {
        let line = line.trim();
        if line.starts_with("error") {
            return line.chars().take(200).collect();
        }
    }
    stderr
        .lines()
        .next()
        .unwrap_or("<no compiler output>")
        .chars()
        .take(200)
        .collect()
}

/// Index just past the balanced `open`..`close` group at the
/// start of `s` (`s` must start with `open`), or `None` when the
/// group never closes. Nesting of the same bracket pair counts;
/// string literals inside are not lexed (attribute arguments in
/// test sources do not hide brackets inside strings).
fn skip_balanced(s: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in s.char_indices() {
        if c == open {
            depth += 1;
        } else if c == close {
            depth -= 1;
            if depth == 0 {
                return Some(i + c.len_utf8());
            }
        }
    }
    None
}

/// The crate name an `extern crate <name>` item on this line
/// declares, if the line is one. Attributes (`#[no_link]`,
/// `#[macro_use]`, possibly several in a row, possibly carrying
/// arguments) and a visibility (`pub`, `pub(crate)`) may precede
/// the item — auxiliary sources write e.g.
/// `#[macro_use] #[no_link] extern crate empty_crate_1 as t1;`,
/// and missing those declarations left the dependency unbound
/// (E0463 in the dependent's build). An `as` rename does not
/// change the declared crate name, and `extern crate self as
/// ...` declares no external crate.
fn extern_crate_item_name(line: &str) -> Option<String> {
    let mut rest = line.trim_start();
    loop {
        if rest.starts_with("#[") {
            let brackets = &rest[1..];
            rest = brackets[skip_balanced(brackets, '[', ']')?..].trim_start();
        } else if let Some(after) = rest.strip_prefix("pub") {
            if after.starts_with('(') {
                rest = after[skip_balanced(after, '(', ')')?..].trim_start();
            } else if after.starts_with(|c: char| c.is_whitespace()) {
                rest = after.trim_start();
            } else {
                break;
            }
        } else {
            break;
        }
    }
    let rest = rest.strip_prefix("extern crate ")?;
    let name: String = rest
        .chars()
        .take_while(|c| c.is_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() || name == "self" {
        None
    } else {
        Some(name)
    }
}

/// The crate names a flag list declares through `--extern`:
/// both the valued form (`--extern name=path` /
/// `--extern=name=path`) and the locator form (`--extern name` /
/// `--extern=name`), where rustc is told the name and locates
/// the crate itself. A test that locates an auxiliary crate this
/// way (tests/ui/resolve/extern-prelude.rs passes `--extern Vec`
/// for an auxiliary crate whose source declares
/// `#![crate_name = "Vec"]`) declares the name exactly as much
/// as an `extern crate` item does, so binding decisions count
/// it. The name is the part before the first `=`, verbatim
/// (modifiers included, as in `declared_aux_binding_names`).
pub(crate) fn locator_extern_names(flags: &[String]) -> Vec<String> {
    let mut names = Vec::new();
    let mut iter = flags.iter();
    while let Some(flag) = iter.next() {
        let value = if flag == "--extern" {
            iter.next().map(|v| v.as_str())
        } else {
            flag.strip_prefix("--extern=")
        };
        if let Some(value) = value {
            let name = value.split('=').next().unwrap_or("");
            if !name.is_empty() {
                names.push(name.to_string());
            }
        }
    }
    names
}

/// Whether the caller's own flag list gives the main
/// compilation a link output: an `--emit` list replaces the
/// default emit set, and only a `link` kind among it (or no
/// `--emit` at all) produces the linked output (an executable,
/// a static archive, a shared library) whose creation loads
/// every upstream crate in rlib form. `--emit=metadata` alone,
/// or a list of codegen by-products such as
/// `--emit=obj,metadata`, links nothing, so no upstream crate
/// is required in rlib form either. Each kind in the list may
/// carry its own `=path` suffix (`--emit=link=out`), which is
/// not part of the kind name.
pub(crate) fn caller_link_output(flags: &[String]) -> bool {
    let mut seen_emit = false;
    let mut link = false;
    let mut iter = flags.iter();
    while let Some(flag) = iter.next() {
        let value = if flag == "--emit" {
            iter.next().map(|v| v.as_str())
        } else {
            flag.strip_prefix("--emit=")
        };
        if let Some(value) = value {
            seen_emit = true;
            for kind in value.split(',') {
                if kind.split('=').next() == Some("link") {
                    link = true;
                }
            }
        }
    }
    !seen_emit || link
}

/// The crate name an `--extern` spec binds, under rustc's own
/// grammar (`split_extern_opt` in rustc_session): the part
/// before the first `=`, with an options prefix (`priv:`,
/// `priv,noprelude:`) stripped at the first `:`. A remainder
/// starting with `:` is a namespaced-crates path (`my_api::utils`),
/// not options, and the whole head is the name. Callers that
/// compare a spec against plain crate names (the sysroot pin
/// scan in main.rs) need this form: a cargo build-std invocation
/// binds std's private dependencies as `--extern priv:miniz_oxide=
/// <path>`, and recording the name verbatim (`priv:miniz_oxide`)
/// misses the comparison against the declared `miniz_oxide`.
pub(crate) fn extern_spec_crate_name(spec: &str) -> &str {
    let head = spec.split('=').next().unwrap_or("");
    match head.split_once(':') {
        Some((_, rest)) if !rest.starts_with(':') => rest,
        _ => head,
    }
}

/// The subset of a source's declarations that are true
/// `--extern` binding declarations: the names of its
/// `//@ aux-crate:` directives, verbatim (modifiers and
/// namespaced paths included). Unlike an `aux-build:` stem or
/// an `extern crate` item, an `aux-crate:` name is the binding
/// itself: when it carries modifiers (`priv,noprelude:somedep`)
/// those modifiers are the semantics (noprelude keeps the crate
/// out of the extern prelude), so a consumer that declared one
/// must not also receive the crate under its unmodified build
/// name — that second binding silently undoes the modifiers
/// (tests/ui/extern-flag/multiple-opts.rs relies on the prelude
/// NOT containing the crate).
pub(crate) fn declared_binding_names(src_text: &str) -> sparagmos_mir::FastSet<String> {
    let mut names = sparagmos_mir::FastSet::default();
    for line in src_text.lines() {
        let Some(at) = line.find("//@") else { continue };
        let rest = line[at + 3..].trim_start();
        let rest = if rest.starts_with('[') {
            match rest.find(']') {
                Some(end) => rest[end + 1..].trim_start(),
                None => continue,
            }
        } else {
            rest
        };
        if let Some(value) = rest.strip_prefix("aux-crate:") {
            if let Some((name, _)) = value.trim().split_once('=') {
                names.insert(name.trim().to_string());
            }
        }
    }
    names
}

/// The `--extern` binding names a source file declares as its
/// dependencies: for `//@ aux-crate:` the name before the `=`
/// verbatim (modifiers and namespaced paths included), for
/// `//@ aux-build:` / `//@ proc-macro:` the file stem with dashes
/// as underscores, and for an `extern crate <name>;` item the
/// crate name. Scoped directives (`//@[rev] ...`) count too: the
/// union over revisions is what a caller that does not track
/// revisions can bind, and it is still exactly the set the file
/// declares somewhere — never unrelated crates.
pub(crate) fn declared_aux_binding_names(src_text: &str) -> sparagmos_mir::FastSet<String> {
    let mut names = sparagmos_mir::FastSet::default();
    for line in src_text.lines() {
        if let Some(name) = extern_crate_item_name(line) {
            names.insert(name);
        }
        let Some(at) = line.find("//@") else { continue };
        let rest = line[at + 3..].trim_start();
        let rest = if rest.starts_with('[') {
            match rest.find(']') {
                Some(end) => rest[end + 1..].trim_start(),
                None => continue,
            }
        } else {
            rest
        };
        if let Some(value) = rest.strip_prefix("aux-crate:") {
            if let Some((name, _)) = value.trim().split_once('=') {
                names.insert(name.trim().to_string());
            }
        } else {
            for directive in ["aux-build:", "proc-macro:"] {
                if let Some(value) = rest.strip_prefix(directive) {
                    let fname = value.trim().split_whitespace().next().unwrap_or("");
                    if let Some(stem) = std::path::Path::new(fname).file_stem() {
                        names.insert(stem.to_string_lossy().replace('-', "_"));
                    }
                }
            }
        }
    }
    names
}

/// The flags a source file's own `//@ compile-flags:` directives
/// declare for the active revision (whitespace-split).
/// compiletest compiles each auxiliary crate with its own
/// file's flags as loaded through the revision being compiled;
/// the main compilation's flags come from the caller instead.
/// The revision filter is load-bearing, not cosmetic: a
/// `--crate-type=dylib` flag scoped to another revision,
/// applied anyway, builds the crate as a dylib in every
/// revision, and when the crate carrying an EII default
/// implementation is built as a dylib too (its own `//@[dylib]`
/// flags, for a revision the test may not even have), rustc's
/// EII final-artifact check counts the default inside the
/// dylib dependency as a second implementation beside the
/// explicit one and the auxiliary build fails with "multiple
/// implementations" (tests/ui/eii/default/call_impl.rs).
fn declared_compile_flags(src_text: &str, active: &[String]) -> Vec<String> {
    let mut flags = Vec::new();
    for text in aux_directive_texts_for_revision(src_text, active) {
        if let Some(value) = text.strip_prefix("compile-flags:") {
            flags.extend(value.split_whitespace().map(str::to_string));
        }
    }
    flags
}

/// One `//@` directive line split into its optional
/// `//@[rev,...]` scope (the revision names verbatim, as one
/// comma-joined string) and the directive text that follows
/// it. `None` when the line carries no `//@` directive.
fn directive_parts(line: &str) -> Option<(Option<String>, &str)> {
    let at = line.find("//@")?;
    let rest = line[at + 3..].trim_start();
    if let Some(scoped) = rest.strip_prefix('[') {
        let end = scoped.find(']')?;
        Some((Some(scoped[..end].to_string()), scoped[end + 1..].trim_start()))
    } else {
        Some((None, rest))
    }
}

/// Whether a directive's scope admits the active revision: an
/// unscoped directive always applies; a scoped one applies
/// when one of its comma-separated revision names -- normalized
/// the way the revision's cfg name is derived (lowercase, `-`
/// as `_`, the subset runner's normalize_revision) -- is among
/// `active`, the `--aux` spec's `;cfg=` names, which the runner
/// stamps with the active revision. With no revision stamped,
/// only unscoped directives apply: the unrevised compilation
/// is the only one there is.
fn scope_admits(scope: &Option<String>, active: &[String]) -> bool {
    match scope {
        None => true,
        Some(names) => names
            .split(',')
            .map(|name| name.trim().to_lowercase().replace('-', "_"))
            .any(|name| active.iter().any(|a| *a == name)),
    }
}

/// The directive texts that apply to the active revision (see
/// [`scope_admits`]). compiletest loads an auxiliary file's
/// properties through the revision being compiled, so the
/// readers that shape the build itself -- the file's own
/// compile-flags, its rustc-env, its no-prefer-dynamic
/// opt-out -- use this view: a `//@[other]` directive is not
/// part of this build. The name scans
/// (declared_aux_binding_names and friends) keep the union
/// view, stripping scopes without filtering: a name a file
/// declares under any revision is still a name it declares,
/// and binding a built crate under it is benign where a
/// flag would not be.
fn aux_directive_texts_for_revision(src_text: &str, active: &[String]) -> Vec<String> {
    src_text
        .lines()
        .filter_map(directive_parts)
        .filter(|(scope, _)| scope_admits(scope, active))
        .map(|(_, text)| text.to_string())
        .collect()
}

/// Whether an auxiliary source opts out of the prefer-dynamic
/// auxiliary build (`//@ no-prefer-dynamic`) in the active
/// revision.
fn declared_no_prefer_dynamic(src_text: &str, active: &[String]) -> bool {
    aux_directive_texts_for_revision(src_text, active)
        .iter()
        .any(|d| d.starts_with("no-prefer-dynamic"))
}

/// An auxiliary source's own `//@ rustc-env:` pairs and
/// `//@ unset-rustc-env:` names, as they apply to the active
/// revision.
fn declared_rustc_env(
    src_text: &str,
    active: &[String],
) -> (Vec<(String, String)>, Vec<String>) {
    let mut pairs = Vec::new();
    let mut unset = Vec::new();
    for d in aux_directive_texts_for_revision(src_text, active) {
        if let Some(value) = d.strip_prefix("rustc-env:") {
            if let Some((name, value)) = value.trim().split_once('=') {
                pairs.push((name.trim().to_string(), value.trim().to_string()));
            }
        } else if let Some(value) = d.strip_prefix("unset-rustc-env:") {
            unset.push(value.trim().to_string());
        }
    }
    (pairs, unset)
}

/// The sysroot crates a source's `extern crate` items name that
/// the sysroot's target lib dir offers ambiguously, as
/// (name, rmeta, rlib) pins.
///
/// A rustup sysroot carrying the rustc-dev component holds two
/// rmetas for crates such as libc in its target lib dir: the
/// rust-std build's, paired with an rlib, and the compiler's
/// own build's, metadata only. An `extern crate` lookup then
/// fails with E0464 (multiple candidates), where the bootstrap
/// sysroot compiletest runs against holds a single candidate
/// per crate. The pin names the one candidate whose hash also
/// names an rlib -- the only linkable one -- in both its forms,
/// the pairing rustc takes as one crate (an rmeta-only pin
/// fails links that need the code; an rlib-only pin fails with
/// "only metadata stub found"). Mirrors the subset runner's
/// ambiguous_sysroot_crates for its native compilations.
/// The host target triple of a sysroot's rustc (`rustc -vV`'s
/// `host:` line), asked once per sysroot per process.
fn sysroot_host_target(sysroot: &str) -> Option<String> {
    static CACHE: std::sync::Mutex<Vec<(String, String)>> =
        std::sync::Mutex::new(Vec::new());
    if let Ok(cache) = CACHE.lock() {
        if let Some((_, host)) = cache.iter().find(|(s, _)| s == sysroot) {
            return Some(host.clone());
        }
    }
    let rustc = std::path::Path::new(sysroot).join("bin").join("rustc");
    let out = std::process::Command::new(&rustc)
        .arg("-vV")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let host = text
        .lines()
        .find_map(|l| l.strip_prefix("host: "))
        .map(|h| h.trim().to_string())?;
    if let Ok(mut cache) = CACHE.lock() {
        cache.push((sysroot.to_string(), host.clone()));
    }
    Some(host)
}

pub(crate) fn sysroot_extern_pins(
    sysroot: &str,
    src_text: &str,
) -> Vec<(String, std::path::PathBuf, std::path::PathBuf)> {
    let mut declared: sparagmos_mir::FastSet<String> =
        sparagmos_mir::FastSet::default();
    for line in src_text.lines() {
        if let Some(name) = extern_crate_item_name(line) {
            declared.insert(name);
        }
    }
    if declared.is_empty() {
        return Vec::new();
    }
    // crate name -> hash -> (lib dir, has rmeta, has rlib)
    let mut by_name: sparagmos_mir::FastMap<
        String,
        sparagmos_mir::FastMap<String, (std::path::PathBuf, bool, bool)>,
    > = sparagmos_mir::FastMap::default();
    // Only the host target's lib dir is scanned: a toolchain
    // carrying std for many targets offers a complete
    // candidate for the name under most of them, and the
    // ambiguity this disambiguates is the host dir's own
    // (the rustc-dev component's second rmeta beside the
    // std component's rlib+rmeta pair). The host triple is
    // the sysroot rustc's own, asked once.
    let rustlib = std::path::Path::new(sysroot).join("lib").join("rustlib");
    let libdirs: Vec<std::path::PathBuf> = match sysroot_host_target(sysroot) {
        Some(host) => vec![rustlib.join(host).join("lib")],
        None => match std::fs::read_dir(&rustlib) {
            Ok(targets) => targets
                .flatten()
                .map(|t| t.path().join("lib"))
                .collect(),
            Err(_) => return Vec::new(),
        },
    };
    for libdir in libdirs {
        let Ok(entries) = std::fs::read_dir(&libdir) else {
            continue;
        };
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().into_owned();
            let Some(rest) = fname.strip_prefix("lib") else {
                continue;
            };
            let Some((stem, ext)) = rest.rsplit_once('.') else {
                continue;
            };
            if ext != "rmeta" && ext != "rlib" {
                continue;
            }
            let Some((name, hash)) = stem.rsplit_once('-') else {
                continue;
            };
            if hash.len() != 16 || !hash.chars().all(|c| c.is_ascii_hexdigit()) {
                continue;
            }
            if !declared.contains(name) {
                continue;
            }
            let slot = by_name
                .entry(name.to_string())
                .or_default()
                .entry(hash.to_string())
                .or_insert_with(|| (libdir.clone(), false, false));
            if ext == "rmeta" {
                slot.1 = true;
            } else {
                slot.2 = true;
            }
        }
    }
    let mut out = Vec::new();
    for (name, hashes) in by_name {
        if hashes.len() < 2 {
            continue;
        }
        let linkable: Vec<(&String, &(std::path::PathBuf, bool, bool))> = hashes
            .iter()
            .filter(|(_, (_, rmeta, rlib))| *rmeta && *rlib)
            .collect();
        if linkable.len() == 1 {
            let (hash, (dir, _, _)) = linkable[0];
            out.push((
                name.clone(),
                dir.join(format!("lib{name}-{hash}.rmeta")),
                dir.join(format!("lib{name}-{hash}.rlib")),
            ));
        }
    }
    out
}

/// Expand compiletest's `{{...}}` template variables in an
/// auxiliary crate's declared compile flags. compiletest expands
/// every directive value before compiling an auxiliary crate with
/// the crate's own flags; passing `{{src-base}}` verbatim makes a
/// flag like `--remap-path-prefix={{src-base}}=remapped` a no-op,
/// so paths baked into the auxiliary crate's metadata (a macro's
/// `file!()`) stay unremapped. `{{src-base}}` is the auxiliary
/// file's suite root (the nearest ancestor directory whose parent
/// is `tests`, as in the subset runner) and `{{cwd}}` the driver's
/// working directory. Variables that name directories only
/// compiletest owns (`{{build-base}}` and friends) are left as-is:
/// no auxiliary crate's flags use them.
fn expand_aux_flag_variables(flag: &str, src_path: &str) -> String {
    if !flag.contains("{{") {
        return flag.to_string();
    }
    let src = std::path::Path::new(src_path);
    let mut src_base = src.parent().map(|p| p.to_path_buf());
    for ancestor in src.ancestors() {
        let is_suite_root = ancestor
            .parent()
            .is_some_and(|p| p.file_name().is_some_and(|n| n == "tests"));
        if is_suite_root {
            src_base = Some(ancestor.to_path_buf());
            break;
        }
    }
    let mut out = flag.to_string();
    if let Some(base) = &src_base {
        out = out.replace("{{src-base}}", &base.to_string_lossy());
    }
    if let Ok(cwd) = std::env::current_dir() {
        out = out.replace("{{cwd}}", &cwd.to_string_lossy());
    }
    out
}

/// One `--aux` specification: the crate name and source path from
/// `<name>=<file.rs>`, plus the optional per-crate attributes that
/// followed the path (`;crate-type=<type>`, `;edition=<ed>`,
/// `;cfg=<name>`, `;need=<name>=<path>`, `;uniq=<token>`).
pub(crate) struct AuxSpec {
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) crate_type: Option<String>,
    pub(crate) edition: Option<String>,
    cfgs: Vec<String>,
    /// Whether the producing build carried
    /// `-Zforce-unstable-if-unmarked`: the aux build
    /// reproduces it, since it shapes the crate's encoded
    /// stability -- a consumer loading the artifact must
    /// meet the same rustc_private gate the real artifact
    /// raises.
    pub(crate) force_unstable: bool,
    /// The dependency bindings the producing invocation
    /// designated for this crate (see
    /// `ToolRegistry::designated_aux_specs`): (binding
    /// name, source path) pairs naming, for each
    /// dependency name this crate's build bound, the one
    /// recorded build of that name the binding denoted.
    /// An auxiliary build binds a designated name to
    /// exactly the designated build; a name no designation
    /// covers is bound by the name-matching rule as
    /// before. Empty unless the spec came from a
    /// tool-interception tail.
    pub(crate) needs: Vec<(String, String)>,
    /// A uniqueness token for this spec's build (see
    /// `ToolRegistry::designated_aux_specs`): when one
    /// conversion builds the same crate name from several
    /// sources, the builds must stand as distinct crates
    /// to every consumer -- distinct artifact files and
    /// distinct crate identities -- so the build carries
    /// `-C extra-filename=-sparagmos<token>` and
    /// `-C metadata=sparagmos<token>` (each only when its
    /// own flags do not already carry one): the
    /// extra-filename keeps the files apart in the shared
    /// directory, and the metadata value is what separates
    /// the crates' StableCrateIds, so a consumer binds one
    /// by designation and reaches the other through its
    /// dependent's recorded demand, exactly as a native
    /// multi-version build does. `None` when the name is
    /// built once in the conversion.
    pub(crate) uniq: Option<String>,
    /// Extra compiler arguments the build replays verbatim
    /// (only the metadata-inspection rebuild in the tool
    /// interception sets these, from the producing
    /// invocation's recorded forwarded arguments: flags such
    /// as `-Zmetadata-crate-hash=no` shape the crate's
    /// recorded hash, so an inspection that rebuilds the
    /// crate must build it the way it was built).
    pub(crate) extra_args: Vec<String>,
    /// Environment the build runs under, beyond the scrub
    /// (only the metadata-inspection rebuild sets these,
    /// from the producing invocation's recorded environment:
    /// a proc-macro dependency's expansion can depend on it,
    /// and with it the rebuilt crate's hash). A `None` value
    /// removes the variable.
    pub(crate) compile_envs: Vec<(String, Option<String>)>,
}

/// Parse one `--aux` value: `<name>=<file.rs>` optionally followed
/// by `;crate-type=<type>`, `;edition=<ed>`, `;cfg=<name>`,
/// `;force-unstable=yes`, `;need=<name>=<path>` and/or
/// `;uniq=<token>` attributes. Anything else is a usage
/// error.
pub(crate) fn parse_aux_spec(spec: &str) -> Result<AuxSpec, String> {
    let (name, rest) = spec
        .split_once('=')
        .filter(|(n, r)| !n.is_empty() && !r.is_empty())
        .ok_or_else(|| format!("--aux needs a <name>=<file.rs> value, got: {spec}"))?;
    let mut parts = rest.split(';');
    let path = parts.next().unwrap_or("");
    if path.is_empty() {
        return Err(format!("--aux needs a <name>=<file.rs> value, got: {spec}"));
    }
    let mut parsed = AuxSpec {
        name: name.to_string(),
        path: path.to_string(),
        crate_type: None,
        edition: None,
        cfgs: Vec::new(),
        force_unstable: false,
        needs: Vec::new(),
        uniq: None,
        extra_args: Vec::new(),
        compile_envs: Vec::new(),
    };
    for attr in parts {
        let (key, value) = attr
            .split_once('=')
            .filter(|(_, v)| !v.is_empty())
            .ok_or_else(|| format!("--aux attribute needs <key>=<value>, got: {attr}"))?;
        match key {
            "crate-type" => parsed.crate_type = Some(value.to_string()),
            "edition" => parsed.edition = Some(value.to_string()),
            "cfg" => parsed.cfgs.push(value.to_string()),
            "need" => {
                let (dep_name, dep_path) = value
                    .split_once('=')
                    .filter(|(n, p)| !n.is_empty() && !p.is_empty())
                    .ok_or_else(|| {
                        format!(
                            "--aux need attribute needs <name>=<path>, got: {value}"
                        )
                    })?;
                parsed.needs.push((dep_name.to_string(), dep_path.to_string()));
            }
            "uniq" => parsed.uniq = Some(value.to_string()),
            "force-unstable" => match value {
                "yes" => parsed.force_unstable = true,
                "no" => parsed.force_unstable = false,
                _ => {
                    return Err(format!(
                        "--aux force-unstable needs yes or no, got: {value}"
                    ))
                }
            },
            _ => return Err(format!("unknown --aux attribute: {key}")),
        }
    }
    Ok(parsed)
}

/// Parse one `--aux-lib` value: `<name>=<path>` optionally followed
/// by `;collect=no`. A prebuilt auxiliary binds into the main
/// compilation and into the auxiliary builds that declare it,
/// exactly like a compiled one; whether its functions join the
/// converted program is the caller's `collect` choice (default
/// yes, a compiled auxiliary's treatment). A caller whose artifact
/// must not be a conversion source -- the minicore stub, whose
/// rlib carries no encoded MIR for its non-generic functions --
/// passes `collect=no`: the crate still binds everywhere it is
/// declared, it is simply never collected.
pub(crate) fn parse_aux_lib_spec(
    spec: &str,
) -> Result<(String, std::path::PathBuf, bool), String> {
    let (name, rest) = spec
        .split_once('=')
        .filter(|(n, r)| !n.is_empty() && !r.is_empty())
        .ok_or_else(|| format!("--aux-lib needs a <name>=<path> value, got: {spec}"))?;
    let mut parts = rest.split(';');
    let path = parts.next().unwrap_or("");
    if path.is_empty() {
        return Err(format!("--aux-lib needs a <name>=<path> value, got: {spec}"));
    }
    let mut collect = true;
    for attr in parts {
        let (key, value) = attr
            .split_once('=')
            .filter(|(_, v)| !v.is_empty())
            .ok_or_else(|| format!("--aux-lib attribute needs <key>=<value>, got: {attr}"))?;
        match (key, value) {
            ("collect", "no") => collect = false,
            ("collect", "yes") => collect = true,
            _ => return Err(format!("unknown --aux-lib attribute: {attr}")),
        }
    }
    Ok((name.to_string(), std::path::PathBuf::from(path), collect))
}

/// One compiled auxiliary crate.
#[derive(Clone)]
pub(crate) struct AuxBuilt {
    /// The name the crate was compiled under: its source's own
    /// `#![crate_name]` when it declares one, else the source file
    /// stem with dashes as underscores — the name compiletest's
    /// auxiliary builds carry, and the name the crate's metadata
    /// (and so the Stable MIR session) knows it by.
    pub(crate) name: String,
    /// The name dependents and the main compilation bind the crate
    /// under with `--extern`: the `--aux` spec's name verbatim. It
    /// may carry `--extern` modifiers (`priv:foo`,
    /// `priv,noprelude:foo`) or a namespaced-crates path
    /// (`my_api::utils`), neither of which is a valid `--crate-name`
    /// for the auxiliary build itself.
    pub(crate) extern_name: String,
    /// The source path the build compiled (the `--aux`
    /// spec's path): what identifies this build among
    /// several builds of one crate name, and what a
    /// consumer's designated binding names its dependency
    /// by (see `AuxSpec::needs`). `None` for a prebuilt
    /// library (--aux-lib), which no designation names.
    pub(crate) source: Option<String>,
    /// Artifact to link with `--extern`; `None` for crate types
    /// that expose no Rust API (cdylib and friends).
    pub(crate) artifact: Option<std::path::PathBuf>,
    /// Whether the crate's functions are guest code to convert
    /// (false for proc-macro and cdylib crates).
    pub(crate) collect: bool,
    /// The crate's resolved overflow-checks setting: what its
    /// own build flags resolve to under the session rule (see
    /// `session_overflow_checks`), the setting native codegen
    /// compiled this crate's instantiations of
    /// `#[rustc_inherit_overflow_checks]` bodies with. For a
    /// prebuilt library (--aux-lib) there is no build to read;
    /// `main` records the main compilation's setting, which is
    /// also what the interpreter fell back to for every crate
    /// before this table existed.
    pub(crate) overflow_checks: bool,
    /// Whether the build was metadata-only in native shape:
    /// its own compile flags carried an `--emit` list with no
    /// code-generating output (`--emit=metadata`, the
    /// rmeta-test shape). A native metadata-only build encodes
    /// no optimized MIR at all, which the missing-MIR verdict
    /// replays (see `mono_check::set_aux_crates`); the
    /// `-Zalways-encode-mir` this build adds encodes it
    /// anyway, so the fact has to be recorded here, where the
    /// flags are known.
    pub(crate) native_metadata_only: bool,
}

/// The names under which a consumer may declare a built
/// auxiliary crate: the `--extern` binding name (the `--aux`
/// spec's name verbatim) and the build name (the source's
/// declared `#![crate_name]`, else the file stem). Which one a
/// declaration uses depends on the declaring source: an
/// `aux-crate:` directive names the binding, while an
/// `extern crate` item that refers to a crate by the name its
/// own source declares (`#![crate_name = "a"]` in the svh
/// crates, `issue6919_3`, `Vec`) uses the build name. Matching
/// only the binding name left those dependencies unbound
/// (E0463 in the dependent's or the main compilation).
fn binding_names_for(built: &AuxBuilt) -> [&str; 2] {
    [built.extern_name.as_str(), built.name.as_str()]
}

/// The names to bind `built` under for a consumer declaring
/// `declared`: every name of `binding_names_for(built)` the
/// consumer declared (binding name first), or none. A consumer
/// can declare both names of the same crate — a test file
/// carries `//@ aux-build:iss-6919.rs` (the binding name) and
/// `extern crate issue6919_3;` (the build name) — and its
/// `extern crate` item looks the crate up by the name it
/// writes, so binding only one of the two leaves the other
/// reference unresolved (E0463). When two built crates share a
/// declared name (two svh `a` crates, the duplicate-rlib `foo`
/// crates), each is bound in build order and rustc's own
/// `--extern` precedence decides, as under compiletest.
///
/// One exception: when the consumer declared the binding name
/// through a true binding declaration (`binding_declared`: an
/// `aux-crate:` directive or a locator `--extern`), that
/// binding alone is emitted. Its modifiers are load-bearing —
/// with `priv,noprelude:somedep` bound, an additional
/// unmodified `--extern somedep=` would put the crate in the
/// extern prelude the modifier exists to keep it out of, and
/// `extern crate somedep;` items still resolve through the
/// modified binding (rustc matches them by crate name).
pub(crate) fn bind_names_for<'a>(
    built: &'a AuxBuilt,
    declared: &sparagmos_mir::FastSet<String>,
    binding_declared: &sparagmos_mir::FastSet<String>,
) -> Vec<&'a str> {
    if binding_declared.contains(&built.extern_name) {
        return vec![built.extern_name.as_str()];
    }
    binding_names_for(built)
        .into_iter()
        .filter(|name| declared.contains(*name))
        .collect()
}

/// Whether `designations` -- a consumer's recorded binding
/// designations as (name, source path) pairs (an auxiliary
/// spec's `needs`, the main compilation's `--aux-bind`
/// values) -- name the binding `bind` for a build other
/// than `built`: the name is designated, and `built`'s
/// source is not among the sources the designations name
/// for it. Such a binding is not emitted for `built`: the
/// designated build is the name's binding for this
/// consumer, and a second candidate is E0464 to rustc
/// (picking one by order would silently bind the wrong
/// version where it is not). A build with no recorded
/// source (a prebuilt library) is never displaced: no
/// designation names it, and its binding is the harness's
/// own contract.
pub(crate) fn designated_elsewhere(
    designations: &[(String, String)],
    bind: &str,
    built: &AuxBuilt,
) -> bool {
    let Some(source) = &built.source else {
        return false;
    };
    let mut designated = false;
    for (name, path) in designations {
        if name == bind {
            designated = true;
            if path == source {
                return false;
            }
        }
    }
    designated
}

/// Whether an auxiliary build whose binding
/// `designations` these are binds the name `bind` to
/// `built`: a designated name binds exactly its
/// designated build (see `designated_elsewhere`); an
/// undesignated name binds the last build providing it
/// -- the build whose artifact every consumer
/// effectively saw before same-name builds stood under
/// distinct files (see `AuxSpec::uniq`), when they
/// overwrote one another in the shared directory, so
/// this preserves the standing behaviour for every name
/// no invocation designated. (The main compilation does
/// not use this rule: it binds every candidate of an
/// undesignated name and lets the compilation refuse
/// duplicates itself with E0464, as a native invocation
/// handed them all does.)
pub(crate) fn binding_decision(
    designations: &[(String, String)],
    bind: &str,
    built: &AuxBuilt,
    is_last_provider: bool,
) -> bool {
    if designated_elsewhere(designations, bind, built) {
        return false;
    }
    if designations.iter().any(|(name, _)| name == bind) {
        return true;
    }
    is_last_provider
}

/// Compile one auxiliary source file with the pinned rustc into
/// `aux_dir`, under the source's declared `#![crate_name]` or the
/// file-stem name compiletest's auxiliary builds use (never the
/// `--aux` spec's binding name: that string may carry `--extern`
/// modifiers or a namespaced-crates path, which are binding syntax,
/// not crate names). Previously built
/// auxiliary crates are visible through `--extern`, so callers pass
/// the crates in dependency order. The crate is built with
/// `spec.edition` when the caller attached one (compiletest builds
/// each auxiliary crate with its own edition) and with
/// `default_edition` otherwise; its crate type is the source's own
/// `#![crate_type]` declaration when present, else the caller's
/// `spec.crate_type`, else `rlib`. The build carries every
/// `spec.cfgs` entry as a `--cfg` (with a matching `--check-cfg`
/// declaration, so the name is a known cfg): compiletest compiles
/// a revised test's auxiliary crates with the test's compile
/// arguments, revision `--cfg` included, and an auxiliary crate
/// can select per-revision definitions through it. On failure,
/// returns the first compiler error line as the reason.
pub(crate) fn compile_aux(
    sysroot: &str,
    default_edition: &str,
    aux_dir: &std::path::Path,
    spec: &AuxSpec,
    previous: &[AuxBuilt],
    native_lib_dirs: &[std::path::PathBuf],
    env_scrub: &[String],
    mode: Mode,
) -> Result<AuxBuilt, String> {
    let name = spec.name.as_str();
    let src_path = spec.path.as_str();
    let edition = spec.edition.as_deref().unwrap_or(default_edition);
    let src_text = std::fs::read_to_string(src_path)
        .map_err(|e| format!("cannot read auxiliary source {src_path}: {e}"))?;
    let declared = declared_crate_type(&src_text);
    // A source declaring several crate types builds one artifact
    // per type; the one a dependent compilation can link against
    // is the first linkable declared type (the subset runner's
    // native auxiliary builds resolve the same way). Taking the
    // first declaration verbatim made the dylib-dep helper --
    // cdylib followed by rlib -- an unbound cdylib: its rlib
    // artifact was discarded, and the main compilation failed
    // with E0463 (can't find crate). A cdylib-only auxiliary
    // stays unbound, as before.
    let declared_types = declared_crate_types(&src_text);
    let effective_type_owned;
    let effective_type = match declared_types
        .iter()
        .find(|t| matches!(t.as_str(), "rlib" | "lib" | "dylib" | "sdylib" | "proc-macro"))
    {
        Some(linkable) => {
            effective_type_owned = linkable.clone();
            effective_type_owned.as_str()
        }
        None => declared
            .as_deref()
            .or(spec.crate_type.as_deref())
            .unwrap_or("rlib"),
    };
    let declared_name = declared_crate_name(&src_text);
    // The build name: the declared `#![crate_name]`, else the file
    // stem with dashes as underscores (compiletest's
    // path_to_crate_name). The spec's binding name is used only for
    // `--extern`, never as `--crate-name`.
    let stem_name = std::path::Path::new(src_path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().replace('-', "_"));
    let effective_name = declared_name.as_deref().or(stem_name.as_deref()).unwrap_or(name);
    let rustc = std::path::Path::new(sysroot).join("bin").join("rustc");
    let mut cmd = std::process::Command::new(&rustc);
    // `-Zalways-encode-mir` makes the compiler encode every
    // function's MIR into the crate metadata; without it, the
    // metadata of a library crate only carries MIR for generic and
    // inline functions, and the main compilation's Stable MIR
    // session would find no bodies for the auxiliary functions.
    // The flag is unstable, so the auxiliary compilation runs with
    // RUSTC_BOOTSTRAP=1 — the same condition this driver itself is
    // built under, and the condition compiletest runs under (a
    // development compiler).
    cmd.env("RUSTC_BOOTSTRAP", "1");
    cmd.arg(src_path)
        .arg("-Zalways-encode-mir")
        .arg(format!("--edition={edition}"));
    // In the coverage modes, compiletest builds auxiliary
    // crates with the mode's instrumentation flags as well
    // (its make_compile_args applies them to every compilation
    // of the mode, and coverage mappings in auxiliary libraries
    // are merged into the final executable): the auxiliary
    // functions' coverage info must be encoded in their MIR
    // for the main capture to read.
    // The mode's opt level is not applied to auxiliary builds:
    // at opt-level 2 an auxiliary body's encoded MIR inlines
    // deeply enough that converting the main test then demands
    // bodies that have no encoded MIR at all (core's
    // panic_nounwind and friends). Instrumentation alone gives
    // the auxiliary functions their coverage info; the records
    // of generic auxiliary functions are produced by the main
    // compilation (at its own opt level) anyway.
    match mode {
        Mode::CoverageMap => {
            cmd.arg("-C").arg("instrument-coverage")
                .arg("-Zno-profiler-runtime");
        }
        Mode::CoverageRun => {
            cmd.arg("-C").arg("instrument-coverage");
        }
        _ => {}
    }
    for cfg in &spec.cfgs {
        cmd.arg("--cfg").arg(cfg);
        cmd.arg("--check-cfg").arg(format!("cfg({cfg})"));
    }
    cmd.arg(format!("--out-dir={}", aux_dir.display()))
        .arg(format!("--sysroot={sysroot}"))
        .arg("-L")
        .arg(format!("dependency={}", aux_dir.display()));
    // The same directory as a native search path: an auxiliary
    // crate built earlier in the chain can be a staticlib, whose
    // artifact is a native library in this directory rather than
    // a linkable crate artifact, and a dependent auxiliary crate
    // naming it in a `#[link(name = ..., kind = "static")]`
    // attribute searches the native paths only -- a
    // `dependency=` path does not serve that search, so the
    // dependent build fails with "could not find native static
    // library" even though the staticlib was just built there
    // (codegen-llvm/dllimports: the wrapper crate links the
    // dummy staticlib both ways).
    cmd.arg("-L")
        .arg(format!("native={}", aux_dir.display()));
    // The same locator rule as the main compilation (see
    // there): a previous sdylib build binds through the
    // locator, which searches unkinded directories for a
    // directly declared crate.
    if previous.iter().any(|b| {
        b.artifact
            .as_ref()
            .map_or(false, |a| a.extension().map_or(false, |e| e == "rs"))
    }) {
        cmd.arg("-L").arg(aux_dir.display().to_string());
    }
    // The harness's native support library (librust_test_helpers
    // .a, built once by the subset runner from the test tree's
    // rust_test_helpers.c): auxiliary crates that name it in a
    // `#[link]` attribute fail with "could not find native
    // static library" when their build cannot see the directory
    // the native auxiliary builds are handed.
    for dir in native_lib_dirs {
        cmd.arg("-L").arg(format!("native={}", dir.display()));
    }
    if declared.is_none() {
        cmd.arg(format!("--crate-type={effective_type}"));
    }
    if declared_name.is_none() {
        cmd.arg(format!("--crate-name={effective_name}"));
    }
    // Bind only the auxiliary crates this source declares as its
    // own dependencies (compiletest binds an auxiliary crate's
    // declared deps, not every crate built so far): binding an
    // unrelated crate can change the outcome — a `priv:`-modified
    // or namespaced binding is invalid without the flags that
    // accompany its declaration, and a crate visible as a direct
    // dependency is not a private one. Undeclared transitive deps
    // still resolve through the `-L dependency` directory above.
    let mut deps = declared_aux_binding_names(&src_text);
    let own_flags = declared_compile_flags(&src_text, &spec.cfgs);
    deps.extend(locator_extern_names(&own_flags));
    let mut binding_declared = declared_binding_names(&src_text);
    binding_declared.extend(locator_extern_names(&own_flags));
    // The designations the producing invocation recorded for
    // this crate (the spec's needs): the --extern bindings its
    // own command line carried. They admit their names as this
    // build's bindings exactly as the main compilation's
    // --aux-bind designations admit theirs (see main): a crate
    // that uses a dependency only through 2018 paths declares
    // nothing in its source, and the recorded designation is
    // the only evidence the binding exists. Which build of the
    // name binds is still binding_decision's call below.
    deps.extend(spec.needs.iter().map(|(name, _)| name.clone()));
    binding_declared.extend(spec.needs.iter().map(|(name, _)| name.clone()));
    // For each name the previous builds provide, the
    // last build providing it (see `binding_decision`).
    let mut last_provider: sparagmos_mir::FastMap<String, usize> =
        sparagmos_mir::FastMap::default();
    for (idx, prev) in previous.iter().enumerate() {
        if prev.artifact.is_some() {
            for bind in bind_names_for(prev, &deps, &binding_declared) {
                last_provider.insert(bind.to_string(), idx);
            }
        }
    }
    for (idx, prev) in previous.iter().enumerate() {
        if let Some(artifact) = &prev.artifact {
            // An sdylib build's artifact is its interface
            // file: not an `--extern` location (see the main
            // compilation's binding note); the `-L dependency`
            // directory this build already carries lets the
            // locator find the pair.
            if artifact.extension().map_or(false, |ext| ext == "rs") {
                continue;
            }
            for bind in bind_names_for(prev, &deps, &binding_declared) {
                let is_last = last_provider.get(bind).copied() == Some(idx);
                if !binding_decision(&spec.needs, bind, prev, is_last) {
                    continue;
                }
                cmd.arg("--extern")
                    .arg(format!("{}={}", bind, artifact.display()));
            }
        }
    }
    // Pin the sysroot crates this source declares that the
    // sysroot offers ambiguously (sysroot_extern_pins): the
    // same disambiguation the subset runner applies to its
    // native builds, without which an auxiliary source's
    // `extern crate libc;` fails with E0464 in a rustup sysroot
    // carrying the rustc-dev component. A name the source binds
    // to an auxiliary crate built above keeps that binding.
    for (name, rmeta, rlib) in sysroot_extern_pins(sysroot, &src_text) {
        if binding_declared.contains(&name) {
            continue;
        }
        cmd.arg("--extern").arg(format!("{name}={}", rmeta.display()));
        cmd.arg("--extern").arg(format!("{name}={}", rlib.display()));
    }
    // compiletest compiles an auxiliary crate with
    // `-C prefer-dynamic` unless the crate opts out with
    // `//@ no-prefer-dynamic` or sets the flag itself (the
    // subset runner's native auxiliary builds do the same): a
    // dylib auxiliary built without it cannot satisfy the
    // "std only shows up once" requirement against the
    // prefer-dynamic sysroot std (linkage-attr/issue-12133-3).
    if !declared_no_prefer_dynamic(&src_text, &spec.cfgs)
        && !own_flags.iter().any(|f| f.contains("prefer-dynamic"))
    {
        cmd.arg("-C").arg("prefer-dynamic");
    }
    // A build the recipe shaped with
    // `-Zforce-unstable-if-unmarked` (the spec carries it from
    // the producing invocation): the artifact's encoded
    // stability is part of what a consumer of the artifact
    // observes, so the aux build reproduces the flag.
    if spec.force_unstable {
        cmd.arg("-Zforce-unstable-if-unmarked");
    }
    // The auxiliary crate's own `//@ rustc-env:` /
    // `//@ unset-rustc-env:`: compiletest configures each
    // auxiliary build's environment from the auxiliary file's
    // own directives, separately from the test's (the
    // compiletest-self-test env.rs auxiliary reads
    // COMPILETEST_BAR through env!() and does not compile
    // without it).
    // The test's own rustc-env names are scrubbed first:
    // compiletest configures an auxiliary build's environment
    // separately from the test's, so a variable the test's
    // rustc-env set for the main compilation (which the
    // subset runner hands this process as its environment)
    // must not leak into the auxiliary build, whose own
    // directives are applied after the scrub and win.
    for name in env_scrub {
        cmd.env_remove(name);
    }
    for (name, value) in &spec.compile_envs {
        match value {
            Some(value) => {
                cmd.env(name, value);
            }
            None => {
                cmd.env_remove(name);
            }
        }
    }
    let (aux_env, aux_unset) = declared_rustc_env(&src_text, &spec.cfgs);
    for name in &aux_unset {
        cmd.env_remove(name);
    }
    for (name, value) in &aux_env {
        cmd.env(name, expand_aux_flag_variables(value, src_path));
    }
    // The auxiliary crate's own `//@ compile-flags:` (compiletest
    // compiles each auxiliary crate with its own file's flags,
    // with the `{{...}}` template variables expanded).
    for flag in declared_compile_flags(&src_text, &spec.cfgs) {
        cmd.arg(expand_aux_flag_variables(&flag, src_path));
    }
    // A spec carrying a uniqueness token (this conversion
    // builds the same crate name from several sources) names
    // its artifact after the token and stamps the token as
    // the build's `-C metadata`: the extra-filename keeps
    // the builds' files from overwriting one another in the
    // shared directory, and the metadata value separates
    // the builds' crate identities (StableCrateIds), which
    // an extra-filename alone does not -- with one identity
    // the session loading two of the builds fails with
    // colliding StableCrateIds, and a dependent's recorded
    // demand could not tell them apart. A build whose own
    // flags already carry an extra-filename or a metadata
    // value keeps it (the crateresolve shape, whose
    // suffixes already distinguish the files).
    if let Some(uniq) = &spec.uniq {
        let current: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        if extra_filename_suffix(&current).is_none() {
            cmd.arg("-C")
                .arg(format!("extra-filename=-sparagmos{uniq}"));
        }
        if !codegen_opt_present(&current, "metadata=") {
            cmd.arg("-C").arg(format!("metadata=sparagmos{uniq}"));
        }
    }
    for arg in &spec.extra_args {
        cmd.arg(arg);
    }
    // The crate's own overflow-checks setting, resolved from
    // the very command line it is about to be built with (its
    // own `//@ compile-flags:` included above): the setting its
    // instantiations of checked library bodies were compiled
    // under, recorded for the interpreter's program.
    let cmd_args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let overflow_checks = super::session_overflow_checks(&cmd_args);
    // Whether the build is metadata-only in native shape (see
    // `AuxBuilt::native_metadata_only`): an `--emit` list is
    // present and every output it names is one the metadata
    // encoder does not count as code generation.
    let native_metadata_only = {
        let mut emit_lists: Vec<&str> = Vec::new();
        let mut args = cmd_args.iter();
        while let Some(arg) = args.next() {
            if arg == "--emit" {
                if let Some(value) = args.next() {
                    emit_lists.push(value);
                }
            } else if let Some(value) = arg.strip_prefix("--emit=") {
                emit_lists.push(value);
            }
        }
        !emit_lists.is_empty()
            && emit_lists.iter().all(|list| {
                list.split(',')
                    .all(|kind| matches!(kind, "metadata" | "dep-info" | "mir"))
            })
    };
    // Snapshot the directory's entries before the build runs:
    // which artifact a build produced is a fact of the build,
    // and the location scan below tells this build's products
    // apart from artifacts earlier builds of a same-named crate
    // left in the shared directory by comparing stamps.
    let dir_before = snapshot_dir(aux_dir);
    let out = cmd
        .output()
        .map_err(|e| format!("failed to run rustc for auxiliary crate `{name}`: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "auxiliary crate `{name}` failed to compile: {}",
            first_error_line(&stderr)
        ));
    }
    // Locate the produced artifact: lib<name>.rlib / .rmeta /
    // .so. A build carrying `-C extra-filename=<suffix>` (an
    // auxiliary source's own compile-flags can set one — the
    // crateresolve crates use `-C extra-filename=-1`) names its
    // artifact lib<name><suffix>.rlib instead, with the suffix
    // between the crate name and the extension; accept that
    // shape too, ranked below the plain lib<name>. artifact. A
    // `-` after the name can only be that separator: crate names
    // never contain one (declared names forbid it, and file
    // stems had theirs replaced with underscores).
    // The ranking is deterministic, which the scan this
    // replaces was not: it kept the first directory entry on
    // (group, extension) ties, so for a set of same-named crates
    // distinguished only by extra-filename (the crateresolve
    // crates) every build could be handed the SAME artifact --
    // one candidate where rustc must see three and refuse with
    // E0464 -- whenever the filesystem's readdir order happened
    // to favour it, and a stale artifact could likewise be
    // bound for other duplicate-name sets. Entries this build
    // produced (absent from the pre-build snapshot, or
    // restamped by it) rank first; an exact
    // lib<name><extra-filename> match for the suffix this
    // build's own command line carried ranks next (with no
    // suffix in play, the plain lib<name>. shape keeps its
    // historical preference over the suffixed one); the
    // extension preference and finally the file name settle
    // what remains, so the pick never depends on readdir order.
    let suffix = extra_filename_suffix(&cmd_args);
    let mut artifact: Option<std::path::PathBuf> = None;
    let mut best_rank = (u8::MAX, u8::MAX, u8::MAX, String::new());
    if let Ok(entries) = std::fs::read_dir(aux_dir) {
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().into_owned();
            let group = if fname.starts_with(&format!("lib{effective_name}.")) {
                0
            } else if fname.starts_with(&format!("lib{effective_name}-")) {
                1
            } else {
                continue;
            };
            let ext = match fname.rsplit('.').next() {
                Some("rlib") => 0,
                Some("rmeta") => 1,
                Some("so") | Some("dylib") | Some("dll") => 2,
                // An sdylib build also writes its interface
                // file (`lib<name>.rs`) beside the library:
                // the stub library carries no `.rustc`
                // section, and a consumer binds the crate
                // through the interface -- that file is the
                // build's linkable artifact.
                Some("rs") if effective_type == "sdylib" => 0,
                _ => continue,
            };
            let produced = match dir_before.get(&fname) {
                Some(before) if *before == entry_stamp(&entry) => 1,
                _ => 0,
            };
            let exact = match &suffix {
                Some(suffix) => {
                    u8::from(!fname.starts_with(&format!("lib{effective_name}{suffix}.")))
                }
                None => group,
            };
            let rank = (produced, exact, ext, fname.clone());
            if rank < best_rank {
                best_rank = rank;
                artifact = Some(entry.path());
            }
        }
    }
    // An sdylib's full metadata lives only in its
    // interface: a metadata-only consumer -- every
    // conversion session, in the locator's
    // `only_needs_metadata` mode -- cannot use the
    // interface/library pair and demands a full-metadata
    // `.rmeta` standing beside it. Produce it the way the
    // compiler itself does when it loads the interface (see
    // `sdylib_interface_build`), into the same directory,
    // under the name the interface file itself carries.
    if effective_type == "sdylib" {
        if let Some(interface) = &artifact {
            let mut icmd = std::process::Command::new(
                std::path::Path::new(sysroot).join("bin").join("rustc"),
            );
            icmd.arg(interface)
                .arg("--emit=metadata")
                .arg(format!("--crate-name={effective_name}"))
                .arg(format!("--out-dir={}", aux_dir.display()))
                .arg("-Zbuild-sdylib-interface")
                .env("RUSTC_BOOTSTRAP", "1");
            match icmd.output() {
                Ok(out) if out.status.success() => {
                    let produced =
                        aux_dir.join(format!("lib{effective_name}.rmeta"));
                    let expected = interface.with_extension("rmeta");
                    if produced != expected && produced.exists() {
                        let _ = std::fs::rename(&produced, &expected);
                    }
                }
                Ok(out) => {
                    return Err(format!(
                        "auxiliary crate `{name}`: sdylib interface build failed: {}",
                        String::from_utf8_lossy(&out.stderr)
                    ));
                }
                Err(e) => {
                    return Err(format!(
                        "auxiliary crate `{name}`: cannot run the sdylib interface build: {e}"
                    ));
                }
            }
        }
    }
    let (link, collect) = match effective_type {
        "rlib" | "lib" | "dylib" | "sdylib" => (true, true),
        "proc-macro" => (true, false),
        _ => (false, false),
    };
    if link && artifact.is_none() {
        return Err(format!(
            "auxiliary crate `{name}` produced no linkable artifact in {}",
            aux_dir.display()
        ));
    }
    Ok(AuxBuilt {
        name: effective_name.to_string(),
        extern_name: name.to_string(),
        source: Some(spec.path.clone()),
        artifact: if link { artifact } else { None },
        collect,
        overflow_checks,
        native_metadata_only,
    })
}

/// The stamp identifying one directory entry's current
/// contents: its modification time and length. A build that
/// (re)writes an artifact restamps it, so comparing the stamps
/// taken before and after a build tells the build's own
/// products from files it left untouched.
type DirStamp = (Option<std::time::SystemTime>, u64);

fn entry_stamp(entry: &std::fs::DirEntry) -> DirStamp {
    match entry.metadata() {
        Ok(md) => (md.modified().ok(), md.len()),
        Err(_) => (None, 0),
    }
}

/// The entries of `dir` by file name, stamped as `entry_stamp`
/// describes. An unreadable directory snapshots as empty, in
/// which case every post-build entry counts as produced.
fn snapshot_dir(dir: &std::path::Path) -> sparagmos_mir::FastMap<String, DirStamp> {
    let mut out = sparagmos_mir::FastMap::default();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            out.insert(
                entry.file_name().to_string_lossy().into_owned(),
                entry_stamp(&entry),
            );
        }
    }
    out
}

/// The `-C extra-filename=<suffix>` value a command line
/// carries, in any of the spellings rustc accepts (`-C` /
/// `--codegen`, joined to the value or as the next argument);
/// the last one wins, as in rustc itself.
/// Whether a `-C <key>=...` codegen option is present in
/// `args`, in either the split (`-C`, `key=...`) or glued
/// (`-Ckey=...` / `--codegen=key=...`) spelling -- the scan
/// `extra_filename_suffix` performs for its one key.
fn codegen_opt_present(args: &[String], key: &str) -> bool {
    let mut codegen_next = false;
    for arg in args {
        let value = if codegen_next {
            codegen_next = false;
            Some(arg.as_str())
        } else if arg == "-C" || arg == "--codegen" {
            codegen_next = true;
            None
        } else if let Some(value) = arg.strip_prefix("--codegen=") {
            Some(value)
        } else {
            arg.strip_prefix("-C")
        };
        if let Some(value) = value {
            if value.starts_with(key) {
                return true;
            }
        }
    }
    false
}

fn extra_filename_suffix(args: &[String]) -> Option<String> {
    let mut suffix = None;
    let mut codegen_next = false;
    for arg in args {
        let value = if codegen_next {
            codegen_next = false;
            Some(arg.as_str())
        } else if arg == "-C" || arg == "--codegen" {
            codegen_next = true;
            None
        } else if let Some(value) = arg.strip_prefix("--codegen=") {
            Some(value)
        } else {
            arg.strip_prefix("-C")
        };
        if let Some(value) = value {
            if let Some(s) = value.strip_prefix("extra-filename=") {
                suffix = Some(s.to_string());
            }
        }
    }
    suffix
}

#[cfg(test)]
mod tests {
    use super::{caller_link_output, extern_spec_crate_name};

    #[test]
    fn extern_spec_names_follow_rustc_grammar() {
        // A plain binding.
        assert_eq!(extern_spec_crate_name("miniz_oxide=/p/lib.rmeta"), "miniz_oxide");
        // Cargo's build-std form for std's private dependencies.
        assert_eq!(
            extern_spec_crate_name("priv:miniz_oxide=/p/libminiz_oxide.rmeta"),
            "miniz_oxide"
        );
        // A multi-option prefix.
        assert_eq!(
            extern_spec_crate_name("priv,noprelude:core=/p/libcore.rlib"),
            "core"
        );
        // A namespaced-crates path is a name, not options.
        assert_eq!(
            extern_spec_crate_name("my_api::utils=/p/lib.rlib"),
            "my_api::utils"
        );
        // No path at all.
        assert_eq!(extern_spec_crate_name("core"), "core");
    }

    #[test]
    fn caller_link_output_follows_the_emit_list() {
        let flags = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // No `--emit` at all: the default emit set links.
        assert!(caller_link_output(&flags(&[])));
        assert!(caller_link_output(&flags(&["--crate-type=bin"])));
        // A metadata-only emit links nothing.
        assert!(!caller_link_output(&flags(&["--emit=metadata"])));
        assert!(!caller_link_output(&flags(&["--emit", "metadata"])));
        // Codegen by-products without a link kind link nothing
        // (the rmeta_bin-pass shape: `--emit=obj,metadata`).
        assert!(!caller_link_output(&flags(&["--emit=obj,metadata"])));
        // A link kind anywhere in the list links, with or
        // without a per-kind output path.
        assert!(caller_link_output(&flags(&["--emit=metadata,link"])));
        assert!(caller_link_output(&flags(&["--emit=link=out.bin"])));
    }
}
