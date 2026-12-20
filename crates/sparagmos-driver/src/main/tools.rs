//! External tool programs: the registry, subprocess conversion runs, and guest-environment plumbing.

use super::*;

/// One artifact a tool invocation produced, as the registry
/// remembers it: the name it was built under, the source it was
/// converted from, and the attributes the producing invocation
/// carried -- which is what a later `--extern` naming the
/// artifact binds through `--aux`.
struct ToolArtifact {
    name: String,
    source: std::path::PathBuf,
    /// The source tree as it stood when the producing
    /// invocation converted it (see `SourceTree`): a recipe
    /// may rewrite or delete the source files after
    /// building, and a later run of the artifact must still
    /// execute the program its build produced (see
    /// `ToolRegistry::effective_source`).
    source_tree: SourceTree,
    /// The working directory of the producing invocation:
    /// the directory its relative compilation paths (a
    /// forwarded `--extern` path, a `-L` directory) were
    /// resolved against when it converted. A later run of
    /// the artifact re-converts under this directory, not
    /// the execution's, so those paths denote the same
    /// files at both times (see `artifact_run`).
    build_cwd: std::path::PathBuf,
    edition: Option<String>,
    crate_type: Option<String>,
    /// The compilation environment the producing invocation
    /// ran under (its request's environment assignments and
    /// clear flag): what a later run of the artifact (see
    /// `artifact_run`) spawns its re-conversion with, so
    /// compile-time environment reads (`option_env!`, `env!`)
    /// see the values the build saw, while the interpreted
    /// program itself runs under the execution request's
    /// environment.
    compile_env_clear: bool,
    compile_envs: Vec<(Vec<u8>, Option<Vec<u8>>)>,
    /// The `--aux` specs the producing invocation itself
    /// carried (its `--extern` bindings, already translated):
    /// what a later run of the artifact (see `artifact_run`)
    /// hands to the run subprocess so the artifact's source
    /// converts against the same libraries its build used.
    aux_specs: Vec<String>,
    /// The dependency version each entry of `aux_specs`
    /// bound when this artifact's build linked it, in the
    /// same order: the dependency artifact's source path
    /// and the source tree its build converted. A later run of
    /// this artifact resolves its `--aux` specs against
    /// these pins, not against the registry as it then
    /// stands: the registry replaces a rebuilt artifact's
    /// entry and keys nothing by version, so resolving by
    /// source path at execution time would hand the run
    /// whatever build of the dependency happens to be
    /// current then -- a library rebuilt after this
    /// artifact was, or another output built from the
    /// same source.
    aux_pins: Vec<(std::path::PathBuf, SourceTree)>,
    /// The compilation-shaping options the producing
    /// invocation carried (its forwarded rustc arguments --
    /// `--cfg`, `--check-cfg`, codegen and lint options, and
    /// the rest of that family): what a later run of the
    /// artifact (see `artifact_run`) replays through
    /// `--rustc-arg` so the recorded source converts under
    /// the same configuration its build used, not merely
    /// against the same libraries.
    rustc_args: Vec<String>,
    /// The `--emit` kinds the producing invocation spelled
    /// (empty when it spelled none): the output kinds shape
    /// the crate's recorded hash -- a build emitting both
    /// `link` and `metadata` hashes differently from one
    /// emitting `link` alone -- so the metadata-inspection
    /// rebuild (see `ls_inspection_run`) replays them.
    emit_kinds: Vec<String>,
    /// The identity (device and inode) of the placeholder
    /// file the producing invocation left at its output
    /// path, as it stood when the build recorded it: how a
    /// later execution lookup tells this artifact's file
    /// from another's after the recipe renames one over the
    /// other (see `ToolRegistry::get_for_run`).
    file_id: Option<(u64, u64)>,
}

/// The artifact registry of one run (see `execute`): artifact
/// paths in the order the guest produced them (a recipe builds
/// a crate before naming it as an `--extern` input, so build
/// order is dependency order).
#[derive(Default)]
pub(crate) struct ToolRegistry {
    entries: std::sync::Mutex<Vec<(std::path::PathBuf, ToolArtifact)>>,
    /// Source trees materialised to directories, keyed by
    /// the artifact's recorded source path, with the tree's
    /// content hash: a rebuilt artifact at the same path
    /// with a different tree gets a different directory.
    /// The value is the materialised root file's path.
    snapshot_files:
        std::sync::Mutex<sparagmos_mir::FastMap<std::path::PathBuf, (u64, std::path::PathBuf)>>,
}

/// A detached copy of one recorded artifact: the registry
/// hands these out, so a caller can hold an artifact while
/// the registry keeps accepting records.
fn cloned_artifact(a: &ToolArtifact) -> ToolArtifact {
    ToolArtifact {
        name: a.name.clone(),
        source: a.source.clone(),
        source_tree: a.source_tree.clone(),
        build_cwd: a.build_cwd.clone(),
        edition: a.edition.clone(),
        crate_type: a.crate_type.clone(),
        compile_env_clear: a.compile_env_clear,
        compile_envs: a.compile_envs.clone(),
        aux_specs: a.aux_specs.clone(),
        aux_pins: a.aux_pins.clone(),
        rustc_args: a.rustc_args.clone(),
        emit_kinds: a.emit_kinds.clone(),
        file_id: a.file_id,
    }
}

/// A host string from a byte string the interpreter's
/// model carries (an environment name or value, a working
/// directory). On Unix the bytes are the host string
/// itself. On other hosts the byte strings this driver
/// carries are UTF-8 text -- the form the guest
/// environment file and the tool plumbing produce there --
/// and the host string is that text.
fn os_string_from_bytes(bytes: &[u8]) -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        std::ffi::OsStr::from_bytes(bytes).to_os_string()
    }
    #[cfg(not(unix))]
    {
        std::ffi::OsString::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// The identity (device and inode numbers) of the file at
/// `path`: what distinguishes one artifact's placeholder
/// file from another's after a recipe moves files around,
/// given every placeholder holds the same (empty) bytes.
/// `None` when the file cannot be stat'ed, or when the
/// host exposes no such identity for a file.
fn file_identity(path: &std::path::Path) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let md = std::fs::metadata(path).ok()?;
        Some((md.dev(), md.ino()))
    }
    #[cfg(not(unix))]
    {
        // The caller falls back to the path record alone,
        // as it does for a file that cannot be stat'ed.
        let _ = path;
        None
    }
}

impl ToolRegistry {
    fn get(&self, path: &std::path::Path) -> Option<ToolArtifact> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, a)| cloned_artifact(a))
    }

    /// The recorded artifact a pathless `--extern <name>`
    /// denotes, resolved the way the compiler's own locator
    /// resolves it: the `-L` directories in the order the
    /// invocation spelled them, and within one directory the
    /// form the invocation's link preference consumes first
    /// (the rlib, then the shared library, then the rmeta;
    /// with `-C prefer-dynamic` the shared library first). A
    /// recorded file matches the name when it is spelled the
    /// way the locator spells a candidate for the crate:
    /// `lib<name>.<ext>`, or `lib<name>-<suffix>.<ext>` for a
    /// build that carried an extra-filename suffix. Among
    /// equally ranked candidates the most recently recorded
    /// stands (a rebuilt crate's later build is the one its
    /// directory now holds). `None` when no recorded artifact
    /// matches: the name is then the session's own to resolve
    /// (a sysroot crate above all).
    fn artifact_for_pathless(
        &self,
        name: &str,
        search_dirs: &[std::path::PathBuf],
        prefer_dynamic: bool,
    ) -> Option<ToolArtifact> {
        let entries = self.entries.lock().unwrap();
        let mut best: Option<(usize, u8, u8, usize, ToolArtifact)> = None;
        for (dir_idx, dir) in search_dirs.iter().enumerate() {
            for (rec_idx, (path, art)) in entries.iter().enumerate() {
                if path.parent() != Some(dir.as_path()) {
                    continue;
                }
                let Some(fname) = path.file_name().map(|n| n.to_string_lossy().into_owned())
                else {
                    continue;
                };
                let Some(stem) = fname.strip_prefix(&format!("lib{name}")) else {
                    continue;
                };
                let (exact, ext) = if let Some(e) = stem.strip_prefix('.') {
                    (0u8, e)
                } else if let Some(rest) = stem.strip_prefix('-') {
                    match rest.rsplit_once('.') {
                        Some((_, e)) => (1u8, e),
                        None => continue,
                    }
                } else {
                    continue;
                };
                let form = match ext {
                    "rlib" => {
                        if prefer_dynamic {
                            1
                        } else {
                            0
                        }
                    }
                    "so" => {
                        if prefer_dynamic {
                            0
                        } else {
                            1
                        }
                    }
                    "rmeta" => 2,
                    _ => continue,
                };
                let better = match &best {
                    None => true,
                    Some((d, f, e, r, _)) => {
                        (dir_idx, form, exact) < (*d, *f, *e)
                            || ((dir_idx, form, exact) == (*d, *f, *e) && rec_idx > *r)
                    }
                };
                if better {
                    best = Some((dir_idx, form, exact, rec_idx, cloned_artifact(art)));
                }
            }
        }
        best.map(|(_, _, _, _, art)| art)
    }

    /// The artifact an execution of the file at `path` must
    /// run. The registry's records are keyed by the path a
    /// build produced its output at, but a recipe can move
    /// files after building them -- `std::fs::rename` of one
    /// artifact over another's path is the plain case -- and
    /// the interpreter's filesystem builtins perform such
    /// moves directly on the host, with no word to this
    /// registry. So the lookup follows the file itself: when
    /// the file now at `path` carries an identity a build
    /// recorded, that build's artifact is the program the
    /// path now denotes, wherever it was recorded under.
    /// When the path's recorded artifact is no longer the
    /// file there and no recorded identity matches, what
    /// stands there is not an artifact this run produced,
    /// and the execution is refused rather than answered
    /// with a stale program. When the file cannot be
    /// stat'ed (it is gone), the path record alone decides,
    /// as before.
    fn get_for_run(&self, path: &std::path::Path) -> Result<Option<ToolArtifact>, String> {
        let entries = self.entries.lock().unwrap();
        if let Some(id) = file_identity(path) {
            if let Some((_, a)) = entries.iter().find(|(_, a)| a.file_id == Some(id)) {
                return Ok(Some(cloned_artifact(a)));
            }
            if entries.iter().any(|(p, _)| p == path) {
                return Err(format!(
                    "tool interception: the file at `{}` was replaced after it was built; what stands there is not an artifact this run produced",
                    path.display()
                ));
            }
            return Ok(None);
        }
        Ok(entries
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, a)| cloned_artifact(a)))
    }

    /// The source a conversion of `artifact` must read: the
    /// recorded path itself while every file of the recorded
    /// tree still holds the bytes the build converted (the
    /// common case, and the one whose `file!` spellings stay
    /// the build's), and a materialised snapshot of the
    /// recorded tree -- relative layout preserved, so the
    /// root's `mod` and `include!` inputs stand beside it --
    /// once the recipe has rewritten or deleted any of it.
    fn effective_source(&self, artifact: &ToolArtifact) -> std::path::PathBuf {
        self.effective_source_of(&artifact.source, &artifact.source_tree)
    }

    /// `effective_source` for a bare (source path, tree)
    /// pair: an artifact's own source, or one recorded
    /// dependency pin (see `ToolArtifact::aux_pins`).
    fn effective_source_of(
        &self,
        source: &std::path::Path,
        tree: &SourceTree,
    ) -> std::path::PathBuf {
        if source_tree_intact(source, tree) {
            return source.to_path_buf();
        }
        use std::hash::Hasher as _;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for (rel, bytes) in tree {
            hasher.write(rel.as_os_str().as_encoded_bytes());
            hasher.write(bytes);
        }
        let hash = hasher.finish();
        let mut files = self.snapshot_files.lock().unwrap();
        if let Some((h, path)) = files.get(source) {
            if *h == hash {
                return path.clone();
            }
        }
        let root_name = source
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "source.rs".to_string());
        let base =
            std::env::temp_dir().join(format!("sparagmos-artifact-sources-{}", std::process::id()));
        // The tree is read only by this process and by the
        // child driver processes it waits for, so it is dead
        // once this process exits: register the base for
        // removal on every exit path (#537).
        register_process_scratch(&base);
        let dir = base.join(format!("{hash:016x}"));
        for (rel, bytes) in tree {
            let target = dir.join(rel);
            if let Some(parent) = target.parent() {
                // The materialised tree copies every recorded
                // neighbouring file verbatim -- a private file
                // beside the crate root among them -- so it
                // must not stand in the shared temporary
                // directory under the default permissions:
                // keep every directory of it owner-only. The
                // mode is set at creation time, not tightened
                // afterwards: a create-then-tighten sequence
                // leaves a window in which a concurrent
                // observer sees the tree at the default mode
                // (a parallel test run caught exactly that in
                // CI). The restriction below is still applied
                // on each visit, so a directory an older run
                // left at this pid's name is tightened too.
                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt as _;
                    builder.mode(0o700);
                }
                let _ = builder.create(parent);
                for ancestor in parent.ancestors() {
                    if !ancestor.starts_with(&base) {
                        break;
                    }
                    restrict_to_owner(ancestor, 0o700);
                    if ancestor == base {
                        break;
                    }
                }
            }
            // Owner-only from the moment the file exists,
            // and tightened again after the write in case a
            // file of that name already stood there.
            use std::io::Write as _;
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                options.mode(0o600);
            }
            let _ = options
                .open(&target)
                .and_then(|mut f| f.write_all(bytes));
            restrict_to_owner(&target, 0o600);
        }
        let path = dir.join(root_name);
        files.insert(source.to_path_buf(), (hash, path.clone()));
        path
    }

    /// The path-prefix remap a conversion reading the
    /// source at `source` from its snapshot needs, so the
    /// converted program's source-location spellings
    /// (`file!` and its kin) stay the build's: when the
    /// recorded tree no longer stands intact, the
    /// conversion reads the materialised snapshot under
    /// the returned scratch directory, while the build
    /// read the same relative layout under the recorded
    /// source's own directory -- the pair to hand rustc as
    /// `--remap-path-prefix <from>=<to>`. `None` when the
    /// recorded path itself is read (the intact case,
    /// whose spellings already are the build's).
    fn snapshot_remap(
        &self,
        source: &std::path::Path,
        tree: &SourceTree,
    ) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
        if source_tree_intact(source, tree) {
            return None;
        }
        let materialised = self.effective_source_of(source, tree);
        let from = materialised.parent()?.to_path_buf();
        let to = source.parent()?.to_path_buf();
        Some((from, to))
    }

    /// One `--aux` spec with its source path routed
    /// through a recorded dependency pin rather than the
    /// registry's current state: the conversion the spec
    /// feeds reads the tree the pinned build converted,
    /// even if the dependency has since been rebuilt (at
    /// the same output path, or as another output from
    /// the same source).
    fn pinned_aux_spec(&self, spec: &str, pin: &(std::path::PathBuf, SourceTree)) -> String {
        let Some((name, rest)) = spec.split_once('=') else {
            return spec.to_string();
        };
        let attrs = match rest.split_once(';') {
            Some((_, a)) => format!(";{a}"),
            None => String::new(),
        };
        format!(
            "{}={}{}",
            name,
            self.effective_source_of(&pin.0, &pin.1).display(),
            attrs
        )
    }

    /// `specs` with each entry routed through its
    /// recorded pin (see `pinned_aux_spec`). Specs and
    /// pins are recorded together by `tool_run`, so a
    /// spec without a pin does not arise for a recorded
    /// artifact; should one appear anyway it stands as
    /// recorded -- no resolution against the registry's
    /// current state happens anywhere on this path.
    fn pinned_aux_specs(
        &self,
        specs: &[String],
        pins: &[(std::path::PathBuf, SourceTree)],
    ) -> Vec<String> {
        specs
            .iter()
            .enumerate()
            .map(|(i, s)| match pins.get(i) {
                Some(pin) => self.pinned_aux_spec(s, pin),
                None => s.clone(),
            })
            .collect()
    }

    /// The `--aux` specs a conversion tail hands its
    /// subprocess, each resolved against the dependency
    /// version its build bound (see
    /// `ToolArtifact::aux_pins`), and carrying the binding
    /// designations the flat list alone cannot express,
    /// plus the designations for the conversion's own
    /// input (returned as the `--aux-bind` values).
    ///
    /// `specs`/`pins` are a bound list as
    /// `bind_artifact_with_deps` produced it (or an
    /// artifact's recorded list): each spec's owner is
    /// recovered through `artifact_for_spec`, and the
    /// owner's own recorded dependencies -- the versions
    /// its build bound -- become the spec's `;need=`
    /// designations (see `AuxSpec::needs`), naming the
    /// list entries those dependencies stand at by their
    /// pinned paths. When one name in the list is built
    /// from several sources, every spec under that name
    /// also gains a `;uniq=` token (see `AuxSpec::uniq`),
    /// so the builds' artifacts stand under distinct
    /// files instead of overwriting one another.
    ///
    /// `top_level` names the list positions the caller's
    /// own invocation bound directly (its explicit
    /// `--extern` arguments and its `extern crate`
    /// bindings), with the names it bound them under:
    /// those are the input's designations, returned as
    /// (name, pinned source path) pairs. An artifact run,
    /// whose invocation is gone, recovers the roots from
    /// the recorded list itself (see `artifact_run`).
    fn designated_aux_specs(
        &self,
        specs: &[String],
        pins: &[(std::path::PathBuf, SourceTree)],
        top_level: &[(String, usize)],
    ) -> (Vec<String>, Vec<(String, String)>) {
        // One build standing under several crate types at
        // once (a source declaring both `rlib` and
        // `dylib`, say) is one dependency offered in
        // several forms, not several dependencies: a
        // native consumer binds the crate once and the
        // locator picks the form its link consumes. The
        // recorded list keeps every form (the loader walk
        // decides consumption from the full set), but a
        // conversion handed every form builds the crate
        // once per form -- each build taking the source's
        // first linkable declared type -- and the
        // consumer's compilation refuses the duplicates
        // as multiple candidates for one dependency
        // (E0464), where the native compilation accepts
        // the single crate. The designation therefore
        // collapses each build's forms (same name, same
        // recorded pin, specs equal but for the
        // crate-type attribute) to the first, and every
        // position the callers and the recorded
        // dependencies name is remapped to the standing
        // form's place. Distinct builds of one source
        // (another edition, a changed tree) keep their
        // distinct specs and the designation discipline
        // decides between them as before.
        let form_key = |s: &str| -> String {
            s.split(';')
                .filter(|attr| !attr.starts_with("crate-type="))
                .collect::<Vec<_>>()
                .join(";")
        };
        // The collapse compares recorded pins, so it
        // runs only on a list whose pins stand beside
        // every spec (the shape every producer builds);
        // a shorter pin list passes through unaltered,
        // as it did before the collapse existed.
        let mut remap: Vec<Option<usize>> = vec![None; specs.len()];
        let mut kept_specs: Vec<String> = Vec::new();
        let mut kept_pins: Vec<(std::path::PathBuf, SourceTree)> = Vec::new();
        if pins.len() >= specs.len() {
            for (i, spec) in specs.iter().enumerate() {
                let sibling = kept_specs
                    .iter()
                    .zip(kept_pins.iter())
                    .position(|(s, p)| {
                        *p == pins[i] && form_key(s) == form_key(spec)
                    });
                match sibling {
                    Some(j) => remap[i] = Some(j),
                    None => {
                        remap[i] = Some(kept_specs.len());
                        kept_specs.push(spec.clone());
                        kept_pins.push(pins[i].clone());
                    }
                }
            }
        } else {
            kept_specs = specs.to_vec();
            kept_pins = pins.to_vec();
            for (i, slot) in remap.iter_mut().enumerate() {
                *slot = Some(i);
            }
        }
        let orig_specs = specs;
        let specs: &[String] = &kept_specs;
        let pins: &[(std::path::PathBuf, SourceTree)] = &kept_pins;
        let top_level: Vec<(String, usize)> = top_level
            .iter()
            .filter_map(|(name, idx)| remap[*idx].map(|j| (name.clone(), j)))
            .collect();
        let top_level: &[(String, usize)] = &top_level;
        let mut out = self.pinned_aux_specs(specs, pins);
        let pinned_path = |spec: &str| -> String {
            let rest = spec.split_once('=').map(|(_, r)| r).unwrap_or("");
            rest.split(';').next().unwrap_or("").to_string()
        };
        let paths: Vec<String> = out.iter().map(|s| pinned_path(s)).collect();
        // Uniqueness tokens for names this list builds
        // from several distinct specs (the same name at
        // the same path under different attributes is a
        // distinct build too: its artifact would stand
        // under the same file name).
        let mut by_name: sparagmos_mir::FastMap<&str, Vec<usize>> =
            sparagmos_mir::FastMap::default();
        for (i, spec) in specs.iter().enumerate() {
            by_name
                .entry(spec.split('=').next().unwrap_or(""))
                .or_default()
                .push(i);
        }
        for idxs in by_name.values() {
            let distinct: sparagmos_mir::FastSet<&str> =
                idxs.iter().map(|&i| out[i].as_str()).collect();
            if distinct.len() > 1 {
                for &i in idxs {
                    out[i].push_str(&format!(";uniq={i}"));
                }
            }
        }
        // Per-spec dependency designations, from each
        // spec owner's recorded bindings.
        for i in 0..specs.len() {
            let Some(owner) = pins
                .get(i)
                .and_then(|pin| self.artifact_for_spec(&specs[i], pin))
            else {
                continue;
            };
            let deps: Vec<String> =
                owner.aux_specs.iter().cloned().collect();
            for dep_spec in &deps {
                // A dependency recorded under a form the
                // collapse dropped stands at its sibling
                // form's place in this list.
                let Some(j) = specs
                    .iter()
                    .position(|s| s == dep_spec)
                    .or_else(|| {
                        orig_specs
                            .iter()
                            .position(|s| s == dep_spec)
                            .and_then(|old| remap[old])
                    })
                else {
                    continue;
                };
                let dep_name = dep_spec.split('=').next().unwrap_or("");
                out[i].push_str(&format!(";need={dep_name}={}", paths[j]));
            }
        }
        let binds = top_level
            .iter()
            .map(|(name, idx)| (name.clone(), paths[*idx].clone()))
            .collect();
        (out, binds)
    }

    /// The recorded artifact a bound `--aux` spec denotes:
    /// the artifact whose build the spec was taken from,
    /// identified by its pinned source and by the spec the
    /// artifact itself renders under the spec's binding name
    /// (a rebuild of the same source renders the same spec;
    /// the first match stands).
    fn artifact_for_spec(
        &self,
        spec: &str,
        pin: &(std::path::PathBuf, SourceTree),
    ) -> Option<ToolArtifact> {
        self.entry_for_spec(spec, pin).map(|(_, a)| a)
    }

    /// The registry entry a bound `--aux` spec denotes,
    /// with the output path the entry stands under: the
    /// path the dependency's build produced its file at,
    /// which is where a later run of a dependent artifact
    /// looks for the file (see `missing_dynamic_dependency`).
    fn entry_for_spec(
        &self,
        spec: &str,
        pin: &(std::path::PathBuf, SourceTree),
    ) -> Option<(std::path::PathBuf, ToolArtifact)> {
        let name = spec.split('=').next().unwrap_or("");
        self.entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, a)| a.source == pin.0)
            .find(|(_, a)| aux_spec_for(name, a) == spec)
            .map(|(p, a)| (p.clone(), cloned_artifact(a)))
    }

    /// The recorded dynamic-library dependency of
    /// `artifact` a native loader would fail to find: the
    /// first of the dependencies the run's binary actually
    /// loads, in the order the loader reaches them (a
    /// dependent before the libraries it itself needs --
    /// the recorded order reversed), whose file no longer
    /// stands at the path its build produced it at.
    ///
    /// A dependency's recorded form is not necessarily the
    /// form the binary linked: one build of a crate can
    /// stand in the registry under several crate types at
    /// once (a single invocation producing both a dylib and
    /// an rlib of the same crate records both), and the
    /// registry binds every form to a dependent's
    /// `--extern`. Which form a build consumed is decided
    /// the way the linker decides it (see `consumed_form`):
    /// a build that preferred dynamic linking takes the
    /// dylib, any other build takes the rlib when one
    /// stands, and a name offered in only one form is
    /// consumed in that form. Only the consumed form is
    /// the loader's concern -- a statically linked
    /// dependency's code stands in the binary itself, and
    /// removing its file after the build changes nothing a
    /// run can observe, even when a dylib of the same crate
    /// was recorded beside it and is removed too.
    ///
    /// A consumed dependency's own dynamic dependencies
    /// are the loader's concern as well, whichever form
    /// was consumed here: a loaded dylib names them, and a
    /// statically linked rlib's metadata propagates them
    /// to the binary. The walk therefore descends into
    /// every consumed dependency, with the dependency's
    /// own recorded arguments deciding which of ITS
    /// dependencies were consumed. `None` when every
    /// dynamic dependency the binary loads still stands.
    fn missing_dynamic_dependency(
        &self,
        artifact: &ToolArtifact,
    ) -> Option<std::path::PathBuf> {
        let mut seen: sparagmos_mir::FastSet<std::path::PathBuf> =
            sparagmos_mir::FastSet::default();
        self.missing_dynamic_dependency_in(artifact, &mut seen)
    }

    fn missing_dynamic_dependency_in(
        &self,
        artifact: &ToolArtifact,
        seen: &mut sparagmos_mir::FastSet<std::path::PathBuf>,
    ) -> Option<std::path::PathBuf> {
        // The names this build bound, in the order the
        // loader reaches them: the recorded order reversed,
        // each name once.
        let mut names: Vec<&str> = Vec::new();
        for spec in artifact.aux_specs.iter().rev() {
            let name = spec.split('=').next().unwrap_or("");
            if !names.contains(&name) {
                names.push(name);
            }
        }
        for name in names {
            // Every recorded form of this name the build's
            // specs resolve to.
            let mut forms: Vec<(std::path::PathBuf, ToolArtifact)> = Vec::new();
            for (spec, pin) in artifact
                .aux_specs
                .iter()
                .zip(artifact.aux_pins.iter())
            {
                if spec.split('=').next().unwrap_or("") == name {
                    if let Some(entry) = self.entry_for_spec(spec, pin) {
                        forms.push(entry);
                    }
                }
            }
            let Some((path, dep)) = consumed_form(artifact, &forms) else {
                continue;
            };
            if matches!(
                dep.crate_type.as_deref(),
                Some("dylib") | Some("cdylib") | Some("sdylib")
            ) && !path.is_file()
            {
                return Some(path);
            }
            if dep.crate_type.as_deref() != Some("proc-macro")
                && seen.insert(path.clone())
            {
                if let Some(missing) =
                    self.missing_dynamic_dependency_in(&dep, seen)
                {
                    return Some(missing);
                }
            }
        }
        None
    }

    fn record(&self, path: std::path::PathBuf, artifact: ToolArtifact) {
        let mut entries = self.entries.lock().unwrap();
        if let Some(slot) = entries.iter_mut().find(|(p, _)| *p == path) {
            slot.1 = artifact;
        } else {
            entries.push((path, artifact));
        }
    }

    /// The registry's recorded file identities as they stand
    /// at this moment: for every entry, its path, the file
    /// identity its record carries, and the identity of the
    /// file standing at the path now. `tool_run` takes this
    /// snapshot on entry and hands it to `refresh_identities`
    /// on success (see there).
    fn identity_snapshot(
        &self,
    ) -> Vec<(
        std::path::PathBuf,
        Option<(u64, u64)>,
        Option<(u64, u64)>,
    )> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .map(|(path, artifact)| {
                (path.clone(), artifact.file_id, file_identity(path))
            })
            .collect()
    }

    /// Adopt the identity of the file now standing at a
    /// recorded artifact's path, for every entry an invocation
    /// span (see `identity_snapshot`, taken on the invocation's
    /// entry) proves the invocation's own work produced: the
    /// entry was not re-recorded inside the span, the file
    /// stood as recorded when the span began, and a different
    /// file stands there now.
    ///
    /// The span is the point: while an invocation runs, the
    /// guest is blocked inside it, so the only writers are
    /// this run's own tool machinery -- the conversion
    /// session and the real-compiler runs it drives. A split
    /// build is the shape that needs this: `-Zno-link` records
    /// its link output as a placeholder, and the matching
    /// `-Zlink-only` invocation's session performs the real
    /// link itself, landing the produced executable on the
    /// recorded path under whatever identity the host's link
    /// leaves it -- an in-place write keeps the placeholder's
    /// identity, a replacement does not. The record denotes
    /// the artifact this run produced at that path, so it
    /// follows the file the run's own work left standing.
    ///
    /// A file the guest replaced outside an invocation keeps
    /// the refusal `get_for_run` gives it: no span covers the
    /// replacement, and at the next span's entry the file no
    /// longer stands as recorded, so its identity is never
    /// adopted.
    fn refresh_identities(
        &self,
        snapshot: &[(
            std::path::PathBuf,
            Option<(u64, u64)>,
            Option<(u64, u64)>,
        )],
    ) {
        let mut entries = self.entries.lock().unwrap();
        for (path, artifact) in entries.iter_mut() {
            let Some((_, recorded, standing)) =
                snapshot.iter().find(|(p, _, _)| p == path)
            else {
                continue;
            };
            if *recorded != artifact.file_id || standing != recorded {
                continue;
            }
            if let Some(current) = file_identity(path) {
                if Some(current) != artifact.file_id {
                    artifact.file_id = Some(current);
                }
            }
        }
    }

    fn all(&self) -> Vec<(std::path::PathBuf, ToolArtifact)> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .map(|(p, a)| (p.clone(), cloned_artifact(a)))
            .collect()
    }
}

