use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use crate::modules::hash::sha256_bytes;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencySpec {
    pub version: Option<String>,
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageManifest {
    pub name: String,
    pub version: String,
    pub entry: String,
    pub description: Option<String>,
    pub dependencies: BTreeMap<String, DependencySpec>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPackage {
    pub name: String,
    pub version: String,
    pub source: String,
    pub checksum: String,
    pub dependencies: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SemVer {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        let parts: Vec<&str> = s.split('.').collect();
        if parts.len() != 3 {
            return Err(format!(
                "invalid semver '{}' (expected major.minor.patch)",
                raw
            ));
        }
        let major = parts[0]
            .parse::<u64>()
            .map_err(|_| format!("invalid major version in '{}'", raw))?;
        let minor = parts[1]
            .parse::<u64>()
            .map_err(|_| format!("invalid minor version in '{}'", raw))?;
        let patch = parts[2]
            .parse::<u64>()
            .map_err(|_| format!("invalid patch version in '{}'", raw))?;
        Ok(Self {
            major,
            minor,
            patch,
        })
    }

    pub fn matches(&self, requirement: &str) -> Result<bool, String> {
        let req = requirement.trim();
        if req.is_empty() || req == "*" {
            return Ok(true);
        }
        if let Some(rest) = req.strip_prefix('^') {
            let min = SemVer::parse(rest)?;
            if *self < min {
                return Ok(false);
            }
            if min.major > 0 {
                return Ok(self.major == min.major);
            }
            if min.minor > 0 {
                return Ok(self.major == 0 && self.minor == min.minor);
            }
            return Ok(self.major == 0 && self.minor == 0 && self.patch == min.patch);
        }
        if let Some(rest) = req.strip_prefix('~') {
            let min = SemVer::parse(rest)?;
            return Ok(*self >= min && self.major == min.major && self.minor == min.minor);
        }
        if let Some(rest) = req.strip_prefix(">=") {
            let min = SemVer::parse(rest)?;
            return Ok(*self >= min);
        }
        let exact = SemVer::parse(req)?;
        Ok(*self == exact)
    }
}

pub fn parse_manifest(src: &str) -> Result<PackageManifest, String> {
    let mut name: Option<String> = None;
    let mut version = "0.1.0".to_string();
    let mut entry = "src/main.nv".to_string();
    let mut description: Option<String> = None;
    let mut dependencies: BTreeMap<String, DependencySpec> = BTreeMap::new();
    let mut section = String::new();

    for (idx, raw_line) in src.lines().enumerate() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        let Some((k_raw, v_raw)) = line.split_once('=') else {
            return Err(format!("nova.toml:{}: expected key = value", idx + 1));
        };
        let key = k_raw.trim().trim_matches('"').trim_matches('\'');
        let val = v_raw.trim();

        match section.as_str() {
            "package" => match key {
                "name" => name = Some(unquote_toml_str(val)?),
                "version" => {
                    let v = unquote_toml_str(val)?;
                    SemVer::parse(&v)?;
                    version = v;
                }
                "entry" => entry = unquote_toml_str(val)?,
                "description" => description = Some(unquote_toml_str(val)?),
                _ => {}
            },
            "dependencies" => {
                if val.starts_with('{') && val.ends_with('}') {
                    let inner = &val[1..val.len() - 1];
                    let mut dep_ver = None;
                    let mut dep_path = None;
                    for item in split_inline_table_fields(inner) {
                        if item.trim().is_empty() {
                            continue;
                        }
                        let Some((dk, dv)) = item.split_once('=') else {
                            return Err(format!(
                                "nova.toml:{}: invalid inline dependency table",
                                idx + 1
                            ));
                        };
                        match dk.trim() {
                            "version" => dep_ver = Some(unquote_toml_str(dv.trim())?),
                            "path" => dep_path = Some(unquote_toml_str(dv.trim())?),
                            _ => {}
                        }
                    }
                    dependencies.insert(
                        key.to_string(),
                        DependencySpec {
                            version: dep_ver,
                            path: dep_path,
                        },
                    );
                } else {
                    dependencies.insert(
                        key.to_string(),
                        DependencySpec {
                            version: Some(unquote_toml_str(val)?),
                            path: None,
                        },
                    );
                }
            }
            other => {
                return Err(format!(
                    "nova.toml:{}: unsupported section '[{}]'",
                    idx + 1,
                    other
                ));
            }
        }
    }

    let pkg_name = name.ok_or_else(|| "nova.toml: missing [package].name".to_string())?;
    Ok(PackageManifest {
        name: pkg_name,
        version,
        entry,
        description,
        dependencies,
    })
}

pub fn format_manifest(m: &PackageManifest) -> String {
    let mut out = String::new();
    out.push_str("[package]\n");
    out.push_str(&format!("name = \"{}\"\n", escape_toml(&m.name)));
    out.push_str(&format!("version = \"{}\"\n", escape_toml(&m.version)));
    out.push_str(&format!("entry = \"{}\"\n", escape_toml(&m.entry)));
    if let Some(ref desc) = m.description {
        out.push_str(&format!("description = \"{}\"\n", escape_toml(desc)));
    }
    out.push_str("\n[dependencies]\n");
    for (dep_name, spec) in &m.dependencies {
        match (&spec.path, &spec.version) {
            (Some(p), Some(v)) => out.push_str(&format!(
                "{} = {{ version = \"{}\", path = \"{}\" }}\n",
                dep_name,
                escape_toml(v),
                escape_toml(p)
            )),
            (Some(p), None) => out.push_str(&format!(
                "{} = {{ path = \"{}\" }}\n",
                dep_name,
                escape_toml(p)
            )),
            (None, Some(v)) => out.push_str(&format!("{} = \"{}\"\n", dep_name, escape_toml(v))),
            (None, None) => out.push_str(&format!("{} = \"*\"\n", dep_name)),
        }
    }
    out
}

pub fn read_manifest(project_dir: &Path) -> Result<PackageManifest, String> {
    let manifest_path = project_dir.join("nova.toml");
    let src = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("cannot read '{}': {}", manifest_path.display(), e))?;
    parse_manifest(&src)
}