/// The per-invocation cap on one conversion subprocess: a
/// conversion that has not finished by then is not going to,
/// and the recipe's own harness applies its (larger) budget to
/// the whole run.
const TOOL_RUN_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(180);

/// An absolute form of `path`, resolved against `cwd` when the
/// guest spelled it relative. Lexical only: the registry keys
/// are built the same way, so the spellings a recipe uses for
/// an artifact it produced meet the keys it looks up later.
fn absolutize(cwd: &std::path::Path, path: &str) -> std::path::PathBuf {
    let p = std::path::PathBuf::from(path);
    if p.is_absolute() {
        p
    } else {
        cwd.join(p)
    }
}

/// The file name a real rustc gives the artifact of one crate
/// type: the crate name with the build's `-C extra-filename`
/// suffix verbatim between it and the extension ("" when the
/// invocation set none). A binary is the one exception to the
/// crate-name rule: rustc names it after the input file's stem
/// verbatim (hyphens kept) when the crate name itself came
/// from that stem, so the caller passes that stem as
/// `bin_base` (the crate name when it was spelled by
/// `--crate-name` or `#![crate_name]`).
fn artifact_filename(
    crate_name: &str,
    bin_base: &str,
    crate_type: &str,
    extra_filename: &str,
) -> String {
    match crate_type {
        "bin" => format!("{bin_base}{extra_filename}"),
        "dylib" | "cdylib" | "sdylib" | "proc-macro" => {
            format!("lib{crate_name}{extra_filename}.so")
        }
        "staticlib" => format!("lib{crate_name}{extra_filename}.a"),
        "rmeta" => format!("lib{crate_name}{extra_filename}.rmeta"),
        _ => format!("lib{crate_name}{extra_filename}.rlib"),
    }
}