pub fn pkg_init(project_dir: &Path, name_opt: Option<&str>) -> Result<(), String> {
    fs::create_dir_all(project_dir)
        .map_err(|e| format!("cannot create '{}': {}", project_dir.display(), e))?;
    let manifest_path = project_dir.join("nova.toml");
    if manifest_path.exists() {
        return Err(format!("'{}' already exists", manifest_path.display()));
    }
    let default_name = project_dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("nova_app");
    let pkg_name = name_opt.unwrap_or(default_name).replace('-', "_");
    let manifest = PackageManifest {
        name: pkg_name.clone(),
        version: "0.1.0".to_string(),
        entry: "src/main.nv".to_string(),
        description: Some(format!("{} Nova package", pkg_name)),
        dependencies: BTreeMap::new(),
    };
    fs::write(&manifest_path, format_manifest(&manifest))
        .map_err(|e| format!("cannot write '{}': {}", manifest_path.display(), e))?;

    let src_dir = project_dir.join("src");
    fs::create_dir_all(&src_dir)
        .map_err(|e| format!("cannot create '{}': {}", src_dir.display(), e))?;
    let main_nv = src_dir.join("main.nv");
    if !main_nv.exists() {
        fs::write(&main_nv, format!("print(\"Hello from {}!\")\n", pkg_name))
            .map_err(|e| format!("cannot write '{}': {}", main_nv.display(), e))?;
    }
    let lib_nv = src_dir.join("lib.nv");
    if !lib_nv.exists() {
        fs::write(&lib_nv, "export fn version() -> s:\n    return \"0.1.0\"\n")
            .map_err(|e| format!("cannot write '{}': {}", lib_nv.display(), e))?;
    }
    let tests_dir = project_dir.join("tests");
    fs::create_dir_all(&tests_dir)
        .map_err(|e| format!("cannot create '{}': {}", tests_dir.display(), e))?;
    let test_nv = tests_dir.join("main_test.nv");
    if !test_nv.exists() {
        fs::write(
            &test_nv,
            "import testing\n\nfn test_smoke():\n    testing.assert_true(true)\n",
        )
        .map_err(|e| format!("cannot write '{}': {}", test_nv.display(), e))?;
    }
    Ok(())
}

pub fn pkg_add(
    project_dir: &Path,
    dep_name: &str,
    path_opt: Option<&str>,
    version_opt: Option<&str>,
) -> Result<Vec<LockedPackage>, String> {
    if let Some(v) = version_opt {
        let bare = v.trim_start_matches(['^', '~', '>', '=']);
        if bare != "*" {
            SemVer::parse(bare)?;
        }
    }
    let mut manifest = read_manifest(project_dir)?;
    manifest.dependencies.insert(
        dep_name.to_string(),
        DependencySpec {
            version: version_opt.map(String::from),
            path: path_opt.map(String::from),
        },
    );
    fs::write(project_dir.join("nova.toml"), format_manifest(&manifest))
        .map_err(|e| format!("cannot update nova.toml: {}", e))?;
    pkg_install(project_dir)
}

pub fn pkg_remove(project_dir: &Path, dep_name: &str) -> Result<bool, String> {
    let mut manifest = read_manifest(project_dir)?;
    let removed = manifest.dependencies.remove(dep_name).is_some();
    if !removed {
        return Ok(false);
    }
    fs::write(project_dir.join("nova.toml"), format_manifest(&manifest))
        .map_err(|e| format!("cannot update nova.toml: {}", e))?;
    let pkg_dir = project_dir.join("nova_packages").join(dep_name);
    if pkg_dir.exists() {
        let _ = fs::remove_dir_all(&pkg_dir);
    }
    let _ = pkg_install(project_dir)?;
    Ok(true)
}

pub fn pkg_install(project_dir: &Path) -> Result<Vec<LockedPackage>, String> {
    let root_manifest = read_manifest(project_dir)?;
    let packages_dir = project_dir.join("nova_packages");
    fs::create_dir_all(&packages_dir)
        .map_err(|e| format!("cannot create '{}': {}", packages_dir.display(), e))?;

    let mut queue: VecDeque<(String, DependencySpec, PathBuf, Vec<String>)> = VecDeque::new();
    for (dep, spec) in &root_manifest.dependencies {
        queue.push_back((
            dep.clone(),
            spec.clone(),
            project_dir.to_path_buf(),
            vec![root_manifest.name.clone()],
        ));
    }

    let mut locked: BTreeMap<String, LockedPackage> = BTreeMap::new();
    let mut visited_paths: HashSet<String> = HashSet::new();

    while let Some((dep_name, spec, owner_dir, chain)) = queue.pop_front() {
        if chain.contains(&dep_name) {
            return Err(format!(
                "circular package dependency detected: {} -> {}",
                chain.join(" -> "),
                dep_name
            ));
        }

        let src_dir = resolve_dependency_source(&owner_dir, &dep_name, &spec)?;
        let dep_manifest_path = src_dir.join("nova.toml");
        let dep_manifest = if dep_manifest_path.is_file() {
            let m = read_manifest(&src_dir)?;
            if let Some(ref req) = spec.version {
                let actual = SemVer::parse(&m.version)?;
                if !actual.matches(req)? {
                    return Err(format!(
                        "dependency '{}' version {} does not satisfy requirement '{}'",
                        dep_name, m.version, req
                    ));
                }
            }
            Some(m)
        } else {
            None
        };

        let resolved_ver = dep_manifest
            .as_ref()
            .map(|m| m.version.clone())
            .or_else(|| spec.version.clone())
            .unwrap_or_else(|| "0.1.0".to_string());

        let dest_dir = packages_dir.join(&dep_name);
        if dest_dir.exists() {
            fs::remove_dir_all(&dest_dir)
                .map_err(|e| format!("cannot clean '{}': {}", dest_dir.display(), e))?;
        }
        copy_package_tree(&src_dir, &dest_dir)?;
        let checksum = compute_dir_sha256(&dest_dir)?;

        let sub_deps: Vec<String> = dep_manifest
            .as_ref()
            .map(|m| m.dependencies.keys().cloned().collect())
            .unwrap_or_default();

        let source_label = if let Some(ref p) = spec.path {
            format!("path:{}", p.replace('\\', "/"))
        } else {
            format!("registry:{}", resolved_ver)
        };

        if visited_paths.insert(dep_name.clone()) {
            locked.insert(
                dep_name.clone(),
                LockedPackage {
                    name: dep_name.clone(),
                    version: resolved_ver,
                    source: source_label,
                    checksum,
                    dependencies: sub_deps,
                },
            );
        }

        if let Some(m) = dep_manifest {
            let mut next_chain = chain.clone();
            next_chain.push(dep_name);
            for (sub_name, sub_spec) in m.dependencies {
                queue.push_back((sub_name, sub_spec, src_dir.clone(), next_chain.clone()));
            }
        }
    }

    let locked_list: Vec<LockedPackage> = locked.into_values().collect();
    write_lockfile(&project_dir.join("nova.lock"), &locked_list)?;
    Ok(locked_list)
}