/// The output files of one intercepted invocation, named the
/// way a real rustc names them. The naming rules (each
/// verified against the reference compiler):
///
/// - An explicit `--emit kind=path` names that kind's file.
/// - With `-o` and exactly one output, the output is the `-o`
///   file itself, whatever its kind.
/// - With `-o` and several outputs, the `-o` path is a
///   template: a binary link output is the `-o` file itself,
///   the other link outputs keep their conventional names,
///   and every emit file is named from the `-o` file's stem
///   (metadata keeps its `lib` prefix: `lib<stem>.rmeta`;
///   dep-info is `<stem>.d`).
/// - Without `-o`, link outputs take their conventional
///   names (see `artifact_filename`) in the out dir, and an
///   emit file is `<stem><extra>.<ext>` there, where the
///   stem is the output stem (the `--crate-name` spelling,
///   else the input file's stem verbatim, hyphens kept --
///   the same base a binary output is named from). Only
///   the `lib`-prefixed artifacts (rlib, rmeta, dylib,
///   staticlib) are named from the crate name proper, in
///   which hyphens become underscores: an `--emit asm` of
///   `foo-bar.rs` writes `foo-bar.s` and its dep-info is
///   `foo-bar.d`, while its library is `libfoo_bar.rlib`
///   (each verified against the reference compiler).
struct ToolOutputs {
    /// One path per crate type, in type order; empty when
    /// the invocation produces no link output.
    link: Vec<std::path::PathBuf>,
    /// The metadata emit's file, when one was requested.
    metadata: Option<std::path::PathBuf>,
    /// The dep-info emit's file, when one was requested.
    dep_info: Option<std::path::PathBuf>,
    /// The MIR emit's file, when one was requested.
    mir: Option<std::path::PathBuf>,
    /// The text emit files (llvm-ir, llvm-bc, asm, obj), in
    /// request order.
    text: Vec<std::path::PathBuf>,
    /// The same files under the spellings the invocation's
    /// own construction gives them (a relative spelling
    /// stays relative): the forms the real compiler's
    /// output diagnostics name (see
    /// `output_filename_failure`).
    link_spelled: Vec<String>,
    metadata_spelled: Option<String>,
    dep_info_spelled: Option<String>,
    mir_spelled: Option<String>,
    text_spelled: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
fn tool_outputs_plan(
    cwd: &std::path::Path,
    out_base: &std::path::Path,
    crate_name: &str,
    bin_base: &str,
    extra_suffix: &str,
    types: &[String],
    link_output: bool,
    out_file: &Option<String>,
    emits: &[(String, Option<String>)],
) -> (
    Vec<std::path::PathBuf>,
    Option<std::path::PathBuf>,
    Option<std::path::PathBuf>,
    Option<std::path::PathBuf>,
    Vec<std::path::PathBuf>,
) {
    let out_abs = out_file.as_ref().map(|o| absolutize(cwd, o));
    let non_link = emits.iter().filter(|(k, _)| k != "link").count();
    let n_outputs = (if link_output { types.len() } else { 0 }) + non_link;
    let single = out_abs.is_some() && n_outputs == 1;
    // The `-o` template: its directory and file stem.
    let (o_dir, o_stem) = match &out_abs {
        Some(p) => (
            p.parent().map(|d| d.to_path_buf()),
            p.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ),
        None => (None, String::new()),
    };
    let explicit = |kind: &str| -> Option<std::path::PathBuf> {
        emits
            .iter()
            .find(|(k, _)| k == kind)
            .and_then(|(_, p)| p.as_ref())
            .map(|p| absolutize(cwd, p))
    };
    // The path of one non-link emit file of the extension
    // class `ext` (the metadata and dep-info shapes differ
    // and are handled by their own closures below).
    let emit_file = |kind: &str, ext: &str| -> Option<std::path::PathBuf> {
        if !emits.iter().any(|(k, _)| k == kind) {
            return None;
        }
        if let Some(p) = explicit(kind) {
            return Some(p);
        }
        if single {
            return out_abs.clone();
        }
        if let (Some(dir), true) = (&o_dir, out_abs.is_some()) {
            return Some(dir.join(format!("{o_stem}{extra_suffix}.{ext}")));
        }
        Some(out_base.join(format!("{bin_base}{extra_suffix}.{ext}")))
    };
    let mut link = Vec::new();
    if link_output {
        for (idx, ty) in types.iter().enumerate() {
            let path = if idx == 0 {
                explicit("link")
            } else {
                None
            }
            .or_else(|| {
                if single || (out_abs.is_some() && ty == "bin") {
                    out_abs.clone()
                } else {
                    None
                }
            })
            .unwrap_or_else(|| {
                out_base.join(artifact_filename(crate_name, bin_base, ty, extra_suffix))
            });
            link.push(path);
        }
    }
    let metadata = if !emits.iter().any(|(k, _)| k == "metadata") {
        None
    } else if let Some(p) = explicit("metadata") {
        Some(p)
    } else if single {
        out_abs.clone()
    } else if let (Some(dir), true) = (&o_dir, out_abs.is_some()) {
        Some(dir.join(format!("lib{o_stem}{extra_suffix}.rmeta")))
    } else {
        Some(out_base.join(artifact_filename(
            crate_name,
            bin_base,
            "rmeta",
            extra_suffix,
        )))
    };
    let dep_info = if !emits.iter().any(|(k, _)| k == "dep-info") {
        None
    } else if let Some(p) = explicit("dep-info") {
        Some(p)
    } else if single {
        out_abs.clone()
    } else if let (Some(dir), true) = (&o_dir, out_abs.is_some()) {
        Some(dir.join(format!("{o_stem}.d")))
    } else {
        Some(out_base.join(format!("{bin_base}{extra_suffix}.d")))
    };
    let mut text = Vec::new();
    for (kind, ext) in [
        ("llvm-ir", "ll"),
        ("llvm-bc", "bc"),
        ("asm", "s"),
        ("obj", "o"),
    ] {
        for (_, path) in emits.iter().filter(|(k, _)| k == kind) {
            let p = match path {
                Some(p) => absolutize(cwd, p),
                None => emit_file(kind, ext).expect("kind is present"),
            };
            text.push(p);
        }
    }
    (link, metadata, dep_info, emit_file("mir", "mir"), text)
}

/// Plan one invocation's output files (see
/// `tool_outputs_plan`) in both forms the interception
/// needs: the absolute paths it writes and records, and
/// the spellings the invocation's own construction gives
/// them, which the real compiler's output diagnostics use
/// (an `--out-dir` spelled `.` names its artifact
/// `./lib<crate>.rlib`; an `-o` names itself). The spelled
/// plan is the same computation over the spelled bases --
/// an empty working directory leaves every relative
/// spelling as spelled.
#[allow(clippy::too_many_arguments)]
fn tool_outputs(
    cwd: &std::path::Path,
    out_base: &std::path::Path,
    out_base_spelled: &std::path::Path,
    crate_name: &str,
    bin_base: &str,
    extra_suffix: &str,
    types: &[String],
    link_output: bool,
    out_file: &Option<String>,
    emits: &[(String, Option<String>)],
) -> ToolOutputs {
    let (link, metadata, dep_info, mir, text) = tool_outputs_plan(
        cwd,
        out_base,
        crate_name,
        bin_base,
        extra_suffix,
        types,
        link_output,
        out_file,
        emits,
    );
    let (link_s, metadata_s, dep_info_s, mir_s, text_s) = tool_outputs_plan(
        std::path::Path::new(""),
        out_base_spelled,
        crate_name,
        bin_base,
        extra_suffix,
        types,
        link_output,
        out_file,
        emits,
    );
    let spelled = |p: &std::path::PathBuf| p.display().to_string();
    ToolOutputs {
        link,
        metadata,
        dep_info,
        mir,
        text,
        link_spelled: link_s.iter().map(&spelled).collect(),
        metadata_spelled: metadata_s.as_ref().map(&spelled),
        dep_info_spelled: dep_info_s.as_ref().map(&spelled),
        mir_spelled: mir_s.as_ref().map(&spelled),
        text_spelled: text_s.iter().map(&spelled).collect(),
    }
}

/// The `--aux` spec binding one registered artifact.
fn aux_spec_for(name: &str, artifact: &ToolArtifact) -> String {
    let mut spec = format!("{}={}", name, artifact.source.display());
    if let Some(edition) = &artifact.edition {
        spec += &format!(";edition={edition}");
    }
    if let Some(crate_type) = &artifact.crate_type {
        spec += &format!(";crate-type={crate_type}");
    }
    if carried_force_unstable(&artifact.rustc_args) {
        spec += ";force-unstable=yes";
    }
    spec
}

/// Whether a forwarded rustc argument list carries
/// `-C prefer-dynamic` (the `--codegen` long spelling
/// included), in either its glued one-token spelling or
/// the split option + name pair.
fn carried_prefer_dynamic(args: &[String]) -> bool {
    let mut prev_codegen = false;
    for arg in args {
        if arg == "-Cprefer-dynamic"
            || arg == "--codegen=prefer-dynamic"
            || (prev_codegen && arg == "prefer-dynamic")
        {
            return true;
        }
        prev_codegen = arg == "-C" || arg == "--codegen";
    }
    false
}

/// The recorded form of one dependency that the build of
/// `artifact` actually linked, among the forms its specs
/// for the name resolve to (`forms`): the dylib form when
/// the build preferred dynamic linking and one stands,
/// otherwise the static form (an rlib, a staticlib, or a
/// build that recorded no crate type -- a library built
/// without naming one stands as an rlib) when one stands,
/// otherwise the dylib form, a name offered in only one
/// form being consumed in that form. `None` when no
/// linkable form stands (a name offered only as a
/// proc-macro is consumed by the compiler at build time,
/// never by the binary's link).
fn consumed_form(
    artifact: &ToolArtifact,
    forms: &[(std::path::PathBuf, ToolArtifact)],
) -> Option<(std::path::PathBuf, ToolArtifact)> {
    let dynamic = forms.iter().find(|(_, a)| {
        matches!(
            a.crate_type.as_deref(),
            Some("dylib") | Some("cdylib") | Some("sdylib")
        )
    });
    let static_form = forms.iter().find(|(_, a)| {
        matches!(
            a.crate_type.as_deref(),
            Some("rlib") | Some("staticlib") | None
        )
    });
    let chosen = if carried_prefer_dynamic(&artifact.rustc_args) {
        dynamic.or(static_form)
    } else {
        static_form.or(dynamic)
    };
    chosen.map(|(path, a)| (path.clone(), cloned_artifact(a)))
}

/// Whether a forwarded rustc argument list carries
/// `-Zforce-unstable-if-unmarked`, in either its glued
/// one-token spelling or the split `-Z` + name pair.
fn carried_force_unstable(args: &[String]) -> bool {
    let mut prev_dash_z = false;
    for arg in args {
        if arg == "-Zforce-unstable-if-unmarked"
            || (prev_dash_z && arg == "force-unstable-if-unmarked")
        {
            return true;
        }
        prev_dash_z = arg == "-Z";
    }
    false
}

/// The first mode of a forwarded `-Zunpretty=<modes>`
/// setting, in either its glued one-token spelling or the
/// split `-Z` + value pair; `None` when the invocation
/// carries no unpretty setting.
fn unpretty_first_mode(args: &[String]) -> Option<String> {
    let mut prev_dash_z = false;
    for arg in args {
        let value = if let Some(v) = arg.strip_prefix("-Zunpretty=") {
            Some(v)
        } else if prev_dash_z {
            arg.strip_prefix("unpretty=")
        } else {
            None
        };
        if let Some(v) = value {
            return Some(
                v.split(',').next().unwrap_or_default().to_string(),
            );
        }
        prev_dash_z = arg == "-Z";
    }
    None
}

/// Bind one registered artifact into a conversion's `aux`
/// list under `name`, preceded by the bindings its own build
/// recorded (see `ToolArtifact::aux_specs`): the artifact's
/// auxiliary build inside the conversion declares those
/// dependencies by name, and they must stand among the
/// conversion's auxiliary crates, in dependency order, for
/// the build to find them -- the chain a real compiler
/// resolves through the artifacts' own metadata and the
/// `-L` directory. The expansion is recursive (a
/// dependency's own dependencies precede it) and each
/// distinct spec is bound once.
///
/// One build can stand in the list under several crate
/// types at once (a source declaring both `rlib` and
/// `dylib`, say): the recorded list keeps every form --
/// the run-time loader walk decides which form a binary
/// consumed from the full set -- and the conversion
/// collapse of the forms into one binding happens where
/// the list is designated (see `designated_aux_specs`).
fn bind_artifact_with_deps(
    registry: &ToolRegistry,
    name: &str,
    artifact: &ToolArtifact,
    aux: &mut Vec<String>,
    aux_pins: &mut Vec<(std::path::PathBuf, SourceTree)>,
) {
    fn push_spec(
        registry: &ToolRegistry,
        spec: &str,
        pin: &(std::path::PathBuf, SourceTree),
        owner: Option<&ToolArtifact>,
        aux: &mut Vec<String>,
        aux_pins: &mut Vec<(std::path::PathBuf, SourceTree)>,
        depth: usize,
    ) {
        if depth > 32 || aux.iter().any(|s| s == spec) {
            return;
        }
        if let Some(owner) = owner {
            let deps: Vec<(String, (std::path::PathBuf, SourceTree))> = owner
                .aux_specs
                .iter()
                .cloned()
                .zip(owner.aux_pins.iter().cloned())
                .collect();
            for (dep_spec, dep_pin) in &deps {
                let dep_owner = registry.artifact_for_spec(dep_spec, dep_pin);
                push_spec(
                    registry,
                    dep_spec,
                    dep_pin,
                    dep_owner.as_ref(),
                    aux,
                    aux_pins,
                    depth + 1,
                );
            }
        }
        aux.push(spec.to_string());
        aux_pins.push(pin.clone());
    }
    let spec = aux_spec_for(name, artifact);
    let pin = (artifact.source.clone(), artifact.source_tree.clone());
    push_spec(registry, &spec, &pin, Some(artifact), aux, aux_pins, 0);
}

/// The subprocess's stderr with the driver's own report lines
/// removed: what remains is the compiler's diagnostics (and,
/// for `--print` invocations, the printed output, which the
/// session discipline routes to stderr), which is what a real
/// compiler child would have produced.
fn child_stream(stderr: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(stderr);
    let mut out = String::new();
    for line in text.lines() {
        if !line.starts_with("sparagmos-driver:") {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.into_bytes()
}

/// Serve a `-Zls` inspection whose input names a recorded
/// artifact (see the call site in `tool_run`): rebuild the
/// crate and its recorded dependencies with the real
/// compiler into a scratch directory -- replaying the
/// producing invocation's forwarded arguments and
/// environment, since both can shape the crate hash the
/// listing reports -- then let a conversion session inspect
/// the real crate file. The session's report text is the
/// answer, on stdout for a successful inspection, matching
/// how the informational branch reports `--print`.
fn ls_inspection_run(
    registry: &ToolRegistry,
    exe: &std::path::Path,
    art: &ToolArtifact,
    sysroot: &Option<String>,
    forward: &[String],
) -> Result<sparagmos_interp::ToolRunOutcome, String> {
    let failure = |text: String| sparagmos_interp::ToolRunOutcome {
        exit_code: 1,
        stdout: Vec::new(),
        stderr: text.into_bytes(),
    };
    let build_sysroot = match sysroot {
        Some(dir) => dir.clone(),
        None => std::env::var("SPARAGMOS_SYSROOT")
            .unwrap_or_else(|_| env!("SPARAGMOS_BUILD_SYSROOT").to_string()),
    };
    let aux_dir =
        std::env::temp_dir().join(format!("sparagmos-ls-inspect-{}", std::process::id()));
    if std::fs::create_dir_all(&aux_dir).is_err() {
        return Ok(failure(format!(
            "cannot create inspection scratch directory {}\n",
            aux_dir.display()
        )));
    }
    register_process_scratch(&aux_dir);
    let default_edition = art.edition.as_deref().unwrap_or("2015");
    // The recorded list's roots, as in `artifact_run`: the
    // entries no other entry's build recorded as a
    // dependency.
    let mut is_dependency = vec![false; art.aux_specs.len()];
    for (j, spec) in art.aux_specs.iter().enumerate() {
        let deps: Vec<String> = art
            .aux_pins
            .get(j)
            .and_then(|pin| registry.artifact_for_spec(spec, pin))
            .map(|owner| owner.aux_specs.clone())
            .unwrap_or_default();
        for dep in &deps {
            if let Some(k) = art.aux_specs.iter().position(|x| x == dep) {
                if k != j {
                    is_dependency[k] = true;
                }
            }
        }
    }
    let roots: Vec<(String, usize)> = art
        .aux_specs
        .iter()
        .enumerate()
        .filter(|(i, _)| !is_dependency[*i])
        .map(|(i, spec)| (spec.split('=').next().unwrap_or("").to_string(), i))
        .collect();
    let (dep_specs, _binds) =
        registry.designated_aux_specs(&art.aux_specs, &art.aux_pins, &roots);
    let mut previous: Vec<AuxBuilt> = Vec::new();
    for spec_text in &dep_specs {
        let spec = match parse_aux_spec(spec_text) {
            Ok(spec) => spec,
            Err(reason) => return Ok(failure(format!("{reason}\n"))),
        };
        match compile_aux(
            &build_sysroot,
            default_edition,
            &aux_dir,
            &spec,
            &previous,
            &[],
            &[],
            Mode::Convert,
        ) {
            Ok(built) => previous.push(built),
            Err(reason) => return Ok(failure(format!("{reason}\n"))),
        }
    }
    // The crate itself, built the way its producing
    // invocation built it: the recorded forwarded arguments
    // minus the crate-type tokens the spec already carries,
    // under the recorded environment.
    let mut spec_text = format!("{}={}", art.name, registry.effective_source(art).display());
    if let Some(edition) = &art.edition {
        spec_text.push_str(&format!(";edition={edition}"));
    }
    if let Some(crate_type) = &art.crate_type {
        spec_text.push_str(&format!(";crate-type={crate_type}"));
    }
    if carried_force_unstable(&art.rustc_args) {
        spec_text.push_str(";force-unstable=yes");
    }
    for dep in &dep_specs {
        let Some((dep_name, rest)) = dep.split_once('=') else {
            continue;
        };
        let dep_path = rest.split(';').next().unwrap_or("");
        if !dep_name.is_empty() && !dep_path.is_empty() {
            spec_text.push_str(&format!(";need={dep_name}={dep_path}"));
        }
    }
    let mut spec = match parse_aux_spec(&spec_text) {
        Ok(spec) => spec,
        Err(reason) => return Ok(failure(format!("{reason}\n"))),
    };
    let mut extra_args: Vec<String> = Vec::new();
    let mut skip_next = false;
    for token in &art.rustc_args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if token == "--crate-type" {
            skip_next = true;
            continue;
        }
        if token.starts_with("--crate-type=") {
            continue;
        }
        extra_args.push(token.clone());
    }
    if !art.emit_kinds.is_empty() {
        extra_args.push(format!("--emit={}", art.emit_kinds.join(",")));
    }
    spec.extra_args = extra_args;
    spec.compile_envs = art
        .compile_envs
        .iter()
        .map(|(name, value)| {
            (
                String::from_utf8_lossy(name).into_owned(),
                value
                    .as_ref()
                    .map(|value| String::from_utf8_lossy(value).into_owned()),
            )
        })
        .collect();
    let built = match compile_aux(
        &build_sysroot,
        default_edition,
        &aux_dir,
        &spec,
        &previous,
        &[],
        &[],
        Mode::Convert,
    ) {
        Ok(built) => built,
        Err(reason) => return Ok(failure(format!("{reason}\n"))),
    };
    let Some(real_file) = &built.artifact else {
        return Ok(failure(format!(
            "inspection target {} produced no crate file\n",
            art.name
        )));
    };
    let mut tail: Vec<String> = vec![real_file.display().to_string()];
    if let Some(dir) = sysroot {
        tail.push("--sysroot".to_string());
        tail.push(dir.clone());
    }
    tail.push("--rustc-arg".to_string());
    tail.push("-L".to_string());
    tail.push("--rustc-arg".to_string());
    tail.push(format!("dependency={}", aux_dir.display()));
    for token in forward {
        tail.push("--rustc-arg".to_string());
        tail.push(token.clone());
    }
    let (code, _stdout, stderr) = run_convert_subprocess(
        exe,
        &tail,
        &art.build_cwd,
        art.compile_env_clear,
        &art.compile_envs,
        None,
    )?;
    let text = child_stream(&stderr);
    Ok(if code == 0 {
        sparagmos_interp::ToolRunOutcome {
            exit_code: 0,
            stdout: text,
            stderr: Vec::new(),
        }
    } else {
        sparagmos_interp::ToolRunOutcome {
            exit_code: code,
            stdout: Vec::new(),
            stderr: text,
        }
    })
}

/// Whether the forwarded arguments ask for a `--print` kind
/// whose text the real compiler computes only at its link
/// stage: the linker argument line (`--print link-args`)
/// and the native static library note (`--print
/// native-static-libs`). The conversion session stops before
/// any link stage and prints nothing for these kinds, so an
/// invocation asking for one is served by a real-compiler
/// run instead (see `link_stage_run`).
fn link_stage_print_requested(forward: &[String]) -> bool {
    forward.windows(2).any(|w| {
        w[0] == "--print" && (w[1] == "link-args" || w[1] == "native-static-libs")
    })
}

/// Whether the forwarded arguments ask the compiler to
/// surface the linker's own output as diagnostics: the
/// `linker-messages` lint, requested with `-W` or `-D` in
/// any of its spellings (glued, separate, or the long
/// `--warn` / `--deny` forms). The messages are computed
/// only at the real compiler's link stage -- they are the
/// linker's stdout and stderr, wrapped by the compiler --
/// and the conversion session never reaches a link stage,
/// so an invocation asking for them is served by a
/// real-compiler run instead (see `link_stage_run`). The
/// explicit request is the gate, not linker noise in
/// general: the lint is warn-by-default, but an invocation
/// that never names it declares no interest in the text,
/// and the fabricated outcome's silence stays faithful
/// for the links whose linker prints nothing.
fn linker_messages_requested(forward: &[String]) -> bool {
    let mut lint_flag = false;
    for tok in forward {
        if lint_flag && tok == "linker-messages" {
            return true;
        }
        lint_flag = matches!(tok.as_str(), "-W" | "-D" | "--warn" | "--deny");
        if matches!(
            tok.as_str(),
            "-Wlinker-messages"
                | "-Dlinker-messages"
                | "--warn=linker-messages"
                | "--deny=linker-messages"
        ) {
            return true;
        }
    }
    false
}

/// The library name a `-l` option value names: the value's
/// grammar is `kind[:modifiers]=name` or a bare `name`.
/// Returns `None` for the `link-arg` kind (which names a
/// linker argument, not a library) and for an empty name.
fn link_option_library(value: &str) -> Option<String> {
    let (kind, name) = match value.split_once('=') {
        Some((kind, name)) => (kind.split(':').next().unwrap_or(""), name),
        None => ("", value),
    };
    if kind == "link-arg" || name.is_empty() {
        return None;
    }
    Some(name.to_string())
}

/// The library names an artifact's producing invocation and
/// source name without an `--extern` binding: its `-l`
/// options (either spelling) and its source's `#[link]`
/// attributes. A real rebuild of the artifact searches for
/// these libraries, so the print inspection's closure must
/// rebuild the recorded builds that produced them (see
/// `link_stage_run`).
/// Whether `text` declares `extern crate <name>` as its
/// own item: the name must stand as a whole token, not as
/// the prefix of a longer one. A source declaring
/// `extern crate reproducible_build_aux;` does not declare
/// `reproducible_build`, and binding a recorded build of
/// the shorter name on the strength of the longer one's
/// declaration hands the session -- and every closure
/// gathered from its bindings -- a crate the compilation
/// never named (in the plain case, the compilation's own
/// previous build, when one crate of a pair is named by
/// prefixing the other).
fn declares_extern_crate(text: &str, name: &str) -> bool {
    let needle = format!("extern crate {name}");
    let mut rest = text;
    while let Some(at) = rest.find(&needle) {
        let after = &rest[at + needle.len()..];
        match after.chars().next() {
            None => return true,
            Some(c) if !(c.is_ascii_alphanumeric() || c == '_') => return true,
            _ => {}
        }
        rest = &rest[at + needle.len()..];
    }
    false
}

fn unbound_library_names(registry: &ToolRegistry, art: &ToolArtifact) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut separate_value = false;
    for tok in &art.rustc_args {
        if separate_value {
            separate_value = false;
            if let Some(name) = link_option_library(tok) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            continue;
        }
        if tok == "-l" {
            separate_value = true;
        } else if let Some(value) = tok.strip_prefix("-l") {
            if let Some(name) = link_option_library(value) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    let source = registry.effective_source(art);
    let text = std::fs::read_to_string(&source).unwrap_or_default();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("#[link(") {
        rest = &rest[at + "#[link(".len()..];
        let end = rest.find(')').unwrap_or(rest.len());
        let attrs = &rest[..end];
        if let Some(name_at) = attrs.find("name") {
            let after = &attrs[name_at + "name".len()..];
            if let Some(quote) = after.find('"') {
                let value = &after[quote + 1..];
                if let Some(close) = value.find('"') {
                    let name = value[..close].to_string();
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
            }
        }
    }
    names
}

/// Serve an invocation whose answer is computed only at
/// the real compiler's link stage, the way an `-Zls`
/// inspection is served (see `ls_inspection_run`): rebuild
/// the invocation's bound dependency closure with the real
/// compiler into a scratch directory, then let the real
/// compiler answer the invocation itself against the rebuilt
/// libraries. The outcome is the real compiler's own -- its
/// exit code and both of its streams, verbatim -- because
/// the answer is a function of the whole link stage (the
/// ordered native libraries of every crate in the closure,
/// the linker flavor's rendering of them, the failure to
/// find a library the link must name), which no conversion
/// session reaches.
///
/// Two kinds of invocation are served here. A `--print`
/// invocation whose kind the link stage computes (see
/// `link_stage_print_requested`): the printed text is the
/// answer, and the invocation produces no artifacts, so
/// `place_outputs` is false and its consumed output
/// options stay unconsumed. And a link invocation that
/// asks for the linker's own messages (see
/// `linker_messages_requested`): the wrapped linker output
/// in the real compiler's stderr is the answer, and the
/// link's own artifacts are real outputs the caller
/// records, so `place_outputs` is true and the argument
/// parse's consumed output placement -- the `-o` file or
/// the `--out-dir`, and the `--emit` list -- is re-applied
/// to the real run verbatim, the way the guest spelled it.
///
/// The closure is the invocation's designated `--extern`
/// closure widened with the recorded builds a member names
/// only through a `-l` option or a `#[link]` attribute (a
/// bundled staticlib above all): no `--extern` binds those,
/// but a member's real build searches for them, and the
/// scratch directory stands first on its search path, ahead
/// of the placeholder files standing in the recipe's own
/// directories. Every member is rebuilt replaying its
/// producing invocation's forwarded arguments and
/// environment, as the `-Zls` inspection replays its root's:
/// a member's own `-l` options are part of what the printed
/// answer reports.
#[allow(clippy::too_many_arguments)]
fn link_stage_run(
    registry: &ToolRegistry,
    request: &sparagmos_interp::ToolRunRequest,
    cwd: &std::path::Path,
    input_abs: &std::path::Path,
    edition: &Option<String>,
    crate_name: &Option<String>,
    sysroot: &Option<String>,
    forward: &[String],
    aux: &[String],
    aux_pins: &[(std::path::PathBuf, SourceTree)],
    top_level: &[(String, usize)],
    out_dir: &Option<String>,
    out_file: &Option<String>,
    emits: &[(String, Option<String>)],
    place_outputs: bool,
) -> Result<sparagmos_interp::ToolRunOutcome, String> {
    let failure = |text: String| sparagmos_interp::ToolRunOutcome {
        exit_code: 1,
        stdout: Vec::new(),
        stderr: text.into_bytes(),
    };
    let build_sysroot = match sysroot {
        Some(dir) => absolutize(cwd, dir).display().to_string(),
        None => std::env::var("SPARAGMOS_SYSROOT")
            .unwrap_or_else(|_| env!("SPARAGMOS_BUILD_SYSROOT").to_string()),
    };
    let scratch =
        std::env::temp_dir().join(format!("sparagmos-link-stage-inspect-{}", std::process::id()));
    if std::fs::create_dir_all(&scratch).is_err() {
        return Ok(failure(format!(
            "cannot create link-stage inspection scratch directory {}\n",
            scratch.display()
        )));
    }
    register_process_scratch(&scratch);
    let default_edition = edition.as_deref().unwrap_or("2015");

    // The registry's entries in record order: a recipe
    // builds a crate before naming it as an input, so record
    // order is dependency order -- the order the closure
    // rebuilds in.
    let entries = registry.all();

    // One closure member: the registry output path it stands
    // under, the `--aux` spec its rebuild is described by
    // (`None` while the member was gathered by name only and
    // its spec is still to be written), and the recorded
    // artifact itself.
    type Member = (std::path::PathBuf, Option<String>, ToolArtifact);
    let mut members: Vec<Member> = Vec::new();
    // Add the designated `--extern` closure of `specs` (a
    // bound list in `bind_artifact_with_deps` shape) to the
    // member set: a designated spec's path is its pinned
    // source, and the recorded entry standing at that source
    // is the member.
    let add_designated = |members: &mut Vec<Member>,
                          specs: &[String],
                          pins: &[(std::path::PathBuf, SourceTree)],
                          top: &[(String, usize)]|
     -> Result<(), String> {
        let (designated, _binds) = registry.designated_aux_specs(specs, pins, top);
        for spec_text in &designated {
            let rest = spec_text.split_once('=').map(|(_, r)| r).unwrap_or("");
            let pinned = rest.split(';').next().unwrap_or("");
            let pinned_path = std::path::Path::new(pinned);
            if members.iter().any(|(_, _, art)| {
                art.source.as_path() == pinned_path
                    || registry.effective_source(art).as_path() == pinned_path
            }) {
                continue;
            }
            let found = entries.iter().find(|(_, art)| {
                art.source.as_path() == pinned_path
                    || registry.effective_source(art).as_path() == pinned_path
            });
            match found {
                Some((path, art)) => {
                    members.push((path.clone(), Some(spec_text.clone()), cloned_artifact(art)));
                }
                None => {
                    return Err(format!(
                        "link-stage inspection: the recorded dependency at {pinned} is not in the registry\n"
                    ));
                }
            }
        }
        Ok(())
    };
    if let Err(text) = add_designated(&mut members, aux, aux_pins, top_level) {
        return Ok(failure(text));
    }
    // Widen the closure, member by member: a member's own
    // designated closure (a member gathered by name brings
    // its recorded bindings with it), and the recorded
    // builds a member names only through a `-l` option or a
    // `#[link]` attribute. The candidate files are the ones
    // a native library search names in the member's build
    // directory.
    let mut cursor = 0;
    while cursor < members.len() {
        let art = cloned_artifact(&members[cursor].2);
        // The member's recorded roots, as in
        // `ls_inspection_run`: the entries no other entry's
        // build recorded as a dependency.
        let mut is_dependency = vec![false; art.aux_specs.len()];
        for (j, spec) in art.aux_specs.iter().enumerate() {
            let deps: Vec<String> = art
                .aux_pins
                .get(j)
                .and_then(|pin| registry.artifact_for_spec(spec, pin))
                .map(|owner| owner.aux_specs.clone())
                .unwrap_or_default();
            for dep in &deps {
                if let Some(k) = art.aux_specs.iter().position(|x| x == dep) {
                    if k != j {
                        is_dependency[k] = true;
                    }
                }
            }
        }
        let roots: Vec<(String, usize)> = art
            .aux_specs
            .iter()
            .enumerate()
            .filter(|(i, _)| !is_dependency[*i])
            .map(|(i, spec)| (spec.split('=').next().unwrap_or("").to_string(), i))
            .collect();
        if let Err(text) =
            add_designated(&mut members, &art.aux_specs, &art.aux_pins, &roots)
        {
            return Ok(failure(text));
        }
        for name in unbound_library_names(registry, &art) {
            let candidates = [
                format!("lib{name}.a"),
                format!("{name}.a"),
                format!("lib{name}.so"),
                format!("{name}.so"),
                name.clone(),
            ];
            for cand in &candidates {
                let path = art.build_cwd.join(cand);
                if members.iter().any(|(p, _, _)| *p == path) {
                    continue;
                }
                if let Some((_, dep)) = entries.iter().find(|(p, _)| *p == path) {
                    let dep = cloned_artifact(dep);
                    members.push((path, None, dep));
                }
            }
        }
        cursor += 1;
    }
    // The closure is the dependency closure of the
    // invocation, and a crate is never its own dependency:
    // a recorded build of the very input being compiled is
    // not a member, however it was gathered. The plain case
    // is a recipe compiling one crate twice (the
    // reproducibility recipes): the first build stands in
    // the second invocation's search directories as a
    // candidate, so the bindings gathered above take it
    // up -- but rebuilding it as a closure member would
    // replay the invocation's own recorded arguments (its
    // link flags above all: a fat-LTO build rebuilt as a
    // library under the auxiliary build's prefer-dynamic is
    // refused outright) into a build that is not the
    // invocation's to make, and the refusal would answer
    // for the whole inspection. The member is dropped under
    // either spelling of its root: the recorded source
    // path, or the materialised snapshot that stands for
    // it once the recipe has rewritten the tree.
    members.retain(|(_, _, art)| {
        art.source.as_path() != input_abs
            && registry.effective_source(art).as_path() != input_abs
    });
    // Write the spec of every member gathered by name only,
    // as an inspection root's spec is written (see
    // `ls_inspection_run`): its effective source and recorded
    // attributes, with the dependency designations its own
    // recorded bindings carry for the members of the closure.
    let mut spec_texts: Vec<Option<String>> =
        members.iter().map(|m| m.1.clone()).collect();
    for idx in 0..members.len() {
        if spec_texts[idx].is_some() {
            continue;
        }
        let dep = cloned_artifact(&members[idx].2);
        let mut spec_text = format!(
            "{}={}",
            dep.name,
            registry.effective_source(&dep).display()
        );
        if let Some(edition) = &dep.edition {
            spec_text.push_str(&format!(";edition={edition}"));
        }
        if let Some(crate_type) = &dep.crate_type {
            spec_text.push_str(&format!(";crate-type={crate_type}"));
        }
        if carried_force_unstable(&dep.rustc_args) {
            spec_text.push_str(";force-unstable=yes");
        }
        let mut is_dependency = vec![false; dep.aux_specs.len()];
        for (j, spec) in dep.aux_specs.iter().enumerate() {
            let deps: Vec<String> = dep
                .aux_pins
                .get(j)
                .and_then(|pin| registry.artifact_for_spec(spec, pin))
                .map(|owner| owner.aux_specs.clone())
                .unwrap_or_default();
            for d in &deps {
                if let Some(k) = dep.aux_specs.iter().position(|x| x == d) {
                    if k != j {
                        is_dependency[k] = true;
                    }
                }
            }
        }
        let roots: Vec<(String, usize)> = dep
            .aux_specs
            .iter()
            .enumerate()
            .filter(|(i, _)| !is_dependency[*i])
            .map(|(i, spec)| (spec.split('=').next().unwrap_or("").to_string(), i))
            .collect();
        let (dep_specs, _binds) =
            registry.designated_aux_specs(&dep.aux_specs, &dep.aux_pins, &roots);
        for dep_spec in &dep_specs {
            let dep_rest = dep_spec.split_once('=').map(|(_, r)| r).unwrap_or("");
            let dep_path = dep_rest.split(';').next().unwrap_or("");
            let dep_name = dep_spec.split('=').next().unwrap_or("");
            if members.iter().any(|(_, _, art)| {
                registry.effective_source(art).as_path() == std::path::Path::new(dep_path)
            }) {
                spec_text.push_str(&format!(";need={dep_name}={dep_path}"));
            }
        }
        spec_texts[idx] = Some(spec_text);
    }
    for (member, text) in members.iter_mut().zip(spec_texts) {
        member.1 = text;
    }
    // Rebuild the closure in record order, each member
    // replaying its producing invocation's forwarded
    // arguments (its own `-l` options above all) and
    // environment.
    members.sort_by_key(|(path, _, _)| {
        entries.iter().position(|(p, _)| p == path).unwrap_or(usize::MAX)
    });
    let mut previous: Vec<AuxBuilt> = Vec::new();
    for (_, spec_text, art) in &members {
        let spec_text = spec_text.as_deref().expect("every member's spec is written");
        let mut spec = match parse_aux_spec(spec_text) {
            Ok(spec) => spec,
            Err(reason) => return Ok(failure(format!("{reason}\n"))),
        };
        let mut extra_args: Vec<String> = Vec::new();
        let mut skip_next = false;
        for token in &art.rustc_args {
            if skip_next {
                skip_next = false;
                continue;
            }
            if token == "--crate-type" {
                skip_next = true;
                continue;
            }
            if token.starts_with("--crate-type=") {
                continue;
            }
            extra_args.push(token.clone());
        }
        spec.extra_args = extra_args;
        spec.compile_envs = art
            .compile_envs
            .iter()
            .map(|(name, value)| {
                (
                    String::from_utf8_lossy(name).into_owned(),
                    value
                        .as_ref()
                        .map(|value| String::from_utf8_lossy(value).into_owned()),
                )
            })
            .collect();
        match compile_aux(
            &build_sysroot,
            default_edition,
            &scratch,
            &spec,
            &previous,
            &[],
            &[],
            Mode::Convert,
        ) {
            Ok(built) => previous.push(built),
            Err(reason) => return Ok(failure(format!("{reason}\n"))),
        }
    }
    // The invocation itself, answered by the real compiler:
    // the rebuilt libraries stand first on its search path,
    // its bound names bind the rebuilt artifacts, and every
    // other forwarded argument stands as the guest spelled
    // it. The consumed options the session path re-applies
    // itself (the edition, the crate name, the sysroot) are
    // re-applied here as the compiler's own.
    let (_dep_specs, binds) = registry.designated_aux_specs(aux, aux_pins, top_level);
    let rustc = std::path::Path::new(&build_sysroot).join("bin").join("rustc");
    let mut rargs: Vec<String> = Vec::new();
    rargs.push("-L".to_string());
    rargs.push(format!("dependency={}", scratch.display()));
    rargs.push("-L".to_string());
    rargs.push(format!("native={}", scratch.display()));
    rargs.push(input_abs.display().to_string());
    if let Some(edition) = edition {
        rargs.push("--edition".to_string());
        rargs.push(edition.clone());
    }
    if let Some(name) = crate_name {
        rargs.push("--crate-name".to_string());
        rargs.push(name.clone());
    }
    rargs.push("--sysroot".to_string());
    rargs.push(build_sysroot.clone());
    for (name, source_path) in &binds {
        let built = previous
            .iter()
            .find(|b| b.source.as_deref() == Some(source_path.as_str()));
        if let Some(file) = built.and_then(|b| b.artifact.as_ref()) {
            rargs.push("--extern".to_string());
            rargs.push(format!("{name}={}", file.display()));
        }
    }
    for tok in forward {
        rargs.push(tok.clone());
    }
    if place_outputs {
        // The invocation's output placement, which the
        // argument parse consumed (see `tool_run`): the
        // `-o` file when it named one (a template when the
        // invocation builds several outputs, applied by the
        // compiler itself), else the `--out-dir`, else the
        // working directory the run already stands in. The
        // `--emit` list is re-applied the same way, in the
        // spellings the guest gave.
        match out_file {
            Some(file) => {
                rargs.push("-o".to_string());
                rargs.push(absolutize(cwd, file).display().to_string());
            }
            None => {
                rargs.push("--out-dir".to_string());
                let base = match out_dir {
                    Some(dir) => absolutize(cwd, dir),
                    None => cwd.to_path_buf(),
                };
                rargs.push(base.display().to_string());
            }
        }
        for (kind, path) in emits {
            rargs.push("--emit".to_string());
            rargs.push(match path {
                Some(p) => format!("{kind}={p}"),
                None => kind.clone(),
            });
        }
    }
    // The guest's environment, with the bootstrap condition
    // the auxiliary builds run under (see `compile_aux`): an
    // explicit guest setting or removal of the name stands.
    let mut envs: Vec<(Vec<u8>, Option<Vec<u8>>)> = request.envs.clone();
    if !envs.iter().any(|(key, _)| key == b"RUSTC_BOOTSTRAP") {
        envs.push((b"RUSTC_BOOTSTRAP".to_vec(), Some(b"1".to_vec())));
    }
    let (code, stdout, stderr) = run_tool_subprocess(
        &rustc,
        &rargs,
        cwd,
        request.env_clear,
        &envs,
        TOOL_RUN_TIMEOUT,
        request.stdin.as_deref(),
    )?;
    Ok(sparagmos_interp::ToolRunOutcome {
        exit_code: code,
        stdout,
        stderr,
    })
}

/// Run this driver binary as a subprocess (convert mode for a
/// tool invocation, run mode for an artifact invocation) and
/// collect (exit code, stdout, stderr). The guest command's
/// environment is applied over the inherited one, as a real
/// spawn would apply it.
fn run_convert_subprocess(
    exe: &std::path::Path,
    tail: &[String],
    cwd: &std::path::Path,
    env_clear: bool,
    envs: &[(Vec<u8>, Option<Vec<u8>>)],
    stdin: Option<&[u8]>,
) -> Result<(i32, Vec<u8>, Vec<u8>), String> {
    run_tool_subprocess(exe, tail, cwd, env_clear, envs, TOOL_RUN_TIMEOUT, stdin)
}

/// `run_convert_subprocess` with a caller-chosen cap: a
/// rustdoc run (see `rustdoc_run`) converts and executes the
/// whole rustdoc closure, which the per-conversion cap above
/// was never sized for; its enclosing harness budget (the
/// recipe run's own) is the one that decides.
fn run_tool_subprocess(
    exe: &std::path::Path,
    tail: &[String],
    cwd: &std::path::Path,
    env_clear: bool,
    envs: &[(Vec<u8>, Option<Vec<u8>>)],
    timeout: std::time::Duration,
    stdin: Option<&[u8]>,
) -> Result<(i32, Vec<u8>, Vec<u8>), String> {
    use std::io::Read as _;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(tail)
        .current_dir(cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // The invocation's settled stdin (see
    // `ToolRunRequest::stdin`) is fed to the subprocess on
    // a writer thread and the pipe then closed, so the
    // program reads exactly the bytes the guest fed its
    // child, and their end; with no settled stdin the
    // subprocess inherits this process's, as before.
    if stdin.is_some() {
        cmd.stdin(std::process::Stdio::piped());
    }
    if env_clear {
        cmd.env_clear();
    }
    for (key, value) in envs {
        match value {
            Some(v) => {
                cmd.env(os_string_from_bytes(key), os_string_from_bytes(v));
            }
            None => {
                cmd.env_remove(os_string_from_bytes(key));
            }
        }
    }
    let mut child = cmd.spawn().map_err(|e| {
        format!("tool interception: cannot start the tool subprocess: {e}")
    })?;
    if let Some(bytes) = stdin {
        let mut in_pipe = child.stdin.take().expect("piped stdin");
        let bytes = bytes.to_vec();
        std::thread::spawn(move || {
            use std::io::Write as _;
            let _ = in_pipe.write_all(&bytes);
        });
    }
    let mut out_pipe = child.stdout.take().expect("piped stdout");
    let mut err_pipe = child.stderr.take().expect("piped stderr");
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe.read_to_end(&mut buf);
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err_pipe.read_to_end(&mut buf);
        buf
    });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(
                        "tool interception: the tool subprocess timed out"
                            .to_string(),
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => {
                return Err(format!(
                    "tool interception: waiting on the tool subprocess failed: {e}"
                ));
            }
        }
    };
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok((status.code().unwrap_or(101), stdout, stderr))
}

/// Create a fresh file in the shared temporary directory
/// that no other account can read or predict: the name
/// carries the process id, a per-process sequence, and the
/// wall-clock nanosecond stamp; the open is `create_new`,
/// so an existing namesake is never truncated (the name is
/// retried instead); and the permissions are owner-only
/// from the moment the file exists. For files whose
/// contents are worth keeping from other accounts on a
/// shared host -- the guest environment file is the one
/// here (see `write_guest_env_file`).
/// Set `path`'s permissions to the owner-only `mode`,
/// best-effort. For the directories and files of a
/// materialised source snapshot (see
/// `ToolRegistry::effective_source_of`): the snapshot
/// copies recorded neighbouring files verbatim, so its
/// scratch tree in the shared temporary directory must
/// not be traversable or readable by other accounts.
pub(crate) fn restrict_to_owner(path: &std::path::Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    {
        // The owner-only mode model does not transfer to
        // this host, whose temporary directories are
        // already per-account; there is nothing to tighten.
        let _ = (path, mode);
    }
}

fn create_private_temp_file(tag: &str) -> std::io::Result<(std::path::PathBuf, std::fs::File)> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    for _ in 0..100 {
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "sparagmos-{tag}-{}-{seq}-{nanos:x}",
            std::process::id()
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no free private temporary file name",
    ))
}

/// Write one complete environment assignment (the environment
/// an interpreted program is to run under, as `artifact_run`
/// computed it from the execution request) to a fresh private
/// temporary file (see `create_private_temp_file`), in the
/// length-prefixed binary form `read_guest_env_file` reads:
/// a sequence of key/value records, each two u32-LE-length-
/// prefixed byte strings. The assignment is complete, not a
/// delta: the reader replaces its whole environment with it,
/// so no variable from the conversion's environment can leak
/// into the program's. The file is private because the
/// assignment is this process's whole environment --
/// inherited credentials and tokens included -- and it
/// stands in the shared temporary directory for the run's
/// whole duration. Returns the file's path; the caller
/// removes it once the run is over.
pub(crate) fn write_guest_env_file(env: &[(Vec<u8>, Vec<u8>)]) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write as _;
    let mut buf = Vec::new();
    for (key, value) in env {
        buf.extend_from_slice(&(key.len() as u32).to_le_bytes());
        buf.extend_from_slice(key);
        buf.extend_from_slice(&(value.len() as u32).to_le_bytes());
        buf.extend_from_slice(value);
    }
    let (path, mut file) = create_private_temp_file("artifact-env")?;
    if let Err(e) = file.write_all(&buf) {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

/// Read back a file `write_guest_env_file` wrote.
pub(crate) fn read_guest_env_file(path: &std::path::Path) -> std::io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    let buf = std::fs::read(path)?;
    let mut env = Vec::new();
    let mut at = 0usize;
    let take = |buf: &[u8], at: &mut usize| -> std::io::Result<Vec<u8>> {
        let len = |buf: &[u8], at: &mut usize| -> std::io::Result<usize> {
            let bytes = buf.get(*at..*at + 4).ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidData, "truncated env file")
            })?;
            *at += 4;
            Ok(u32::from_le_bytes(bytes.try_into().unwrap()) as usize)
        };
        let n = len(buf, at)?;
        let bytes = buf.get(*at..*at + n).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "truncated env file")
        })?;
        *at += n;
        Ok(bytes.to_vec())
    };
    while at < buf.len() {
        let key = take(&buf, &mut at)?;
        let value = take(&buf, &mut at)?;
        env.push((key, value));
    }
    Ok(env)
}

/// Write a run's guest arguments to a fresh private
/// temporary file (see `create_private_temp_file`), in the
/// length-prefixed binary form `read_guest_args_file`
/// reads: a sequence of u32-LE-length-prefixed byte
/// strings, one per argument, in invocation order. This is
/// the channel for an argument that is not valid UTF-8: the
/// command line of a conversion subprocess is text in this
/// driver's plumbing, so such an argument cannot travel on
/// it without changing its bytes, while the file carries
/// it unchanged (the guest environment file's standing
/// solution to the same problem). Returns the file's path;
/// the caller removes it once the run is over.
fn write_guest_args_file(args: &[Vec<u8>]) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write as _;
    let mut buf = Vec::new();
    for arg in args {
        buf.extend_from_slice(&(arg.len() as u32).to_le_bytes());
        buf.extend_from_slice(arg);
    }
    let (path, mut file) = create_private_temp_file("guest-args")?;
    if let Err(e) = file.write_all(&buf) {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    Ok(path)
}

/// Read back a file `write_guest_args_file` wrote.
pub(crate) fn read_guest_args_file(path: &std::path::Path) -> std::io::Result<Vec<Vec<u8>>> {
    let buf = std::fs::read(path)?;
    let mut args = Vec::new();
    let mut at = 0usize;
    while at < buf.len() {
        let len_bytes = buf.get(at..at + 4).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "truncated args file")
        })?;
        at += 4;
        let n = u32::from_le_bytes(len_bytes.try_into().unwrap()) as usize;
        let bytes = buf.get(at..at + n).ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "truncated args file")
        })?;
        at += n;
        args.push(bytes.to_vec());
    }
    Ok(args)
}

/// Append a spawn request's guest arguments to a conversion
/// subprocess's command line: as `--guest-arg` values when
/// every argument is valid UTF-8, and otherwise as one
/// `--guest-args-file` naming a file that carries the whole
/// list byte for byte (see `write_guest_args_file`). Returns
/// the arguments file's path when one was written, for the
/// caller to remove once the run is over.
fn push_guest_args(
    tail: &mut Vec<String>,
    args: &[Vec<u8>],
) -> std::io::Result<Option<std::path::PathBuf>> {
    if args.iter().all(|arg| std::str::from_utf8(arg).is_ok()) {
        for arg in args {
            tail.push("--guest-arg".to_string());
            tail.push(String::from_utf8_lossy(arg).into_owned());
        }
        return Ok(None);
    }
    let path = write_guest_args_file(args)?;
    tail.push("--guest-args-file".to_string());
    tail.push(path.display().to_string());
    Ok(Some(path))
}

/// Replace this process's environment with the complete
/// assignment `env`: the run entry point applies the guest
/// environment file with this after the conversion is done,
/// so the interpreted program's environment reads (which the
/// interpreter answers from the host environment) see the
/// environment the program was invoked with, not the one its
/// source was converted under.
pub(crate) fn apply_guest_env(env: &[(Vec<u8>, Vec<u8>)]) {
    for (key, _) in std::env::vars_os() {
        std::env::remove_var(&key);
    }
    for (key, value) in env {
        std::env::set_var(os_string_from_bytes(key), os_string_from_bytes(value));
    }
}

/// The literal `include!` paths a source text names, in
/// order: `include!` followed by a string literal, the
/// only spelling rustc accepts for the path.
fn literal_include_paths(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut paths = Vec::new();
    let mut i = 0;
    while let Some(at) = text[i..].find("include!") {
        let mut j = i + at + "include!".len();
        i = j;
        while j < bytes.len() && (bytes[j] as char).is_whitespace() {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b'(' {
            continue;
        }
        j += 1;
        while j < bytes.len() && (bytes[j] as char).is_whitespace() {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b'"' {
            continue;
        }
        j += 1;
        let mut path = String::new();
        while j < bytes.len() && bytes[j] != b'"' {
            if bytes[j] == b'\\' && j + 1 < bytes.len() {
                j += 1;
            }
            path.push(bytes[j] as char);
            j += 1;
        }
        if j < bytes.len() {
            paths.push(path);
            i = j;
        }
    }
    paths
}

/// Whether the crate rooted at `root` declares a `main`
/// function: the root's own text, or the text of a file
/// the root splices in through a literal `include!`
/// (transitively, each include resolved against the
/// including file's directory). A `mod` file cannot hold
/// the crate's entry point, but an included file is root
/// text by other means, and a root that only includes
/// its `main` still builds a binary under a real rustc --
/// the root-only reading would record such a build as a
/// library, and the artifact could never be run.
fn crate_root_has_main(root: &std::path::Path, root_text: &str) -> bool {
    if root_text.contains("fn main") {
        return true;
    }
    let base = root.parent().unwrap_or(root);
    let mut frontier: Vec<std::path::PathBuf> = literal_include_paths(root_text)
        .iter()
        .map(|rel| base.join(rel))
        .collect();
    let mut seen: sparagmos_mir::FastSet<std::path::PathBuf> =
        frontier.iter().cloned().collect();
    let mut steps = 0;
    while let Some(path) = frontier.pop() {
        steps += 1;
        if steps > 64 {
            break;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if text.contains("fn main") {
            return true;
        }
        let base = path.parent().unwrap_or(&path).to_path_buf();
        for rel in literal_include_paths(&text) {
            let next = base.join(rel);
            if seen.insert(next.clone()) {
                frontier.push(next);
            }
        }
    }
    false
}

/// One file of a dep-info data set dumped by a conversion
/// session (see `--dep-info-dump`): the path as the session
/// recorded it, its length, and its checksum hash in the
/// compiler's display form when the session hashed it.
struct DepInfoDumpFile {
    path: String,
    len: u64,
    hash: Option<String>,
}

/// The dep-info data set of one compilation, as the
/// conversion session dumped it (see
/// `capture_dep_info_dump` in collect.rs).
struct DepInfoDump {
    files: Vec<DepInfoDumpFile>,
    envs: Vec<(String, Option<String>)>,
}

/// Removes a tool invocation's dep-info dump scratch file
/// when the invocation is done (see `tool_run`).
struct DepInfoDumpCleanup(Option<std::path::PathBuf>);

impl Drop for DepInfoDumpCleanup {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Undo the field escaping of the dep-info dump (see
/// `dep_info_dump_escape` in collect.rs).
fn dep_info_dump_unescape(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Read a dep-info dump (see `DepInfoDump`). A dump that
/// does not parse is no dump: the caller falls back to the
/// fabricated write.
fn read_dep_info_dump(path: &std::path::Path) -> Option<DepInfoDump> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut dump = DepInfoDump {
        files: Vec::new(),
        envs: Vec::new(),
    };
    for line in text.lines() {
        let mut fields = line.split('\t');
        match fields.next()? {
            "F" => {
                let file_path = dep_info_dump_unescape(fields.next()?);
                let len: u64 = fields.next()?.parse().ok()?;
                let hash = fields.next()?;
                dump.files.push(DepInfoDumpFile {
                    path: file_path,
                    len,
                    hash: if hash.is_empty() {
                        None
                    } else {
                        Some(hash.to_string())
                    },
                });
            }
            "E" => {
                let name = dep_info_dump_unescape(fields.next()?);
                let value = fields.next().map(dep_info_dump_unescape);
                dump.envs.push((name, value));
            }
            _ => return None,
        }
    }
    Some(dump)
}

/// The spelling the compiler's dep-info writer gives one
/// file: a path the session recorded under the invocation's
/// working directory is spelled from there, as the compiler
/// spells the files it loaded from the invocation's own
/// spellings; any other path keeps the session's spelling.
/// Spaces are escaped, the writer's only filename escaping.
fn dep_info_file_spelling(cwd: &std::path::Path, recorded: &str) -> String {
    let p = std::path::Path::new(recorded);
    let shown = if p.is_absolute() {
        match p.strip_prefix(cwd) {
            Ok(rel) => rel.display().to_string(),
            Err(_) => recorded.to_string(),
        }
    } else {
        recorded.to_string()
    };
    shown.replace(' ', "\\ ")
}

/// Escape one environment dependency name or value the way
/// the compiler's writer does (`escape_dep_env` in
/// rustc_interface::passes).
fn dep_info_env_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\\' => out.push_str("\\\\"),
            _ => out.push(c),
        }
    }
    out
}

/// Render the dep-info file of one invocation from its
/// session's data set, byte for byte the way the compiler's
/// own writer renders it (`write_deps_to_file` in
/// rustc_interface::passes): one rule per output file -- the
/// outputs in the compiler's output-type order under the
/// spellings the invocation's own construction gives them,
/// the dep-info file itself among them unless
/// `-Zdep-info-omit-d-target` -- then a phony rule per
/// dependency, then the environment dependencies sorted on
/// their escaped forms, then a checksum line per hashed
/// file.
fn render_dep_info(
    outputs: &ToolOutputs,
    emits: &[(String, Option<String>)],
    omit_d_target: bool,
    dump: &DepInfoDump,
    cwd: &std::path::Path,
) -> String {
    // The plan's text files in their kinds: the plan built
    // them kind by kind in this order over the request.
    let mut text_kinds: Vec<&str> = Vec::new();
    for kind in ["llvm-ir", "llvm-bc", "asm", "obj"] {
        for (k, _) in emits {
            if k == kind {
                text_kinds.push(kind);
            }
        }
    }
    let mut targets: Vec<String> = Vec::new();
    let mut text_targets = |wanted: &str, targets: &mut Vec<String>| {
        for (idx, kind) in text_kinds.iter().enumerate() {
            if *kind == wanted {
                targets.push(outputs.text_spelled[idx].clone());
            }
        }
    };
    text_targets("asm", &mut targets);
    text_targets("llvm-bc", &mut targets);
    if !omit_d_target {
        if let Some(d) = &outputs.dep_info_spelled {
            targets.push(d.clone());
        }
    }
    targets.extend(outputs.link_spelled.iter().cloned());
    text_targets("llvm-ir", &mut targets);
    if let Some(m) = &outputs.metadata_spelled {
        targets.push(m.clone());
    }
    if let Some(m) = &outputs.mir_spelled {
        targets.push(m.clone());
    }
    text_targets("obj", &mut targets);

    let deps: Vec<String> = dump
        .files
        .iter()
        .map(|f| dep_info_file_spelling(cwd, &f.path))
        .collect();
    let mut out = String::new();
    for target in &targets {
        out.push_str(target);
        out.push_str(": ");
        out.push_str(&deps.join(" "));
        out.push_str("\n\n");
    }
    for dep in &deps {
        out.push_str(dep);
        out.push_str(":\n");
    }
    if !dump.envs.is_empty() {
        let mut envs: Vec<(String, Option<String>)> = dump
            .envs
            .iter()
            .map(|(k, v)| {
                (
                    dep_info_env_escape(k),
                    v.as_ref().map(|v| dep_info_env_escape(v)),
                )
            })
            .collect();
        envs.sort_unstable();
        out.push('\n');
        for (name, value) in &envs {
            out.push_str("# env-dep:");
            out.push_str(name);
            if let Some(value) = value {
                out.push('=');
                out.push_str(value);
            }
            out.push('\n');
        }
    }
    for (file, dep) in dump.files.iter().zip(&deps) {
        if let Some(hash) = &file.hash {
            out.push_str(&format!("# checksum:{hash} file_len:{} {dep}\n", file.len));
        }
    }
    out
}

/// Write the dep-info file of one served invocation. When
/// the conversion session dumped the compilation's dep-info
/// data set (see `--dep-info-dump`), the file is rendered
/// from it (see `render_dep_info`): the content the real
/// compiler writes for the invocation. Without a dump (a
/// session that never reached expansion, as a print run's),
/// the fabricated write stands (see `write_dep_info_emit`).
#[allow(clippy::too_many_arguments)]
fn write_dep_info_served(
    p: &std::path::Path,
    outputs: &ToolOutputs,
    emits: &[(String, Option<String>)],
    dump_path: Option<&std::path::Path>,
    omit_d_target: bool,
    cwd: &std::path::Path,
    crate_name: &str,
    input_abs: &std::path::Path,
    aux: &[String],
    primary: Option<&std::path::Path>,
) -> Result<(), std::io::Error> {
    if let Some(dump_path) = dump_path {
        if let Some(dump) = read_dep_info_dump(dump_path) {
            return std::fs::write(
                p,
                render_dep_info(outputs, emits, omit_d_target, &dump, cwd),
            );
        }
    }
    write_dep_info_emit(p, crate_name, input_abs, aux, primary)
}

/// Write one `dep-info` emit's file: the Makefile-shaped
/// dependency text naming the invocation's primary output
/// (or the crate name, when the invocation recorded none)
/// and the sources it read -- the input and the aux sources
/// it bound. The fabricated write: `write_dep_info_served`
/// renders the file from the session's data set whenever
/// the session dumped one, and this stands only for a
/// session that never reached expansion (a print run's),
/// whose dep-info names no more than this.
/// Write one invocation's dep-info file at its planned
/// path. The write is attempted exactly where the plan
/// names it -- no parent directory is created for it: the
/// real compiler writes the dep-info file ahead of the
/// output directory it later creates for its primary
/// outputs, so a directory chain that does not stand is
/// the invocation's failure (see `dep_info_write_failure`
/// at the call sites), not a directory to make.
fn write_dep_info_emit(
    p: &std::path::Path,
    crate_name: &str,
    input_abs: &std::path::Path,
    aux: &[String],
    primary: Option<&std::path::Path>,
) -> Result<(), std::io::Error> {
    let mut deps = vec![input_abs.to_path_buf()];
    for spec in aux {
        if let Some((_, src)) = spec.split_once('=') {
            let src = src.split(';').next().unwrap_or(src);
            deps.push(std::path::PathBuf::from(src));
        }
    }
    let target = primary
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| crate_name.to_string());
    let mut text = format!(
        "{}: {}",
        target,
        deps.iter()
            .map(|d| d.display().to_string())
            .collect::<Vec<_>>()
            .join(" ")
    );
    for d in &deps {
        text += &format!("\n{}:", d.display());
    }
    text.push('\n');
    std::fs::write(p, text)
}

/// Whether two absolute paths name the same file, compared
/// on their components with `.` components disregarded
/// (the spellings the interception absolutizes can differ
/// in those alone).
fn same_output_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    use std::path::Component;
    let comps = |p: &std::path::Path| {
        p.components()
            .filter(|c| !matches!(c, Component::CurDir))
            .map(|c| c.as_os_str().to_owned())
            .collect::<Vec<std::ffi::OsString>>()
    };
    comps(a) == comps(b)
}

/// The failure outcome of one compiler error line, in the
/// shape the real compiler's own abort takes.
fn compiler_error_outcome(line: String) -> sparagmos_interp::ToolRunOutcome {
    sparagmos_interp::ToolRunOutcome {
        exit_code: 1,
        stdout: Vec::new(),
        stderr: format!("{line}\n\nerror: aborting due to 1 previous error\n\n").into_bytes(),
    }
}

/// The real compiler's output-filename judgements, applied
/// to one invocation's planned outputs: an output standing
/// on the input file is refused ("the input file ... would
/// be overwritten by the generated executable"), and an
/// output standing on an existing directory is refused
/// ("the generated executable ... conflicts with the
/// existing directory ..."). Every output kind is judged
/// -- link outputs and the metadata, dep-info, MIR and
/// text emits alike, each verified against the reference
/// compiler -- in plan order; the first refusal is the
/// invocation's failure. The diagnostics name the input
/// and the output by the spellings the invocation itself
/// used, as the compiler's do.
fn output_filename_failure(
    input_spelled: &str,
    input_abs: &std::path::Path,
    outputs: &ToolOutputs,
) -> Option<sparagmos_interp::ToolRunOutcome> {
    let mut planned: Vec<(&std::path::Path, &str)> = Vec::new();
    planned.extend(
        outputs
            .link
            .iter()
            .map(|p| p.as_path())
            .zip(outputs.link_spelled.iter().map(|s| s.as_str())),
    );
    if let (Some(p), Some(s)) = (&outputs.metadata, &outputs.metadata_spelled) {
        planned.push((p.as_path(), s.as_str()));
    }
    if let (Some(p), Some(s)) = (&outputs.dep_info, &outputs.dep_info_spelled) {
        planned.push((p.as_path(), s.as_str()));
    }
    if let (Some(p), Some(s)) = (&outputs.mir, &outputs.mir_spelled) {
        planned.push((p.as_path(), s.as_str()));
    }
    planned.extend(
        outputs
            .text
            .iter()
            .map(|p| p.as_path())
            .zip(outputs.text_spelled.iter().map(|s| s.as_str())),
    );
    for (path, spelled) in planned {
        if same_output_path(path, input_abs) {
            return Some(compiler_error_outcome(format!(
                "error: the input file \"{input_spelled}\" would be overwritten by the generated executable"
            )));
        }
        if std::fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false) {
            return Some(compiler_error_outcome(format!(
                "error: the generated executable for the input file \"{input_spelled}\" conflicts with the existing directory \"{spelled}\""
            )));
        }
    }
    None
}

/// The failure an output write the host refuses makes of
/// the invocation: the real compiler names the file it
/// could not write, by its spelled name, and aborts.
fn output_write_failure(spelled: &str, err: &std::io::Error) -> sparagmos_interp::ToolRunOutcome {
    compiler_error_outcome(format!("error: failed to write file {spelled}: {err}"))
}

/// The failure a dep-info write the host refuses makes of
/// the invocation, in the real compiler's own words for
/// that file.
fn dep_info_write_failure(
    spelled: &str,
    err: &std::io::Error,
) -> sparagmos_interp::ToolRunOutcome {
    compiler_error_outcome(format!(
        "error: error writing dependencies to `{spelled}`: {err}"
    ))
}

/// The interface file an sdylib build writes beside its
/// library: `lib` + the library file's stem + `.rs`, the
/// prefix left off when the stem already carries it --
/// the name the real compiler gives it for `-o` and
/// `--out-dir` spellings alike (verified against the
/// reference compiler: `-o output` writes `liboutput.rs`,
/// `-o foo.so` writes `libfoo.rs`, an `--out-dir` build's
/// `lib<crate>.so` stands beside `lib<crate>.rs`).
fn sdylib_interface_path(link_output: &std::path::Path) -> std::path::PathBuf {
    let stem = link_output
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = if stem.starts_with("lib") {
        format!("{stem}.rs")
    } else {
        format!("lib{stem}.rs")
    };
    match link_output.parent() {
        Some(parent) => parent.join(name),
        None => std::path::PathBuf::from(name),
    }
}

/// `tool_run` (see `tool_run_inner` for the invocation
/// itself), with the registry's file identities refreshed
/// around a successful invocation: the invocation's own tool
/// machinery may land a produced file on a path an earlier
/// invocation recorded under a placeholder's identity (a
/// split build's link step is the known shape), and the
/// record must follow the file the run's own work left
/// standing (see `ToolRegistry::refresh_identities`).
pub(crate) fn tool_run(
    request: &sparagmos_interp::ToolRunRequest,
    registry: &ToolRegistry,
    exe: &std::path::Path,
    allow_dep_info_verdict: bool,
) -> Result<sparagmos_interp::ToolRunOutcome, String> {
    let snapshot = registry.identity_snapshot();
    let outcome = tool_run_inner(request, registry, exe, allow_dep_info_verdict);
    if let Ok(outcome) = &outcome {
        if outcome.exit_code == 0 {
            registry.refresh_identities(&snapshot);
        }
    }
    outcome
}