pub fn pkg_list(project_dir: &Path) -> Result<String, String> {
    let manifest = read_manifest(project_dir)?;
    let mut out = String::new();
    out.push_str(&format!(
        "{} v{} (entry: {})\n",
        manifest.name, manifest.version, manifest.entry
    ));
    if manifest.dependencies.is_empty() {
        out.push_str("  (no dependencies)\n");
        return Ok(out);
    }
    let lock_path = project_dir.join("nova.lock");
    let lock_map = if lock_path.is_file() {
        parse_lockfile(&fs::read_to_string(&lock_path).unwrap_or_default())
    } else {
        BTreeMap::new()
    };

    for (name, spec) in &manifest.dependencies {
        let req = spec.version.as_deref().unwrap_or("*");
        let installed = project_dir.join("nova_packages").join(name).exists();
        let status = if let Some(lk) = lock_map.get(name) {
            format!(
                "v{} [{} sha256:{}..]",
                lk.version,
                if installed { "installed" } else { "missing" },
                &lk.checksum[..lk.checksum.len().min(12)]
            )
        } else if installed {
            "installed (unlocked)".to_string()
        } else {
            "not installed (run `nova pkg install`)".to_string()
        };
        out.push_str(&format!("  |- {} ({}) -> {}\n", name, req, status));
    }
    Ok(out)
}

pub fn pkg_entry_path(project_dir: &Path) -> Result<PathBuf, String> {
    let manifest = read_manifest(project_dir)?;
    Ok(project_dir.join(&manifest.entry))
}

fn resolve_dependency_source(
    owner_dir: &Path,
    dep_name: &str,
    spec: &DependencySpec,
) -> Result<PathBuf, String> {
    if let Some(ref rel_or_abs) = spec.path {
        let candidate = Path::new(rel_or_abs);
        let full = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            owner_dir.join(candidate)
        };
        if !full.exists() {
            return Err(format!(
                "dependency '{}' path not found: {}",
                dep_name,
                full.display()
            ));
        }
        return Ok(full.canonicalize().unwrap_or(full));
    }

    let reg_root = std::env::var("NOVA_REGISTRY")
        .map(PathBuf::from)
        .ok()
        .or_else(|| {
            std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .ok()
                .map(|h| PathBuf::from(h).join(".nova").join("registry"))
        });

    if let Some(reg) = reg_root {
        if let Some(ref req) = spec.version {
            let exact = reg.join(format!(
                "{}-{}",
                dep_name,
                req.trim_start_matches(['^', '~'])
            ));
            if exact.is_dir() {
                return Ok(exact);
            }
        }
        let unversioned = reg.join(dep_name);
        if unversioned.is_dir() {
            return Ok(unversioned);
        }
    }

    Err(format!(
        "cannot resolve registry dependency '{}' ({}) offline; use `--path <dir>` or place package in NOVA_REGISTRY",
        dep_name,
        spec.version.as_deref().unwrap_or("*")
    ))
}

fn copy_package_tree(src: &Path, dest: &Path) -> Result<(), String> {
    if src.is_file() {
        fs::create_dir_all(dest)
            .map_err(|e| format!("cannot create '{}': {}", dest.display(), e))?;
        let fname = src
            .file_name()
            .ok_or_else(|| format!("invalid file '{}'", src.display()))?;
        fs::copy(src, dest.join(fname))
            .map_err(|e| format!("cannot copy '{}': {}", src.display(), e))?;
        return Ok(());
    }
    fs::create_dir_all(dest).map_err(|e| format!("cannot create '{}': {}", dest.display(), e))?;
    let entries = fs::read_dir(src)
        .map_err(|e| format!("cannot read directory '{}': {}", src.display(), e))?;
    for entry in entries.flatten() {
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if matches!(
            name.as_str(),
            "target" | ".git" | "node_modules" | "nova_packages"
        ) {
            continue;
        }
        let target = dest.join(&name);
        if p.is_dir() {
            copy_package_tree(&p, &target)?;
        } else {
            fs::copy(&p, &target).map_err(|e| {
                format!(
                    "cannot copy '{}' -> '{}': {}",
                    p.display(),
                    target.display(),
                    e
                )
            })?;
        }
    }
    Ok(())
}