/// Answer one intercepted tool invocation (a run-make recipe's
/// compiler call) with the driver's own conversion machinery:
/// the invocation is re-run as this binary in convert mode over
/// the guest's input, and the fabricated process outcome is the
/// conversion's verdict -- exit 0 only when the target crate
/// converted with nothing skipped, with the compiler's
/// diagnostics as the child's stderr. Artifacts a real
/// compiler would have produced are recorded in the registry
/// (and created as placeholders, with real text for dep-info
/// and MIR output) so later invocations can name them through
/// `--extern`, which then binds the original source through
/// `--aux`.
///
/// One invocation class is not judged by conversion: when the
/// emit set is dep-info alone, the real compiler answers at
/// its dep-info phase boundary -- success iff the crate
/// parses, expands and resolves, however its type checking
/// would fare -- so a failed conversion verdict for such an
/// invocation is re-taken at that boundary (see the verdict
/// fallback below). Callers asking for the conversion verdict
/// itself (the cargo shim's verdict channel) pass
/// `allow_dep_info_verdict = false` and never take it.
fn tool_run_inner(
    request: &sparagmos_interp::ToolRunRequest,
    registry: &ToolRegistry,
    exe: &std::path::Path,
    allow_dep_info_verdict: bool,
) -> Result<sparagmos_interp::ToolRunOutcome, String> {
    let cwd: std::path::PathBuf = match &request.cwd {
        Some(dir) => std::path::PathBuf::from(os_string_from_bytes(dir)),
        None => std::env::current_dir()
            .map_err(|e| format!("tool interception: no working directory: {e}"))?,
    };
    // A guest-spelled directory is relative to this
    // process's own working directory (the parent the
    // child would have inherited it from); make it stand
    // on its own, so the paths resolved against it -- the
    // recorded build directory among them -- keep their
    // meaning wherever they are read back.
    let cwd = if cwd.is_absolute() {
        cwd
    } else {
        std::env::current_dir()
            .map_err(|e| format!("tool interception: no working directory: {e}"))?
            .join(cwd)
    };
    let args: Vec<String> = request
        .args
        .iter()
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();

    // Translate the guest's rustc arguments.
    let mut input: Option<String> = None;
    let mut edition: Option<String> = None;
    // The invocation's own `--sysroot`, when it names one:
    // the recipe chose the sysroot this compilation is to
    // resolve against (a staged sysroot, a symlink farm, or
    // a path that must not resolve at all). It is not a
    // forwarded rustc argument -- the conversion subprocess
    // is itself a rustc invocation, and the driver's own
    // `--sysroot` (which it always adds) plus a forwarded
    // second one is exactly the duplicate rustc rejects
    // ("Option 'sysroot' given more than once"). It travels
    // to the subprocess as the driver's `--sysroot` option
    // instead, so the compilation resolves against the
    // sysroot the recipe named, as under real rustc.
    let mut sysroot: Option<String> = None;
    let mut crate_name: Option<String> = None;
    let mut crate_types: Vec<String> = Vec::new();
    let mut test_crate = false;
    let mut forward: Vec<String> = Vec::new();
    let mut aux: Vec<String> = Vec::new();
    // The dependency version each `aux` entry binds, in
    // the same order (see `ToolArtifact::aux_pins`): the
    // specs are resolved through these pins, so a build
    // -- and the artifact it records -- keeps the
    // dependency builds it actually named.
    let mut aux_pins: Vec<(std::path::PathBuf, SourceTree)> = Vec::new();
    // The list positions this invocation itself bound
    // (its explicit `--extern` arguments and the
    // `extern crate` scan below), with the names it
    // bound them under: the input's own binding
    // designations, handed to the conversion as
    // `--aux-bind` (see `designated_aux_specs`).
    let mut top_level: Vec<(String, usize)> = Vec::new();
    let mut emits: Vec<(String, Option<String>)> = Vec::new();
    let mut out_file: Option<String> = None;
    let mut out_dir: Option<String> = None;
    let mut informational = false;
    let mut positional_only = false;
    let mut extra_filename: Option<String> = None;
    // The crate names this invocation binds through an
    // explicit `--extern`, whether the path resolved to a
    // registered artifact or was forwarded: the `extern
    // crate` scan below must not add a second binding for a
    // name the invocation itself bound. Under rustc the
    // explicit `--extern` IS the binding for its name; a
    // scan-added binding for the same name would shadow a
    // forwarded path the session must judge on its own (a
    // nonexistent or non-crate file among them).
    let mut explicit_extern_names: sparagmos_mir::FastSet<String> =
        sparagmos_mir::FastSet::default();
    // The names the invocation bound through a valued
    // `--extern name=path` (as opposed to a pathless
    // `--extern name`): a valued binding is the name's
    // binding, and a pathless spelling of the same name
    // adds nothing (see the pathless resolution after the
    // parse).
    let mut valued_extern_names: sparagmos_mir::FastSet<String> =
        sparagmos_mir::FastSet::default();
    // The names the invocation bound through a pathless
    // `--extern name`, in spelling order: resolved against
    // the registry after the parse (see below), the way the
    // compiler's locator resolves them against the `-L`
    // directories.
    let mut pathless_externs: Vec<String> = Vec::new();
    // The `-L` directories the invocation carries, in
    // spelling order, absolutized: the search path of the
    // pathless resolution.
    let mut search_dirs: Vec<std::path::PathBuf> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].clone();
        i += 1;
        if positional_only {
            if input.is_none() {
                input = Some(arg);
            } else {
                forward.push(arg);
            }
            continue;
        }
        if arg == "--" {
            positional_only = true;
            continue;
        }
        // Split a `--flag=value` spelling; short flags keep their
        // value attached (`-Copt-level=2` is one token already).
        let (flag, inline): (&str, Option<String>) = if arg.starts_with("--") {
            match arg.split_once('=') {
                Some((f, v)) => (f, Some(v.to_string())),
                None => (arg.as_str(), None),
            }
        } else {
            (arg.as_str(), None)
        };
        let mut take_value = |inline: Option<String>, i: &mut usize| -> Option<String> {
            match inline {
                Some(v) => Some(v),
                None => {
                    let v = args.get(*i).cloned();
                    if v.is_some() {
                        *i += 1;
                    }
                    v
                }
            }
        };
        match flag {
            "--test" => {
                test_crate = true;
                forward.push(arg.clone());
            }
            "--edition" => edition = take_value(inline, &mut i),
            "--sysroot" => sysroot = take_value(inline, &mut i),
            "--crate-name" => crate_name = take_value(inline, &mut i),
            "--crate-type" => {
                if let Some(v) = take_value(inline, &mut i) {
                    // One flag's value is a comma list in
                    // rustc's grammar (`--crate-type
                    // rlib,dylib,staticlib` builds three
                    // artifacts); the forwarded spelling keeps
                    // the list as written.
                    for ty in v.split(',') {
                        crate_types.push(ty.to_string());
                    }
                    forward.push(format!("--crate-type={v}"));
                }
            }
            "--emit" => {
                if let Some(v) = take_value(inline, &mut i) {
                    for part in v.split(',') {
                        let (kind, path) = match part.split_once('=') {
                            Some((k, p)) => (k.to_string(), Some(p.to_string())),
                            None => (part.to_string(), None),
                        };
                        emits.push((kind, path));
                    }
                }
            }
            "-o" => out_file = take_value(inline, &mut i),
            "--out-dir" => out_dir = take_value(inline, &mut i),
            "--extern" => {
                if let Some(v) = take_value(inline, &mut i) {
                    let (name, path) = match v.split_once('=') {
                        Some((n, p)) => (n.to_string(), Some(p.to_string())),
                        None => (v.clone(), None),
                    };
                    explicit_extern_names.insert(name.clone());
                    match &path {
                        Some(_) => {
                            valued_extern_names.insert(name.clone());
                        }
                        None => pathless_externs.push(name.clone()),
                    }
                    let bound = path.as_ref().and_then(|p| {
                        let abs = absolutize(&cwd, p);
                        registry.get(&abs).map(|art| (name.clone(), art))
                    });
                    match bound {
                        Some((name, art)) => {
                            bind_artifact_with_deps(
                                registry,
                                &name,
                                &art,
                                &mut aux,
                                &mut aux_pins,
                            );
                            if let Some(idx) = aux
                                .iter()
                                .position(|s| s == &aux_spec_for(&name, &art))
                            {
                                top_level.push((name.clone(), idx));
                            }
                        }
                        None => {
                            // A real file (a sysroot or prebuilt
                            // rlib) or a name the session must
                            // resolve itself: forward verbatim.
                            forward.push("--extern".to_string());
                            forward.push(v);
                        }
                    }
                }
            }
            "--print" => {
                informational = true;
                forward.push("--print".to_string());
                if let Some(v) = take_value(inline, &mut i) {
                    forward.push(v);
                }
            }
            "--version" | "-V" | "--explain" | "--help" | "-h" => {
                informational = true;
                forward.push(arg.clone());
            }
            "-C" => {
                forward.push(flag.to_string());
                if let Some(v) = take_value(inline, &mut i) {
                    // The output-name suffix is the one codegen
                    // option the artifact recording below must
                    // honour: it is part of the file name a
                    // real rustc gives the artifact.
                    if let Some(suffix) = v.strip_prefix("extra-filename=") {
                        extra_filename = Some(suffix.to_string());
                    }
                    // `-C help` and `-C passes=list` are
                    // informational spellings: the compiler
                    // answers them from its own tables and
                    // compiles nothing.
                    if v == "help" || v == "passes=list" {
                        informational = true;
                    }
                    forward.push(v);
                }
            }
            "--cfg" | "--check-cfg" | "-Z" | "-L" | "--target"
            | "--error-format" | "--cap-lints" | "--remap-path-prefix"
            | "--color" | "--diagnostic-width" | "-A" | "-W" | "-D" | "-F" => {
                forward.push(flag.to_string());
                if let Some(v) = take_value(inline, &mut i) {
                    // `-Z help` / `-W help`: informational
                    // spellings, as `-C help` above.
                    if (flag == "-Z" || flag == "-W") && v == "help" {
                        informational = true;
                    }
                    if flag == "-L" {
                        // The directory a pathless `--extern`
                        // searches (see the resolution after
                        // the parse): the value may carry a
                        // kind prefix (`dependency=`, `native=`,
                        // and their kin).
                        let dir = match v.split_once('=') {
                            Some((kind, d)) if matches!(
                                kind,
                                "dependency" | "native" | "crate" | "all" | "framework"
                            ) => d,
                            _ => v.as_str(),
                        };
                        search_dirs.push(absolutize(&cwd, dir));
                    }
                    forward.push(v);
                }
            }
            _ if arg.starts_with("-C") && arg.len() > 2 => {
                // A glued codegen option (the spelling
                // run-make-support emits, `-Cextra-filename=2`):
                // forward as-is, but note the output-name
                // suffix for the artifact recording below.
                if let Some(suffix) = arg[2..].strip_prefix("extra-filename=") {
                    extra_filename = Some(suffix.to_string());
                }
                if arg == "-Chelp" {
                    informational = true;
                }
                forward.push(arg.clone());
            }
            _ if arg == "-Zhelp" || arg == "-Whelp" => {
                // The glued informational spellings of the
                // `-Z` / `-W` option families.
                informational = true;
                forward.push(arg.clone());
            }
            _ if flag.starts_with('-') && flag.len() > 1 => {
                // Any other flag spelling (single-token forms
                // like `-g`, `--pretty=expanded`): forward as-is.
                forward.push(arg.clone());
            }
            _ => {
                if input.is_none() {
                    input = Some(arg);
                } else {
                    forward.push(arg);
                }
            }
        }
    }

    // An invocation whose input is `-` reads its source
    // from its standard input: the bytes the process model
    // settled for the invocation (see
    // `ToolRunRequest::stdin`; empty when it settled none)
    // stand in a file in the invocation's own directory
    // named for the crate name the real compiler gives a
    // stdin source, so every stage below proceeds exactly
    // as for a file input of that name -- the crate name,
    // the output names, the module resolution rooted at the
    // directory and the recorded source all follow from it,
    // as they do under the real compiler.
    let stdin_source: Option<String> =
        if input.as_deref() == Some("-") {
            let bytes = request.stdin.as_deref().unwrap_or(&[]);
            let path = cwd.join("rust_out.rs");
            let _ = std::fs::write(&path, bytes);
            register_process_scratch(&path);
            input = Some(path.display().to_string());
            Some(String::from_utf8_lossy(bytes).into_owned())
        } else {
            None
        };

    // A bare invocation (no arguments at all) is the help
    // invocation: the real compiler prints its help text and
    // exits successfully, exactly as for `--help` -- so ask
    // the session for the help text explicitly.
    if args.is_empty() {
        informational = true;
        forward.push("--help".to_string());
    }

    // The input's absolute path and text, computed once here:
    // the binding resolution below (and every branch after
    // it) reads them, and the branches that answer without a
    // full conversion -- the informational family above all --
    // need the bindings exactly as the main path does.
    let input_abs: Option<std::path::PathBuf> =
        input.as_ref().map(|inp| absolutize(&cwd, inp));
    let source_text: String = match &stdin_source {
        Some(text) => text.clone(),
        None => input_abs
            .as_ref()
            .map(|p| std::fs::read_to_string(p).unwrap_or_default())
            .unwrap_or_default(),
    };

    // Pathless `--extern <name>` bindings resolve against
    // the registry, the way the compiler's locator resolves
    // them against the `-L` directories: a recorded artifact
    // standing where the locator would look is bound as the
    // artifact it is, and the forwarded locator spelling is
    // dropped -- left in place, it hands the session's own
    // locator a zero-length placeholder file to mmap. A
    // name the invocation also bound with a value keeps that
    // binding (the valued form wins, as under rustc), and a
    // name no recorded artifact matches keeps its forwarded
    // spelling for the session to resolve (a sysroot crate).
    let prefer_dynamic = carried_prefer_dynamic(&args);
    for name in pathless_externs.clone() {
        if valued_extern_names.contains(&name) {
            continue;
        }
        let Some(art) =
            registry.artifact_for_pathless(&name, &search_dirs, prefer_dynamic)
        else {
            continue;
        };
        if let Some(pos) = forward
            .windows(2)
            .position(|w| w[0] == "--extern" && w[1] == name)
        {
            forward.drain(pos..pos + 2);
        }
        bind_artifact_with_deps(registry, &name, &art, &mut aux, &mut aux_pins);
        if let Some(idx) = aux
            .iter()
            .position(|spec| *spec == aux_spec_for(&name, &art))
        {
            top_level.push((name.clone(), idx));
        }
    }

    // Registered artifacts the input declares through
    // `extern crate` items bind too (the driver's session
    // binding counts them as declarations, as for `--aux`).
    // A name the invocation bound through an explicit
    // `--extern` is not scanned for: the explicit binding is
    // the name's binding, as under rustc, and a scan-added
    // second binding would shadow a forwarded path the
    // session must judge on its own (a nonexistent or
    // non-crate file among them). This runs before every
    // branch below: an informational invocation whose print
    // kind is answered only after resolution (`--print
    // link-args`, `--print native-static-libs`) needs the
    // bindings no less than a full conversion does, and
    // without them its session resolves the names against
    // the `-L` directories and finds the placeholder files.
    if input.is_some() {
        // Group the candidates by name first: when several
        // distinct builds stand under one declared name, the
        // invocation's own search directories are what
        // disambiguates them under the real compiler -- its
        // loader only searches those directories. If exactly
        // one candidate stands in one of them, it alone
        // binds; otherwise every candidate binds as before
        // and the compilation itself refuses the ambiguity
        // (E0464), as a native invocation handed them all
        // does.
        let mut by_name: Vec<(String, Vec<(std::path::PathBuf, ToolArtifact)>)> =
            Vec::new();
        for (location, art) in registry.all() {
            if explicit_extern_names.contains(&art.name) {
                continue;
            }
            if !declares_extern_crate(&source_text, &art.name) {
                continue;
            }
            match by_name.iter_mut().find(|(name, _)| *name == art.name) {
                Some((_, group)) => group.push((location, art)),
                None => by_name.push((art.name.clone(), vec![(location, art)])),
            }
        }
        for (name, mut group) in by_name {
            if group.len() > 1 {
                let covered: Vec<(std::path::PathBuf, ToolArtifact)> = group
                    .iter()
                    .filter(|(location, _)| {
                        location.parent().map_or(false, |parent| {
                            search_dirs.iter().any(|dir| dir.as_path() == parent)
                        })
                    })
                    .map(|(location, art)| (location.clone(), cloned_artifact(art)))
                    .collect();
                if covered.len() == 1 {
                    group = covered;
                }
            }
            for (_, art) in &group {
                bind_artifact_with_deps(registry, &name, art, &mut aux, &mut aux_pins);
                if let Some(idx) = aux
                    .iter()
                    .position(|spec| *spec == aux_spec_for(&name, art))
                {
                    top_level.push((name.clone(), idx));
                }
            }
        }
    }

    // An inspection invocation (`-Zls`) whose input is one
    // of this run's own recorded artifacts: the file at the
    // input path is the build's zero-length placeholder, and
    // handing it to the session leaves the compiler trying
    // to mmap an empty file. The inspection is served on a
    // real rebuild of the recorded crate (see
    // `ls_inspection_run`). The recorded file identity must
    // still stand at the path: a recipe that replaced the
    // placeholder with real bytes (a copied-in crate file)
    // gets the ordinary path, where the session judges the
    // real file itself.
    let ls_requested = forward.iter().enumerate().any(|(idx, tok)| {
        tok.starts_with("-Zls")
            || (tok == "-Z"
                && forward
                    .get(idx + 1)
                    .map_or(false, |next| next.starts_with("ls")))
    });
    if ls_requested {
        if let Some(abs) = &input_abs {
            if let Some(art) = registry.get(abs) {
                let standing = match (art.file_id, file_identity(abs)) {
                    (Some(recorded), Some(current)) => recorded == current,
                    _ => true,
                };
                if standing {
                    return ls_inspection_run(registry, exe, &art, &sysroot, &forward);
                }
            }
        }
    }

    // A link-stage `--print` over a source input the
    // registry does not know is a build before it is a
    // print (see the branch below the outputs plan): the
    // informational path does not take it, so the ordinary
    // path below serves it with the real-compiler run and
    // records what the build produces.
    let defer_link_stage_print = input.is_some()
        && link_stage_print_requested(&forward)
        && input_abs
            .as_ref()
            .is_some_and(|abs| registry.get(abs).is_none());
    if informational && !defer_link_stage_print {
        // A `--print` kind the conversion session cannot
        // answer (its text is computed only at the real
        // compiler's link stage) is served by a real-compiler
        // run over a rebuilt dependency closure, when the
        // invocation names a source input (see
        // `link_stage_run`). An input standing in the
        // registry is a recorded artifact's placeholder file,
        // which no real compiler can read; those keep the
        // session path below, as do invocations without an
        // input.
        if input.is_some() && link_stage_print_requested(&forward) {
            if let Some(abs) = &input_abs {
                if registry.get(abs).is_none() {
                    return link_stage_run(
                        registry,
                        request,
                        &cwd,
                        abs,
                        &edition,
                        &crate_name,
                        &sysroot,
                        &forward,
                        &aux,
                        &aux_pins,
                        &top_level,
                        &None,
                        &None,
                        &[],
                        false,
                    );
                }
            }
        }
        // `--print` / `--version` / `--explain` / the help
        // family: the convert session answers these itself
        // (the compiler skips conversion and reports
        // success); the printed text is the child's stdout.
        // An invocation without an input runs over an empty
        // scratch crate.
        let input = match input {
            Some(path) => path,
            None => {
                let scratch = std::env::temp_dir().join(format!(
                    "sparagmos-tool-informational-{}.rs",
                    std::process::id()
                ));
                register_process_scratch(&scratch);
                if !scratch.exists() {
                    // A minimal valid crate: an informational
                    // question the compiler does not answer
                    // early still converts the scratch, and an
                    // empty file is not a valid binary crate.
                    let _ = std::fs::write(&scratch, "fn main() {}\n");
                }
                scratch.display().to_string()
            }
        };
        let mut tail = vec![input];
        if let Some(sysroot) = &sysroot {
            tail.push("--sysroot".to_string());
            tail.push(absolutize(&cwd, sysroot).display().to_string());
        }
        let (bound_specs, aux_binds) =
            registry.designated_aux_specs(&aux, &aux_pins, &top_level);
        for spec in &bound_specs {
            tail.push("--aux".to_string());
            tail.push(spec.clone());
        }
        for (name, path) in &aux_binds {
            tail.push("--aux-bind".to_string());
            tail.push(format!("{name}={path}"));
        }
        for tok in &forward {
            tail.push("--rustc-arg".to_string());
            tail.push(tok.clone());
        }
        let (code, _stdout, stderr) =
            run_convert_subprocess(exe, &tail, &cwd, request.env_clear, &request.envs, None)?;
        let text = child_stream(&stderr);
        return Ok(if code == 0 {
            sparagmos_interp::ToolRunOutcome {
                exit_code: 0,
                stdout: text,
                stderr: Vec::new(),
            }
        } else {
            sparagmos_interp::ToolRunOutcome {
                exit_code: code,
                stdout: Vec::new(),
                stderr: text,
            }
        });
    }

    let Some(input) = input else {
        // No input file: the real compiler still answers the
        // invocation from its option parsing alone -- an
        // unrecognized option is an error in its own right,
        // and a fully valid option set fails with `no input
        // filename given`. The convert session's parser is
        // the compiler's own, so consult it over an empty
        // scratch crate: a session failure is the invocation's
        // own failure (the unrecognized-option error above
        // all), and a session success means every option was
        // accepted, leaving only the missing input to report
        // -- in the compiler's own words, as its stderr.
        let scratch = std::env::temp_dir().join(format!(
            "sparagmos-tool-no-input-{}.rs",
            std::process::id()
        ));
        register_process_scratch(&scratch);
        if !scratch.exists() {
            // A minimal valid crate, so the session's verdict
            // turns on the invocation's options alone (an
            // empty file fails as a binary crate for want of
            // a `main`, which is the scratch's defect, not
            // the invocation's).
            let _ = std::fs::write(&scratch, "fn main() {}\n");
        }
        let mut tail = vec![scratch.display().to_string()];
        if let Some(sysroot) = &sysroot {
            tail.push("--sysroot".to_string());
            tail.push(absolutize(&cwd, sysroot).display().to_string());
        }
        let (bound_specs, aux_binds) =
            registry.designated_aux_specs(&aux, &aux_pins, &top_level);
        for spec in &bound_specs {
            tail.push("--aux".to_string());
            tail.push(spec.clone());
        }
        for (name, path) in &aux_binds {
            tail.push("--aux-bind".to_string());
            tail.push(format!("{name}={path}"));
        }
        for tok in &forward {
            tail.push("--rustc-arg".to_string());
            tail.push(tok.clone());
        }
        let (code, _stdout, stderr) =
            run_convert_subprocess(exe, &tail, &cwd, request.env_clear, &request.envs, None)?;
        if code != 0 {
            return Ok(sparagmos_interp::ToolRunOutcome {
                exit_code: if code == 101 { 101 } else { 1 },
                stdout: Vec::new(),
                stderr: child_stream(&stderr),
            });
        }
        return Ok(sparagmos_interp::ToolRunOutcome {
            exit_code: 1,
            stdout: Vec::new(),
            stderr: b"error: no input filename given\n\nerror: aborting due to 1 previous error\n\n"
                .to_vec(),
        });
    };
    let input_abs = input_abs.expect("an input stands on the main path");
    let edition = edition.unwrap_or_else(|| "2015".to_string());
    // The crate's name: the invocation's `--crate-name`,
    // else the source's own `#![crate_name]` declaration
    // (the name the compiler itself gives the crate, and
    // the one the recipe looks its artifacts up by), else
    // the file stem.
    let mut name_from_stem = false;
    let crate_name = crate_name
        .or_else(|| declared_crate_name(&source_text))
        .unwrap_or_else(|| {
            name_from_stem = true;
            input_abs
                .file_stem()
                .map(|s| s.to_string_lossy().replace('-', "_"))
                .unwrap_or_else(|| "crate".to_string())
        });
    // The base a binary output is named from: the input
    // file's stem verbatim (hyphens kept) when the crate
    // name came from that stem, else the crate name as
    // spelled (see `artifact_filename`).
    let bin_base = if name_from_stem {
        input_abs
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| crate_name.clone())
    } else {
        crate_name.clone()
    };
    // The source tree this build converts, snapshotted
    // into every artifact it records: the recipe may
    // rewrite or delete the sources once the build returns,
    // and the artifact must still denote the program this
    // invocation produced.
    let source_tree = snapshot_source_tree(&input_abs);

    // The `extern crate` scan binding this input's declared
    // artifacts ran before the branches above (see the
    // resolution after the argument parse): `aux` and
    // `top_level` already carry its bindings.

    let out_base = match &out_dir {
        Some(dir) => absolutize(&cwd, dir),
        None => cwd.clone(),
    };
    // The crate types the invocation builds: its own
    // `--crate-type` flags, else the source's `#![crate_type]`
    // declarations (one artifact per declared type, as rustc
    // builds), else the default (a test crate or a root with
    // `main` builds a binary, anything else a library).
    let types: Vec<String> = if crate_types.is_empty() {
        let declared = declared_crate_types(&source_text);
        if test_crate {
            vec!["bin".to_string()]
        } else if !declared.is_empty() {
            declared
        } else if crate_root_has_main(&input_abs, &source_text) {
            vec!["bin".to_string()]
        } else {
            vec!["rlib".to_string()]
        }
    } else {
        crate_types.clone()
    };
    // The output-name suffix `-C extra-filename` gives every
    // artifact of the build ("" when the invocation set
    // none: `-C metadata` alone does not suffix the name).
    let extra_suffix = extra_filename.as_deref().unwrap_or("");
    // Whether the invocation produces its crate-type outputs
    // at all: an `--emit` list replaces the default emit
    // set, and only a `link` emit among it (or no `--emit`
    // at all) writes them -- `--emit metadata` alone writes
    // no rlib beside the rmeta.
    let link_output =
        emits.is_empty() || emits.iter().any(|(k, _)| k == "link");
    // The invocation's output files, named as a real rustc
    // names them (see `tool_outputs`). Decided before the
    // run: a MIR emit is served by the same subprocess
    // through the driver's `--dump`, which takes the path
    // as an argument.
    // The output base as the invocation spelled it: the
    // real compiler's output diagnostics name an output by
    // its spelled construction (see `tool_outputs`).
    let out_base_spelled = match &out_dir {
        Some(dir) => std::path::PathBuf::from(dir),
        None => std::path::PathBuf::new(),
    };
    let outputs = tool_outputs(
        &cwd,
        &out_base,
        &out_base_spelled,
        &crate_name,
        &bin_base,
        extra_suffix,
        &types,
        link_output,
        &out_file,
        &emits,
    );
    let mir_dump: Option<std::path::PathBuf> = outputs.mir.clone();
    // When the invocation writes a dep-info file, the
    // conversion session is asked for the dep-info data set
    // of the compilation (`--dep-info-dump`, see
    // `capture_dep_info_dump` in collect.rs): the file list,
    // the environment dependencies and the checksum hashes
    // are facts of that session, and the dep-info write below
    // renders the file from them (see
    // `write_dep_info_served`). The dump is this invocation's
    // own scratch file, removed when the invocation is done.
    let dep_info_dump: Option<std::path::PathBuf> = outputs.dep_info.as_ref().map(|_| {
        static DUMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = DUMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "sparagmos-dep-info-dump-{}-{seq}",
            std::process::id()
        ))
    });
    let _dep_info_dump_cleanup = DepInfoDumpCleanup(dep_info_dump.clone());
    let dep_info_omit_d_target = forward.iter().any(|t| {
        t == "-Zdep-info-omit-d-target" || t.starts_with("-Zdep-info-omit-d-target=")
    });

    // Record one output a real-compiler link-stage run
    // placed (see `link_stage_run` with outputs placed):
    // the file is the real run's own, recorded with the
    // invocation's build identity, so a later invocation
    // can bind it as an `--extern` input and the fallback
    // can run it, exactly as a conversion-served build is
    // recorded.
    let record_link_output = |path: &std::path::Path,
                  crate_type: Option<String>,
                  record_args: &[String]| {
        registry.record(
            path.to_path_buf(),
            ToolArtifact {
                name: crate_name.clone(),
                source: input_abs.clone(),
                source_tree: source_tree.clone(),
                build_cwd: cwd.clone(),
                edition: Some(edition.clone()),
                crate_type,
                compile_env_clear: request.env_clear,
                compile_envs: request.envs.clone(),
                aux_specs: aux.clone(),
                aux_pins: aux_pins.clone(),
                rustc_args: record_args.to_vec(),
                emit_kinds: emits
                    .iter()
                    .map(|(kind, _)| kind.clone())
                    .collect(),
                file_id: file_identity(path),
            },
        );
    };
    // A link-stage `--print` over a source input (deferred
    // past the informational branch above): the print is
    // computed from the link the real compiler performs,
    // and performing it produces the invocation's outputs
    // where the invocation spells them. The print run in
    // the informational branch placed nothing, because a
    // build that never runs leaves the recipe nothing to
    // run next; the same real-compiler run therefore
    // serves the invocation here, with its outputs placed,
    // and the outputs are recorded like the
    // linker-messages branch's below.
    if link_stage_print_requested(&forward) {
        if registry.get(&input_abs).is_none() {
            let outcome = link_stage_run(
                registry,
                request,
                &cwd,
                &input_abs,
                &Some(edition.clone()),
                &Some(crate_name.clone()),
                &sysroot,
                &forward,
                &aux,
                &aux_pins,
                &top_level,
                &out_dir,
                &out_file,
                &emits,
                true,
            )?;
            if outcome.exit_code == 0 {
                // The recorded identity is the build's, not
                // the print's: the print request is a report
                // on the build, and an artifact run replaying
                // it would take the print path again instead
                // of converting the program.
                let mut build_args: Vec<String> = Vec::new();
                let mut toks = forward.iter();
                while let Some(tok) = toks.next() {
                    if tok == "--print" {
                        match toks.next() {
                            Some(kind)
                                if kind == "link-args"
                                    || kind == "native-static-libs" => {}
                            Some(kind) => {
                                build_args.push(tok.clone());
                                build_args.push(kind.clone());
                            }
                            None => build_args.push(tok.clone()),
                        }
                    } else {
                        build_args.push(tok.clone());
                    }
                }
                for (path, ty) in outputs.link.iter().zip(types.iter()) {
                    if path.exists() {
                        record_link_output(path, Some(ty.clone()), &build_args);
                    }
                }
                if let Some(p) = &outputs.metadata {
                    if p.exists() {
                        record_link_output(p, Some(types[0].clone()), &build_args);
                    }
                }
            }
            return Ok(outcome);
        }
    }

    // A link invocation that asks the compiler to surface
    // the linker's own output as diagnostics
    // (`-Wlinker-messages`; see `linker_messages_requested`)
    // is served by a real-compiler run over a rebuilt
    // dependency closure (see `link_stage_run`): the
    // messages are computed only at the real link stage,
    // which the conversion session never reaches, so the
    // session's fabricated outcome would answer with an
    // empty stderr for an invocation whose observable
    // contract is exactly that text (run-make's linker
    // helpers assert on it). The outcome is the real
    // compiler's own, verbatim. On its success the link's
    // artifacts stand where the invocation named them --
    // real files the real compiler wrote, not the
    // placeholders a session success creates -- and the
    // ones that stand are recorded the way a session
    // success records them, so later invocations bind this
    // build as they bind any other. An input standing in
    // the registry is a recorded artifact's placeholder
    // file, which no real compiler can read; those keep
    // the session path below.
    if link_output && linker_messages_requested(&forward) {
        if registry.get(&input_abs).is_none() {
            let outcome = link_stage_run(
                registry,
                request,
                &cwd,
                &input_abs,
                &Some(edition.clone()),
                &Some(crate_name.clone()),
                &sysroot,
                &forward,
                &aux,
                &aux_pins,
                &top_level,
                &out_dir,
                &out_file,
                &emits,
                true,
            )?;
            if outcome.exit_code == 0 {
                for (path, ty) in outputs.link.iter().zip(types.iter()) {
                    if path.exists() {
                        record_link_output(path, Some(ty.clone()), &forward);
                    }
                }
                if let Some(p) = &outputs.metadata {
                    if p.exists() {
                        record_link_output(p, Some(types[0].clone()), &forward);
                    }
                }
            }
            return Ok(outcome);
        }
    }

    let mut tail = vec![
        input_abs.display().to_string(),
        "--edition".to_string(),
        edition.clone(),
    ];
    if let Some(sysroot) = &sysroot {
        tail.push("--sysroot".to_string());
        tail.push(absolutize(&cwd, sysroot).display().to_string());
    }
    let (bound_specs, aux_binds) =
        registry.designated_aux_specs(&aux, &aux_pins, &top_level);
    for spec in &bound_specs {
        tail.push("--aux".to_string());
        tail.push(spec.clone());
    }
    for (name, path) in &aux_binds {
        tail.push("--aux-bind".to_string());
        tail.push(format!("{name}={path}"));
    }
    for tok in &forward {
        tail.push("--rustc-arg".to_string());
        tail.push(tok.clone());
    }
    if let Some(dump) = &mir_dump {
        tail.push("--dump".to_string());
        tail.push(dump.display().to_string());
    }
    // Whether the invocation's emit set is dep-info alone:
    // such an invocation is judged at the real compiler's
    // dep-info phase boundary, not by conversion (see the
    // verdict fallback at the failure return below).
    let dep_info_only = !emits.is_empty()
        && emits.iter().all(|(kind, _)| kind == "dep-info");

    // A `-Zunpretty` invocation is a print run: the real
    // compiler prints and stops, so it produces no link,
    // metadata, MIR or text output at all. The dep-info
    // file is the one exception -- it is written ahead of
    // the print phase for every mode except `normal`,
    // whose print runs right after parsing, before the
    // dep-info write (each verified against the reference
    // compiler: `--emit dep-info -Zunpretty=mir` writes
    // the file, `-Zunpretty=normal` does not, and no mode
    // writes a library or binary).
    let unpretty_mode = unpretty_first_mode(&forward);
    let unpretty_writes_dep_info =
        unpretty_mode.as_deref().map_or(true, |m| m != "normal");

    if let Some(dump) = &dep_info_dump {
        tail.push("--dep-info-dump".to_string());
        tail.push(dump.display().to_string());
    }
    let (code, stdout, stderr) =
        run_convert_subprocess(exe, &tail, &cwd, request.env_clear, &request.envs, None)?;

    // The verdict: exit 0 only when the target crate converted
    // with nothing skipped. The report's target-crate line is
    // the authority (a plain exit 0 also covers informational
    // invocations and demand-driven partial conversions).
    let report = String::from_utf8_lossy(&stdout);
    let skipped = report.lines().find_map(|line| {
        let at = line.find("target-crate converted:")?;
        let rest = &line[at..];
        let at = rest.find("skipped:")?;
        rest[at + "skipped:".len()..]
            .trim()
            .split_whitespace()
            .next()?
            .parse::<usize>()
            .ok()
    });
    let child_stderr = child_stream(&stderr);
    if code != 0 || skipped != Some(0) {
        // The dep-info verdict fallback (see the doc comment
        // above): conversion subsumes resolution -- a crate
        // that fails parsing, expansion or resolution cannot
        // convert -- so when the crate resolves cleanly, the
        // conversion failure lies in a phase dep-info skips
        // and the invocation succeeds the way the real
        // compiler's does. The dep-info file is its only
        // artifact (the real compiler produces no primary
        // output for it, and none is recorded), and the
        // verdict run's stderr -- the diagnostics through
        // resolution -- is what the guest sees.
        if allow_dep_info_verdict && dep_info_only {
            let mut verdict_tail = tail.clone();
            verdict_tail.push("--dep-info-verdict".to_string());
            if let Ok((verdict_code, _, verdict_stderr)) = run_convert_subprocess(
                exe,
                &verdict_tail,
                &cwd,
                request.env_clear,
                &request.envs,
                None,
            ) {
                if verdict_code == 0 {
                    // The dep-info file is the invocation's
                    // only artifact, and it stands under the
                    // same output judgements as any success:
                    // a filename the real compiler refuses,
                    // and a write the host refuses, fail the
                    // invocation here too, in the compiler's
                    // own words.
                    if let Some(failure) =
                        output_filename_failure(&input, &input_abs, &outputs)
                    {
                        return Ok(failure);
                    }
                    if unpretty_writes_dep_info {
                        if let Some(p) = &outputs.dep_info {
                            if let Err(e) = write_dep_info_served(
                                p,
                                &outputs,
                                &emits,
                                dep_info_dump.as_deref(),
                                dep_info_omit_d_target,
                                &cwd,
                                &crate_name,
                                &input_abs,
                                &aux,
                                None,
                            ) {
                                return Ok(dep_info_write_failure(
                                    outputs
                                        .dep_info_spelled
                                        .as_deref()
                                        .unwrap_or_default(),
                                    &e,
                                ));
                            }
                        }
                    }
                    return Ok(sparagmos_interp::ToolRunOutcome {
                        exit_code: 0,
                        stdout: Vec::new(),
                        stderr: child_stream(&verdict_stderr),
                    });
                }
            }
        }
        return Ok(sparagmos_interp::ToolRunOutcome {
            exit_code: if code == 101 { 101 } else { 1 },
            stdout: Vec::new(),
            stderr: child_stderr,
        });
    }

    // Success: create the artifacts a real compiler would
    // have produced, so later invocations and the recipe's
    // own file checks find them, and record them in the
    // registry. The files and their names are the output
    // plan computed before the run (see `tool_outputs`):
    // every link output and the metadata emit are recorded,
    // the rest are created as files only.
    //
    // The output side is judged the way the real compiler
    // judges it, in its order. The output filenames first
    // (see `output_filename_failure`). Then the dep-info
    // file: the compiler writes it ahead of the output
    // directory it creates for its primary outputs, so a
    // directory chain that does not stand is the failure
    // its dep-info write reports. Then the remaining
    // files, with the output directory itself created for
    // them (the compiler creates it, a chain included) but
    // no parent of an explicitly named output created (the
    // compiler creates none: an `-o` into a directory that
    // does not stand fails). A write the host refuses is
    // the invocation's failure, in the compiler's words,
    // and a failed invocation records nothing.
    if unpretty_mode.is_some() {
        // The print run's only possible artifact is its
        // dep-info (see the judgement at the parse above):
        // write it under the same judgements as any
        // success, and nothing else -- no output files, no
        // registry records.
        if unpretty_writes_dep_info {
            if let Some(failure) =
                output_filename_failure(&input, &input_abs, &outputs)
            {
                return Ok(failure);
            }
            if let Some(p) = &outputs.dep_info {
                if let Err(e) = write_dep_info_served(
                    p,
                    &outputs,
                    &emits,
                    dep_info_dump.as_deref(),
                    dep_info_omit_d_target,
                    &cwd,
                    &crate_name,
                    &input_abs,
                    &aux,
                    outputs.link.first().map(|p| p.as_path()),
                ) {
                    return Ok(dep_info_write_failure(
                        outputs.dep_info_spelled.as_deref().unwrap_or_default(),
                        &e,
                    ));
                }
            }
        }
        return Ok(sparagmos_interp::ToolRunOutcome {
            exit_code: 0,
            stdout: Vec::new(),
            stderr: child_stderr,
        });
    }
    if let Some(failure) = output_filename_failure(&input, &input_abs, &outputs) {
        return Ok(failure);
    }
    // The artifacts the writes below create are zero-length
    // placeholders: their bytes are never what a later step
    // consumes -- an execution is served from the registry
    // record, and a later binding rebuilds the recorded
    // source -- with one exception. A recipe may read an
    // artifact's bytes as data, above all an object
    // inspection (the `object` crate over a produced library,
    // binary or object emit), and a placeholder is not a
    // parseable object at all, so every such inspection
    // stops at the parse where the real compiler's artifact
    // would have been judged on its true contents. An
    // invocation whose products are of the kinds such an
    // inspection reads -- a link product other than an rlib
    // or a proc-macro (the two kinds whose bytes only the
    // registry serves), or an object/text emit -- is
    // therefore also served by a real-compiler run over its
    // rebuilt dependency closure (see `link_stage_run`),
    // whose real files take the placeholders' place in the
    // writes below. The conversion outcome above stays the
    // invocation's verdict: the real run's streams and exit
    // code are discarded, and where the real run fails the
    // placeholders stand exactly as they would have without
    // it. The planned outputs are removed first, so a file
    // standing at a planned path afterwards is the real
    // run's own, never an earlier build's; the dep-info
    // write below still overwrites any dep-info the real
    // run produced, as the dep-info the interception serves
    // is its own.
    let materialized = {
        let inspected_kind = link_output
            && types.iter().any(|ty| {
                matches!(
                    ty.as_str(),
                    "bin" | "cdylib" | "dylib" | "sdylib" | "staticlib"
                )
            });
        let inspected_emit = !outputs.text.is_empty();
        if (inspected_kind || inspected_emit) && registry.get(&input_abs).is_none() {
            for path in outputs
                .link
                .iter()
                .chain(outputs.metadata.iter())
                .chain(outputs.text.iter())
            {
                let _ = std::fs::remove_file(path);
            }
            for (path, ty) in outputs.link.iter().zip(types.iter()) {
                if ty == "sdylib" {
                    let _ = std::fs::remove_file(sdylib_interface_path(path));
                }
            }
            // The real run re-applies the crate name itself,
            // in its underscored spelling: left to name an
            // emit from that, the compiler writes it under
            // the crate name where the plan names it from
            // the output stem (see `tool_outputs_plan`), and
            // a stray crate-named file would stand beside
            // the planned one. Each emit the guest spelled
            // without a path is therefore given the path the
            // plan computed for it, consumed in the plan's
            // own order over the text outputs.
            let placed_emits: Vec<(String, Option<String>)> = {
                let mut text_iter = outputs.text.iter();
                let mut planned: std::collections::HashMap<
                    usize,
                    &std::path::PathBuf,
                > = std::collections::HashMap::new();
                for kind in ["llvm-ir", "llvm-bc", "asm", "obj"] {
                    for (idx, (k, _)) in emits.iter().enumerate() {
                        if k == kind {
                            if let Some(p) = text_iter.next() {
                                planned.insert(idx, p);
                            }
                        }
                    }
                }
                emits
                    .iter()
                    .enumerate()
                    .map(|(idx, (kind, path))| {
                        let placed = if path.is_some() {
                            path.clone()
                        } else if let Some(p) = planned.get(&idx) {
                            Some(p.display().to_string())
                        } else {
                            match kind.as_str() {
                                "mir" => outputs
                                    .mir
                                    .as_ref()
                                    .map(|p| p.display().to_string()),
                                "metadata" => outputs
                                    .metadata
                                    .as_ref()
                                    .map(|p| p.display().to_string()),
                                "dep-info" => outputs
                                    .dep_info
                                    .as_ref()
                                    .map(|p| p.display().to_string()),
                                _ => None,
                            }
                        };
                        (kind.clone(), placed)
                    })
                    .collect()
            };
            match link_stage_run(
                registry,
                request,
                &cwd,
                &input_abs,
                &Some(edition.clone()),
                &Some(crate_name.clone()),
                &sysroot,
                &forward,
                &aux,
                &aux_pins,
                &top_level,
                &out_dir,
                &out_file,
                &placed_emits,
                true,
            ) {
                Ok(outcome) => outcome.exit_code == 0,
                Err(_) => false,
            }
        } else {
            false
        }
    };
    if let Some(p) = &outputs.dep_info {
        if let Err(e) = write_dep_info_served(
            p,
            &outputs,
            &emits,
            dep_info_dump.as_deref(),
            dep_info_omit_d_target,
            &cwd,
            &crate_name,
            &input_abs,
            &aux,
            outputs.link.first().map(|p| p.as_path()),
        ) {
            return Ok(dep_info_write_failure(
                outputs.dep_info_spelled.as_deref().unwrap_or_default(),
                &e,
            ));
        }
    }
    let _ = std::fs::create_dir_all(&out_base);
    let mut write_failure: Option<sparagmos_interp::ToolRunOutcome> = None;
    let mut write_file = |path: &std::path::Path, spelled: &str, executable: bool| {
        if write_failure.is_some() {
            return;
        }
        if materialized && path.exists() {
            // The real-compiler run above produced this
            // file: its bytes stand, not a placeholder (a
            // binary it produced is executable already, as
            // the compiler leaves it).
            return;
        }
        if let Err(e) = std::fs::write(path, b"") {
            write_failure = Some(output_write_failure(spelled, &e));
            return;
        }
        if executable {
            // A real compiler's binary output is executable:
            // the recipe's spawn of it (and its own executable
            // checks) must find it so.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
            }
        }
    };
    for ((path, ty), spelled) in outputs
        .link
        .iter()
        .zip(types.iter())
        .zip(outputs.link_spelled.iter())
    {
        if ty == "sdylib" {
            // An sdylib build writes its interface file
            // beside the library, ahead of it: the write
            // the real compiler's own failure for a
            // directory that does not stand names.
            let interface = sdylib_interface_path(path);
            let interface_spelled =
                sdylib_interface_path(std::path::Path::new(spelled.as_str()));
            write_file(&interface, &interface_spelled.display().to_string(), false);
        }
        write_file(path, spelled, ty == "bin");
    }
    if let (Some(p), Some(spelled)) = (&outputs.metadata, &outputs.metadata_spelled) {
        write_file(p, spelled, false);
    }
    for (p, spelled) in outputs.text.iter().zip(outputs.text_spelled.iter()) {
        write_file(p, spelled, false);
    }
    if let Some(failure) = write_failure {
        return Ok(failure);
    }

    // Every write stands: record the artifacts.
    // A metadata emit is not a crate type: it is recorded
    // under the build's first type, the type a later
    // `--extern` binding rebuilds the source as when it binds
    // the artifact as an auxiliary crate.
    let mut primary: Option<std::path::PathBuf> = None;
    let mut record = |path: std::path::PathBuf,
                      crate_type: Option<String>,
                      registry: &ToolRegistry,
                      primary: &mut Option<std::path::PathBuf>| {
        if primary.is_none() {
            *primary = Some(path.clone());
        }
        let file_id = file_identity(&path);
        registry.record(
            path,
            ToolArtifact {
                name: crate_name.clone(),
                source: input_abs.clone(),
                source_tree: source_tree.clone(),
                build_cwd: cwd.clone(),
                edition: Some(edition.clone()),
                crate_type,
                compile_env_clear: request.env_clear,
                compile_envs: request.envs.clone(),
                aux_specs: aux.clone(),
                aux_pins: aux_pins.clone(),
                rustc_args: forward.clone(),
                emit_kinds: emits.iter().map(|(kind, _)| kind.clone()).collect(),
                file_id,
            },
        );
    };
    for (path, ty) in outputs.link.iter().zip(types.iter()) {
        record(path.clone(), Some(ty.clone()), registry, &mut primary);
    }
    if let Some(p) = &outputs.metadata {
        // The recorded type is the build's own crate type,
        // not the emit kind: a later `--extern` binding
        // rebuilds the source as an auxiliary crate under
        // this type, and `rmeta` is not a crate type a
        // compiler accepts.
        record(p.clone(), Some(types[0].clone()), registry, &mut primary);
    }

    Ok(sparagmos_interp::ToolRunOutcome {
        exit_code: 0,
        stdout: Vec::new(),
        stderr: child_stderr,
    })
}