fn compute_dir_sha256(dir: &Path) -> Result<String, String> {
    let mut files = Vec::new();
    collect_all_files(dir, dir, &mut files)?;
    files.sort();
    let mut acc = Vec::new();
    for (rel, full) in files {
        acc.extend_from_slice(rel.as_bytes());
        acc.push(0);
        let bytes =
            fs::read(&full).map_err(|e| format!("cannot read '{}': {}", full.display(), e))?;
        acc.extend_from_slice(&bytes);
        acc.push(0);
    }
    let digest = sha256_bytes(&acc);
    Ok(digest.iter().map(|b| format!("{:02x}", b)).collect())
}

fn collect_all_files(
    root: &Path,
    cur: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let entries =
        fs::read_dir(cur).map_err(|e| format!("cannot read '{}': {}", cur.display(), e))?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_all_files(root, &p, out)?;
        } else {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, p));
        }
    }
    Ok(())
}

fn write_lockfile(path: &Path, packages: &[LockedPackage]) -> Result<(), String> {
    let mut out = String::from("# This file is automatically generated by `nova pkg`.\n");
    for pkg in packages {
        out.push_str("\n[[package]]\n");
        out.push_str(&format!("name = \"{}\"\n", escape_toml(&pkg.name)));
        out.push_str(&format!("version = \"{}\"\n", escape_toml(&pkg.version)));
        out.push_str(&format!("source = \"{}\"\n", escape_toml(&pkg.source)));
        out.push_str(&format!("checksum = \"{}\"\n", escape_toml(&pkg.checksum)));
        if !pkg.dependencies.is_empty() {
            let deps: Vec<String> = pkg
                .dependencies
                .iter()
                .map(|d| format!("\"{}\"", escape_toml(d)))
                .collect();
            out.push_str(&format!("dependencies = [{}]\n", deps.join(", ")));
        }
    }
    fs::write(path, out).map_err(|e| format!("cannot write '{}': {}", path.display(), e))
}

fn parse_lockfile(src: &str) -> BTreeMap<String, LockedPackage> {
    let mut out = BTreeMap::new();
    let mut cur: Option<LockedPackage> = None;
    for raw in src.lines() {
        let line = strip_toml_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if line == "[[package]]" {
            if let Some(pkg) = cur.take() {
                if !pkg.name.is_empty() {
                    out.insert(pkg.name.clone(), pkg);
                }
            }
            cur = Some(LockedPackage {
                name: String::new(),
                version: String::new(),
                source: String::new(),
                checksum: String::new(),
                dependencies: Vec::new(),
            });
            continue;
        }
        if let (Some(ref mut pkg), Some((k, v))) = (&mut cur, line.split_once('=')) {
            let key = k.trim();
            let val = v.trim();
            match key {
                "name" => {
                    if let Ok(s) = unquote_toml_str(val) {
                        pkg.name = s;
                    }
                }
                "version" => {
                    if let Ok(s) = unquote_toml_str(val) {
                        pkg.version = s;
                    }
                }
                "source" => {
                    if let Ok(s) = unquote_toml_str(val) {
                        pkg.source = s;
                    }
                }
                "checksum" => {
                    if let Ok(s) = unquote_toml_str(val) {
                        pkg.checksum = s;
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(pkg) = cur {
        if !pkg.name.is_empty() {
            out.insert(pkg.name.clone(), pkg);
        }
    }
    out
}

fn strip_toml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'#' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn unquote_toml_str(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        Ok(s[1..s.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\"))
    } else {
        Err(format!("expected quoted string, found '{}'", s))
    }
}

fn escape_toml(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn split_inline_table_fields(inner: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in inner.chars() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            cur.push(c);
            continue;
        }
        if c == '"' || c == '\'' {
            quote = Some(c);
            cur.push(c);
        } else if c == ',' {
            parts.push(cur);
            cur = String::new();
        } else {
            cur.push(c);
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur);
    }
    parts
}