/// The environment variable naming the cargo shim's verdict
/// channel: the stage-3 runner sets it to a file path, and
/// every shim invocation appends one line per compilation
/// unit it converts (see `rustc_shim`).
pub(crate) const CARGO_SHIM_VERDICTS_ENV: &str =
    "SPARAGMOS_CARGO_SHIM_VERDICTS";

/// Act as a cargo `RUSTC_WRAPPER`: cargo invokes the wrapper
/// as `<wrapper> <rustc> <args...>` for every compilation
/// unit of a build. Each unit is first converted with this
/// driver's own machinery -- the same conversion `tool_run`
/// performs for an intercepted invocation, over a fresh
/// registry: a shim build's artifacts are the real files the
/// delegation below produces, never registry placeholders a
/// later invocation must resolve -- and the unit's verdict
/// is appended to the side channel the runner named in
/// `SPARAGMOS_CARGO_SHIM_VERDICTS`. The invocation is then
/// delegated to the real rustc with the same arguments, and
/// the wrapper exits with the real compiler's exit code.
/// The two verdicts are kept apart on purpose: the
/// conversion verdict rides the side channel, the build's
/// own verdict is cargo's exit status as the recipe observes
/// it -- the stage-3 cargo proposition reads both (issue
/// #359). Informational invocations (`--print`, `--version`
/// and their kin: cargo's probes, not compilation units)
/// are delegated without a conversion and record no verdict.
pub(crate) fn rustc_shim(args: &[String]) -> i32 {
    let Some((rustc, rest)) = args.split_first() else {
        eprintln!("sparagmos-driver rustc-shim: no rustc program named");
        return 1;
    };
    let informational = rest.iter().any(|a| {
        a == "--print"
            || a.starts_with("--print=")
            || a == "--version"
            || a == "-V"
            || a == "-vV"
            || a == "--explain"
    });
    if !informational {
        record_shim_verdict(rustc, rest);
    }
    // Delegate: the real compiler produces the real
    // artifacts, over this process's own streams.
    match std::process::Command::new(rustc).args(rest).status() {
        Ok(status) => status.code().unwrap_or(101),
        Err(e) => {
            eprintln!(
                "sparagmos-driver rustc-shim: cannot start {rustc}: {e}"
            );
            1
        }
    }
}

/// Perform an sdylib interface build (see the dispatch in
/// `driver_main_inner`): the compiler in a session rebuilds
/// an sdylib dependency's interface file into metadata by
/// re-invoking the compiler binary with
/// `-Zbuild-sdylib-interface`, and in a session that binary
/// is this driver. The build is a plain metadata compile of
/// the interface file, so the real compiler performs it --
/// the same compiler that performs the auxiliary builds --
/// with the invocation's arguments unchanged.
pub(crate) fn sdylib_interface_build(args: &[String]) -> i32 {
    let mut sysroot: Option<String> = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--sysroot" {
            sysroot = iter.next().cloned();
        } else if let Some(dir) = arg.strip_prefix("--sysroot=") {
            sysroot = Some(dir.to_string());
        }
    }
    let sysroot = sysroot
        .or_else(|| std::env::var("SPARAGMOS_SYSROOT").ok())
        .unwrap_or_else(|| env!("SPARAGMOS_BUILD_SYSROOT").to_string());
    let rustc = std::path::Path::new(&sysroot).join("bin").join("rustc");
    // The resolved compiler must not be this driver itself:
    // a sysroot whose rustc is the driver would re-enter
    // this dispatch without end.
    if let (Ok(mine), Ok(theirs)) = (
        std::env::current_exe().and_then(|p| std::fs::canonicalize(p)),
        std::fs::canonicalize(&rustc),
    ) {
        if mine == theirs {
            eprintln!(
                "sparagmos-driver: sdylib interface build: \
                 the sysroot compiler is this driver itself"
            );
            return 1;
        }
    }
    match std::process::Command::new(&rustc).args(args).status() {
        Ok(status) => status.code().unwrap_or(101),
        Err(e) => {
            eprintln!(
                "sparagmos-driver: sdylib interface build: cannot start {}: {e}",
                rustc.display()
            );
            1
        }
    }
}

/// Convert one shim unit and append its verdict line to the
/// side channel: `<verdict>\t<crate name>\t<input>`, where
/// the verdict is `converted` (the unit converted with
/// nothing skipped), `failed` (the conversion ran and did
/// not succeed), or `unsupported` (the machinery could not
/// carry the invocation out). The crate name and input are
/// diagnostic; the runner's judging reads the verdict word.
/// An invocation naming no input file is a probe the
/// informational scan did not recognise, not a compilation
/// unit: it records nothing.
fn record_shim_verdict(rustc: &str, rest: &[String]) {
    let mut crate_name = String::new();
    let mut input = String::new();
    let mut i = 0;
    while i < rest.len() {
        let arg = &rest[i];
        if arg == "--crate-name" {
            if let Some(v) = rest.get(i + 1) {
                crate_name = v.clone();
                i += 1;
            }
        } else if let Some(v) = arg.strip_prefix("--crate-name=") {
            crate_name = v.to_string();
        } else if input.is_empty()
            && arg.ends_with(".rs")
            && !arg.contains('=')
        {
            input = arg.clone();
        }
        i += 1;
    }
    if input.is_empty() {
        // No input file among the arguments: a probe, not a
        // compilation unit (see the doc comment above).
        return;
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let request = sparagmos_interp::ToolRunRequest {
        program: rustc.as_bytes().to_vec(),
        args: rest.iter().map(|a| a.as_bytes().to_vec()).collect(),
        argv0: None,
        envs: Vec::new(),
        env_clear: false,
        cwd: Some(cwd.as_os_str().as_encoded_bytes().to_vec()),
        resolved_program: None,
        output_captured: false,
        stdin: None,
    };
    let registry = ToolRegistry::default();
    let exe = std::env::current_exe().unwrap_or_default();
    let verdict = match tool_run(&request, &registry, &exe, false) {
        Ok(outcome) if outcome.exit_code == 0 => "converted",
        Ok(_) => "failed",
        Err(_) => "unsupported",
    };
    let Some(path) = std::env::var_os(CARGO_SHIM_VERDICTS_ENV) else {
        return;
    };
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(
            format!("{verdict}\t{crate_name}\t{input}\n").as_bytes(),
        );
    }
}

/// Answer one invocation of a program the guest itself
/// produced earlier in this run (a run-make recipe running a
/// binary it just built): the artifact registry knows the
/// path, so the run is this driver binary in run mode over
/// the recorded source, with the `--aux` bindings and the
/// compilation-shaping options the producing invocation
/// carried and the guest's arguments as the program's own.
/// This is the stage-3 harness's reading of "execute the
/// built binary": the program's input/output and exit code
/// are the interpreter's, not a native binary's (see
/// docs/CI.md). Programs the registry does not know, and
/// artifacts that are not binaries, stay unsupported -- as
/// does a recorded program the driver cannot itself run, so
/// the harness keeps sorting those recipes as unsupported
/// rather than failed.
///
/// The run is reconstructed from what the producing
/// invocation carried, not from the file system as it now
/// stands: the source it converts is the recorded path while
/// every file of its tree still holds the build's bytes, and
/// the recorded snapshot once the recipe has rewritten or
/// deleted any of it (see `ToolRegistry::effective_source`),
/// and its `--aux` bindings
/// likewise resolve against the dependency versions its build
/// bound, not the registry's current entries (see
/// `ToolArtifact::aux_pins`); the program's argv[0]
/// is the name the recipe invoked it under, not the source
/// path; and the two environments are kept apart -- the
/// subprocess is spawned under the producing invocation's
/// compilation environment, so compile-time environment
/// reads see the build's values, and the execution request's
/// environment is handed over as a complete assignment the
/// subprocess applies to itself once the conversion is done
/// (see `--guest-env-file`), so the program's own environment
/// reads see the values it was invoked with and nothing from
/// the build leaks into them.
///
/// The two working directories are kept apart the same
/// way: the subprocess is spawned in the producing
/// invocation's working directory (see
/// `ToolArtifact::build_cwd`), so the compilation-shaping
/// arguments it replays -- a forwarded relative `--extern`
/// path, a `-L` directory -- resolve to the files they
/// denoted at build time, and the requested execution
/// directory is handed over as `--guest-cwd`, which the
/// subprocess enters once its conversion is done, so the
/// program itself runs where the recipe invoked it.
///
/// One part of a run does answer to the file system as
/// it now stands: the dynamic libraries the binary's
/// link consumed must still stand where their builds
/// left them, as a native loader requires of the binary
/// it loads (see `ToolRegistry::missing_dynamic_dependency`).
///
/// The lookup path the interpreter's spawn resolution
/// settled on is read against the directory that
/// resolution ran in -- this process's own working
/// directory -- not the execution directory: the
/// resolution already applied the child's directory to a
/// spelled path (and a relative `PATH` entry is relative
/// to the searching process), so standing it on the
/// execution directory would apply the child's directory
/// twice. The guest arguments travel to the subprocess as
/// command-line strings, so an argument that is not valid
/// UTF-8 cannot be carried unchanged and makes the
/// invocation unsupported instead of lossy.
///
/// The subprocess keeps the two stderr channels apart: the
/// recorded program's own stderr travels through the file
/// named by `--guest-stderr-file` and is relayed byte for
/// byte, while the subprocess's stderr carries only the
/// driver's own lines. The channel file is allocated
/// owner-only under an unpredictable name before the
/// subprocess starts (see `create_private_temp_file`), as
/// the environment file is: the program's stderr can carry
/// the recipe's own diagnostics and secrets, so it is no
/// more exposed to other accounts than the environment is.
/// That separation is also what tells a
/// driver failure from the program's own exit: the run
/// subprocess exits 2 both when it cannot run the recorded
/// program and when the program itself exits 2, but only
/// the driver failure reports a `sparagmos-driver` line on
/// its stderr.
/// The environment a program run for a tool request runs
/// under, as a complete assignment: this process's
/// environment (the guest's own, which the interpreter
/// answers its environment reads from) with the request's
/// assignments applied -- or, when the request clears the
/// environment, exactly the request's assignments.
fn request_guest_env(
    request: &sparagmos_interp::ToolRunRequest,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut guest_env: Vec<(Vec<u8>, Vec<u8>)> = if request.env_clear {
        Vec::new()
    } else {
        std::env::vars_os()
            .map(|(k, v)| (k.as_encoded_bytes().to_vec(), v.as_encoded_bytes().to_vec()))
            .collect()
    };
    for (key, value) in &request.envs {
        match value {
            Some(v) => {
                if let Some(slot) = guest_env.iter_mut().find(|(k, _)| k == key) {
                    slot.1 = v.clone();
                } else {
                    guest_env.push((key.clone(), v.clone()));
                }
            }
            None => guest_env.retain(|(k, _)| k != key),
        }
    }
    guest_env
}

/// The tool runner answering the documentation tool's
/// programs for a run that named any (see `rustdoc_run`):
/// the closure carries the run's own tool routing, which
/// the rustdoc subprocess is given as its own configuration.
pub(crate) fn doc_runner(
    tool_programs: &[String],
    rustdoc_programs: &[String],
) -> Option<sparagmos_interp::ToolRunner> {
    if rustdoc_programs.is_empty() {
        return None;
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let tool_programs: Vec<String> = tool_programs.to_vec();
    let rustdoc_programs: Vec<String> = rustdoc_programs.to_vec();
    Some(sparagmos_interp::ToolRunner(std::sync::Arc::new(
        move |request| rustdoc_run(request, &exe, &tool_programs, &rustdoc_programs),
    )))
}

/// The rustdoc artifact tree this run answers rustdoc
/// invocations from (see docs/RUSTDOC-ARTIFACTS.md), located
/// the way the subset runner's stage-4 harness locates it:
/// the `SPARAGMOS_RUSTDOC_ARTIFACTS` environment variable,
/// else the conventional home-directory location. A tree is
/// usable when it carries the two artifacts a guest rustdoc
/// invocation binds. `None` when no usable tree stands.
fn rustdoc_artifacts_dir() -> Option<std::path::PathBuf> {
    let cand = match std::env::var_os("SPARAGMOS_RUSTDOC_ARTIFACTS") {
        Some(dir) => std::path::PathBuf::from(dir),
        None => std::env::home_dir()?.join("rustdoc-artifacts-1.100.0"),
    };
    if cand.join("librustdoc.rlib").is_file()
        && cand.join("librustc_driver.so").is_file()
    {
        Some(cand)
    } else {
        None
    }
}

/// rustdoc's own `main.rs` -- the guest program's entry
/// source -- located the way the stage-4 harness locates
/// it: the `SPARAGMOS_RUSTDOC_MAIN_RS` environment variable,
/// else the source tree this run's harness named through
/// `SOURCE_ROOT` (the recipe environment carries it), else
/// a full source tree in the home directory.
fn rustdoc_main_rs() -> Option<std::path::PathBuf> {
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    if let Some(cand) = std::env::var_os("SPARAGMOS_RUSTDOC_MAIN_RS") {
        paths.push(std::path::PathBuf::from(cand));
    }
    if let Some(root) = std::env::var_os("SOURCE_ROOT") {
        paths.push(
            std::path::PathBuf::from(root)
                .join("src")
                .join("tools")
                .join("rustdoc")
                .join("main.rs"),
        );
    }
    if let Some(home) = std::env::home_dir() {
        paths.push(
            home.join("rust-src-1.100.0")
                .join("src")
                .join("tools")
                .join("rustdoc")
                .join("main.rs"),
        );
    }
    paths.into_iter().find(|p| p.is_file())
}

/// The per-invocation cap on one rustdoc run: converting
/// and executing the rustdoc closure is the heaviest run
/// the interception answers, and the enclosing harness
/// budget (the recipe run's own timeout) is the one that
/// decides a run that would overrun the record -- this cap
/// only keeps a wedged subprocess from outliving the run
/// that spawned it by an unbounded margin.
const RUSTDOC_RUN_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(900);

/// Answer one intercepted rustdoc invocation (a run-make
/// recipe's documentation call) by running the real rustdoc
/// program: the artifact tree's rustdoc, converted and
/// executed by this driver in run mode -- the shape the
/// subset runner's stage-4 harness runs it in -- with the
/// recipe's arguments as the guest's arguments, the
/// recipe's environment as the guest's environment, and
/// the recipe's working directory as the guest's.
///
/// A rustdoc invocation is not a compiler invocation: the
/// conversion machinery that answers the compiler produces
/// no documentation, and the recipes that call rustdoc
/// check the documentation it produced (the files of the
/// doc tree, the doctests it ran, the diagnostics of a bad
/// input), so the only answer the interception can give is
/// rustdoc itself running. The nested run carries this
/// run's own tool routing (the compiler programs and the
/// rustdoc program are forwarded as the subprocess's own
/// `--tool-program` / `--rustdoc-program`), so the
/// compilations rustdoc itself spawns -- doctest builds
/// above all -- are answered by the nested run's
/// interception from its own registry, and the binaries
/// those builds produce run from that registry when
/// rustdoc executes them.
///
/// The subprocess discipline is `artifact_run`'s: the
/// guest's stderr travels through its own private channel
/// file, the guest's environment travels as a complete
/// assignment in a private file the run entry applies after
/// conversion, and an exit code of 2 is disambiguated
/// between the subprocess's own driver failure and the
/// program's own choice by the driver lines on the
/// subprocess's stderr.
pub(crate) fn rustdoc_run(
    request: &sparagmos_interp::ToolRunRequest,
    exe: &std::path::Path,
    tool_programs: &[String],
    rustdoc_programs: &[String],
) -> Result<sparagmos_interp::ToolRunOutcome, String> {
    let Some(artifacts) = rustdoc_artifacts_dir() else {
        return Err(
            "tool interception: rustdoc artifact tree unavailable (no librustdoc.rlib / librustc_driver.so in the configured tree; build it with scripts/build-rustdoc-artifacts.sh)"
                .to_string(),
        );
    };
    let Some(main_rs) = rustdoc_main_rs() else {
        return Err(
            "tool interception: rustdoc main.rs not found (src/tools/rustdoc/main.rs)"
                .to_string(),
        );
    };
    let cwd: std::path::PathBuf = match &request.cwd {
        Some(dir) => std::path::PathBuf::from(os_string_from_bytes(dir)),
        None => std::env::current_dir()
            .map_err(|e| format!("tool interception: no working directory: {e}"))?,
    };
    let cwd = if cwd.is_absolute() {
        cwd
    } else {
        std::env::current_dir()
            .map_err(|e| format!("tool interception: no working directory: {e}"))?
            .join(cwd)
    };
    let program = String::from_utf8_lossy(&request.program).into_owned();
    // The path `current_exe()` answers with in the guest
    // rustdoc's run: the rustdoc program the invocation
    // denotes (the spawn resolution's settled path, as in
    // `artifact_run`), since rustdoc finds its sysroot --
    // and with it the standard library it documents
    // against -- from its own executable's location.
    let exe_path = match &request.resolved_program {
        Some(resolved) => {
            let resolved = std::path::PathBuf::from(os_string_from_bytes(resolved));
            if resolved.is_absolute() {
                resolved
            } else {
                std::env::current_dir()
                    .map_err(|e| {
                        format!("tool interception: no working directory: {e}")
                    })?
                    .join(resolved)
            }
        }
        None => absolutize(&cwd, &program),
    };
    let (stderr_path, stderr_file) =
        create_private_temp_file("rustdoc-stderr").map_err(|e| {
            format!("tool interception: cannot allocate the guest stderr channel: {e}")
        })?;
    drop(stderr_file);
    let guest_env = request_guest_env(request);
    let env_path = write_guest_env_file(&guest_env).map_err(|e| {
        format!("tool interception: cannot record the guest environment: {e}")
    })?;
    let program_name = match &request.argv0 {
        Some(argv0) => String::from_utf8_lossy(argv0).into_owned(),
        None => program.clone(),
    };
    let mut tail = vec![
        "run".to_string(),
        main_rs.display().to_string(),
        "--edition".to_string(),
        "2024".to_string(),
        "--rustc-arg".to_string(),
        "--extern".to_string(),
        "--rustc-arg".to_string(),
        format!("rustdoc={}", artifacts.join("librustdoc.rlib").display()),
        "--rustc-arg".to_string(),
        "--extern".to_string(),
        "--rustc-arg".to_string(),
        format!(
            "rustc_driver={}",
            artifacts.join("librustc_driver.so").display()
        ),
        "--rustc-arg".to_string(),
        "-L".to_string(),
        "--rustc-arg".to_string(),
        format!("dependency={}", artifacts.display()),
    ];
    for prog in tool_programs {
        tail.push("--tool-program".to_string());
        tail.push(prog.clone());
    }
    for prog in rustdoc_programs {
        tail.push("--rustdoc-program".to_string());
        tail.push(prog.clone());
    }
    tail.push("--guest-cwd".to_string());
    tail.push(cwd.display().to_string());
    tail.push("--guest-stderr-file".to_string());
    tail.push(stderr_path.display().to_string());
    tail.push("--guest-env-file".to_string());
    tail.push(env_path.display().to_string());
    tail.push("--guest-program-name".to_string());
    tail.push(program_name);
    tail.push("--guest-exe-path".to_string());
    tail.push(exe_path.display().to_string());
    let args_path = match push_guest_args(&mut tail, &request.args) {
        Ok(path) => path,
        Err(e) => {
            let _ = std::fs::remove_file(&stderr_path);
            let _ = std::fs::remove_file(&env_path);
            return Err(format!(
                "tool interception: running rustdoc: cannot record the guest arguments: {e}"
            ));
        }
    };
    let outcome = run_tool_subprocess(
        exe,
        &tail,
        &cwd,
        false,
        &[],
        RUSTDOC_RUN_TIMEOUT,
        request.stdin.as_deref(),
    );
    let guest_stderr = std::fs::read(&stderr_path).unwrap_or_default();
    let _ = std::fs::remove_file(&stderr_path);
    let _ = std::fs::remove_file(&env_path);
    if let Some(path) = &args_path {
        let _ = std::fs::remove_file(path);
    }
    let (code, stdout, stderr) = outcome?;
    if code == 2 {
        // As in `artifact_run`: exit 2 is both the
        // subprocess's driver-failure code and a code the
        // program itself may exit with; the driver's own
        // stderr channel tells them apart.
        let text = String::from_utf8_lossy(&stderr);
        let reason = text.lines().find_map(|line| {
            line.strip_prefix("sparagmos-driver run: unsupported: ")
                .or_else(|| line.strip_prefix("sparagmos-driver: compilation failed: "))
                .map(|rest| rest.to_string())
        });
        let driver_failed = reason.is_some()
            || text.lines().any(|line| line.starts_with("sparagmos-driver"));
        if driver_failed {
            let reason =
                reason.unwrap_or_else(|| "rustdoc could not be run".to_string());
            return Err(format!(
                "tool interception: running rustdoc: {reason}"
            ));
        }
    }
    Ok(sparagmos_interp::ToolRunOutcome {
        exit_code: code,
        stdout,
        stderr: guest_stderr,
    })
}

/// Whether `path` is the host's own `uname` program: one
/// of the two canonical system locations. A recipe-local
/// file that happens to be named `uname` is not the host's
/// program and keeps the registry's standing answer.
fn is_system_uname(path: &std::path::Path) -> bool {
    path == std::path::Path::new("/usr/bin/uname")
        || path == std::path::Path::new("/bin/uname")
}

/// Answer an invocation of the host's `uname` by running
/// it and relaying its outcome. `uname` is the one program
/// that is neither a named tool nor an artifact this run
/// produced whose answer is a pure host fact -- the kernel
/// and machine names `uname(2)` reports -- of the same kind
/// the run already answers from the host (the filesystem,
/// the environment): run-make-support's platform detection
/// shells out to it, and there is no modelled value the
/// interpreter could fabricate more truthfully than the
/// host's own report. The run is the host's binary at its
/// canonical system path, under the invocation's own
/// environment and working directory, with no standard
/// input; it is read-only and informational, which is
/// what keeps it inside the fallback's contract -- the
/// fallback starts no other real program.
fn uname_run(
    request: &sparagmos_interp::ToolRunRequest,
    path: &std::path::Path,
    cwd: &std::path::Path,
) -> Result<sparagmos_interp::ToolRunOutcome, String> {
    use std::io::Read as _;
    let guest_env = request_guest_env(request);
    let mut cmd = std::process::Command::new(path);
    for arg in &request.args {
        cmd.arg(os_string_from_bytes(arg));
    }
    if let Some(argv0) = &request.argv0 {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            cmd.arg0(os_string_from_bytes(argv0));
        }
        #[cfg(not(unix))]
        {
            let _ = argv0;
        }
    }
    cmd.current_dir(cwd)
        .env_clear()
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (key, value) in &guest_env {
        cmd.env(os_string_from_bytes(key), os_string_from_bytes(value));
    }
    let mut child = cmd.spawn().map_err(|e| {
        format!("tool interception: cannot start `{}`: {e}", path.display())
    })?;
    let mut out_pipe = child.stdout.take().expect("piped stdout");
    let mut err_pipe = child.stderr.take().expect("piped stderr");
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe.read_to_end(&mut buf);
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err_pipe.read_to_end(&mut buf);
        buf
    });
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(
                        "tool interception: `uname` timed out".to_string(),
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) => {
                return Err(format!(
                    "tool interception: waiting on `uname` failed: {e}"
                ));
            }
        }
    };
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok(sparagmos_interp::ToolRunOutcome {
        exit_code: status.code().unwrap_or(101),
        stdout,
        stderr,
    })
}

/// Whether a spawn the registry does not know can be
/// answered by running the program it names for real (see
/// `host_program_run`). Two conditions, both about what
/// the run can vouch for:
///
/// - The program stands as an executable file outside the
///   run's own world: not under the invocation's working
///   directory, not under the directory this process runs
///   the guest from, and not under the directory the
///   guest's own source stands in. A program inside that
///   world is a file of the guest's own tree -- a recipe
///   can place anything there -- and the run never
///   produced it, so the interception does not answer for
///   it however real it looks (the standing decline in
///   `artifact_run`); a program outside it is a program of
///   the host, of the same kind `uname_run` answers for,
///   only general: an inspector or a toolchain the recipe
///   drives over the run's products.
/// - Every argument naming a recorded artifact names one
///   standing with its real bytes. The inspected artifact
///   kinds stand as the real compiler's outputs (see
///   `tool_run`'s materialisation); the rest stand as
///   zero-length placeholders, and a host program judging
///   a placeholder would judge a file the run invented,
///   so the invocation stays unanswered rather than be
///   answered about a fiction.
fn host_program_qualifies(
    request: &sparagmos_interp::ToolRunRequest,
    registry: &ToolRegistry,
    path: &std::path::Path,
    cwd: &std::path::Path,
    world_root: &std::path::Path,
) -> bool {
    let Ok(md) = std::fs::metadata(path) else {
        return false;
    };
    if !md.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if md.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    if path.starts_with(cwd) || path.starts_with(world_root) {
        return false;
    }
    if let Ok(own) = std::env::current_dir() {
        if path.starts_with(&own) {
            return false;
        }
    }
    for arg in &request.args {
        let arg = String::from_utf8_lossy(arg).into_owned();
        for spelled in [arg.as_str(), arg.rsplit('=').next().unwrap_or("")] {
            if spelled.is_empty() {
                continue;
            }
            let operand = absolutize(cwd, spelled);
            if registry.get(&operand).is_some()
                && std::fs::metadata(&operand).map_or(true, |m| m.len() == 0)
            {
                return false;
            }
        }
    }
    true
}

/// Run a host program the guest spawned (see
/// `host_program_qualifies`) for real and relay its
/// outcome: the invocation's own arguments, argv[0],
/// environment and working directory, its settled stdin
/// bytes when it carries any, and the run's per-invocation
/// timeout. What the program prints about the artifacts
/// it is handed, and what it builds from them, are the
/// host's own answers about real bytes; the run reports
/// them verbatim, the way the delegated stages report the
/// real compiler's.
fn host_program_run(
    request: &sparagmos_interp::ToolRunRequest,
    path: &std::path::Path,
    cwd: &std::path::Path,
) -> Result<sparagmos_interp::ToolRunOutcome, String> {
    use std::io::Read as _;
    let mut cmd = std::process::Command::new(path);
    let args: Vec<std::ffi::OsString> =
        request.args.iter().map(|a| os_string_from_bytes(a)).collect();
    cmd.args(&args)
        .current_dir(cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if request.stdin.is_some() {
        cmd.stdin(std::process::Stdio::piped());
    } else {
        cmd.stdin(std::process::Stdio::null());
    }
    #[cfg(unix)]
    if let Some(argv0) = &request.argv0 {
        use std::os::unix::process::CommandExt as _;
        cmd.arg0(os_string_from_bytes(argv0));
    }
    cmd.env_clear();
    for (key, value) in request_guest_env(request) {
        cmd.env(os_string_from_bytes(&key), os_string_from_bytes(&value));
    }
    let mut child = cmd.spawn().map_err(|e| {
        format!(
            "tool interception: cannot start host program `{}`: {e}",
            path.display()
        )
    })?;
    if let Some(bytes) = &request.stdin {
        let mut in_pipe = child.stdin.take().expect("piped stdin");
        let bytes = bytes.clone();
        std::thread::spawn(move || {
            use std::io::Write as _;
            let _ = in_pipe.write_all(&bytes);
        });
    }
    let mut out_pipe = child.stdout.take().expect("piped stdout");
    let mut err_pipe = child.stderr.take().expect("piped stderr");
    let out_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out_pipe.read_to_end(&mut buf);
        buf
    });
    let err_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = err_pipe.read_to_end(&mut buf);
        buf
    });
    let deadline = std::time::Instant::now() + TOOL_RUN_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "tool interception: host program `{}` timed out",
                        path.display()
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => {
                return Err(format!(
                    "tool interception: waiting on host program `{}` failed: {e}",
                    path.display()
                ));
            }
        }
    };
    Ok(sparagmos_interp::ToolRunOutcome {
        exit_code: status.code().unwrap_or(101),
        stdout: out_thread.join().unwrap_or_default(),
        stderr: err_thread.join().unwrap_or_default(),
    })
}

pub(crate) fn artifact_run(
    request: &sparagmos_interp::ToolRunRequest,
    registry: &ToolRegistry,
    exe: &std::path::Path,
    world_root: &std::path::Path,
) -> Result<sparagmos_interp::ToolRunOutcome, String> {
    let cwd: std::path::PathBuf = match &request.cwd {
        Some(dir) => std::path::PathBuf::from(os_string_from_bytes(dir)),
        None => std::env::current_dir()
            .map_err(|e| format!("tool interception: no working directory: {e}"))?,
    };
    // As in `tool_run`: a guest-spelled directory is
    // relative to this process's own, and the execution
    // directory is handed to a subprocess that starts in
    // the build's directory, so it must stand on its own.
    let cwd = if cwd.is_absolute() {
        cwd
    } else {
        std::env::current_dir()
            .map_err(|e| format!("tool interception: no working directory: {e}"))?
            .join(cwd)
    };
    let program = String::from_utf8_lossy(&request.program).into_owned();
    // The lookup follows the path the interpreter's spawn
    // resolution settled on, not the spelled name: a bare
    // name invoked under a command-specific `PATH` denotes
    // the artifact that search found, not a namesake in
    // the working directory (see
    // `ToolRunRequest::resolved_program`). The spelled
    // name remains what the run presents as argv[0].
    let path = match &request.resolved_program {
        Some(resolved) => {
            let resolved = std::path::PathBuf::from(os_string_from_bytes(resolved));
            if resolved.is_absolute() {
                resolved
            } else {
                // The resolution settled this path against
                // this process's own working directory (the
                // directory the interpreter's spawn search
                // ran in), not the execution directory: a
                // spelling like `sub/./prog` already carries
                // the child's directory, and standing it on
                // the execution directory would apply that
                // directory twice.
                std::env::current_dir()
                    .map_err(|e| format!("tool interception: no working directory: {e}"))?
                    .join(resolved)
            }
        }
        None => absolutize(&cwd, &program),
    };
    let artifact = match registry.get_for_run(&path) {
        Ok(Some(artifact)) => artifact,
        Ok(None) => {
            // The host's `uname` is answered by running it
            // (see `uname_run`): it is the one program that
            // is neither a named tool nor an artifact whose
            // answer is a host fact of the kind the run
            // already reports.
            if is_system_uname(&path) {
                return uname_run(request, &path, &cwd);
            }
            // A host program the guest runs over the run's
            // products (see `host_program_qualifies`) is
            // answered by running it for real: what it
            // reports about an artifact, and what it builds
            // from one, are functions of the artifact's real
            // bytes and the host's own tools, which no stage
            // of the conversion reproduces.
            if host_program_qualifies(request, registry, &path, &cwd, world_root) {
                return host_program_run(request, &path, &cwd);
            }
            return Err(format!(
                "tool interception: program `{program}` is not an artifact this run produced"
            ));
        }
        Err(e) => return Err(e),
    };
    if artifact.crate_type.as_deref() != Some("bin") {
        return Err(format!(
            "tool interception: artifact `{program}` is not a binary this run produced"
        ));
    }
    // The loader's share of the run: a native binary names
    // the dynamic libraries its link consumed, and the
    // loader refuses the execution when one of them no
    // longer stands where the build left it -- the failure
    // a recipe observes when it removes a dylib from a
    // chain and runs the binary again. The recorded
    // program itself is reconstructed from the registry
    // regardless of the file system as it now stands (see
    // the doc comment above), so this is the one part of a
    // run the file system as it now stands decides; answer
    // it the way the loader does, as the run's own failure
    // (the loader's exit code and diagnostic on the
    // program's stderr), not as an invocation this harness
    // cannot serve.
    if let Some(missing) = registry.missing_dynamic_dependency(&artifact) {
        let lib = missing
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| missing.display().to_string());
        return Ok(sparagmos_interp::ToolRunOutcome {
            exit_code: 127,
            stdout: Vec::new(),
            stderr: format!(
                "{program}: error while loading shared libraries: {lib}: cannot open shared object file: No such file or directory\n"
            )
            .into_bytes(),
        });
    }
    // The recorded program's stderr gets its own channel,
    // so nothing of it is filtered or rewritten on its way
    // to the recipe. The channel is a private temporary
    // file (see `create_private_temp_file`), allocated
    // before the subprocess starts: it stands owner-only
    // under an unpredictable name for the whole run, so
    // the guest's stderr is never readable by another
    // account while it stands, and the subprocess writes
    // into the file that is already there, keeping its
    // permissions.
    let (stderr_path, stderr_file) =
        create_private_temp_file("artifact-stderr").map_err(|e| {
            format!("tool interception: cannot allocate the guest stderr channel: {e}")
        })?;
    drop(stderr_file);
    let guest_env = request_guest_env(request);
    let env_path = write_guest_env_file(&guest_env).map_err(|e| {
        format!("tool interception: cannot record the guest environment: {e}")
    })?;
    // The name the program reads as its argv[0]: the explicit
    // argv0 the invocation carried, else the program name as
    // the recipe spelled it -- never the source path the run
    // is reconstructed from.
    let program_name = match &request.argv0 {
        Some(argv0) => String::from_utf8_lossy(argv0).into_owned(),
        None => program.clone(),
    };
    let mut tail = vec![
        "run".to_string(),
        registry.effective_source(&artifact).display().to_string(),
    ];
    if let Some(edition) = &artifact.edition {
        tail.push("--edition".to_string());
        tail.push(edition.clone());
    }
    // The recorded list's roots: the entries no other
    // entry's build recorded as a dependency -- the ones
    // the binary's own invocation bound directly, whose
    // designations the run replays (see
    // `designated_aux_specs`). A root another root also
    // depended on would read as a dependency here; that
    // shape is unreachable for a binary that exists,
    // since binding two builds of one name directly is
    // E0464 in the build itself.
    let mut is_dependency = vec![false; artifact.aux_specs.len()];
    for (j, spec) in artifact.aux_specs.iter().enumerate() {
        let deps: Vec<String> = artifact
            .aux_pins
            .get(j)
            .and_then(|pin| registry.artifact_for_spec(spec, pin))
            .map(|owner| owner.aux_specs.clone())
            .unwrap_or_default();
        for dep in &deps {
            if let Some(k) = artifact.aux_specs.iter().position(|s| s == dep) {
                if k != j {
                    is_dependency[k] = true;
                }
            }
        }
    }
    let roots: Vec<(String, usize)> = artifact
        .aux_specs
        .iter()
        .enumerate()
        .filter(|(i, _)| !is_dependency[*i])
        .map(|(i, spec)| (spec.split('=').next().unwrap_or("").to_string(), i))
        .collect();
    let (bound_specs, aux_binds) =
        registry.designated_aux_specs(&artifact.aux_specs, &artifact.aux_pins, &roots);
    for spec in &bound_specs {
        tail.push("--aux".to_string());
        tail.push(spec.clone());
    }
    for (name, path) in &aux_binds {
        tail.push("--aux-bind".to_string());
        tail.push(format!("{name}={path}"));
    }
    for tok in &artifact.rustc_args {
        tail.push("--rustc-arg".to_string());
        tail.push(tok.clone());
    }
    // A recorded source tree that no longer stands intact
    // is read from its materialised snapshot under a
    // scratch directory; remap that directory back to the
    // recorded source's own directory, so the program's
    // source-location spellings stay the build's (see
    // `ToolRegistry::snapshot_remap`). The artifact's own
    // tree and every pinned dependency's tree take part.
    let mut remap_trees: Vec<(&std::path::Path, &SourceTree)> =
        vec![(&artifact.source, &artifact.source_tree)];
    for pin in &artifact.aux_pins {
        remap_trees.push((&pin.0, &pin.1));
    }
    for (source, tree) in remap_trees {
        if let Some((from, to)) = registry.snapshot_remap(source, tree) {
            tail.push("--rustc-arg".to_string());
            tail.push("--remap-path-prefix".to_string());
            tail.push("--rustc-arg".to_string());
            tail.push(format!("{}={}", from.display(), to.display()));
        }
    }
    tail.push("--guest-cwd".to_string());
    tail.push(cwd.display().to_string());
    tail.push("--guest-stderr-file".to_string());
    tail.push(stderr_path.display().to_string());
    tail.push("--guest-env-file".to_string());
    tail.push(env_path.display().to_string());
    tail.push("--guest-program-name".to_string());
    tail.push(program_name);
    // The path `current_exe()` answers with in the recorded
    // program's run: the artifact's registered path (the
    // path this lookup settled on), not the driver
    // subprocess's own executable.
    tail.push("--guest-exe-path".to_string());
    tail.push(path.display().to_string());
    // The arguments travel as command-line strings, or in
    // an arguments file when one is not valid UTF-8 (see
    // `push_guest_args`).
    let args_path = match push_guest_args(&mut tail, &request.args) {
        Ok(path) => path,
        Err(e) => {
            let _ = std::fs::remove_file(&stderr_path);
            let _ = std::fs::remove_file(&env_path);
            return Err(format!(
                "tool interception: running artifact `{program}`: cannot record the guest arguments: {e}"
            ));
        }
    };
    let outcome = run_convert_subprocess(
        exe,
        &tail,
        &artifact.build_cwd,
        artifact.compile_env_clear,
        &artifact.compile_envs,
        request.stdin.as_deref(),
    );
    let guest_stderr = std::fs::read(&stderr_path).unwrap_or_default();
    let _ = std::fs::remove_file(&stderr_path);
    let _ = std::fs::remove_file(&env_path);
    if let Some(path) = &args_path {
        let _ = std::fs::remove_file(path);
    }
    let (code, stdout, stderr) = outcome?;
    if code == 2 {
        // Exit 2 is both the subprocess's driver-failure code
        // and a code the recorded program itself may exit
        // with; the driver's own stderr channel tells them
        // apart (see the doc comment above). A driver failure
        // makes the recipe's invocation unsupported, with the
        // subprocess's own named reason when it gave one; no
        // driver line means the program ran and chose 2.
        let text = String::from_utf8_lossy(&stderr);
        let reason = text.lines().find_map(|line| {
            line.strip_prefix("sparagmos-driver run: unsupported: ")
                .or_else(|| line.strip_prefix("sparagmos-driver: compilation failed: "))
                .map(|rest| rest.to_string())
        });
        let driver_failed = reason.is_some()
            || text.lines().any(|line| line.starts_with("sparagmos-driver"));
        if driver_failed {
            let reason =
                reason.unwrap_or_else(|| "the recorded program could not be run".to_string());
            return Err(format!(
                "tool interception: running artifact `{program}`: {reason}"
            ));
        }
    }
    Ok(sparagmos_interp::ToolRunOutcome {
        exit_code: code,
        stdout,
        stderr: guest_stderr,
    })
}

/// The invocation context of a plain run, replayed when the
/// guest spawns the program it is itself running (see
/// [`execute`]): this run's conversion inputs, so the child
/// run converts the same source the same way.
#[derive(Clone)]
pub(crate) struct SelfRunContext {
    pub(crate) input: String,
    pub(crate) edition: String,
    pub(crate) aux: Vec<String>,
    pub(crate) aux_binds: Vec<String>,
    pub(crate) rustc_args: Vec<String>,
    /// Whether this run serves real child processes (the
    /// `--guest-process-host` flag): a self-spawn child run
    /// is the same program in the same role, so it serves
    /// them too -- the process host's own self-spawn route
    /// passes the flag to its children the same way.
    pub(crate) process_host: bool,
    /// The `current_exe()` path this run was given (see
    /// `--guest-exe-path`), replayed to a self-spawn child:
    /// the child is the same program, so its executable
    /// identity is the same.
    pub(crate) guest_exe_path: Option<String>,
}

/// Run the guest program itself for a spawn the interpreter
/// routed here: the guest invoked `Command` on its own
/// program (the name this run presents as argv[0]), which is
/// the standard shape of the test suite's `needs-subprocess`
/// tests -- a parent run checking a child run's exit status
/// or collected output. The answer is a subprocess of this
/// driver binary reconstructing this run under the request's
/// invocation (arguments, environment, working directory),
/// exactly as `artifact_run` reconstructs a recorded
/// program's run; the two differ only in what is replayed
/// (this run's own conversion inputs, not a registry
/// artifact's).
pub(crate) fn self_run(
    request: &sparagmos_interp::ToolRunRequest,
    ctx: &SelfRunContext,
    exe: &std::path::Path,
) -> Result<sparagmos_interp::ToolRunOutcome, String> {
    let cwd: std::path::PathBuf = match &request.cwd {
        Some(dir) => std::path::PathBuf::from(os_string_from_bytes(dir)),
        None => std::env::current_dir()
            .map_err(|e| format!("self spawn: no working directory: {e}"))?,
    };
    // As in `artifact_run`: a guest-spelled directory is
    // relative to this process's own working directory (the
    // parent the child would have inherited it from), and the
    // execution directory is handed to a subprocess that
    // starts in this process's directory, so it must stand on
    // its own.
    let cwd = if cwd.is_absolute() {
        cwd
    } else {
        std::env::current_dir()
            .map_err(|e| format!("self spawn: no working directory: {e}"))?
            .join(cwd)
    };
    let program = String::from_utf8_lossy(&request.program).into_owned();
    // The recorded program's stderr gets its own channel, as
    // in `artifact_run` (see there): the guest's stderr is
    // the outcome's, and this process's stderr carries only
    // the driver's own lines.
    let (stderr_path, stderr_file) =
        create_private_temp_file("self-stderr").map_err(|e| {
            format!("self spawn: cannot allocate the guest stderr channel: {e}")
        })?;
    drop(stderr_file);
    let guest_env = request_guest_env(request);
    let env_path = write_guest_env_file(&guest_env).map_err(|e| {
        format!("self spawn: cannot record the guest environment: {e}")
    })?;
    // The name the child reads as its argv[0]: the explicit
    // argv0 the invocation carried, else the program name as
    // the guest spelled it -- the same name this run presents,
    // so the child's own self-spawns name it again.
    let program_name = match &request.argv0 {
        Some(argv0) => String::from_utf8_lossy(argv0).into_owned(),
        None => program.clone(),
    };
    let mut tail = vec!["run".to_string(), ctx.input.clone()];
    tail.push("--edition".to_string());
    tail.push(ctx.edition.clone());
    for spec in &ctx.aux {
        tail.push("--aux".to_string());
        tail.push(spec.clone());
    }
    for bind in &ctx.aux_binds {
        tail.push("--aux-bind".to_string());
        tail.push(bind.clone());
    }
    for tok in &ctx.rustc_args {
        tail.push("--rustc-arg".to_string());
        tail.push(tok.clone());
    }
    tail.push("--guest-cwd".to_string());
    tail.push(cwd.display().to_string());
    tail.push("--guest-stderr-file".to_string());
    tail.push(stderr_path.display().to_string());
    tail.push("--guest-env-file".to_string());
    tail.push(env_path.display().to_string());
    tail.push("--guest-program-name".to_string());
    tail.push(program_name);
    if let Some(path) = &ctx.guest_exe_path {
        tail.push("--guest-exe-path".to_string());
        tail.push(path.clone());
    }
    // The child's guest stdout writes through to the stream
    // this spawn wired as its stdout, as a native child's
    // would (see `InterpConfig::stdout_sink`).
    tail.push("--guest-stdout-passthrough".to_string());
    if ctx.process_host {
        tail.push("--guest-process-host".to_string());
    }
    // The arguments travel as command-line strings, or in
    // an arguments file when one is not valid UTF-8, as in
    // `artifact_run` (see `push_guest_args`).
    let args_path = match push_guest_args(&mut tail, &request.args) {
        Ok(path) => path,
        Err(e) => {
            let _ = std::fs::remove_file(&stderr_path);
            let _ = std::fs::remove_file(&env_path);
            return Err(format!(
                "self spawn: cannot record the guest arguments: {e}"
            ));
        }
    };
    let start_dir = std::env::current_dir()
        .map_err(|e| format!("self spawn: no working directory: {e}"))?;
    let outcome = run_convert_subprocess(exe, &tail, &start_dir, false, &[], request.stdin.as_deref());
    let guest_stderr = std::fs::read(&stderr_path).unwrap_or_default();
    let _ = std::fs::remove_file(&stderr_path);
    let _ = std::fs::remove_file(&env_path);
    if let Some(path) = &args_path {
        let _ = std::fs::remove_file(path);
    }
    let (code, stdout, stderr) = outcome?;
    if code == 2 {
        // As in `artifact_run`: exit 2 is both the
        // subprocess's driver-failure code and a code the
        // program itself may exit with; the driver's own
        // stderr channel tells them apart.
        let text = String::from_utf8_lossy(&stderr);
        let reason = text.lines().find_map(|line| {
            line.strip_prefix("sparagmos-driver run: unsupported: ")
                .or_else(|| line.strip_prefix("sparagmos-driver: compilation failed: "))
                .map(|rest| rest.to_string())
        });
        let driver_failed = reason.is_some()
            || text.lines().any(|line| line.starts_with("sparagmos-driver"));
        if driver_failed {
            let reason =
                reason.unwrap_or_else(|| "the program could not be run".to_string());
            return Err(format!("self spawn: running `{program}`: {reason}"));
        }
    }
    // A guest abort (a panic under `panic=abort`, a panic
    // escaping a cleanup, an explicit abort) ends the child
    // driver with the run's abort exit code, 134, which only
    // an abort produces (an unwound guest panic exits 101);
    // natively the child died on SIGABRT, and the outcome's
    // negative-code convention carries exactly that (see
    // `exit_status_value` in the interpreter). A guest
    // segfault (a null dereference) likewise ends the child
    // driver with its crash code, 139, which only a segfault
    // produces; natively the child died on SIGSEGV.
    let exit_code = if code == 134 {
        -6 // SIGABRT
    } else if code == 139 {
        -11 // SIGSEGV
    } else {
        code
    };
    Ok(sparagmos_interp::ToolRunOutcome {
        exit_code,
        stdout,
        stderr: guest_stderr,
    })
}

/// Render an `--aux` spec back to its command-line spelling
/// (`<name>=<file.rs>` with its `;crate-type=` / `;edition=` /
/// `;need=` / `;uniq=` attributes), for replays of this run's
/// invocation (see [`SelfRunContext`]).
pub(crate) fn render_aux_spec(spec: &AuxSpec) -> String {
    let mut out = format!("{}={}", spec.name, spec.path);
    if let Some(crate_type) = &spec.crate_type {
        out.push_str(";crate-type=");
        out.push_str(crate_type);
    }
    if let Some(edition) = &spec.edition {
        out.push_str(";edition=");
        out.push_str(edition);
    }
    if spec.force_unstable {
        out.push_str(";force-unstable=yes");
    }
    for (need_name, need_path) in &spec.needs {
        out.push_str(";need=");
        out.push_str(need_name);
        out.push('=');
        out.push_str(need_path);
    }
    if let Some(uniq) = &spec.uniq {
        out.push_str(";uniq=");
        out.push_str(uniq);
    }
    out
}

#[cfg(test)]
mod registry_identity_tests {
    use super::*;

    fn artifact(file_id: Option<(u64, u64)>) -> ToolArtifact {
        ToolArtifact {
            name: "rust_out".to_string(),
            source: std::path::PathBuf::from("rust_out.rs"),
            source_tree: Vec::new(),
            build_cwd: std::path::PathBuf::from("."),
            edition: None,
            crate_type: Some("bin".to_string()),
            compile_env_clear: false,
            compile_envs: Vec::new(),
            aux_specs: Vec::new(),
            aux_pins: Vec::new(),
            rustc_args: Vec::new(),
            emit_kinds: Vec::new(),
            file_id,
        }
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sparagmos-registry-identity-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Replace the file at `path` with a fresh one (a new
    /// identity), the way a replacing link leaves it.
    fn replace_file(path: &std::path::Path) {
        let staging = path.with_extension("replacement");
        std::fs::write(&staging, b"produced").unwrap();
        std::fs::rename(&staging, path).unwrap();
    }

    /// The split-build shape (see `refresh_identities`): the
    /// link output is recorded under its placeholder's
    /// identity, and the link step inside the next invocation
    /// replaces the file. The refresh spanning that
    /// invocation adopts the produced file's identity, and
    /// the run lookup then accepts the path.
    #[test]
    fn refresh_adopts_a_replacement_made_inside_the_span() {
        let dir = temp_dir("inside");
        let path = dir.join("rust_out");
        std::fs::write(&path, b"").unwrap();
        let registry = ToolRegistry::default();
        registry.record(path.clone(), artifact(file_identity(&path)));
        let snapshot = registry.identity_snapshot();
        replace_file(&path);
        // Before the refresh, the lookup refuses the path:
        // what stands there is not the recorded file.
        let err = registry.get_for_run(&path).err().expect("the lookup must refuse");
        assert!(err.contains("was replaced"), "{err}");
        registry.refresh_identities(&snapshot);
        let found = registry.get_for_run(&path).unwrap();
        assert!(found.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The guard the identity check exists for: a file the
    /// guest replaced outside any invocation is never
    /// adopted -- at the next span's entry it no longer
    /// stands as recorded, so the refresh leaves the record
    /// alone and the lookup still refuses the path.
    #[test]
    fn refresh_keeps_a_replacement_made_outside_the_span() {
        let dir = temp_dir("outside");
        let path = dir.join("rust_out");
        std::fs::write(&path, b"").unwrap();
        let registry = ToolRegistry::default();
        registry.record(path.clone(), artifact(file_identity(&path)));
        replace_file(&path);
        let snapshot = registry.identity_snapshot();
        registry.refresh_identities(&snapshot);
        let err = registry.get_for_run(&path).err().expect("the lookup must refuse");
        assert!(err.contains("was replaced"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
